//! Backup automático do NetMonitor: o ciclo que manda a cópia da configuração
//! ao destino do plano quando ela vence.
//!
//! Um laço só, no processo do servidor, que a cada minuto pergunta ao plano se
//! venceu ([`BackupPolicy::is_due`]). Não há fila nem estado em memória: o
//! `last_backup_at` gravado é a agenda, e um restart retoma de onde parou.

use std::time::Duration;

use chrono::{DateTime, Utc};
use loco_rs::app::AppContext;

use super::{copies, notify, plan, running};
use crate::{
    models::system_backup_plan,
    services::{
        events::EventBus,
        shared::{
            errors::{AppError, AppResult},
            run_guard::RunGuard,
        },
        storage,
    },
};

#[cfg(doc)]
use crate::services::shared::backup_schedule::BackupPolicy;

/// De quanto em quanto tempo o ciclo confere os vencimentos.
const TICK: Duration = Duration::from_secs(60);

/// Espera antes da primeira conferência: o boot já tem trabalho de sobra, e um
/// restart em sequência não deve disparar uma rajada de backups.
const FIRST_TICK_DELAY: Duration = Duration::from_secs(120);

/// Quanto esperar, a cada chamada, a resposta de quem ainda roda uma cópia.
const ORPHAN_WAIT: Duration = Duration::from_secs(5);

/// O ciclo, para sempre. Rotina do processo líder (ADR 024): quem o sobe é o
/// ponto de montagem, fora do ambiente de teste — lá, quem testa chama
/// [`run_due`] diretamente.
pub async fn run(ctx: AppContext) {
    if let Ok(bus) = EventBus::from_context(&ctx) {
        if running::settle_orphans(&bus, ORPHAN_WAIT).await > 0 {
            tracing::warn!("cópia do NetMonitor interrompida pela queda de outro processo");
        }
    }
    tokio::time::sleep(FIRST_TICK_DELAY).await;
    loop {
        if let Err(error) = run_due(&ctx, Utc::now()).await {
            tracing::warn!(%error, "ciclo de backup automático falhou");
        }
        tokio::time::sleep(TICK).await;
    }
}

/// Executa o plano contra um destino já carregado, publica `backup_plan:updated`
/// nos dois desfechos e notifica em caso de falha.
///
/// Compartilhado entre o agendador automático (`scheduled`) e o "Fazer backup
/// agora" (`manual`).
///
/// # Errors
///
/// Propaga a falha de [`copies::run`].
pub async fn run_plan(
    ctx: &AppContext,
    current: &system_backup_plan::Model,
    destination: &storage::service::Destination,
    trigger: &'static str,
) -> AppResult<copies::RunOutcome> {
    let result = copies::run(
        &ctx.db,
        current,
        destination,
        crate::app_version(),
        trigger,
        EventBus::from_context(ctx).ok(),
    )
    .await;
    // O resultado — inclusive a falha — já foi gravado no plano: as outras
    // abas precisam ver o novo status nos dois casos.
    plan::publish_updated(ctx).await;
    if let Err(AppError::Conflict(ref busy)) = result {
        // Outra cópia ou uma restauração segurava a vez — e notificar "backup
        // falhou" a cada minuto de uma restauração longa seria alarme falso —,
        // ou o operador cancelou, que também não é falha.
        tracing::info!(trigger, motivo = %busy, "backup do NetMonitor não foi feito");
    } else if let Err(ref error) = result {
        tracing::warn!(%error, trigger, "backup do NetMonitor falhou");
        notify::notify_system_backup_failed(
            ctx,
            Some(&destination.row.name),
            trigger,
            &error.to_string(),
        )
        .await;
    }
    result
}

/// O que fica no plano ligado cujo destino foi excluído.
const DESTINATION_REMOVED: &str =
    "O destino do backup automático foi excluído: nenhuma cópia está sendo feita. Escolha outro destino.";

/// O plano está ligado, mas o destino dele foi excluído (a FK o anula)?
///
/// A tela não deixa ligar sem destino; então é só assim que se chega aqui — e,
/// para a agenda, o plano parecia desligado: as cópias paravam em silêncio.
fn lost_destination(plan: &system_backup_plan::Model) -> bool {
    plan.backup_enabled && plan.storage_destination_id.is_none()
}

/// Avisa, uma vez, que o plano ficou sem destino.
async fn report_lost_destination(
    ctx: &AppContext,
    current: &system_backup_plan::Model,
    now: DateTime<Utc>,
) -> AppResult<()> {
    if current.last_backup_error.as_deref() == Some(DESTINATION_REMOVED) {
        return Ok(());
    }
    copies::record_failure(&ctx.db, current, now, DESTINATION_REMOVED).await?;
    notify::notify_system_backup_failed(ctx, None, "scheduled", DESTINATION_REMOVED).await;
    plan::publish_updated(ctx).await;
    Ok(())
}

/// Faz a cópia do sistema se o plano venceu. Devolve se rodou.
///
/// A falha fica gravada no plano (ou só no log, quando nem o destino abre) e
/// o ciclo segue.
///
/// # Errors
///
/// Só a falha da leitura do plano.
pub async fn run_due(ctx: &AppContext, now: DateTime<Utc>) -> AppResult<bool> {
    let current = plan::get(&ctx.db).await?;
    if lost_destination(&current) {
        report_lost_destination(ctx, &current, now).await?;
        return Ok(false);
    }
    if !plan::policy(&current).is_due(now) {
        return Ok(false);
    }
    let Some(destination_id) = current.storage_destination_id else {
        return Ok(false);
    };
    // Restauração ou outra cópia em curso: pula o ciclo sem registrar falha.
    // O plano continua vencido e o próximo minuto tenta de novo.
    if RunGuard::is_running(copies::RUN_SCOPE, plan::PLAN_ID) {
        return Ok(false);
    }
    match storage::service::load(&ctx.db, destination_id).await {
        Ok(destination) => {
            let _ = run_plan(ctx, &current, &destination, "scheduled").await;
        }
        Err(error) => {
            let msg = error.to_string();
            let _ = copies::record_failure(&ctx.db, &current, now, &msg).await;
            tracing::warn!(%error, "backup automático do NetMonitor falhou");
            notify::notify_system_backup_failed(ctx, None, "scheduled", &msg).await;
            plan::publish_updated(ctx).await;
        }
    }
    Ok(true)
}
