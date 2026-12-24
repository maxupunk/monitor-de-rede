//! Aproveitar o que já foi compilado.
//!
//! A tag de um commit no registry é imutável (ADR 022): compilar de novo o
//! mesmo commit produziria outro digest, e guardá-lo seria recusado. Por isso
//! a central nunca recompila o que já tem — usa a imagem guardada.

use loco_rs::app::AppContext;
use sea_orm::{ColumnTrait, QueryFilter, QueryOrder};
use serde_json::Value;

use netmonitor_core::{
    models::{deploy_applications, deploy_builds},
    shared::errors::{AppError, AppResult},
};

use super::{select_without_log, BuildStatus};
use crate::deploys::{
    applications,
    images::{image_store, repository_for, ImageStore, OriginKind, StoredImage},
    short_sha,
};

/// Uma compilação anterior do mesmo commit, com tudo ainda no registry.
#[derive(Debug)]
pub struct Finished {
    pub build_id: i64,
    pub images: Vec<StoredImage>,
}

/// Todas as imagens da aplicação já guardadas com a tag do commit; `None`
/// quando falta alguma.
async fn stored_images(
    ctx: &AppContext,
    application: &deploy_applications::Model,
    commit: &str,
) -> AppResult<Option<Vec<StoredImage>>> {
    let images = applications::images_of(application);
    if images.is_empty() {
        return Ok(None);
    }
    let store = image_store(ctx)?;
    let mut stored = Vec::with_capacity(images.len());
    for image in images {
        let repository = repository_for(&application.slug, &image.name);
        let Some((digest, bytes)) = store.find(ctx, &repository, commit).await? else {
            return Ok(None);
        };
        stored.push(StoredImage {
            name: image.name,
            repository,
            tag: commit.to_string(),
            digest,
            bytes,
        });
    }
    Ok(Some(stored))
}

/// A aplicação tem imagens e falta alguma desta versão no registry?
///
/// # Errors
///
/// Registry.
pub async fn missing_images(
    ctx: &AppContext,
    application: &deploy_applications::Model,
    tag: &str,
) -> AppResult<bool> {
    Ok(!applications::images_of(application).is_empty()
        && stored_images(ctx, application, tag).await?.is_none())
}

/// A compilação que já produziu este commit (por outro ref, em geral). Só vale
/// se o registry ainda guarda exatamente o que ela produziu.
///
/// # Errors
///
/// Banco, registry.
pub async fn finished_build(
    ctx: &AppContext,
    application: &deploy_applications::Model,
    build: &deploy_builds::Model,
) -> AppResult<Option<Finished>> {
    let Some(previous) = select_without_log()
        .filter(deploy_builds::Column::ApplicationId.eq(application.id))
        .filter(deploy_builds::Column::CommitSha.eq(build.commit_sha.as_str()))
        .filter(deploy_builds::Column::Status.eq(BuildStatus::Succeeded.as_str()))
        .filter(deploy_builds::Column::Id.ne(build.id))
        .order_by_desc(deploy_builds::Column::Id)
        .one(&ctx.db)
        .await?
    else {
        return Ok(None);
    };
    let produced: Vec<StoredImage> =
        serde_json::from_value(previous.images.clone()).unwrap_or_default();
    Ok(stored_images(ctx, application, &build.commit_sha)
        .await?
        .filter(|stored| {
            // Pelo nome da imagem: o do repositório muda com o identificador.
            stored.iter().all(|image| {
                produced
                    .iter()
                    .any(|made| made.name == image.name && made.digest == image.digest)
            })
        })
        .map(|images| Finished {
            build_id: previous.id,
            images,
        }))
}

/// A imagem já guardada na tag deste commit, quando foi a própria central que
/// a compilou dele. De outra origem (um `docker push`), não serve: não há como
/// afirmar que é este código.
///
/// # Errors
///
/// Registry.
pub async fn stored_by_build(
    ctx: &AppContext,
    store: &dyn ImageStore,
    source_repository: &str,
    repository: &str,
    commit: &str,
) -> AppResult<Option<(String, i64)>> {
    let Some(found) = store.find(ctx, repository, commit).await? else {
        return Ok(None);
    };
    let ours = store
        .provenance(ctx, repository, commit)
        .await?
        .is_some_and(|origin| {
            OriginKind::of(&origin) == Some(OriginKind::Build)
                && OriginKind::trusted_for(&origin, source_repository)
                && origin
                    .get("commit")
                    .and_then(Value::as_str)
                    .is_some_and(|built| built.eq_ignore_ascii_case(commit))
        });
    Ok(ours.then_some(found))
}

/// Recusa, antes de gastar uma compilação, o pedido manual de um commit cujas
/// imagens já estão todas guardadas.
///
/// # Errors
///
/// `Conflict` com o próximo passo.
pub async fn refuse_if_stored(
    ctx: &AppContext,
    application: &deploy_applications::Model,
    commit: &str,
) -> AppResult<()> {
    if stored_images(ctx, application, commit).await?.is_none() {
        return Ok(());
    }
    Err(AppError::conflict(format!(
        "A versão {} já está compilada e guardada no Registry, e a imagem de um commit não muda. \
         Publique essa versão em Deploys, ou apague-a no Registry para compilar de novo",
        short_sha(commit)
    )))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use sea_orm::{ActiveModelTrait, ConnectionTrait, Set};
    use serde_json::json;

    use super::*;
    use crate::deploys::{
        builds::{self, Ask, BuildTrigger, ManualBuild},
        live::LiveExecutions,
        runs,
        testing::*,
        webhook, RunStatus,
    };
    use crate::dtos::deploys::HookInput;

    const DIGEST: &str = "sha256:abc";

    fn origin(source: &str) -> Value {
        json!({ "source": source, "repository": "acme/app", "commit": COMMIT_A })
    }

    async fn app_with_image(ctx: &AppContext) -> deploy_applications::Model {
        let app = insert_app(ctx, "App", "app").await;
        let mut active: deploy_applications::ActiveModel = app.into();
        active.images = Set(json!([
            { "name": "api", "dockerfile": "Dockerfile", "context": "." }
        ]));
        active.update(&ctx.db).await.expect("imagens")
    }

    /// A compilação da `main` com a imagem que ela guardou.
    async fn built_on_main(
        ctx: &AppContext,
        app: &deploy_applications::Model,
        status: &str,
    ) -> deploy_builds::Model {
        let build = insert_build(ctx, app.id, status, None).await;
        let mut active: deploy_builds::ActiveModel = build.into();
        active.images = Set(json!([StoredImage {
            name: "api".into(),
            repository: "app/api".into(),
            tag: COMMIT_A.into(),
            digest: DIGEST.into(),
            bytes: 1,
        }]));
        active.update(&ctx.db).await.expect("compilação")
    }

    fn push(app: &deploy_applications::Model, reference: &str) -> Ask {
        Ask {
            application_id: app.id,
            reference: Some(reference.into()),
            commit_sha: COMMIT_A.into(),
            commit_message: None,
            trigger: BuildTrigger::Push,
            triggered_by: Some("maxuel".into()),
            delivery_id: None,
            no_cache: false,
        }
    }

    async fn finished(ctx: &AppContext, id: i64) -> deploy_builds::Model {
        for _ in 0..200 {
            let build = builds::find(&ctx.db, id).await.expect("compilação");
            if BuildStatus::parse(&build.status).is_terminal()
                && !LiveExecutions::from_context(ctx).builds(id)
            {
                return build;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("a compilação não terminou");
    }

    #[tokio::test]
    async fn commit_compilado_na_main_publica_a_staging_sem_recompilar() {
        let ctx = test_ctx().await;
        let store = FakeStore::install(&ctx);
        store.put("app/api", COMMIT_A, DIGEST, origin("build"));
        let agent = insert_agent(&ctx, "srv").await;
        let app = app_with_image(&ctx).await;
        let target = insert_target(&ctx, app.id, agent.id, "Homologação", "app", true).await;
        let mut active: netmonitor_core::models::deploy_targets::ActiveModel = target.into();
        active.reference = Set("staging".into());
        let target = active.update(&ctx.db).await.expect("alvo");
        let original = built_on_main(&ctx, &app, "succeeded").await;

        // O mesmo ref não volta à fila.
        let again = builds::request(&ctx, push(&app, "refs/heads/main"))
            .await
            .expect("pedido");
        assert!(again.is_none());

        // Nenhum agente está conectado: se fosse compilar, falharia.
        let build = builds::request(&ctx, push(&app, "refs/heads/staging"))
            .await
            .expect("pedido")
            .expect("outro ref entra na fila");
        let build = finished(&ctx, build.id).await;
        assert_eq!(build.status, "succeeded", "{:?}", build.error);
        assert_eq!(store.digest("app/api", "staging").as_deref(), Some(DIGEST));

        let opened = runs::recent(&ctx.db, Some(target.id), 5)
            .await
            .expect("deploys");
        assert_eq!(opened.len(), 1);
        assert_eq!(opened[0].build_id, Some(original.id));
        assert_eq!(opened[0].commit_sha, COMMIT_A);
    }

    #[tokio::test]
    async fn branch_que_volta_a_um_commit_antigo_publica_de_novo() {
        let ctx = test_ctx().await;
        let store = FakeStore::install(&ctx);
        store.put("app/api", COMMIT_A, DIGEST, origin("build"));
        let agent = insert_agent(&ctx, "srv").await;
        let app = app_with_image(&ctx).await;
        let target = insert_target(&ctx, app.id, agent.id, "Produção", "app", true).await;
        built_on_main(&ctx, &app, "succeeded").await;
        let newer = insert_build(&ctx, app.id, "succeeded", None).await;
        let mut active: deploy_builds::ActiveModel = newer.into();
        active.commit_sha = Set("b".repeat(40));
        active.update(&ctx.db).await.expect("commit novo");
        let live = insert_run(&ctx, app.id, target.id, RunStatus::Succeeded, None).await;
        at_commit(&ctx, live, &"b".repeat(40)).await;

        // `git push --force` devolvendo a main ao commit anterior.
        let build = builds::request(&ctx, push(&app, "refs/heads/main"))
            .await
            .expect("pedido")
            .expect("a branch mudou de commit");

        assert_eq!(finished(&ctx, build.id).await.status, "succeeded");
        let opened = runs::recent(&ctx.db, Some(target.id), 5)
            .await
            .expect("deploys");
        assert_eq!(opened[0].commit_sha, COMMIT_A);
        assert_eq!(opened[0].status, RunStatus::AwaitingApproval.as_str());
    }

    #[tokio::test]
    async fn aviso_do_actions_nao_abre_deploy_do_que_a_central_nao_compilou() {
        let ctx = test_ctx().await;
        let store = FakeStore::install(&ctx);
        let agent = insert_agent(&ctx, "srv").await;
        let app = app_with_image(&ctx).await;
        insert_target(&ctx, app.id, agent.id, "Produção", "app", true).await;
        let claims = serde_json::from_value(json!({
            "repository": "acme/app", "ref": "refs/heads/main", "sha": COMMIT_A,
            "event_name": "push", "exp": 0,
        }))
        .expect("claims");
        let input = HookInput::default();
        let notice = || webhook::handle(&ctx, &claims, &input);

        let early = notice().await.expect("aviso");
        assert!(early.runs.is_empty());
        assert!(early.message.contains("NetMonitor"), "{}", early.message);

        store.put("app/api", COMMIT_A, DIGEST, origin("manual_push"));
        assert_eq!(notice().await.expect("aviso").runs.len(), 1);
    }

    #[tokio::test]
    async fn quem_espera_o_mesmo_commit_aproveita_o_da_frente() {
        let ctx = test_ctx().await;
        let store = FakeStore::install(&ctx);
        let agent = insert_agent(&ctx, "srv").await;
        let app = app_with_image(&ctx).await;
        insert_target(&ctx, app.id, agent.id, "Produção", "app", true).await;
        let original = built_on_main(&ctx, &app, "running").await;
        let turn = LiveExecutions::from_context(&ctx)
            .commit_turn(app.id, COMMIT_A)
            .await;

        let waiting = builds::request(&ctx, push(&app, "refs/heads/staging"))
            .await
            .expect("pedido")
            .expect("na fila");
        tokio::time::sleep(Duration::from_millis(100)).await;
        let queued = builds::find(&ctx.db, waiting.id).await.expect("na fila");
        assert_eq!(queued.status, "queued");

        store.put("app/api", COMMIT_A, DIGEST, origin("build"));
        builds::finish_status(
            &ctx.db,
            original.id,
            &[BuildStatus::Running],
            BuildStatus::Succeeded,
            None,
            None,
        )
        .await
        .expect("pronta");
        drop(turn);
        assert_eq!(finished(&ctx, waiting.id).await.status, "succeeded");
    }

    #[tokio::test]
    async fn pedido_manual_do_que_ja_esta_guardado_e_recusado_antes_de_compilar() {
        let ctx = test_ctx().await;
        let store = FakeStore::install(&ctx);
        store.put("app/api", COMMIT_A, DIGEST, origin("build"));
        let app = app_with_image(&ctx).await;
        let original = built_on_main(&ctx, &app, "succeeded").await;
        let manual = ManualBuild {
            reference: Some("main"),
            commit: Some(COMMIT_A),
            no_cache: true,
        };
        for refused in [
            builds::request_manual(&ctx, &app, &manual, "maxuel").await,
            builds::rebuild(&ctx, original.id, "maxuel").await,
        ] {
            let error = refused.expect_err("recusado");
            assert!(matches!(error, AppError::Conflict(_)));
            assert!(error.to_string().contains("apague-a no Registry"));
        }
        assert_eq!(
            builds::recent(&ctx.db, Some(app.id), 10)
                .await
                .expect("lista")
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn so_a_imagem_que_a_central_compilou_deste_commit_e_aproveitada() {
        let ctx = test_ctx().await;
        let store = FakeStore::install(&ctx);
        store.put("app/api", COMMIT_A, DIGEST, origin("build"));
        store.put("app/web", COMMIT_A, DIGEST, origin("manual_push"));
        let found = stored_by_build(&ctx, &store, "Acme/App", "app/api", COMMIT_A)
            .await
            .expect("consulta");
        assert_eq!(found, Some((DIGEST.to_string(), 1)));
        for repository in ["app/web", "app/outro"] {
            assert!(
                stored_by_build(&ctx, &store, "acme/app", repository, COMMIT_A)
                    .await
                    .expect("consulta")
                    .is_none(),
                "{repository}"
            );
        }
    }

    #[tokio::test]
    async fn deploys_que_nao_abrem_aparecem_na_compilacao() {
        let ctx = test_ctx().await;
        let store = FakeStore::install(&ctx);
        store.put("app/api", COMMIT_A, DIGEST, origin("build"));
        let agent = insert_agent(&ctx, "srv").await;
        let app = app_with_image(&ctx).await;
        insert_target(&ctx, app.id, agent.id, "Produção", "app", true).await;
        built_on_main(&ctx, &app, "succeeded").await;
        let mut ask = push(&app, "refs/heads/main");
        ask.reference = Some("main".into());
        // Sem a tabela dos deploys, abrir o deploy falha em toda tentativa.
        ctx.db
            .execute_unprepared("ALTER TABLE deploy_runs RENAME TO deploy_runs_fora")
            .await
            .expect("tabela fora");

        let build = builds::request(&ctx, ask)
            .await
            .expect("pedido")
            .expect("na fila");
        let build = finished(&ctx, build.id).await;

        assert_eq!(build.status, "succeeded");
        let error = build.error.clone().unwrap_or_default();
        assert!(error.contains("os deploys não foram abertos"), "{error}");
        assert!(build.log.clone().unwrap_or_default().contains(&error));
        let view = builds::view(&ctx.db, &build).await.expect("visão");
        let message = crate::deploys::notify::deploys_not_opened(&view);
        assert!(message.title.contains("não publicada"));
    }

    #[tokio::test]
    async fn a_recuperacao_poupa_a_compilacao_viva_neste_processo() {
        let ctx = test_ctx().await;
        let app = insert_app(&ctx, "App", "app").await;
        let alive = insert_build(&ctx, app.id, "running", None).await;
        let dead = insert_build(&ctx, app.id, "running", None).await;
        let _guard = LiveExecutions::from_context(&ctx)
            .begin_build(alive.id)
            .expect("livre");
        builds::recover(&ctx).await.expect("recuperação");
        let status = |id| {
            let db = ctx.db.clone();
            async move { builds::find(&db, id).await.expect("compilação").status }
        };
        assert_eq!(status(alive.id).await, "running");
        assert_eq!(status(dead.id).await, "failed");
    }
}
