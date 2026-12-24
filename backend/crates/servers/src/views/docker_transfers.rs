//! O que a tela de migrações entre servidores recebe (ADR 026).
//!
//! A visão de uma migração nunca leva o compose nem o `.env` — eles têm a
//! rota própria, só do administrador ([`DockerTransferFilesView`]).

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use netmonitor_core::models::docker_transfers;

use crate::docker::transfers::{
    plan::PlanCheck, repository, CopyMethod, TransferKind, TransferMode, TransferSpec,
    TransferStage, TransferStatus,
};

/// Uma migração, para a lista, o andamento e o cartão de decisão.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct DockerTransferView {
    #[ts(type = "number")]
    pub id: i64,
    pub kind: TransferKind,
    pub mode: TransferMode,
    pub copy_method: CopyMethod,
    pub status: TransferStatus,
    pub stage: Option<TransferStage>,
    pub source_host_key: String,
    pub source_host_name: String,
    pub source_ref: String,
    pub target_host_key: String,
    pub target_host_name: String,
    pub target_project: String,
    pub spec: TransferSpec,
    pub error: Option<String>,
    /// Dias de "origem guardada"; `None` é até o operador limpar.
    pub retain_days: Option<u32>,
    pub retain_until: Option<String>,
    pub created_by: Option<String>,
    pub decided_by: Option<String>,
    /// Agendada: quando começa.
    pub scheduled_for: Option<String>,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub created_at: String,
}

fn stage_of(raw: Option<&str>) -> Option<TransferStage> {
    raw.and_then(|raw| serde_json::from_value(serde_json::Value::String(raw.to_string())).ok())
}

impl DockerTransferView {
    #[must_use]
    pub fn new(transfer: &docker_transfers::Model) -> Self {
        Self {
            id: transfer.id,
            kind: TransferKind::parse(&transfer.kind).unwrap_or(TransferKind::Project),
            mode: TransferMode::parse(&transfer.mode).unwrap_or(TransferMode::Move),
            copy_method: CopyMethod::parse(&transfer.copy_method),
            status: repository::status_of(transfer).unwrap_or(TransferStatus::Failed),
            stage: stage_of(transfer.stage.as_deref()),
            source_host_key: transfer.source_host_key.clone(),
            source_host_name: transfer.source_host_name.clone(),
            source_ref: transfer.source_ref.clone(),
            target_host_key: transfer.target_host_key.clone(),
            target_host_name: transfer.target_host_name.clone(),
            target_project: transfer.target_project.clone(),
            spec: repository::spec_of(transfer).unwrap_or_default().public(),
            error: transfer.error.clone(),
            retain_days: transfer
                .retain_days
                .and_then(|days| u32::try_from(days).ok()),
            retain_until: transfer.retain_until.map(|at| at.to_rfc3339()),
            created_by: transfer.created_by.clone(),
            decided_by: transfer.decided_by.clone(),
            scheduled_for: transfer.scheduled_for.map(|at| at.to_rfc3339()),
            started_at: transfer.started_at.map(|at| at.to_rfc3339()),
            finished_at: transfer.finished_at.map(|at| at.to_rfc3339()),
            created_at: transfer.created_at.to_rfc3339(),
        }
    }
}

/// O resultado da conferência, com o compose e o `.env` propostos para o
/// operador revisar (e editar) antes de confirmar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct DockerTransferPlanView {
    pub kind: TransferKind,
    pub mode: TransferMode,
    pub source_host_name: String,
    pub target_host_name: String,
    pub target_project: String,
    pub checks: Vec<PlanCheck>,
    /// Algum bloqueio impede começar.
    pub blocked: bool,
    pub compose: String,
    pub env: String,
    pub spec: TransferSpec,
}

/// O compose e o `.env` gravados na migração — só do administrador.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct DockerTransferFilesView {
    pub compose: String,
    pub env: String,
}

/// O console inteiro, sob demanda (o ao vivo chega pelo SSE).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct DockerTransferLogView {
    #[ts(type = "number")]
    pub id: i64,
    pub log: String,
}
