//! Testes de reprodução da revisão aprofundada do driver OpenWrt (`openwrt_fw4`).
//!
//! Cada teste prova um bug real no código atual de
//! `backend/crates/firewall/src/drivers/openwrt_fw4/**` (muitos confirmados no
//! `fw4.uc`/`nft` real do OpenWrt 24.10.8 no laboratório `nm-lab-openwrt`).
//! Enquanto o bug existir, o teste falha; após a correção por `@fix-drivers`,
//! todos devem passar.

use std::{collections::BTreeMap, net::IpAddr};

use chrono::{TimeZone, Utc};
use netmonitor_firewall::{
    driver::{
        CompileContext, FirewallDriver, ImportFidelity, ImportOptions, ObservedState,
        RawObservedSnapshot, TargetEnvironmentMeta,
    },
    drivers::openwrt_fw4::{
        parser::parse_uci_show,
        remote::{build_apply_command, build_confirm_command, build_rollback_command},
        OpenwrtFw4Driver,
    },
    model::{
        AddressEntry, AddressGroup, AddressMatch, AddressMatchKind, CanonicalRuleset,
        CoexistenceMode, DriverKind, FirewallRule, FirewallZone, IpFamily, LogOptions, NatKind,
        NatRule, PolicyAction, PortSpec, Protocol, RuleAction, RuleDirection, RuleOrigin,
        ServiceEntry, ServiceMatch, ServiceMatchKind, Weekday, ZoneRole,
    },
};
use uuid::Uuid;

fn ctx(observed: Option<ObservedState>) -> CompileContext {
    CompileContext {
        now: Utc.with_ymd_and_hms(2026, 12, 31, 18, 0, 0).unwrap(),
        target_meta: TargetEnvironmentMeta {
            target_id: 1,
            target_name: "openwrt-lab-fw".into(),
            management_endpoints: vec!["10.220.10.0/24".into()],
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
        src_zone: Some("wan".into()),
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

fn uci_batch_to_uci_show(uci_batch: &str) -> String {
    let mut lines = Vec::new();
    for raw in uci_batch.lines() {
        let t = raw.trim();
        if let Some(rest) = t.strip_prefix("set ") {
            lines.push(rest.to_owned());
        } else if let Some(rest) = t.strip_prefix("add_list ") {
            lines.push(rest.to_owned());
        }
    }
    lines.join("\n")
}

#[test]
fn ow01_dual_groupref_src_and_dest_must_not_overwrite_ipset() {
    let driver = OpenwrtFw4Driver;
    let mut rs = CanonicalRuleset::default();
    rs.address_groups.push(AddressGroup {
        id: "trusted_admins".into(),
        name: "Trusted Admins".into(),
        description: None,
        entries: vec![AddressEntry::Cidr {
            cidr: "10.20.0.0/24".into(),
        }],
        is_dynamic_blocklist: false,
    });
    rs.address_groups.push(AddressGroup {
        id: "db_servers".into(),
        name: "DB Servers".into(),
        description: None,
        entries: vec![AddressEntry::Ip {
            ip: "10.30.0.10".parse().unwrap(),
        }],
        is_dynamic_blocklist: false,
    });

    let mut rule = base_rule(
        Uuid::parse_str("11111111-0000-4000-8000-000000000001").unwrap(),
        "Admins to DB",
    );
    rule.direction = RuleDirection::Forward;
    rule.src_zone = Some("wan".into());
    rule.dest_zone = Some("lan".into());
    rule.src = AddressMatch {
        match_kind: AddressMatchKind::GroupRef {
            group_id: "trusted_admins".into(),
        },
        negate: false,
    };
    rule.dest = AddressMatch {
        match_kind: AddressMatchKind::GroupRef {
            group_id: "db_servers".into(),
        },
        negate: false,
    };
    rs.rules.push(rule);

    let plan = driver.compile(&rs, &ctx(None)).expect("compile");
    let uci = &plan.rendered_artifacts[0].content;

    if !plan.has_blockers() {
        let doc = parse_uci_show(&uci_batch_to_uci_show(uci));
        let sec = doc
            .find_by_id("nm_r_11111111")
            .expect("regra nm_r_11111111 ausente");
        let has_src_filter = !sec.list_values("src_ip").is_empty()
            || sec
                .option("ipset")
                .is_some_and(|v| v.contains("trusted_admins") && v.contains("src"));
        let has_dest_filter = !sec.list_values("dest_ip").is_empty()
            || sec
                .option("ipset")
                .is_some_and(|v| v.contains("db_servers") && v.contains("dest"));
        assert!(
            has_src_filter && has_dest_filter,
            "src=GroupRef e dest=GroupRef sobrescreveram option ipset (fail-open!):\n{uci}"
        );
    }
}

#[test]
fn ow02_omitted_proto_in_rule_and_redirect_must_not_become_proto_all_with_ports() {
    let driver = OpenwrtFw4Driver;
    // Config real OpenWrt/LuCI: sem `option proto`, o default no fw4 é `tcpudp`, nunca `all`.
    let raw_uci = "\
firewall.cfg01=defaults
firewall.cfg01.input='REJECT'
firewall.cfg01.output='ACCEPT'
firewall.cfg01.forward='REJECT'
firewall.cfg02=zone
firewall.cfg02.name='wan'
firewall.cfg02.network='wan'
firewall.cfg03=zone
firewall.cfg03.name='lan'
firewall.cfg03.network='lan'
firewall.cfg04=rule
firewall.cfg04.name='Allow-DNS'
firewall.cfg04.src='wan'
firewall.cfg04.dest_port='53'
firewall.cfg04.target='ACCEPT'
firewall.cfg05=redirect
firewall.cfg05.name='Game-Server'
firewall.cfg05.src='wan'
firewall.cfg05.dest='lan'
firewall.cfg05.src_dport='25565'
firewall.cfg05.dest_ip='10.220.10.10'
firewall.cfg05.target='DNAT'
";
    let obs = driver
        .parse_observed(&RawObservedSnapshot {
            captured_at: Utc::now(),
            driver: DriverKind::OpenwrtFw4,
            payload: raw_uci.into(),
            auxiliary: BTreeMap::new(),
            environment: TargetEnvironmentMeta::default(),
        })
        .expect("parse");

    let dns_rule = obs
        .canonical
        .rules
        .iter()
        .find(|r| r.name == "Allow-DNS")
        .expect("Allow-DNS importada");
    let ServiceMatchKind::Inline { entries } = &dns_rule.service.match_kind else {
        panic!("Allow-DNS deveria ter ServiceMatch::Inline");
    };
    assert_eq!(
        entries[0].protocol,
        Protocol::TcpUdp,
        "proto omitido em config rule deve ser TcpUdp (default fw4), nunca Any"
    );

    let game_nat = obs
        .canonical
        .nat_rules
        .iter()
        .find(|n| n.name == "Game-Server")
        .expect("Game-Server importada");
    let NatKind::PortForward { proto, .. } = &game_nat.nat else {
        panic!("esperado PortForward");
    };
    assert_eq!(
        *proto,
        Protocol::TcpUdp,
        "proto omitido em config redirect deve ser TcpUdp (default fw4), nunca Any"
    );

    // Também na compilação manual: Protocol::Any + ports não pode emitir proto='all' + dest_port
    // (o fw4 descarta dest_port quando proto='all' → fail-open!).
    let mut rs = CanonicalRuleset::default();
    let mut r = base_rule(
        Uuid::parse_str("22222222-0000-4000-8000-000000000002").unwrap(),
        "Any-With-Port",
    );
    r.service = ServiceMatch {
        match_kind: ServiceMatchKind::Inline {
            entries: vec![ServiceEntry {
                protocol: Protocol::Any,
                ports: vec![PortSpec::Single { port: 53 }],
                icmp_types: vec![],
            }],
        },
        negate: false,
    };
    rs.rules.push(r);
    let plan = driver.compile(&rs, &ctx(None)).expect("compile");
    let uci = &plan.rendered_artifacts[0].content;
    let doc = parse_uci_show(&uci_batch_to_uci_show(uci));
    if !plan.has_blockers() {
        let sec = doc.find_by_id("nm_r_22222222").expect("sec");
        assert!(
            !(sec.list_values("proto").iter().any(|p| p == "all")
                && sec.option("dest_port").is_some()),
            "fw4 ignora dest_port quando proto='all' (fail-open):\n{uci}"
        );
    }
}

#[test]
fn ow03_negate_on_service_and_src_mac_and_empty_inline_must_not_fail_open() {
    let driver = OpenwrtFw4Driver;

    // (a) ServiceMatch.negate = true em DROP != 22/tcp não pode virar DROP 22/tcp!
    let mut rs_svc = CanonicalRuleset::default();
    let mut r_svc = base_rule(
        Uuid::parse_str("33333331-0000-4000-8000-000000000001").unwrap(),
        "Drop-Non-SSH",
    );
    r_svc.action = RuleAction::Drop;
    r_svc.service = ServiceMatch {
        match_kind: ServiceMatchKind::Inline {
            entries: vec![ServiceEntry {
                protocol: Protocol::Tcp,
                ports: vec![PortSpec::Single { port: 22 }],
                icmp_types: vec![],
            }],
        },
        negate: true,
    };
    rs_svc.rules.push(r_svc);
    let plan_svc = driver.compile(&rs_svc, &ctx(None)).expect("compile svc");
    if !plan_svc.has_blockers() {
        let uci = &plan_svc.rendered_artifacts[0].content;
        assert!(
            uci.contains("dest_port='!22'"),
            "ServiceMatch.negate=true foi ignorado (DROP !=22 virou DROP 22!):\n{uci}"
        );
    }

    // (b) AddressMatch.negate = true em src_mac deve emitir `!mac` (e preservar na importação).
    let mut rs_mac = CanonicalRuleset::default();
    let mut r_mac = base_rule(
        Uuid::parse_str("33333332-0000-4000-8000-000000000002").unwrap(),
        "Drop-Except-Admin-Mac",
    );
    r_mac.action = RuleAction::Drop;
    r_mac.src = AddressMatch {
        match_kind: AddressMatchKind::Inline {
            entries: vec![AddressEntry::Mac {
                mac: "AA:BB:CC:DD:EE:FF".into(),
            }],
        },
        negate: true,
    };
    rs_mac.rules.push(r_mac);
    let plan_mac = driver.compile(&rs_mac, &ctx(None)).expect("compile mac");
    let uci_mac = &plan_mac.rendered_artifacts[0].content;
    assert!(
        plan_mac.has_blockers() || uci_mac.contains("src_mac='!aa:bb:cc:dd:ee:ff'"),
        "AddressMatch.negate=true em src_mac foi ignorado (inverte a regra!):\n{uci_mac}"
    );
    let parsed_neg_mac = driver
        .parse_observed(&RawObservedSnapshot {
            captured_at: Utc::now(),
            driver: DriverKind::OpenwrtFw4,
            payload: "firewall.r1=rule\nfirewall.r1.src='lan'\nfirewall.r1.src_mac='!aa:bb:cc:dd:ee:ff'\nfirewall.r1.target='DROP'\n".into(),
            auxiliary: BTreeMap::new(),
            environment: TargetEnvironmentMeta::default(),
        })
        .expect("parse neg mac");
    assert!(
        parsed_neg_mac.canonical.rules[0].src.negate,
        "parser perdeu negate=true em src_mac='!aa:bb:cc:dd:ee:ff'"
    );

    // (c) Inline AddressMatch sem nenhuma entrada compilável (Country inline, FQDN ou família oposta)
    // nunca pode fazer fail-open para ACCEPT ANY.
    for (label, entry) in [
        (
            "country-inline",
            AddressEntry::Country { code: "BR".into() },
        ),
        (
            "fqdn-inline",
            AddressEntry::Fqdn {
                hostname: "office.example.com".into(),
            },
        ),
        (
            "v6-in-v4-rule",
            AddressEntry::Cidr {
                cidr: "2001:db8::/32".into(),
            },
        ),
    ] {
        let mut rs = CanonicalRuleset::default();
        let mut r = base_rule(
            Uuid::parse_str("33333333-0000-4000-8000-000000000003").unwrap(),
            label,
        );
        r.family = IpFamily::Ipv4;
        r.src = AddressMatch {
            match_kind: AddressMatchKind::Inline {
                entries: vec![entry],
            },
            negate: false,
        };
        rs.rules.push(r);
        let plan = driver.compile(&rs, &ctx(None)).expect("compile inline");
        assert!(
            plan.has_blockers(),
            "regra ACCEPT com inline '{label}' sem entradas válidas fez fail-open para ANY:\n{}",
            plan.rendered_artifacts[0].content
        );
    }

    // (d) PortForward com allowed_src inline sem entradas compatíveis também não pode fazer fail-open.
    let mut rs_pf = CanonicalRuleset::default();
    rs_pf.nat_rules.push(NatRule {
        id: Uuid::parse_str("33333334-0000-4000-8000-000000000004").unwrap(),
        name: "PF-Fqdn-AllowedSrc".into(),
        enabled: true,
        priority: 10,
        nat: NatKind::PortForward {
            src_zone: "wan".into(),
            proto: Protocol::Tcp,
            external_port: PortSpec::Single { port: 8443 },
            internal_ip: "10.220.10.10".parse().unwrap(),
            internal_port: Some(PortSpec::Single { port: 8080 }),
            dest_zone: Some("lan".into()),
            src_dip: None,
            reflection: false,
            allowed_src: AddressMatch {
                match_kind: AddressMatchKind::Inline {
                    entries: vec![AddressEntry::Fqdn {
                        hostname: "office.example.com".into(),
                    }],
                },
                negate: false,
            },
        },
        log: false,
        counter_enabled: true,
    });
    let plan_pf = driver.compile(&rs_pf, &ctx(None)).expect("compile pf");
    assert!(
        plan_pf.has_blockers(),
        "PortForward com allowed_src inline FQDN fez fail-open para 0.0.0.0/0:\n{}",
        plan_pf.rendered_artifacts[0].content
    );
}

#[test]
fn ow04_quick_block_covers_forward_and_mgmt_out_targets_output_chain() {
    let driver = OpenwrtFw4Driver;
    let rs = CanonicalRuleset::default();
    let plan = driver.compile(&rs, &ctx(None)).expect("compile");
    let uci = &plan.rendered_artifacts[0].content;
    let doc = parse_uci_show(&uci_batch_to_uci_show(uci));

    // (a) Quick-block de entrada precisa cobrir `forward_wan` (ex.: Port Forwards),
    // não apenas `input_wan`. No fw4, regra em `forward_wan` tem `src='wan'` E `dest='*'`.
    let has_qb_in_v4_forward = doc.sections.iter().any(|s| {
        s.section_type == "rule"
            && s.option("ipset") == Some("nm_qb_in_v4 src")
            && s.option("src") == Some("wan")
            && s.option("dest").is_some()
    });
    assert!(
        has_qb_in_v4_forward,
        "quick-block ingress (nm_qb_in_v4) só cobre input_wan e deixa Port Forwards em forward_wan passarem:\n{uci}"
    );

    // (b) `nm_g_mgmt_out` deve proteger `chain output` do roteador (sem `src='*'`),
    // e usar `proto='all'` — com `src='*'` + `dest='wan'`, o fw4 põe em `chain forward`
    // (não protege output do roteador e abre forwarding de qualquer zona!).
    let mgmt_out = doc
        .find_by_id("nm_g_mgmt_out")
        .expect("nm_g_mgmt_out deve existir");
    assert!(
        mgmt_out.option("src").is_none(),
        "nm_g_mgmt_out com src='*' vai para chain forward em vez de output do roteador:\n{uci}"
    );
    assert!(
        mgmt_out.list_values("proto").iter().any(|p| p == "all"),
        "nm_g_mgmt_out sem proto='all' cai no default tcpudp do fw4:\n{uci}"
    );
}

#[test]
fn ow05_nat_groupref_negated_multi_cidr_ipv6_and_log() {
    let driver = OpenwrtFw4Driver;

    // (a) config nat + GroupRef NÃO pode emitir option ipset (UNSUPPORTED no fw4 → fail-open).
    let mut rs_nat_grp = CanonicalRuleset::default();
    rs_nat_grp.address_groups.push(AddressGroup {
        id: "lan_servers".into(),
        name: "LAN Servers".into(),
        description: None,
        entries: vec![AddressEntry::Cidr {
            cidr: "10.220.10.0/24".into(),
        }],
        is_dynamic_blocklist: false,
    });
    rs_nat_grp.nat_rules.push(NatRule {
        id: Uuid::parse_str("55555551-0000-4000-8000-000000000001").unwrap(),
        name: "Masq-Group".into(),
        enabled: true,
        priority: 10,
        nat: NatKind::Masquerade {
            out_zone: "wan".into(),
            src: AddressMatch {
                match_kind: AddressMatchKind::GroupRef {
                    group_id: "lan_servers".into(),
                },
                negate: false,
            },
        },
        log: true,
        counter_enabled: true,
    });
    let plan_nat_grp = driver.compile(&rs_nat_grp, &ctx(None)).expect("compile");
    let uci_nat_grp = &plan_nat_grp.rendered_artifacts[0].content;
    assert!(
        !uci_nat_grp.contains("firewall.nm_n_55555551.ipset="),
        "fw4 marca option 'ipset' em config nat como UNSUPPORTED e faz fail-open:\n{uci_nat_grp}"
    );
    if !plan_nat_grp.has_blockers() {
        assert!(
            uci_nat_grp.contains("firewall.nm_n_55555551.log="),
            "nat.log=true foi ignorado em config nat (Masquerade/Snat):\n{uci_nat_grp}"
        );
    }

    // (b) config nat com múltiplos CIDRs inline e negate=true viola De Morgan se dividido em 2 seções.
    let mut rs_nat_neg = CanonicalRuleset::default();
    rs_nat_neg.nat_rules.push(NatRule {
        id: Uuid::parse_str("55555552-0000-4000-8000-000000000002").unwrap(),
        name: "Masq-Neg-Multi".into(),
        enabled: true,
        priority: 10,
        nat: NatKind::Masquerade {
            out_zone: "wan".into(),
            src: AddressMatch {
                match_kind: AddressMatchKind::Inline {
                    entries: vec![
                        AddressEntry::Cidr {
                            cidr: "10.0.1.0/24".into(),
                        },
                        AddressEntry::Cidr {
                            cidr: "10.0.2.0/24".into(),
                        },
                    ],
                },
                negate: true,
            },
        },
        log: false,
        counter_enabled: true,
    });
    let plan_nat_neg = driver.compile(&rs_nat_neg, &ctx(None)).expect("compile");
    assert!(
        plan_nat_neg.has_blockers(),
        "dividir negate=true com 2 CIDRs em 2 secoes config nat (!A OU !B = TUDO) faz fail-open:\n{}",
        plan_nat_neg.rendered_artifacts[0].content
    );

    // (c) PortForward IPv6 com grupo misto v4+v6 DEVE escolher o set _v6, nunca _v4.
    let mut rs_pf_v6 = CanonicalRuleset::default();
    rs_pf_v6.address_groups.push(AddressGroup {
        id: "mixed_ops".into(),
        name: "Mixed Ops".into(),
        description: None,
        entries: vec![
            AddressEntry::Cidr {
                cidr: "10.220.20.0/24".into(),
            },
            AddressEntry::Cidr {
                cidr: "2001:db8:20::/48".into(),
            },
        ],
        is_dynamic_blocklist: false,
    });
    rs_pf_v6.nat_rules.push(NatRule {
        id: Uuid::parse_str("55555553-0000-4000-8000-000000000003").unwrap(),
        name: "PF-IPv6-MixedGroup".into(),
        enabled: true,
        priority: 10,
        nat: NatKind::PortForward {
            src_zone: "wan".into(),
            proto: Protocol::Tcp,
            external_port: PortSpec::Single { port: 8443 },
            internal_ip: "2001:db8:10::10".parse().unwrap(),
            internal_port: Some(PortSpec::Single { port: 443 }),
            dest_zone: Some("lan".into()),
            src_dip: None,
            reflection: false,
            allowed_src: AddressMatch {
                match_kind: AddressMatchKind::GroupRef {
                    group_id: "mixed_ops".into(),
                },
                negate: false,
            },
        },
        log: false,
        counter_enabled: true,
    });
    let plan_pf_v6 = driver.compile(&rs_pf_v6, &ctx(None)).expect("compile");
    let uci_pf_v6 = &plan_pf_v6.rendered_artifacts[0].content;
    assert!(
        uci_pf_v6.contains("set firewall.nm_d_55555553.ipset='nm_s_mixed_ops_v6 src'"),
        "PortForward IPv6 recebeu ipset IPv4 (_v4), fazendo o fw4 descartar o redirect:\n{uci_pf_v6}"
    );
}

#[test]
fn ow06_ip_range_in_ipset_and_parser_import() {
    let driver = OpenwrtFw4Driver;

    // (a) AddressEntry::Range em AddressGroup (ipset match='net'): fw4.parse_ipsetentry
    // gera `<ip>/null` e quebra `fw4 check` com erro de sintaxe nftables!
    let mut rs = CanonicalRuleset::default();
    rs.address_groups.push(AddressGroup {
        id: "dhcp_pool".into(),
        name: "DHCP Pool".into(),
        description: None,
        entries: vec![AddressEntry::Range {
            start: "10.0.0.1".parse().unwrap(),
            end: "10.0.0.10".parse().unwrap(),
        }],
        is_dynamic_blocklist: false,
    });
    let plan = driver.compile(&rs, &ctx(None)).expect("compile");
    let uci = &plan.rendered_artifacts[0].content;
    assert!(
        plan.has_blockers() || !uci.contains("entry='10.0.0.1-10.0.0.10'"),
        "ipset com match='net' e entry='10.0.0.1-10.0.0.10' faz fw4 gerar 10.0.0.1/null e falhar fw4 check:\n{uci}"
    );

    // (b) Parser deve preservar faixa start-end em src_ip (não descartar para Any!).
    let obs = driver
        .parse_observed(&RawObservedSnapshot {
            captured_at: Utc::now(),
            driver: DriverKind::OpenwrtFw4,
            payload: "firewall.r1=rule\nfirewall.r1.src='wan'\nfirewall.r1.src_ip='10.0.0.1-10.0.0.10'\nfirewall.r1.target='ACCEPT'\n".into(),
            auxiliary: BTreeMap::new(),
            environment: TargetEnvironmentMeta::default(),
        })
        .expect("parse range");
    let expected_start: IpAddr = "10.0.0.1".parse().unwrap();
    let expected_end: IpAddr = "10.0.0.10".parse().unwrap();
    assert_eq!(
        obs.canonical.rules[0].src.match_kind,
        AddressMatchKind::Inline {
            entries: vec![AddressEntry::Range {
                start: expected_start,
                end: expected_end,
            }],
        },
        "parse_address_entry descartou range 10.0.0.1-10.0.0.10 para AddressMatchKind::Any (fail-open)"
    );
}

#[test]
fn ow07_commit_confirm_stale_tx_and_loadfile_backup() {
    let tx_id = Uuid::parse_str("77777777-0000-4000-8000-000000000007").unwrap();

    // (a) confirm_remote precisa falhar se `{tx_dir}/pending` já não existir (watchdog já reverteu!).
    let confirm_cmd = build_confirm_command(tx_id);
    assert!(
        confirm_cmd.contains(&format!("[ -f /tmp/nm-fw-tx/{tx_id}/pending ]"))
            || confirm_cmd.contains(&format!("[ ! -f /tmp/nm-fw-tx/{tx_id}/pending ]")),
        "build_confirm_command retorna exit 0 mesmo após watchdog já ter revertido o firewall:\n{confirm_cmd}"
    );
    let rollback_cmd = build_rollback_command(tx_id);
    assert!(
        rollback_cmd.contains("exit 1") || rollback_cmd.contains("NM_ERR:"),
        "build_rollback_command retorna exit 0 mesmo quando firewall.bak não existe:\n{rollback_cmd}"
    );

    // (b) apply com loadfile em /etc/netmonitor/sets/ precisa fazer backup para rollback e limpar tx_dir se fw4 check falhar.
    let apply_cmd = build_apply_command(
        tx_id,
        "set firewall.nm_defaults=defaults\n",
        &[(
            "/etc/netmonitor/sets/nm_s_br_v4.txt".into(),
            "200.0.0.0/24\n".into(),
        )],
        Some(60),
    )
    .expect("build_apply_command");
    let check_pos = apply_cmd.find("fw4 check").expect("fw4 check");
    let mv_pos = apply_cmd
        .find("mv '/etc/netmonitor/sets/nm_s_br_v4.txt.tmp'")
        .unwrap_or(usize::MAX);
    let backs_up_sets = apply_cmd.contains("sets.bak") || apply_cmd.contains("sets/");
    let restores_sets = apply_cmd.contains("sets.bak");
    assert!(
        mv_pos > check_pos || (backs_up_sets && restores_sets),
        "loadfile em /etc/netmonitor/sets é sobrescrito sem backup antes de fw4 check/rollback:\n{apply_cmd}"
    );
}

#[test]
fn ow08_zone_and_group_slug_collision_and_mac_group_semantics() {
    let driver = OpenwrtFw4Driver;

    // (a) Duas zonas customizadas com mesmo prefixo de 15 chars + 2 grupos com mesmo prefixo de 18 chars
    // não podem colidir no mesmo sec_id / nome nem gerar falso drift permanente.
    let mut rs = CanonicalRuleset::default();
    rs.zones.push(FirewallZone {
        id: "vlan_corporativa_01".into(),
        name: "VLAN Corporativa 01".into(),
        interfaces: vec!["eth0.10".into()],
        logical_networks: vec!["vlan10".into()],
        subnets: vec![],
        input: PolicyAction::Drop,
        output: PolicyAction::Accept,
        forward: PolicyAction::Drop,
        masquerade: false,
        mss_clamping: false,
        role: ZoneRole::Lan,
    });
    rs.zones.push(FirewallZone {
        id: "vlan_corporativa_02".into(),
        name: "VLAN Corporativa 02".into(),
        interfaces: vec!["eth0.20".into()],
        logical_networks: vec!["vlan20".into()],
        subnets: vec![],
        input: PolicyAction::Accept,
        output: PolicyAction::Accept,
        forward: PolicyAction::Drop,
        masquerade: false,
        mss_clamping: false,
        role: ZoneRole::Dmz,
    });
    rs.address_groups.push(AddressGroup {
        id: "allowlist_clientes_sp".into(),
        name: "Clientes SP".into(),
        description: None,
        entries: vec![AddressEntry::Cidr {
            cidr: "10.10.0.0/24".into(),
        }],
        is_dynamic_blocklist: false,
    });
    rs.address_groups.push(AddressGroup {
        id: "allowlist_clientes_rj".into(),
        name: "Clientes RJ".into(),
        description: None,
        entries: vec![AddressEntry::Cidr {
            cidr: "10.20.0.0/24".into(),
        }],
        is_dynamic_blocklist: false,
    });

    let plan = driver.compile(&rs, &ctx(None)).expect("compile");
    let uci = &plan.rendered_artifacts[0].content;
    let doc = parse_uci_show(&uci_batch_to_uci_show(uci));

    let zone_secs: Vec<_> = doc
        .sections
        .iter()
        .filter(|s| s.section_type == "zone")
        .collect();
    assert_eq!(
        zone_secs.len(),
        2,
        "colisão de slug sobrescreveu uma das zonas customizadas:\n{uci}"
    );
    let ipset_secs: Vec<_> = doc
        .sections
        .iter()
        .filter(|s| s.section_type == "ipset" && s.id.starts_with("nm_s_"))
        .collect();
    assert_eq!(
        ipset_secs.len(),
        2,
        "colisão de slug sobrescreveu um dos AddressGroups:\n{uci}"
    );

    let obs = driver
        .parse_observed(&RawObservedSnapshot {
            captured_at: Utc::now(),
            driver: DriverKind::OpenwrtFw4,
            payload: uci_batch_to_uci_show(uci),
            auxiliary: BTreeMap::new(),
            environment: TargetEnvironmentMeta::default(),
        })
        .expect("parse observed");
    assert_eq!(
        obs.state_hash, plan.desired_hash,
        "colisão de slug causou falso drift permanente (observed != desired)"
    );

    // (b) Grupo misto IPv4+MAC referenciado por regra não pode descartar silenciosamente as entradas MAC.
    let mut rs_mac = CanonicalRuleset::default();
    rs_mac.address_groups.push(AddressGroup {
        id: "trusted_devs".into(),
        name: "Trusted".into(),
        description: None,
        entries: vec![
            AddressEntry::Ip {
                ip: "10.0.0.10".parse().unwrap(),
            },
            AddressEntry::Mac {
                mac: "aa:bb:cc:dd:ee:ff".into(),
            },
        ],
        is_dynamic_blocklist: false,
    });
    let mut r_mac = base_rule(
        Uuid::parse_str("88888888-0000-4000-8000-000000000008").unwrap(),
        "Allow-Trusted",
    );
    r_mac.family = IpFamily::Any;
    r_mac.src = AddressMatch {
        match_kind: AddressMatchKind::GroupRef {
            group_id: "trusted_devs".into(),
        },
        negate: false,
    };
    rs_mac.rules.push(r_mac);
    let plan_mac = driver.compile(&rs_mac, &ctx(None)).expect("compile");
    let uci_mac = &plan_mac.rendered_artifacts[0].content;
    assert!(
        plan_mac.has_blockers()
            || uci_mac.contains("nm_s_trusted_devs_mac src")
            || uci_mac.contains("src_mac='aa:bb:cc:dd:ee:ff'"),
        "entradas MAC de grupo misto IPv4+MAC nunca são referenciadas por nenhuma regra:\n{uci_mac}"
    );
}

#[test]
fn ow09_import_real_configs_guard_duplication_weekdays_direction_and_space_lists() {
    let driver = OpenwrtFw4Driver;

    // (a) Reimportar roteador já gerenciado com nm_g_ssh/nm_g_mgmt_out não pode duplicá-los em nm_r_*.
    let managed_uci = "\
firewall.nm_defaults=defaults
firewall.nm_defaults.input='REJECT'
firewall.nm_defaults.output='ACCEPT'
firewall.nm_defaults.forward='REJECT'
firewall.nm_z_wan=zone
firewall.nm_z_wan.name='wan'
firewall.nm_z_wan.network='wan'
firewall.nm_g_ssh=rule
firewall.nm_g_ssh.name='nm:guard:ssh Acesso gerencia SSH'
firewall.nm_g_ssh.src='*'
firewall.nm_g_ssh.proto='tcp'
firewall.nm_g_ssh.dest_port='22'
firewall.nm_g_ssh.target='ACCEPT'
";
    let obs_managed = driver
        .parse_observed(&RawObservedSnapshot {
            captured_at: Utc::now(),
            driver: DriverKind::OpenwrtFw4,
            payload: managed_uci.into(),
            auxiliary: BTreeMap::new(),
            environment: TargetEnvironmentMeta::default(),
        })
        .expect("parse managed");
    let report_managed = driver
        .import_ruleset(
            &obs_managed,
            &ImportOptions {
                include_unmanaged_rules: true,
                preserve_existing_zones: true,
                management_guard_cidrs: vec!["10.220.10.0/24".into()],
            },
        )
        .expect("import managed");
    let recompiled = driver
        .compile(&report_managed.canonical, &ctx(Some(obs_managed)))
        .expect("recompile");
    let uci_recompiled = &recompiled.rendered_artifacts[0].content;
    let doc_recompiled = parse_uci_show(&uci_batch_to_uci_show(uci_recompiled));
    let user_rules_for_ssh: Vec<_> = doc_recompiled
        .sections
        .iter()
        .filter(|s| {
            s.section_type == "rule"
                && s.id.starts_with("nm_r_")
                && !s.id.starts_with("nm_r_qblock_")
                && s.option("name").is_some_and(|n| n.contains("nm:guard:ssh"))
        })
        .collect();
    assert!(
        user_rules_for_ssh.is_empty(),
        "reimportação duplicou nm_g_ssh como regra de usuário permanente nm_r_*:\n{uci_recompiled}"
    );

    // (b)-(e) Config real OpenWrt: weekdays por extenso, regra sem src/dest (= output),
    // option src_ip com múltiplos IPs separados por espaço, e src_port não classificado como Exact.
    let real_uci = "\
firewall.r_sched=rule
firewall.r_sched.name='Horario-Comercial'
firewall.r_sched.src='lan'
firewall.r_sched.dest='wan'
firewall.r_sched.proto='tcp'
firewall.r_sched.dest_port='443'
firewall.r_sched.start_time='08:00:00'
firewall.r_sched.stop_time='18:00:00'
firewall.r_sched.weekdays='Monday Tuesday'
firewall.r_sched.target='ACCEPT'
firewall.r_out=rule
firewall.r_out.name='Router-Outbound'
firewall.r_out.proto='tcp'
firewall.r_out.dest_port='443'
firewall.r_out.target='ACCEPT'
firewall.r_space=rule
firewall.r_space.name='Space-Separated-Src'
firewall.r_space.src='wan'
firewall.r_space.proto='tcp'
firewall.r_space.dest_port='8080'
firewall.r_space.src_ip='10.0.0.1 10.0.0.2'
firewall.r_space.target='ACCEPT'
firewall.r_srcport=rule
firewall.r_srcport.name='Allow-DHCPv6-Strict'
firewall.r_srcport.src='wan'
firewall.r_srcport.proto='udp'
firewall.r_srcport.src_port='547'
firewall.r_srcport.dest_port='546'
firewall.r_srcport.target='ACCEPT'
";
    let obs_real = driver
        .parse_observed(&RawObservedSnapshot {
            captured_at: Utc::now(),
            driver: DriverKind::OpenwrtFw4,
            payload: real_uci.into(),
            auxiliary: BTreeMap::new(),
            environment: TargetEnvironmentMeta::default(),
        })
        .expect("parse real");

    // (b) weekdays por extenso
    let r_sched = obs_real
        .canonical
        .rules
        .iter()
        .find(|r| r.name == "Horario-Comercial")
        .expect("r_sched");
    assert_eq!(
        r_sched.schedule.as_ref().map(|s| s.weekdays.clone()),
        Some(vec![Weekday::Mon, Weekday::Tue]),
        "parser descartou weekdays por extenso ('Monday Tuesday')"
    );

    // (c) regra sem src nem dest -> Output
    let r_out = obs_real
        .canonical
        .rules
        .iter()
        .find(|r| r.name == "Router-Outbound")
        .expect("r_out");
    assert_eq!(
        r_out.direction,
        RuleDirection::Output,
        "regra sem src nem dest no fw4 é chain output, não Input"
    );

    // (d) option src_ip='10.0.0.1 10.0.0.2' (separado por espaço)
    let r_space = obs_real
        .canonical
        .rules
        .iter()
        .find(|r| r.name == "Space-Separated-Src")
        .expect("r_space");
    assert_eq!(
        r_space.src.match_kind,
        AddressMatchKind::Inline {
            entries: vec![
                AddressEntry::Ip {
                    ip: "10.0.0.1".parse().unwrap(),
                },
                AddressEntry::Ip {
                    ip: "10.0.0.2".parse().unwrap(),
                },
            ],
        },
        "option src_ip com múltiplos IPs separados por espaço foi descartada para Any (fail-open)"
    );

    // (e) src_port não pode ser reportado como ImportFidelity::Exact se não for modelado
    let report_real = driver
        .import_ruleset(
            &obs_real,
            &ImportOptions {
                include_unmanaged_rules: true,
                preserve_existing_zones: true,
                management_guard_cidrs: vec![],
            },
        )
        .expect("import real");
    let srcport_item = report_real
        .items
        .iter()
        .find(|i| i.label == "Allow-DHCPv6-Strict")
        .expect("item src_port");
    assert!(
        !matches!(srcport_item.fidelity, ImportFidelity::Exact),
        "regra com option src_port foi descartada silenciosamente mas classificada como Exact"
    );
}

#[test]
fn ow03b_negated_multi_port_prefixes_every_port_and_roundtrips() {
    let driver = OpenwrtFw4Driver;
    let mut rs = CanonicalRuleset::default();
    let mut r = base_rule(
        Uuid::parse_str("33333335-0000-4000-8000-000000000005").unwrap(),
        "Drop-Non-Web",
    );
    r.action = RuleAction::Drop;
    r.service = ServiceMatch {
        match_kind: ServiceMatchKind::Inline {
            entries: vec![ServiceEntry {
                protocol: Protocol::Tcp,
                ports: vec![
                    PortSpec::Single { port: 80 },
                    PortSpec::Single { port: 443 },
                ],
                icmp_types: vec![],
            }],
        },
        negate: true,
    };
    rs.rules.push(r);

    let plan = driver.compile(&rs, &ctx(None)).expect("compile");
    let uci = &plan.rendered_artifacts[0].content;
    assert!(
        uci.contains("dest_port='!80 !443'"),
        "fw4.uc trata '!80 443' como dports_neg=[80] e dports_pos=[443]; cada porta precisa de '!':\n{uci}"
    );

    let obs = driver
        .parse_observed(&RawObservedSnapshot {
            captured_at: Utc::now(),
            driver: DriverKind::OpenwrtFw4,
            payload: uci_batch_to_uci_show(uci),
            auxiliary: BTreeMap::new(),
            environment: TargetEnvironmentMeta::default(),
        })
        .expect("parse");
    let parsed = obs
        .canonical
        .rules
        .iter()
        .find(|r| r.name.contains("Drop-Non-Web"))
        .expect("parsed rule");
    assert!(parsed.service.negate);
    let ServiceMatchKind::Inline { entries } = &parsed.service.match_kind else {
        panic!("expected inline service");
    };
    assert_eq!(
        entries[0].ports,
        vec![
            PortSpec::Single { port: 80 },
            PortSpec::Single { port: 443 },
        ],
        "parser perdeu a 2ª porta em dest_port='!80 !443'"
    );
}

#[test]
fn ow06b_port_forward_multi_allowed_src_with_range_decomposes_to_cidrs() {
    let driver = OpenwrtFw4Driver;
    let mut rs = CanonicalRuleset::default();
    rs.nat_rules.push(NatRule {
        id: Uuid::parse_str("66666662-0000-4000-8000-000000000002").unwrap(),
        name: "PF-Range-Multi".into(),
        enabled: true,
        priority: 10,
        nat: NatKind::PortForward {
            src_zone: "wan".into(),
            proto: Protocol::Tcp,
            external_port: PortSpec::Single { port: 8443 },
            internal_ip: "10.220.10.10".parse().unwrap(),
            internal_port: Some(PortSpec::Single { port: 8080 }),
            dest_zone: Some("lan".into()),
            src_dip: None,
            reflection: false,
            allowed_src: AddressMatch {
                match_kind: AddressMatchKind::Inline {
                    entries: vec![
                        AddressEntry::Range {
                            start: "10.0.0.1".parse().unwrap(),
                            end: "10.0.0.10".parse().unwrap(),
                        },
                        AddressEntry::Cidr {
                            cidr: "198.51.100.0/24".into(),
                        },
                    ],
                },
                negate: false,
            },
        },
        log: false,
        counter_enabled: true,
    });

    let plan = driver.compile(&rs, &ctx(None)).expect("compile");
    let uci = &plan.rendered_artifacts[0].content;
    assert!(
        plan.has_blockers() || !uci.contains("entry='10.0.0.1-10.0.0.10'"),
        "PortForward multi-origem ainda grava '10.0.0.1-10.0.0.10' cru no ipset nm_s_nat_* (gera 10.0.0.1/null no fw4):\n{uci}"
    );
}

#[test]
fn ow08b_mac_group_rule_with_ipv6_must_not_reference_ipv4_only_mac_ipset() {
    let driver = OpenwrtFw4Driver;
    let mut rs = CanonicalRuleset::default();
    rs.address_groups.push(AddressGroup {
        id: "mac_only".into(),
        name: "MAC Only".into(),
        description: None,
        entries: vec![AddressEntry::Mac {
            mac: "aa:bb:cc:dd:ee:ff".into(),
        }],
        is_dynamic_blocklist: false,
    });
    let mut r = base_rule(
        Uuid::parse_str("88888882-0000-4000-8000-000000000002").unwrap(),
        "Drop-Mac-V6",
    );
    r.family = IpFamily::Ipv6;
    r.action = RuleAction::Drop;
    r.src = AddressMatch {
        match_kind: AddressMatchKind::GroupRef {
            group_id: "mac_only".into(),
        },
        negate: false,
    };
    rs.rules.push(r);

    let plan = driver.compile(&rs, &ctx(None)).expect("compile");
    let uci = &plan.rendered_artifacts[0].content;
    let doc = parse_uci_show(&uci_batch_to_uci_show(uci));
    let rule_sec = doc.find_by_id("nm_r_88888882");
    if let Some(sec) = rule_sec {
        if let Some(ipset_ref) = sec.option("ipset") {
            let set_name = ipset_ref
                .trim_start_matches('!')
                .split_whitespace()
                .next()
                .unwrap_or("");
            let ipset_sec = doc.find_by_id(set_name).expect("referenced ipset");
            assert_eq!(
                ipset_sec.option("family"),
                Some("ipv6"),
                "regra family='ipv6' referencia ipset MAC com family='ipv4' (fw4 descarta a regra inteira!):\n{uci}"
            );
        } else {
            assert!(
                !sec.list_values("src_mac").is_empty(),
                "regra MAC IPv6 precisa usar list src_mac ou ipset ipv6:\n{uci}"
            );
        }
    } else {
        assert!(
            plan.has_blockers(),
            "regra MAC IPv6 sumiu sem blocker:\n{uci}"
        );
    }
}
