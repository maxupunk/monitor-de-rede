//! Limpeza do que um teste deixou de pé (ADR 015 §4): o `stop` que falhou
//! ([`retry_cleanups`], na rotina) e o processo que caiu no meio de um teste
//! ([`recover`], no boot).
//!
//! 1. Toda perna com limpeza pendente (`cleanup`, gravada antes de o
//!    servidor ser usado) tem o `stop` do plugin chamado com o `handle`
//!    guardado — o MikroTik volta a autenticar o `bandwidth-server`, o
//!    `iperf3 -s` do OpenWrt é encerrado. Sem sucesso, a pendência fica para
//!    a próxima passada da rotina.
//! 2. Todo teste que constava como em curso vira `failed` com
//!    [`INTERRUPTED`]; pernas e etapas por terminar também.

use std::collections::BTreeSet;

use chrono::{DateTime, Utc};
use sea_orm::EntityTrait;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use super::{
    env::LinkTestEnv,
    events, guard,
    model::{as_db, from_db, LinkTestStage, LinkTestStatus, LinkTestStepStatus},
    repository,
    runner::PendingCleanup,
    schedules,
};
use netmonitor_core::{
    models::{devices, link_test_legs},
    shared::{errors::AppResult, transaction::begin_write},
};
use netmonitor_network::plugins::{
    invoke::{RunStatus, ServiceRunRequest},
    runs::Origin,
};

/// De quanto em quanto tempo a rotina refaz as limpezas pendentes.
pub const CLEANUP_RETRY_MINUTES: i64 = 15;

/// Erro dos testes interrompidos.
pub const INTERRUPTED: &str = "interrompido pelo reinício do servidor";

/// O que a limpeza fez.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RecoverStats {
    pub stopped: usize,
    pub still_pending: usize,
    pub interrupted: usize,
}

async fn stop_one(env: &LinkTestEnv, cleanup: &PendingCleanup, test_id: i64) -> bool {
    let request = ServiceRunRequest {
        device_id: cleanup.device_id,
        plugin_slug: cleanup.plugin_slug.clone(),
        action: cleanup.action.clone(),
        params: json!({ "engine": cleanup.engine.as_str(), "handle": cleanup.handle }),
        origin: Origin::LinkTest,
        user_id: None,
        reason: Some(format!(
            "Teste de enlace #{test_id}: limpeza do que ficou de pé"
        )),
        progress: None,
        cancel: Some(CancellationToken::new()),
        cancel_in_queue: None,
    };
    match env.plugins.execute(request, None).await {
        Ok(run) => {
            run.status == RunStatus::Succeeded
                && run
                    .output
                    .as_ref()
                    .and_then(|output| output.get("stopped"))
                    .and_then(Value::as_bool)
                    != Some(false)
        }
        Err(error) => {
            tracing::warn!(%error, device_id = cleanup.device_id, "limpeza de teste de enlace pendente");
            false
        }
    }
}

/// Desfaz o que um processo anterior deixou de pé.
///
/// # Errors
///
/// Erro do banco.
pub async fn recover(env: &LinkTestEnv) -> AppResult<RecoverStats> {
    recover_before(env, Utc::now()).await
}

/// Refaz as limpezas pendentes dos testes que já terminaram — o equipamento
/// estava fora do ar na hora do `stop`, por exemplo. Teste em curso, neste
/// processo ou em outro, limpa o que é seu.
///
/// # Errors
///
/// Erro do banco.
pub async fn retry_cleanups(env: &LinkTestEnv) -> AppResult<RecoverStats> {
    // As pendências vêm antes dos testes em curso: na ordem contrária, o teste
    // que começasse entre as duas consultas (em outro processo, onde a reserva
    // daqui não vale) teria o servidor derrubado no meio da medida.
    let pending = repository::pending_cleanups(&env.db).await?;
    let running: BTreeSet<i64> = repository::active(&env.db)
        .await?
        .into_iter()
        .map(|test| test.id)
        .collect();
    let mut stats = RecoverStats::default();
    for leg in pending {
        if !running.contains(&leg.test_id) {
            clean(env, leg.id, &mut stats).await?;
        }
    }
    log_stats(stats);
    Ok(stats)
}

/// Desfaz a pendência de uma perna. O equipamento fica reservado enquanto
/// isso: desfazer durante outro teste derrubaria a medida dele.
async fn clean(env: &LinkTestEnv, leg_id: i64, stats: &mut RecoverStats) -> AppResult<()> {
    let Some(mut leg) = link_test_legs::Entity::find_by_id(leg_id)
        .one(&env.db)
        .await?
    else {
        return Ok(());
    };
    let Some(value) = leg.cleanup.clone() else {
        return Ok(());
    };
    let cleanup = serde_json::from_value::<PendingCleanup>(value).ok();
    // Ilegível ou de um equipamento apagado: não há como desfazer.
    let registered = match &cleanup {
        Some(cleanup) => devices::Entity::find_by_id(cleanup.device_id)
            .one(&env.db)
            .await?
            .is_some(),
        None => false,
    };
    let Some(cleanup) = cleanup.filter(|_| registered) else {
        tracing::warn!(
            leg_id,
            "limpeza de teste de enlace descartada: equipamento apagado"
        );
        leg.cleanup = None;
        repository::save_leg(&env.db, &leg).await?;
        return Ok(());
    };
    let device = BTreeSet::from([cleanup.device_id]);
    let Ok(_turn) = guard::reserve(&device, &|id| format!("O equipamento #{id}")) else {
        stats.still_pending += 1;
        return Ok(());
    };
    if stop_one(env, &cleanup, leg.test_id).await {
        leg.cleanup = None;
        repository::save_leg(&env.db, &leg).await?;
        stats.stopped += 1;
    } else {
        stats.still_pending += 1;
    }
    Ok(())
}

fn log_stats(stats: RecoverStats) {
    if stats != RecoverStats::default() {
        tracing::info!(
            encerrados = stats.stopped,
            pendentes = stats.still_pending,
            interrompidos = stats.interrupted,
            "limpeza de testes de enlace"
        );
    }
}

/// Desfaz apenas pendências e testes ativos anteriores a `boot_time` que não
/// estejam rodando neste processo — impede corrida quando `recover` roda em
/// segundo plano enquanto a API já aceita novos testes.
///
/// # Errors
///
/// Erro do banco.
pub async fn recover_before(
    env: &LinkTestEnv,
    boot_time: DateTime<Utc>,
) -> AppResult<RecoverStats> {
    let mut stats = RecoverStats::default();
    for leg in repository::pending_cleanups(&env.db).await? {
        if guard::is_running(leg.test_id) || leg.created_at.to_utc() > boot_time {
            continue;
        }
        clean(env, leg.id, &mut stats).await?;
    }

    let now = Utc::now();
    for mut test in repository::active(&env.db).await? {
        if guard::is_running(test.id) || test.created_at.to_utc() > boot_time {
            continue;
        }
        let txn = begin_write(&env.db).await?;
        for mut leg in repository::legs_of(&txn, &[test.id]).await? {
            let status =
                from_db::<LinkTestStepStatus>(&leg.status).unwrap_or(LinkTestStepStatus::Pending);
            if status.is_final() {
                continue;
            }
            let mut stages: Vec<LinkTestStage> =
                serde_json::from_value(leg.stages.clone()).unwrap_or_default();
            for stage in &mut stages {
                if !stage.status.is_final() {
                    stage.status = LinkTestStepStatus::Failed;
                    stage.message = Some(INTERRUPTED.to_owned());
                    stage.finished_at = Some(now.to_rfc3339());
                }
            }
            leg.stages = json!(stages);
            leg.status = as_db(&LinkTestStepStatus::Failed);
            leg.error = Some(INTERRUPTED.to_owned());
            leg.finished_at = Some(now.into());
            repository::save_leg(&txn, &leg).await?;
        }
        test.status = as_db(&LinkTestStatus::Failed);
        test.error = Some(INTERRUPTED.to_owned());
        test.finished_at = Some(now.into());
        repository::save_test(&txn, &test).await?;
        txn.commit().await?;

        if let Ok(detail) = repository::detail(&env.db, test.id).await {
            events::publish_test(env.bus.as_ref(), &detail);
        }
        if let Some(schedule_id) = test.schedule_id {
            if let Err(error) =
                schedules::record_result(env, schedule_id, test.id, LinkTestStatus::Failed).await
            {
                tracing::warn!(%error, schedule_id, test_id = test.id, "falha ao atualizar agendamento interrompido");
            }
        }
        stats.interrupted += 1;
    }
    log_stats(stats);
    Ok(stats)
}
