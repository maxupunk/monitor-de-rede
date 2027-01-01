//! Suíte de testes do driver MikroTik RouterOS (`MikrotikRouterOsDriver`).
//!
//! Cobre:
//! - Snapshots `insta` de todos os cenários especificados em `docs/firewall/drivers.md` §11.1;
//! - Invariante de segurança: zero `place-before=0/1/2` numérico, log rate-limited separado do drop,
//!   `start-time=now` no scheduler de 2 pulsos e fallback `/file` + `/import`;
//! - Importação pura de fixtures reais (RouterOS 7.15 defconf, FastTrack+VPN+IPv6, 6.49 legado);
//! - Drift (`stateHash` ignora `.id`, `bytes`, `packets`, `D`, `nm-quick-block*` e regras manuais);
//! - Escape e detecção textual de erro com `exit_code == 0`;
//! - Fluxo completo assíncrono via `FakeSshExecutor` (`inspect`, `dry_run`, `apply`, `confirm`,
//!   `rollback`, `quick_block` ingress/egress IPv4/IPv6 e `quick_unblock`).

use std::{
    collections::{BTreeMap, VecDeque},
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    sync::{Arc, Mutex},
};

use async_trait::async_trait;
use chrono::{TimeZone, Utc};
use netmonitor_core::shared::errors::{AppError, AppResult};
use uuid::Uuid;

use crate::{
    driver::{
        ApplyMode, CompileContext, DiagnosticSeverity, DriverDiagnosticCode, FirewallDriver,
        ImportFidelity, ImportOptions, QuickBlockEntry, QuickBlockRef, RawObservedSnapshot,
        ResolvedCountryPrefixes, SshExecOutput, SshExecutor, TargetEnvironmentMeta, TargetHandle,
    },
    model::{
        AddressEntry, AddressGroup, AddressMatch, AddressMatchKind, CanonicalRuleset,
        CoexistenceMode, DefaultPolicies, DriverKind, FirewallRule, FirewallZone, IpFamily,
        LogOptions, ManagementGuard, NatKind, NatRule, PolicyAction, PortSpec, Protocol,
        QuickBlockDirection, RateLimit, RejectWith, RuleAction, RuleDirection, RuleOrigin,
        RuleSchedule, ServiceEntry, ServiceGroup, ServiceMatch, ServiceMatchKind, TargetKind,
        TimeUnit, Weekday, ZoneForwarding, ZoneRole,
    },
};

use super::{
    helpers::{
        detect_routeros_error, escape_routeros, parse_routeros_version,
        split_routeros_terse_tokens as split_terse_tokens,
    },
    parser::{compute_drift_diff, compute_managed_state_hash, parse_raw_sections},
    rollback::{
        build_apply_envelope, build_confirm_command, build_manual_rollback_command,
        build_quick_block_command, build_quick_unblock_command, build_rollback_plan,
        MAX_SYSTEM_SCRIPT_BYTES,
    },
    MikrotikRouterOsDriver,
};

fn fixed_now() -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 30, 12, 0, 0)
        .single()
        .expect("timestamp fixo")
}

fn uuid_n(n: u128) -> Uuid {
    Uuid::from_u128(0x1111_0000_0000_4000_8000_0000_0000_0000 + n)
}

fn base_ctx(ipv6: bool) -> CompileContext {
    CompileContext {
        now: fixed_now(),
        target_meta: TargetEnvironmentMeta {
            target_id: 42,
            target_name: "rb5009-borda".to_owned(),
            os_version: Some("RouterOS 7.15.2 (stable)".to_owned()),
            firewall_backend_version: Some("7.15.2 (stable)".to_owned()),
            interfaces: vec![
                "ether1".to_owned(),
                "bridge".to_owned(),
                "wg-netmonitor".to_owned(),
            ],
            management_endpoints: vec!["10.8.0.1/32".to_owned()],
            wireguard_interfaces: vec!["wg-netmonitor".to_owned()],
            ipv6_enabled: ipv6,
            routeros_major: Some(7),
            routeros_minor: Some(15),
            ..TargetEnvironmentMeta::default()
        },
        observed: None,
        previous_rendered: None,
        coexistence_mode: CoexistenceMode::CoexistIsolatedTable,
        resolved_geoip: BTreeMap::new(),
    }
}

fn sample_minimal_ruleset() -> CanonicalRuleset {
    CanonicalRuleset {
        defaults: DefaultPolicies {
            input: PolicyAction::Drop,
            output: PolicyAction::Accept,
            forward: PolicyAction::Drop,
            syn_flood_protection: true,
            drop_invalid: true,
            allow_established_related: true,
            allow_loopback: true,
            ipv6_enabled: false,
        },
        zones: vec![FirewallZone {
            id: "wan".to_owned(),
            name: "WAN".to_owned(),
            interfaces: vec!["ether1".to_owned()],
            logical_networks: Vec::new(),
            subnets: Vec::new(),
            input: PolicyAction::Drop,
            output: PolicyAction::Accept,
            forward: PolicyAction::Drop,
            masquerade: true,
            mss_clamping: false,
            role: ZoneRole::Wan,
        }],
        management_guard: ManagementGuard {
            enabled: true,
            preserve_ssh_ports: vec![22],
            preserve_management_cidrs: vec!["10.8.0.0/24".to_owned(), "192.168.88.0/24".to_owned()],
            preserve_agent_egress: false,
            preserve_established: true,
        },
        ..CanonicalRuleset::default()
    }
}

// ── 1. Snapshots insta ───────────────────────────────────────────────────────

#[test]
fn snapshot_minimal_default_policy() {
    let driver = MikrotikRouterOsDriver;
    let plan = driver
        .compile(&sample_minimal_ruleset(), &base_ctx(false))
        .expect("compilação mínima");
    assert!(!plan.has_blockers());
    let script = &plan.rendered_artifacts[0].content;

    // Invariante crítica: nunca place-before numérico e SYN flood usa jump/return+drop (nunca accept direto)!
    assert!(!script.contains("place-before=0"));
    assert!(!script.contains("place-before=1"));
    assert!(!script.contains("place-before=2"));
    assert!(script.contains("jump-target=\"nm-syn-flood\""));
    assert!(script.contains("chain=nm-syn-flood limit=25/1s,50:packet action=return"));
    assert!(script.contains("chain=nm-syn-flood action=drop"));
    assert!(!script.contains("syn_flood_allow"));
    assert!(script.contains("nm-quick-block"));
    assert!(script.contains("nm-quick-block-egress"));
    assert!(script.contains("in-interface=\"wg-netmonitor\""));
    assert!(script.contains("dst-address-list=\"nm-mgmt-guard\""));
    assert!(!script.contains("destination=0"));
    assert!(script.contains("destination=$top"));

    insta::assert_snapshot!("minimal_default_policy", script);
}

#[test]
fn snapshot_multi_zone_nat_hairpin() {
    let driver = MikrotikRouterOsDriver;
    let mut ruleset = sample_minimal_ruleset();
    ruleset.zones[0].mss_clamping = true;
    ruleset.zones.push(FirewallZone {
        id: "lan".to_owned(),
        name: "LAN".to_owned(),
        interfaces: vec!["bridge".to_owned()],
        logical_networks: Vec::new(),
        subnets: vec!["192.168.88.0/24".to_owned()],
        input: PolicyAction::Accept,
        output: PolicyAction::Accept,
        forward: PolicyAction::Accept,
        masquerade: false,
        mss_clamping: false,
        role: ZoneRole::Lan,
    });
    ruleset.zone_forwardings.push(ZoneForwarding {
        id: "lan-wan".to_owned(),
        src_zone: "lan".to_owned(),
        dest_zone: "wan".to_owned(),
        enabled: true,
        family: IpFamily::Ipv4,
    });
    ruleset.nat_rules.push(NatRule {
        id: uuid_n(10),
        name: "HTTPS Interno".to_owned(),
        enabled: true,
        priority: 10,
        nat: NatKind::PortForward {
            src_zone: "wan".to_owned(),
            proto: Protocol::Tcp,
            external_port: PortSpec::Single { port: 8443 },
            internal_ip: IpAddr::V4(Ipv4Addr::new(192, 168, 88, 50)),
            internal_port: Some(PortSpec::Single { port: 443 }),
            dest_zone: Some("lan".to_owned()),
            src_dip: None,
            reflection: true,
            allowed_src: AddressMatch::default(),
        },
        log: true,
        counter_enabled: true,
    });
    ruleset.nat_rules.push(NatRule {
        id: uuid_n(11),
        name: "SNAT Dedicado".to_owned(),
        enabled: true,
        priority: 20,
        nat: NatKind::Snat {
            out_zone: "wan".to_owned(),
            src: AddressMatch::default(),
            to_ip: IpAddr::V4(Ipv4Addr::new(203, 0, 113, 10)),
        },
        log: false,
        counter_enabled: true,
    });

    let plan = driver
        .compile(&ruleset, &base_ctx(false))
        .expect("compilação multi-zona");
    assert!(!plan.has_blockers());
    assert!(plan
        .warnings
        .iter()
        .any(|w| w.code == DriverDiagnosticCode::NatReflectionEmulated));

    let script = &plan.rendered_artifacts[0].content;
    let fwd_nat_pos = script.find("fwd_nat:").expect("fwd_nat presente");
    let zone_drop_pos = script
        .find("zone:wan:forward_policy")
        .expect("zone:wan:forward_policy presente");
    let default_drop_pos = script
        .find("default:forward")
        .expect("default:forward presente");
    assert!(
        fwd_nat_pos < zone_drop_pos && fwd_nat_pos < default_drop_pos,
        "fwd_nat deve vir antes dos drops terminais de zona/default"
    );

    insta::assert_snapshot!("multi_zone_nat_hairpin", script);
}

#[test]
fn snapshot_mixed_v4_v6_and_service_expansion() {
    let driver = MikrotikRouterOsDriver;
    let mut ruleset = sample_minimal_ruleset();
    ruleset.defaults.ipv6_enabled = true;
    ruleset.address_groups.push(AddressGroup {
        id: "escritorio".to_owned(),
        name: "Escritório".to_owned(),
        description: None,
        entries: vec![
            AddressEntry::Cidr {
                cidr: "10.20.0.0/24".to_owned(),
            },
            AddressEntry::Ip {
                ip: IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 10)),
            },
            AddressEntry::Fqdn {
                hostname: "vpn.empresa.example".to_owned(),
            },
        ],
        is_dynamic_blocklist: false,
    });
    ruleset.service_groups.push(ServiceGroup {
        id: "dns-web".to_owned(),
        name: "DNS + Web".to_owned(),
        description: None,
        entries: vec![
            ServiceEntry {
                protocol: Protocol::TcpUdp,
                ports: vec![PortSpec::Single { port: 53 }],
                icmp_types: Vec::new(),
            },
            ServiceEntry {
                protocol: Protocol::Tcp,
                ports: vec![
                    PortSpec::Single { port: 80 },
                    PortSpec::Range {
                        start: 8000,
                        end: 8080,
                    },
                ],
                icmp_types: Vec::new(),
            },
        ],
    });
    ruleset.rules.push(FirewallRule {
        id: uuid_n(20),
        name: "Permitir Escritorio DNS/Web".to_owned(),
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
                group_id: "dns-web".to_owned(),
            },
            negate: false,
        },
        action: RuleAction::Accept,
        rate_limit: Some(RateLimit {
            count: 50,
            per: TimeUnit::Second,
            burst: Some(100),
        }),
        log: LogOptions::default(),
        schedule: None,
        expires_at: None,
        origin: RuleOrigin::Manual,
        counter_enabled: true,
    });

    let plan = driver
        .compile(&ruleset, &base_ctx(true))
        .expect("compilação v4+v6");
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
        &plan.rendered_artifacts[0].content
    );
}

#[test]
fn snapshot_logging_rate_limit_and_schedule() {
    let driver = MikrotikRouterOsDriver;
    let mut ruleset = sample_minimal_ruleset();
    ruleset.rules.push(FirewallRule {
        id: uuid_n(30),
        name: "Bloquear Telnet noturno".to_owned(),
        description: None,
        enabled: true,
        priority: 5,
        direction: RuleDirection::Input,
        family: IpFamily::Ipv4,
        src_zone: Some("wan".to_owned()),
        dest_zone: None,
        src: AddressMatch::default(),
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
            utc: true,
        }),
        expires_at: None,
        origin: RuleOrigin::Manual,
        counter_enabled: true,
    });
    ruleset.rules.push(FirewallRule {
        id: uuid_n(31),
        name: "Rejeitar SMTP".to_owned(),
        description: None,
        enabled: true,
        priority: 15,
        direction: RuleDirection::Forward,
        family: IpFamily::Ipv4,
        src_zone: Some("wan".to_owned()),
        dest_zone: None,
        src: AddressMatch::default(),
        dest: AddressMatch::default(),
        service: ServiceMatch {
            match_kind: ServiceMatchKind::Inline {
                entries: vec![ServiceEntry {
                    protocol: Protocol::Tcp,
                    ports: vec![PortSpec::Single { port: 25 }],
                    icmp_types: Vec::new(),
                }],
            },
            negate: false,
        },
        action: RuleAction::Reject {
            with: Some(RejectWith::TcpReset),
        },
        rate_limit: None,
        log: LogOptions::default(),
        schedule: None,
        expires_at: None,
        origin: RuleOrigin::Manual,
        counter_enabled: true,
    });

    let plan = driver
        .compile(&ruleset, &base_ctx(false))
        .expect("compilação log+schedule");
    let script = &plan.rendered_artifacts[0].content;
    // Split de janela meia-noite e aviso de fuso horário
    assert!(script.contains("22:00:00-23:59:59,mon,tue,wed,thu,fri"));
    assert!(script.contains("00:00:00-06:00:00,mon,tue,wed,thu,fri"));
    assert!(plan
        .warnings
        .iter()
        .any(|w| w.code == DriverDiagnosticCode::UnsupportedScheduleTimezone));
    // Garante que action=drop NUNCA tem limit= na mesma linha!
    for line in script.lines() {
        if line.contains("action=drop") {
            assert!(
                !line.contains("limit="),
                "regra drop nunca pode ter limit= na mesma linha: {line}"
            );
        }
    }

    insta::assert_snapshot!("logging_rate_limit_and_schedule", script);
}

#[test]
fn snapshot_coexistence_fasttrack_and_expired_omitted() {
    let driver = MikrotikRouterOsDriver;
    let raw = RawObservedSnapshot {
        captured_at: fixed_now(),
        driver: DriverKind::MikrotikRouterOs,
        payload: FIXTURE_ROUTEROS_715_FASTTRACK_VPN_IPV6.to_owned(),
        auxiliary: BTreeMap::new(),
        environment: TargetEnvironmentMeta::default(),
    };
    let observed = driver.parse_observed(&raw).expect("parse observed");

    let mut ruleset = sample_minimal_ruleset();
    ruleset.rules.push(FirewallRule {
        id: uuid_n(40),
        name: "Acesso temporario vencido".to_owned(),
        description: None,
        enabled: true,
        priority: 1,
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
        expires_at: Some(fixed_now() - chrono::Duration::minutes(5)),
        origin: RuleOrigin::Manual,
        counter_enabled: true,
    });

    let mut ctx = base_ctx(false);
    ctx.target_meta.fasttrack_detected = true;
    ctx.observed = Some(observed);

    let plan = driver.compile(&ruleset, &ctx).expect("compilação");
    let script = &plan.rendered_artifacts[0].content;
    assert!(!script.contains(&uuid_n(40).to_string()));
    assert!(!script.contains("default:input")); // preservado pois há regras manuais!
    assert!(plan
        .warnings
        .iter()
        .any(|w| w.code == DriverDiagnosticCode::RouterosFasttrackDetected));
    assert!(plan
        .warnings
        .iter()
        .any(|w| w.code == DriverDiagnosticCode::MikrotikUnmanagedRulesPresent));
    assert!(plan
        .warnings
        .iter()
        .any(|w| w.code == DriverDiagnosticCode::RuleExpiredOmitted));

    insta::assert_snapshot!("coexistence_fasttrack_and_expired_omitted", script);
}

#[test]
fn snapshot_watchdog_scheduler_script_and_file_fallback() {
    let tx_id = uuid_n(99);
    let small_plan = build_rollback_plan(
        tx_id,
        60,
        "/ip firewall filter remove [find comment~\"^nm:\"]\n/ip firewall raw remove [find comment~\"^nm:\"]"
            .to_owned(),
    );
    assert!(!small_plan.uses_file_fallback);
    assert!(!small_plan.arm_command.contains("start-time=now"));
    assert!(small_plan
        .arm_command
        .contains("start-time=[/system clock get time]"));
    assert!(small_plan.arm_command.contains("interval=1m"));
    assert!(small_plan.arm_command.contains(":armed"));
    // Garante que quebras de linha são preservadas como `\n` literais dentro de `source="..."`.
    assert!(small_plan
        .arm_command
        .contains("\\n/ip firewall raw remove"));
    insta::assert_snapshot!("watchdog_scheduler_script", small_plan.arm_command);

    let huge_script = "/ip firewall filter add chain=input action=drop comment=\"nm:x\"\n"
        .repeat((MAX_SYSTEM_SCRIPT_BYTES / 50) + 5);
    let large_plan = build_rollback_plan(tx_id, 90, huge_script);
    assert!(large_plan.uses_file_fallback);
    assert!(!large_plan.arm_command.contains("start-time=now"));
    assert!(large_plan.arm_command.len() <= 4_000);
    assert!(large_plan.arm_commands.len() >= 3);
    assert!(large_plan
        .arm_commands
        .iter()
        .any(|c| c.contains("/file add name=")));
    assert!(large_plan.arm_command.contains("/import file-name="));
    assert!(large_plan.arm_command.contains("interval=1m30s"));

    let envelope = build_apply_envelope(
        tx_id,
        "/ip firewall raw add comment=\"nm-next:00000000:a\"",
        true,
    );
    assert!(envelope.contains(":do {"));
    assert!(envelope.contains("on-error={"));
    assert!(envelope.contains("/import file-name=\"nm-fw-rb-11110000.rsc\""));
    assert!(!envelope.contains("nm-next:00000000:"));
}

// ── 2. Importação com fixtures reais ─────────────────────────────────────────

const FIXTURE_ROUTEROS_715_DEFCONF: &str = "\
===VERSION===
7.15.2 (stable)
===IPV6_SETTINGS===
                  disable-ipv6: no
===IFACES===
 0 R name=ether1 type=ether
 1 R name=bridge type=bridge
===IFACE_LISTS===
 0   name=WAN comment=defconf
 1   name=LAN comment=defconf
===IFACE_MEMBERS===
 0   list=WAN interface=ether1 comment=defconf
 1   list=LAN interface=bridge comment=defconf
===IP_FILTER===
 0   chain=input action=accept connection-state=established,related,untracked bytes=12000 packets=80 comment=\"defconf: accept established,related,untracked\"
 1   chain=input action=drop connection-state=invalid bytes=400 packets=5 comment=\"defconf: drop invalid\"
 2   chain=input action=accept protocol=tcp dst-port=443 in-interface-list=WAN bytes=8000 packets=40 comment=\"HTTPS Publico\"
 3   chain=forward action=fasttrack-connection connection-state=established,related bytes=999999 packets=5000 comment=\"defconf: fasttrack\"
 4   chain=input action=drop in-interface-list=!LAN bytes=12345 packets=210 comment=\"defconf: drop all not coming from LAN\"
===IP_NAT===
 0   chain=srcnat action=masquerade out-interface-list=WAN bytes=50000 packets=300 comment=\"defconf: masquerade\"
 1   chain=dstnat action=dst-nat protocol=tcp dst-port=8080 in-interface-list=WAN to-addresses=192.168.88.20 to-ports=80 bytes=1000 packets=10 comment=\"Web interno\"
===IP_RAW===
===IP_MANGLE===
 0   chain=prerouting action=mark-routing new-routing-mark=isp2 passthrough=yes comment=\"PBR Link 2\"
===IP_ADDRLIST===
 0 D list=ssh-blacklist address=198.51.100.77 timeout=2h
===IPV6_FILTER===
===IPV6_NAT===
===IPV6_RAW===
===IPV6_MANGLE===
===IPV6_ADDRLIST===
===SCHEDULERS===
";

const FIXTURE_ROUTEROS_715_FASTTRACK_VPN_IPV6: &str = "\
===VERSION===
7.15.2 (stable)
===IPV6_SETTINGS===
                  disable-ipv6: no
===IFACES===
 0 R name=ether1 type=ether
 1 R name=wg-netmonitor type=wg
===IFACE_LISTS===
 0   name=nm-z-wan comment=\"nm:zone:wan\"
===IFACE_MEMBERS===
 0   list=nm-z-wan interface=ether1 comment=\"nm:zone:wan\"
===IP_FILTER===
 0   chain=input action=accept in-interface=wg-netmonitor bytes=4200 packets=35 comment=\"nm:guard:vpn:wg-netmonitor\"
 1   chain=input action=accept protocol=tcp dst-port=443 in-interface-list=nm-z-wan bytes=88000 packets=410 comment=\"nm:11110000-0000-4000-8000-000000000001\"
 2   chain=forward action=fasttrack-connection connection-state=established,related bytes=500000 packets=900 comment=\"defconf: fasttrack\"
===IP_NAT===
===IP_RAW===
===IP_MANGLE===
===IP_ADDRLIST===
 0   list=nm-mgmt-guard address=10.8.0.0/24 comment=\"nm:guard:cidr\"
 1 D list=nm-quick-block address=203.0.113.99 timeout=55m comment=\"nm:qb:7\"
===IPV6_FILTER===
===IPV6_NAT===
===IPV6_RAW===
===IPV6_MANGLE===
===IPV6_ADDRLIST===
===SCHEDULERS===
";

const FIXTURE_ROUTEROS_649_LEGACY: &str = "\
===VERSION===
6.49.10 (long-term)
===IPV6_SETTINGS===
disabled
===IFACES===
 0 R name=ether1 type=ether
===IFACE_LISTS===
===IFACE_MEMBERS===
===IP_FILTER===
===IP_NAT===
===IP_RAW===
===IP_MANGLE===
===IP_ADDRLIST===
===IPV6_FILTER===
===IPV6_NAT===
===IPV6_RAW===
===IPV6_MANGLE===
===IPV6_ADDRLIST===
===SCHEDULERS===
";

#[test]
fn import_routeros_715_defconf_classifica_exatas_unsupported_e_externas() {
    let driver = MikrotikRouterOsDriver;
    let raw = RawObservedSnapshot {
        captured_at: fixed_now(),
        driver: DriverKind::MikrotikRouterOs,
        payload: FIXTURE_ROUTEROS_715_DEFCONF.to_owned(),
        auxiliary: BTreeMap::new(),
        environment: TargetEnvironmentMeta::default(),
    };
    let observed = driver.parse_observed(&raw).expect("parse defconf");

    // Detectou FastTrack, regras manuais e portas WAN expostas (443 filter + 8080 dst-nat).
    assert!(observed
        .diagnostics
        .iter()
        .any(|d| d.code == DriverDiagnosticCode::RouterosFasttrackDetected));
    assert!(!observed.unmanaged_detected.is_empty());
    assert!(observed.exposed_wan_ports.iter().any(|p| p.port == 443));
    assert!(observed.exposed_wan_ports.iter().any(|p| p.port == 8080));

    let report = driver
        .import_ruleset(
            &observed,
            &ImportOptions {
                include_unmanaged_rules: true,
                preserve_existing_zones: true,
                management_guard_cidrs: vec!["10.8.0.0/24".to_owned()],
            },
        )
        .expect("import");

    // FastTrack e mangle PBR viram UnsupportedRaw (nunca perdidos silenciosamente!).
    let unsupported: Vec<_> = report
        .items
        .iter()
        .filter(|i| matches!(i.fidelity, ImportFidelity::UnsupportedRaw { .. }))
        .collect();
    assert!(
        unsupported.len() >= 2,
        "esperava FastTrack e mangle PBR em UnsupportedRaw"
    );

    // Lista dinâmica ssh-blacklist preservada como routeros_dynamic.
    assert!(report.items.iter().any(|i| matches!(
        &i.fidelity,
        ImportFidelity::PreservedExternal { owner, .. } if owner == "routeros_dynamic"
    )));

    // Regras traduzidas entraram no CanonicalRuleset com origin Imported + ManagementGuard preenchido.
    assert!(!report.canonical.rules.is_empty());
    assert_eq!(report.canonical.nat_rules.len(), 2);
    assert!(report
        .canonical
        .management_guard
        .preserve_management_cidrs
        .contains(&"10.8.0.0/24".to_owned()));
}

#[test]
fn parse_routeros_649_emite_avisos_de_legado_e_ipv6_desabilitado() {
    let driver = MikrotikRouterOsDriver;
    let raw = RawObservedSnapshot {
        captured_at: fixed_now(),
        driver: DriverKind::MikrotikRouterOs,
        payload: FIXTURE_ROUTEROS_649_LEGACY.to_owned(),
        auxiliary: BTreeMap::new(),
        environment: TargetEnvironmentMeta::default(),
    };
    let observed = driver.parse_observed(&raw).expect("parse v6");
    assert!(observed
        .diagnostics
        .iter()
        .any(|d| d.code == DriverDiagnosticCode::RouterosLegacyV6Limited));
    assert!(observed
        .diagnostics
        .iter()
        .any(|d| d.code == DriverDiagnosticCode::RouterosIpv6Disabled));
}

// ── 3. Drift e stateHash determinístico ──────────────────────────────────────

#[test]
fn state_hash_ignora_contadores_quick_blocks_e_regras_manuais_mas_detecta_drift_real() {
    let p1 = parse_raw_sections(FIXTURE_ROUTEROS_715_FASTTRACK_VPN_IPV6);
    let h1 = compute_managed_state_hash(&p1);

    // Altera contadores (bytes/packets), timeout do quick-block e adiciona regra manual Winbox.
    let modified_benign = FIXTURE_ROUTEROS_715_FASTTRACK_VPN_IPV6
        .replace("bytes=88000 packets=410", "bytes=9999999 packets=88888")
        .replace("timeout=55m", "timeout=12m")
        .replace(
            "===IP_NAT===",
            " 3   chain=input action=accept protocol=udp dst-port=500 comment=\"Manual IPSec\"\n===IP_NAT===",
        );
    let p2 = parse_raw_sections(&modified_benign);
    let h2 = compute_managed_state_hash(&p2);
    assert_eq!(
        h1, h2,
        "contadores, quick-block e regras manuais não podem causar falso drift"
    );

    // Altera uma regra gerenciada nm:* (porta 443 -> 8443) -> DEVE alterar o hash!
    let modified_drift =
        FIXTURE_ROUTEROS_715_FASTTRACK_VPN_IPV6.replace("dst-port=443", "dst-port=8443");
    let p3 = parse_raw_sections(&modified_drift);
    let h3 = compute_managed_state_hash(&p3);
    assert_ne!(h1, h3, "alteração em regra nm:* deve mudar stateHash");

    // Verifica contadores extraídos corretamente por UUID.
    let obs = MikrotikRouterOsDriver
        .parse_observed(&RawObservedSnapshot {
            captured_at: fixed_now(),
            driver: DriverKind::MikrotikRouterOs,
            payload: FIXTURE_ROUTEROS_715_FASTTRACK_VPN_IPV6.to_owned(),
            auxiliary: BTreeMap::new(),
            environment: TargetEnvironmentMeta::default(),
        })
        .expect("observed");
    let c = obs
        .rule_counters
        .iter()
        .find(|c| c.rule_id == "11110000-0000-4000-8000-000000000001")
        .expect("contador da regra UUID");
    assert_eq!(c.packets, 410);
    assert_eq!(c.bytes, 88000);

    // DriftDiff detecta diferença entre CanonicalRulesets.
    let diff = compute_drift_diff(&sample_minimal_ruleset(), &obs.canonical, &h1, &h3);
    assert!(diff.has_drift);
}

// ── 4. Segurança, escape, erros textuais e validações ────────────────────────

#[test]
fn seguranca_escape_erros_textuais_e_bloqueadores() {
    assert_eq!(
        escape_routeros("ok\"; /system reboot\n$var"),
        "ok\\\"; /system reboot\\$var"
    );
    assert_eq!(parse_routeros_version("7.15.2 (stable)"), Some((7, 15)));
    assert_eq!(parse_routeros_version("6.49.10 (long-term)"), Some((6, 49)));

    // RouterOS retorna exit_code = 0 em erro!
    assert!(detect_routeros_error(&SshExecOutput {
        stdout: "failure: already have such entry".to_owned(),
        stderr: String::new(),
        exit_code: Some(0),
    })
    .is_some());
    assert!(detect_routeros_error(&SshExecOutput {
        stdout: "ok".to_owned(),
        stderr: String::new(),
        exit_code: Some(0),
    })
    .is_none());

    // Tokenizador terse preserva aspas e espaços internos.
    let tokens = split_terse_tokens(r#" 0 X chain=input comment="Regra com espaco" dst-port=22 "#);
    assert!(tokens.iter().any(|t| t == "comment=Regra com espaco"));

    // Bloqueadores: MAC em output, GeoIP sem base e violação de ManagementGuard.
    let mut ruleset = sample_minimal_ruleset();
    ruleset.address_groups.push(AddressGroup {
        id: "pais-ru".to_owned(),
        name: "País RU".to_owned(),
        description: None,
        entries: vec![AddressEntry::Country {
            code: "RU".to_owned(),
        }],
        is_dynamic_blocklist: false,
    });
    ruleset.rules.push(FirewallRule {
        id: uuid_n(50),
        name: "MAC na saida".to_owned(),
        description: None,
        enabled: true,
        priority: 1,
        direction: RuleDirection::Output,
        family: IpFamily::Ipv4,
        src_zone: None,
        dest_zone: None,
        src: AddressMatch {
            match_kind: AddressMatchKind::Inline {
                entries: vec![AddressEntry::Mac {
                    mac: "AA:BB:CC:DD:EE:FF".to_owned(),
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
    ruleset.rules.push(FirewallRule {
        id: uuid_n(51),
        name: "Bloquear gerencia".to_owned(),
        description: None,
        enabled: true,
        priority: 2,
        direction: RuleDirection::Input,
        family: IpFamily::Ipv4,
        src_zone: None,
        dest_zone: None,
        src: AddressMatch {
            match_kind: AddressMatchKind::Inline {
                entries: vec![AddressEntry::Ip {
                    ip: IpAddr::V4(Ipv4Addr::new(10, 8, 0, 5)),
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

    let plan = MikrotikRouterOsDriver
        .compile(&ruleset, &base_ctx(false))
        .expect("compile");
    assert!(plan.has_blockers());
    assert!(plan
        .blockers
        .iter()
        .any(|b| b.code == DriverDiagnosticCode::UnsupportedGeoipDatabase));
    assert!(plan
        .blockers
        .iter()
        .any(|b| b.code == DriverDiagnosticCode::UnsupportedMacInOutput));
    assert!(plan
        .blockers
        .iter()
        .any(|b| b.code == DriverDiagnosticCode::ManagementGuardViolation));

    // Com GeoIP resolvido no contexto, o bloqueador de GeoIP desaparece.
    let mut ctx_geo = base_ctx(false);
    ctx_geo.resolved_geoip.insert(
        "RU".to_owned(),
        ResolvedCountryPrefixes {
            ipv4: vec!["5.10.0.0/16".to_owned()],
            ipv6: Vec::new(),
        },
    );
    let plan_geo = MikrotikRouterOsDriver
        .compile(&ruleset, &ctx_geo)
        .expect("compile geo");
    assert!(!plan_geo
        .blockers
        .iter()
        .any(|b| b.code == DriverDiagnosticCode::UnsupportedGeoipDatabase));
    assert_eq!(plan_geo.blockers[0].severity, DiagnosticSeverity::Blocker);
}

#[test]
fn quick_block_commands_ingress_egress_v4_v6_e_validacao() {
    let qb_in_v4 = build_quick_block_command(&QuickBlockEntry {
        block_id: 7,
        cidr: "203.0.113.50".to_owned(),
        family: IpFamily::Ipv4,
        direction: QuickBlockDirection::Ingress,
        timeout_secs: Some(3600),
        reason: None,
    })
    .expect("in v4");
    assert!(qb_in_v4.contains("/ip firewall address-list"));
    assert!(qb_in_v4.contains("list=\"nm-quick-block\""));
    assert!(qb_in_v4.contains("timeout=1h"));

    let qb_out_v6 = build_quick_block_command(&QuickBlockEntry {
        block_id: 8,
        cidr: "2001:db8::/48".to_owned(),
        family: IpFamily::Ipv6,
        direction: QuickBlockDirection::Egress,
        timeout_secs: None,
        reason: None,
    })
    .expect("out v6");
    assert!(qb_out_v6.contains("/ipv6 firewall address-list"));
    assert!(qb_out_v6.contains("list=\"nm-quick-block-egress\""));
    assert!(qb_out_v6.contains("timeout=none"));

    let unb = build_quick_unblock_command(&QuickBlockRef {
        block_id: 8,
        cidr: "2001:db8::/48".to_owned(),
        family: IpFamily::Ipv6,
        direction: QuickBlockDirection::Egress,
    })
    .expect("unblock");
    assert!(unb.contains("/ipv6 firewall address-list remove"));
    assert!(unb.contains("list=\"nm-quick-block-egress\""));

    // Rejeita injeção/lixo no CIDR.
    assert!(build_quick_block_command(&QuickBlockEntry {
        block_id: 9,
        cidr: "1.2.3.4\"; /system reboot".to_owned(),
        family: IpFamily::Ipv4,
        direction: QuickBlockDirection::Ingress,
        timeout_secs: Some(60),
        reason: None,
    })
    .is_err());

    // Comandos de confirm e rollback manual.
    let tx = uuid_n(77);
    let confirm = build_confirm_command(tx);
    assert!(confirm.contains("/system scheduler remove"));
    assert!(confirm.contains("/system script remove"));
    assert!(confirm.contains("/file remove"));

    let rb = build_manual_rollback_command(tx);
    assert!(rb.contains("/system script run"));
    assert!(rb.contains("/import file-name="));
}

// ── 5. Fluxo completo assíncrono com FakeSshExecutor ─────────────────────────

struct FakeSshExecutor {
    responses: Mutex<VecDeque<SshExecOutput>>,
    recorded: Mutex<Vec<String>>,
    inspect_payload: Option<String>,
    fail_apply_stdout: Option<String>,
    fail_second_inspect: bool,
}

impl FakeSshExecutor {
    fn new(outputs: Vec<&str>) -> Arc<Self> {
        let queue = outputs
            .into_iter()
            .map(|s| SshExecOutput {
                stdout: s.to_owned(),
                stderr: String::new(),
                exit_code: Some(0),
            })
            .collect();
        Arc::new(Self {
            responses: Mutex::new(queue),
            recorded: Mutex::new(Vec::new()),
            inspect_payload: None,
            fail_apply_stdout: None,
            fail_second_inspect: false,
        })
    }

    fn with_inspect(
        inspect_payload: &str,
        fail_apply_stdout: Option<&str>,
        fail_second_inspect: bool,
    ) -> Arc<Self> {
        Arc::new(Self {
            responses: Mutex::new(VecDeque::new()),
            recorded: Mutex::new(Vec::new()),
            inspect_payload: Some(inspect_payload.to_owned()),
            fail_apply_stdout: fail_apply_stdout.map(str::to_owned),
            fail_second_inspect,
        })
    }

    fn commands(&self) -> Vec<String> {
        self.recorded.lock().expect("lock").clone()
    }
}

#[async_trait]
impl SshExecutor for FakeSshExecutor {
    async fn exec(&self, command: &str, _timeout_ms: u64) -> AppResult<SshExecOutput> {
        let mut rec = self.recorded.lock().expect("lock");
        let prev_inspects = rec.iter().filter(|c| c.contains("===VERSION===")).count();
        rec.push(command.to_owned());
        drop(rec);

        if let Some(payload) = &self.inspect_payload {
            if command.contains("===VERSION===") {
                if self.fail_second_inspect && prev_inspects >= 1 {
                    return Err(AppError::Internal(anyhow::anyhow!(
                        "FakeSshExecutor inspect pós-apply falhou"
                    )));
                }
                return Ok(SshExecOutput {
                    stdout: payload.clone(),
                    stderr: String::new(),
                    exit_code: Some(0),
                });
            }
            if command.contains(":do {") {
                if let Some(err_out) = &self.fail_apply_stdout {
                    return Ok(SshExecOutput {
                        stdout: err_out.clone(),
                        stderr: String::new(),
                        exit_code: Some(0),
                    });
                }
            }
            return Ok(SshExecOutput {
                stdout: String::new(),
                stderr: String::new(),
                exit_code: Some(0),
            });
        }

        self.responses
            .lock()
            .expect("lock")
            .pop_front()
            .ok_or_else(|| AppError::Internal(anyhow::anyhow!("FakeSshExecutor sem resposta")))
    }
}

fn handle_with_ssh(ssh: Arc<dyn SshExecutor>) -> TargetHandle {
    TargetHandle {
        target_id: 42,
        target_kind: TargetKind::MikrotikDevice,
        driver_kind: DriverKind::MikrotikRouterOs,
        probe_id: None,
        device_id: Some(7),
        ssh: Some(ssh),
        agent: None,
    }
}

#[tokio::test]
async fn fluxo_completo_inspect_dry_run_apply_confirm_rollback_e_quick_block() {
    let driver = MikrotikRouterOsDriver;
    let ssh = FakeSshExecutor::with_inspect(FIXTURE_ROUTEROS_715_FASTTRACK_VPN_IPV6, None, false);
    let target = handle_with_ssh(ssh.clone());

    let raw = driver.inspect(&target).await.expect("inspect");
    let observed = driver.parse_observed(&raw).expect("parse");

    let mut ctx = base_ctx(false);
    ctx.observed = Some(observed);
    let plan = driver
        .compile(&sample_minimal_ruleset(), &ctx)
        .expect("compile");

    let dry = driver.dry_run(&target, &plan).await.expect("dry_run");
    assert!(dry.ok);
    assert!(!dry.native_validated);

    let receipt = driver
        .apply(
            &target,
            &plan,
            ApplyMode::CommitConfirm { timeout_secs: 60 },
        )
        .await
        .expect("apply");
    assert!(receipt.auto_rollback_armed);
    assert_eq!(receipt.remaining_secs, Some(60));
    assert!(receipt.confirm_deadline.is_some());

    let confirmed = driver
        .confirm(&target, receipt.transaction_id)
        .await
        .expect("confirm");
    assert!(confirmed.persisted_to_disk);

    let rolled = driver
        .rollback(&target, receipt.transaction_id)
        .await
        .expect("rollback");
    assert!(rolled.restored_state_hash.is_some());

    let qb = driver
        .quick_block(
            &target,
            &QuickBlockEntry {
                block_id: 12,
                cidr: "198.51.100.20".to_owned(),
                family: IpFamily::Ipv4,
                direction: QuickBlockDirection::Egress,
                timeout_secs: Some(3600),
                reason: Some("beacon".to_owned()),
            },
        )
        .await
        .expect("quick_block");
    assert!(qb.native_timeout);

    driver
        .quick_unblock(
            &target,
            &QuickBlockRef {
                block_id: 12,
                cidr: "198.51.100.20".to_owned(),
                family: IpFamily::Ipv4,
                direction: QuickBlockDirection::Egress,
            },
        )
        .await
        .expect("quick_unblock");

    let cmds = ssh.commands();
    assert!(cmds
        .iter()
        .any(|c| c.contains("start-time=[/system clock get time]")));
    assert!(cmds.iter().any(|c| c.contains(":do {")));
    assert!(cmds.iter().any(|c| c.contains("nm-quick-block-egress")));
}

#[tokio::test]
async fn apply_recusa_conflito_quando_base_state_hash_diverge() {
    let driver = MikrotikRouterOsDriver;
    let ssh = FakeSshExecutor::new(vec![FIXTURE_ROUTEROS_715_FASTTRACK_VPN_IPV6]);
    let target = handle_with_ssh(ssh);

    let mut plan = driver
        .compile(&sample_minimal_ruleset(), &base_ctx(false))
        .expect("compile");
    plan.base_state_hash = "hash_desatualizado".to_owned();

    let err = driver
        .apply(
            &target,
            &plan,
            ApplyMode::CommitConfirm { timeout_secs: 60 },
        )
        .await
        .expect_err("deve falhar por drift");
    assert!(matches!(err, AppError::Conflict(_)));
}

#[test]
fn revisao_nat_allowed_src_ipv6_fwd_nat_mgmt_socket_addr_e_negacao_sem_porta() {
    let driver = MikrotikRouterOsDriver;
    let mut ruleset = sample_minimal_ruleset();
    ruleset.defaults.ipv6_enabled = true;
    ruleset.address_groups.push(AddressGroup {
        id: "parceiros".to_owned(),
        name: "Parceiros".to_owned(),
        description: None,
        entries: vec![
            AddressEntry::Cidr {
                cidr: "198.51.100.0/24".to_owned(),
            },
            AddressEntry::Cidr {
                cidr: "2001:db8:20::/48".to_owned(),
            },
        ],
        is_dynamic_blocklist: false,
    });

    // 1. PortForward IPv4 com `allowed_src` restrito (CIDR inline)
    ruleset.nat_rules.push(NatRule {
        id: uuid_n(201),
        name: "API Parceiro v4".to_owned(),
        enabled: true,
        priority: 10,
        nat: NatKind::PortForward {
            src_zone: "wan".to_owned(),
            proto: Protocol::Tcp,
            external_port: PortSpec::Single { port: 8443 },
            internal_ip: IpAddr::V4(Ipv4Addr::new(10, 0, 10, 5)),
            internal_port: Some(PortSpec::Single { port: 443 }),
            dest_zone: Some("lan".to_owned()),
            src_dip: None,
            reflection: false,
            allowed_src: AddressMatch {
                match_kind: AddressMatchKind::Inline {
                    entries: vec![AddressEntry::Cidr {
                        cidr: "203.0.113.0/24".to_owned(),
                    }],
                },
                negate: false,
            },
        },
        log: false,
        counter_enabled: true,
    });

    // 2. PortForward IPv6 com `allowed_src` por grupo (deve emitir dstnat + fwd_nat em /ipv6 antes do drop!)
    ruleset.nat_rules.push(NatRule {
        id: uuid_n(202),
        name: "API Parceiro v6".to_owned(),
        enabled: true,
        priority: 15,
        nat: NatKind::PortForward {
            src_zone: "wan".to_owned(),
            proto: Protocol::Tcp,
            external_port: PortSpec::Single { port: 9443 },
            internal_ip: IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 1, 0, 0, 0, 0, 0x50)),
            internal_port: Some(PortSpec::Single { port: 443 }),
            dest_zone: Some("lan".to_owned()),
            src_dip: None,
            reflection: false,
            allowed_src: AddressMatch {
                match_kind: AddressMatchKind::GroupRef {
                    group_id: "parceiros".to_owned(),
                },
                negate: false,
            },
        },
        log: false,
        counter_enabled: true,
    });

    // 3. Masquerade com `src` restrito + SNAT com `src` restrito
    ruleset.nat_rules.push(NatRule {
        id: uuid_n(203),
        name: "Masq Subrede".to_owned(),
        enabled: true,
        priority: 20,
        nat: NatKind::Masquerade {
            out_zone: "wan".to_owned(),
            src: AddressMatch {
                match_kind: AddressMatchKind::Inline {
                    entries: vec![AddressEntry::Cidr {
                        cidr: "10.30.0.0/24".to_owned(),
                    }],
                },
                negate: false,
            },
        },
        log: false,
        counter_enabled: true,
    });
    ruleset.nat_rules.push(NatRule {
        id: uuid_n(204),
        name: "SNAT Subrede".to_owned(),
        enabled: true,
        priority: 25,
        nat: NatKind::Snat {
            out_zone: "wan".to_owned(),
            src: AddressMatch {
                match_kind: AddressMatchKind::Inline {
                    entries: vec![AddressEntry::Cidr {
                        cidr: "10.40.0.0/24".to_owned(),
                    }],
                },
                negate: false,
            },
            to_ip: IpAddr::V4(Ipv4Addr::new(198, 51, 100, 9)),
        },
        log: false,
        counter_enabled: true,
    });

    // 4. Regras com negação de serviço sem porta (protocol=!tcp e protocol=!icmp) e com porta (protocol=tcp dst-port="!22")
    ruleset.rules.push(FirewallRule {
        id: uuid_n(205),
        name: "Bloqueia nao-TCP".to_owned(),
        description: None,
        enabled: true,
        priority: 10,
        direction: RuleDirection::Input,
        family: IpFamily::Ipv4,
        src_zone: Some("wan".to_owned()),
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
                    ServiceEntry {
                        protocol: Protocol::Tcp,
                        ports: vec![PortSpec::Single { port: 22 }],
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
    });

    // 5. `management_endpoints` com `:porta` (IPv4 e IPv6 SocketAddr)
    let mut ctx = base_ctx(true);
    ctx.target_meta.management_endpoints = vec![
        "10.8.0.1:3333".to_owned(),
        "[2001:db8:99::1]:3333".to_owned(),
    ];

    let plan = driver.compile(&ruleset, &ctx).expect("compilação revisão");
    assert!(!plan.has_blockers(), "blockers: {:?}", plan.blockers);
    let script = &plan.rendered_artifacts[0].content;

    // Item 1: `fwd_nat` antes dos drops terminais em IPv4 E IPv6
    let v4_filter_lines: Vec<&str> = script
        .lines()
        .filter(|l| l.contains("/ip firewall filter add"))
        .collect();
    let v6_filter_lines: Vec<&str> = script
        .lines()
        .filter(|l| l.contains("/ipv6 firewall filter add"))
        .collect();
    let v4_fwd_pos = v4_filter_lines
        .iter()
        .position(|l| l.contains(&format!("fwd_nat:{}", uuid_n(201))))
        .expect("fwd_nat v4 presente");
    let v4_zone_drop_pos = v4_filter_lines
        .iter()
        .position(|l| l.contains("zone:wan:forward_policy"))
        .expect("zone:wan:forward_policy v4 presente");
    assert!(
        v4_fwd_pos < v4_zone_drop_pos,
        "fwd_nat v4 deve preceder drop de zona"
    );
    let v6_fwd_pos = v6_filter_lines
        .iter()
        .position(|l| l.contains(&format!("fwd_nat:{}", uuid_n(202))))
        .expect("fwd_nat v6 presente");
    let v6_zone_drop_pos = v6_filter_lines
        .iter()
        .position(|l| l.contains("zone:wan:forward_policy"))
        .expect("zone:wan:forward_policy v6 presente");
    assert!(
        v6_fwd_pos < v6_zone_drop_pos,
        "fwd_nat v6 deve preceder drop de zona"
    );

    // Item 2: `allowed_src` em dstnat e fwd_nat, e `src` em Masquerade/SNAT
    assert!(script.contains(
        "chain=dstnat in-interface-list=\"nm-z-wan\" src-address=\"203.0.113.0/24\" protocol=tcp dst-port=\"8443\" action=dst-nat to-addresses=10.0.10.5 to-ports=\"443\""
    ));
    assert!(script.contains(
        "chain=forward connection-nat-state=dstnat src-address=\"203.0.113.0/24\" dst-address=10.0.10.5 protocol=tcp dst-port=\"443\" action=accept"
    ));
    assert!(script.contains(
        "chain=dstnat in-interface-list=\"nm-z-wan\" src-address-list=\"nm-grp-parceiros\" protocol=tcp dst-port=\"9443\" action=dst-nat to-addresses=2001:db8:1::50 to-ports=\"443\""
    ));
    assert!(script.contains(
        "chain=forward connection-nat-state=dstnat src-address-list=\"nm-grp-parceiros\" dst-address=2001:db8:1::50 protocol=tcp dst-port=\"443\" action=accept"
    ));
    assert!(script.contains(
        "chain=srcnat out-interface-list=\"nm-z-wan\" src-address=\"10.30.0.0/24\" action=masquerade"
    ));
    assert!(script.contains(
        "chain=srcnat out-interface-list=\"nm-z-wan\" src-address=\"10.40.0.0/24\" action=src-nat to-addresses=198.51.100.9"
    ));

    // Item 3: `management_endpoints` com `:porta` normalizados em `nm-mgmt-guard`
    assert!(script.contains(
        "/ip firewall address-list add list=\"nm-mgmt-guard\" address=\"10.8.0.1\" comment=\"nm:guard:cidr\""
    ));
    assert!(script.contains(
        "/ipv6 firewall address-list add list=\"nm-mgmt-guard\" address=\"2001:db8:99::1/128\" comment=\"nm:guard:cidr\""
    ));

    // Item 4: negação de serviço sem porta gera `protocol=!tcp` / `protocol=!icmp`, e com porta mantém `protocol=tcp dst-port=!22` ('!' fora das aspas)
    assert!(script.contains("protocol=!tcp action=drop"));
    assert!(script.contains("protocol=!icmp action=drop"));
    assert!(script.contains("protocol=tcp dst-port=!22 action=drop"));
}

#[tokio::test]
async fn apply_em_falha_nao_destroi_watchdog_com_confirm_e_dispara_rollback_antes_de_limpar() {
    let driver = MikrotikRouterOsDriver;
    let ssh = FakeSshExecutor::with_inspect(
        FIXTURE_ROUTEROS_715_FASTTRACK_VPN_IPV6,
        Some("syntax error (line 3 column 12)"),
        false,
    );
    let target = handle_with_ssh(ssh.clone());

    let raw = RawObservedSnapshot {
        captured_at: fixed_now(),
        driver: DriverKind::MikrotikRouterOs,
        payload: FIXTURE_ROUTEROS_715_FASTTRACK_VPN_IPV6.to_owned(),
        auxiliary: BTreeMap::new(),
        environment: TargetEnvironmentMeta::default(),
    };
    let observed = driver.parse_observed(&raw).expect("parse");
    let mut ctx = base_ctx(false);
    ctx.observed = Some(observed);
    let plan = driver
        .compile(&sample_minimal_ruleset(), &ctx)
        .expect("compile");

    let err = driver
        .apply(
            &target,
            &plan,
            ApplyMode::CommitConfirm { timeout_secs: 60 },
        )
        .await
        .expect_err("apply deve falhar com erro RouterOS");
    assert!(
        err.to_string().contains("syntax error"),
        "erro inesperado: {err}"
    );

    let cmds = ssh.commands();
    let recovery_cmd = cmds.last().expect("comando de recovery");
    // Deve tentar rollback (executando o script ANTES de remover o scheduler), nunca confirm puro.
    let run_pos = recovery_cmd
        .find("/system script run")
        .expect("deve disparar /system script run no rollback");
    let sched_rm_pos = recovery_cmd
        .find("/system scheduler remove")
        .expect("scheduler só removido após rollback");
    assert!(
        run_pos < sched_rm_pos,
        "scheduler só pode ser removido após executar o rollback: {recovery_cmd}"
    );
}

#[tokio::test]
async fn apply_preserva_receipt_e_watchdog_quando_inspect_pos_apply_falha() {
    let driver = MikrotikRouterOsDriver;
    let ssh = FakeSshExecutor::with_inspect(FIXTURE_ROUTEROS_715_FASTTRACK_VPN_IPV6, None, true);
    let target = handle_with_ssh(ssh);

    let raw = RawObservedSnapshot {
        captured_at: fixed_now(),
        driver: DriverKind::MikrotikRouterOs,
        payload: FIXTURE_ROUTEROS_715_FASTTRACK_VPN_IPV6.to_owned(),
        auxiliary: BTreeMap::new(),
        environment: TargetEnvironmentMeta::default(),
    };
    let observed = driver.parse_observed(&raw).expect("parse");
    let mut ctx = base_ctx(false);
    ctx.observed = Some(observed);
    let plan = driver
        .compile(&sample_minimal_ruleset(), &ctx)
        .expect("compile");

    let receipt = driver
        .apply(
            &target,
            &plan,
            ApplyMode::CommitConfirm { timeout_secs: 60 },
        )
        .await
        .expect(
            "apply bem-sucedido não pode descartar ApplyReceipt por falha no inspect pós-apply",
        );
    assert!(receipt.auto_rollback_armed);
    assert!(receipt.confirm_deadline.is_some());
    assert_eq!(receipt.state_hash, plan.desired_hash);
}
