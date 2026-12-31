//! Porta hexagonal `FirewallDriver` e contratos de compilação/E/S (ADR 036).
//!
//! Mantém o núcleo de compilação, parsing e importação 100% puro (com `now`
//! recebido em [`CompileContext`], ADR 028) e a borda de E/S isolada atrás de
//! traits testáveis ([`SshExecutor`] e [`AgentFirewallExecutor`]) dentro de
//! [`TargetHandle`].

pub mod diff;
pub mod hash;
pub mod registry;

use std::{collections::BTreeMap, net::IpAddr, sync::Arc};

use agent_protocol::firewall::FirewallCall;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use netmonitor_core::shared::errors::AppResult;
use serde::{Deserialize, Serialize};
use ts_rs::TS;
use uuid::Uuid;

use crate::model::{
    CanonicalRuleset, CoexistenceMode, DriverKind, IpFamily, Protocol, QuickBlockDirection,
    TargetKind,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum ArtifactFormat {
    Nftables,
    UciBatch,
    NftablesCompiled,
    RouterosScript,
}

/// Capacidades declaradas por um driver. A UI lê estas flags em vez de
/// ramificar por `driverKind` (ADR 009 / OCP).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct DriverCapabilities {
    pub supports_ipv6: bool,
    pub supports_zones: bool,
    pub supports_logical_networks: bool,
    pub supports_nat_port_forward: bool,
    pub supports_nat_reflection: bool,
    pub supports_snat_masquerade: bool,
    pub supports_rate_limit: bool,
    pub supports_schedule: bool,
    pub supports_schedule_custom_tz: bool,
    pub supports_mac_match: bool,
    pub supports_geoip_country: bool,
    pub supports_dynamic_quick_block: bool,
    pub supports_commit_confirm: bool,
    pub supports_dry_run_native: bool,
    pub supports_atomic_commit: bool,
    pub supports_partial_managed_scope: bool,
    pub supports_rule_counters: bool,
    pub supports_conntrack_stream: bool,
    pub supports_coexistence_modes: bool,
    pub supports_traffic_flow_export: bool,
    pub artifact_format: ArtifactFormat,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum DiagnosticSeverity {
    Info,
    Warning,
    Blocker,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum DriverDiagnosticCode {
    AgentIsolatedNetns,
    AgentMissingCapNetAdmin,
    CoexistenceManagerActive,
    CoexistenceIptablesLegacyActive,
    CoexistenceDockerDetected,
    OpenwrtLegacyFw3,
    OpenwrtUncommittedUciChanges,
    OpenwrtRedirectMissingDestZone,
    OpenwrtZoneInterfaceUnresolved,
    OpenwrtEstablishedAlwaysOn,
    OpenwrtLoopbackAlwaysOn,
    RouterosDryRunStaticOnly,
    RouterosNonAtomicApply,
    RouterosLegacyV6Limited,
    RouterosFasttrackDetected,
    RouterosIpv6Disabled,
    MikrotikUnmanagedRulesPresent,
    UnsupportedGeoipDatabase,
    IpsetEntryLimitExceeded,
    UnsupportedMacInOutput,
    UnsupportedScheduleTimezone,
    UnsupportedFqdnStaticOnly,
    IpsetMixedFamilySplit,
    ServiceGroupExpanded,
    NatReflectionEmulated,
    ManagementGuardInjected,
    ManagementGuardViolation,
    RuleExpiredOmitted,
    DriftDetected,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct DriverDiagnostic {
    pub code: DriverDiagnosticCode,
    pub severity: DiagnosticSeverity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_behavior: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct RenderedArtifact {
    pub format: ArtifactFormat,
    pub filename: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unified_diff: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum PlanChangeKind {
    Added,
    Modified,
    Removed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum PlanSection {
    Defaults,
    Zone,
    Forwarding,
    AddressGroup,
    ServiceGroup,
    Rule,
    Nat,
    ManagementGuard,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct PlanChange {
    pub kind: PlanChangeKind,
    pub section: PlanSection,
    pub item_id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct ManagementGuardSummary {
    pub enabled: bool,
    pub ssh_ports: Vec<u16>,
    pub management_cidrs: Vec<String>,
    pub agent_egress_preserved: bool,
    pub established_preserved: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct ApplyPlan {
    #[ts(type = "number")]
    pub target_id: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "number | null")]
    pub revision_id: Option<i64>,
    pub base_state_hash: String,
    pub desired_hash: String,
    pub changes: Vec<PlanChange>,
    pub warnings: Vec<DriverDiagnostic>,
    pub blockers: Vec<DriverDiagnostic>,
    pub rendered_artifacts: Vec<RenderedArtifact>,
    pub management_guard_summary: ManagementGuardSummary,
    pub requires_commit_confirm: bool,
    pub default_confirm_timeout_secs: u32,
}

impl ApplyPlan {
    #[must_use]
    pub fn has_blockers(&self) -> bool {
        !self.blockers.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct UnmanagedFirewallInfo {
    pub manager: String,
    pub active: bool,
    pub summary: String,
    #[serde(default)]
    pub rules_count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct ExposedPort {
    pub proto: Protocol,
    pub port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zone: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct RuleCounter {
    pub rule_id: String,
    #[ts(type = "number")]
    pub packets: u64,
    #[ts(type = "number")]
    pub bytes: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct DriftDiff {
    pub has_drift: bool,
    pub added_items: Vec<String>,
    pub removed_items: Vec<String>,
    pub modified_items: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

/// Retorno bruto de [`FirewallDriver::inspect`], passado para [`FirewallDriver::parse_observed`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RawObservedSnapshot {
    pub captured_at: DateTime<Utc>,
    pub driver: DriverKind,
    /// Conteúdo principal (`nft -j list ruleset`, `uci -X show firewall` ou blocos `terse`).
    pub payload: String,
    /// Seções auxiliares opcionais (ex.: `uci show network`, `ubus interface dump`, `nft fw4`, `interfaces`).
    #[serde(default)]
    pub auxiliary: BTreeMap<String, String>,
    #[serde(default)]
    pub environment: TargetEnvironmentMeta,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct ObservedState {
    pub captured_at: DateTime<Utc>,
    pub state_hash: String,
    pub unmanaged_detected: Vec<UnmanagedFirewallInfo>,
    pub canonical: CanonicalRuleset,
    pub raw_snapshot: String,
    pub rule_counters: Vec<RuleCounter>,
    pub exposed_wan_ports: Vec<ExposedPort>,
    #[serde(default)]
    pub drift_diff: DriftDiff,
    #[serde(default)]
    pub diagnostics: Vec<DriverDiagnostic>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum ImportFidelity {
    Exact,
    Approximated {
        note: String,
    },
    UnsupportedRaw {
        #[serde(rename = "rawSnippet")]
        raw_snippet: String,
        reason: String,
    },
    PreservedExternal {
        owner: String,
        #[serde(rename = "tableOrSection")]
        table_or_section: String,
        #[serde(rename = "rulesCount")]
        rules_count: u32,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct ImportItem {
    pub label: String,
    pub section: PlanSection,
    pub fidelity: ImportFidelity,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct ImportOptions {
    #[serde(default)]
    pub include_unmanaged_rules: bool,
    #[serde(default)]
    pub preserve_existing_zones: bool,
    #[serde(default)]
    pub management_guard_cidrs: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct ImportReport {
    pub canonical: CanonicalRuleset,
    pub items: Vec<ImportItem>,
    pub warnings: Vec<DriverDiagnostic>,
    pub source_state_hash: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedCountryPrefixes {
    pub ipv4: Vec<String>,
    pub ipv6: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TargetEnvironmentMeta {
    pub target_id: i64,
    pub target_name: String,
    #[serde(default)]
    pub os_version: Option<String>,
    #[serde(default)]
    pub firewall_backend_version: Option<String>,
    #[serde(default)]
    pub interfaces: Vec<String>,
    #[serde(default)]
    pub management_endpoints: Vec<String>,
    #[serde(default)]
    pub docker_detected: bool,
    #[serde(default)]
    pub wireguard_interfaces: Vec<String>,
    #[serde(default)]
    pub active_managers: Vec<String>,
    #[serde(default)]
    pub in_container: bool,
    #[serde(default)]
    pub isolated_netns: bool,
    #[serde(default)]
    pub has_cap_net_admin: bool,
    #[serde(default)]
    pub ipv6_enabled: bool,
    #[serde(default)]
    pub fasttrack_detected: bool,
    #[serde(default)]
    pub routeros_major: Option<u32>,
    #[serde(default)]
    pub routeros_minor: Option<u32>,
}

/// Contexto determinístico injetado na compilação pura (ADR 028).
#[derive(Debug, Clone)]
pub struct CompileContext {
    pub now: DateTime<Utc>,
    pub target_meta: TargetEnvironmentMeta,
    pub observed: Option<ObservedState>,
    pub previous_rendered: Option<String>,
    pub coexistence_mode: CoexistenceMode,
    pub resolved_geoip: BTreeMap<String, ResolvedCountryPrefixes>,
}

/// Saída bruta de execução SSH (permite inspecionar `exit_code == 0` com texto
/// de erro no RouterOS).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SshExecOutput {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: Option<i32>,
}

/// Porta fina de execução SSH testável sem rede nem `AppContext`.
///
/// Em produção delega a `DeviceAccess::exec_ssh(device_id, ...)`; em testes
/// recebe `FakeSshExecutor`.
#[async_trait]
pub trait SshExecutor: Send + Sync {
    async fn exec(&self, command: &str, timeout_ms: u64) -> AppResult<SshExecOutput>;
}

/// Porta fina para despachar [`FirewallCall`] fechado ao `netmonitor-agent`.
///
/// Em produção delega ao `AgentHub`; em testes unitários recebe um dublê sem
/// WebSocket nem `AppContext`.
#[async_trait]
pub trait FirewallAgentCaller: Send + Sync {
    async fn call(&self, call: FirewallCall, timeout_ms: u64) -> AppResult<serde_json::Value>;
}

/// Alça de transporte para um alvo específico entregue aos métodos assíncronos
/// de [`FirewallDriver`].
#[derive(Clone)]
pub struct TargetHandle {
    pub target_id: i64,
    pub target_kind: TargetKind,
    pub driver_kind: DriverKind,
    pub probe_id: Option<i64>,
    pub device_id: Option<i64>,
    pub ssh: Option<Arc<dyn SshExecutor>>,
    pub agent: Option<Arc<dyn FirewallAgentCaller>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct DryRunResult {
    pub ok: bool,
    pub native_validated: bool,
    pub diagnostics: Vec<DriverDiagnostic>,
    #[serde(default)]
    pub extra_artifacts: Vec<RenderedArtifact>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_output: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "mode", rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum ApplyMode {
    CommitConfirm {
        #[serde(rename = "timeoutSecs")]
        timeout_secs: u32,
    },
    Immediate,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct ApplyReceipt {
    #[ts(type = "string")]
    pub transaction_id: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "number | null")]
    pub revision_id: Option<i64>,
    pub applied_at: DateTime<Utc>,
    pub state_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirm_deadline: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_secs: Option<u32>,
    pub server_now: DateTime<Utc>,
    pub auto_rollback_armed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct ConfirmReceipt {
    #[ts(type = "string")]
    pub transaction_id: Uuid,
    pub confirmed_at: DateTime<Utc>,
    pub persisted_to_disk: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct RollbackReceipt {
    #[ts(type = "string")]
    pub transaction_id: Uuid,
    pub rolled_back_at: DateTime<Utc>,
    pub restored_state_hash: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct QuickBlockEntry {
    #[ts(type = "number")]
    pub block_id: i64,
    pub cidr: String,
    pub family: IpFamily,
    pub direction: QuickBlockDirection,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct QuickBlockReceipt {
    #[ts(type = "number")]
    pub block_id: i64,
    pub applied_at: DateTime<Utc>,
    pub native_timeout: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct QuickBlockRef {
    #[ts(type = "number")]
    pub block_id: i64,
    pub cidr: String,
    pub family: IpFamily,
    pub direction: QuickBlockDirection,
}

/// Porta hexagonal dos drivers de firewall (`DebianNftables`, `OpenwrtFw4`,
/// `MikrotikRouterOs`).
#[async_trait]
pub trait FirewallDriver: Send + Sync {
    fn kind(&self) -> DriverKind;
    fn capabilities(&self) -> DriverCapabilities;

    // ── Núcleo puro (sem rede, sem banco, sem Utc::now() interno) ──────────────
    fn compile(&self, desired: &CanonicalRuleset, ctx: &CompileContext) -> AppResult<ApplyPlan>;
    fn parse_observed(&self, raw: &RawObservedSnapshot) -> AppResult<ObservedState>;
    fn import_ruleset(
        &self,
        observed: &ObservedState,
        options: &ImportOptions,
    ) -> AppResult<ImportReport>;

    // ── Borda de E/S ──────────────────────────────────────────────────────────
    async fn inspect(&self, target: &TargetHandle) -> AppResult<RawObservedSnapshot>;
    async fn dry_run(&self, target: &TargetHandle, plan: &ApplyPlan) -> AppResult<DryRunResult>;
    async fn apply(
        &self,
        target: &TargetHandle,
        plan: &ApplyPlan,
        mode: ApplyMode,
    ) -> AppResult<ApplyReceipt>;
    async fn confirm(&self, target: &TargetHandle, tx_id: Uuid) -> AppResult<ConfirmReceipt>;
    async fn rollback(&self, target: &TargetHandle, tx_id: Uuid) -> AppResult<RollbackReceipt>;
    async fn quick_block(
        &self,
        target: &TargetHandle,
        entry: &QuickBlockEntry,
    ) -> AppResult<QuickBlockReceipt>;
    async fn quick_unblock(
        &self,
        target: &TargetHandle,
        reference: &QuickBlockRef,
    ) -> AppResult<()>;
}

/// Helper puro para checar se um IP pertence a uma lista de CIDRs (usado na
/// validação anti-lockout compartilhada).
#[must_use]
pub fn ip_matches_any_cidr(ip: IpAddr, cidrs: &[String]) -> bool {
    cidrs.iter().any(|raw| {
        if let Ok(net) = raw.parse::<ipnet::IpNet>() {
            net.contains(&ip)
        } else if let Ok(exact) = raw.parse::<IpAddr>() {
            exact == ip
        } else {
            false
        }
    })
}
