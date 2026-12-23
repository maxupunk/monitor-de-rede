//! Quem está na vez: a busca, a reserva e a reancoragem do `next_run_at`.

use std::collections::BTreeMap;

use chrono::{DateTime, Duration, Utc};
use sea_orm::{
    prelude::DateTimeWithTimeZone, sea_query::Expr, ColumnTrait, DatabaseConnection, EntityTrait,
    QueryFilter, QuerySelect,
};

use crate::{
    models::monitors,
    services::shared::{errors::AppResult, transaction::begin_write},
};

/// Folga da busca: quem vence dentro dela roda já.
///
/// O próximo horário é contado do início do ciclo, que nunca cai no mesmo
/// milissegundo. Sem a folga, um ciclo alguns milissegundos adiantado achava o
/// monitor "ainda não vencido" e o empurrava para o ciclo seguinte: o de 5 s
/// rodava ora a cada 5, ora a cada 10. Menor que o menor intervalo (1 s), para
/// quem acabou de ser reservado não vencer de novo na mesma passada.
const DUE_SLACK_MS: i64 = 500;

/// Lotes de ids por `UPDATE`, sob o limite de 999 parâmetros do SQLite.
const ID_CHUNK: usize = 400;

/// Recolhe até `limit` monitores vencidos e reserva a próxima execução deles.
///
/// A reserva vem antes da medição, em lote e numa única transação: dois
/// schedulers não executam o mesmo monitor, e o ciclo não faz N `UPDATE`s.
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn claim_due(
    db: &DatabaseConnection,
    now: DateTime<Utc>,
    limit: u64,
) -> AppResult<Vec<monitors::Model>> {
    let due = monitors::Entity::find_due((now + Duration::milliseconds(DUE_SLACK_MS)).into())
        .limit(limit.min(monitors::DUE_BATCH_LIMIT))
        .all(db)
        .await?;
    if due.is_empty() {
        return Ok(due);
    }
    let mut by_interval: BTreeMap<i32, Vec<i64>> = BTreeMap::new();
    for monitor in &due {
        by_interval
            .entry(monitor.interval_seconds.max(1))
            .or_default()
            .push(monitor.id);
    }
    let txn = begin_write(db).await?;
    for (interval_seconds, ids) in by_interval {
        let next_run: DateTimeWithTimeZone =
            (now + Duration::seconds(i64::from(interval_seconds))).into();
        for chunk in ids.chunks(ID_CHUNK) {
            monitors::Entity::update_many()
                .col_expr(monitors::Column::NextRunAt, Expr::value(Some(next_run)))
                .filter(monitors::Column::Id.is_in(chunk.iter().copied()))
                .exec(&txn)
                .await?;
        }
    }
    txn.commit().await?;
    Ok(due)
}

/// Traz para agora quem está agendado para além do próprio intervalo.
///
/// Só um relógio que andou para trás produz isso (o `next_run_at` gravado
/// enquanto ele estava adiantado), e sem a correção o monitor ficaria parado
/// até o relógio alcançar aquele horário. Devolve quantos foram reagendados.
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn reanchor_future_schedules(
    db: &DatabaseConnection,
    now: DateTime<Utc>,
) -> AppResult<u64> {
    let intervals: Vec<i32> = monitors::Entity::find()
        .select_only()
        .column(monitors::Column::IntervalSeconds)
        .filter(monitors::Column::NextRunAt.gt(DateTimeWithTimeZone::from(now)))
        .distinct()
        .into_tuple()
        .all(db)
        .await?;
    let mut moved = 0;
    for interval in intervals {
        let farthest: DateTimeWithTimeZone = (now
            + Duration::seconds(i64::from(interval.max(1)))
            + Duration::milliseconds(DUE_SLACK_MS))
        .into();
        moved += monitors::Entity::update_many()
            .col_expr(
                monitors::Column::NextRunAt,
                Expr::value(Some(DateTimeWithTimeZone::from(now))),
            )
            .filter(monitors::Column::IntervalSeconds.eq(interval))
            .filter(monitors::Column::NextRunAt.gt(farthest))
            .exec(db)
            .await?
            .rows_affected;
    }
    Ok(moved)
}
