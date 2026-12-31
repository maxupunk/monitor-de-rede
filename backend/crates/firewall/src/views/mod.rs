//! DTOs de resposta, entrada e payloads SSE do módulo Firewall (ADR 036).
//!
//! Todos os DTOs usam `camelCase` (`tests/conventions/camel_case.rs`) e
//! derivam `ts_rs::TS` para manter contrato único com o frontend Flutter.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use ts_rs::TS;
use uuid::Uuid;

use crate::{
    driver::{
        ApplyMode, ApplyPlan, ApplyReceipt, ConfirmReceipt, DiagnosticSeverity, DriverCapabilities,
        DriverDiagnostic, DryRunResult, ImportItem, ObservedState, RenderedArtifact,
        RollbackReceipt,
    },
    model::{
        AgentFirewallPermission, CanonicalRuleset, CoexistenceMode, DefaultPolicies, DriverKind,
        FirewallRule, FirewallTargetStatus, ManagementGuard, PendingTxSummary, PolicyAction,
        QuickBlockDirection, QuickBlockStatus, RevisionStatus, TargetKind,
    },
};

/// Aviso de coexistência ou estado não gerenciado exibido no resumo do alvo.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct FirewallUnmanagedWarningView {
    pub code: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manager: Option<String>,
    pub severity: String,
}

/// Resumo de um alvo gerenciado (`GET /api/firewall/targets` e SSE `firewall:snapshot`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct FirewallTargetSummary {
    #[ts(type = "number")]
    pub id: i64,
    pub name: String,
    pub target_kind: TargetKind,
    pub driver_kind: DriverKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "number | null")]
    pub probe_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "number | null")]
    pub device_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "number | null")]
    pub site_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site_name: Option<String>,
    pub status: FirewallTargetStatus,
    pub agent_permission: AgentFirewallPermission,
    pub can_apply: bool,
    pub capabilities: DriverCapabilities,
    pub management_guard_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "number | null")]
    pub active_revision_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_revision_version: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "number | null")]
    pub draft_revision_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_tx: Option<PendingTxSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unmanaged_warning: Option<FirewallUnmanagedWarningView>,
    pub active_blocks_count: i64,
    pub open_threats_count: i64,
    pub rules_count: usize,
    pub default_input_policy: PolicyAction,
    pub default_forward_policy: PolicyAction,
    pub default_output_policy: PolicyAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_inspected_at: Option<DateTime<Utc>>,
    pub coexistence_mode: CoexistenceMode,
    #[serde(default)]
    pub current_agent_policy: Vec<String>,
    pub is_local_agent: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_state_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

/// Detalhe de um alvo (`GET /api/firewall/targets/{id}`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct FirewallTargetDetail {
    #[serde(flatten)]
    pub summary: FirewallTargetSummary,
    pub management_guard: ManagementGuard,
    pub enabled: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Entrada de criação de alvo (`POST /api/firewall/targets`).
#[derive(Debug, Clone, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct CreateTargetInput {
    pub name: String,
    pub target_kind: TargetKind,
    pub driver_kind: DriverKind,
    #[serde(default)]
    #[ts(type = "number | null")]
    pub probe_id: Option<i64>,
    #[serde(default)]
    #[ts(type = "number | null")]
    pub device_id: Option<i64>,
    #[serde(default)]
    #[ts(type = "number | null")]
    pub site_id: Option<i64>,
    #[serde(default)]
    pub coexistence_mode: Option<CoexistenceMode>,
    #[serde(default)]
    pub management_guard: Option<ManagementGuard>,
}

/// Entrada de atualização de alvo (`PUT /api/firewall/targets/{id}`).
#[derive(Debug, Clone, Default, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct UpdateTargetInput {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub coexistence_mode: Option<CoexistenceMode>,
    #[serde(default)]
    pub management_guard: Option<ManagementGuard>,
    /// Obrigatório ao desligar `managementGuard.enabled = false` (nome exato do alvo).
    #[serde(default)]
    pub confirm_disable_guard_target_name: Option<String>,
}

/// Relatório de verificação de ambiente (`POST /api/firewall/targets/{id}/probe`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct FirewallProbeReport {
    pub ready: bool,
    pub capabilities: DriverCapabilities,
    #[serde(default)]
    pub detected_managers: Vec<String>,
    #[serde(default)]
    pub interfaces: Vec<String>,
    #[serde(default)]
    pub diagnostics: Vec<String>,
    pub in_container_isolated_netns: bool,
    pub missing_cap_net_admin: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Resposta de `POST /api/firewall/targets/{id}/inspect`.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct FirewallInspectResponse {
    pub target: FirewallTargetSummary,
    pub observed: ObservedState,
}

/// Entrada de `POST /api/firewall/targets/{id}/import`.
#[derive(Debug, Clone, Default, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct ImportTargetInput {
    #[serde(default)]
    pub include_unmanaged_rules: bool,
    #[serde(default)]
    pub preserve_existing_zones: bool,
    #[serde(default)]
    pub change_note: Option<String>,
}

/// Resposta de `POST /api/firewall/targets/{id}/import`.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct FirewallImportResponse {
    #[ts(type = "number")]
    pub revision_id: i64,
    pub version: i32,
    pub canonical: CanonicalRuleset,
    pub items: Vec<ImportItem>,
    pub warnings: Vec<DriverDiagnostic>,
    pub source_state_hash: String,
}

/// Resumo de diff de uma revisão.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct RevisionDiffCounts {
    pub added: usize,
    pub modified: usize,
    pub removed: usize,
}

/// Resumo de revisão (`GET /api/firewall/targets/{id}/revisions`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct FirewallRevisionSummary {
    #[ts(type = "number")]
    pub id: i64,
    #[ts(type = "number")]
    pub target_id: i64,
    pub version: i32,
    pub status: RevisionStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change_note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_by_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied_by_name: Option<String>,
    pub created_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmed_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rolled_back_at: Option<DateTime<Utc>>,
    pub added_count: usize,
    pub modified_count: usize,
    pub removed_count: usize,
    pub diff_summary: RevisionDiffCounts,
}

/// Detalhe de revisão (`GET /api/firewall/targets/{id}/revisions/{revId}`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct FirewallRevisionDetail {
    #[serde(flatten)]
    pub summary: FirewallRevisionSummary,
    pub canonical: CanonicalRuleset,
    pub canonical_hash: String,
    #[serde(default)]
    pub rendered_artifacts: Vec<RenderedArtifact>,
}

/// Entrada de salvamento de rascunho (`POST /api/firewall/targets/{id}/draft`).
#[derive(Debug, Clone, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct SaveDraftInput {
    #[serde(default)]
    pub canonical: Option<CanonicalRuleset>,
    /// Opcional: cria o rascunho clonando uma revisão anterior do mesmo alvo.
    #[serde(default)]
    #[ts(type = "number | null")]
    pub from_revision_id: Option<i64>,
    #[serde(default)]
    pub change_note: Option<String>,
}

/// Resposta de salvamento de rascunho.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct SaveDraftResponse {
    #[ts(type = "number")]
    pub id: i64,
    #[ts(type = "number")]
    pub revision_id: i64,
    pub version: i32,
    pub canonical_hash: String,
}

/// Entrada de planejamento / simulação (`POST /api/firewall/targets/{id}/plan`).
#[derive(Debug, Clone, Default, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct PlanChangesInput {
    #[serde(default)]
    pub canonical: Option<CanonicalRuleset>,
    #[serde(default)]
    #[ts(type = "number | null")]
    pub revision_id: Option<i64>,
    /// Verdadeiro quando `operator` simula em memória (sem salvar nem aplicar).
    #[serde(default)]
    pub simulation_only: bool,
    /// Pula o dry-run remoto no alvo (útil quando o alvo está offline em modo simulação).
    #[serde(default)]
    pub skip_remote_dry_run: bool,
}

/// Visão normalizada do `dry_run` para a tela de prévia.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct PlanDryRunView {
    pub ok: bool,
    pub native_validated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    #[serde(default)]
    pub errors: Vec<String>,
    #[serde(default)]
    pub diagnostics: Vec<DriverDiagnostic>,
}

impl From<DryRunResult> for PlanDryRunView {
    fn from(result: DryRunResult) -> Self {
        let errors = result
            .diagnostics
            .iter()
            .filter(|d| d.severity == DiagnosticSeverity::Blocker)
            .map(|d| d.message.clone())
            .collect();
        Self {
            ok: result.ok,
            native_validated: result.native_validated,
            output: result.raw_output,
            errors,
            diagnostics: result.diagnostics,
        }
    }
}

/// Resposta de `POST /api/firewall/targets/{id}/plan`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct PlanChangesResponse {
    #[serde(flatten)]
    pub plan: ApplyPlan,
    pub dry_run: PlanDryRunView,
    pub simulation_only: bool,
    #[serde(default)]
    pub can_apply: bool,
}

/// Entrada de aplicação (`POST /api/firewall/targets/{id}/apply`).
#[derive(Debug, Clone, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct ApplyChangesInput {
    #[serde(default)]
    pub canonical: Option<CanonicalRuleset>,
    #[serde(default)]
    #[ts(type = "number | null")]
    pub revision_id: Option<i64>,
    /// Trava otimista obrigatória contra drift externo (`409 Conflict` se divergir).
    pub base_state_hash: String,
    /// `"commit_confirm"` (padrão) ou `"immediate"`.
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub confirm_timeout_secs: Option<u32>,
    #[serde(default)]
    pub change_note: Option<String>,
    /// Obrigatório se o ruleset aplicado tiver `managementGuard.enabled == false`.
    #[serde(default)]
    pub confirm_disable_guard_target_name: Option<String>,
}

impl ApplyChangesInput {
    /// Converte os campos da requisição para [`ApplyMode`], validando faixa 30..=600 s.
    #[must_use]
    pub fn resolve_mode(&self) -> ApplyMode {
        match self.mode.as_deref() {
            Some("immediate") => ApplyMode::Immediate,
            _ => {
                let secs = self.confirm_timeout_secs.unwrap_or(120).clamp(30, 600);
                ApplyMode::CommitConfirm { timeout_secs: secs }
            }
        }
    }
}

/// Entrada de confirmação ou reversão (`POST .../confirm` e `POST .../rollback`).
#[derive(Debug, Clone, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct TransactionActionInput {
    #[ts(type = "string")]
    pub transaction_id: Uuid,
}

/// Resposta de confirmação (`POST .../confirm`).
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct ConfirmResponse {
    #[serde(flatten)]
    pub receipt: ConfirmReceipt,
    pub target: FirewallTargetSummary,
}

/// Resposta de reversão (`POST .../rollback`).
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct RollbackResponse {
    #[serde(flatten)]
    pub receipt: RollbackReceipt,
    pub target: FirewallTargetSummary,
}

/// Resposta de criação de bloqueio rápido (`GET|POST /api/firewall/targets/{id}/quick-blocks`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct FirewallQuickBlockView {
    #[ts(type = "number")]
    pub id: i64,
    #[ts(type = "number")]
    pub target_id: i64,
    pub cidr: String,
    pub family: String,
    pub direction: QuickBlockDirection,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "number | null")]
    pub source_alert_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<DateTime<Utc>>,
    pub status: QuickBlockStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_by_name: Option<String>,
    pub created_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked_at: Option<DateTime<Utc>>,
}

/// Entrada de bloqueio rápido (`POST /api/firewall/targets/{id}/quick-blocks`).
#[derive(Debug, Clone, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct CreateQuickBlockInput {
    /// IP ou CIDR (ex.: `"198.51.100.42"` ou `"198.51.100.0/24"`).
    pub cidr: String,
    #[serde(default = "default_ingress")]
    pub direction: QuickBlockDirection,
    /// Prazo em segundos (`None` = permanente).
    #[serde(default)]
    pub ttl_secs: Option<u32>,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    #[ts(type = "number | null")]
    pub source_alert_id: Option<i64>,
}

const fn default_ingress() -> QuickBlockDirection {
    QuickBlockDirection::Ingress
}

/// Modelo pronto do Modo Básico (`GET /api/firewall/presets`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct FirewallPreset {
    pub id: String,
    pub title: String,
    pub description: String,
    pub recommended_for: Vec<DriverKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub defaults_override: Option<DefaultPolicies>,
    pub rules: Vec<FirewallRule>,
}

/// Etapa de progresso publicada no SSE `firewall:apply_progress`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum ApplyStage {
    Validating,
    BackingUp,
    Applying,
    PendingConfirm,
    Confirmed,
    RolledBack,
    Failed,
}

/// Payload SSE `firewall:snapshot`.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct FirewallSnapshotEvent {
    pub targets: Vec<FirewallTargetSummary>,
}

/// Payload SSE `firewall:target_updated`.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct FirewallTargetUpdatedEvent {
    pub target: FirewallTargetSummary,
}

/// Payload SSE `firewall:apply_progress` (inclui `remainingSecs` e `serverNow` contra clock skew).
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct FirewallApplyProgressEvent {
    #[ts(type = "number")]
    pub target_id: i64,
    #[ts(type = "string")]
    pub transaction_id: Uuid,
    pub stage: ApplyStage,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "number | null")]
    pub revision_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirm_deadline: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_secs: Option<u32>,
    pub server_now: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Recibo de apply enriquecido para resposta HTTP (compatível com [`ApplyReceipt`]).
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct ApplyChangesResponse {
    #[serde(flatten)]
    pub receipt: ApplyReceipt,
    pub version: i32,
    pub target: FirewallTargetSummary,
}
