//! Rollup horário de `monitor_results`.
//!
//! A agregação acontece no banco e devolve somente um registro por
//! `(monitor, hora)`. O processo nunca materializa as checagens brutas, mesmo
//! durante a recuperação de um backlog grande.

use chrono::{DateTime, Duration, Utc};
use sea_orm::{
    ColumnTrait, ConnectionTrait, DatabaseBackend, DatabaseConnection, EntityTrait,
    FromQueryResult, QueryFilter, QueryOrder, Set, Statement, Value,
};

use crate::services::shared::transaction::begin_snapshot_write;
use crate::{
    models::{monitor_results, monitor_results_hourly},
    services::shared::errors::{AppError, AppResult},
};

/// Quantas horas de bruto são mantidas após o rollup.
///
/// Desligado por padrão (`0`): a purga existente continua responsável por
/// apagar `monitor_results`, e o rollup não quebra o sparkline recente.
pub const DEFAULT_DELETE_BRUTO_AFTER_HOURS: i64 = 0;

/// Intervalo entre execuções do rollup no scheduler, em segundos.
pub const DEFAULT_ROLLUP_INTERVAL_SECONDS: i64 = 3_600;

/// Máximo de histórico agregado em uma execução. Uma instalação com backlog
/// avança uma semana por ciclo sem alocar todo o passado no processo.
pub const MAX_ROLLUP_HOURS_PER_RUN: i64 = 24 * 7;

/// Horas fechadas recalculadas para absorver resultados atrasados.
const ROLLUP_LOOKBACK_HOURS: i64 = 2;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RollupStats {
    pub buckets_upserted: u64,
    pub rows_aggregated: u64,
    pub rows_deleted: u64,
}

impl RollupStats {
    #[must_use]
    pub const fn total(&self) -> u64 {
        self.buckets_upserted + self.rows_aggregated + self.rows_deleted
    }
}

/// A latência de uma linha de `monitor_results`, só de quem respondeu.
///
/// O histórico gravado antes de o processamento descartar a latência das
/// falhas traz zero (ping) ou o tempo limite (HTTP e TCP) nas quedas.
const MEASURED_LATENCY_SQL: &str =
    "CASE WHEN status IN ('down', 'unknown') THEN NULL ELSE latency_ms END";

/// O mesmo critério de [`MEASURED_LATENCY_SQL`] para quem lê a linha bruta.
#[must_use]
pub fn measured_latency(status: &str, latency_ms: Option<f64>) -> Option<f64> {
    latency_ms.filter(|value| value.is_finite() && !matches!(status, "down" | "unknown"))
}

/// Trunca um instante para o início da hora UTC.
#[must_use]
pub fn truncate_to_hour(dt: DateTime<Utc>) -> DateTime<Utc> {
    let ts = dt.timestamp();
    let hour_start = ts - ts.rem_euclid(3_600);
    DateTime::from_timestamp(hour_start, 0).unwrap_or(dt)
}

/// Primeiro instante da janela que o rollup ainda não agregou.
///
/// O rollup roda de hora em hora e grava todas as horas de todos os monitores
/// na mesma transação, então o bucket mais recente marca até onde
/// `monitor_results_hourly` vale. Daí em diante, quem soma uma janela lê o
/// bruto — inclusive a hora que acabou de fechar e ainda espera o próximo
/// ciclo. Os dois trechos não se sobrepõem: buckets antes do instante devolvido,
/// bruto a partir dele.
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn unrolled_since<C: ConnectionTrait>(
    db: &C,
    window_start: DateTime<Utc>,
    now: DateTime<Utc>,
) -> AppResult<DateTime<Utc>> {
    let latest = monitor_results_hourly::Entity::find()
        .filter(monitor_results_hourly::Column::Bucket.lt(truncate_to_hour(now)))
        .order_by_desc(monitor_results_hourly::Column::Bucket)
        .one(db)
        .await?;
    Ok(latest.map_or(window_start, |bucket| {
        window_start.max(truncate_to_hour(bucket.bucket.with_timezone(&Utc)) + Duration::hours(1))
    }))
}

/// Um bucket horário de um monitor, venha do rollup ou do bruto ainda não
/// agregado.
#[derive(Debug, Clone, PartialEq)]
pub struct HourlyBucket {
    pub bucket: DateTime<Utc>,
    pub total_checks: i64,
    pub up_checks: i64,
    pub down_checks: i64,
    pub unknown_checks: i64,
    pub avg_latency_ms: Option<f64>,
}

impl From<monitor_results_hourly::Model> for HourlyBucket {
    fn from(row: monitor_results_hourly::Model) -> Self {
        Self {
            bucket: row.bucket.with_timezone(&Utc),
            total_checks: i64::from(row.total_checks),
            up_checks: i64::from(row.up_checks),
            down_checks: i64::from(row.down_checks),
            unknown_checks: i64::from(row.unknown_checks),
            avg_latency_ms: row.avg_latency_ms,
        }
    }
}

/// Buckets horários de um monitor de `since` até `now`, em ordem.
///
/// Até onde o rollup já agregou ([`unrolled_since`]), lê
/// `monitor_results_hourly`; dali em diante, agrega o bruto com a mesma SQL do
/// rollup. Assim a hora recém-fechada e a aberta entram sem esperar o próximo
/// ciclo, e nenhum trecho é contado duas vezes.
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn hourly_buckets<C: ConnectionTrait>(
    db: &C,
    monitor_id: i64,
    since: DateTime<Utc>,
    now: DateTime<Utc>,
) -> AppResult<Vec<HourlyBucket>> {
    let raw_start = unrolled_since(db, since, now).await?;
    let mut buckets: Vec<HourlyBucket> = monitor_results_hourly::Entity::find()
        .filter(monitor_results_hourly::Column::MonitorId.eq(monitor_id))
        .filter(monitor_results_hourly::Column::Bucket.gte(since))
        .filter(monitor_results_hourly::Column::Bucket.lt(raw_start))
        .order_by_asc(monitor_results_hourly::Column::Bucket)
        .all(db)
        .await?
        .into_iter()
        .map(HourlyBucket::from)
        .collect();
    let pending =
        aggregate_range(db, raw_start, now + Duration::seconds(1), Some(monitor_id)).await?;
    buckets.extend(pending.into_iter().map(|row| HourlyBucket {
        bucket: row.bucket.with_timezone(&Utc),
        total_checks: row.total_checks,
        up_checks: row.up_checks,
        down_checks: row.down_checks,
        unknown_checks: row.unknown_checks,
        avg_latency_ms: row.avg_latency_ms,
    }));
    Ok(buckets)
}

/// Agrega buckets completos anteriores a `until`.
///
/// O intervalo é limitado, a agregação é feita por SQL e a substituição dos
/// buckets ocorre na mesma transação. O bucket mais recente é recalculado para
/// incorporar resultados que chegaram com atraso.
///
/// **Ler, agregar e purgar veem o mesmo instante do banco**
/// ([`begin_snapshot_write`]). Antes, a agregação rodava fora da transação e a
/// purga apagava até o maior `id` visível; no PostgreSQL um `id` menor,
/// reservado antes e confirmado depois dessa leitura, não entrava na conta e
/// mesmo assim era apagado. Agora a linha que chega depois do começo da
/// transação fica invisível para os dois passos: não é contada nem apagada, e
/// o próximo ciclo a agrega (o recálculo de [`ROLLUP_LOOKBACK_HOURS`]). Só o
/// líder da função `Scheduler` roda o rollup (ADR 024), então não há dois
/// rollups concorrentes regravando os mesmos buckets.
pub async fn rollup_monitor_results(
    db: &DatabaseConnection,
    until: DateTime<Utc>,
) -> AppResult<RollupStats> {
    let cutoff = truncate_to_hour(until);
    let Some(earliest) = monitor_results::Entity::find()
        .filter(monitor_results::Column::StartedAt.lt(cutoff))
        .order_by_asc(monitor_results::Column::StartedAt)
        .one(db)
        .await?
    else {
        return Ok(RollupStats::default());
    };

    let earliest_bucket = truncate_to_hour(earliest.started_at.with_timezone(&Utc));
    let latest_bucket = monitor_results_hourly::Entity::find()
        .filter(monitor_results_hourly::Column::Bucket.lt(cutoff))
        .order_by_desc(monitor_results_hourly::Column::Bucket)
        .one(db)
        .await?
        .map(|row| truncate_to_hour(row.bucket.with_timezone(&Utc)));
    let start = latest_bucket.map_or(earliest_bucket, |latest| {
        earliest_bucket.max(latest - Duration::hours(ROLLUP_LOOKBACK_HOURS))
    });
    let end = cutoff.min(start + Duration::hours(MAX_ROLLUP_HOURS_PER_RUN));
    if start >= end {
        return Ok(RollupStats::default());
    }

    let txn = begin_snapshot_write(db).await?;

    // A agregação e a purga abaixo leem o mesmo instante: o que esta leitura
    // não vê, a purga também não alcança. A janela é limitada a
    // `MAX_ROLLUP_HOURS_PER_RUN`, então o lock de escrita do SQLite fica
    // retido por uma varredura de tamanho conhecido.
    let aggregates = aggregate_range(&txn, start, end, None).await?;
    let rows_aggregated = aggregates.iter().try_fold(0_u64, |total, row| {
        u64::try_from(row.total_checks)
            .ok()
            .and_then(|count| total.checked_add(count))
    });
    let rows_aggregated = rows_aggregated
        .ok_or_else(|| AppError::Internal(anyhow::anyhow!("contagem do rollup excede u64")))?;

    monitor_results_hourly::Entity::delete_many()
        .filter(monitor_results_hourly::Column::Bucket.gte(start))
        .filter(monitor_results_hourly::Column::Bucket.lt(end))
        .exec(&txn)
        .await?;

    let mut stats = RollupStats {
        buckets_upserted: aggregates.len() as u64,
        rows_aggregated,
        ..Default::default()
    };
    let mut insert_batch = Vec::with_capacity(500);
    for aggregate in aggregates {
        insert_batch.push(aggregate.into_active_model()?);
        if insert_batch.len() == 500 {
            monitor_results_hourly::Entity::insert_many(std::mem::take(&mut insert_batch))
                .exec(&txn)
                .await?;
        }
    }
    if !insert_batch.is_empty() {
        monitor_results_hourly::Entity::insert_many(insert_batch)
            .exec(&txn)
            .await?;
    }

    let delete_after = std::env::var("ROLLUP_DELETE_BRUTO_AFTER_HOURS")
        .ok()
        .and_then(|value| value.trim().parse::<i64>().ok())
        .unwrap_or(DEFAULT_DELETE_BRUTO_AFTER_HOURS);
    if delete_after > 0 {
        let delete_cutoff = (cutoff - Duration::hours(delete_after)).min(raw_purge_limit(end));
        // Só o que a agregação acima viu: a linha tardia é invisível a esta
        // transação e fica para o próximo ciclo.
        stats.rows_deleted = monitor_results::Entity::delete_many()
            .filter(monitor_results::Column::StartedAt.lt(delete_cutoff))
            .exec(&txn)
            .await?
            .rows_affected;
    }

    txn.commit().await?;
    Ok(stats)
}

/// Até onde o bruto pode ser purgado depois de agregar até `end`.
///
/// Horas posteriores a `end` ainda não foram agregadas (recuperação de
/// backlog), e as últimas `ROLLUP_LOOKBACK_HOURS` (+ a hora em curso) serão
/// **recalculadas** no próximo ciclo a partir do bruto: apagá-lo agora
/// faria o recálculo sobrescrever o bucket com menos checagens.
fn raw_purge_limit(end: DateTime<Utc>) -> DateTime<Utc> {
    end - Duration::hours(ROLLUP_LOOKBACK_HOURS + 1)
}

#[derive(Debug, FromQueryResult)]
struct HourlyAggregate {
    monitor_id: i64,
    probe_id: Option<i64>,
    bucket: sea_orm::prelude::DateTimeWithTimeZone,
    total_checks: i64,
    up_checks: i64,
    down_checks: i64,
    unknown_checks: i64,
    avg_latency_ms: Option<f64>,
    min_latency_ms: Option<f64>,
    max_latency_ms: Option<f64>,
    first_started_at: sea_orm::prelude::DateTimeWithTimeZone,
    last_finished_at: sea_orm::prelude::DateTimeWithTimeZone,
}

impl HourlyAggregate {
    fn into_active_model(self) -> AppResult<monitor_results_hourly::ActiveModel> {
        let count = |name: &str, value: i64| {
            i32::try_from(value)
                .map_err(|_| AppError::Internal(anyhow::anyhow!("{name} do rollup excede i32")))
        };
        Ok(monitor_results_hourly::ActiveModel {
            monitor_id: Set(self.monitor_id),
            probe_id: Set(self.probe_id),
            bucket: Set(self.bucket),
            total_checks: Set(count("total_checks", self.total_checks)?),
            up_checks: Set(count("up_checks", self.up_checks)?),
            down_checks: Set(count("down_checks", self.down_checks)?),
            unknown_checks: Set(count("unknown_checks", self.unknown_checks)?),
            avg_latency_ms: Set(self.avg_latency_ms),
            min_latency_ms: Set(self.min_latency_ms),
            max_latency_ms: Set(self.max_latency_ms),
            first_started_at: Set(self.first_started_at),
            last_finished_at: Set(self.last_finished_at),
            ..Default::default()
        })
    }
}

async fn aggregate_range<C>(
    db: &C,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    monitor_id: Option<i64>,
) -> AppResult<Vec<HourlyAggregate>>
where
    C: ConnectionTrait,
{
    let backend = db.get_database_backend();
    let (start_marker, end_marker, monitor_marker, bucket_expression) = match backend {
        DatabaseBackend::Postgres => ("$1", "$2", "$3", "date_trunc('hour', started_at)"),
        _ => (
            "?",
            "?",
            "?",
            "strftime('%Y-%m-%dT%H:00:00+00:00', started_at)",
        ),
    };
    let monitor_filter = if monitor_id.is_some() {
        format!(" AND monitor_id = {monitor_marker}")
    } else {
        String::new()
    };
    let sql = format!(
        "SELECT monitor_id, \
                CASE WHEN COUNT(probe_id) = COUNT(*) AND MIN(probe_id) = MAX(probe_id) \
                     THEN MIN(probe_id) ELSE NULL END AS probe_id, \
                {bucket_expression} AS bucket, \
                COUNT(*) AS total_checks, \
                SUM(CASE WHEN status = 'up' THEN 1 ELSE 0 END) AS up_checks, \
                SUM(CASE WHEN status = 'down' THEN 1 ELSE 0 END) AS down_checks, \
                SUM(CASE WHEN status NOT IN ('up', 'down') THEN 1 ELSE 0 END) AS unknown_checks, \
                AVG({MEASURED_LATENCY_SQL}) AS avg_latency_ms, \
                MIN({MEASURED_LATENCY_SQL}) AS min_latency_ms, \
                MAX({MEASURED_LATENCY_SQL}) AS max_latency_ms, \
                MIN(started_at) AS first_started_at, \
                MAX(finished_at) AS last_finished_at \
           FROM monitor_results \
          WHERE started_at >= {start_marker} AND started_at < {end_marker}{monitor_filter} \
          GROUP BY monitor_id, {bucket_expression} \
          ORDER BY bucket ASC, monitor_id ASC"
    );

    Ok(
        HourlyAggregate::find_by_statement(Statement::from_sql_and_values(
            backend,
            sql,
            [start.into(), end.into()]
                .into_iter()
                .chain(monitor_id.map(Value::from))
                .collect::<Vec<Value>>(),
        ))
        .all(db)
        .await?,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Timelike;

    #[test]
    fn trunca_para_inicio_da_hora() {
        let truncated = truncate_to_hour(Utc::now());
        assert_eq!(truncated.minute(), 0);
        assert_eq!(truncated.second(), 0);
        assert_eq!(truncated.nanosecond(), 0);
    }

    #[test]
    fn janela_de_backlog_tem_teto_explicito() {
        assert_eq!(MAX_ROLLUP_HOURS_PER_RUN, 168);
        assert_eq!(ROLLUP_LOOKBACK_HOURS, 2);
    }

    #[test]
    fn a_purga_preserva_o_bruto_que_o_proximo_ciclo_recalcula() {
        let end = truncate_to_hour(Utc::now());
        // O próximo ciclo recalcula a partir de `último bucket - lookback`, e o
        // último bucket é no mínimo `end - 1 h`.
        let next_start = end - Duration::hours(1) - Duration::hours(ROLLUP_LOOKBACK_HOURS);
        assert!(raw_purge_limit(end) <= next_start);
    }
}
