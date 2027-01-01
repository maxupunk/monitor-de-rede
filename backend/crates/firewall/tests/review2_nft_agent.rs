//! Testes independentes da Revisão 2 (`@rev-nft-agent`) cobrindo:
//! - `drivers/nftables/**`
//! - `agent/**`
//! - `driver/{diff,hash,registry}.rs`
//!
//! Cada teste afirma o comportamento CORRETO esperado para um bug real encontrado
//! na auditoria. Enquanto o bug existir, o teste falha; após a correção pelo
//! `@fix-drivers`, deve passar.

use std::{
    collections::BTreeMap,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    sync::{Arc, Mutex as StdMutex},
};

use chrono::{TimeZone, Utc};
use netmonitor_firewall::{
    agent::{
        nft_runner::NftRunner,
        scope::validate_nft_script_scope,
        traffic_sampler::{AgentFirewallTrafficSample, ConntrackEntrySample, TrafficDeltaTracker},
        watchdog::CommitConfirmManager,
    },
    driver::{
        CompileContext, FirewallDriver, ImportFidelity, ImportOptions, ObservedState,
        RawObservedSnapshot, TargetEnvironmentMeta,
    },
    drivers::nftables::{
        import::import_from_observed,
        parser::{compute_managed_state_hash, parse_nft_json},
        DebianNftablesDriver,
    },
    model::{
        AddressEntry, AddressGroup, AddressMatch, AddressMatchKind, CanonicalRuleset,
        CoexistenceMode, DriverKind, FirewallRule, FirewallZone, IpFamily, LogOptions, NatKind,
        NatRule, PolicyAction, PortSpec, Protocol, QuickBlockDirection, RejectWith, RuleAction,
        RuleDirection, RuleOrigin, ServiceEntry, ServiceMatch, ServiceMatchKind, ZoneRole,
    },
};
use uuid::Uuid;

fn ctx_with_meta(
    mut meta: TargetEnvironmentMeta,
    observed: Option<ObservedState>,
) -> CompileContext {
    meta.target_id = 1;
    meta.target_name = "srv-debian-rev2".into();
    meta.has_cap_net_admin = true;
    meta.firewall_backend_version = Some("1.0.6".into());
    meta.ipv6_enabled = true;
    CompileContext {
        now: Utc.with_ymd_and_hms(2026, 12, 31, 12, 0, 0).unwrap(),
        target_meta: meta,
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
        family: IpFamily::Any,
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

fn wan_and_lan_zones() -> Vec<FirewallZone> {
    vec![
        FirewallZone {
            id: "wan".into(),
            name: "WAN".into(),
            interfaces: vec!["eth0".into()],
            logical_networks: vec![],
            subnets: vec![],
            input: PolicyAction::Drop,
            output: PolicyAction::Accept,
            forward: PolicyAction::Drop,
            masquerade: true,
            mss_clamping: false,
            role: ZoneRole::Wan,
        },
        FirewallZone {
            id: "lan".into(),
            name: "LAN".into(),
            interfaces: vec!["eth1".into()],
            logical_networks: vec![],
            subnets: vec!["10.20.0.0/24".into()],
            input: PolicyAction::Accept,
            output: PolicyAction::Accept,
            forward: PolicyAction::Accept,
            masquerade: false,
            mss_clamping: false,
            role: ZoneRole::Lan,
        },
    ]
}

/// NFT-01: nftables (Debian 11/12/13) rejeita wildcards de interface (`*`) dentro de
/// sets anônimos (`iifname { "docker0", "br-*" }`). Tanto a coexistência Docker quanto
/// zonas com wildcards devem emitir regras separadas (ou nunca misturar `*` em `{ ... }`).
#[test]
fn nft01_docker_and_zone_wildcards_not_in_anonymous_ifname_set() {
    let mut rs = CanonicalRuleset::default();
    rs.zones.push(FirewallZone {
        id: "vpn_dyn".into(),
        name: "VPN Dinâmica".into(),
        interfaces: vec!["eth2".into(), "wg*".into()],
        logical_networks: vec![],
        subnets: vec![],
        input: PolicyAction::Accept,
        output: PolicyAction::Accept,
        forward: PolicyAction::Drop,
        masquerade: false,
        mss_clamping: false,
        role: ZoneRole::Vpn,
    });

    let meta = TargetEnvironmentMeta {
        docker_detected: true,
        ..Default::default()
    };
    let plan = DebianNftablesDriver
        .compile(&rs, &ctx_with_meta(meta, None))
        .expect("compile");
    let script = &plan.rendered_artifacts[0].content;

    for line in script.lines() {
        let trimmed = line.trim();
        if (trimmed.contains("iifname {") || trimmed.contains("oifname {")) && trimmed.contains('*')
        {
            panic!(
                "NFT-01: wildcard de interface dentro de set anônimo é inválido no nftables:\n  {trimmed}\n\nScript completo:\n{script}"
            );
        }
    }
    assert!(
        script.contains("iifname \"br-*\"") && script.contains("oifname \"br-*\""),
        "coexistência Docker deve preservar br-* como regra individual:\n{script}"
    );
}

/// NFT-02:
/// (a) `PortForward` com `Protocol::TcpUdp` + `internal_port` não pode emitir
///     `meta l4proto { tcp, udp } th dport ... dnat ip to <ip>:<port>` (erro no nftables:
///     "Transport protocol mapping is only valid after transport protocol match").
/// (b) `RejectWith::TcpReset` sem match TCP explícito também falha no `nft -c -f`.
#[test]
fn nft02_port_forward_tcp_udp_and_reject_tcp_reset_valid_syntax() {
    let rs = CanonicalRuleset {
        zones: wan_and_lan_zones(),
        nat_rules: vec![NatRule {
            id: Uuid::from_u128(0x0202_0001),
            name: "DNS/Game TCP+UDP".into(),
            enabled: true,
            priority: 10,
            nat: NatKind::PortForward {
                src_zone: "wan".into(),
                proto: Protocol::TcpUdp,
                external_port: PortSpec::Single { port: 8443 },
                internal_ip: IpAddr::V4(Ipv4Addr::new(10, 20, 0, 50)),
                internal_port: Some(PortSpec::Single { port: 443 }),
                dest_zone: Some("lan".into()),
                src_dip: None,
                reflection: false,
                allowed_src: AddressMatch::default(),
            },
            log: false,
            counter_enabled: true,
        }],
        ..Default::default()
    };

    let plan = DebianNftablesDriver
        .compile(&rs, &ctx_with_meta(TargetEnvironmentMeta::default(), None))
        .expect("compile");
    let script = &plan.rendered_artifacts[0].content;

    assert!(
        !script.contains("meta l4proto { tcp, udp } th dport 8443 counter dnat"),
        "NFT-02(a): dnat com porta após `meta l4proto {{ tcp, udp }}` é inválido no nftables:\n{script}"
    );
    assert!(
        script.contains("tcp dport 8443") && script.contains("udp dport 8443"),
        "NFT-02(a): PortForward TcpUdp deve desdobrar em regras tcp e udp separadas:\n{script}"
    );

    // (b) RejectWith::TcpReset em regra UDP ou Any
    let mut rs_rej = CanonicalRuleset::default();
    let mut r = base_rule(Uuid::from_u128(0x0202_0002), "reject-udp-rst");
    r.service = ServiceMatch {
        match_kind: ServiceMatchKind::Inline {
            entries: vec![ServiceEntry {
                protocol: Protocol::Udp,
                ports: vec![PortSpec::Single { port: 53 }],
                icmp_types: vec![],
            }],
        },
        negate: false,
    };
    r.action = RuleAction::Reject {
        with: Some(RejectWith::TcpReset),
    };
    rs_rej.rules.push(r);

    let plan_rej = DebianNftablesDriver
        .compile(
            &rs_rej,
            &ctx_with_meta(TargetEnvironmentMeta::default(), None),
        )
        .expect("compile");
    let script_rej = &plan_rej.rendered_artifacts[0].content;
    assert!(
        plan_rej.has_blockers() || !script_rej.contains("udp dport 53 counter reject with tcp reset"),
        "NFT-02(b): `udp dport 53 ... reject with tcp reset` é inválido no nftables e deveria gerar blocker ou não emitir tcp reset em UDP:\n{script_rej}"
    );
}

/// NFT-03:
/// (a) `Protocol::Icmp` (IPv4) não pode ser combinado com `ip6 saddr` ou `meta nfproto ipv6`
///     (nem `Protocol::Icmpv6` com `ip saddr` / `meta nfproto ipv4`) — `nft` falha com
///     "conflicting protocols specified".
/// (b) Regra com `family: Ipv4` e filtro MAC (`ether saddr`) não pode omitir `meta nfproto ipv4`.
#[test]
fn nft03_no_conflicting_ip_icmp_protocols_and_mac_keeps_family() {
    let mut rs = CanonicalRuleset::default();
    rs.address_groups.push(AddressGroup {
        id: "dual_stack".into(),
        name: "Dual Stack".into(),
        description: None,
        entries: vec![
            AddressEntry::Cidr {
                cidr: "10.0.0.0/24".into(),
            },
            AddressEntry::Cidr {
                cidr: "2001:db8::/32".into(),
            },
        ],
        is_dynamic_blocklist: false,
    });

    let mut r_icmp = base_rule(Uuid::from_u128(0x0303_0001), "allow-icmp-dual");
    r_icmp.src = AddressMatch {
        match_kind: AddressMatchKind::GroupRef {
            group_id: "dual_stack".into(),
        },
        negate: false,
    };
    r_icmp.service = ServiceMatch {
        match_kind: ServiceMatchKind::Inline {
            entries: vec![ServiceEntry {
                protocol: Protocol::Icmp,
                ports: vec![],
                icmp_types: vec!["echo-request".into()],
            }],
        },
        negate: false,
    };
    rs.rules.push(r_icmp);

    let mut r_mac_v4 = base_rule(Uuid::from_u128(0x0303_0002), "mac-only-v4");
    r_mac_v4.family = IpFamily::Ipv4;
    r_mac_v4.src = AddressMatch {
        match_kind: AddressMatchKind::Inline {
            entries: vec![AddressEntry::Mac {
                mac: "aa:bb:cc:dd:ee:ff".into(),
            }],
        },
        negate: false,
    };
    rs.rules.push(r_mac_v4);

    let plan = DebianNftablesDriver
        .compile(&rs, &ctx_with_meta(TargetEnvironmentMeta::default(), None))
        .expect("compile");
    let script = &plan.rendered_artifacts[0].content;

    assert!(
        !script.contains("ip6 saddr @nm_grp_dual_stack_v6 ip protocol icmp"),
        "NFT-03(a): gerou combinação inválida `ip6 saddr ... ip protocol icmp`:\n{script}"
    );
    let mac_line = script
        .lines()
        .find(|l| l.contains("aa:bb:cc:dd:ee:ff"))
        .expect("regra MAC emitida");
    assert!(
        mac_line.contains("meta nfproto ipv4"),
        "NFT-03(b): regra MAC com family=Ipv4 omitiu `meta nfproto ipv4` (vazou para IPv6):\n  {mac_line}"
    );
}

/// NFT-04: NAT reflection/hairpin em `postrouting` precisa restringir a origem à zona interna
/// (`iifname` da zona interna e/ou `ip saddr <subnets>`), caso contrário faz MASQUERADE
/// de todo tráfego WAN→LAN após o DNAT, apagando o IP real de clientes externos.
#[test]
fn nft04_hairpin_snat_scopes_to_internal_origin() {
    let rs = CanonicalRuleset {
        zones: wan_and_lan_zones(),
        nat_rules: vec![NatRule {
            id: Uuid::from_u128(0x0404_0001),
            name: "Web interno".into(),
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
        }],
        ..Default::default()
    };

    let plan = DebianNftablesDriver
        .compile(&rs, &ctx_with_meta(TargetEnvironmentMeta::default(), None))
        .expect("compile");
    let script = &plan.rendered_artifacts[0].content;

    let hairpin_snat = script
        .lines()
        .find(|l| l.contains("nm:nat_hairpin_snat:"))
        .expect("hairpin snat");
    assert!(
        hairpin_snat.contains("iifname") || hairpin_snat.contains("ip saddr"),
        "NFT-04: hairpin SNAT sem filtro de origem interna faz masquerade de TODO tráfego WAN->LAN:\n  {hairpin_snat}"
    );
}

/// NFT-05: Importação e reconstrução `nftables` NUNCA podem fazer fail-open descartando
/// predicados (`iifname`, `ip protocol esp/icmp`, `ether saddr`, `range`, `@nm_svc_*`)
/// nem inverter `!=` para `negate: false`.
#[test]
fn nft05_import_and_reconstruct_never_fail_open_or_flip_negate() {
    let payload = serde_json::json!({
        "nftables": [
            {"metainfo": {"version": "1.0.6", "json_schema_version": 1}},
            // 1) Regras UFW restritas que NÃO podem virar ACCEPT ALL
            {"table": {"family": "ip", "name": "filter"}},
            {"chain": {"family": "ip", "table": "filter", "name": "ufw-user-input"}},
            {"rule": {
                "family": "ip", "table": "filter", "chain": "ufw-user-input",
                "expr": [
                    {"match": {"op": "==", "left": {"meta": {"key": "iifname"}}, "right": "wg0"}},
                    {"accept": null}
                ]
            }},
            {"rule": {
                "family": "ip", "table": "filter", "chain": "ufw-user-input",
                "expr": [
                    {"match": {"op": "==", "left": {"payload": {"protocol": "ip", "field": "protocol"}}, "right": "esp"}},
                    {"accept": null}
                ]
            }},
            {"rule": {
                "family": "ip", "table": "filter", "chain": "ufw-user-input",
                "expr": [
                    {"match": {"op": "!=", "left": {"payload": {"protocol": "tcp", "field": "dport"}}, "right": 22}},
                    {"drop": null}
                ]
            }},
            // 2) Tabela gerenciada própria com set de serviço `@nm_svc_web_tcp`
            {"table": {"family": "inet", "name": "netmonitor_fw"}},
            {"set": {
                "family": "inet", "table": "netmonitor_fw", "name": "nm_svc_web_tcp",
                "type": "inet_service",
                "elem": [80, 443]
            }},
            {"chain": {"family": "inet", "table": "netmonitor_fw", "name": "input", "type": "filter", "hook": "input", "prio": 0, "policy": "drop"}},
            {"rule": {
                "family": "inet", "table": "netmonitor_fw", "chain": "input",
                "comment": "nm:11111111-0000-4000-8000-000000000001",
                "expr": [
                    {"match": {"op": "==", "left": {"payload": {"protocol": "tcp", "field": "dport"}}, "right": "@nm_svc_web_tcp"}},
                    {"counter": {"packets": 1, "bytes": 60}},
                    {"accept": null}
                ]
            }}
        ]
    })
    .to_string();

    let obs = DebianNftablesDriver
        .parse_observed(&RawObservedSnapshot {
            captured_at: Utc::now(),
            driver: DriverKind::DebianNftables,
            payload,
            auxiliary: BTreeMap::new(),
            environment: TargetEnvironmentMeta {
                ipv6_enabled: true,
                ..Default::default()
            },
        })
        .expect("parse_observed");

    let report = import_from_observed(
        &obs,
        &ImportOptions {
            include_unmanaged_rules: true,
            preserve_existing_zones: true,
            management_guard_cidrs: vec![],
        },
    )
    .expect("import");

    // (a) A regra gerenciada com `@nm_svc_web_tcp` NÃO pode degradar para ServiceMatch::Any!
    let managed = report
        .canonical
        .rules
        .iter()
        .find(|r| r.id == Uuid::parse_str("11111111-0000-4000-8000-000000000001").unwrap())
        .expect("regra gerenciada");
    assert!(
        !matches!(managed.service.match_kind, ServiceMatchKind::Any),
        "NFT-05(b): regra gerenciada com @nm_svc_web_tcp degradou para ServiceMatch::Any (ACCEPT ALL PORTS): {managed:?}"
    );

    // (b) Nenhuma regra importada de `iifname "wg0" accept` ou `ip protocol esp accept` pode virar
    //     ACCEPT sem restrição de zona/origem/serviço!
    let wide_open_accept = report.canonical.rules.iter().find(|r| {
        r.action == RuleAction::Accept
            && r.src_zone.is_none()
            && matches!(r.src.match_kind, AddressMatchKind::Any)
            && matches!(r.dest.match_kind, AddressMatchKind::Any)
            && matches!(r.service.match_kind, ServiceMatchKind::Any)
    });
    assert!(
        wide_open_accept.is_none(),
        "NFT-05(a): importação converteu regra restrita (iifname wg0 / proto esp) em ACCEPT ANY aberto para a Internet: {wide_open_accept:?}"
    );
    assert!(
        report
            .items
            .iter()
            .any(|i| matches!(i.fidelity, ImportFidelity::UnsupportedRaw { .. })),
        "NFT-05(a): regras com predicados não modelados (iifname/esp) devem ser reportadas como UnsupportedRaw"
    );

    // (c) `tcp dport != 22 drop` não pode virar `tcp dport 22 drop` (`negate: false`)!
    if let Some(drop_22) = report
        .canonical
        .rules
        .iter()
        .find(|r| r.action == RuleAction::Drop)
    {
        assert!(
            drop_22.service.negate,
            "NFT-05(c): regra `tcp dport != 22 drop` perdeu `negate: true` (inverteu semântica para bloquear SSH): {drop_22:?}"
        );
    }
}

/// NFT-06: Zonas, grupos de endereço e grupos de serviço com IDs distintos que sanitizam
/// para o mesmo slug (ex.: `allow-admins` vs `allow_admins`, ou prefixo > 24 chars) NÃO
/// podem colidir gerando sets/chains duplicados no mesmo script nftables.
#[test]
fn nft06_distinct_ids_with_same_slug_never_collide() {
    let rs = CanonicalRuleset {
        address_groups: vec![
            AddressGroup {
                id: "clientes_corporativos_sp_01".into(),
                name: "Clientes SP 01".into(),
                description: None,
                entries: vec![AddressEntry::Ip {
                    ip: IpAddr::V4(Ipv4Addr::new(10, 1, 0, 1)),
                }],
                is_dynamic_blocklist: false,
            },
            AddressGroup {
                id: "clientes_corporativos_sp_02".into(),
                name: "Clientes SP 02".into(),
                description: None,
                entries: vec![AddressEntry::Ip {
                    ip: IpAddr::V4(Ipv4Addr::new(10, 2, 0, 2)),
                }],
                is_dynamic_blocklist: false,
            },
        ],
        zones: vec![
            FirewallZone {
                id: "lan-corp".into(),
                name: "LAN Corp".into(),
                interfaces: vec!["eth1".into()],
                logical_networks: vec![],
                subnets: vec![],
                input: PolicyAction::Accept,
                output: PolicyAction::Accept,
                forward: PolicyAction::Drop,
                masquerade: false,
                mss_clamping: false,
                role: ZoneRole::Lan,
            },
            FirewallZone {
                id: "lan_corp".into(),
                name: "LAN Corp 2".into(),
                interfaces: vec!["eth2".into()],
                logical_networks: vec![],
                subnets: vec![],
                input: PolicyAction::Drop,
                output: PolicyAction::Accept,
                forward: PolicyAction::Drop,
                masquerade: false,
                mss_clamping: false,
                role: ZoneRole::Dmz,
            },
        ],
        ..Default::default()
    };

    let plan = DebianNftablesDriver
        .compile(&rs, &ctx_with_meta(TargetEnvironmentMeta::default(), None))
        .expect("compile");
    let script = &plan.rendered_artifacts[0].content;

    let set_defs: Vec<&str> = script
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with("set nm_grp_"))
        .collect();
    let unique_sets: std::collections::HashSet<&str> = set_defs.iter().copied().collect();
    assert_eq!(
        set_defs.len(),
        unique_sets.len(),
        "NFT-06: grupos distintos colidiram no mesmo nome de set:\n{set_defs:?}"
    );

    let chain_defs: Vec<&str> = script
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with("chain zone_") && l.ends_with("_in {"))
        .collect();
    let unique_chains: std::collections::HashSet<&str> = chain_defs.iter().copied().collect();
    assert_eq!(
        chain_defs.len(),
        unique_chains.len(),
        "NFT-06: zonas distintas colidiram no mesmo nome de chain:\n{chain_defs:?}"
    );
}

/// NFT-07: Regra referenciando `src_zone` ou `dest_zone` inexistente NÃO pode fazer
/// fail-open caindo em `global_in_rules`/`global_fwd_rules` (todas as interfaces, incl. WAN).
#[test]
fn nft07_unknown_zone_ref_does_not_fail_open() {
    let mut r = base_rule(Uuid::from_u128(0x0707_0001), "allow-db-from-mgmt");
    r.direction = RuleDirection::Input;
    r.src_zone = Some("zona_que_nao_existe".into());
    r.service = ServiceMatch {
        match_kind: ServiceMatchKind::Inline {
            entries: vec![ServiceEntry {
                protocol: Protocol::Tcp,
                ports: vec![PortSpec::Single { port: 5432 }],
                icmp_types: vec![],
            }],
        },
        negate: false,
    };
    let rs = CanonicalRuleset {
        zones: wan_and_lan_zones(),
        rules: vec![r],
        ..Default::default()
    };

    let plan = DebianNftablesDriver
        .compile(&rs, &ctx_with_meta(TargetEnvironmentMeta::default(), None))
        .expect("compile");
    let script = &plan.rendered_artifacts[0].content;

    assert!(
        plan.has_blockers(),
        "NFT-07: src_zone inexistente deve gerar blocker (não vazar regra para chain input global):\n{script}"
    );
    assert!(
        !script.contains("tcp dport 5432 counter accept"),
        "NFT-07: regra com src_zone inexistente vazou sem filtro de interface em chain input:\n{script}"
    );
}

/// NFT-08: `validate_nft_script_scope` não pode aceitar diretivas proibidas (`define`,
/// `redefine`, `undefine`, `delete`) colocadas na mesma linha após `{}` dentro do bloco
/// da tabela sem ponto-e-vírgula.
#[test]
fn nft08_scope_rejects_inline_brace_followed_by_forbidden_directive() {
    let vectors = [
        "table inet netmonitor_fw {\n    chain management_guard_in {\n    }\n    chain management_guard_out {\n    }\n    chain c {} define x = 1\n}\n",
        "table inet netmonitor_fw {\n    chain management_guard_in {\n    }\n    chain management_guard_out {\n    }\n    chain c {} redefine x = 1\n}\n",
        "table inet netmonitor_fw {\n    chain management_guard_in {\n    }\n    chain management_guard_out {\n    }\n    chain c { define x = 1 }\n}\n",
        "table inet netmonitor_fw {\n    chain management_guard_in {\n    }\n    chain management_guard_out {\n    }\n    chain c {} delete table ip filter\n}\n",
    ];
    for script in vectors {
        let res = validate_nft_script_scope(script, true);
        assert!(
            res.is_err(),
            "NFT-08: scope.rs aceitou diretiva proibida após chave na mesma linha:\n{script}"
        );
    }
}

/// NFT-09:
/// (a) Se `persist_script` falhar durante `confirm()` (ex.: agente systemd não-root com
///     `CAP_NET_ADMIN` sem escrita em `/etc/nftables.d/`), o agente NÃO pode ficar travado
///     com `pending.json` órfão e watchdog morto (que bloqueia futuros `apply` e reverte
///     o firewall no próximo boot).
/// (b) Se a tabela `inet netmonitor_fw` não existia antes do 1º `apply`, o `rollback` não
///     pode deixar uma tabela vazia fantasma cujo `state_hash` diverge do estado original.
#[tokio::test]
async fn nft09_watchdog_confirm_persist_failure_and_empty_table_rollback() {
    const GOOD_NFT: &str = "table inet netmonitor_fw {}\nflush table inet netmonitor_fw\ntable inet netmonitor_fw {\n    chain management_guard_in {}\n    chain management_guard_out {}\n}\n";

    #[derive(Default)]
    struct StateTrackingNft {
        table_exists: StdMutex<bool>,
        applied_scripts: StdMutex<Vec<String>>,
    }

    #[async_trait::async_trait]
    impl NftRunner for StateTrackingNft {
        async fn probe_environment(&self) -> TargetEnvironmentMeta {
            TargetEnvironmentMeta::default()
        }
        async fn list_ruleset_json(&self) -> Result<String, String> {
            let exists = *self.table_exists.lock().unwrap();
            if exists {
                Ok(serde_json::json!({
                    "nftables": [
                        {"table": {"family": "inet", "name": "netmonitor_fw"}}
                    ]
                })
                .to_string())
            } else {
                Ok("{\"nftables\":[]}".into())
            }
        }
        async fn list_managed_table_json(&self) -> Result<String, String> {
            self.list_ruleset_json().await
        }
        async fn list_managed_table_text(&self) -> Result<Option<String>, String> {
            if *self.table_exists.lock().unwrap() {
                Ok(Some("table inet netmonitor_fw {\n}".into()))
            } else {
                Ok(None)
            }
        }
        async fn check_script(&self, _script: &str) -> Result<(), String> {
            Ok(())
        }
        async fn apply_script(&self, script: &str) -> Result<(), String> {
            self.applied_scripts
                .lock()
                .unwrap()
                .push(script.to_string());
            let mut exists = self.table_exists.lock().unwrap();
            if script.contains("delete table inet netmonitor_fw")
                || script.contains("destroy table inet netmonitor_fw")
            {
                *exists = false;
            } else if script.contains("table inet netmonitor_fw") {
                *exists = true;
            }
            Ok(())
        }
        async fn mutate_quick_block(
            &self,
            _family: IpFamily,
            _direction: QuickBlockDirection,
            _element: &str,
            _timeout_secs: Option<u32>,
            _remove: bool,
        ) -> Result<(), String> {
            Ok(())
        }
    }

    // (a) Caminho persistente inválido (arquivo regular usado como diretório pai -> create_dir_all falha)
    let dir = tempfile::tempdir().expect("tmp");
    let blocking_file = dir.path().join("not_a_dir");
    std::fs::write(&blocking_file, b"x").expect("write");
    let unwritable_persist = blocking_file.join("netmonitor.nft");

    let runner = Arc::new(StateTrackingNft::default());
    let mgr = CommitConfirmManager::new(runner.clone(), dir.path(), Some(unwritable_persist));

    let tx1 = Uuid::new_v4();
    mgr.apply(tx1, GOOD_NFT, "", Some(60))
        .await
        .expect("apply 1");

    // Se confirm() retornar Ok(false) (confirmou no kernel sem persistir em disco) -> pending.json
    // foi limpo e um 2º apply funciona; se retornar Err -> o watchdog/transação deve continuar
    // consistente (ex.: rollback ainda possível OU retry). O que NUNCA pode acontecer é
    // confirm() falhar deixando `pending.json` travado com watchdog morto.
    let confirm_res = mgr.confirm(tx1).await;
    let pending_exists = dir.path().join("firewall").join("pending.json").exists();
    if confirm_res.is_ok() {
        assert!(
            !pending_exists,
            "NFT-09(a): confirm retornou Ok mas deixou pending.json"
        );
    } else {
        // Confirm falhou: se pending.json ficou no disco, o watchdog NÃO pode ter sido cancelado
        // antes da persistência! Testamos se o rollback automático ainda existe ou se `confirm`
        // não destruiu a transação sem limpar: aqui verificamos que `confirm` NÃO deve falhar
        // travando permanentemente `apply` subsequente quando a persistência em disco falha.
        let tx2 = Uuid::new_v4();
        let next_apply = mgr.apply(tx2, GOOD_NFT, "", Some(60)).await;
        assert!(
            next_apply.is_ok(),
            "NFT-09(a): falha de persistência em disco no confirm() travou pending.json para sempre (confirm={confirm_res:?}, next_apply={next_apply:?})"
        );
    }

    // (b) Rollback quando tabela não existia antes do 1º apply deve restaurar estado exato (absent)
    let dir_b = tempfile::tempdir().expect("tmp b");
    let runner_b = Arc::new(StateTrackingNft::default());
    let hash_before = compute_managed_state_hash(
        &parse_nft_json(&runner_b.list_ruleset_json().await.unwrap()).unwrap(),
    );
    let mgr_b = CommitConfirmManager::new(runner_b.clone(), dir_b.path(), None);
    let tx_b = Uuid::new_v4();
    mgr_b
        .apply(tx_b, GOOD_NFT, &hash_before, Some(60))
        .await
        .expect("apply b");
    let restored_hash = mgr_b
        .rollback(tx_b)
        .await
        .expect("rollback b")
        .expect("restored hash");
    assert_eq!(
        restored_hash, hash_before,
        "NFT-09(b): rollback de 1º apply deixou tabela fantasma `inet netmonitor_fw` mudando state_hash"
    );
}

/// NFT-10: Dois fluxos ICMP simultâneos entre os mesmos IPs compartilham o mesmo `FlowKey`
/// (sem `sport`/`dport`). Quando ambos ficam ociosos no tick seguinte, `TrafficDeltaTracker`
/// não pode emitir deltas fantasma comparando cada entrada individual contra a soma anterior.
#[test]
fn nft10_traffic_sampler_duplicate_icmp_tuples_zero_phantom_delta() {
    let mut tracker = TrafficDeltaTracker::new();
    let icmp_a = ConntrackEntrySample {
        proto: "icmp".into(),
        state: None,
        src_ip: "10.0.0.5".into(),
        dst_ip: "1.1.1.1".into(),
        src_port: None,
        dst_port: None,
        reply_src_ip: Some("1.1.1.1".into()),
        reply_src_port: None,
        bytes_orig: Some(100),
        packets_orig: Some(2),
        bytes_reply: Some(100),
        packets_reply: Some(2),
    };
    let sample = AgentFirewallTrafficSample {
        conntrack_accounting: true,
        active_conns: 2,
        conntrack_max: Some(65_536),
        entries: vec![icmp_a.clone(), icmp_a],
        rule_counters: vec![],
        verdict_counters: Default::default(),
    };

    // Tick 1: baseline
    let _ = tracker.compute_delta(&sample, 50);
    // Tick 2: EXATAMENTE a mesma amostra (zero tráfego novo!)
    let d2 = tracker.compute_delta(&sample, 50);
    assert_eq!(
        d2.allowed_bytes, 0,
        "NFT-10: entradas duplicadas de mesma tupla (ICMP) geraram {} bytes fantasma com tráfego zero!",
        d2.allowed_bytes
    );
    assert_eq!(
        d2.allowed_packets, 0,
        "NFT-10: entradas duplicadas de mesma tupla (ICMP) geraram {} pacotes fantasma com tráfego zero!",
        d2.allowed_packets
    );
}

/// Garantia extra: ipv6_enabled = false não emite regras IPv6-only (`docs/firewall/drivers.md` §3.1).
#[test]
fn nft03_ipv6_disabled_omits_ipv6_only_rules() {
    let mut rs = CanonicalRuleset::default();
    rs.defaults.ipv6_enabled = false;
    let mut r_v6 = base_rule(Uuid::from_u128(0x0303_0009), "only-v6");
    r_v6.family = IpFamily::Ipv6;
    r_v6.src = AddressMatch {
        match_kind: AddressMatchKind::Inline {
            entries: vec![AddressEntry::Ip {
                ip: IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1)),
            }],
        },
        negate: false,
    };
    rs.rules.push(r_v6);

    let plan = DebianNftablesDriver
        .compile(&rs, &ctx_with_meta(TargetEnvironmentMeta::default(), None))
        .expect("compile");
    let script = &plan.rendered_artifacts[0].content;
    assert!(
        !script.contains("2001:db8::1"),
        "NFT-03(c): defaults.ipv6_enabled=false ainda emitiu regra IPv6-only:\n{script}"
    );
}
