//! Runtime do firewall no lado do `netmonitor-agent` (ADR 036).
//!
//! Expõe:
//! - [`FirewallCommands`]: implementação de [`AgentCommandHandler`] para o enum
//!   fechado `Command::Firewall { call: FirewallCall }` (zero shell, escopo
//!   validado localmente em `scope.rs`, watchdog local em `watchdog.rs`);
//! - [`LocalHostFirewall`]: implementação de [`HostFirewall`] para recuperação
//!   de `pending.json` no boot (`starting`), stream efêmero de tráfego
//!   (`live_traffic`) e rollup confirmado de 1 minuto (`traffic_rollup`).

pub mod nft_runner;
pub mod scope;
pub mod traffic_sampler;
pub mod watchdog;

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex as StdMutex},
};

use agent_protocol::{
    firewall::{
        FirewallCall, FirewallIpFamily, FirewallTrafficLiveSample, FirewallTrafficRollupPayload,
        QuickBlockAction, QuickBlockDirection as WireQuickBlockDir,
    },
    Command, ErrorCode, RemoteError,
};
use async_trait::async_trait;
use chrono::Utc;
use netmonitor_core::agents::{command::AgentCommandHandler, host::HostFirewall};
use serde_json::Value;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{
    agent::{
        nft_runner::{NftRunner, SystemNftRunner},
        traffic_sampler::{collect_local_sample, AgentFirewallTrafficSample, TrafficDeltaTracker},
        watchdog::CommitConfirmManager,
    },
    drivers::nftables::parser::{extract_rule_counters, parse_nft_json},
    model::{IpFamily, QuickBlockDirection},
};

/// Caminho persistente padrão no Debian para a tabela isolada do NetMonitor.
pub const DEFAULT_PERSIST_NFT_PATH: &str = "/etc/nftables.d/netmonitor.nft";

/// Cria o par compartilhado `(AgentCommandHandler, HostFirewall)` para o
/// ponto de montagem do binário `netmonitor-agent` (`backend/src/registries.rs`).
#[must_use]
pub fn agent_components(state_dir: &Path) -> (Arc<dyn AgentCommandHandler>, Arc<dyn HostFirewall>) {
    let runtime = Arc::new(FirewallAgentRuntime::system(state_dir));
    (
        Arc::new(FirewallCommands::new(runtime.clone())),
        Arc::new(LocalHostFirewall::new(runtime)),
    )
}

/// Runtime de firewall instanciado no `netmonitor-agent`.
pub struct FirewallAgentRuntime {
    runner: Arc<dyn NftRunner>,
    manager: CommitConfirmManager,
    live_deltas: StdMutex<TrafficDeltaTracker>,
    rollup_deltas: StdMutex<TrafficDeltaTracker>,
}

impl FirewallAgentRuntime {
    #[must_use]
    pub fn system(state_dir: &Path) -> Self {
        let persist = std::env::var("AGENT_FIREWALL_PERSIST_PATH")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .or_else(|| Some(PathBuf::from(DEFAULT_PERSIST_NFT_PATH)));
        let runner: Arc<dyn NftRunner> = Arc::new(SystemNftRunner::new());
        Self::with_runner(runner, state_dir, persist)
    }

    #[must_use]
    pub fn with_runner(
        runner: Arc<dyn NftRunner>,
        state_dir: &Path,
        persist_path: Option<PathBuf>,
    ) -> Self {
        let manager = CommitConfirmManager::new(runner.clone(), state_dir, persist_path);
        Self {
            runner,
            manager,
            live_deltas: StdMutex::new(TrafficDeltaTracker::new()),
            rollup_deltas: StdMutex::new(TrafficDeltaTracker::new()),
        }
    }

    /// Chamado no boot do agente para reverter qualquer `pending.json` órfão.
    pub async fn starting(&self) {
        self.manager.recover_on_startup().await;
    }

    /// Executa `ProbeEnvironment` (somente leitura).
    pub async fn probe_environment(&self) -> Value {
        let env = self.runner.probe_environment().await;
        serde_json::to_value(env).unwrap_or(Value::Null)
    }

    /// Executa `Inspect` (`nft -j list ruleset` + metadados de ambiente).
    ///
    /// # Errors
    ///
    /// Falha ao invocar `nft`.
    pub async fn inspect(&self) -> Result<Value, String> {
        let ruleset_json = self.runner.list_ruleset_json().await?;
        let env = self.runner.probe_environment().await;
        Ok(serde_json::json!({
            "rulesetJson": ruleset_json,
            "environment": env,
        }))
    }

    /// Executa `ReadCounters` (somente tabela `inet netmonitor_fw`).
    ///
    /// # Errors
    ///
    /// Falha ao invocar `nft` ou JSON inválido.
    pub async fn read_counters(&self) -> Result<Value, String> {
        let raw = self.runner.list_managed_table_json().await?;
        let doc = parse_nft_json(&raw).map_err(|e| e.to_string())?;
        let counters = extract_rule_counters(&doc);
        Ok(serde_json::json!({ "counters": counters }))
    }

    /// Executa `DryRun` (validação de escopo + `nft -c -f -`).
    pub async fn dry_run(&self, ruleset_nft: &str) -> Value {
        match self.manager.dry_run(ruleset_nft).await {
            Ok(()) => serde_json::json!({ "ok": true }),
            Err(stderr) => serde_json::json!({ "ok": false, "stderr": stderr }),
        }
    }

    /// Executa `Apply` (trava `base_hash`, backup, aplicação atômica e watchdog local).
    ///
    /// # Errors
    ///
    /// Violação de escopo, drift ou erro de `nft`.
    pub async fn apply(
        &self,
        transaction_id: Uuid,
        ruleset_nft: &str,
        base_hash: &str,
        confirm_timeout_secs: Option<u32>,
    ) -> Result<Value, String> {
        let state_hash = self
            .manager
            .apply(transaction_id, ruleset_nft, base_hash, confirm_timeout_secs)
            .await?;
        Ok(serde_json::json!({
            "transactionId": transaction_id,
            "stateHash": state_hash,
            "autoRollbackArmed": confirm_timeout_secs.is_some(),
        }))
    }

    /// Executa `Confirm` (cancela watchdog e persiste `/etc/nftables.d/netmonitor.nft`).
    ///
    /// # Errors
    ///
    /// Transação inexistente ou erro de I/O.
    pub async fn confirm(&self, transaction_id: Uuid) -> Result<Value, String> {
        let persisted = self.manager.confirm(transaction_id).await?;
        Ok(serde_json::json!({
            "transactionId": transaction_id,
            "confirmedAt": Utc::now().to_rfc3339(),
            "persistedToDisk": persisted,
        }))
    }

    /// Executa `Rollback` (restaura backup imediatamente).
    ///
    /// # Errors
    ///
    /// Transação inexistente ou falha de `nft`.
    pub async fn rollback(&self, transaction_id: Uuid) -> Result<Value, String> {
        let restored_hash = self.manager.rollback(transaction_id).await?;
        Ok(serde_json::json!({
            "transactionId": transaction_id,
            "restoredStateHash": restored_hash,
        }))
    }

    /// Executa `QuickBlock` (add/remove O(1) nos 4 sets fixos `nm_quick_block_{in,out}_{v4,v6}`).
    ///
    /// # Errors
    ///
    /// Elemento inválido ou falha de `nft`.
    pub async fn quick_block(
        &self,
        family: IpFamily,
        direction: QuickBlockDirection,
        element: &str,
        timeout_secs: Option<u32>,
        remove: bool,
    ) -> Result<Value, String> {
        self.runner
            .mutate_quick_block(family, direction, element, timeout_secs, remove)
            .await?;
        Ok(serde_json::json!({ "ok": true }))
    }

    /// Amostra bruta de tráfego ao vivo.
    pub async fn sample_traffic(&self) -> AgentFirewallTrafficSample {
        collect_local_sample(self.runner.as_ref()).await
    }

    /// Converte uma amostra local para [`FirewallTrafficLiveSample`] do protocolo 15,
    /// emitindo deltas reais desde a última amostra ao vivo.
    pub async fn live_traffic_sample(&self, interval_ms: u64) -> Option<FirewallTrafficLiveSample> {
        let sample = self.sample_traffic().await;
        if sample.entries.is_empty() && sample.rule_counters.is_empty() {
            return None;
        }
        let delta = self
            .live_deltas
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .compute_delta(&sample, 200);
        Some(FirewallTrafficLiveSample {
            collected_at: Utc::now(),
            interval_ms,
            conntrack_accounting: sample.conntrack_accounting,
            conntrack_count: u64::from(sample.active_conns),
            conntrack_max: u64::from(sample.conntrack_max.unwrap_or(65_536)),
            flows: delta.flows,
            rule_counters: delta.rule_counters,
            dropped_packets: delta.dropped_packets,
            rejected_packets: delta.rejected_packets,
            syn_packets: delta.syn_packets,
            udp_packets: delta.udp_packets,
            icmp_packets: delta.icmp_packets,
            invalid_packets: delta.invalid_packets,
        })
    }

    /// Gera um [`FirewallTrafficRollupPayload`] para entrega confirmada no `Sampler`,
    /// usando seu próprio rastreador de deltas de 1 minuto (independente do live stream).
    pub async fn traffic_rollup_payload(&self) -> Option<FirewallTrafficRollupPayload> {
        let sample = self.sample_traffic().await;
        if sample.entries.is_empty() && sample.rule_counters.is_empty() {
            return None;
        }
        let max_ct = sample.conntrack_max.unwrap_or(65_536).max(1);
        let usage_pct = (sample.active_conns as f32 / max_ct as f32) * 100.0;
        let delta = self
            .rollup_deltas
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .compute_delta(&sample, 40);

        Some(FirewallTrafficRollupPayload {
            bucket_at: Utc::now(),
            conntrack_accounting: sample.conntrack_accounting,
            conntrack_usage_pct: usage_pct,
            allowed_bytes: delta.allowed_bytes,
            allowed_packets: delta.allowed_packets,
            blocked_packets: delta.dropped_packets,
            rejected_packets: delta.rejected_packets,
            new_conns: delta.new_conns,
            active_conns_max: sample.active_conns,
            syn_packets: delta.syn_packets,
            udp_packets: delta.udp_packets,
            icmp_packets: delta.icmp_packets,
            invalid_packets: delta.invalid_packets,
            rule_counters: delta.rule_counters,
            top_flows: delta.flows,
        })
    }
}

/// Handler de [`Command::Firewall`] registrado no `netmonitor-agent`.
pub struct FirewallCommands {
    runtime: Arc<FirewallAgentRuntime>,
}

impl FirewallCommands {
    #[must_use]
    pub const fn new(runtime: Arc<FirewallAgentRuntime>) -> Self {
        Self { runtime }
    }
}

#[async_trait]
impl AgentCommandHandler for FirewallCommands {
    fn handles(&self, command: &Command) -> bool {
        matches!(command, Command::Firewall { .. })
    }

    async fn execute(
        &self,
        command: Command,
        _chunks: mpsc::UnboundedSender<Value>,
        _cancel: CancellationToken,
    ) -> Result<Value, RemoteError> {
        let Command::Firewall { call } = command else {
            return Err(RemoteError::new(
                ErrorCode::Unsupported,
                "comando fora do escopo de FirewallCommands",
            ));
        };
        let map_err = |msg: String| {
            let code = if msg.starts_with("drift_detected:") {
                ErrorCode::Conflict
            } else if msg.contains("inválid")
                || msg.contains("proibida")
                || msg.contains("fora da tabela")
            {
                ErrorCode::Validation
            } else {
                ErrorCode::Internal
            };
            RemoteError::new(code, msg)
        };

        match call {
            FirewallCall::ProbeEnvironment => Ok(self.runtime.probe_environment().await),
            FirewallCall::Inspect => self.runtime.inspect().await.map_err(map_err),
            FirewallCall::ReadCounters => self.runtime.read_counters().await.map_err(map_err),
            FirewallCall::DryRun { ruleset_nft, .. } => {
                Ok(self.runtime.dry_run(&ruleset_nft).await)
            }
            FirewallCall::Apply {
                transaction_id,
                ruleset_nft,
                base_hash,
                confirm_timeout_secs,
            } => self
                .runtime
                .apply(
                    transaction_id,
                    &ruleset_nft,
                    &base_hash,
                    confirm_timeout_secs,
                )
                .await
                .map_err(map_err),
            FirewallCall::Confirm { transaction_id } => {
                self.runtime.confirm(transaction_id).await.map_err(map_err)
            }
            FirewallCall::Rollback { transaction_id } => {
                self.runtime.rollback(transaction_id).await.map_err(map_err)
            }
            FirewallCall::QuickBlock {
                family,
                direction,
                element,
                timeout_secs,
                action,
            } => {
                let model_fam = match family {
                    FirewallIpFamily::Ipv4 => IpFamily::Ipv4,
                    FirewallIpFamily::Ipv6 => IpFamily::Ipv6,
                };
                let model_dir = match direction {
                    WireQuickBlockDir::Ingress => QuickBlockDirection::Ingress,
                    WireQuickBlockDir::Egress => QuickBlockDirection::Egress,
                };
                let remove = action == QuickBlockAction::Remove;
                self.runtime
                    .quick_block(model_fam, model_dir, &element, timeout_secs, remove)
                    .await
                    .map_err(map_err)
            }
        }
    }
}

/// Implementação de [`HostFirewall`] plugada em `AgentHost` pelo ponto de montagem.
pub struct LocalHostFirewall {
    runtime: Arc<FirewallAgentRuntime>,
}

impl LocalHostFirewall {
    #[must_use]
    pub const fn new(runtime: Arc<FirewallAgentRuntime>) -> Self {
        Self { runtime }
    }
}

#[async_trait]
impl HostFirewall for LocalHostFirewall {
    async fn starting(&self) {
        self.runtime.starting().await;
    }

    async fn live_traffic(&self, interval_ms: u64) -> Option<FirewallTrafficLiveSample> {
        self.runtime.live_traffic_sample(interval_ms).await
    }

    async fn traffic_rollup(&self) -> Option<FirewallTrafficRollupPayload> {
        self.runtime.traffic_rollup_payload().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::TargetEnvironmentMeta;

    const VALID_NFT: &str = "table inet netmonitor_fw {}\nflush table inet netmonitor_fw\ntable inet netmonitor_fw {\n    chain management_guard_in {}\n    chain management_guard_out {}\n}\n";

    #[derive(Default)]
    struct StubRunner {
        qb_log: StdMutex<Vec<String>>,
        table_json: StdMutex<String>,
    }

    #[async_trait]
    impl NftRunner for StubRunner {
        async fn probe_environment(&self) -> TargetEnvironmentMeta {
            TargetEnvironmentMeta {
                firewall_backend_version: Some("1.0.6".into()),
                has_cap_net_admin: true,
                ipv6_enabled: true,
                ..Default::default()
            }
        }
        async fn list_ruleset_json(&self) -> Result<String, String> {
            Ok("{\"nftables\":[]}".into())
        }
        async fn list_managed_table_json(&self) -> Result<String, String> {
            let s = self.table_json.lock().expect("lock").clone();
            Ok(if s.is_empty() {
                "{\"nftables\":[]}".into()
            } else {
                s
            })
        }
        async fn list_managed_table_text(&self) -> Result<Option<String>, String> {
            Ok(None)
        }
        async fn check_script(&self, _script: &str) -> Result<(), String> {
            Ok(())
        }
        async fn apply_script(&self, _script: &str) -> Result<(), String> {
            Ok(())
        }
        async fn mutate_quick_block(
            &self,
            family: IpFamily,
            direction: QuickBlockDirection,
            element: &str,
            timeout_secs: Option<u32>,
            remove: bool,
        ) -> Result<(), String> {
            self.qb_log.lock().expect("lock").push(format!(
                "{family:?}:{direction:?}:{element}:{timeout_secs:?}:rm={remove}"
            ));
            Ok(())
        }
    }

    #[tokio::test]
    async fn firewall_commands_executa_ciclo_completo_e_mapeia_erros() {
        let dir = tempfile::tempdir().expect("tmp");
        let runner = Arc::new(StubRunner::default());
        let runtime = Arc::new(FirewallAgentRuntime::with_runner(
            runner.clone(),
            dir.path(),
            None,
        ));
        let handler = FirewallCommands::new(runtime.clone());
        let (chunks, _) = mpsc::unbounded_channel();

        assert!(handler.handles(&Command::Firewall {
            call: FirewallCall::ProbeEnvironment
        }));
        assert!(!handler.handles(&Command::SetLive { interval_ms: 0 }));

        // ProbeEnvironment
        let probe = handler
            .execute(
                Command::Firewall {
                    call: FirewallCall::ProbeEnvironment,
                },
                chunks.clone(),
                CancellationToken::new(),
            )
            .await
            .expect("probe");
        assert_eq!(probe["hasCapNetAdmin"], true);

        // Apply com flush ruleset vira ErrorCode::Validation
        let err = handler
            .execute(
                Command::Firewall {
                    call: FirewallCall::Apply {
                        transaction_id: Uuid::new_v4(),
                        ruleset_nft: "flush ruleset\n".into(),
                        base_hash: String::new(),
                        confirm_timeout_secs: None,
                    },
                },
                chunks.clone(),
                CancellationToken::new(),
            )
            .await
            .expect_err("flush ruleset");
        assert_eq!(err.code, ErrorCode::Validation);

        // Apply com base_hash errado vira ErrorCode::Conflict
        let err_drift = handler
            .execute(
                Command::Firewall {
                    call: FirewallCall::Apply {
                        transaction_id: Uuid::new_v4(),
                        ruleset_nft: VALID_NFT.into(),
                        base_hash: "diferente".into(),
                        confirm_timeout_secs: None,
                    },
                },
                chunks.clone(),
                CancellationToken::new(),
            )
            .await
            .expect_err("drift");
        assert_eq!(err_drift.code, ErrorCode::Conflict);

        // Apply + Rollback
        let tx = Uuid::new_v4();
        handler
            .execute(
                Command::Firewall {
                    call: FirewallCall::Apply {
                        transaction_id: tx,
                        ruleset_nft: VALID_NFT.into(),
                        base_hash: String::new(),
                        confirm_timeout_secs: Some(60),
                    },
                },
                chunks.clone(),
                CancellationToken::new(),
            )
            .await
            .expect("apply");
        handler
            .execute(
                Command::Firewall {
                    call: FirewallCall::Rollback { transaction_id: tx },
                },
                chunks.clone(),
                CancellationToken::new(),
            )
            .await
            .expect("rollback");

        // QuickBlock ingress + egress
        handler
            .execute(
                Command::Firewall {
                    call: FirewallCall::QuickBlock {
                        family: FirewallIpFamily::Ipv4,
                        direction: WireQuickBlockDir::Egress,
                        element: "198.51.100.77/32".into(),
                        timeout_secs: Some(600),
                        action: QuickBlockAction::Add,
                    },
                },
                chunks,
                CancellationToken::new(),
            )
            .await
            .expect("quick_block");

        assert_eq!(
            runner.qb_log.lock().expect("lock").as_slice(),
            &["Ipv4:Egress:198.51.100.77/32:Some(600):rm=false"]
        );

        // HostFirewall starting/live_traffic/traffic_rollup (deltas reais e independentes)
        let host_fw = LocalHostFirewall::new(runtime);
        host_fw.starting().await;
        *runner.table_json.lock().expect("lock") = serde_json::json!({
            "nftables": [
                {"table": {"family": "inet", "name": "netmonitor_fw"}},
                {"rule": {
                    "family": "inet", "table": "netmonitor_fw", "chain": "input",
                    "comment": "nm:11111111-0000-4000-8000-000000000001",
                    "expr": [{"counter": {"packets": 5, "bytes": 500}}, {"accept": null}]
                }},
                {"rule": {
                    "family": "inet", "table": "netmonitor_fw", "chain": "input",
                    "comment": "nm:default:drop_invalid",
                    "expr": [{"counter": {"packets": 2, "bytes": 120}}, {"drop": null}]
                }},
                {"rule": {
                    "family": "inet", "table": "netmonitor_fw", "chain": "input",
                    "comment": "nm:default:input_policy",
                    "expr": [{"counter": {"packets": 10, "bytes": 600}}, {"reject": {"type": "icmpx"}}]
                }}
            ]
        })
        .to_string();
        // 1º tick (baseline): não dispara pico histórico
        let live1 = host_fw.live_traffic(2_000).await.expect("live1");
        assert!(live1.rule_counters.is_empty());
        assert_eq!(live1.dropped_packets, 0);
        let rollup1 = host_fw.traffic_rollup().await.expect("rollup1");
        assert!(rollup1.rule_counters.is_empty());

        // 2º tick: incrementa contadores e valida delta exato tanto no live quanto no rollup
        *runner.table_json.lock().expect("lock") = serde_json::json!({
            "nftables": [
                {"table": {"family": "inet", "name": "netmonitor_fw"}},
                {"rule": {
                    "family": "inet", "table": "netmonitor_fw", "chain": "input",
                    "comment": "nm:11111111-0000-4000-8000-000000000001",
                    "expr": [{"counter": {"packets": 12, "bytes": 1200}}, {"accept": null}]
                }},
                {"rule": {
                    "family": "inet", "table": "netmonitor_fw", "chain": "input",
                    "comment": "nm:default:drop_invalid",
                    "expr": [{"counter": {"packets": 5, "bytes": 300}}, {"drop": null}]
                }},
                {"rule": {
                    "family": "inet", "table": "netmonitor_fw", "chain": "input",
                    "comment": "nm:default:input_policy",
                    "expr": [{"counter": {"packets": 14, "bytes": 840}}, {"reject": {"type": "icmpx"}}]
                }}
            ]
        })
        .to_string();
        let live2 = host_fw.live_traffic(2_000).await.expect("live2");
        assert_eq!(live2.rule_counters.len(), 3);
        assert_eq!(
            live2
                .rule_counters
                .iter()
                .find(|c| c.rule_id == "11111111-0000-4000-8000-000000000001")
                .expect("rule")
                .packets,
            7
        );
        assert_eq!(live2.dropped_packets, 3);
        assert_eq!(live2.invalid_packets, 3);
        assert_eq!(live2.rejected_packets, 4);

        let rollup2 = host_fw.traffic_rollup().await.expect("rollup2");
        assert_eq!(rollup2.blocked_packets, 3);
        assert_eq!(rollup2.invalid_packets, 3);
        assert_eq!(rollup2.rejected_packets, 4);
    }
}
