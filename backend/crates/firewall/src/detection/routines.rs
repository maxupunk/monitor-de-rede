//! Rotinas periódicas do motor de detecção (executadas no líder, ADR 025).
//!
//! Expõe [`detection_routines`] para `@orquestracao` compor em
//! `crates/firewall/src/services/mod.rs::routines()`.

use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Duration as ChronoDuration, Timelike, Utc};
use loco_rs::app::AppContext;
use netmonitor_core::{
    areas::Area,
    models::_entities::maintenance_windows,
    routines::{cadence, Cycle, Routine},
    shared::errors::AppResult,
};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};

use crate::{
    detection::{
        ai_tools::{aggregate_hourly_rows, classify_direction_bytes, local_fixed_offset},
        detectors::hourly_baseline::{
            compute_stats_from_buckets, evaluate_hourly_baseline, HourlyBaselineEvaluationInput,
            HourlyMetric,
        },
        suppressions_service, DetectionEngine,
    },
    entities::{firewall_targets, firewall_traffic_1m, firewall_traffic_hourly},
    reputation::ReputationSyncRoutine,
};

const HOURLY_BASELINE_CADENCE_SECS: i64 = 300; // 5 minutos

/// Devolve as rotinas periódicas da frente de detecção e reputação.
#[must_use]
pub fn detection_routines(engine: DetectionEngine) -> Vec<Arc<dyn Routine>> {
    let rep_routine = Arc::new(ReputationSyncRoutine::new(engine.reputation().clone()));
    let baseline_routine = Arc::new(HourlyBaselineRoutine { engine });
    vec![rep_routine, baseline_routine]
}

/// Avalia desvios de baseline horária a cada 5 min comparando os últimos 15 min
/// em `firewall_traffic_1m` contra o slot histórico de 28 dias em
/// `firewall_traffic_hourly`.
pub struct HourlyBaselineRoutine {
    engine: DetectionEngine,
}

#[async_trait]
impl Routine for HourlyBaselineRoutine {
    fn name(&self) -> &'static str {
        "firewall_hourly_baseline"
    }

    fn area(&self) -> Area {
        Area::Core
    }

    async fn run(&self, ctx: &AppContext, cycle: Cycle) -> AppResult<()> {
        if !cadence::is_due(self.name(), HOURLY_BASELINE_CADENCE_SECS, cycle.now) {
            return Ok(());
        }

        let targets = firewall_targets::Entity::find()
            .filter(firewall_targets::Column::Enabled.eq(true))
            .all(&ctx.db)
            .await?;
        if targets.is_empty() {
            return Ok(());
        }

        let now = cycle.now;
        let since_28d = now - ChronoDuration::days(28);
        let since_15m = now - ChronoDuration::minutes(15);
        let tz = local_fixed_offset();

        // Carrega janelas de manutenção ativas no instante `now` (uma única consulta).
        let active_maintenances = maintenance_windows::Entity::find()
            .filter(maintenance_windows::Column::StartsAt.lte(now))
            .filter(maintenance_windows::Column::EndsAt.gte(now))
            .all(&ctx.db)
            .await
            .unwrap_or_default();

        for target in targets {
            let hourly_rows = firewall_traffic_hourly::Entity::find()
                .filter(firewall_traffic_hourly::Column::TargetId.eq(target.id))
                .filter(firewall_traffic_hourly::Column::HourBucket.gte(since_28d))
                .all(&ctx.db)
                .await?;
            let buckets = aggregate_hourly_rows(&hourly_rows);
            if buckets.is_empty() {
                continue;
            }

            let recent_rows = firewall_traffic_1m::Entity::find()
                .filter(firewall_traffic_1m::Column::TargetId.eq(target.id))
                .filter(firewall_traffic_1m::Column::BucketAt.gte(since_15m))
                .all(&ctx.db)
                .await?;
            if recent_rows.is_empty() {
                continue;
            }

            let mut bytes_out_15m = 0u64;
            let mut bytes_in_15m = 0u64;
            let mut new_conns_15m = 0u64;
            let mut dropped_15m = 0u64;
            for r in &recent_rows {
                let bytes = u64::try_from(r.allowed_bytes).unwrap_or(0);
                let (in_b, out_b) = classify_direction_bytes(&r.direction, bytes);
                bytes_in_15m = bytes_in_15m.saturating_add(in_b);
                bytes_out_15m = bytes_out_15m.saturating_add(out_b);
                new_conns_15m =
                    new_conns_15m.saturating_add(u64::try_from(r.new_conns).unwrap_or(0));
                dropped_15m = dropped_15m
                    .saturating_add(u64::try_from(r.blocked_packets).unwrap_or(0))
                    .saturating_add(u64::try_from(r.rejected_packets).unwrap_or(0));
            }

            let in_maintenance =
                target_in_maintenance(&active_maintenances, target.site_id, target.device_id, now);
            let suppressions =
                suppressions_service::load_active_rules(&ctx.db, target.id, now).await?;

            let checks = [
                (
                    HourlyMetric::BytesOut,
                    (bytes_out_15m as f64) * 4.0,
                    bytes_out_15m,
                ),
                (
                    HourlyMetric::BytesIn,
                    (bytes_in_15m as f64) * 4.0,
                    bytes_in_15m,
                ),
                (HourlyMetric::NewConns, (new_conns_15m as f64) * 4.0, 0),
                (HourlyMetric::DroppedConns, (dropped_15m as f64) * 4.0, 0),
            ];

            let mut findings = Vec::new();
            for (metric, projected_hourly, window_bytes) in checks {
                let stats = compute_stats_from_buckets(&buckets, metric, tz, now);
                let input = HourlyBaselineEvaluationInput {
                    target_id: target.id,
                    target_name: target.name.clone(),
                    site_id: target.site_id,
                    device_id: target.device_id,
                    metric,
                    current_hourly_rate: projected_hourly,
                    current_window_bytes: window_bytes,
                    explained_by_maintenance_or_backup: in_maintenance,
                    dominant_dest_ip: None,
                };
                if let Some(finding) = evaluate_hourly_baseline(&input, stats, &suppressions, now) {
                    findings.push(finding);
                }
            }

            if !findings.is_empty() {
                if let Err(error) = self.engine.deliver_findings(ctx, &findings).await {
                    tracing::warn!(
                        target_id = target.id,
                        %error,
                        "falha ao entregar alertas de baseline horária"
                    );
                }
            }

            // T-08: na virada da hora local, encerra escopos abertos da hora
            // anterior para evitar que alertas de baseline fiquem presos para sempre.
            let local_now = now.with_timezone(&tz);
            if local_now.minute() < 15 {
                if let Some(central) = crate::central::Central::from_context(ctx) {
                    let prev_hour = (local_now.hour() + 23) % 24;
                    for (metric, _, _) in checks {
                        let suffix = format!("{}:{prev_hour:02}", metric.as_str());
                        let scope =
                            netmonitor_core::alerts::contracts::AlertScopeKey::firewall_threat(
                                "hourly_baseline_deviation",
                                target.id,
                                &suffix,
                            );
                        let _ = central
                            .services()
                            .close_alert_scope(ctx, &scope, "Janela horária anterior encerrada")
                            .await;
                    }
                }
            }
        }

        Ok(())
    }
}

/// Verifica se alguma janela de manutenção ativa cobre o alvo (global, por site
/// ou por dispositivo).
#[must_use]
pub fn target_in_maintenance(
    windows: &[maintenance_windows::Model],
    target_site_id: Option<i64>,
    target_device_id: Option<i64>,
    now: DateTime<Utc>,
) -> bool {
    windows.iter().any(|w| {
        let start = w.starts_at.with_timezone(&Utc);
        let end = w.ends_at.with_timezone(&Utc);
        if now < start || now > end {
            return false;
        }
        match (w.device_id, w.site_id) {
            (Some(dev), _) => target_device_id == Some(dev),
            (None, Some(site)) => target_site_id == Some(site),
            (None, None) => true,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::detection::ai_tools::classify_direction_bytes;

    #[test]
    fn forward_conta_como_bytes_out_para_exfiltracao_em_roteadores_e_debian() {
        assert_eq!(classify_direction_bytes("forward", 500), (0, 500));
        assert_eq!(classify_direction_bytes("output", 500), (0, 500));
        assert_eq!(classify_direction_bytes("egress", 500), (0, 500));
        assert_eq!(classify_direction_bytes("input", 500), (500, 0));
    }

    #[test]
    fn maintenance_window_casa_por_device_site_ou_global() {
        let now = Utc::now();
        let make = |site_id, device_id| maintenance_windows::Model {
            id: 1,
            site_id,
            device_id,
            name: "Janela".into(),
            description: None,
            starts_at: (now - ChronoDuration::minutes(10)).into(),
            ends_at: (now + ChronoDuration::minutes(10)).into(),
            created_by: None,
            created_at: now.into(),
            updated_at: now.into(),
        };
        assert!(target_in_maintenance(
            &[make(None, None)],
            Some(1),
            Some(2),
            now
        ));
        assert!(target_in_maintenance(
            &[make(Some(1), None)],
            Some(1),
            Some(2),
            now
        ));
        assert!(!target_in_maintenance(
            &[make(Some(9), None)],
            Some(1),
            Some(2),
            now
        ));
        assert!(target_in_maintenance(
            &[make(None, Some(2))],
            Some(1),
            Some(2),
            now
        ));
        assert!(!target_in_maintenance(
            &[make(None, Some(9))],
            Some(1),
            Some(2),
            now
        ));
    }
}
