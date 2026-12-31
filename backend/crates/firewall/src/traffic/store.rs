//! Persistência de telemetria de tráfego em PostgreSQL 18 e SQLite (`AGENTS.md §3`).
//!
//! - Toda escrita usa `shared::transaction::begin_write` (ou `begin_snapshot_write`
//!   no rollup horário — ADR 025).
//! - Upsert idempotente pelas chaves naturais de cada tabela, seguro para
//!   entrega confirmada (`Body::Delivery`) e reenvios após queda da central.
//! - Regras sem acertos (`packets == 0`) não geram escrita em `firewall_rule_hits_1m`.

use std::collections::HashMap;

use chrono::{DateTime, Duration, DurationRound, TimeDelta, Utc};
use netmonitor_core::{
    models::_entities::{firewall_rule_hits_1m, firewall_traffic_1m, firewall_traffic_hourly},
    shared::{
        errors::AppResult,
        transaction::{begin_snapshot_write, begin_write},
    },
};
use sea_orm::{ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, Set};

use super::model::{RuleHitDelta, ZoneCounterSummary};

/// Relógio de agente adiantado além de 5 min cai no minuto da central (ADR 011).
const MAX_CLOCK_SKEW_MINUTES: i64 = 5;

/// Trunca um instante para o início do minuto UTC.
#[must_use]
pub fn minute_floor(at: DateTime<Utc>) -> DateTime<Utc> {
    at.duration_trunc(TimeDelta::minutes(1)).unwrap_or(at)
}

/// Trunca um instante para o início da hora UTC.
#[must_use]
pub fn hour_floor(at: DateTime<Utc>) -> DateTime<Utc> {
    at.duration_trunc(TimeDelta::hours(1)).unwrap_or(at)
}

/// Protege contra relógio adiantado no agente remoto (igual `agents/inbound.rs`).
#[must_use]
pub fn sanitize_bucket(bucket: DateTime<Utc>, now: DateTime<Utc>) -> DateTime<Utc> {
    if bucket > now + Duration::minutes(MAX_CLOCK_SKEW_MINUTES) {
        minute_floor(now)
    } else {
        minute_floor(bucket)
    }
}

/// Grava/atualiza (upsert idempotente) um lote de contadores por minuto em
/// `firewall_traffic_1m` dentro de `begin_write`.
pub async fn save_traffic_1m(
    db: &DatabaseConnection,
    target_id: i64,
    bucket_at: DateTime<Utc>,
    zones: &[ZoneCounterSummary],
    now: DateTime<Utc>,
) -> AppResult<usize> {
    if zones.is_empty() {
        return Ok(0);
    }
    let bucket = sanitize_bucket(bucket_at, now).fixed_offset();
    let created_at = now.fixed_offset();
    let txn = begin_write(db).await?;
    let mut written = 0usize;

    for z in zones {
        let dir = match z.direction {
            crate::model::RuleDirection::Input => "input",
            crate::model::RuleDirection::Output => "output",
            crate::model::RuleDirection::Forward => "forward",
        };
        let existing = firewall_traffic_1m::Entity::find()
            .filter(firewall_traffic_1m::Column::TargetId.eq(target_id))
            .filter(firewall_traffic_1m::Column::BucketAt.eq(bucket))
            .filter(firewall_traffic_1m::Column::ZoneId.eq(&z.zone_id))
            .filter(firewall_traffic_1m::Column::Direction.eq(dir))
            .one(&txn)
            .await?;

        let allowed_bytes = clamp_i64(z.allowed_bytes);
        let allowed_packets = clamp_i64(z.allowed_packets);
        let blocked_packets = clamp_i64(z.dropped_packets);
        let rejected_packets = clamp_i64(z.rejected_packets);
        let new_conns = i32::try_from(z.new_conns).unwrap_or(i32::MAX);
        let active_conns_max = i32::try_from(z.active_conns).unwrap_or(i32::MAX);
        let syn_packets = clamp_i64(z.syn_packets);
        let udp_packets = clamp_i64(z.udp_packets);
        let icmp_packets = clamp_i64(z.icmp_packets);
        let invalid_packets = clamp_i64(z.invalid_packets);

        if let Some(model) = existing {
            let mut active: firewall_traffic_1m::ActiveModel = model.into();
            active.allowed_bytes = Set(allowed_bytes);
            active.allowed_packets = Set(allowed_packets);
            active.blocked_packets = Set(blocked_packets);
            active.rejected_packets = Set(rejected_packets);
            active.new_conns = Set(new_conns);
            active.active_conns_max = Set(active_conns_max);
            active.syn_packets = Set(syn_packets);
            active.udp_packets = Set(udp_packets);
            active.icmp_packets = Set(icmp_packets);
            active.invalid_packets = Set(invalid_packets);
            active.conntrack_usage_pct = Set(z.conntrack_usage_pct);
            active.update(&txn).await?;
        } else {
            let active = firewall_traffic_1m::ActiveModel {
                target_id: Set(target_id),
                bucket_at: Set(bucket),
                zone_id: Set(z.zone_id.clone()),
                direction: Set(dir.to_string()),
                allowed_bytes: Set(allowed_bytes),
                allowed_packets: Set(allowed_packets),
                blocked_packets: Set(blocked_packets),
                rejected_packets: Set(rejected_packets),
                new_conns: Set(new_conns),
                active_conns_max: Set(active_conns_max),
                syn_packets: Set(syn_packets),
                udp_packets: Set(udp_packets),
                icmp_packets: Set(icmp_packets),
                invalid_packets: Set(invalid_packets),
                conntrack_usage_pct: Set(z.conntrack_usage_pct),
                created_at: Set(created_at),
                ..Default::default()
            };
            active.insert(&txn).await?;
        }
        written += 1;
    }

    txn.commit().await?;
    Ok(written)
}

/// Grava/atualiza deltas de acertos por regra em `firewall_rule_hits_1m`.
/// Ignora regras com `delta_packets == 0` para economizar disco.
pub async fn save_rule_hits_1m(
    db: &DatabaseConnection,
    target_id: i64,
    bucket_at: DateTime<Utc>,
    hits: &[RuleHitDelta],
    now: DateTime<Utc>,
) -> AppResult<usize> {
    let active_hits: Vec<&RuleHitDelta> = hits.iter().filter(|h| h.delta_packets > 0).collect();
    if active_hits.is_empty() {
        return Ok(0);
    }
    let bucket = sanitize_bucket(bucket_at, now).fixed_offset();
    let created_at = now.fixed_offset();
    let txn = begin_write(db).await?;
    let mut written = 0usize;

    for hit in active_hits {
        let existing = firewall_rule_hits_1m::Entity::find()
            .filter(firewall_rule_hits_1m::Column::TargetId.eq(target_id))
            .filter(firewall_rule_hits_1m::Column::RuleId.eq(&hit.rule_id))
            .filter(firewall_rule_hits_1m::Column::BucketAt.eq(bucket))
            .one(&txn)
            .await?;

        let packets = clamp_i64(hit.delta_packets);
        let bytes = clamp_i64(hit.delta_bytes);

        if let Some(model) = existing {
            let mut active: firewall_rule_hits_1m::ActiveModel = model.into();
            active.packets = Set(packets);
            active.bytes = Set(bytes);
            active.update(&txn).await?;
        } else {
            let active = firewall_rule_hits_1m::ActiveModel {
                target_id: Set(target_id),
                rule_id: Set(hit.rule_id.clone()),
                bucket_at: Set(bucket),
                packets: Set(packets),
                bytes: Set(bytes),
                created_at: Set(created_at),
                ..Default::default()
            };
            active.insert(&txn).await?;
        }
        written += 1;
    }

    txn.commit().await?;
    Ok(written)
}

/// Agrega `firewall_traffic_1m` das últimas `lookback_hours` (padrão 2 h) em
/// `firewall_traffic_hourly` dentro de `begin_snapshot_write` (ADR 025).
/// Compartilhado com o detector `hourly_baseline_deviation` (`deteccao_ameacas.md`).
pub async fn rollup_hourly(
    db: &DatabaseConnection,
    now: DateTime<Utc>,
    lookback_hours: i64,
) -> AppResult<usize> {
    let cutoff = (hour_floor(now) - Duration::hours(lookback_hours.max(1))).fixed_offset();
    let created_at = now.fixed_offset();
    let txn = begin_snapshot_write(db).await?;

    let rows = firewall_traffic_1m::Entity::find()
        .filter(firewall_traffic_1m::Column::BucketAt.gte(cutoff))
        .all(&txn)
        .await?;

    #[derive(Default)]
    struct HourAcc {
        allowed_bytes: i64,
        allowed_packets: i64,
        blocked_packets: i64,
        rejected_packets: i64,
        new_conns: i64,
        active_conns_max: i32,
        syn_packets: i64,
        conntrack_usage_pct_max: f32,
        sample_minutes: i32,
    }

    let mut buckets: HashMap<(i64, DateTime<Utc>, String, String), HourAcc> = HashMap::new();
    for r in rows {
        let hour = hour_floor(r.bucket_at.with_timezone(&Utc));
        let acc = buckets
            .entry((r.target_id, hour, r.zone_id, r.direction))
            .or_default();
        acc.allowed_bytes = acc.allowed_bytes.saturating_add(r.allowed_bytes);
        acc.allowed_packets = acc.allowed_packets.saturating_add(r.allowed_packets);
        acc.blocked_packets = acc.blocked_packets.saturating_add(r.blocked_packets);
        acc.rejected_packets = acc.rejected_packets.saturating_add(r.rejected_packets);
        acc.new_conns = acc.new_conns.saturating_add(i64::from(r.new_conns));
        acc.active_conns_max = acc.active_conns_max.max(r.active_conns_max);
        acc.syn_packets = acc.syn_packets.saturating_add(r.syn_packets);
        if r.conntrack_usage_pct > acc.conntrack_usage_pct_max {
            acc.conntrack_usage_pct_max = r.conntrack_usage_pct;
        }
        acc.sample_minutes = acc.sample_minutes.saturating_add(1);
    }

    let mut written = 0usize;
    for ((target_id, hour, zone_id, direction), acc) in buckets {
        let hour_tz = hour.fixed_offset();
        let existing = firewall_traffic_hourly::Entity::find()
            .filter(firewall_traffic_hourly::Column::TargetId.eq(target_id))
            .filter(firewall_traffic_hourly::Column::HourBucket.eq(hour_tz))
            .filter(firewall_traffic_hourly::Column::ZoneId.eq(&zone_id))
            .filter(firewall_traffic_hourly::Column::Direction.eq(&direction))
            .one(&txn)
            .await?;

        if let Some(model) = existing {
            let mut active: firewall_traffic_hourly::ActiveModel = model.into();
            active.allowed_bytes = Set(acc.allowed_bytes);
            active.allowed_packets = Set(acc.allowed_packets);
            active.blocked_packets = Set(acc.blocked_packets);
            active.rejected_packets = Set(acc.rejected_packets);
            active.new_conns = Set(acc.new_conns);
            active.active_conns_max = Set(acc.active_conns_max);
            active.syn_packets = Set(acc.syn_packets);
            active.conntrack_usage_pct_max = Set(acc.conntrack_usage_pct_max);
            active.sample_minutes = Set(acc.sample_minutes);
            active.update(&txn).await?;
        } else {
            let active = firewall_traffic_hourly::ActiveModel {
                target_id: Set(target_id),
                hour_bucket: Set(hour_tz),
                zone_id: Set(zone_id),
                direction: Set(direction),
                allowed_bytes: Set(acc.allowed_bytes),
                allowed_packets: Set(acc.allowed_packets),
                blocked_packets: Set(acc.blocked_packets),
                rejected_packets: Set(acc.rejected_packets),
                new_conns: Set(acc.new_conns),
                active_conns_max: Set(acc.active_conns_max),
                syn_packets: Set(acc.syn_packets),
                conntrack_usage_pct_max: Set(acc.conntrack_usage_pct_max),
                sample_minutes: Set(acc.sample_minutes),
                created_at: Set(created_at),
                ..Default::default()
            };
            active.insert(&txn).await?;
        }
        written += 1;
    }

    txn.commit().await?;
    Ok(written)
}

#[must_use]
fn clamp_i64(val: u64) -> i64 {
    i64::try_from(val).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    #[test]
    fn sanitize_bucket_corrige_relogio_adiantado() {
        let now = Utc.with_ymd_and_hms(2026, 12, 30, 12, 10, 45).unwrap();
        let past = Utc.with_ymd_and_hms(2026, 12, 30, 11, 5, 12).unwrap();
        assert_eq!(
            sanitize_bucket(past, now),
            Utc.with_ymd_and_hms(2026, 12, 30, 11, 5, 0).unwrap()
        );
        let future = now + Duration::minutes(30);
        assert_eq!(
            sanitize_bucket(future, now),
            Utc.with_ymd_and_hms(2026, 12, 30, 12, 10, 0).unwrap()
        );
    }
}
