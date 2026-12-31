//! Driver Debian/Linux (`nftables` nativo em tabela isolada `inet netmonitor_fw`).
//!
//! Implementa [`FirewallDriver`] separando 100% o núcleo puro (`compiler`,
//! `parser`, `coexistence`, `import`) da borda de E/S via
//! [`AgentFirewallExecutor`].

pub mod coexistence;
pub mod compiler;
pub mod import;
pub mod parser;

use std::collections::BTreeMap;

use agent_protocol::firewall::{
    FirewallCall, FirewallIpFamily, QuickBlockAction, QuickBlockDirection as WireQuickBlockDir,
};
use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};
use netmonitor_core::shared::errors::{AppError, AppResult};
use uuid::Uuid;

use crate::{
    driver::{
        ApplyMode, ApplyPlan, ApplyReceipt, ArtifactFormat, CompileContext, ConfirmReceipt,
        DiagnosticSeverity, DriverCapabilities, DriverDiagnostic, DriverDiagnosticCode,
        DryRunResult, FirewallAgentCaller, FirewallDriver, ImportOptions, ImportReport,
        ObservedState, QuickBlockEntry, QuickBlockReceipt, QuickBlockRef, RawObservedSnapshot,
        RollbackReceipt, TargetEnvironmentMeta, TargetHandle,
    },
    model::{CanonicalRuleset, DriverKind, IpFamily, QuickBlockDirection},
};

const INSPECT_TIMEOUT_MS: u64 = 15_000;
const DRY_RUN_TIMEOUT_MS: u64 = 15_000;
const APPLY_TIMEOUT_MS: u64 = 20_000;
const QUICK_BLOCK_TIMEOUT_MS: u64 = 10_000;

/// Driver concreto para servidores Debian/Linux gerenciados via `netmonitor-agent`.
#[derive(Debug, Clone, Copy, Default)]
pub struct DebianNftablesDriver;

#[async_trait]
impl FirewallDriver for DebianNftablesDriver {
    fn kind(&self) -> DriverKind {
        DriverKind::DebianNftables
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
            supports_dry_run_native: true,
            supports_atomic_commit: true,
            supports_partial_managed_scope: true,
            supports_rule_counters: true,
            supports_conntrack_stream: true,
            supports_coexistence_modes: true,
            supports_traffic_flow_export: false,
            artifact_format: ArtifactFormat::Nftables,
        }
    }

    fn compile(&self, desired: &CanonicalRuleset, ctx: &CompileContext) -> AppResult<ApplyPlan> {
        compiler::compile_nftables(desired, ctx)
    }

    fn parse_observed(&self, raw: &RawObservedSnapshot) -> AppResult<ObservedState> {
        parser::parse_observed_snapshot(raw)
    }

    fn import_ruleset(
        &self,
        observed: &ObservedState,
        options: &ImportOptions,
    ) -> AppResult<ImportReport> {
        import::import_from_observed(observed, options)
    }

    async fn inspect(&self, target: &TargetHandle) -> AppResult<RawObservedSnapshot> {
        let agent = require_agent(target)?;
        let raw_val = agent
            .call(FirewallCall::Inspect, INSPECT_TIMEOUT_MS)
            .await?;
        let payload = raw_val
            .get("rulesetJson")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string();

        let env = raw_val
            .get("environment")
            .cloned()
            .and_then(|v| serde_json::from_value::<TargetEnvironmentMeta>(v).ok())
            .unwrap_or_else(|| TargetEnvironmentMeta {
                target_id: target.target_id,
                ..Default::default()
            });

        Ok(RawObservedSnapshot {
            captured_at: Utc::now(),
            driver: DriverKind::DebianNftables,
            payload,
            auxiliary: BTreeMap::new(),
            environment: env,
        })
    }

    async fn dry_run(&self, target: &TargetHandle, plan: &ApplyPlan) -> AppResult<DryRunResult> {
        let agent = require_agent(target)?;
        let script = extract_nft_artifact(plan)?;
        let res = agent
            .call(
                FirewallCall::DryRun {
                    ruleset_nft: script.to_string(),
                    base_hash: plan.base_state_hash.clone(),
                },
                DRY_RUN_TIMEOUT_MS,
            )
            .await?;
        let ok = res
            .get("ok")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let raw_output = res
            .get("stderr")
            .or_else(|| res.get("output"))
            .and_then(serde_json::Value::as_str)
            .map(String::from);

        let mut diagnostics = Vec::new();
        if !ok {
            if let Some(ref msg) = raw_output {
                let lower = msg.to_ascii_lowercase();
                if lower.contains("management_guard") || lower.contains("proibida") {
                    diagnostics.push(DriverDiagnostic {
                        code: DriverDiagnosticCode::ManagementGuardViolation,
                        severity: DiagnosticSeverity::Blocker,
                        item_id: None,
                        field: None,
                        message: msg.clone(),
                        fallback_behavior: None,
                    });
                }
            }
        }

        Ok(DryRunResult {
            ok,
            native_validated: true,
            diagnostics,
            extra_artifacts: Vec::new(),
            raw_output,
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
                "O plano contém bloqueios ativos e não pode ser aplicado.",
            ));
        }
        let agent = require_agent(target)?;
        let script = extract_nft_artifact(plan)?;
        let tx_id = Uuid::new_v4();
        let timeout_secs = match mode {
            ApplyMode::CommitConfirm { timeout_secs } => Some(timeout_secs.max(15)),
            ApplyMode::Immediate => None,
        };

        let res = agent
            .call(
                FirewallCall::Apply {
                    transaction_id: tx_id,
                    ruleset_nft: script.to_string(),
                    base_hash: plan.base_state_hash.clone(),
                    confirm_timeout_secs: timeout_secs,
                },
                APPLY_TIMEOUT_MS,
            )
            .await?;

        let now = Utc::now();
        let state_hash = res
            .get("stateHash")
            .and_then(serde_json::Value::as_str)
            .map(String::from)
            .unwrap_or_else(|| plan.desired_hash.clone());
        let confirm_deadline = timeout_secs.map(|s| now + Duration::seconds(i64::from(s)));

        Ok(ApplyReceipt {
            transaction_id: tx_id,
            revision_id: plan.revision_id,
            applied_at: now,
            state_hash,
            confirm_deadline,
            remaining_secs: timeout_secs,
            server_now: now,
            auto_rollback_armed: timeout_secs.is_some(),
        })
    }

    async fn confirm(&self, target: &TargetHandle, tx_id: Uuid) -> AppResult<ConfirmReceipt> {
        let agent = require_agent(target)?;
        let res = agent
            .call(
                FirewallCall::Confirm {
                    transaction_id: tx_id,
                },
                APPLY_TIMEOUT_MS,
            )
            .await?;
        let persisted_to_disk = res
            .get("persistedToDisk")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(true);
        let confirmed_at = res
            .get("confirmedAt")
            .and_then(serde_json::Value::as_str)
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.with_timezone(&Utc))
            .unwrap_or_else(Utc::now);

        Ok(ConfirmReceipt {
            transaction_id: tx_id,
            confirmed_at,
            persisted_to_disk,
        })
    }

    async fn rollback(&self, target: &TargetHandle, tx_id: Uuid) -> AppResult<RollbackReceipt> {
        let agent = require_agent(target)?;
        let res = agent
            .call(
                FirewallCall::Rollback {
                    transaction_id: tx_id,
                },
                APPLY_TIMEOUT_MS,
            )
            .await?;
        let restored_state_hash = res
            .get("restoredStateHash")
            .and_then(serde_json::Value::as_str)
            .map(String::from);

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
        let agent = require_agent(target)?;
        agent
            .call(
                FirewallCall::QuickBlock {
                    family: to_wire_family(entry.family)?,
                    direction: to_wire_direction(entry.direction),
                    element: entry.cidr.clone(),
                    timeout_secs: entry.timeout_secs,
                    action: QuickBlockAction::Add,
                },
                QUICK_BLOCK_TIMEOUT_MS,
            )
            .await?;
        Ok(QuickBlockReceipt {
            block_id: entry.block_id,
            applied_at: Utc::now(),
            native_timeout: true,
        })
    }

    async fn quick_unblock(
        &self,
        target: &TargetHandle,
        reference: &QuickBlockRef,
    ) -> AppResult<()> {
        let agent = require_agent(target)?;
        agent
            .call(
                FirewallCall::QuickBlock {
                    family: to_wire_family(reference.family)?,
                    direction: to_wire_direction(reference.direction),
                    element: reference.cidr.clone(),
                    timeout_secs: None,
                    action: QuickBlockAction::Remove,
                },
                QUICK_BLOCK_TIMEOUT_MS,
            )
            .await?;
        Ok(())
    }
}

fn to_wire_family(family: IpFamily) -> AppResult<FirewallIpFamily> {
    match family {
        IpFamily::Ipv4 => Ok(FirewallIpFamily::Ipv4),
        IpFamily::Ipv6 => Ok(FirewallIpFamily::Ipv6),
        IpFamily::Any => Err(AppError::validation(
            "quick_block exige família explícita (ipv4 ou ipv6)",
        )),
    }
}

const fn to_wire_direction(direction: QuickBlockDirection) -> WireQuickBlockDir {
    match direction {
        QuickBlockDirection::Ingress => WireQuickBlockDir::Ingress,
        QuickBlockDirection::Egress => WireQuickBlockDir::Egress,
    }
}

fn require_agent(target: &TargetHandle) -> AppResult<&dyn FirewallAgentCaller> {
    target.agent.as_deref().ok_or_else(|| {
        AppError::business_rule(
            "Alvo Debian/nftables exige um agente remoto conectado (FirewallAgentCaller ausente).",
        )
    })
}

fn extract_nft_artifact(plan: &ApplyPlan) -> AppResult<&str> {
    plan.rendered_artifacts
        .iter()
        .find(|a| a.format == ArtifactFormat::Nftables)
        .map(|a| a.content.as_str())
        .ok_or_else(|| {
            AppError::Internal(anyhow::anyhow!(
                "ApplyPlan do DebianNftablesDriver sem artefato nftables"
            ))
        })
}

#[cfg(test)]
mod tests {
    use std::{
        collections::BTreeMap,
        net::{IpAddr, Ipv4Addr, Ipv6Addr},
        sync::{Arc, Mutex},
    };

    use chrono::TimeZone;

    use super::*;
    use crate::{
        agent::scope::validate_nft_script_scope,
        driver::ResolvedCountryPrefixes,
        model::{
            AddressEntry, AddressGroup, AddressMatch, AddressMatchKind, CoexistenceMode,
            FirewallRule, FirewallZone, LogOptions, NatKind, NatRule, PolicyAction, PortSpec,
            Protocol, RateLimit, RuleAction, RuleDirection, RuleOrigin, RuleSchedule, ServiceEntry,
            ServiceGroup, ServiceMatch, ServiceMatchKind, TargetKind, TimeUnit, Weekday,
            ZoneForwarding, ZoneRole,
        },
    };

    fn fixed_now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 30, 12, 0, 0)
            .single()
            .expect("fixed_now")
    }

    fn base_ctx() -> CompileContext {
        CompileContext {
            now: fixed_now(),
            target_meta: TargetEnvironmentMeta {
                target_id: 7,
                target_name: "srv-debian-01".into(),
                firewall_backend_version: Some("1.0.6".into()),
                interfaces: vec!["eth0".into(), "eth1".into(), "wg0".into()],
                management_endpoints: vec!["10.8.0.1:3333".into()],
                docker_detected: false,
                wireguard_interfaces: vec!["wg0".into()],
                active_managers: Vec::new(),
                in_container: false,
                isolated_netns: false,
                has_cap_net_admin: true,
                ipv6_enabled: true,
                ..Default::default()
            },
            observed: None,
            previous_rendered: None,
            coexistence_mode: CoexistenceMode::CoexistIsolatedTable,
            resolved_geoip: BTreeMap::new(),
        }
    }

    #[test]
    fn snapshot_minimal_default_policy_passa_no_validador_de_escopo() {
        let mut rs = CanonicalRuleset::default();
        rs.management_guard.preserve_management_cidrs =
            vec!["10.8.0.0/24".into(), "192.168.1.0/24".into()];

        let plan = DebianNftablesDriver
            .compile(&rs, &base_ctx())
            .expect("compile");
        assert!(plan.blockers.is_empty());
        let nft = &plan.rendered_artifacts[0].content;
        assert!(!nft.contains("flush ruleset"));
        assert_eq!(validate_nft_script_scope(nft, true), Ok(()));
        insta::assert_snapshot!("minimal_default_policy", nft);
    }

    #[test]
    fn snapshot_multi_zone_nat_hairpin_log_schedule_e_docker() {
        let mut ctx = base_ctx();
        ctx.target_meta.docker_detected = true;
        ctx.resolved_geoip.insert(
            "CN".into(),
            ResolvedCountryPrefixes {
                ipv4: vec!["1.0.1.0/24".into()],
                ipv6: vec!["2001:db8:cn::/48".into()],
            },
        );

        let mut rs = CanonicalRuleset::default();
        rs.management_guard.preserve_management_cidrs = vec!["10.8.0.0/24".into()];
        rs.zones = vec![
            FirewallZone {
                id: "wan".into(),
                name: "WAN".into(),
                interfaces: vec!["eth0".into()],
                logical_networks: Vec::new(),
                subnets: Vec::new(),
                input: PolicyAction::Drop,
                output: PolicyAction::Accept,
                forward: PolicyAction::Drop,
                masquerade: true,
                mss_clamping: true,
                role: ZoneRole::Wan,
            },
            FirewallZone {
                id: "lan".into(),
                name: "LAN".into(),
                interfaces: vec!["eth1".into()],
                logical_networks: Vec::new(),
                subnets: vec!["10.20.0.0/24".into()],
                input: PolicyAction::Accept,
                output: PolicyAction::Accept,
                forward: PolicyAction::Accept,
                masquerade: false,
                mss_clamping: false,
                role: ZoneRole::Lan,
            },
        ];
        rs.zone_forwardings = vec![ZoneForwarding {
            id: "lan_to_wan".into(),
            src_zone: "lan".into(),
            dest_zone: "wan".into(),
            enabled: true,
            family: IpFamily::Any,
        }];
        rs.address_groups = vec![AddressGroup {
            id: "escritorio".into(),
            name: "Escritório".into(),
            description: None,
            entries: vec![
                AddressEntry::Cidr {
                    cidr: "10.20.0.0/24".into(),
                },
                AddressEntry::Ip {
                    ip: IpAddr::V4(Ipv4Addr::new(198, 51, 100, 10)),
                },
                AddressEntry::Ip {
                    ip: IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1)),
                },
            ],
            is_dynamic_blocklist: false,
        }];
        rs.service_groups = vec![ServiceGroup {
            id: "web".into(),
            name: "Web".into(),
            description: None,
            entries: vec![ServiceEntry {
                protocol: Protocol::Tcp,
                ports: vec![
                    PortSpec::Single { port: 80 },
                    PortSpec::Single { port: 443 },
                ],
                icmp_types: Vec::new(),
            }],
        }];
        rs.rules = vec![
            FirewallRule {
                id: Uuid::parse_str("11111111-0000-4000-8000-000000000001").expect("uuid"),
                name: "Liberar Web".into(),
                description: None,
                enabled: true,
                priority: 10,
                direction: RuleDirection::Input,
                family: IpFamily::Any,
                src_zone: Some("wan".into()),
                dest_zone: None,
                src: AddressMatch::default(),
                dest: AddressMatch::default(),
                service: ServiceMatch {
                    match_kind: ServiceMatchKind::GroupRef {
                        group_id: "web".into(),
                    },
                    negate: false,
                },
                action: RuleAction::Accept,
                rate_limit: Some(RateLimit {
                    count: 100,
                    per: TimeUnit::Second,
                    burst: Some(200),
                }),
                log: LogOptions::default(),
                schedule: None,
                expires_at: None,
                origin: RuleOrigin::Manual,
                counter_enabled: true,
            },
            FirewallRule {
                id: Uuid::parse_str("a1b2c3d4-0000-4000-8000-000000000002").expect("uuid"),
                name: "Bloquear Telnet com log".into(),
                description: None,
                enabled: true,
                priority: 20,
                direction: RuleDirection::Input,
                family: IpFamily::Any,
                src_zone: Some("wan".into()),
                dest_zone: None,
                src: AddressMatch {
                    match_kind: AddressMatchKind::GroupRef {
                        group_id: "escritorio".into(),
                    },
                    negate: true,
                },
                dest: AddressMatch::default(),
                service: ServiceMatch {
                    match_kind: ServiceMatchKind::Inline {
                        entries: vec![ServiceEntry {
                            protocol: Protocol::Tcp,
                            ports: vec![PortSpec::Single { port: 23 }],
                            icmp_types: Vec::new(),
                        }],
                    },
                    negate: false,
                },
                action: RuleAction::Drop,
                rate_limit: None,
                log: LogOptions {
                    enabled: true,
                    prefix: None,
                    rate_limit_per_min: Some(30),
                },
                schedule: Some(RuleSchedule {
                    start_time: "08:00".into(),
                    stop_time: "18:00".into(),
                    weekdays: vec![Weekday::Mon, Weekday::Fri],
                    utc: false,
                }),
                expires_at: None,
                origin: RuleOrigin::Manual,
                counter_enabled: true,
            },
            FirewallRule {
                id: Uuid::parse_str("99999999-0000-4000-8000-000000000009").expect("uuid"),
                name: "Regra Expirada".into(),
                description: None,
                enabled: true,
                priority: 30,
                direction: RuleDirection::Input,
                family: IpFamily::Ipv4,
                src_zone: Some("wan".into()),
                dest_zone: None,
                src: AddressMatch::default(),
                dest: AddressMatch::default(),
                service: ServiceMatch::default(),
                action: RuleAction::Accept,
                rate_limit: None,
                log: LogOptions::default(),
                schedule: None,
                expires_at: Some(fixed_now() - Duration::hours(1)),
                origin: RuleOrigin::Manual,
                counter_enabled: true,
            },
        ];
        rs.nat_rules = vec![NatRule {
            id: Uuid::parse_str("33333333-0000-4000-8000-000000000003").expect("uuid"),
            name: "HTTPS interno".into(),
            enabled: true,
            priority: 10,
            nat: NatKind::PortForward {
                src_zone: "wan".into(),
                proto: Protocol::Tcp,
                external_port: PortSpec::Single { port: 8443 },
                internal_ip: IpAddr::V4(Ipv4Addr::new(10, 20, 0, 50)),
                internal_port: Some(PortSpec::Single { port: 443 }),
                dest_zone: Some("lan".into()),
                src_dip: Some("203.0.113.10".into()),
                reflection: true,
                allowed_src: AddressMatch::default(),
            },
            log: false,
            counter_enabled: true,
        }];

        let plan = DebianNftablesDriver.compile(&rs, &ctx).expect("compile");
        assert!(plan.blockers.is_empty(), "{:?}", plan.blockers);
        assert!(plan
            .warnings
            .iter()
            .any(|w| w.code == DriverDiagnosticCode::RuleExpiredOmitted));
        assert!(plan
            .warnings
            .iter()
            .any(|w| w.code == DriverDiagnosticCode::IpsetMixedFamilySplit));
        assert!(plan
            .warnings
            .iter()
            .any(|w| w.code == DriverDiagnosticCode::CoexistenceDockerDetected));
        assert!(plan
            .warnings
            .iter()
            .any(|w| w.code == DriverDiagnosticCode::NatReflectionEmulated));

        let nft = &plan.rendered_artifacts[0].content;
        assert_eq!(validate_nft_script_scope(nft, true), Ok(()));
        assert!(nft.contains("chain log_drop_a1b2c3d4"));
        assert!(!nft.contains("99999999-0000-4000-8000-000000000009"));
        insta::assert_snapshot!("multi_zone_nat_hairpin_docker", nft);
    }

    #[derive(Default)]
    struct FakeAgent {
        calls: Mutex<Vec<String>>,
    }

    #[async_trait]
    impl FirewallAgentCaller for FakeAgent {
        async fn call(&self, call: FirewallCall, _timeout_ms: u64) -> AppResult<serde_json::Value> {
            let tag = match &call {
                FirewallCall::ProbeEnvironment => "probe".into(),
                FirewallCall::Inspect => "inspect".into(),
                FirewallCall::DryRun { .. } => "dry_run".into(),
                FirewallCall::Apply { .. } => "apply".into(),
                FirewallCall::Confirm { .. } => "confirm".into(),
                FirewallCall::Rollback { .. } => "rollback".into(),
                FirewallCall::QuickBlock {
                    family,
                    direction,
                    element,
                    action,
                    ..
                } => format!(
                    "qb:{family:?}:{direction:?}:{element}:rm={}",
                    *action == QuickBlockAction::Remove
                ),
                FirewallCall::ReadCounters => "read_counters".into(),
            };
            self.calls.lock().expect("lock").push(tag);
            Ok(match call {
                FirewallCall::Inspect => serde_json::json!({"rulesetJson": "{\"nftables\":[]}"}),
                FirewallCall::DryRun { .. } | FirewallCall::QuickBlock { .. } => {
                    serde_json::json!({"ok": true})
                }
                FirewallCall::Apply { .. } => serde_json::json!({"stateHash": "h1"}),
                FirewallCall::Confirm { .. } => serde_json::json!({"persistedToDisk": true}),
                FirewallCall::Rollback { .. } => serde_json::json!({"restoredStateHash": "h0"}),
                FirewallCall::ProbeEnvironment => serde_json::json!({"ok": true}),
                FirewallCall::ReadCounters => serde_json::json!({"counters": []}),
            })
        }
    }

    #[tokio::test]
    async fn fluxo_completo_dry_run_apply_confirm_e_quick_block_egress() {
        let fake = Arc::new(FakeAgent::default());
        let handle = TargetHandle {
            target_id: 7,
            target_kind: TargetKind::LinuxAgent,
            driver_kind: DriverKind::DebianNftables,
            probe_id: Some(1),
            device_id: None,
            ssh: None,
            agent: Some(fake.clone()),
        };

        let plan = DebianNftablesDriver
            .compile(&CanonicalRuleset::default(), &base_ctx())
            .expect("compile");

        let dry = DebianNftablesDriver
            .dry_run(&handle, &plan)
            .await
            .expect("dry_run");
        assert!(dry.ok);

        let receipt = DebianNftablesDriver
            .apply(
                &handle,
                &plan,
                ApplyMode::CommitConfirm { timeout_secs: 60 },
            )
            .await
            .expect("apply");
        assert!(receipt.auto_rollback_armed);
        assert_eq!(receipt.remaining_secs, Some(60));

        let conf = DebianNftablesDriver
            .confirm(&handle, receipt.transaction_id)
            .await
            .expect("confirm");
        assert!(conf.persisted_to_disk);

        DebianNftablesDriver
            .quick_block(
                &handle,
                &QuickBlockEntry {
                    block_id: 42,
                    cidr: "198.51.100.99/32".into(),
                    family: IpFamily::Ipv4,
                    direction: QuickBlockDirection::Egress,
                    timeout_secs: Some(3600),
                    reason: Some("beacon".into()),
                },
            )
            .await
            .expect("quick_block");

        DebianNftablesDriver
            .quick_unblock(
                &handle,
                &QuickBlockRef {
                    block_id: 42,
                    cidr: "198.51.100.99/32".into(),
                    family: IpFamily::Ipv4,
                    direction: QuickBlockDirection::Egress,
                },
            )
            .await
            .expect("quick_unblock");

        let calls = fake.calls.lock().expect("lock").clone();
        assert_eq!(
            calls,
            vec![
                "dry_run",
                "apply",
                "confirm",
                "qb:Ipv4:Egress:198.51.100.99/32:rm=false",
                "qb:Ipv4:Egress:198.51.100.99/32:rm=true",
            ]
        );
    }

    #[tokio::test]
    async fn blockers_impedem_apply_em_netns_isolado_mac_em_output_e_geoip_ausente() {
        let mut ctx = base_ctx();
        ctx.target_meta.in_container = true;
        ctx.target_meta.isolated_netns = true;

        let mut rs = CanonicalRuleset::default();
        rs.address_groups.push(AddressGroup {
            id: "bloqueio_pais".into(),
            name: "Bloqueio País".into(),
            description: None,
            entries: vec![AddressEntry::Country { code: "RU".into() }],
            is_dynamic_blocklist: false,
        });
        rs.rules.push(FirewallRule {
            id: Uuid::parse_str("44444444-0000-4000-8000-000000000004").expect("uuid"),
            name: "MAC em output invalido".into(),
            description: None,
            enabled: true,
            priority: 10,
            direction: RuleDirection::Output,
            family: IpFamily::Ipv4,
            src_zone: None,
            dest_zone: None,
            src: AddressMatch {
                match_kind: AddressMatchKind::Inline {
                    entries: vec![AddressEntry::Mac {
                        mac: "aa:bb:cc:dd:ee:ff".into(),
                    }],
                },
                negate: false,
            },
            dest: AddressMatch::default(),
            service: ServiceMatch::default(),
            action: RuleAction::Drop,
            rate_limit: None,
            log: LogOptions::default(),
            schedule: None,
            expires_at: None,
            origin: RuleOrigin::Manual,
            counter_enabled: true,
        });

        let plan = DebianNftablesDriver.compile(&rs, &ctx).expect("compile");
        assert!(plan.has_blockers());
        assert!(plan
            .blockers
            .iter()
            .any(|b| b.code == DriverDiagnosticCode::AgentIsolatedNetns));
        assert!(plan
            .blockers
            .iter()
            .any(|b| b.code == DriverDiagnosticCode::UnsupportedGeoipDatabase));
        assert!(plan
            .blockers
            .iter()
            .any(|b| b.code == DriverDiagnosticCode::UnsupportedMacInOutput));

        let fake = Arc::new(FakeAgent::default());
        let handle = TargetHandle {
            target_id: 7,
            target_kind: TargetKind::LinuxAgent,
            driver_kind: DriverKind::DebianNftables,
            probe_id: Some(1),
            device_id: None,
            ssh: None,
            agent: Some(fake.clone()),
        };
        let err = DebianNftablesDriver
            .apply(&handle, &plan, ApplyMode::Immediate)
            .await
            .expect_err("plan com blocker deve falhar antes de chamar o agente");
        assert!(err.to_string().contains("bloqueios"));
        assert!(fake.calls.lock().expect("lock").is_empty());
    }

    #[test]
    fn detecta_drift_quando_regra_muda_na_tabela_gerenciada() {
        let base_json = serde_json::json!({
            "nftables": [
                {"table": {"family": "inet", "name": "netmonitor_fw"}},
                {"chain": {"family": "inet", "table": "netmonitor_fw", "name": "input", "type": "filter", "hook": "input", "prio": 0, "policy": "drop"}},
                {"rule": {
                    "family": "inet", "table": "netmonitor_fw", "chain": "input",
                    "comment": "nm:11111111-0000-4000-8000-000000000001",
                    "expr": [
                        {"match": {"op": "==", "left": {"payload": {"protocol": "tcp", "field": "dport"}}, "right": 443}},
                        {"accept": null}
                    ]
                }}
            ]
        })
        .to_string();

        let drifted_json = serde_json::json!({
            "nftables": [
                {"table": {"family": "inet", "name": "netmonitor_fw"}},
                {"chain": {"family": "inet", "table": "netmonitor_fw", "name": "input", "type": "filter", "hook": "input", "prio": 0, "policy": "drop"}},
                {"rule": {
                    "family": "inet", "table": "netmonitor_fw", "chain": "input",
                    "comment": "nm:11111111-0000-4000-8000-000000000001",
                    "expr": [
                        {"match": {"op": "==", "left": {"payload": {"protocol": "tcp", "field": "dport"}}, "right": 8080}},
                        {"accept": null}
                    ]
                }}
            ]
        })
        .to_string();

        let obs1 = DebianNftablesDriver
            .parse_observed(&RawObservedSnapshot {
                captured_at: fixed_now(),
                driver: DriverKind::DebianNftables,
                payload: base_json,
                auxiliary: BTreeMap::new(),
                environment: TargetEnvironmentMeta::default(),
            })
            .expect("obs1");
        let obs2 = DebianNftablesDriver
            .parse_observed(&RawObservedSnapshot {
                captured_at: fixed_now(),
                driver: DriverKind::DebianNftables,
                payload: drifted_json,
                auxiliary: BTreeMap::new(),
                environment: TargetEnvironmentMeta::default(),
            })
            .expect("obs2");

        assert_ne!(obs1.state_hash, obs2.state_hash);
        let diff = crate::driver::diff::compute_drift_diff(
            &obs1.canonical,
            &obs2.canonical,
            &obs1.state_hash,
            &obs2.state_hash,
        );
        assert!(diff.has_drift);
        assert!(!diff.modified_items.is_empty());
    }

    #[test]
    fn nat_aplica_allowed_src_src_e_negacao_de_servico_sem_porta() {
        let mut ctx = base_ctx();
        ctx.target_meta.docker_detected = true;

        let rs = CanonicalRuleset {
            zones: vec![FirewallZone {
                id: "wan".into(),
                name: "WAN".into(),
                interfaces: vec!["eth0".into()],
                logical_networks: Vec::new(),
                subnets: Vec::new(),
                input: PolicyAction::Drop,
                output: PolicyAction::Accept,
                forward: PolicyAction::Drop,
                masquerade: false,
                mss_clamping: false,
                role: ZoneRole::Wan,
            }],
            rules: vec![FirewallRule {
                id: Uuid::parse_str("55555555-0000-4000-8000-000000000005").expect("uuid"),
                name: "Negar nao-TCP sem porta".into(),
                description: None,
                enabled: true,
                priority: 10,
                direction: RuleDirection::Input,
                family: IpFamily::Ipv4,
                src_zone: Some("wan".into()),
                dest_zone: None,
                src: AddressMatch::default(),
                dest: AddressMatch::default(),
                service: ServiceMatch {
                    match_kind: ServiceMatchKind::Inline {
                        entries: vec![
                            ServiceEntry {
                                protocol: Protocol::Tcp,
                                ports: Vec::new(),
                                icmp_types: Vec::new(),
                            },
                            ServiceEntry {
                                protocol: Protocol::Icmp,
                                ports: Vec::new(),
                                icmp_types: Vec::new(),
                            },
                        ],
                    },
                    negate: true,
                },
                action: RuleAction::Drop,
                rate_limit: None,
                log: LogOptions::default(),
                schedule: None,
                expires_at: None,
                origin: RuleOrigin::Manual,
                counter_enabled: true,
            }],
            nat_rules: vec![
                NatRule {
                    id: Uuid::parse_str("66666666-0000-4000-8000-000000000006").expect("uuid"),
                    name: "PF restrito por origem".into(),
                    enabled: true,
                    priority: 10,
                    nat: NatKind::PortForward {
                        src_zone: "wan".into(),
                        proto: Protocol::Tcp,
                        external_port: PortSpec::Single { port: 8443 },
                        internal_ip: IpAddr::V4(Ipv4Addr::new(10, 20, 0, 50)),
                        internal_port: Some(PortSpec::Single { port: 443 }),
                        dest_zone: None,
                        src_dip: Some("203.0.113.10; flush ruleset".into()),
                        reflection: false,
                        allowed_src: AddressMatch {
                            match_kind: AddressMatchKind::Inline {
                                entries: vec![AddressEntry::Cidr {
                                    cidr: "198.51.100.0/24".into(),
                                }],
                            },
                            negate: false,
                        },
                    },
                    log: false,
                    counter_enabled: true,
                },
                NatRule {
                    id: Uuid::parse_str("77777777-0000-4000-8000-000000000007").expect("uuid"),
                    name: "Masq sub-rede LAN".into(),
                    enabled: true,
                    priority: 20,
                    nat: NatKind::Masquerade {
                        out_zone: "wan".into(),
                        src: AddressMatch {
                            match_kind: AddressMatchKind::Inline {
                                entries: vec![AddressEntry::Cidr {
                                    cidr: "10.20.0.0/24".into(),
                                }],
                            },
                            negate: false,
                        },
                    },
                    log: false,
                    counter_enabled: true,
                },
                NatRule {
                    id: Uuid::parse_str("88888888-0000-4000-8000-000000000008").expect("uuid"),
                    name: "SNAT DMZ".into(),
                    enabled: true,
                    priority: 30,
                    nat: NatKind::Snat {
                        out_zone: "wan".into(),
                        src: AddressMatch {
                            match_kind: AddressMatchKind::Inline {
                                entries: vec![AddressEntry::Cidr {
                                    cidr: "10.30.0.0/24".into(),
                                }],
                            },
                            negate: false,
                        },
                        to_ip: IpAddr::V4(Ipv4Addr::new(203, 0, 113, 20)),
                    },
                    log: false,
                    counter_enabled: true,
                },
            ],
            ..Default::default()
        };

        let plan = DebianNftablesDriver.compile(&rs, &ctx).expect("compile");
        let nft = &plan.rendered_artifacts[0].content;

        // 1. Escopo válido mesmo com `src_dip` malicioso (ignorado/sanitizado).
        assert_eq!(validate_nft_script_scope(nft, true), Ok(()));
        assert!(!nft.contains("flush ruleset"));

        // 2. Docker coexistência aparece ANTES do jump para `zone_wan_fwd`.
        let pos_docker = nft.find("nm:coexist:docker_out").expect("docker_out");
        let pos_zone_fwd = nft.find("jump zone_wan_fwd").expect("zone_wan_fwd");
        assert!(pos_docker < pos_zone_fwd);

        // 3. `allowed_src` presente tanto em prerouting quanto em forward `ct status dnat`.
        assert!(nft.contains("iifname \"eth0\" ip saddr 198.51.100.0/24 tcp dport 8443 counter dnat ip to 10.20.0.50:443"));
        assert!(nft.contains("ct status dnat ip saddr 198.51.100.0/24 ip daddr 10.20.0.50 tcp dport 443 counter accept"));

        // 4. `Masquerade::src` e `Snat::src` aplicados em postrouting.
        assert!(nft.contains("oifname \"eth0\" ip saddr 10.20.0.0/24 counter masquerade"));
        assert!(
            nft.contains("oifname \"eth0\" ip saddr 10.30.0.0/24 counter snat ip to 203.0.113.20")
        );

        // 5. Negação de protocolo sem porta preservada (`!=`).
        assert!(nft.contains("meta l4proto != tcp"));
        assert!(nft.contains("meta l4proto != icmp"));
    }
}
