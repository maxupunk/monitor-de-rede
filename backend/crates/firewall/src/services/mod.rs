//! Serviços de negócio do módulo Firewall (orquestração F2 — ADR 036).

pub mod anti_lockout;
pub mod apply;
pub mod audit;
pub mod plan;
pub mod presets;
pub mod quick_blocks;
pub mod revisions;
pub mod routines;
pub mod sse;
pub mod targets;
pub mod transport;

#[cfg(test)]
mod orchestration_tests;

use std::sync::Arc;

use netmonitor_core::routines::{RetentionJob, Routine};

/// Rotinas periódicas do módulo Firewall (reconciliação, expiração, detecção,
/// reputação, rollup horário, GeoIP e coleta remota 24/7).
#[must_use]
pub fn routines() -> Vec<Arc<dyn Routine>> {
    routines::all_routines()
}

/// Jobs de retenção do módulo Firewall (revisões/bloqueios antigos + telemetria
/// de tráfego).
#[must_use]
pub fn retention_jobs() -> Vec<Arc<dyn RetentionJob>> {
    routines::all_retention_jobs()
}
