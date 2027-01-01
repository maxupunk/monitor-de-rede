//! Driver MikroTik RouterOS (`DriverKind::MikrotikRouterOs`, ADR 036 / `docs/firewall/drivers.md`).
//!
//! Opera exclusivamente via [`SshExecutor`] (chave SSH `ed25519` dedicada + TOFU,
//! ADR 016), preservando regras manuais fora do escopo `comment="nm:*"`, com
//! posicionamento determinístico por âncora de ID interno (`move ... destination=0`,
//! sem `place-before=0/1/2` numérico), `quick_block` O(1) ingress/egress em
//! `/ip(v6)/firewall/raw` após `nm-mgmt-guard` e `wg-netmonitor`, e rollback local
//! via `/system/scheduler` de 2 pulsos (`start-time=now` + fallback `/file`+`/import`).

pub mod compiler;
pub mod helpers;
pub mod import;
pub mod parser;
pub mod rollback;

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;

use async_trait::async_trait;
use chrono::{Duration, Utc};
use netmonitor_core::shared::errors::{AppError, AppResult};
use uuid::Uuid;

use crate::{
    driver::{
        ApplyMode, ApplyPlan, ApplyReceipt, ArtifactFormat, CompileContext, ConfirmReceipt,
        DiagnosticSeverity, DriverCapabilities, DriverDiagnostic, DriverDiagnosticCode,
        DryRunResult, FirewallDriver, ImportOptions, ImportReport, ObservedState, QuickBlockEntry,
        QuickBlockReceipt, QuickBlockRef, RawObservedSnapshot, RollbackReceipt, SshExecutor,
        TargetEnvironmentMeta, TargetHandle,
    },
    model::DriverKind,
};

use self::{
    compiler::compile_routeros,
    helpers::{detect_routeros_error, short_uuid},
    import::import_observed_ruleset,
    parser::{
        build_environment_meta, compute_managed_state_hash, parse_observed_snapshot,
        parse_raw_sections, INSPECT_COMMAND,
    },
    rollback::{
        build_apply_commands, build_confirm_command, build_manual_rollback_command,
        build_quick_block_command, build_quick_unblock_command, build_rollback_plan,
        build_rollback_script_from_parsed,
    },
};

/// Lista de endereços de gerência anti-lockout no RouterOS.
pub const MGMT_GUARD_LIST: &str = "nm-mgmt-guard";
/// Lista de bloqueio rápido de entrada (ingress) no RouterOS.
pub const QUICK_BLOCK_INGRESS_LIST: &str = "nm-quick-block";
/// Lista de bloqueio rápido de saída (egress) no RouterOS.
pub const QUICK_BLOCK_EGRESS_LIST: &str = "nm-quick-block-egress";
/// Interface WireGuard criada pelo perfil MikroTik do NetMonitor (`crates/vpn/src/profiles/mikrotik.rs`).
pub const VPN_INTERFACE_NAME: &str = "wg-netmonitor";

const SSH_INSPECT_TIMEOUT_MS: u64 = 15_000;
const SSH_APPLY_TIMEOUT_MS: u64 = 25_000;
const SSH_QUICK_TIMEOUT_MS: u64 = 10_000;

/// Implementação concreta de [`FirewallDriver`] para MikroTik RouterOS.
#[derive(Debug, Default, Clone, Copy)]
pub struct MikrotikRouterOsDriver;

impl MikrotikRouterOsDriver {
    fn require_ssh(target: &TargetHandle) -> AppResult<&dyn SshExecutor> {
        target.ssh.as_deref().ok_or_else(|| {
            AppError::business_rule(
                "Alvo MikroTik sem transporte SSH configurado (acesso dedicado necessário).",
            )
        })
    }

    async fn exec_checked(
        ssh: &dyn SshExecutor,
        command: &str,
        timeout_ms: u64,
    ) -> AppResult<String> {
        let output = ssh.exec(command, timeout_ms).await?;
        if let Some(reason) = detect_routeros_error(&output) {
            return Err(AppError::business_rule(format!(
                "RouterOS recusou o comando: {reason}"
            )));
        }
        Ok(output.stdout)
    }
}

#[async_trait]
impl FirewallDriver for MikrotikRouterOsDriver {
    fn kind(&self) -> DriverKind {
        DriverKind::MikrotikRouterOs
    }

    fn capabilities(&self) -> DriverCapabilities {
        DriverCapabilities {
            supports_ipv6: true,
            supports_zones: true,
            supports_logical_networks: false,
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
            supports_dry_run_native: false,
            supports_atomic_commit: false,
            supports_partial_managed_scope: true,
            supports_rule_counters: true,
            supports_conntrack_stream: true,
            supports_coexistence_modes: false,
            supports_traffic_flow_export: true,
            artifact_format: ArtifactFormat::RouterosScript,
        }
    }

    fn compile(
        &self,
        desired: &crate::model::CanonicalRuleset,
        ctx: &CompileContext,
    ) -> AppResult<ApplyPlan> {
        Ok(compile_routeros(desired, ctx))
    }

    fn parse_observed(&self, raw: &RawObservedSnapshot) -> AppResult<ObservedState> {
        Ok(parse_observed_snapshot(raw))
    }

    fn import_ruleset(
        &self,
        observed: &ObservedState,
        options: &ImportOptions,
    ) -> AppResult<ImportReport> {
        Ok(import_observed_ruleset(observed, options))
    }

    async fn inspect(&self, target: &TargetHandle) -> AppResult<RawObservedSnapshot> {
        let ssh = Self::require_ssh(target)?;
        let stdout = Self::exec_checked(ssh, INSPECT_COMMAND, SSH_INSPECT_TIMEOUT_MS).await?;
        let parsed = parse_raw_sections(&stdout);
        let base_meta = TargetEnvironmentMeta {
            target_id: target.target_id,
            ..TargetEnvironmentMeta::default()
        };
        let environment = build_environment_meta(&base_meta, &parsed);

        Ok(RawObservedSnapshot {
            captured_at: Utc::now(),
            driver: DriverKind::MikrotikRouterOs,
            payload: stdout,
            auxiliary: BTreeMap::new(),
            environment,
        })
    }

    async fn dry_run(&self, target: &TargetHandle, plan: &ApplyPlan) -> AppResult<DryRunResult> {
        let ssh = Self::require_ssh(target)?;
        let mut diagnostics = plan.warnings.clone();
        diagnostics.extend(plan.blockers.clone());

        if plan.has_blockers() {
            return Ok(DryRunResult {
                ok: false,
                native_validated: false,
                diagnostics,
                extra_artifacts: Vec::new(),
                raw_output: None,
            });
        }

        // Conferência remota somente-leitura de pré-requisitos (sem alterar nada).
        let stdout = Self::exec_checked(ssh, INSPECT_COMMAND, SSH_INSPECT_TIMEOUT_MS).await?;
        let parsed = parse_raw_sections(&stdout);
        let live_hash = compute_managed_state_hash(&parsed);

        let mut ok = true;
        if !plan.base_state_hash.is_empty() && plan.base_state_hash != live_hash {
            ok = false;
            diagnostics.push(DriverDiagnostic {
                code: DriverDiagnosticCode::DriftDetected,
                severity: DiagnosticSeverity::Blocker,
                item_id: None,
                field: None,
                message: "O estado do RouterOS mudou desde a geração do plano; recarregue antes de aplicar.".to_owned(),
                fallback_behavior: None,
            });
        }
        if !parsed.pending_watchdogs.is_empty() {
            ok = false;
            diagnostics.push(DriverDiagnostic {
                code: DriverDiagnosticCode::DriftDetected,
                severity: DiagnosticSeverity::Blocker,
                item_id: None,
                field: None,
                message: "Já existe uma transação commit-confirm pendente (scheduler nm-fw-wd-*) neste RouterOS.".to_owned(),
                fallback_behavior: None,
            });
        }

        Ok(DryRunResult {
            ok,
            native_validated: false,
            diagnostics,
            extra_artifacts: Vec::new(),
            raw_output: Some(format!(
                "RouterOS {} | {} interface(s) | ipv6={} | hash={}",
                parsed.version_raw,
                parsed.interfaces.len(),
                parsed.ipv6_enabled,
                live_hash
            )),
        })
    }

    async fn apply(
        &self,
        target: &TargetHandle,
        plan: &ApplyPlan,
        mode: ApplyMode,
    ) -> AppResult<ApplyReceipt> {
        if plan.has_blockers() {
            return Err(AppError::business_rule(
                "O plano contém bloqueadores e não pode ser aplicado.",
            ));
        }
        let artifact = plan
            .rendered_artifacts
            .iter()
            .find(|a| a.format == ArtifactFormat::RouterosScript)
            .ok_or_else(|| {
                AppError::Internal(anyhow::anyhow!(
                    "plano MikroTik sem artefato routeros_script"
                ))
            })?;

        let ssh = Self::require_ssh(target)?;

        // 1. Confere estado atual (trava otimista baseStateHash + nenhum watchdog pendente).
        let current_raw = Self::exec_checked(ssh, INSPECT_COMMAND, SSH_INSPECT_TIMEOUT_MS).await?;
        let parsed = parse_raw_sections(&current_raw);
        let live_hash = compute_managed_state_hash(&parsed);

        if !plan.base_state_hash.is_empty() && plan.base_state_hash != live_hash {
            return Err(AppError::Conflict(
                "O estado do firewall no RouterOS divergiu desde o plano (drift_detected)."
                    .to_owned(),
            ));
        }
        if !parsed.pending_watchdogs.is_empty() {
            return Err(AppError::Conflict(
                "Já existe uma transação commit-confirm pendente neste RouterOS.".to_owned(),
            ));
        }

        let tx_id = Uuid::new_v4();
        let tx_short = short_uuid(tx_id);
        let rollback_script = build_rollback_script_from_parsed(&parsed, &tx_short);

        let (confirm_timeout_secs, uses_file_fallback) = match mode {
            ApplyMode::CommitConfirm { timeout_secs } => {
                let timeout = timeout_secs.max(15);
                let rb_plan = build_rollback_plan(tx_id, timeout, rollback_script);
                // 2. Arma o watchdog local ANTES de mexer nas regras (em comandos curtos <= 4 KiB).
                for cmd in &rb_plan.arm_commands {
                    Self::exec_checked(ssh, cmd, SSH_APPLY_TIMEOUT_MS).await?;
                }
                (Some(timeout), rb_plan.uses_file_fallback)
            }
            ApplyMode::Immediate => {
                // Ainda cria script temporário de on-error para reverter se o lote falhar no meio,
                // e remove imediatamente ao concluir com sucesso.
                let rb_plan = build_rollback_plan(tx_id, 60, rollback_script);
                for cmd in &rb_plan.arm_commands {
                    Self::exec_checked(ssh, cmd, SSH_APPLY_TIMEOUT_MS).await?;
                }
                (None, rb_plan.uses_file_fallback)
            }
        };

        // 3. Executa o script em chamadas SSH de linha única <= 4 KiB, cada uma com `:do ... on-error`.
        let apply_cmds = build_apply_commands(tx_id, &artifact.content, uses_file_fallback);
        for cmd in &apply_cmds {
            if let Err(err) = Self::exec_checked(ssh, cmd, SSH_APPLY_TIMEOUT_MS).await {
                // Nunca destrói o watchdog via `confirm` se o apply falhou!
                // Tenta rollback explícito (que só remove o scheduler após concluir a reversão);
                // se o SSH ou o rollback falhar, deixa o watchdog local `nm-fw-wd-*` expirar
                // e reverter autonomamente no roteador.
                let _ = Self::exec_checked(
                    ssh,
                    &build_manual_rollback_command(tx_id),
                    SSH_APPLY_TIMEOUT_MS,
                )
                .await;
                return Err(err);
            }
        }

        let effective_confirm_timeout = if confirm_timeout_secs.is_none() {
            // Modo Immediate: desarma o watchdog e remove artefatos temporários.
            // Se o desarme falhar, o watchdog de 60 s continua armado no roteador:
            // reporta `auto_rollback_armed = true` (nunca silencia como falso sucesso definitivo).
            match Self::exec_checked(ssh, &build_confirm_command(tx_id), SSH_QUICK_TIMEOUT_MS).await
            {
                Ok(_) => None,
                Err(disarm_err) => {
                    tracing::warn!(
                        tx_id = %tx_id,
                        %disarm_err,
                        "Apply Immediate concluiu, mas falhou ao desarmar watchdog no MikroTik; mantendo transação como auto_rollback_armed=true"
                    );
                    Some(60)
                }
            }
        } else {
            confirm_timeout_secs
        };

        // 4. Relê hash observado pós-aplicação (best-effort: após o apply ter tido sucesso,
        // jamais descartar o `ApplyReceipt` com `transaction_id`, evitando deixar o roteador
        // com watchdog armado sem `pending_tx_id` registrado na central).
        let post_hash = match Self::exec_checked(ssh, INSPECT_COMMAND, SSH_INSPECT_TIMEOUT_MS).await
        {
            Ok(post_raw) => compute_managed_state_hash(&parse_raw_sections(&post_raw)),
            Err(_) => plan.desired_hash.clone(),
        };

        let now = Utc::now();
        let (confirm_deadline, remaining_secs, auto_rollback_armed) =
            match effective_confirm_timeout {
                Some(secs) => (
                    Some(now + Duration::seconds(i64::from(secs))),
                    Some(secs),
                    true,
                ),
                None => (None, None, false),
            };

        Ok(ApplyReceipt {
            transaction_id: tx_id,
            revision_id: plan.revision_id,
            applied_at: now,
            state_hash: post_hash,
            confirm_deadline,
            remaining_secs,
            server_now: now,
            auto_rollback_armed,
        })
    }

    async fn confirm(&self, target: &TargetHandle, tx_id: Uuid) -> AppResult<ConfirmReceipt> {
        let ssh = Self::require_ssh(target)?;
        let cmd = build_confirm_command(tx_id);
        Self::exec_checked(ssh, &cmd, SSH_QUICK_TIMEOUT_MS).await?;
        Ok(ConfirmReceipt {
            transaction_id: tx_id,
            confirmed_at: Utc::now(),
            persisted_to_disk: true,
        })
    }

    async fn rollback(&self, target: &TargetHandle, tx_id: Uuid) -> AppResult<RollbackReceipt> {
        let ssh = Self::require_ssh(target)?;
        let cmd = build_manual_rollback_command(tx_id);
        Self::exec_checked(ssh, &cmd, SSH_APPLY_TIMEOUT_MS).await?;
        let post_raw = Self::exec_checked(ssh, INSPECT_COMMAND, SSH_INSPECT_TIMEOUT_MS).await?;
        let restored_state_hash = Some(compute_managed_state_hash(&parse_raw_sections(&post_raw)));
        Ok(RollbackReceipt {
            transaction_id: tx_id,
            rolled_back_at: Utc::now(),
            restored_state_hash,
        })
    }

    async fn quick_block(
        &self,
        target: &TargetHandle,
        entry: &QuickBlockEntry,
    ) -> AppResult<QuickBlockReceipt> {
        let ssh = Self::require_ssh(target)?;
        let cmd = build_quick_block_command(entry)?;
        Self::exec_checked(ssh, &cmd, SSH_QUICK_TIMEOUT_MS).await?;
        Ok(QuickBlockReceipt {
            block_id: entry.block_id,
            applied_at: Utc::now(),
            native_timeout: entry.timeout_secs.is_some_and(|s| s > 0),
        })
    }

    async fn quick_unblock(
        &self,
        target: &TargetHandle,
        reference: &QuickBlockRef,
    ) -> AppResult<()> {
        let ssh = Self::require_ssh(target)?;
        let cmd = build_quick_unblock_command(reference)?;
        Self::exec_checked(ssh, &cmd, SSH_QUICK_TIMEOUT_MS).await?;
        Ok(())
    }
}
