//! O que estava em andamento quando o backup completo foi feito.
//!
//! O completo leva o banco como estava: um deploy na fila, uma migração no
//! meio. Horas ou dias depois, retomá-los é pior que perdê-los — o despachante
//! publicaria uma revisão antiga, e a rotina das migrações, vendo uma sem
//! sinal de vida, derrubaria o destino (que hoje pode ter os dados) para
//! devolver a origem. A restauração encerra tudo, e o operador refaz o que
//! ainda quiser.

use chrono::{DateTime, Utc};
use sea_orm::{
    sea_query::{Alias, Expr, Func, Query},
    ConnectionTrait, DatabaseTransaction, ExprTrait,
};

use std::collections::HashSet;

use crate::services::shared::errors::AppResult;

/// O motivo gravado em cada operação encerrada.
pub const REASON: &str = "Encerrada pela restauração de um backup completo: estava em andamento quando o backup foi feito. Peça de novo, se ainda for o caso";

/// Uma tabela de operações: em que estados uma ainda andaria sozinha e em qual
/// ela termina.
pub struct Operations {
    pub table: &'static str,
    pub live: &'static [&'static str],
    pub settled: &'static str,
    /// A coluna do motivo.
    pub reason: &'static str,
}

const fn operations(
    table: &'static str,
    live: &'static [&'static str],
    settled: &'static str,
) -> Operations {
    Operations {
        table,
        live,
        settled,
        reason: "error",
    }
}

/// Estados que esperam o operador e não fazem nada sozinhos (a origem guardada
/// de uma migração, por exemplo) ficam como estão.
pub const OPERATIONS: &[Operations] = &[
    operations(
        "deploy_runs",
        &["awaiting_approval", "scheduled", "queued", "running"],
        "cancelled",
    ),
    operations("deploy_builds", &["queued", "running"], "cancelled"),
    operations("docker_transfers", &["scheduled"], "cancelled"),
    operations("docker_transfers", &["running"], "failed"),
    operations(
        "image_update_runs",
        &["awaiting_approval", "scheduled", "queued", "running"],
        "cancelled",
    ),
    operations("database_backups", &["running"], "failed"),
    operations("plugin_runs", &["running"], "failed"),
    operations("plugin_batches", &["running"], "failed"),
    operations("discovery_runs", &["pending", "running"], "cancelled"),
    operations("link_test_legs", &["pending", "running"], "cancelled"),
    operations("link_tests", &["queued", "running"], "cancelled"),
    Operations {
        table: "scheduled_task_runs",
        live: &["running"],
        settled: "failed",
        reason: "message",
    },
];

/// Encerra o que o backup trouxe em andamento.
///
/// # Errors
///
/// Erro do banco.
pub async fn settle(
    txn: &DatabaseTransaction,
    existing: &HashSet<String>,
    now: DateTime<Utc>,
) -> AppResult<u64> {
    let mut settled = 0;
    for operation in OPERATIONS {
        if !existing.contains(operation.table) {
            continue;
        }
        let reason = Expr::col(Alias::new(operation.reason));
        let finished = Expr::col(Alias::new("finished_at"));
        let update = Query::update()
            .table(Alias::new(operation.table))
            .value(Alias::new("status"), operation.settled)
            .value(
                Alias::new(operation.reason),
                Func::coalesce([reason, Expr::val(REASON)]),
            )
            .value(
                Alias::new("finished_at"),
                Func::coalesce([finished, Expr::val(now)]),
            )
            .and_where(Expr::col(Alias::new("status")).is_in(operation.live.iter().copied()))
            .to_owned();
        settled += txn.execute(&update).await?.rows_affected();
    }
    Ok(settled)
}
