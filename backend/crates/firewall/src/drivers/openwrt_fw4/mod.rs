//! Driver OpenWrt (`fw4`/`uci`) — implementação da porta hexagonal [`FirewallDriver`].
//!
//! Especificado em `docs/firewall/drivers.md` §5 e `docs/adr/036-firewall-multi-servidor.md`.
//!
//! - Núcleo puro (`compiler`, `parser`, `import`, `uci`): zero E/S, instante `now`
//!   injetado em [`CompileContext`] (ADR 028), snapshots `insta` determinísticos.
//! - Borda de E/S (`remote`): usa [`crate::driver::SshExecutor`] (que delega a
//!   `DeviceAccess::exec_ssh` com chave dedicada Dropbear + TOFU, ADR 016).

pub mod compiler;
pub mod import;
pub mod parser;
pub mod remote;
pub mod uci;

#[cfg(test)]
mod tests;

use async_trait::async_trait;
use netmonitor_core::shared::errors::AppResult;
use uuid::Uuid;

use crate::{
    driver::{
        ApplyMode, ApplyPlan, ApplyReceipt, ArtifactFormat, CompileContext, ConfirmReceipt,
        DriverCapabilities, DryRunResult, FirewallDriver, ImportOptions, ImportReport,
        ObservedState, QuickBlockEntry, QuickBlockReceipt, QuickBlockRef, RawObservedSnapshot,
        RollbackReceipt, TargetHandle,
    },
    model::{CanonicalRuleset, DriverKind},
};

/// Driver nativo em Rust para roteadores OpenWrt ≥ 22.03 (`fw4` / UCI sobre `nftables`).
#[derive(Debug, Default, Clone, Copy)]
pub struct OpenwrtFw4Driver;

impl OpenwrtFw4Driver {
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

#[async_trait]
impl FirewallDriver for OpenwrtFw4Driver {
    fn kind(&self) -> DriverKind {
        DriverKind::OpenwrtFw4
    }

    fn capabilities(&self) -> DriverCapabilities {
        DriverCapabilities {
            supports_ipv6: true,
            supports_zones: true,
            supports_logical_networks: true,
            supports_nat_port_forward: true,
            supports_nat_reflection: true,
            supports_snat_masquerade: true,
            supports_rate_limit: true,
            supports_schedule: true,
            supports_schedule_custom_tz: false,
            supports_mac_match: true,
            supports_geoip_country: true,
            supports_dynamic_quick_block: true,
            supports_commit_confirm: true,
            supports_dry_run_native: true,
            supports_atomic_commit: true,
            supports_partial_managed_scope: true,
            supports_rule_counters: true,
            supports_conntrack_stream: true,
            supports_coexistence_modes: false,
            supports_traffic_flow_export: false,
            artifact_format: ArtifactFormat::UciBatch,
        }
    }

    fn compile(&self, desired: &CanonicalRuleset, ctx: &CompileContext) -> AppResult<ApplyPlan> {
        compiler::compile_openwrt_plan(desired, ctx)
    }

    fn parse_observed(&self, raw: &RawObservedSnapshot) -> AppResult<ObservedState> {
        parser::parse_observed_snapshot(raw)
    }

    fn import_ruleset(
        &self,
        observed: &ObservedState,
        options: &ImportOptions,
    ) -> AppResult<ImportReport> {
        import::import_openwrt_ruleset(observed, options)
    }

    async fn inspect(&self, target: &TargetHandle) -> AppResult<RawObservedSnapshot> {
        remote::inspect_remote(target).await
    }

    async fn dry_run(&self, target: &TargetHandle, plan: &ApplyPlan) -> AppResult<DryRunResult> {
        remote::dry_run_remote(target, plan).await
    }

    async fn apply(
        &self,
        target: &TargetHandle,
        plan: &ApplyPlan,
        mode: ApplyMode,
    ) -> AppResult<ApplyReceipt> {
        remote::apply_remote(target, plan, mode).await
    }

    async fn confirm(&self, target: &TargetHandle, tx_id: Uuid) -> AppResult<ConfirmReceipt> {
        remote::confirm_remote(target, tx_id).await
    }

    async fn rollback(&self, target: &TargetHandle, tx_id: Uuid) -> AppResult<RollbackReceipt> {
        remote::rollback_remote(target, tx_id).await
    }

    async fn quick_block(
        &self,
        target: &TargetHandle,
        entry: &QuickBlockEntry,
    ) -> AppResult<QuickBlockReceipt> {
        remote::quick_block_remote(target, entry).await
    }

    async fn quick_unblock(
        &self,
        target: &TargetHandle,
        reference: &QuickBlockRef,
    ) -> AppResult<()> {
        remote::quick_unblock_remote(target, reference).await
    }
}
