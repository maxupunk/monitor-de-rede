//! A execução de um deploy já marcado como `running`: backup, agente e, se
//! preciso, o rollback.
//!
//! ## O agente caiu no meio
//!
//! O agente não para um deploy porque o canal caiu: a central espera ele
//! voltar e **reenvia a mesma revisão** — ele aplica um deploy por projeto de
//! cada vez, e repetir a revisão que já está no ar não muda nada. Se ele não
//! volta no prazo, o resultado é desconhecido e a central não tenta o
//! rollback: desfazer às cegas poderia derrubar uma versão que subiu.
//!
//! ## Rollback
//!
//! Quando a versão nova não fica saudável e o alvo tem `auto_rollback`, a
//! central pede ao agente **outro deploy**: o commit, a tag e o `.env` da
//! versão que estava no ar. As imagens dela ainda estão no disco (a limpeza
//! só roda depois de um sucesso e guarda as últimas N), então a volta não
//! depende do registry. Só há o que voltar se a falha veio depois de o agente
//! mexer nos containers; antes disso, no máximo os arquivos da stack mudaram,
//! e são eles que a central restaura.
//!
//! O que o rollback **não** desfaz é o banco: se a versão nova rodou
//! migrations, o esquema ficou à frente. O deploy termina `rolled_back` com
//! esse aviso escrito, e a tela oferece a cópia feita antes (quando o alvo
//! tem backup configurado) para restaurar.

use std::time::{Duration, Instant};

use loco_rs::app::AppContext;
use tokio::sync::mpsc;

use agent_protocol::docker::stacks::{
    GitSource, RegistryAuth, Secret, StackChunk, StackDeployOutcome, StackDeployRequest, StackStage,
};
use netmonitor_core::{
    agents::{hub::AgentHub, HostKey},
    models::{deploy_applications, deploy_runs, deploy_targets},
    shared::errors::{AppError, AppResult},
};

use super::{
    access,
    applications::{self, compose_files_of, repository_url},
    console::{human_bytes, Console, ConsoleSink, PUBLISH_EVERY},
    env_versions, events,
    notify::{self, Moment},
    orchestrator::AGENT_PATIENCE,
    runs::{self, Change},
    short_sha, DeployStage, RunStatus,
};
use crate::{
    backoff,
    databases::backups,
    deploys::images::{image_store, repository_for, OriginKind, VulnerabilityPolicy},
    docker::{
        builds::{oci_architecture, read_report, ImageImportRequest},
        hosts, DockerError,
    },
    dtos::deploys::{BuildImage, Builder},
};

/// Linhas do console vão à tela em lotes, no máximo a cada intervalo.
/// O console de um deploy: o log e a etapa do `deploy_runs`.
struct RunSink {
    run_id: i64,
}

#[async_trait::async_trait]
impl ConsoleSink for RunSink {
    type Stage = DeployStage;

    fn publish(&self, ctx: &AppContext, lines: Vec<String>) {
        events::publish_lines(ctx, self.run_id, lines);
    }

    async fn save(&self, ctx: &AppContext, text: &str) {
        if let Err(error) = runs::save_log(&ctx.db, self.run_id, text).await {
            tracing::warn!(run_id = self.run_id, %error, "log do deploy não foi gravado");
        }
    }

    async fn stage(&self, ctx: &AppContext, stage: DeployStage) {
        if let Err(error) = runs::set_stage(&ctx.db, self.run_id, stage).await {
            tracing::warn!(run_id = self.run_id, %error, "etapa do deploy não foi gravada");
        }
        events::publish_run(ctx, self.run_id).await;
    }
}

type RunConsole = Console<RunSink>;

fn console_for(ctx: &AppContext, run: &deploy_runs::Model) -> RunConsole {
    Console::new(ctx, RunSink { run_id: run.id }, run.log.as_deref())
}

struct Plan {
    application: deploy_applications::Model,
    target: deploy_targets::Model,
    registry: Option<RegistryAuth>,
    /// As imagens vêm do registry da central, entregues pelo canal (ADR 023).
    from_central: bool,
}

/// Monta o pedido de uma revisão (commit, tag e versão do `.env`). O token do
/// Git é pedido a cada entrega: o do GitHub App vale uma hora, e entre a
/// primeira tentativa e o rollback podem passar o backup e a espera do agente.
async fn request_for(
    ctx: &AppContext,
    plan: &Plan,
    run: &deploy_runs::Model,
) -> AppResult<StackDeployRequest> {
    let env_file = match run.env_version_id {
        Some(id) => Some(Secret::new(env_versions::reveal(
            &env_versions::find(&ctx.db, id).await?,
        )?)),
        None => None,
    };
    Ok(StackDeployRequest {
        project: plan.target.project.clone(),
        source: GitSource {
            repository_url: repository_url(&plan.application.repository),
            commit: run.commit_sha.clone(),
            token: access::git_token(&ctx.db, &plan.application)
                .await?
                .map(Secret::new),
        }
        .into(),
        compose_files: compose_files_of(&plan.application),
        env_file,
        image_tag_variable: plan.application.image_tag_variable.clone(),
        image_tag: run.image_tag.clone(),
        registry: if plan.from_central {
            None
        } else {
            plan.registry.clone()
        },
        wait_timeout_secs: u32::try_from(plan.target.wait_timeout_secs).unwrap_or(180),
        keep_images: u32::try_from(plan.target.keep_images).unwrap_or(3),
        pull: !plan.from_central,
    })
}

async fn plan(ctx: &AppContext, run: &deploy_runs::Model) -> AppResult<Plan> {
    let target = applications::find_target(&ctx.db, run.target_id).await?;
    let application = applications::find(&ctx.db, run.application_id).await?;
    Ok(Plan {
        registry: access::registry_auth(&ctx.db, &application).await?,
        from_central: Builder::parse(&application.builder) == Builder::Netmonitor,
        application,
        target,
    })
}

/// Até onde o deploy chegou no servidor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Reach {
    /// Nada mudou.
    Nothing,
    /// Arquivos da stack, `.env` ou imagens baixadas: os containers no ar são
    /// os de antes.
    Files,
    /// O `up` começou: os containers podem ter sido trocados.
    Containers,
}

impl Reach {
    const fn of(stage: StackStage) -> Self {
        match stage {
            StackStage::Sync | StackStage::Env | StackStage::Pull => Self::Files,
            StackStage::Start | StackStage::Prune => Self::Containers,
        }
    }
}

/// Uma entrega que não deu certo.
#[derive(Debug)]
struct Failure {
    message: String,
    reach: Reach,
    /// O agente recebeu o pedido e sumiu: ninguém sabe como terminou.
    unknown: bool,
}

/// Quanto insistir com um agente que cai no meio.
#[derive(Debug, Clone, Copy)]
struct Patience {
    /// Espera somada pelo agente.
    wait: Duration,
    /// Um deploy que derruba o próprio agente não pode ser reenviado para
    /// sempre.
    resends: u32,
}

impl Patience {
    fn standard() -> Self {
        Self {
            wait: AGENT_PATIENCE.to_std().unwrap_or_default(),
            resends: 3,
        }
    }
}

/// Leva uma revisão ao agente, reenviando se ele cair e voltar.
async fn deliver(
    ctx: &AppContext,
    plan: &Plan,
    revision: &deploy_runs::Model,
    console: &mut RunConsole,
    patience: Patience,
) -> Result<StackDeployOutcome, Failure> {
    let mut progress = Progress {
        reach: Reach::Nothing,
        sent: false,
    };
    deliver_tracked(ctx, plan, revision, console, patience, &mut progress)
        .await
        .map_err(|error| match error {
            DeliveryError::Refused(message) => Failure {
                message,
                reach: progress.reach,
                unknown: false,
            },
            DeliveryError::AgentLost if progress.sent => Failure {
                message: "O agente se desconectou durante o deploy e a central não soube como ele \
                          terminou: resultado desconhecido, confira a stack no servidor"
                    .into(),
                reach: progress.reach,
                unknown: true,
            },
            DeliveryError::AgentLost => Failure {
                message: "O agente se desconectou antes de receber o deploy e não voltou a tempo"
                    .into(),
                reach: progress.reach,
                unknown: false,
            },
        })
}

/// O que já aconteceu no servidor, somando as tentativas.
struct Progress {
    reach: Reach,
    sent: bool,
}

enum DeliveryError {
    Refused(String),
    AgentLost,
}

impl From<AppError> for DeliveryError {
    fn from(error: AppError) -> Self {
        Self::Refused(error.to_string())
    }
}

async fn deliver_tracked(
    ctx: &AppContext,
    plan: &Plan,
    revision: &deploy_runs::Model,
    console: &mut RunConsole,
    patience: Patience,
    progress: &mut Progress,
) -> Result<StackDeployOutcome, DeliveryError> {
    let probe_id = plan
        .target
        .probe_id
        .ok_or_else(|| DeliveryError::Refused("O agente deste alvo foi removido".into()))?;
    let hub = AgentHub::from_context(ctx)?;
    let mut left = patience.wait;
    let mut resends = patience.resends;
    loop {
        let session = match hub.get(probe_id) {
            Some(session) => session,
            None => {
                console
                    .line("⚠ Agente desconectado: esperando ele voltar…")
                    .await;
                console.flush().await;
                let waiting = Instant::now();
                let session = hub
                    .wait_for(probe_id, left)
                    .await
                    .ok_or(DeliveryError::AgentLost)?;
                left = left.saturating_sub(waiting.elapsed());
                console.line("✔ Agente de volta").await;
                session
            }
        };
        let error = match attempt(ctx, plan, revision, probe_id, console, progress).await {
            Ok(outcome) => return Ok(outcome),
            Err(error) => error,
        };
        // Com o canal de pé, a resposta é do agente. Com ele caído, o erro só
        // diz que a central parou de ouvir.
        if !session.is_closed() {
            return Err(error.into());
        }
        if progress.sent {
            // O que ele fez sem a central ver conta como feito.
            progress.reach = Reach::Containers;
        }
        if resends == 0 {
            return Err(DeliveryError::AgentLost);
        }
        resends -= 1;
        console
            .line("⚠ O canal com o agente caiu: a mesma versão será reenviada")
            .await;
    }
}

/// Uma tentativa: as imagens (se vêm da central), o pedido, e as etapas e
/// linhas repassadas ao console.
async fn attempt(
    ctx: &AppContext,
    plan: &Plan,
    revision: &deploy_runs::Model,
    probe_id: i64,
    console: &mut RunConsole,
    progress: &mut Progress,
) -> AppResult<StackDeployOutcome> {
    let request = request_for(ctx, plan, revision).await?;
    let host = hosts::resolve(ctx, HostKey::agent(probe_id))?;
    if plan.from_central {
        console.stage(DeployStage::Image).await;
        ensure_images(ctx, plan, &host, probe_id, &request.image_tag, console).await?;
    }
    let (events, mut received) = mpsc::unbounded_channel::<StackChunk>();
    let stacks = host.stacks.clone();
    progress.sent = true;
    let task = tokio::spawn(async move { stacks.deploy_stack(&request, events).await });
    let mut flush_tick = tokio::time::interval(PUBLISH_EVERY);
    flush_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    flush_tick.tick().await;
    loop {
        tokio::select! {
            chunk = received.recv() => match chunk {
                Some(StackChunk::Stage { stage }) => {
                    progress.reach = progress.reach.max(Reach::of(stage));
                    console.stage(stage.into()).await;
                }
                Some(StackChunk::Line { text }) => console.line(text).await,
                None => break,
            },
            _ = flush_tick.tick() => {
                console.flush_pending();
            }
        }
    }
    task.await
        .map_err(|_| DockerError::Engine)
        .and_then(|result| result)
        .map_err(|error| AppError::validation(error.to_string()))
}

/// O nome que a imagem tem no host: o `image:` do compose com a tag.
fn host_reference(image: &BuildImage, tag: &str) -> Option<String> {
    image
        .reference
        .as_ref()
        .map(|reference| format!("{reference}:{tag}"))
}

/// Entrega ao host, pelo canal, as imagens da versão que ele ainda não tem
/// (ADR 022 RF-10). A que já está lá (rollback, segunda tentativa) não
/// trafega de novo.
async fn ensure_images(
    ctx: &AppContext,
    plan: &Plan,
    host: &hosts::DockerHost,
    probe_id: i64,
    tag: &str,
    console: &mut RunConsole,
) -> AppResult<()> {
    let store = image_store(ctx)?;
    let architecture = AgentHub::from_context(ctx)?
        .get(probe_id)
        .map(|session| oci_architecture(&session.hello.arch))
        .unwrap_or_else(|| "amd64".to_string());
    for image in applications::images_of(&plan.application) {
        let Some(reference) = host_reference(&image, tag) else {
            return Err(AppError::validation(format!(
                "A imagem {} não tem o nome do image: do compose",
                image.name
            )));
        };
        if host.engine.inspect_image_raw(&reference).await.is_ok() {
            console
                .line(format!("✔ {reference} já está no servidor"))
                .await;
            continue;
        }
        let repository = repository_for(&plan.application.slug, &image.name);
        let Some((_, bytes)) = store.find(ctx, &repository, tag).await? else {
            return Err(AppError::not_found(format!(
                "A imagem {repository}:{} não está no registry: compile esta versão antes",
                short_sha(tag)
            )));
        };
        console
            .line(format!(
                "Enviando {} ao servidor ({})…",
                image.name,
                human_bytes(u64::try_from(bytes).unwrap_or(0))
            ))
            .await;
        let mut stream = host
            .images
            .open_import(&ImageImportRequest {
                references: vec![reference.clone()],
            })
            .await
            .map_err(|error| AppError::service_unavailable(error.to_string()))?;
        store
            .deliver(
                ctx,
                &repository,
                tag,
                &architecture,
                &reference,
                &mut stream,
            )
            .await?;
        let report = read_report(&mut stream)
            .await
            .map_err(|error| AppError::service_unavailable(error.to_string()))?;
        if let Some(error) = report.error {
            return Err(AppError::validation(format!(
                "O servidor não carregou {reference}: {error}"
            )));
        }
        console.line(format!("✔ {reference} carregada")).await;
    }
    Ok(())
}

/// A política do alvo para a imagem desta versão: vulnerabilidades e origem
/// (ADR 022 RF-27/28). Barra antes de qualquer efeito no servidor.
async fn verify_images(
    ctx: &AppContext,
    plan: &Plan,
    run: &deploy_runs::Model,
    console: &mut RunConsole,
) -> AppResult<()> {
    let policy = VulnerabilityPolicy::parse(&plan.target.vulnerability_policy);
    let store = image_store(ctx)?;
    for image in applications::images_of(&plan.application) {
        let repository = repository_for(&plan.application.slug, &image.name);
        if plan.target.require_provenance {
            let origin = store.provenance(ctx, &repository, &run.image_tag).await?;
            let known = origin.as_ref().is_some_and(|origin| {
                OriginKind::trusted_for(origin, &plan.application.repository)
            });
            if !known {
                return Err(AppError::validation(format!(
                    "A imagem {} não tem origem conhecida (compilada pela central a partir de {}): o alvo exige proveniência",
                    image.name, plan.application.repository
                )));
            }
        }
        let verdict = store
            .verdict(ctx, &repository, &run.image_tag, plan.application.id)
            .await?;
        if let Some(reason) = policy.blocks(&verdict) {
            return Err(AppError::validation(format!("{}: {reason}", image.name)));
        }
        if verdict.critical + verdict.high > 0 {
            console
                .line(format!(
                    "⚠ {}: {} crítica(s) e {} alta(s) — a política do alvo só avisa",
                    image.name, verdict.critical, verdict.high
                ))
                .await;
        }
    }
    Ok(())
}

/// Como o deploy terminou.
struct Ending {
    status: RunStatus,
    error: Option<String>,
    moment: Moment,
}

impl Ending {
    const fn failed(error: String) -> Self {
        Self {
            status: RunStatus::Failed,
            error: Some(error),
            moment: Moment::Failed,
        }
    }
}

/// Executa o deploy e grava o fim. Nunca entra em pânico nem devolve erro:
/// tudo vira estado e log do próprio deploy.
pub async fn execute(ctx: AppContext, run_id: i64) {
    let ending = match runs::find(&ctx.db, run_id).await {
        Ok(run) => {
            let mut console = console_for(&ctx, &run);
            let ending = match run_deploy(&ctx, &run, &mut console, Patience::standard()).await {
                Ok(ending) => ending,
                Err(error) => {
                    console.line(format!("✖ {error}")).await;
                    Ending::failed(error.to_string())
                }
            };
            console.flush().await;
            ending
        }
        Err(error) => {
            tracing::warn!(run_id, %error, "deploy sumiu antes de executar");
            return;
        }
    };
    let recorded = backoff::retry(
        "gravar o fim do deploy",
        run_id,
        backoff::PERSISTENT,
        || {
            runs::transition(
                &ctx.db,
                run_id,
                &[RunStatus::Running],
                ending.status,
                Change {
                    stage: Some(None),
                    error: Some(ending.error.clone()),
                    finished: true,
                    ..Change::default()
                },
            )
        },
    )
    .await;
    events::publish_run(&ctx, run_id).await;
    events::publish_updated(&ctx);
    // Só quem gravou o fim avisa: se outro caminho encerrou o deploy antes, o
    // aviso daqui contaria uma história diferente da que está na tela.
    if matches!(recorded, Ok(true)) {
        if let Ok(run) = runs::find(&ctx.db, run_id).await {
            if let Ok(view) = events::view(&ctx.db, &run).await {
                notify::send(&ctx, ending.moment, &view).await;
            }
        }
    }
    super::orchestrator::kick();
}

async fn run_deploy(
    ctx: &AppContext,
    run: &deploy_runs::Model,
    console: &mut RunConsole,
    patience: Patience,
) -> AppResult<Ending> {
    let plan = plan(ctx, run).await?;
    let previous = runs::live(&ctx.db, run.target_id).await?;
    console
        .line(format!(
            "▶ {} em {} — versão #{} (imagem :{})",
            plan.application.name,
            plan.target.name,
            short_sha(&run.commit_sha),
            run.image_tag
        ))
        .await;

    if plan.from_central {
        console.stage(DeployStage::Image).await;
        verify_images(ctx, &plan, run, console).await?;
    }

    let mut backed_up = false;
    if let Some(connection_id) = plan.target.backup_connection_id {
        console.stage(DeployStage::Backup).await;
        console.line("Backup do banco antes de atualizar…").await;
        match backups::backup_before_deploy(ctx, connection_id).await {
            Ok(ids) => {
                if let Some(first) = ids.first() {
                    runs::set_backup(&ctx.db, run.id, *first).await?;
                }
                console
                    .line(format!("✔ Backup concluído ({} cópia(s))", ids.len()))
                    .await;
                backed_up = true;
            }
            Err(error) => {
                return Err(AppError::validation(format!(
                    "O backup antes do deploy falhou e nada foi alterado: {error}"
                )));
            }
        }
    }

    let failure = match deliver(ctx, &plan, run, console, patience).await {
        Ok(outcome) => {
            console
                .line(format!(
                    "✔ No ar: commit {} — {} serviço(s) de pé",
                    short_sha(&outcome.commit),
                    outcome.services.len()
                ))
                .await;
            return Ok(Ending {
                status: RunStatus::Succeeded,
                error: None,
                moment: Moment::Succeeded,
            });
        }
        Err(error) => error,
    };
    console.line(format!("✖ {}", failure.message)).await;
    if failure.unknown {
        return Ok(Ending::failed(failure.message));
    }
    if failure.reach == Reach::Nothing {
        return Ok(Ending::failed(format!(
            "{}. Nada foi alterado no servidor",
            failure.message
        )));
    }

    let Some(previous) = previous.filter(|previous| {
        plan.target.auto_rollback
            && (previous.commit_sha != run.commit_sha
                || previous.image_tag != run.image_tag
                || previous.env_version_id != run.env_version_id)
    }) else {
        return Ok(Ending::failed(failure.message));
    };
    Ok(go_back(ctx, &plan, &previous, failure, backed_up, console, patience).await)
}

/// Leva o servidor de volta à versão anterior: os containers, se a nova chegou
/// a trocá-los, ou só os arquivos da stack.
async fn go_back(
    ctx: &AppContext,
    plan: &Plan,
    previous: &deploy_runs::Model,
    failure: Failure,
    backed_up: bool,
    console: &mut RunConsole,
    patience: Patience,
) -> Ending {
    let version = short_sha(&previous.commit_sha);
    let touched = failure.reach == Reach::Containers;
    let failure = failure.message;
    console.stage(DeployStage::Rollback).await;
    console.pinned = true;
    console
        .line(if touched {
            format!("── Voltando para a versão anterior #{version} ──")
        } else {
            format!("── Restaurando os arquivos da versão no ar #{version} ──")
        })
        .await;
    match deliver(ctx, plan, previous, console, patience).await {
        Ok(_) if touched => {
            console.line("✔ Versão anterior de volta ao ar").await;
            let database_note = if backed_up {
                " Se a versão nova mexeu no banco (migrations), ele pode estar à frente da \
                 restaurada: a cópia feita antes do deploy está disponível para restaurar."
            } else {
                " Se a versão nova mexeu no banco (migrations), ele pode estar à frente da \
                 restaurada."
            };
            Ending {
                status: RunStatus::RolledBack,
                error: Some(format!(
                    "{failure}. A versão #{version} voltou ao ar.{database_note}"
                )),
                moment: Moment::RolledBack,
            }
        }
        Ok(_) => {
            console.line("✔ Arquivos restaurados").await;
            Ending::failed(format!(
                "{failure}. Os containers não chegaram a ser trocados: a versão #{version} \
                 continua no ar, e os arquivos dela foram restaurados"
            ))
        }
        Err(error) => {
            let error = error.message;
            console.line(format!("✖ {error}")).await;
            Ending::failed(if touched {
                format!("{failure}. O rollback para #{version} também falhou: {error}")
            } else {
                format!(
                    "{failure}. Os containers não chegaram a ser trocados, mas os arquivos da \
                     versão #{version} não foram restaurados: {error}"
                )
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use agent_protocol::policy::Permission;

    use super::*;
    use crate::deploys::testing::*;

    const PREVIOUS: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    const QUICK: Patience = Patience {
        wait: Duration::from_millis(400),
        resends: 3,
    };

    /// Um alvo com a versão `PREVIOUS` no ar e um deploy de `COMMIT_A` rodando.
    async fn scene(steps: Vec<Step>) -> (AppContext, deploy_runs::Model, FakeAgent) {
        let ctx = test_ctx().await;
        let agent = insert_agent(&ctx, "srv").await;
        let app = insert_app(&ctx, "App", "app").await;
        let app = built_by_github(&ctx, app).await;
        let target = insert_target(&ctx, app.id, agent.id, "Prod", "app", false).await;
        let live = insert_run(&ctx, app.id, target.id, RunStatus::Succeeded, None).await;
        at_commit(&ctx, live, PREVIOUS).await;
        let run = insert_run(&ctx, app.id, target.id, RunStatus::Running, None).await;
        let fake = FakeAgent::connect(&ctx, agent.id, vec![Permission::Deploy], steps).await;
        (ctx, run, fake)
    }

    async fn ending_of(ctx: &AppContext, run: &deploy_runs::Model) -> (Ending, String) {
        let mut console = console_for(ctx, run);
        let ending = run_deploy(ctx, run, &mut console, QUICK)
            .await
            .expect("vira estado");
        let error = ending.error.clone().unwrap_or_default();
        (ending, error)
    }

    #[tokio::test]
    async fn agente_que_cai_e_volta_recebe_a_mesma_revisao() {
        let (ctx, run, agent) = scene(vec![
            Step::drops(&[StackStage::Sync]),
            Step::succeeds(&[StackStage::Sync, StackStage::Start]),
        ])
        .await;
        let (ending, _) = ending_of(&ctx, &run).await;
        assert_eq!(ending.status, RunStatus::Succeeded);
        assert_eq!(agent.commits(), vec![COMMIT_A, COMMIT_A]);
    }

    #[tokio::test]
    async fn agente_que_nao_volta_deixa_o_resultado_desconhecido_sem_rollback() {
        let (ctx, run, agent) = scene(vec![Step::drops(&[StackStage::Start])]).await;
        let (ending, error) = ending_of(&ctx, &run).await;
        assert_eq!(ending.status, RunStatus::Failed);
        assert!(error.contains("resultado desconhecido"), "{error}");
        assert_eq!(agent.commits(), vec![COMMIT_A], "nenhum rollback às cegas");
    }

    #[tokio::test]
    async fn deploy_que_derruba_o_agente_nao_e_reenviado_para_sempre() {
        let steps = (0..10).map(|_| Step::drops(&[StackStage::Start])).collect();
        let (ctx, run, agent) = scene(steps).await;
        let (ending, error) = ending_of(&ctx, &run).await;
        assert_eq!(ending.status, RunStatus::Failed);
        assert!(error.contains("resultado desconhecido"), "{error}");
        assert_eq!(agent.commits().len(), 1 + 3);
    }

    #[tokio::test]
    async fn falha_antes_de_tocar_no_servidor_nao_faz_rollback() {
        let (ctx, run, agent) = scene(vec![Step::fails(&[], "projeto protegido")]).await;
        let (ending, error) = ending_of(&ctx, &run).await;
        assert_eq!(ending.status, RunStatus::Failed);
        assert!(error.contains("projeto protegido"), "{error}");
        assert!(error.contains("Nada foi alterado"), "{error}");
        assert_eq!(agent.commits().len(), 1);
    }

    #[tokio::test]
    async fn falha_no_pull_restaura_os_arquivos_sem_dizer_que_voltou_ao_ar() {
        let (ctx, run, agent) = scene(vec![
            Step::fails(&[StackStage::Sync, StackStage::Pull], "imagem ausente"),
            Step::succeeds(&[StackStage::Sync, StackStage::Start]),
        ])
        .await;
        let (ending, error) = ending_of(&ctx, &run).await;
        assert_eq!(ending.status, RunStatus::Failed);
        assert!(error.contains("arquivos dela foram restaurados"), "{error}");
        assert!(!error.contains("voltou ao ar"), "{error}");
        assert_eq!(agent.commits(), vec![COMMIT_A, PREVIOUS]);
    }

    #[tokio::test]
    async fn falha_no_start_volta_a_versao_e_guarda_os_dois_erros() {
        let (ctx, run, _agent) = scene(vec![
            Step::fails(&[StackStage::Sync, StackStage::Start], "healthcheck"),
            Step::succeeds(&[StackStage::Start]),
        ])
        .await;
        let (ending, error) = ending_of(&ctx, &run).await;
        assert_eq!(ending.status, RunStatus::RolledBack);
        assert!(error.contains("voltou ao ar"), "{error}");

        let (ctx, run, _agent) = scene(vec![
            Step::fails(&[StackStage::Start], "healthcheck"),
            Step::fails(&[StackStage::Start], "disco cheio"),
        ])
        .await;
        let (ending, error) = ending_of(&ctx, &run).await;
        assert_eq!(ending.status, RunStatus::Failed);
        assert!(
            error.contains("healthcheck") && error.contains("disco cheio"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn o_erro_original_fica_quando_o_pedido_do_rollback_nao_monta() {
        let (ctx, run, _agent) =
            scene(vec![Step::fails(&[StackStage::Start], "healthcheck")]).await;
        // A versão do `.env` da anterior não abre mais (a chave mudou).
        break_env_of_live(&ctx, run.target_id).await;
        let (_, error) = ending_of(&ctx, &run).await;
        assert!(
            error.contains("healthcheck") && error.contains("ENCRYPTION_KEY"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn fim_ja_gravado_por_outro_caminho_nao_e_reescrito() {
        let (ctx, run, _agent) = scene(vec![Step::succeeds(&[StackStage::Start])]).await;
        runs::transition(
            &ctx.db,
            run.id,
            &[RunStatus::Running],
            RunStatus::Failed,
            Change {
                error: Some(Some("encerrado antes".into())),
                finished: true,
                ..Change::default()
            },
        )
        .await
        .expect("encerrado");
        execute(ctx.clone(), run.id).await;
        let run = runs::find(&ctx.db, run.id).await.expect("deploy");
        assert_eq!(runs::status_of(&run), RunStatus::Failed);
        assert_eq!(run.error.as_deref(), Some("encerrado antes"));
    }
}
