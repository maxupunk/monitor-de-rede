//! Criação em lote dos monitores de DNS e de ping dos resolvedores.

use futures::StreamExt;
use loco_rs::app::AppContext;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set};

use crate::{
    models::monitors,
    services::{
        monitoring::{
            execution_guard::effective_timeout_seconds,
            result_processor::process_result,
            runner::{run_monitor, RunOptions},
        },
        shared::{errors::AppResult, transaction::begin_write},
    },
};

/// Primeiras verificações ao mesmo tempo: em série, trinta resolvedores fora
/// do ar segurariam a tela por minutos.
const FIRST_CHECKS_AT_ONCE: usize = 8;

/// O monitor de ping de um resolvedor.
#[must_use]
pub fn ping_monitor(name: String, host: &str, interval_seconds: i32) -> monitors::ActiveModel {
    new_monitor(
        "ping",
        name,
        serde_json::json!({ "host": host }),
        interval_seconds,
        5,
    )
}

/// Um monitor sem equipamento nem sonda, ligado e ainda sem resultado.
#[must_use]
pub fn new_monitor(
    kind: &str,
    name: String,
    configuration: serde_json::Value,
    interval_seconds: i32,
    timeout_seconds: i32,
) -> monitors::ActiveModel {
    monitors::ActiveModel {
        device_id: Set(None),
        probe_id: Set(None),
        r#type: Set(kind.into()),
        name: Set(name),
        configuration: Set(configuration),
        interval_seconds: Set(interval_seconds),
        timeout_seconds: Set(timeout_seconds),
        retry_count: Set(3),
        enabled: Set(true),
        status: Set("unknown".into()),
        ..Default::default()
    }
}

/// Grava o lote inteiro (ou nada) e só então faz a primeira verificação: quem
/// fecha a tela durante a espera não deixa metade dos monitores criada.
/// Devolve as linhas já com o estado da primeira verificação.
///
/// # Errors
///
/// Erro do banco. Falha de uma verificação fica no resultado do monitor.
pub async fn create_monitors(
    ctx: &AppContext,
    planned: Vec<monitors::ActiveModel>,
    execute_now: bool,
) -> AppResult<Vec<monitors::Model>> {
    let txn = begin_write(&ctx.db).await?;
    let mut created = Vec::with_capacity(planned.len());
    for monitor in planned {
        created.push(monitor.insert(&txn).await?);
    }
    txn.commit().await?;
    if !execute_now || created.is_empty() {
        return Ok(created);
    }
    futures::stream::iter(&created)
        .for_each_concurrent(FIRST_CHECKS_AT_ONCE, |monitor| first_check(ctx, monitor))
        .await;
    Ok(monitors::Entity::find()
        .filter(monitors::Column::Id.is_in(created.iter().map(|monitor| monitor.id)))
        .order_by_asc(monitors::Column::Id)
        .all(&ctx.db)
        .await?)
}

async fn first_check(ctx: &AppContext, monitor: &monitors::Model) {
    let timeout = effective_timeout_seconds(monitor.timeout_seconds, monitor.interval_seconds);
    let options = RunOptions {
        timeout_ms: Some(u64::try_from(timeout).unwrap_or(1) * 1_000),
    };
    let outcome = match run_monitor(ctx, &monitor.r#type, &monitor.configuration, options).await {
        Ok(result) => process_result(ctx, monitor.id, &result, monitor.probe_id)
            .await
            .map(|_| ()),
        Err(error) => Err(error),
    };
    if let Err(error) = outcome {
        tracing::warn!(%error, monitor_id = monitor.id, "primeira verificação do monitor falhou");
    }
}
