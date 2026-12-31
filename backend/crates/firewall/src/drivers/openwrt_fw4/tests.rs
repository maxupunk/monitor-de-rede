use std::{
    collections::BTreeMap,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    sync::{Arc, Mutex},
};

use async_trait::async_trait;
use chrono::{TimeZone, Utc};
use netmonitor_core::shared::{errors::AppResult, shell_escape::escape_uci};
use uuid::Uuid;

use crate::{
    driver::{
        hash::sanitize_slug, ApplyMode, ArtifactFormat, CompileContext, DiagnosticSeverity,
        DriverDiagnosticCode, FirewallDriver, ImportFidelity, ImportOptions, QuickBlockEntry,
        QuickBlockRef, RawObservedSnapshot, ResolvedCountryPrefixes, SshExecOutput, SshExecutor,
        TargetEnvironmentMeta, TargetHandle,
    },
    model::{
        AddressEntry, AddressGroup, AddressMatch, AddressMatchKind, CanonicalRuleset,
        CoexistenceMode, DefaultPolicies, DriverKind, FirewallRule, FirewallZone, IpFamily,
        LogOptions, ManagementGuard, NatKind, NatRule, PolicyAction, PortSpec, Protocol,
        QuickBlockDirection, RateLimit, RuleAction, RuleDirection, RuleOrigin, RuleSchedule,
        ServiceEntry, ServiceGroup, ServiceMatch, ServiceMatchKind, TargetKind, TimeUnit, Weekday,
        ZoneForwarding, ZoneRole,
    },
};

use super::{
    parser::{
        parse_network_interface_dump, parse_nft_fw4_counters, parse_uci_show, AUX_FW4_BINARIES,
        AUX_NET_DUMP, AUX_NFT_FW4, AUX_UCI_CHANGES,
    },
    remote::{build_apply_command, build_dry_run_command},
    uci::compute_managed_state_hash,
    OpenwrtFw4Driver,
};

fn fixed_now() -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 30, 12, 0, 0)
        .single()
        .expect("timestamp fixo")
}

fn base_ctx() -> CompileContext {
    CompileContext {
        now: fixed_now(),
        target_meta: TargetEnvironmentMeta {
            target_id: 42,
            target_name: "openwrt-filial".to_owned(),
            os_version: Some("24.10.0".to_owned()),
            firewall_backend_version: Some("fw4".to_owned()),
            ipv6_enabled: true,
            ..TargetEnvironmentMeta::default()
        },
        observed: None,
        previous_rendered: None,
        coexistence_mode: CoexistenceMode::CoexistIsolatedTable,
        resolved_geoip: BTreeMap::new(),
    }
}

fn sample_zones() -> Vec<FirewallZone> {
    vec![
        FirewallZone {
            id: "lan".to_owned(),
            name: "LAN".to_owned(),
            interfaces: Vec::new(),
            logical_networks: vec!["lan".to_owned()],
            subnets: Vec::new(),
            input: PolicyAction::Accept,
            output: PolicyAction::Accept,
            forward: PolicyAction::Accept,
            masquerade: false,
            mss_clamping: false,
            role: ZoneRole::Lan,
        },
        FirewallZone {
            id: "wan".to_owned(),
            name: "WAN".to_owned(),
            interfaces: Vec::new(),
            logical_networks: vec!["wan".to_owned(), "wan6".to_owned()],
            subnets: Vec::new(),
            input: PolicyAction::Reject,
            output: PolicyAction::Accept,
            forward: PolicyAction::Reject,
            masquerade: true,
            mss_clamping: true,
            role: ZoneRole::Wan,
        },
    ]
}

fn main_uci_artifact(plan: &crate::driver::ApplyPlan) -> &str {
    &plan
        .rendered_artifacts
        .iter()
        .find(|a| a.format == ArtifactFormat::UciBatch && !a.filename.starts_with('/'))
        .expect("artefato principal uci_batch")
        .content
}

#[derive(Default)]
struct FakeSsh {
    calls: Mutex<Vec<String>>,
    responses: Mutex<Vec<SshExecOutput>>,
}

impl FakeSsh {
    fn with_responses(responses: Vec<SshExecOutput>) -> Arc<Self> {
        Arc::new(Self {
            calls: Mutex::new(Vec::new()),
            responses: Mutex::new(responses),
        })
    }

    fn recorded_calls(&self) -> Vec<String> {
        self.calls.lock().expect("lock").clone()
    }
}

#[async_trait]
impl SshExecutor for FakeSsh {
    async fn exec(&self, command: &str, _timeout_ms: u64) -> AppResult<SshExecOutput> {
        self.calls.lock().expect("lock").push(command.to_owned());
        let mut queue = self.responses.lock().expect("lock");
        if queue.is_empty() {
            Ok(SshExecOutput {
                stdout: String::new(),
                stderr: String::new(),
                exit_code: Some(0),
            })
        } else {
            Ok(queue.remove(0))
        }
    }
}

fn make_target(ssh: Arc<FakeSsh>) -> TargetHandle {
    TargetHandle {
        target_id: 42,
        target_kind: TargetKind::OpenwrtDevice,
        driver_kind: DriverKind::OpenwrtFw4,
        probe_id: None,
        device_id: Some(7),
        ssh: Some(ssh),
        agent: None,
    }
}

// ── 1. Snapshots `insta` determinísticos ─────────────────────────────────────

#[test]
fn snapshot_minimal_default_policy() {
    let ruleset = CanonicalRuleset {
        management_guard: ManagementGuard {
            enabled: true,
            preserve_ssh_ports: vec![22],
            preserve_management_cidrs: vec!["10.8.0.0/24".to_owned(), "192.168.1.0/24".to_owned()],
            preserve_agent_egress: false,
            preserve_established: true,
        },
        ..CanonicalRuleset::default()
    };

    let plan = OpenwrtFw4Driver
        .compile(&ruleset, &base_ctx())
        .expect("compilação mínima");
    assert!(!plan.has_blockers());
    insta::assert_snapshot!("minimal_default_policy", main_uci_artifact(&plan));
}

#[test]
fn snapshot_multi_zone_nat_hairpin() {
    let mut ruleset = CanonicalRuleset {
        zones: sample_zones(),
        zone_forwardings: vec![ZoneForwarding {
            id: "lan_wan".to_owned(),
            src_zone: "lan".to_owned(),
            dest_zone: "wan".to_owned(),
            enabled: true,
            family: IpFamily::Any,
        }],
        nat_rules: vec![
            NatRule {
                id: Uuid::parse_str("33333333-0000-4000-8000-000000000003").unwrap(),
                name: "HTTPS interno".to_owned(),
                enabled: true,
                priority: 10,
                nat: NatKind::PortForward {
                    src_zone: "wan".to_owned(),
                    proto: Protocol::Tcp,
                    external_port: PortSpec::Single { port: 8443 },
                    internal_ip: IpAddr::V4(Ipv4Addr::new(10, 20, 0, 50)),
                    internal_port: Some(PortSpec::Single { port: 443 }),
                    dest_zone: Some("lan".to_owned()),
                    src_dip: None,
                    reflection: true,
                    allowed_src: AddressMatch::default(),
                },
                log: false,
                counter_enabled: true,
            },
            NatRule {
                id: Uuid::parse_str("44444444-0000-4000-8000-000000000004").unwrap(),
                name: "SNAT servidor".to_owned(),
                enabled: true,
                priority: 20,
                nat: NatKind::Snat {
                    out_zone: "wan".to_owned(),
                    src: AddressMatch {
                        match_kind: AddressMatchKind::Inline {
                            entries: vec![AddressEntry::Cidr {
                                cidr: "10.20.0.0/24".to_owned(),
                            }],
                        },
                        negate: false,
                    },
                    to_ip: IpAddr::V4(Ipv4Addr::new(198, 51, 100, 2)),
                },
                log: false,
                counter_enabled: true,
            },
        ],
        management_guard: ManagementGuard {
            enabled: true,
            preserve_ssh_ports: vec![22],
            preserve_management_cidrs: vec!["10.8.0.0/24".to_owned()],
            preserve_agent_egress: false,
            preserve_established: true,
        },
        ..CanonicalRuleset::default()
    };
    ruleset.zones.push(FirewallZone {
        id: "dmz".to_owned(),
        name: "DMZ".to_owned(),
        interfaces: vec!["eth0.30".to_owned()],
        logical_networks: Vec::new(),
        subnets: vec!["10.30.0.0/24".to_owned()],
        input: PolicyAction::Drop,
        output: PolicyAction::Accept,
        forward: PolicyAction::Drop,
        masquerade: false,
        mss_clamping: false,
        role: ZoneRole::Dmz,
    });

    let plan = OpenwrtFw4Driver
        .compile(&ruleset, &base_ctx())
        .expect("compilação multi-zona");
    assert!(!plan.has_blockers());
    assert!(plan
        .warnings
        .iter()
        .any(|w| w.code == DriverDiagnosticCode::OpenwrtZoneInterfaceUnresolved));
    insta::assert_snapshot!("multi_zone_nat_hairpin", main_uci_artifact(&plan));
}

#[test]
fn snapshot_mixed_v4_v6_and_service_expansion() {
    let ruleset = CanonicalRuleset {
        zones: sample_zones(),
        address_groups: vec![AddressGroup {
            id: "escritorio".to_owned(),
            name: "Escritório".to_owned(),
            description: None,
            entries: vec![
                AddressEntry::Cidr {
                    cidr: "10.20.0.0/24".to_owned(),
                },
                AddressEntry::Ip {
                    ip: IpAddr::V4(Ipv4Addr::new(198, 51, 100, 10)),
                },
                AddressEntry::Ip {
                    ip: IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1)),
                },
            ],
            is_dynamic_blocklist: false,
        }],
        service_groups: vec![ServiceGroup {
            id: "web_e_vpn".to_owned(),
            name: "Web e WireGuard".to_owned(),
            description: None,
            entries: vec![
                ServiceEntry {
                    protocol: Protocol::Tcp,
                    ports: vec![
                        PortSpec::Single { port: 80 },
                        PortSpec::Single { port: 443 },
                    ],
                    icmp_types: Vec::new(),
                },
                ServiceEntry {
                    protocol: Protocol::Udp,
                    ports: vec![PortSpec::Single { port: 51820 }],
                    icmp_types: Vec::new(),
                },
            ],
        }],
        rules: vec![
            FirewallRule {
                id: Uuid::parse_str("11111111-0000-4000-8000-000000000001").unwrap(),
                name: "Liberar Web e VPN do Escritorio".to_owned(),
                description: None,
                enabled: true,
                priority: 10,
                direction: RuleDirection::Input,
                family: IpFamily::Any,
                src_zone: Some("wan".to_owned()),
                dest_zone: None,
                src: AddressMatch {
                    match_kind: AddressMatchKind::GroupRef {
                        group_id: "escritorio".to_owned(),
                    },
                    negate: false,
                },
                dest: AddressMatch::default(),
                service: ServiceMatch {
                    match_kind: ServiceMatchKind::GroupRef {
                        group_id: "web_e_vpn".to_owned(),
                    },
                    negate: false,
                },
                action: RuleAction::Accept,
                rate_limit: None,
                log: LogOptions::default(),
                schedule: None,
                expires_at: None,
                origin: RuleOrigin::Manual,
                counter_enabled: true,
            },
            FirewallRule {
                id: Uuid::parse_str("22222222-0000-4000-8000-000000000002").unwrap(),
                name: "Permitir Ping WAN".to_owned(),
                description: None,
                enabled: true,
                priority: 20,
                direction: RuleDirection::Input,
                family: IpFamily::Ipv4,
                src_zone: Some("wan".to_owned()),
                dest_zone: None,
                src: AddressMatch::default(),
                dest: AddressMatch::default(),
                service: ServiceMatch {
                    match_kind: ServiceMatchKind::Inline {
                        entries: vec![ServiceEntry {
                            protocol: Protocol::Icmp,
                            ports: Vec::new(),
                            icmp_types: vec!["echo-request".to_owned()],
                        }],
                    },
                    negate: false,
                },
                action: RuleAction::Accept,
                rate_limit: None,
                log: LogOptions::default(),
                schedule: None,
                expires_at: None,
                origin: RuleOrigin::Manual,
                counter_enabled: true,
            },
        ],
        ..CanonicalRuleset::default()
    };

    let plan = OpenwrtFw4Driver
        .compile(&ruleset, &base_ctx())
        .expect("compilação mista");
    assert!(!plan.has_blockers());
    assert!(plan
        .warnings
        .iter()
        .any(|w| w.code == DriverDiagnosticCode::IpsetMixedFamilySplit));
    assert!(plan
        .warnings
        .iter()
        .any(|w| w.code == DriverDiagnosticCode::ServiceGroupExpanded));
    insta::assert_snapshot!(
        "mixed_v4_v6_and_service_expansion",
        main_uci_artifact(&plan)
    );
}

#[test]
fn snapshot_logging_rate_limit_and_schedule() {
    let ruleset = CanonicalRuleset {
        zones: sample_zones(),
        rules: vec![FirewallRule {
            id: Uuid::parse_str("a1b2c3d4-0000-4000-8000-000000000001").unwrap(),
            name: "Bloquear Telnet WAN".to_owned(),
            description: None,
            enabled: true,
            priority: 10,
            direction: RuleDirection::Input,
            family: IpFamily::Any,
            src_zone: Some("wan".to_owned()),
            dest_zone: None,
            src: AddressMatch {
                match_kind: AddressMatchKind::Inline {
                    entries: vec![AddressEntry::Cidr {
                        cidr: "192.168.10.0/24".to_owned(),
                    }],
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
            rate_limit: Some(RateLimit {
                count: 25,
                per: TimeUnit::Minute,
                burst: Some(5),
            }),
            log: LogOptions {
                enabled: true,
                prefix: None,
                rate_limit_per_min: Some(20),
            },
            schedule: Some(RuleSchedule {
                start_time: "22:00".to_owned(),
                stop_time: "06:00".to_owned(),
                weekdays: vec![
                    Weekday::Mon,
                    Weekday::Tue,
                    Weekday::Wed,
                    Weekday::Thu,
                    Weekday::Fri,
                ],
                utc: false,
            }),
            expires_at: None,
            origin: RuleOrigin::Manual,
            counter_enabled: true,
        }],
        ..CanonicalRuleset::default()
    };

    let plan = OpenwrtFw4Driver
        .compile(&ruleset, &base_ctx())
        .expect("compilação log/schedule");
    assert!(!plan.has_blockers());
    let uci = main_uci_artifact(&plan);
    assert!(uci.contains("log_prefix='NM_FW:a1b2c3d4:drop '"));
    assert!(uci.contains("log_limit='20/minute'"));
    insta::assert_snapshot!("logging_rate_limit_and_schedule", uci);
}

#[test]
fn snapshot_preserve_unmanaged_and_vpn_zone_with_surgical_cleanup() {
    let raw_before = "\
firewall.vpn_netmonitor=zone
firewall.vpn_netmonitor.name='vpn_netmonitor'
firewall.vpn_netmonitor.input='ACCEPT'
firewall.vpn_netmonitor.network='wg_nm'
firewall.cfg01inc=include
firewall.cfg01inc.path='/etc/nftables.d/custom.nft'
firewall.nm_r_deadbeef=rule
firewall.nm_r_deadbeef.name='nm:deadbeef Regra antiga'
firewall.nm_r_deadbeef.target='DROP'
";
    let obs = OpenwrtFw4Driver
        .parse_observed(&RawObservedSnapshot {
            captured_at: fixed_now(),
            driver: DriverKind::OpenwrtFw4,
            payload: raw_before.to_owned(),
            auxiliary: BTreeMap::new(),
            environment: TargetEnvironmentMeta::default(),
        })
        .expect("parse observed");

    let mut ctx = base_ctx();
    ctx.observed = Some(obs);

    let ruleset = CanonicalRuleset {
        zones: sample_zones(),
        ..CanonicalRuleset::default()
    };

    let plan = OpenwrtFw4Driver
        .compile(&ruleset, &ctx)
        .expect("compilação limpeza cirúrgica");
    let uci = main_uci_artifact(&plan);
    assert!(uci.contains("delete firewall.nm_r_deadbeef"));
    assert!(!uci.contains("delete firewall.vpn_netmonitor"));
    assert!(!uci.contains("delete firewall.cfg01inc"));
    insta::assert_snapshot!("preserve_unmanaged_and_vpn_zone", uci);
}

#[test]
fn snapshot_expired_rules_omitted() {
    let ruleset = CanonicalRuleset {
        zones: sample_zones(),
        rules: vec![
            FirewallRule {
                id: Uuid::parse_str("eeee0001-0000-4000-8000-000000000001").unwrap(),
                name: "Manutencao vencida".to_owned(),
                description: None,
                enabled: true,
                priority: 10,
                direction: RuleDirection::Input,
                family: IpFamily::Ipv4,
                src_zone: Some("wan".to_owned()),
                dest_zone: None,
                src: AddressMatch::default(),
                dest: AddressMatch::default(),
                service: ServiceMatch::default(),
                action: RuleAction::Accept,
                rate_limit: None,
                log: LogOptions::default(),
                schedule: None,
                expires_at: Some(
                    Utc.with_ymd_and_hms(2026, 12, 30, 11, 0, 0)
                        .single()
                        .unwrap(),
                ),
                origin: RuleOrigin::Manual,
                counter_enabled: true,
            },
            FirewallRule {
                id: Uuid::parse_str("ffff0002-0000-4000-8000-000000000002").unwrap(),
                name: "Manutencao ativa".to_owned(),
                description: None,
                enabled: true,
                priority: 20,
                direction: RuleDirection::Input,
                family: IpFamily::Ipv4,
                src_zone: Some("wan".to_owned()),
                dest_zone: None,
                src: AddressMatch::default(),
                dest: AddressMatch::default(),
                service: ServiceMatch::default(),
                action: RuleAction::Accept,
                rate_limit: None,
                log: LogOptions::default(),
                schedule: None,
                expires_at: Some(
                    Utc.with_ymd_and_hms(2026, 12, 30, 15, 0, 0)
                        .single()
                        .unwrap(),
                ),
                origin: RuleOrigin::Manual,
                counter_enabled: true,
            },
        ],
        ..CanonicalRuleset::default()
    };

    let plan = OpenwrtFw4Driver
        .compile(&ruleset, &base_ctx())
        .expect("compilação expiração");
    let uci = main_uci_artifact(&plan);
    assert!(!uci.contains("eeee0001"));
    assert!(uci.contains("ffff0002"));
    assert!(plan
        .warnings
        .iter()
        .any(|w| w.code == DriverDiagnosticCode::RuleExpiredOmitted));
    insta::assert_snapshot!("expired_rules_omitted", uci);
}

// ── 2. Validação de Blockers, Warnings e Segurança de Escape ─────────────────

#[test]
fn blockers_fw3_mac_output_redirect_sem_dest_e_geoip() {
    // fw3 legado
    let mut ctx = base_ctx();
    ctx.target_meta.firewall_backend_version = Some("fw3".to_owned());
    let plan = OpenwrtFw4Driver
        .compile(&CanonicalRuleset::default(), &ctx)
        .unwrap();
    assert!(plan
        .blockers
        .iter()
        .any(|b| b.code == DriverDiagnosticCode::OpenwrtLegacyFw3));

    // MAC em output + redirect sem dest_zone + GeoIP sem base + defaults warnings
    let ruleset = CanonicalRuleset {
        defaults: DefaultPolicies {
            allow_established_related: false,
            allow_loopback: false,
            ..DefaultPolicies::default()
        },
        address_groups: vec![AddressGroup {
            id: "pais_cn".to_owned(),
            name: "China".to_owned(),
            description: None,
            entries: vec![AddressEntry::Country {
                code: "CN".to_owned(),
            }],
            is_dynamic_blocklist: false,
        }],
        rules: vec![FirewallRule {
            id: Uuid::new_v4(),
            name: "MAC na saida".to_owned(),
            description: None,
            enabled: true,
            priority: 10,
            direction: RuleDirection::Output,
            family: IpFamily::Ipv4,
            src_zone: None,
            dest_zone: Some("wan".to_owned()),
            src: AddressMatch {
                match_kind: AddressMatchKind::Inline {
                    entries: vec![AddressEntry::Mac {
                        mac: "aa:bb:cc:dd:ee:ff".to_owned(),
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
        }],
        nat_rules: vec![NatRule {
            id: Uuid::new_v4(),
            name: "PF sem dest".to_owned(),
            enabled: true,
            priority: 10,
            nat: NatKind::PortForward {
                src_zone: "wan".to_owned(),
                proto: Protocol::Tcp,
                external_port: PortSpec::Single { port: 8080 },
                internal_ip: IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10)),
                internal_port: None,
                dest_zone: None,
                src_dip: None,
                reflection: false,
                allowed_src: AddressMatch::default(),
            },
            log: false,
            counter_enabled: true,
        }],
        ..CanonicalRuleset::default()
    };

    let plan = OpenwrtFw4Driver.compile(&ruleset, &base_ctx()).unwrap();
    let blocker_codes: Vec<_> = plan.blockers.iter().map(|b| b.code).collect();
    assert!(blocker_codes.contains(&DriverDiagnosticCode::UnsupportedGeoipDatabase));
    assert!(blocker_codes.contains(&DriverDiagnosticCode::UnsupportedMacInOutput));
    assert!(blocker_codes.contains(&DriverDiagnosticCode::OpenwrtRedirectMissingDestZone));

    let warn_codes: Vec<_> = plan.warnings.iter().map(|w| w.code).collect();
    assert!(warn_codes.contains(&DriverDiagnosticCode::OpenwrtEstablishedAlwaysOn));
    assert!(warn_codes.contains(&DriverDiagnosticCode::OpenwrtLoopbackAlwaysOn));
}

#[test]
fn ipset_grande_usa_loadfile_e_limite_de_ram_dispara_blocker() {
    let mut ctx = base_ctx();
    let prefixes_250: Vec<String> = (0..250).map(|i| format!("10.0.{}.0/24", i % 256)).collect();
    ctx.resolved_geoip.insert(
        "ZZ".to_owned(),
        ResolvedCountryPrefixes {
            ipv4: prefixes_250,
            ipv6: Vec::new(),
        },
    );
    let ruleset = CanonicalRuleset {
        address_groups: vec![AddressGroup {
            id: "pais_zz".to_owned(),
            name: "ZZ".to_owned(),
            description: None,
            entries: vec![AddressEntry::Country {
                code: "ZZ".to_owned(),
            }],
            is_dynamic_blocklist: false,
        }],
        ..CanonicalRuleset::default()
    };

    let plan = OpenwrtFw4Driver.compile(&ruleset, &ctx).unwrap();
    assert!(!plan.has_blockers());
    assert!(
        main_uci_artifact(&plan).contains("loadfile='/etc/netmonitor/sets/nm_s_pais_zz_v4.txt'")
    );
    assert!(plan
        .rendered_artifacts
        .iter()
        .any(|a| a.filename == "/etc/netmonitor/sets/nm_s_pais_zz_v4.txt"));

    // Acima de 15 000 entradas dispara blocker de proteção de RAM
    let huge: Vec<String> = (0..15_001)
        .map(|i| format!("10.{}.{}.0/24", (i / 256) % 256, i % 256))
        .collect();
    ctx.resolved_geoip.insert(
        "ZZ".to_owned(),
        ResolvedCountryPrefixes {
            ipv4: huge,
            ipv6: Vec::new(),
        },
    );
    let plan_huge = OpenwrtFw4Driver.compile(&ruleset, &ctx).unwrap();
    assert!(plan_huge
        .blockers
        .iter()
        .any(|b| b.code == DriverDiagnosticCode::IpsetEntryLimitExceeded));
}

#[test]
fn escape_uci_neutraliza_injecao_e_controles() {
    assert_eq!(
        escape_uci("nome'; rm -rf / #\nmalicioso"),
        "nome'\\''; rm -rf / #malicioso"
    );
    assert_eq!(sanitize_slug("Zona São João!@#", 15), "zona_s_o_jo_o");
    assert!(sanitize_slug("nome_muito_grande_para_zona_fw4", 15).len() <= 15);
}

// ── 3. Parser, Importação, Contadores, Exposed WAN Ports e Drift ─────────────

#[test]
fn parse_import_contadores_exposed_ports_e_drift() {
    let uci_fixture = "\
firewall.cfg01e63d=defaults
firewall.cfg01e63d.input='REJECT'
firewall.cfg01e63d.output='ACCEPT'
firewall.cfg01e63d.forward='REJECT'
firewall.cfg01e63d.synflood_protect='1'
firewall.cfg02dc81=zone
firewall.cfg02dc81.name='lan'
firewall.cfg02dc81.network='lan'
firewall.cfg02dc81.input='ACCEPT'
firewall.cfg02dc81.output='ACCEPT'
firewall.cfg02dc81.forward='ACCEPT'
firewall.cfg03dc81=zone
firewall.cfg03dc81.name='wan'
firewall.cfg03dc81.network='wan' 'wan6'
firewall.cfg03dc81.input='REJECT'
firewall.cfg03dc81.output='ACCEPT'
firewall.cfg03dc81.forward='REJECT'
firewall.cfg03dc81.masq='1'
firewall.cfg03dc81.mtu_fix='1'
firewall.vpn_netmonitor=zone
firewall.vpn_netmonitor.name='vpn_netmonitor'
firewall.vpn_netmonitor.network='wg_nm'
firewall.vpn_netmonitor.input='ACCEPT'
firewall.cfg04ad58=forwarding
firewall.cfg04ad58.src='lan'
firewall.cfg04ad58.dest='wan'
firewall.nm_r_a1b2c3d4=rule
firewall.nm_r_a1b2c3d4.name='nm:a1b2c3d4 Liberar HTTPS'
firewall.nm_r_a1b2c3d4.src='wan'
firewall.nm_r_a1b2c3d4.proto='tcp'
firewall.nm_r_a1b2c3d4.dest_port='443'
firewall.nm_r_a1b2c3d4.target='ACCEPT'
firewall.cfg05mark=rule
firewall.cfg05mark.name='Marcar QoS'
firewall.cfg05mark.target='MARK'
firewall.cfg06inc=include
firewall.cfg06inc.path='/etc/nftables.d/custom.nft'
firewall.nm_qb_in_v4=ipset
firewall.nm_qb_in_v4.name='nm_qb_in_v4'
firewall.nm_qb_in_v4.family='ipv4'
firewall.nm_qb_in_v4.match='src_ip'
firewall.nm_qb_in_v4.entry='203.0.113.5'
";

    let ubus_dump = r#"{"interface":[
        {"interface":"lan","l3_device":"br-lan"},
        {"interface":"wan","l3_device":"pppoe-wan","device":"eth0.2"},
        {"interface":"wg_nm","l3_device":"wg_nm"}
    ]}"#;

    let nft_fw4 = r#"{"nftables":[
        {"rule":{"table":"fw4","chain":"input_wan","comment":"!fw4: nm:a1b2c3d4 Liberar HTTPS","expr":[{"counter":{"packets":120,"bytes":9600}},{"accept":null}]}}
    ]}"#;

    let net_map = parse_network_interface_dump(ubus_dump);
    assert_eq!(net_map.get("lan").map(String::as_str), Some("br-lan"));
    assert_eq!(net_map.get("wan").map(String::as_str), Some("pppoe-wan"));

    let counters = parse_nft_fw4_counters(nft_fw4);
    assert_eq!(counters.len(), 1);
    assert_eq!(counters[0].rule_id, "a1b2c3d4");
    assert_eq!(counters[0].packets, 120);
    assert_eq!(counters[0].bytes, 9600);

    let mut auxiliary = BTreeMap::new();
    auxiliary.insert(
        AUX_FW4_BINARIES.to_owned(),
        "/sbin/fw4\n/usr/sbin/nft\n".to_owned(),
    );
    auxiliary.insert(AUX_NET_DUMP.to_owned(), ubus_dump.to_owned());
    auxiliary.insert(AUX_NFT_FW4.to_owned(), nft_fw4.to_owned());

    let observed = OpenwrtFw4Driver
        .parse_observed(&RawObservedSnapshot {
            captured_at: fixed_now(),
            driver: DriverKind::OpenwrtFw4,
            payload: uci_fixture.to_owned(),
            auxiliary,
            environment: TargetEnvironmentMeta::default(),
        })
        .expect("parse observed");

    assert!(observed.diagnostics.is_empty());
    assert_eq!(observed.rule_counters.len(), 1);
    assert_eq!(observed.exposed_wan_ports.len(), 1);
    assert_eq!(observed.exposed_wan_ports[0].port, 443);
    assert!(observed
        .unmanaged_detected
        .iter()
        .any(|u| u.manager == "netmonitor_vpn"));
    assert!(observed
        .unmanaged_detected
        .iter()
        .any(|u| u.manager == "openwrt_include"));

    // Importação preserva classificação fiel
    let report = OpenwrtFw4Driver
        .import_ruleset(
            &observed,
            &ImportOptions {
                include_unmanaged_rules: true,
                preserve_existing_zones: true,
                management_guard_cidrs: vec!["10.8.0.0/24".to_owned()],
            },
        )
        .expect("import");
    assert!(report.items.iter().any(|i| matches!(
        &i.fidelity,
        ImportFidelity::PreservedExternal { owner, .. } if owner == "netmonitor_vpn"
    )));
    assert!(report.items.iter().any(|i| matches!(
        &i.fidelity,
        ImportFidelity::UnsupportedRaw { reason, .. } if reason.contains("MARK")
    )));
    assert!(report.items.iter().any(|i| matches!(
        &i.fidelity,
        ImportFidelity::PreservedExternal { owner, .. } if owner == "openwrt_include"
    )));

    // Drift: mudar entrada dinâmica de `nm_qb_in_v4` ou zona externa `vpn_netmonitor` NÃO altera o stateHash!
    let doc1 = parse_uci_show(uci_fixture);
    let uci_with_new_qb = format!(
        "{uci_fixture}firewall.nm_qb_in_v4.entry='198.51.100.77'\nfirewall.vpn_netmonitor.forward='DROP'\n"
    );
    let doc2 = parse_uci_show(&uci_with_new_qb);
    assert_eq!(
        compute_managed_state_hash(&doc1, &Default::default()),
        compute_managed_state_hash(&doc2, &Default::default()),
        "quick_block dinâmico e seção externa não adotada não devem causar falso positivo de drift"
    );

    // Mas alterar uma seção `nm_*` gerenciada MUDA o stateHash!
    let uci_drifted = uci_fixture.replace("dest_port='443'", "dest_port='8443'");
    let doc3 = parse_uci_show(&uci_drifted);
    assert_ne!(
        compute_managed_state_hash(&doc1, &Default::default()),
        compute_managed_state_hash(&doc3, &Default::default()),
        "alteração em seção nm_* deve ser detectada como drift"
    );
}

#[test]
fn parse_detecta_fw3_e_uci_changes_pendentes() {
    let mut auxiliary = BTreeMap::new();
    auxiliary.insert(
        AUX_FW4_BINARIES.to_owned(),
        "/usr/sbin/iptables\n".to_owned(),
    );
    auxiliary.insert(
        AUX_UCI_CHANGES.to_owned(),
        "firewall.cfg02dc81.input='DROP'\n".to_owned(),
    );

    let obs = OpenwrtFw4Driver
        .parse_observed(&RawObservedSnapshot {
            captured_at: fixed_now(),
            driver: DriverKind::OpenwrtFw4,
            payload: String::new(),
            auxiliary,
            environment: TargetEnvironmentMeta::default(),
        })
        .unwrap();

    assert!(obs
        .diagnostics
        .iter()
        .any(|d| d.code == DriverDiagnosticCode::OpenwrtLegacyFw3
            && d.severity == DiagnosticSeverity::Blocker));
    assert!(obs.diagnostics.iter().any(|d| d.code
        == DriverDiagnosticCode::OpenwrtUncommittedUciChanges
        && d.severity == DiagnosticSeverity::Blocker));
}

// ── 4. Fluxos assíncronos de E/S com FakeSshExecutor ─────────────────────────

#[tokio::test]
async fn inspect_dry_run_apply_confirm_rollback_e_quick_block_via_fake_ssh() {
    // 1) inspect
    let inspect_stdout = "\
===RELEASE===
DISTRIB_ID='OpenWrt'
DISTRIB_RELEASE='24.10.0'
===FW4===
/sbin/fw4
/usr/sbin/nft
/bin/ubus
===UCI_CHANGES===
===UCI_FIREWALL===
firewall.cfg01=defaults
firewall.cfg01.input='REJECT'
===UCI_NETWORK===
===NET_DUMP===
{\"interface\":[{\"interface\":\"lan\",\"l3_device\":\"br-lan\"}]}
===NFT_FW4===
{\"nftables\":[]}
===PENDING_TX===
";
    let ssh = FakeSsh::with_responses(vec![SshExecOutput {
        stdout: inspect_stdout.to_owned(),
        stderr: String::new(),
        exit_code: Some(0),
    }]);
    let target = make_target(ssh.clone());
    let raw = OpenwrtFw4Driver.inspect(&target).await.expect("inspect");
    assert_eq!(raw.environment.os_version.as_deref(), Some("24.10.0"));
    assert_eq!(
        raw.environment.firewall_backend_version.as_deref(),
        Some("fw4")
    );

    // 2) dry_run sucesso com `fw4 print`
    let plan = OpenwrtFw4Driver
        .compile(&CanonicalRuleset::default(), &base_ctx())
        .unwrap();
    let ssh_dry = FakeSsh::with_responses(vec![SshExecOutput {
        stdout: "===FW4_CHECK===\n===FW4_PRINT===\ntable inet fw4 {}\n".to_owned(),
        stderr: String::new(),
        exit_code: Some(0),
    }]);
    let dry = OpenwrtFw4Driver
        .dry_run(&make_target(ssh_dry.clone()), &plan)
        .await
        .expect("dry_run");
    assert!(dry.ok);
    assert!(dry.native_validated);
    assert_eq!(dry.extra_artifacts.len(), 1);
    assert_eq!(
        dry.extra_artifacts[0].format,
        ArtifactFormat::NftablesCompiled
    );
    let dry_cmd = &ssh_dry.recorded_calls()[0];
    assert!(dry_cmd.contains("trap 'uci revert firewall >/dev/null 2>&1 || true' EXIT"));
    assert!(dry_cmd.contains("fw4 check"));

    // 3) dry_run bloqueado por uci changes pendentes
    let ssh_dirty = FakeSsh::with_responses(vec![SshExecOutput {
        stdout: String::new(),
        stderr: "NM_ERR:uncommitted_uci_changes\n".to_owned(),
        exit_code: Some(2),
    }]);
    let dry_dirty = OpenwrtFw4Driver
        .dry_run(&make_target(ssh_dirty), &plan)
        .await
        .unwrap();
    assert!(!dry_dirty.ok);
    assert!(dry_dirty
        .diagnostics
        .iter()
        .any(|d| d.code == DriverDiagnosticCode::OpenwrtUncommittedUciChanges));

    // 4) apply (CommitConfirm) + confirm + rollback
    let ssh_apply = FakeSsh::with_responses(vec![
        SshExecOutput {
            stdout: String::new(),
            stderr: String::new(),
            exit_code: Some(0),
        },
        SshExecOutput {
            stdout: String::new(),
            stderr: String::new(),
            exit_code: Some(0),
        },
        SshExecOutput {
            stdout: String::new(),
            stderr: String::new(),
            exit_code: Some(0),
        },
    ]);
    let target_apply = make_target(ssh_apply.clone());
    let receipt = OpenwrtFw4Driver
        .apply(
            &target_apply,
            &plan,
            ApplyMode::CommitConfirm { timeout_secs: 60 },
        )
        .await
        .expect("apply");
    assert!(receipt.auto_rollback_armed);
    assert_eq!(receipt.remaining_secs, Some(60));
    assert!(receipt.confirm_deadline.is_some());

    let confirm_res = OpenwrtFw4Driver
        .confirm(&target_apply, receipt.transaction_id)
        .await
        .expect("confirm");
    assert!(confirm_res.persisted_to_disk);

    let rb_res = OpenwrtFw4Driver
        .rollback(&target_apply, receipt.transaction_id)
        .await
        .expect("rollback");
    assert_eq!(rb_res.transaction_id, receipt.transaction_id);

    let calls = ssh_apply.recorded_calls();
    assert!(calls[0].contains("sleep 60"));
    assert!(calls[0].contains("firewall.bak"));
    assert!(calls[1].contains("rm -f /tmp/nm-fw-tx/"));
    assert!(calls[2].contains("fw4 reload"));

    // 5) quick_block ingress (RAM-only < 24h), egress (persistido >= 24h) e quick_unblock
    let ssh_qb = FakeSsh::with_responses(vec![]);
    let target_qb = make_target(ssh_qb.clone());

    let qb_in = OpenwrtFw4Driver
        .quick_block(
            &target_qb,
            &QuickBlockEntry {
                block_id: 1,
                cidr: "203.0.113.50".to_owned(),
                family: IpFamily::Ipv4,
                direction: QuickBlockDirection::Ingress,
                timeout_secs: Some(3600),
                reason: Some("port scan".to_owned()),
            },
        )
        .await
        .expect("quick_block ingress");
    assert!(qb_in.native_timeout);

    let qb_out = OpenwrtFw4Driver
        .quick_block(
            &target_qb,
            &QuickBlockEntry {
                block_id: 2,
                cidr: "2001:db8:bad::/48".to_owned(),
                family: IpFamily::Ipv6,
                direction: QuickBlockDirection::Egress,
                timeout_secs: None,
                reason: Some("c2 beacon".to_owned()),
            },
        )
        .await
        .expect("quick_block egress");
    assert!(!qb_out.native_timeout);

    OpenwrtFw4Driver
        .quick_unblock(
            &target_qb,
            &QuickBlockRef {
                block_id: 2,
                cidr: "2001:db8:bad::/48".to_owned(),
                family: IpFamily::Ipv6,
                direction: QuickBlockDirection::Egress,
            },
        )
        .await
        .expect("quick_unblock");

    let qb_calls = ssh_qb.recorded_calls();
    assert!(qb_calls[0]
        .contains("nft add element inet fw4 nm_qb_in_v4 '{ 203.0.113.50 timeout 3600s }'"));
    assert!(
        !qb_calls[0].contains("fw-qb-in-v4.txt"),
        "TTL < 24h não grava flash"
    );
    assert!(qb_calls[1].contains("nft add element inet fw4 nm_qb_out_v6 '{ 2001:db8:bad::/48 }'"));
    assert!(
        !qb_calls[1].contains("timeout 0s"),
        "bloqueio permanente não deve emitir timeout 0s"
    );
    assert!(
        qb_calls[1].contains("/etc/netmonitor/fw-qb-out-v6.txt"),
        "bloqueio permanente persiste em loadfile"
    );
    assert!(
        qb_calls[2].contains("nft delete element inet fw4 nm_qb_out_v6 '{ 2001:db8:bad::/48 }'")
    );

    // Injeção de shell no CIDR é recusada antes de tocar no SSH!
    let bad = OpenwrtFw4Driver
        .quick_block(
            &target_qb,
            &QuickBlockEntry {
                block_id: 3,
                cidr: "1.2.3.4; rm -rf /".to_owned(),
                family: IpFamily::Ipv4,
                direction: QuickBlockDirection::Ingress,
                timeout_secs: Some(60),
                reason: None,
            },
        )
        .await;
    assert!(bad.is_err());
}

#[test]
fn quick_block_ipsets_declaram_timeout_e_guard_egress_precede_qblock_out() {
    let ruleset = CanonicalRuleset {
        management_guard: ManagementGuard {
            enabled: true,
            preserve_ssh_ports: vec![22],
            preserve_management_cidrs: vec!["10.8.0.1/32".to_owned()],
            preserve_agent_egress: false,
            preserve_established: true,
        },
        ..CanonicalRuleset::default()
    };

    let plan = OpenwrtFw4Driver
        .compile(&ruleset, &base_ctx())
        .expect("compilação guard egress");
    let uci = main_uci_artifact(&plan);

    for set in ["nm_qb_in_v4", "nm_qb_out_v4", "nm_qb_in_v6", "nm_qb_out_v6"] {
        assert!(
            uci.contains(&format!("set firewall.{set}.timeout='0'")),
            "ipset {set} precisa declarar option timeout '0' para habilitar flags timeout sem expirar entradas permanentes"
        );
    }

    let pos_mgmt_out = uci
        .find("set firewall.nm_g_mgmt_out=rule")
        .expect("nm_g_mgmt_out deve ser emitida quando guard.enabled && !cidrs.is_empty()");
    let pos_qb_out_v4 = uci
        .find("set firewall.nm_r_qblock_out_v4=rule")
        .expect("nm_r_qblock_out_v4 deve existir");
    assert!(
        pos_mgmt_out < pos_qb_out_v4,
        "nm_g_mgmt_out deve preceder nm_r_qblock_out_v4"
    );
    assert!(uci.contains("set firewall.nm_g_mgmt_out.src='*'"));
    assert!(uci.contains("set firewall.nm_g_mgmt_out.dest='wan'"));
    assert!(uci.contains("add_list firewall.nm_g_mgmt_out.dest_ip='10.8.0.1/32'"));
    assert!(uci.contains("set firewall.nm_g_mgmt_out.target='ACCEPT'"));
    assert!(plan.management_guard_summary.agent_egress_preserved);

    // Sem CIDRs de gerência, não emite nm_g_mgmt_out
    let ruleset_no_cidrs = CanonicalRuleset::default();
    let plan_no_cidrs = OpenwrtFw4Driver
        .compile(&ruleset_no_cidrs, &base_ctx())
        .expect("compilação sem cidrs");
    assert!(!main_uci_artifact(&plan_no_cidrs).contains("nm_g_mgmt_out"));
    assert!(
        !plan_no_cidrs
            .management_guard_summary
            .agent_egress_preserved
    );
}

#[tokio::test]
async fn dry_run_distingue_erro_de_fw4_check_de_fw4_ausente() {
    let plan = OpenwrtFw4Driver
        .compile(&CanonicalRuleset::default(), &base_ctx())
        .unwrap();

    // Erro de sintaxe/configuração em OpenWrt 22.03+ válido (exit 1, sem "not found")
    let ssh_syntax_err = FakeSsh::with_responses(vec![SshExecOutput {
        stdout: "===FW4_CHECK===\n".to_owned(),
        stderr: "Section @rule[3] specifies invalid port\n".to_owned(),
        exit_code: Some(1),
    }]);
    let dry_err = OpenwrtFw4Driver
        .dry_run(&make_target(ssh_syntax_err), &plan)
        .await
        .unwrap();
    assert!(!dry_err.ok);
    assert!(dry_err.native_validated);
    assert!(dry_err
        .raw_output
        .as_deref()
        .unwrap_or_default()
        .contains("invalid port"));
    assert!(
        !dry_err
            .diagnostics
            .iter()
            .any(|d| d.code == DriverDiagnosticCode::OpenwrtLegacyFw3),
        "erro comum do fw4 check não deve falsificar OpenwrtLegacyFw3"
    );

    // Binário fw4 ausente (exit 127) -> emite OpenwrtLegacyFw3
    let ssh_missing = FakeSsh::with_responses(vec![SshExecOutput {
        stdout: "===FW4_CHECK===\n".to_owned(),
        stderr: "ash: fw4: not found\n".to_owned(),
        exit_code: Some(127),
    }]);
    let dry_missing = OpenwrtFw4Driver
        .dry_run(&make_target(ssh_missing), &plan)
        .await
        .unwrap();
    assert!(!dry_missing.ok);
    assert!(!dry_missing.native_validated);
    assert!(dry_missing
        .diagnostics
        .iter()
        .any(|d| d.code == DriverDiagnosticCode::OpenwrtLegacyFw3));
}

#[test]
fn validacao_heredoc_e_caminhos_loadfile_bloqueia_injecao() {
    // uci_batch sem newline final ganha newline antes do marcador
    let cmd = build_dry_run_command("set firewall.nm_defaults=defaults").expect("batch valido");
    assert!(cmd.contains("set firewall.nm_defaults=defaults\n__NM_UCI_EOF__\n"));

    // uci_batch contendo o marcador de heredoc é rejeitado
    assert!(build_dry_run_command("set firewall.a=b\n__NM_UCI_EOF__\nrm -rf /").is_err());

    let tx_id = Uuid::nil();
    // loadfile fora de /etc/netmonitor/sets/
    assert!(build_apply_command(
        tx_id,
        "set firewall.a=b\n",
        &[("/etc/passwd".to_owned(), "1.2.3.4\n".to_owned())],
        Some(60),
    )
    .is_err());
    // path traversal `..`
    assert!(build_apply_command(
        tx_id,
        "set firewall.a=b\n",
        &[(
            "/etc/netmonitor/sets/../evil.txt".to_owned(),
            "1.2.3.4\n".to_owned()
        )],
        Some(60),
    )
    .is_err());
    // aspas ou newline no caminho
    assert!(build_apply_command(
        tx_id,
        "set firewall.a=b\n",
        &[(
            "/etc/netmonitor/sets/bad'name.txt".to_owned(),
            "1.2.3.4\n".to_owned()
        )],
        Some(60),
    )
    .is_err());
    // marcador __NM_LF_EOF__ no conteúdo
    assert!(build_apply_command(
        tx_id,
        "set firewall.a=b\n",
        &[(
            "/etc/netmonitor/sets/nm_s_ok_v4.txt".to_owned(),
            "1.2.3.4\n__NM_LF_EOF__\nrm -rf /\n".to_owned()
        )],
        Some(60),
    )
    .is_err());
    // loadfile legítimo sem newline final é aceito e normalizado
    let ok_cmd = build_apply_command(
        tx_id,
        "set firewall.a=b",
        &[(
            "/etc/netmonitor/sets/nm_s_ok_v4.txt".to_owned(),
            "1.2.3.4".to_owned(),
        )],
        Some(60),
    )
    .expect("loadfile valido");
    assert!(ok_cmd.contains("1.2.3.4\n__NM_LF_EOF__\n"));
    assert!(ok_cmd.contains("set firewall.a=b\n__NM_UCI_EOF__\n"));
}

#[test]
fn zona_wan_customizada_e_management_endpoints_com_porta_sao_normalizados() {
    let mut ctx = base_ctx();
    ctx.target_meta.management_endpoints = vec![
        "10.8.0.1:3333".to_owned(),
        "[2001:db8::1]:8443".to_owned(),
        "https://192.168.10.2:443/api".to_owned(),
    ];
    let ruleset = CanonicalRuleset {
        zones: vec![FirewallZone {
            id: "fibra".to_owned(),
            name: "Internet Fibra".to_owned(),
            interfaces: Vec::new(),
            logical_networks: vec!["wan_fibra".to_owned()],
            subnets: Vec::new(),
            input: PolicyAction::Drop,
            output: PolicyAction::Accept,
            forward: PolicyAction::Drop,
            masquerade: true,
            mss_clamping: true,
            role: ZoneRole::Wan,
        }],
        ..CanonicalRuleset::default()
    };

    let plan = OpenwrtFw4Driver.compile(&ruleset, &ctx).expect("compile");
    let uci = main_uci_artifact(&plan);
    assert!(!uci.contains(":3333"));
    assert!(!uci.contains(":8443"));
    assert!(uci.contains("add_list firewall.nm_g_ssh.src_ip='10.8.0.1'"));
    assert!(uci.contains("add_list firewall.nm_g_ssh.src_ip='2001:db8::1'"));
    assert!(uci.contains("add_list firewall.nm_g_ssh.src_ip='192.168.10.2'"));
    assert!(uci.contains("set firewall.nm_g_mgmt_out.dest='fibra'"));
    assert!(uci.contains("set firewall.nm_r_qblock_in_v4.src='fibra'"));
    assert!(uci.contains("set firewall.nm_r_qblock_out_v4.dest='fibra'"));
}

#[tokio::test]
async fn apply_remote_rejeita_drift_via_base_state_hash_com_conflict() {
    let raw_before = "\
firewall.nm_r_a1b2c3d4=rule
firewall.nm_r_a1b2c3d4.name='nm:a1b2c3d4 HTTPS'
firewall.nm_r_a1b2c3d4.dest_port='443'
firewall.nm_r_a1b2c3d4.target='ACCEPT'
";
    let obs = OpenwrtFw4Driver
        .parse_observed(&RawObservedSnapshot {
            captured_at: fixed_now(),
            driver: DriverKind::OpenwrtFw4,
            payload: raw_before.to_owned(),
            auxiliary: BTreeMap::new(),
            environment: TargetEnvironmentMeta::default(),
        })
        .expect("parse observed");

    let mut ctx = base_ctx();
    ctx.observed = Some(obs);
    let plan = OpenwrtFw4Driver
        .compile(&CanonicalRuleset::default(), &ctx)
        .expect("compile");
    assert!(!plan.base_state_hash.is_empty());

    // Simula alteração comitada no roteador via LuCI/SSH entre `plan` e `apply`
    let drifted_uci = raw_before.replace("dest_port='443'", "dest_port='8443'");
    let ssh_drifted = FakeSsh::with_responses(vec![SshExecOutput {
        stdout: format!(
            "===UCI_CHANGES===\n===FILE_HASH===\n{}\n===UCI_FIREWALL===\n{drifted_uci}",
            "a".repeat(64)
        ),
        stderr: String::new(),
        exit_code: Some(0),
    }]);
    let err = OpenwrtFw4Driver
        .apply(
            &make_target(ssh_drifted.clone()),
            &plan,
            ApplyMode::CommitConfirm { timeout_secs: 60 },
        )
        .await
        .expect_err("drift antes do apply deve retornar Conflict");
    assert!(
        err.to_string().contains("Drift detectado"),
        "esperava erro de drift, obtido: {err}"
    );
    assert_eq!(
        ssh_drifted.recorded_calls().len(),
        1,
        "não deve executar comando de escrita quando preflight detecta drift"
    );

    // Quando o estado vivo bate com `base_state_hash`, o apply prossegue com guarda de sha256
    let file_sha = "b".repeat(64);
    let ssh_ok = FakeSsh::with_responses(vec![
        SshExecOutput {
            stdout: format!(
                "===UCI_CHANGES===\n===FILE_HASH===\n{file_sha}\n===UCI_FIREWALL===\n{raw_before}"
            ),
            stderr: String::new(),
            exit_code: Some(0),
        },
        SshExecOutput {
            stdout: String::new(),
            stderr: String::new(),
            exit_code: Some(0),
        },
    ]);
    OpenwrtFw4Driver
        .apply(
            &make_target(ssh_ok.clone()),
            &plan,
            ApplyMode::CommitConfirm { timeout_secs: 60 },
        )
        .await
        .expect("apply com base_state_hash compatível deve suceder");
    let calls = ssh_ok.recorded_calls();
    assert_eq!(calls.len(), 2);
    assert!(calls[1].contains(&file_sha));
    assert!(calls[1].contains("NM_ERR:state_hash_mismatch"));
}
