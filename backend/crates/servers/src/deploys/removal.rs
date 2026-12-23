//! Apagar aplicação ou alvo sem deixar execução solta.
//!
//! O banco apaga os deploys em cascata. Um que estivesse rodando ficaria sem
//! linha onde gravar o fim, com o agente ainda mexendo na stack: por isso a
//! remoção é recusada enquanto há algo em curso, e o que ainda não começou é
//! cancelado antes de sumir (a tela recebe o cancelamento).

use loco_rs::app::AppContext;
use sea_orm::{ColumnTrait, ConnectionTrait};

use netmonitor_core::{
    events::EventBus,
    models::{deploy_applications, deploy_runs, deploy_targets},
    shared::{
        errors::{AppError, AppResult},
        transaction::begin_write,
    },
};

use super::{
    applications,
    builds::{self, BuildView},
    events,
    runs::{self, Change},
    RunStatus,
};
use crate::views::deploys::DeployRunView;

/// O que saiu da fila junto com o cadastro.
#[derive(Default)]
struct Dropped {
    runs: Vec<DeployRunView>,
    builds: Vec<BuildView>,
}

impl Dropped {
    fn publish(&self, ctx: &AppContext) {
        let Ok(bus) = EventBus::from_context(ctx) else {
            return;
        };
        for run in &self.runs {
            events::publish_view(&bus, run);
        }
        for build in &self.builds {
            builds::publish_view(&bus, build);
        }
    }
}

/// Cancela o que ainda não começou e só então confere o que está rodando: um
/// deploy que o despachante comece no meio disso aparece na conferência.
async fn drop_runs<C: ConnectionTrait>(
    db: &C,
    scope: sea_orm::sea_query::SimpleExpr,
    reason: &str,
) -> AppResult<Vec<DeployRunView>> {
    let mut dropped = Vec::new();
    for run in runs::within(db, scope.clone(), &RunStatus::PENDING).await? {
        if runs::transition_in(
            db,
            run.id,
            &RunStatus::PENDING,
            RunStatus::Cancelled,
            Change {
                error: Some(Some(reason.to_string())),
                finished: true,
                ..Change::default()
            },
        )
        .await?
        {
            let run = runs::find_without_log(db, run.id).await?;
            dropped.push(events::view(db, &run).await?);
        }
    }
    if !runs::within(db, scope, &[RunStatus::Running])
        .await?
        .is_empty()
    {
        return Err(AppError::conflict(
            "Há um deploy rodando: espere ele terminar para remover",
        ));
    }
    Ok(dropped)
}

/// # Errors
///
/// `404`; `Conflict` com um deploy rodando.
pub async fn remove_target(ctx: &AppContext, id: i64) -> AppResult<deploy_targets::Model> {
    let txn = begin_write(&ctx.db).await?;
    applications::lock_target(&txn, id).await?;
    let dropped = Dropped {
        runs: drop_runs(
            &txn,
            deploy_runs::Column::TargetId.eq(id),
            "O alvo foi removido",
        )
        .await?,
        ..Dropped::default()
    };
    let row = applications::delete_target(&txn, id).await?;
    txn.commit().await?;
    dropped.publish(ctx);
    Ok(row)
}

/// # Errors
///
/// `404`; `Conflict` com um deploy ou uma compilação em curso.
pub async fn remove_application(
    ctx: &AppContext,
    id: i64,
) -> AppResult<deploy_applications::Model> {
    let txn = begin_write(&ctx.db).await?;
    applications::lock_with_targets(&txn, id).await?;
    let dropped = Dropped {
        runs: drop_runs(
            &txn,
            deploy_runs::Column::ApplicationId.eq(id),
            "A aplicação foi removida",
        )
        .await?,
        builds: builds::drop_queued(&txn, id).await?,
    };
    if builds::running_for(&txn, id).await? {
        return Err(AppError::conflict(
            "Há uma compilação em curso: cancele-a ou espere terminar para remover",
        ));
    }
    let row = applications::delete(&txn, id).await?;
    txn.commit().await?;
    dropped.publish(ctx);
    Ok(row)
}

#[cfg(test)]
mod tests {
    use sea_orm::EntityTrait;

    use super::*;
    use crate::deploys::testing::*;

    async fn install_bus(ctx: &AppContext) -> EventBus {
        let bus = EventBus::create();
        ctx.shared_store.insert(bus.clone());
        bus
    }

    #[tokio::test]
    async fn remover_com_deploy_rodando_e_recusado_e_nada_muda() {
        let ctx = test_ctx().await;
        let agent = insert_agent(&ctx, "srv").await;
        let app = insert_app(&ctx, "App", "app").await;
        let target = insert_target(&ctx, app.id, agent.id, "Prod", "app", false).await;
        insert_run(&ctx, app.id, target.id, RunStatus::Running, None).await;
        let waiting = insert_run(&ctx, app.id, target.id, RunStatus::AwaitingApproval, None).await;

        for refused in [
            remove_target(&ctx, target.id).await.map(|_| ()),
            remove_application(&ctx, app.id).await.map(|_| ()),
        ] {
            assert!(matches!(refused, Err(AppError::Conflict(_))), "{refused:?}");
        }
        let waiting = runs::find(&ctx.db, waiting.id).await.expect("pendente");
        assert_eq!(runs::status_of(&waiting), RunStatus::AwaitingApproval);
    }

    #[tokio::test]
    async fn remover_cancela_os_pendentes_e_esquece_os_snapshots() {
        let ctx = test_ctx().await;
        let bus = install_bus(&ctx).await;
        let agent = insert_agent(&ctx, "srv").await;
        let app = insert_app(&ctx, "App", "app").await;
        let target = insert_target(&ctx, app.id, agent.id, "Prod", "app", false).await;
        let run = insert_run(&ctx, app.id, target.id, RunStatus::Queued, None).await;
        let build = insert_build(&ctx, app.id, "queued", None).await;
        events::publish_run(&ctx, run.id).await;
        builds::publish(&ctx, build.id).await;
        assert_eq!(bus.current_snapshots().len(), 2);

        let mut received = bus.subscribe();
        remove_application(&ctx, app.id).await.expect("removida");

        assert!(bus.current_snapshots().is_empty());
        let last = received.try_recv().expect("a tela recebe o cancelamento");
        assert_eq!(last.payload["status"], "cancelled");
        assert!(deploy_runs::Entity::find()
            .all(&ctx.db)
            .await
            .expect("consulta")
            .is_empty());
    }

    #[tokio::test]
    async fn publicar_um_deploy_que_sumiu_esquece_o_snapshot() {
        let ctx = test_ctx().await;
        let bus = install_bus(&ctx).await;
        let agent = insert_agent(&ctx, "srv").await;
        let app = insert_app(&ctx, "App", "app").await;
        let target = insert_target(&ctx, app.id, agent.id, "Prod", "app", false).await;
        let run = insert_run(&ctx, app.id, target.id, RunStatus::Running, None).await;
        events::publish_run(&ctx, run.id).await;
        deploy_runs::Entity::delete_by_id(run.id)
            .exec(&ctx.db)
            .await
            .expect("apagado");
        events::publish_run(&ctx, run.id).await;
        assert!(bus.current_snapshots().is_empty());
    }
}
