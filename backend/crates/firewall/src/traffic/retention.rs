//! Job de retenção (`RetentionJob`) e rotinas periódicas (`Routine`) do
//! subsistema de tráfego do Firewall (ADR 017 / ADR 025).
//!
//! - `FirewallTrafficRetentionJob`: purga em lotes de 2.000 linhas com pausa
//!   de 100 ms (padrão `data_pruner.rs`) para `firewall_traffic_1m` (14 d),
//!   `firewall_rule_hits_1m` (14 d) e `firewall_traffic_hourly` (mín. 31 d,
//!   padrão 120 d via `system_settings.history_retention`).
//! - `FirewallTrafficRollupRoutine`: roda no líder (`Area::Core`) executando
//!   rollup horário (15 min), sincronização GeoIP DB-IP Lite (24 h, ligado por
//!   padrão com fail-open) e coleta 24/7 leve OpenWrt/MikroTik (60 s).

use std::time::Duration as StdDuration;

use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};
use loco_rs::app::AppContext;
use netmonitor_core::{
    areas::Area,
    models::_entities::{
        firewall_rule_hits_1m, firewall_traffic_1m, firewall_traffic_hourly, system_settings,
    },
    routines::{cadence, retention_days, Cycle, RetentionJob, Routine},
    shared::{errors::AppResult, transaction::begin_write},
};
use sea_orm::{ColumnTrait, Condition, DatabaseConnection, EntityTrait, QueryFilter, QuerySelect};

use super::{geoip, store};

pub const DEFAULT_RETENTION_FIREWALL_TRAFFIC_DAYS: i64 = 14;
pub const DEFAULT_HOURLY_RETENTION_DAYS: i64 = 120;
pub const MIN_HOURLY_RETENTION_DAYS: i64 = 31;
const DELETE_BATCH_SIZE: u64 = 2_000;
const BATCH_PAUSE: StdDuration = StdDuration::from_millis(100);

const HOURLY_ROLLUP_CADENCE_SECS: i64 = 15 * 60;
const GEOIP_SYNC_CADENCE_SECS: i64 = 24 * 60 * 60;
const TARGET_SYNC_CADENCE_SECS: i64 = 5 * 60;

/// Job de retenção das 3 tabelas de telemetria de tráfego do firewall.
pub struct FirewallTrafficRetentionJob;

#[async_trait]
impl RetentionJob for FirewallTrafficRetentionJob {
    fn name(&self) -> &'static str {
        "firewall_traffic_retention"
    }

    fn area(&self) -> Area {
        Area::Core
    }

    async fn prune(&self, db: &DatabaseConnection, now: DateTime<Utc>) -> AppResult<u64> {
        let traffic_days = retention_days(
            "RETENTION_FIREWALL_TRAFFIC_DAYS",
            DEFAULT_RETENTION_FIREWALL_TRAFFIC_DAYS,
        );
        let hourly_days = load_hourly_retention_days(db).await;

        let traffic_cutoff = (now - Duration::days(traffic_days)).fixed_offset();
        let hourly_cutoff = (now - Duration::days(hourly_days)).fixed_offset();

        let deleted_1m = delete_in_batches::<firewall_traffic_1m::Entity, _>(
            db,
            firewall_traffic_1m::Column::Id,
            Condition::all().add(firewall_traffic_1m::Column::BucketAt.lt(traffic_cutoff)),
        )
        .await?;

        let deleted_hits = delete_in_batches::<firewall_rule_hits_1m::Entity, _>(
            db,
            firewall_rule_hits_1m::Column::Id,
            Condition::all().add(firewall_rule_hits_1m::Column::BucketAt.lt(traffic_cutoff)),
        )
        .await?;

        let deleted_hourly = delete_in_batches::<firewall_traffic_hourly::Entity, _>(
            db,
            firewall_traffic_hourly::Column::Id,
            Condition::all().add(firewall_traffic_hourly::Column::HourBucket.lt(hourly_cutoff)),
        )
        .await?;

        Ok(deleted_1m + deleted_hits + deleted_hourly)
    }
}

/// Lê `system_settings.history_retention` respeitando o piso de 31 dias para
/// garantir >= 4 semanas à baseline horária (`deteccao_ameacas.md`).
async fn load_hourly_retention_days(db: &DatabaseConnection) -> i64 {
    let setting = system_settings::Entity::find()
        .filter(system_settings::Column::Key.eq("history_retention"))
        .one(db)
        .await
        .ok()
        .flatten();
    let parsed = setting
        .and_then(|m| m.value)
        .and_then(|raw| {
            serde_json::from_str::<serde_json::Value>(&raw)
                .ok()
                .and_then(|v| {
                    v.get("days")
                        .or_else(|| v.get("hourlyDays"))
                        .and_then(serde_json::Value::as_i64)
                })
                .or_else(|| raw.trim().parse::<i64>().ok())
        })
        .unwrap_or(DEFAULT_HOURLY_RETENTION_DAYS);
    parsed.max(MIN_HOURLY_RETENTION_DAYS)
}

async fn delete_in_batches<E, C>(
    db: &DatabaseConnection,
    id_col: C,
    filter: Condition,
) -> AppResult<u64>
where
    E: EntityTrait,
    C: ColumnTrait + Copy,
{
    let mut total = 0_u64;
    loop {
        let ids: Vec<i64> = E::find()
            .select_only()
            .column(id_col)
            .filter(filter.clone())
            .limit(DELETE_BATCH_SIZE)
            .into_tuple()
            .all(db)
            .await?;
        if ids.is_empty() {
            break;
        }
        let batch_len = ids.len() as u64;
        let txn = begin_write(db).await?;
        let res = E::delete_many()
            .filter(id_col.is_in(ids))
            .exec(&txn)
            .await?;
        txn.commit().await?;
        total = total.saturating_add(res.rows_affected);
        if batch_len < DELETE_BATCH_SIZE {
            break;
        }
        tokio::time::sleep(BATCH_PAUSE).await;
    }
    Ok(total)
}

/// Rotina periódica no líder para rollup horário e sync GeoIP DB-IP Lite.
pub struct FirewallTrafficMaintenanceRoutine;

#[async_trait]
impl Routine for FirewallTrafficMaintenanceRoutine {
    fn name(&self) -> &'static str {
        "firewall_traffic_maintenance"
    }

    fn area(&self) -> Area {
        Area::Core
    }

    async fn run(&self, ctx: &AppContext, cycle: Cycle) -> AppResult<()> {
        if cadence::is_due(
            "firewall_traffic_targets_sync",
            TARGET_SYNC_CADENCE_SECS,
            cycle.now,
        ) {
            if let Some(service) = super::coordinator::FirewallTrafficService::from_context(ctx) {
                if let Err(err) = service.sync_targets_from_db(&ctx.db).await {
                    tracing::warn!(%err, "falha ao sincronizar alvos de tráfego do firewall");
                }
            }
        }

        if cadence::is_due(
            "firewall_traffic_hourly_rollup",
            HOURLY_ROLLUP_CADENCE_SECS,
            cycle.now,
        ) {
            if let Err(err) = store::rollup_hourly(&ctx.db, cycle.now, 2).await {
                tracing::warn!(%err, "falha no rollup horário de tráfego do firewall");
            }
        }

        // Em `Environment::Test` nenhuma rotina periódica baixa bases públicas
        // da internet (AGENTS.md §4): baixar DB-IP Lite no `run_cycle` poluía o
        // diretório temporário e fazia os testes seguintes reparsearem ~11 MiB.
        if ctx.environment != loco_rs::environment::Environment::Test
            && cadence::is_due("firewall_geoip_sync", GEOIP_SYNC_CADENCE_SECS, cycle.now)
        {
            if let Some(service) = super::coordinator::FirewallTrafficService::from_context(ctx) {
                let enabled = geoip::load_enabled_setting(&ctx.db).await;
                service.geoip.set_enabled_in_memory(enabled);
                if enabled {
                    let enricher = service.geoip.clone();
                    let now = cycle.now;
                    if cycle.detached {
                        tokio::spawn(async move {
                            let _ = enricher.sync_now(now).await;
                        });
                    } else {
                        let _ = enricher.sync_now(now).await;
                    }
                }
            }
        }
        Ok(())
    }
}
