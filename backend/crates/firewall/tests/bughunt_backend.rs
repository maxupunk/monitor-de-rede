//! Testes de reprodução independentes do caça-bugs de backend (`@caca-backend`).
//!
//! Cada teste afirma o comportamento CORRETO esperado para um bug real encontrado
//! na auditoria do commit `b0b610b0`. Enquanto o bug existir, o teste falha;
//! após a correção do dono, deve passar.

use std::{collections::BTreeMap, net::IpAddr};

use chrono::{TimeZone, Utc};
use netmonitor_firewall::{
    agent::scope::validate_nft_script_scope,
    driver::{
        CompileContext, FirewallDriver, ImportOptions, ObservedState, RawObservedSnapshot,
        TargetEnvironmentMeta,
    },
    drivers::{
        mikrotik_routeros::{
            parser::parse_raw_sections, rollback::build_rollback_script_from_parsed,
            MikrotikRouterOsDriver,
        },
        nftables::{import::import_from_observed, DebianNftablesDriver},
        openwrt_fw4::{remote::build_quick_block_command, OpenwrtFw4Driver},
    },
    model::{
        AddressEntry, AddressMatch, AddressMatchKind, CanonicalRuleset, CoexistenceMode,
        DriverKind, FirewallRule, FirewallZone, IpFamily, LogOptions, NatKind, NatRule,
        PolicyAction, PortSpec, Protocol, RateLimit, RuleAction, RuleDirection, RuleOrigin,
        RuleSchedule, ServiceEntry, ServiceMatch, ServiceMatchKind, TimeUnit, Weekday, ZoneRole,
    },
    services::anti_lockout::{validate_quick_block_safety, ProtectedAddresses},
    traffic::{
        aggregator::{TargetTrafficAggregator, MAX_FRAME_JSON_BYTES},
        enrich::{DeviceHint, TargetEnrichmentIndex},
        geoip::GeoIpEnricher,
        model::{NormalizedFlowDelta, TrafficVerdict},
    },
};
use uuid::Uuid;

fn test_compile_ctx(
    observed: Option<ObservedState>,
    mgmt_endpoints: Vec<String>,
) -> CompileContext {
    CompileContext {
        now: Utc.with_ymd_and_hms(2026, 12, 31, 3, 0, 0).unwrap(),
        target_meta: TargetEnvironmentMeta {
            target_id: 1,
            target_name: "srv-test".into(),
            management_endpoints: mgmt_endpoints,
            ipv6_enabled: true,
            ..Default::default()
        },
        observed,
        previous_rendered: None,
        coexistence_mode: CoexistenceMode::CoexistIsolatedTable,
        resolved_geoip: BTreeMap::new(),
    }
}

fn base_rule(id: Uuid, name: &str) -> FirewallRule {
    FirewallRule {
        id,
        name: name.into(),
        description: None,
        enabled: true,
        priority: 100,
        direction: RuleDirection::Input,
        family: IpFamily::Ipv4,
        src_zone: None,
        dest_zone: None,
        src: AddressMatch::default(),
        dest: AddressMatch::default(),
        service: ServiceMatch::default(),
        action: RuleAction::Accept,
        rate_limit: None,
        log: LogOptions::default(),
        schedule: None,
        expires_at: None,
        origin: RuleOrigin::Manual,
        counter_enabled: true,
    }
}

#[test]
fn b01_drivers_scope_rejects_multiline_quote_escape() {
    // Em nftables, strings com aspas duplas podem cruzar linhas.
    // O validador de escopo nao pode perder a profundidade das chaves nem
    // deixar comandos fora de `table inet netmonitor_fw` passarem.
    let evil_script = r#"table inet netmonitor_fw {
    chain management_guard_in {
        iifname "lo" accept
    }
    chain management_guard_out {
        oifname "lo" accept
    }
    chain input {
        comment "open
" } }
delete chain ip filter DOCKER-USER
add table ip backdoor { chain c { type filter hook input priority 0; policy accept; } }
add table inet netmonitor_fw { chain fix { comment "close
} } "
    }
}
"#;
    let res = validate_nft_script_scope(evil_script, true);
    assert!(
        res.is_err(),
        "scope validator aceitou script com escape via string multilinhas: {res:?}"
    );
}

#[test]
fn b02_drivers_nftables_rejects_mac_and_icmp_type_injection() {
    let driver = DebianNftablesDriver;
    let mut rs = CanonicalRuleset::default();
    let mut rule = base_rule(Uuid::from_u128(1), "mac-inject");
    rule.src = AddressMatch {
        match_kind: AddressMatchKind::Inline {
            entries: vec![AddressEntry::Mac {
                mac: "aa:bb:cc:dd:ee:ff accept\n}\nadd table ip evil {".into(),
            }],
        },
        negate: false,
    };
    rule.service = ServiceMatch {
        match_kind: ServiceMatchKind::Inline {
            entries: vec![ServiceEntry {
                protocol: Protocol::Icmp,
                ports: vec![],
                icmp_types: vec!["echo-request accept\n}\n".into()],
            }],
        },
        negate: false,
    };
    rs.rules.push(rule);

    let ctx = test_compile_ctx(None, vec![]);
    let compiled = driver.compile(&rs, &ctx);
    if let Ok(plan) = compiled {
        let script = &plan.rendered_artifacts[0].content;
        assert!(
            !script.contains("add table ip evil"),
            "injecao via MAC vazou para o script nft:\n{script}"
        );
        assert!(
            !script.contains("echo-request accept"),
            "injecao via icmp_types vazou para o script nft:\n{script}"
        );
        assert!(
            plan.has_blockers(),
            "MAC/icmp_types maliciosos deveriam produzir blocker ou Err"
        );
    }
}

#[test]
fn b03_drivers_nftables_does_not_fail_open_on_missing_groups() {
    let driver = DebianNftablesDriver;
    let mut rs = CanonicalRuleset::default();
    let mut rule = base_rule(Uuid::from_u128(2), "allow-office-ssh");
    rule.src = AddressMatch {
        match_kind: AddressMatchKind::GroupRef {
            group_id: "grupo-inexistente".into(),
        },
        negate: false,
    };
    rule.service = ServiceMatch {
        match_kind: ServiceMatchKind::GroupRef {
            group_id: "servico-inexistente".into(),
        },
        negate: false,
    };
    rs.rules.push(rule);

    let ctx = test_compile_ctx(None, vec![]);
    let compiled = driver.compile(&rs, &ctx);
    if let Ok(plan) = compiled {
        let script = &plan.rendered_artifacts[0].content;
        assert!(
            plan.has_blockers(),
            "GroupRef inexistente deve gerar blocker (nao fail-open para ACCEPT ANY). Script:\n{script}"
        );
    }
}

#[test]
fn b04_drivers_nftables_ipv6_port_forward_uses_brackets() {
    let driver = DebianNftablesDriver;
    let mut rs = CanonicalRuleset::default();
    rs.zones.push(FirewallZone {
        id: "wan".into(),
        name: "WAN".into(),
        interfaces: vec!["eth0".into()],
        logical_networks: vec![],
        subnets: vec![],
        input: PolicyAction::Drop,
        output: PolicyAction::Accept,
        forward: PolicyAction::Drop,
        masquerade: false,
        mss_clamping: false,
        role: ZoneRole::Wan,
    });
    rs.nat_rules.push(NatRule {
        id: Uuid::from_u128(3),
        name: "dnat-v6".into(),
        enabled: true,
        priority: 10,
        nat: NatKind::PortForward {
            src_zone: "wan".into(),
            proto: Protocol::Tcp,
            external_port: PortSpec::Single { port: 443 },
            internal_ip: "2001:db8::10".parse().unwrap(),
            internal_port: Some(PortSpec::Single { port: 8443 }),
            dest_zone: None,
            src_dip: None,
            reflection: false,
            allowed_src: AddressMatch::default(),
        },
        log: false,
        counter_enabled: true,
    });
    let ctx = test_compile_ctx(None, vec![]);
    let plan = driver.compile(&rs, &ctx).expect("compile");
    let script = &plan.rendered_artifacts[0].content;
    assert!(
        script.contains("[2001:db8::10]:8443"),
        "DNAT IPv6 com porta precisa de colchetes [ip]:porta no nftables. Script:\n{script}"
    );
}

#[test]
fn b05_drivers_nftables_import_rules_have_distinct_short_ids() {
    let raw_json = serde_json::json!({
        "nftables": [
            { "metainfo": { "version": "1.0.9", "json_schema_version": 1 } },
            { "table": { "family": "inet", "name": "filter" } },
            { "chain": { "family": "inet", "table": "filter", "name": "input", "type": "filter", "hook": "input", "prio": 0, "policy": "drop" } },
            { "rule": { "family": "inet", "table": "filter", "chain": "input", "handle": 10, "expr": [
                { "match": { "op": "==", "left": { "payload": { "protocol": "tcp", "field": "dport" } }, "right": 80 } },
                { "accept": null }
            ] } },
            { "rule": { "family": "inet", "table": "filter", "chain": "input", "handle": 11, "expr": [
                { "match": { "op": "==", "left": { "payload": { "protocol": "tcp", "field": "dport" } }, "right": 443 } },
                { "accept": null }
            ] } }
        ]
    });
    let raw = RawObservedSnapshot {
        captured_at: Utc::now(),
        driver: DriverKind::DebianNftables,
        payload: raw_json.to_string(),
        auxiliary: BTreeMap::new(),
        environment: TargetEnvironmentMeta::default(),
    };
    let driver = DebianNftablesDriver;
    let obs = driver.parse_observed(&raw).expect("parse");
    let opts = ImportOptions {
        include_unmanaged_rules: true,
        preserve_existing_zones: true,
        management_guard_cidrs: vec![],
    };
    let mut imported = import_from_observed(&obs, &opts).expect("import").canonical;
    assert!(imported.rules.len() >= 2, "esperava >=2 regras importadas");
    for r in &mut imported.rules {
        r.log.enabled = true;
    }
    let ctx = test_compile_ctx(None, vec![]);
    let plan = driver.compile(&imported, &ctx).expect("compile");
    let script = &plan.rendered_artifacts[0].content;
    let chain_defs: Vec<&str> = script
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with("chain log_"))
        .collect();
    let unique: std::collections::HashSet<&str> = chain_defs.iter().copied().collect();
    assert_eq!(
        chain_defs.len(),
        unique.len(),
        "regras importadas colidiram no mesmo nome de chain log_*:\n{chain_defs:?}"
    );
}

#[test]
fn b06_openwrt_modified_rule_clears_removed_options() {
    let driver = OpenwrtFw4Driver;
    let rule_id = Uuid::from_u128(0xABCD_1234_0000_4000_8000_0000_0000_0001);
    let mut rs_before = CanonicalRuleset::default();
    let mut r1 = base_rule(rule_id, "allow-ssh");
    r1.src = AddressMatch {
        match_kind: AddressMatchKind::Inline {
            entries: vec![AddressEntry::Cidr {
                cidr: "10.0.0.0/24".into(),
            }],
        },
        negate: false,
    };
    r1.rate_limit = Some(RateLimit {
        count: 10,
        per: TimeUnit::Minute,
        burst: Some(20),
    });
    rs_before.rules.push(r1);

    // Simula estado observado no roteador contendo a secao nm_r_abcd1234
    // (criada na aplicacao anterior com src_ip e limit).
    let raw = RawObservedSnapshot {
        captured_at: Utc::now(),
        driver: DriverKind::OpenwrtFw4,
        payload: "firewall.nm_r_abcd1234=rule\nfirewall.nm_r_abcd1234.name='allow-ssh'\nfirewall.nm_r_abcd1234.src_ip='10.0.0.0/24'\nfirewall.nm_r_abcd1234.limit='10/minute'\nfirewall.nm_r_abcd1234.target='ACCEPT'\n".into(),
        auxiliary: BTreeMap::new(),
        environment: TargetEnvironmentMeta::default(),
    };
    let obs = driver.parse_observed(&raw).expect("parse observed");

    // Agora o operador edita a regra removendo src_ip e rate_limit.
    let mut rs_after = rs_before;
    rs_after.rules[0].src = AddressMatch::default();
    rs_after.rules[0].rate_limit = None;

    let ctx1 = test_compile_ctx(Some(obs), vec![]);
    let plan1 = driver.compile(&rs_after, &ctx1).expect("compile 1");
    let uci_after = &plan1.rendered_artifacts[0].content;

    let clears_section_or_stale_opts = uci_after.contains("delete firewall.nm_r_abcd1234\n")
        || (uci_after.contains("delete firewall.nm_r_abcd1234.src_ip")
            && uci_after.contains("delete firewall.nm_r_abcd1234.limit"));
    assert!(
        clears_section_or_stale_opts,
        "editar secao existente no OpenWrt nao remove opcoes antigas (src_ip/limit ficam presos no roteador):\n{uci_after}"
    );
}

#[test]
fn b07_openwrt_does_not_fail_open_on_missing_groups() {
    let driver = OpenwrtFw4Driver;
    let mut rs = CanonicalRuleset::default();
    let mut r = base_rule(
        Uuid::from_u128(0x2222_0000_0000_4000_8000_0000_0000_0001),
        "office",
    );
    r.src = AddressMatch {
        match_kind: AddressMatchKind::GroupRef {
            group_id: "nao-existe".into(),
        },
        negate: false,
    };
    r.service = ServiceMatch {
        match_kind: ServiceMatchKind::GroupRef {
            group_id: "svc-nao-existe".into(),
        },
        negate: false,
    };
    rs.rules.push(r);

    let ctx = test_compile_ctx(None, vec![]);
    let compiled = driver.compile(&rs, &ctx);
    if let Ok(plan) = compiled {
        assert!(
            plan.has_blockers(),
            "OpenWrt fez fail-open para GroupRef inexistente:\n{}",
            plan.rendered_artifacts[0].content
        );
    }
}

#[test]
fn b08_openwrt_management_endpoint_with_port_is_sanitized() {
    let driver = OpenwrtFw4Driver;
    let rs = CanonicalRuleset::default();
    let ctx = test_compile_ctx(None, vec!["10.8.0.1:3333".into()]);
    let plan = driver.compile(&rs, &ctx).expect("compile");
    let uci = &plan.rendered_artifacts[0].content;
    assert!(
        !uci.contains("10.8.0.1:3333"),
        "UCI src_ip/dest_ip recebeu socket addr com porta (falha em fw4 check):\n{uci}"
    );
}

#[test]
fn b09_openwrt_permanent_quick_block_does_not_emit_timeout_0s() {
    let cmd = build_quick_block_command(
        "nm_qb_in_v4",
        "/etc/netmonitor/firewall/nm_qb_in_v4.list",
        "198.51.100.42/32",
        None,
        true,
        false,
    );
    assert!(
        !cmd.contains("timeout 0s"),
        "quick-block permanente no OpenWrt emitiu 'timeout 0s' (expira em 0s ou falha no nft): {cmd}"
    );
}

#[test]
fn b10_mikrotik_schedule_rejects_command_injection() {
    let driver = MikrotikRouterOsDriver;
    let mut rs = CanonicalRuleset::default();
    let mut r = base_rule(
        Uuid::from_u128(0x3333_0000_0000_4000_8000_0000_0000_0001),
        "sched",
    );
    r.schedule = Some(RuleSchedule {
        weekdays: vec![Weekday::Mon],
        start_time: "08:00; /system/user/add name=pwn".into(),
        stop_time: "18:00".into(),
        utc: false,
    });
    rs.rules.push(r);

    let ctx = test_compile_ctx(None, vec![]);
    let compiled = driver.compile(&rs, &ctx);
    if let Ok(plan) = compiled {
        let script = &plan.rendered_artifacts[0].content;
        assert!(
            !script.contains("/system/user/add"),
            "injecao de comando RouterOS via schedule.start_time:\n{script}"
        );
        assert!(
            plan.has_blockers(),
            "schedule malicioso deveria gerar blocker ou Err"
        );
    }
}

#[test]
fn b11_mikrotik_rollback_preserves_active_quick_blocks() {
    let raw = r#"===VERSION===
7.16.2 (stable)
===IPV6_SETTINGS===
disable-ipv6: yes
===IFACES===
 0 R name="ether1" type="ether"
===IFACE_LISTS===
===IFACE_MEMBERS===
===IP_FILTER===
===IP_NAT===
===IP_RAW===
===IP_MANGLE===
===IP_ADDRLIST===
 0 list="nm-quick-block" address=198.51.100.99 comment="nm:qb:42" timeout=1d
===IPV6_FILTER===
===IPV6_NAT===
===IPV6_RAW===
===IPV6_MANGLE===
===IPV6_ADDRLIST===
===SCHEDULERS===
"#;
    let parsed = parse_raw_sections(raw);
    let rb = build_rollback_script_from_parsed(&parsed, "deadbeef");

    // Se o rollback remover `comment~"^nm:"`, ele NAO pode apagar `nm:qb:*`
    // sem restaura-los (ou deve excluir `nm-quick-block-*` / `nm:qb:`).
    let removes_all_nm = rb.contains(r#"/ip/firewall/address-list/remove [find comment~"^nm:"]"#);
    let restores_qb = rb.contains("198.51.100.99");
    assert!(
        !removes_all_nm || restores_qb,
        "rollback do MikroTik apaga todos os quick-blocks ativos (nm:qb:*) e nao os restaura:\n{rb}"
    );
}

#[test]
fn b12_mikrotik_inline_fqdn_and_missing_service_group() {
    let driver = MikrotikRouterOsDriver;
    let mut rs = CanonicalRuleset::default();
    let mut r = base_rule(
        Uuid::from_u128(0x4444_0000_0000_4000_8000_0000_0000_0001),
        "fqdn",
    );
    r.src = AddressMatch {
        match_kind: AddressMatchKind::Inline {
            entries: vec![AddressEntry::Fqdn {
                hostname: "example.com".into(),
            }],
        },
        negate: false,
    };
    r.service = ServiceMatch {
        match_kind: ServiceMatchKind::GroupRef {
            group_id: "inexistente".into(),
        },
        negate: false,
    };
    rs.rules.push(r);

    let ctx = test_compile_ctx(None, vec![]);
    let compiled = driver.compile(&rs, &ctx);
    if let Ok(plan) = compiled {
        let script = &plan.rendered_artifacts[0].content;
        assert!(
            !script.contains(r#"src-address="example.com""#),
            "RouterOS /ip/firewall/filter nao aceita FQDN em src-address:\n{script}"
        );
        assert!(
            plan.has_blockers(),
            "ServiceGroup inexistente no MikroTik nao pode fazer fail-open para Protocol::Any:\n{script}"
        );
    }
}

#[test]
fn b13_anti_lockout_protects_ipv4_mapped_ipv6_and_socketaddr_vpn_endpoint() {
    let protected = ProtectedAddresses {
        management_cidrs: vec!["10.8.0.0/24".into()],
        requester_ip: Some("::ffff:203.0.113.5".parse::<IpAddr>().unwrap()),
        infrastructure_cidrs: vec!["198.51.100.10:51820".into()],
    };

    assert!(
        validate_quick_block_safety("203.0.113.5", &protected).is_err(),
        "operador em dual-stack (::ffff:203.0.113.5) conseguiu bloquear seu proprio IPv4 203.0.113.5"
    );
    assert!(
        validate_quick_block_safety("::ffff:127.0.0.1/128", &protected).is_err(),
        "IPv4-mapped loopback ::ffff:127.0.0.1/128 burlou trava de loopback"
    );
    assert!(
        validate_quick_block_safety("198.51.100.10", &protected).is_err(),
        "endpoint VPN com porta (198.51.100.10:51820) foi ignorado pela trava anti-lockout"
    );
}

#[test]
fn b14_traffic_frame_and_snapshot_respect_pg_notify_budget() {
    let now = Utc.with_ymd_and_hms(2026, 12, 31, 3, 0, 0).unwrap();
    let mut agg = TargetTrafficAggregator::new(
        1,
        "gw-borda-producao-datacenter-principal-01".into(),
        DriverKind::DebianNftables,
    );
    agg.capabilities.conntrack_accounting = true;

    let mut ruleset = CanonicalRuleset::default();
    for z in 0..12 {
        ruleset.zones.push(FirewallZone {
            id: format!("vlan_corporativa_{z:02}"),
            name: format!("VLAN Corporativa {z:02}"),
            interfaces: vec![format!("eth{z}")],
            logical_networks: vec![],
            subnets: vec![format!("10.{z}.0.0/24")],
            input: PolicyAction::Drop,
            output: PolicyAction::Accept,
            forward: PolicyAction::Drop,
            masquerade: false,
            mss_clamping: false,
            role: ZoneRole::Lan,
        });
    }
    let index = TargetEnrichmentIndex::from_ruleset(
        1,
        "gw-borda-producao-datacenter-principal-01".into(),
        vec!["198.51.100.10".parse().unwrap()],
        &ruleset,
    );
    let mut inv = std::collections::HashMap::new();
    for z in 0..12_u8 {
        let ip: IpAddr = format!("10.{z}.0.10").parse().unwrap();
        inv.insert(
            ip,
            DeviceHint {
                device_id: i64::from(z) + 1,
                name: format!("servidor-aplicacao-producao-cluster-node-{z:02}.corp.local"),
            },
        );
    }
    let geo = GeoIpEnricher::new(std::env::temp_dir(), false);

    let mut deltas = Vec::new();
    for z in 0..12_u8 {
        for j in 1..=5_u8 {
            deltas.push(NormalizedFlowDelta {
                target_id: 1,
                observed_at: now,
                src_ip: format!("10.{z}.0.10").parse().unwrap(),
                dst_ip: format!("198.51.100.{}", 20 + j).parse().unwrap(),
                src_port: Some(40000 + u16::from(j)),
                dst_port: Some(443),
                proto: "tcp".into(),
                in_iface: Some(format!("eth{z}")),
                out_iface: None,
                verdict: TrafficVerdict::Allow,
                nat_target: None,
                rule_id: None,
                delta_bytes_out: 100_000,
                delta_bytes_in: 200_000,
                delta_packets_out: 50,
                delta_packets_in: 100,
                conns: 1,
                is_new: true,
                is_short: false,
                blocked_hits: 0,
                tcp_state: Some("ESTABLISHED".into()),
            });
        }
    }
    // Simula 30 ticks (preenchendo o anel `series` de 30 pontos) e mede o
    // tamanho real de `TrafficFrameDto` e `TrafficSnapshotDto`.
    let mut last_snap = None;
    let mut last_frame = None;
    for tick in 0..30_i64 {
        let t = now + chrono::Duration::seconds(tick * 2);
        let mut tick_deltas = deltas.clone();
        for d in &mut tick_deltas {
            d.observed_at = t;
        }
        agg.ingest_deltas(&tick_deltas, &index, &inv, &geo);
        let (snap, frame) = agg.build_sse_payloads(t, false);
        if snap.is_some() {
            last_snap = snap;
        }
        last_frame = Some(frame);
    }
    let frame = last_frame.expect("frame");
    let frame_bytes = serde_json::to_vec(&frame).unwrap().len();
    assert!(
        frame_bytes <= MAX_FRAME_JSON_BYTES,
        "TrafficFrameDto excedeu teto de {MAX_FRAME_JSON_BYTES} B: {frame_bytes} B (nodes={}, flows={})",
        frame.nodes.len(),
        frame.flows.len()
    );
    let snap = last_snap.expect("snapshot emitido a cada 10s");
    let snap_bytes = serde_json::to_vec(&snap).unwrap().len();
    assert!(
        snap_bytes <= 7_900,
        "TrafficSnapshotDto excedeu limite inline pg_notify (7.9 KiB): {snap_bytes} B (nodes={}, flows={}, series={})",
        snap.nodes.len(),
        snap.flows.len(),
        snap.series.len()
    );
}
