//! Rotinas periódicas e retenção da camada de orquestração do Firewall (F2).
//!
//! Compõe em `services::mod` com as rotinas e retenção de `traffic` (F3) e
//! `detection`/`reputation` (F4). Todas rodam sob `Area::Core` no líder (ADR 025).

use std::{collections::HashSet, sync::Arc};

use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};
use loco_rs::app::AppContext;
use netmonitor_core::{
    areas::Area,
    models::_entities::{firewall_quick_blocks, firewall_revisions, firewall_targets},
    routines::{cadence, retention_days, Cycle, RetentionJob, Routine},
    shared::{errors::AppResult, transaction::begin_write},
};
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder};

use crate::{
    detection::{detection_routines, DetectionEngine},
    services::{apply, quick_blocks},
    traffic::{
        FirewallRemoteBackgroundRoutine, FirewallTrafficMaintenanceRoutine,
        FirewallTrafficRetentionJob,
    },
};

const RECONCILE_CADENCE_SECS: i64 = 15;
const DEFAULT_RETENTION_FIREWALL_AUDIT_DAYS: i64 = 90;
const KEEP_APPLIED_REVISIONS_PER_TARGET: usize = 20;

/// Rotina periódica (15 s) que reconcilia transações *commit-confirm* expiradas
/// e expira bloqueios rápidos vencidos.
pub struct FirewallReconcileRoutine;

#[async_trait]
impl Routine for FirewallReconcileRoutine {
    fn name(&self) -> &'static str {
        "firewall_reconcile"
    }

    fn area(&self) -> Area {
        Area::Core
    }

    async fn run(&self, ctx: &AppContext, cycle: Cycle) -> AppResult<()> {
        if !cadence::is_due(self.name(), RECONCILE_CADENCE_SECS, cycle.now) {
            return Ok(());
        }
        if let Err(err) = apply::reconcile_expired_transactions(ctx, cycle.now).await {
            tracing::warn!(%err, "falha ao reconciliar transações de firewall expiradas");
        }
        if let Err(err) = quick_blocks::expire_due_quick_blocks(ctx, cycle.now).await {
            tracing::warn!(%err, "falha ao expirar bloqueios rápidos vencidos");
        }
        Ok(())
    }
}

#[derive(Clone)]
struct CachedDetectionRoutines(Arc<Vec<Arc<dyn Routine>>>);

fn resolve_detection_routines(ctx: &AppContext) -> Arc<Vec<Arc<dyn Routine>>> {
    if let Some(cached) = ctx.shared_store.get::<CachedDetectionRoutines>() {
        return cached.0;
    }
    let engine = DetectionEngine::from_context(ctx);
    let routines = Arc::new(detection_routines(engine));
    ctx.shared_store
        .insert(CachedDetectionRoutines(routines.clone()));
    routines
}

/// Ponte leve que resolve e memoriza no `shared_store` as rotinas de detecção e
/// reputação (sem `static` global e preservando `seen_generation` entre ciclos).
pub struct FirewallDetectionBridgeRoutine;

#[async_trait]
impl Routine for FirewallDetectionBridgeRoutine {
    fn name(&self) -> &'static str {
        "firewall_detection_bridge"
    }

    fn area(&self) -> Area {
        Area::Core
    }

    async fn prepare(&self, ctx: &AppContext, cycle: Cycle) {
        for routine in resolve_detection_routines(ctx).iter() {
            routine.prepare(ctx, cycle).await;
        }
    }

    async fn run(&self, ctx: &AppContext, cycle: Cycle) -> AppResult<()> {
        for routine in resolve_detection_routines(ctx).iter() {
            if let Err(err) = routine.run(ctx, cycle).await {
                tracing::warn!(routine = routine.name(), %err, "rotina de detecção de firewall falhou");
            }
        }
        Ok(())
    }
}

/// Retenção de bloqueios rápidos encerrados e revisões antigas (`> 90 dias`),
/// preservando sempre revisões referenciadas e as últimas 20 aplicadas por alvo.
pub struct FirewallRevisionsRetentionJob;

#[async_trait]
impl RetentionJob for FirewallRevisionsRetentionJob {
    fn name(&self) -> &'static str {
        "firewall_revisions_retention"
    }

    fn area(&self) -> Area {
        Area::Core
    }

    async fn prune(&self, db: &DatabaseConnection, now: DateTime<Utc>) -> AppResult<u64> {
        let days = retention_days(
            "RETENTION_FIREWALL_REVISIONS_DAYS",
            DEFAULT_RETENTION_FIREWALL_AUDIT_DAYS,
        );
        let cutoff = (now - Duration::days(days)).fixed_offset();

        let mut deleted = 0u64;

        // 1. Bloqueios rápidos já encerrados (revoked/expired/failed) mais antigos que o corte.
        let closed_blocks = firewall_quick_blocks::Entity::find()
            .filter(firewall_quick_blocks::Column::Status.is_in(["revoked", "expired", "failed"]))
            .filter(firewall_quick_blocks::Column::CreatedAt.lt(cutoff))
            .all(db)
            .await?;

        if !closed_blocks.is_empty() {
            let ids: Vec<i64> = closed_blocks.into_iter().map(|b| b.id).collect();
            let txn = begin_write(db).await?;
            let res = firewall_quick_blocks::Entity::delete_many()
                .filter(firewall_quick_blocks::Column::Id.is_in(ids))
                .exec(&txn)
                .await?;
            txn.commit().await?;
            deleted = deleted.saturating_add(res.rows_affected);
        }

        // 2. Revisões antigas, preservando referências ativas e últimas 20 aplicadas/superseded.
        let targets = firewall_targets::Entity::find().all(db).await?;
        let mut protected_ids = HashSet::new();
        for t in &targets {
            if let Some(id) = t.desired_revision_id {
                protected_ids.insert(id);
            }
            if let Some(id) = t.applied_revision_id {
                protected_ids.insert(id);
            }
            if let Some(id) = t.pending_revision_id {
                protected_ids.insert(id);
            }
        }

        let mut to_delete = Vec::new();
        for t in &targets {
            let revs = firewall_revisions::Entity::find()
                .filter(firewall_revisions::Column::TargetId.eq(t.id))
                .order_by_desc(firewall_revisions::Column::Version)
                .all(db)
                .await?;
            let mut kept_applied = 0usize;
            for rev in revs {
                if protected_ids.contains(&rev.id) {
                    continue;
                }
                if matches!(rev.status.as_str(), "applied" | "superseded") {
                    kept_applied += 1;
                    if kept_applied <= KEEP_APPLIED_REVISIONS_PER_TARGET {
                        continue;
                    }
                }
                if rev.created_at < cutoff {
                    to_delete.push(rev.id);
                }
            }
        }

        if !to_delete.is_empty() {
            let txn = begin_write(db).await?;
            let res = firewall_revisions::Entity::delete_many()
                .filter(firewall_revisions::Column::Id.is_in(to_delete))
                .exec(&txn)
                .await?;
            txn.commit().await?;
            deleted = deleted.saturating_add(res.rows_affected);
        }

        Ok(deleted)
    }
}

/// Composição completa das rotinas periódicas do crate `firewall`.
#[must_use]
pub fn all_routines() -> Vec<Arc<dyn Routine>> {
    vec![
        Arc::new(FirewallReconcileRoutine),
        Arc::new(FirewallDetectionBridgeRoutine),
        Arc::new(FirewallTrafficMaintenanceRoutine),
        Arc::new(FirewallRemoteBackgroundRoutine),
    ]
}

/// Composição completa dos jobs de retenção do crate `firewall`.
#[must_use]
pub fn all_retention_jobs() -> Vec<Arc<dyn RetentionJob>> {
    vec![
        Arc::new(FirewallRevisionsRetentionJob),
        Arc::new(FirewallTrafficRetentionJob),
    ]
}
