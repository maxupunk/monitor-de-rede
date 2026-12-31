//! Firewall multi-servidor do NetMonitor (ADR 036).
//!
//! Depende exclusivamente de `netmonitor-core` e `netmonitor-agent-protocol`
//! (ADR 017). Pertence à `Area::Core` (ADR 017/019).
//!
//! Todos os submódulos estão declarados aqui desde a F0 para que cada agente
//! trabalhe de forma isolada na sua subpasta sem editar `lib.rs`.

pub mod agent;
pub mod ai;
pub mod central;
pub mod controllers;
pub mod detection;
pub mod driver;
pub mod drivers;
pub mod entities;
pub mod memory;
pub mod migrations;
pub mod model;
pub mod reputation;
pub mod services;
pub mod traffic;
pub mod views;

use std::sync::Arc;

use loco_rs::controller::Routes;
use netmonitor_core::{
    ai::tools::AiToolHandler,
    routines::{RetentionJob, Routine},
};

/// Rotas HTTP sob `/api/firewall/*`.
#[must_use]
pub fn routes() -> Routes {
    controllers::routes()
}

/// Rotinas periódicas do firewall (reconciliação, expiração, drift, sync).
#[must_use]
pub fn routines() -> Vec<Arc<dyn Routine>> {
    services::routines()
}

/// Jobs de retenção (rollups de tráfego, hits e revisões antigas).
#[must_use]
pub fn retention_jobs() -> Vec<Arc<dyn RetentionJob>> {
    services::retention_jobs()
}

/// Ferramentas da IA do `ToolGroup::Firewall`.
#[must_use]
pub fn ai_tools() -> Vec<Box<dyn AiToolHandler>> {
    ai::tools()
}
