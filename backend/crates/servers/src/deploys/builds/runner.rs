//! Uma compilação do começo ao fim (ADR 023).
//!
//! 1. escolhe o agente: o da aplicação ou o do primeiro alvo do ref;
//! 2. pede `ImageBuild` (clone, teste, imagens) com o console ao vivo;
//! 3. traz cada artefato pela ponte e guarda no registry, com a origem;
//! 4. analisa as vulnerabilidades (o resumo vai ao console);
//! 5. abre os deploys dos alvos que acompanham o ref — a mesma fila do
//!    aviso do GitHub Actions (aprovação, janela, canário).
//!
//! O commit que outra compilação já produziu (chegou por outro ref) pula os
//! passos 2 a 4 e usa as imagens guardadas ([`super::reuse`]).
//!
//! Um builder compila uma coisa por vez: as outras esperam na fila
//! (`queued`), e a que fica velha na espera sai substituída.

use std::time::Instant;

use chrono::Utc;
use loco_rs::app::AppContext;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use agent_protocol::docker::{
    images::{BuildArg, BuildChunk, BuildImageSpec, ImageBuildRequest},
    stacks::GitSource,
};
use netmonitor_core::{
    agents::HostKey,
    models::{deploy_applications, deploy_builds},
    shared::errors::{AppError, AppResult},
};

use super::{placement, publish, publish_lines, reuse, secrets, BuildStage, BuildStatus};
use crate::{
    backoff,
    deploys::{
        access,
        applications::{self, repository_url},
        console::{human_bytes, Console, ConsoleSink, PUBLISH_EVERY},
        images::{
            image_store, repository_for, tag_for, ImageOrigin, OriginKind, ScanStatus, StoredImage,
        },
        live::LiveExecutions,
        orchestrator::Revision,
        refs::GitRef,
        short_digest, short_sha, webhook,
    },
    docker::{hosts, DockerError},
    dtos::deploys::BuildArgInput,
};

/// Teto de uma compilação inteira.
pub const BUILD_TIMEOUT_SECS: u32 = 60 * 60;

/// O ref gravado (`refs/heads/main`, `refs/tags/v1`; nome solto é branch).
#[must_use]
pub fn parse_ref(raw: &str) -> Option<GitRef> {
    if raw.starts_with("refs/") {
        GitRef::parse(raw).ok()
    } else {
        GitRef::parse(&format!("refs/heads/{raw}")).ok()
    }
}

/// Dispara em segundo plano. Quem já está neste processo não dispara de novo.
pub fn spawn(ctx: &AppContext, id: i64) {
    let Some((guard, token)) = LiveExecutions::from_context(ctx).begin_build(id) else {
        return;
    };
    let ctx = ctx.clone();
    tokio::spawn(async move {
        let _guard = guard;
        // Tarefa à parte: um pânico na compilação não pode deixá-la `running`
        // para sempre, com a tela esperando.
        let work = tokio::spawn(execute(ctx.clone(), id, token));
        if work.await.is_err() {
            finish(
                &ctx,
                id,
                &[BuildStatus::Queued, BuildStatus::Running],
                BuildStatus::Failed,
                Some("A compilação parou por um erro interno da central: peça de novo".into()),
                None,
            )
            .await;
        }
    });
}

/// O console de uma compilação: o log e a etapa do `deploy_builds`.
struct BuildSink {
    id: i64,
}

#[async_trait::async_trait]
impl ConsoleSink for BuildSink {
    type Stage = (BuildStage, Option<String>);

    fn publish(&self, ctx: &AppContext, lines: Vec<String>) {
        publish_lines(ctx, self.id, lines);
    }

    async fn save(&self, ctx: &AppContext, text: &str) {
        if let Err(error) = super::save_log(&ctx.db, self.id, text).await {
            tracing::warn!(build = self.id, %error, "log da compilação não foi gravado");
        }
    }

    async fn stage(&self, ctx: &AppContext, (stage, image): (BuildStage, Option<String>)) {
        let stage_name = serde_json::to_value(stage)
            .ok()
            .and_then(|value| value.as_str().map(ToString::to_string));
        if let Err(error) = super::set_stage(&ctx.db, self.id, stage_name, image).await {
            tracing::warn!(build = self.id, %error, "etapa da compilação não foi gravada");
        }
        publish(ctx, self.id).await;
    }
}

type BuildConsole = Console<BuildSink>;

fn request_of(
    application: &deploy_applications::Model,
    build: &deploy_builds::Model,
    git_token: Option<String>,
    secrets: Vec<agent_protocol::docker::images::BuildSecret>,
) -> ImageBuildRequest {
    let args: Vec<BuildArgInput> =
        serde_json::from_value(application.build_args.clone()).unwrap_or_default();
    ImageBuildRequest {
        source: GitSource {
            repository_url: repository_url(&application.repository),
            commit: build.commit_sha.clone(),
            token: git_token.map(agent_protocol::docker::stacks::Secret::new),
        },
        images: applications::images_of(application)
            .into_iter()
            .map(|image| BuildImageSpec {
                name: image.name,
                dockerfile: image.dockerfile,
                context: image.context,
                target: image.target,
            })
            .collect(),
        test_target: application.test_target.clone(),
        build_args: args
            .into_iter()
            .map(|arg| BuildArg {
                name: arg.name,
                value: arg.value,
            })
            .collect(),
        secrets,
        no_cache: build.no_cache,
        timeout_secs: BUILD_TIMEOUT_SECS,
    }
}

async fn read(ctx: &AppContext, id: i64) -> AppResult<deploy_builds::Model> {
    backoff::retry("ler a compilação", id, backoff::PERSISTENT, || {
        super::find(&ctx.db, id)
    })
    .await
}

/// A compilação inteira; o fim (sucesso, falha) é gravado aqui.
async fn execute(ctx: AppContext, id: i64, token: CancellationToken) {
    // Desistir aqui deixaria a compilação na fila sem ninguém que a toque.
    let Ok(build) = read(&ctx, id).await else {
        return;
    };
    let application = backoff::retry("ler a aplicação", id, backoff::PERSISTENT, || {
        applications::find(&ctx.db, build.application_id)
    });
    let Ok(application) = application.await else {
        return;
    };
    let reference = build.reference.as_deref().and_then(parse_ref);
    let probe_id = match placement::builder_of(&ctx.db, &application, reference.as_ref()).await {
        Ok(probe_id) => probe_id,
        Err(error) => {
            finish(
                &ctx,
                id,
                &[BuildStatus::Queued],
                BuildStatus::Failed,
                Some(error.to_string()),
                None,
            )
            .await;
            return;
        }
    };
    let _ = super::set_probe(&ctx.db, id, probe_id).await;
    publish(&ctx, id).await;

    // Espera a vez do builder; quem ficou velho na fila sai substituído.
    let live = LiveExecutions::from_context(&ctx);
    let _turn = live.commit_turn(application.id, &build.commit_sha).await;
    let permit = live.builder_slot(probe_id).acquire_owned().await;
    let Ok(current) = read(&ctx, id).await else {
        return;
    };
    let started = Instant::now();
    let began = backoff::retry("começar a compilação", id, backoff::PERSISTENT, || {
        super::start_running(&ctx.db, id)
    })
    .await;
    if !matches!(began, Ok(true)) {
        return;
    }
    publish(&ctx, id).await;

    let mut console: BuildConsole = Console::new(&ctx, BuildSink { id }, None);
    // O cancelamento vai até o agente (o `buildx` é encerrado) e `run` só
    // volta depois disso: a vaga do builder não é liberada antes da hora.
    let result = run(&ctx, &application, &current, probe_id, &mut console, &token).await;
    drop(permit);
    let elapsed = i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX);
    match result {
        Ok(produced) => {
            if token.is_cancelled() {
                console.flush().await;
                return;
            }
            console
                .line(format!("✔ Compilação concluída em {}s", elapsed / 1000))
                .await;
            console.flush().await;
            if finish(
                &ctx,
                id,
                &[BuildStatus::Running],
                BuildStatus::Succeeded,
                None,
                Some((produced.images, elapsed)),
            )
            .await
            {
                let opened = backoff::retry(
                    "abrir os deploys da compilação",
                    id,
                    backoff::BRIEF,
                    || open_deploys(&ctx, &application, &current, produced.build_id),
                )
                .await;
                if let Err(error) = opened {
                    deploys_not_opened(&ctx, id, &error, &mut console).await;
                }
            }
        }
        Err(error) => {
            let cancelled = token.is_cancelled();
            if !cancelled {
                console.line(format!("✖ {error}")).await;
            }
            console.flush().await;
            if !cancelled
                && finish(
                    &ctx,
                    id,
                    &[BuildStatus::Running],
                    BuildStatus::Failed,
                    Some(error.to_string()),
                    Some((Vec::new(), elapsed)),
                )
                .await
            {
                if let Ok(build) = super::find(&ctx.db, id).await {
                    if let Ok(view) = super::view(&ctx.db, &build).await {
                        crate::deploys::notify::send_build_failed(&ctx, &view).await;
                    }
                }
            }
        }
    }
}

/// Compilou, mas ninguém vai publicar: sem isto a compilação fica verde e o
/// operador só descobre que nada subiu olhando o servidor.
async fn deploys_not_opened(
    ctx: &AppContext,
    id: i64,
    error: &AppError,
    console: &mut BuildConsole,
) {
    let message = format!(
        "A imagem está pronta, mas os deploys não foram abertos: {error}. Publique esta versão à mão"
    );
    console.line(format!("✖ {message}")).await;
    console.flush().await;
    if let Err(error) = super::set_error(&ctx.db, id, &message).await {
        tracing::warn!(build = id, %error, "o aviso da compilação não foi gravado");
    }
    publish(ctx, id).await;
    if let Ok(build) = super::find(&ctx.db, id).await {
        if let Ok(view) = super::view(&ctx.db, &build).await {
            crate::deploys::notify::send_deploys_not_opened(ctx, &view).await;
        }
    }
}

async fn finish(
    ctx: &AppContext,
    id: i64,
    from: &[BuildStatus],
    status: BuildStatus,
    error: Option<String>,
    result: Option<(Vec<StoredImage>, i64)>,
) -> bool {
    let changed = backoff::retry(
        "gravar o fim da compilação",
        id,
        backoff::PERSISTENT,
        || super::finish_status(&ctx.db, id, from, status, error.clone(), result.clone()),
    )
    .await
    .unwrap_or(false);
    if changed {
        publish(ctx, id).await;
        super::super::events::publish_updated(ctx);
    }
    changed
}

/// O que uma compilação entrega.
struct Produced {
    images: Vec<StoredImage>,
    /// Quem compilou: ela mesma ou a anterior do mesmo commit.
    build_id: i64,
}

/// As imagens que outra compilação deste commit já guardou, com a tag do ref
/// desta apontada para elas.
async fn reuse_finished(
    ctx: &AppContext,
    application: &deploy_applications::Model,
    build: &deploy_builds::Model,
    console: &mut BuildConsole,
) -> AppResult<Option<Produced>> {
    let Some(finished) = reuse::finished_build(ctx, application, build).await? else {
        return Ok(None);
    };
    console
        .line(format!(
            "✔ Este commit já foi compilado (compilação #{}): as imagens guardadas serão usadas",
            finished.build_id
        ))
        .await;
    let store = image_store(ctx)?;
    let aliases: Vec<String> = ref_tag(build).into_iter().collect();
    for image in &finished.images {
        store
            .retag(ctx, &image.repository, &image.tag, &aliases)
            .await?;
    }
    Ok(Some(Produced {
        images: finished.images,
        build_id: finished.build_id,
    }))
}

/// A tag móvel do ref compilado (`main`).
fn ref_tag(build: &deploy_builds::Model) -> Option<String> {
    build
        .reference
        .as_deref()
        .and_then(parse_ref)
        .and_then(|reference| tag_for(reference.name()))
}

async fn run(
    ctx: &AppContext,
    application: &deploy_applications::Model,
    build: &deploy_builds::Model,
    probe_id: i64,
    console: &mut BuildConsole,
    cancel: &CancellationToken,
) -> AppResult<Produced> {
    console
        .line(format!(
            "▶ {} — commit {}{}",
            application.name,
            short_sha(&build.commit_sha),
            build
                .reference
                .as_deref()
                .map(|reference| format!(" ({reference})"))
                .unwrap_or_default()
        ))
        .await;
    if let Some(ready) = reuse_finished(ctx, application, build, console).await? {
        return Ok(ready);
    }
    let store = image_store(ctx)?;
    let host = hosts::resolve(ctx, HostKey::agent(probe_id))?;
    let request = request_of(
        application,
        build,
        access::git_token(&ctx.db, application).await?,
        secrets::reveal_all(&ctx.db, application.id).await?,
    );
    request
        .validate()
        .map_err(|error| AppError::validation(error.to_string()))?;

    let (events, mut received) = mpsc::unbounded_channel::<BuildChunk>();
    let images = host.images.clone();
    let ask = request.clone();
    let stop = cancel.clone();
    let task = tokio::spawn(async move { images.build_images(&ask, events, stop).await });
    let mut flush_tick = tokio::time::interval(PUBLISH_EVERY);
    flush_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    flush_tick.tick().await;
    loop {
        tokio::select! {
            chunk = received.recv() => match chunk {
                Some(BuildChunk::Stage { stage, image }) => {
                    if let Some(image) = &image {
                        console.line(format!("── {image} ──")).await;
                    }
                    console.stage((stage, image)).await;
                }
                Some(BuildChunk::Line { text }) => console.line(text).await,
                None => break,
            },
            _ = flush_tick.tick() => {
                console.flush_pending();
            }
        }
    }
    let outcome = task
        .await
        .map_err(|_| DockerError::Engine)
        .and_then(|result| result)
        .map_err(|error| AppError::validation(error.to_string()))?;

    let alias = ref_tag(build);
    let tags: Vec<String> = std::iter::once(build.commit_sha.clone())
        .chain(alias.clone())
        .collect();
    let origin = ImageOrigin {
        source: OriginKind::Build,
        repository: application.repository.clone(),
        commit: outcome.commit.clone(),
        reference: build.reference.clone(),
        build_id: Some(build.id),
        agent: Some(host.key.to_string()),
        triggered_by: build.triggered_by.clone(),
        at: Utc::now().to_rfc3339(),
    };
    let mut stored = Vec::with_capacity(outcome.artifacts.len());
    for artifact in &outcome.artifacts {
        if cancel.is_cancelled() {
            return Err(AppError::conflict("Compilação cancelada"));
        }
        console
            .stage((BuildStage::Store, Some(artifact.image.clone())))
            .await;
        let repository = repository_for(&application.slug, &artifact.image);
        let kept = reuse::stored_by_build(
            ctx,
            store.as_ref(),
            &application.repository,
            &repository,
            &build.commit_sha,
        )
        .await?;
        let (digest, bytes) = if let Some(kept) = kept {
            console
                .line(format!(
                    "{} deste commit já estava no registry: a guardada é mantida",
                    artifact.image
                ))
                .await;
            store
                .retag(ctx, &repository, &build.commit_sha, alias.as_slice())
                .await?;
            kept
        } else {
            console
                .line(format!(
                    "Guardando {} no registry ({})…",
                    artifact.image,
                    human_bytes(artifact.bytes)
                ))
                .await;
            let archive = host
                .images
                .open_artifact(artifact.artifact)
                .await
                .map_err(|error| AppError::service_unavailable(error.to_string()))?;
            let digest = store
                .ingest(ctx, &repository, application.id, &tags, archive, &origin)
                .await?;
            let bytes = store
                .find(ctx, &repository, &build.commit_sha)
                .await?
                .map_or(0, |(_, bytes)| bytes);
            (digest, bytes)
        };
        console
            .line(format!(
                "✔ {repository}:{} ({})",
                short_sha(&build.commit_sha),
                short_digest(&digest)
            ))
            .await;
        stored.push(StoredImage {
            name: artifact.image.clone(),
            repository,
            tag: build.commit_sha.clone(),
            digest,
            bytes,
        });
    }

    console.stage((BuildStage::Scan, None)).await;
    for image in &stored {
        let verdict = store
            .verdict(ctx, &image.repository, &image.tag, application.id)
            .await?;
        let line = match verdict.status {
            ScanStatus::Done if verdict.critical + verdict.high == 0 => format!(
                "✔ {}: nenhuma vulnerabilidade crítica ou alta ({} média(s), {} baixa(s))",
                image.name, verdict.medium, verdict.low
            ),
            ScanStatus::Done => format!(
                "⚠ {}: {} crítica(s), {} alta(s) — {}",
                image.name,
                verdict.critical,
                verdict.high,
                verdict
                    .top
                    .iter()
                    .take(3)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            ScanStatus::NoSbom => format!("⚠ {}: sem lista de pacotes para analisar", image.name),
            _ => format!(
                "⚠ {}: a análise não concluiu (a base de vulnerabilidades está indisponível)",
                image.name
            ),
        };
        console.line(line).await;
    }
    Ok(Produced {
        images: stored,
        build_id: build.id,
    })
}

/// Os deploys dos alvos que acompanham o ref compilado.
async fn open_deploys(
    ctx: &AppContext,
    application: &deploy_applications::Model,
    build: &deploy_builds::Model,
    produced_by: i64,
) -> AppResult<()> {
    let Some(reference) = build.reference.as_deref().and_then(parse_ref) else {
        return Ok(());
    };
    let revision = Revision {
        commit_sha: build.commit_sha.clone(),
        commit_message: build.commit_message.clone(),
        reference: Some(reference.name().to_string()),
        image_tag: build.commit_sha.clone(),
        build_id: Some(produced_by),
    };
    webhook::request_revision(
        ctx,
        application,
        &reference,
        &revision,
        build.triggered_by.clone(),
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ref_gravado_vira_branch_ou_tag() {
        assert_eq!(
            parse_ref("refs/heads/main"),
            Some(GitRef::Branch("main".into()))
        );
        assert_eq!(
            parse_ref("refs/tags/v1.2"),
            Some(GitRef::Tag("v1.2".into()))
        );
        assert_eq!(parse_ref("main"), Some(GitRef::Branch("main".into())));
        assert_eq!(parse_ref("refs/pull/3/head"), None);
    }
}
