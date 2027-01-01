//! Testes de reprodução da revisão rigorosa do driver MikroTik RouterOS (`@rev-mikrotik`).
//!
//! Cada teste valida o comportamento CORRETO contra a documentação oficial do
//! MikroTik RouterOS v6/v7. Enquanto o bug existir, o teste falha; após o fix
//! em `drivers/mikrotik_routeros/**`, deve passar.

use std::{
    collections::{BTreeMap, VecDeque},
    net::{IpAddr, Ipv4Addr},
    sync::{Arc, Mutex},
};

use async_trait::async_trait;
use chrono::{TimeZone, Utc};
use netmonitor_core::shared::errors::{AppError, AppResult};
use netmonitor_firewall::{
    driver::{
        ApplyMode, CompileContext, DriverDiagnosticCode, FirewallDriver, QuickBlockEntry,
        QuickBlockRef, RawObservedSnapshot, SshExecOutput, SshExecutor, TargetEnvironmentMeta,
        TargetHandle,
    },
    drivers::mikrotik_routeros::{
        helpers::parse_terse_entry,
        parser::{extract_rule_counters, parse_raw_sections},
        rollback::{
            build_apply_commands, build_quick_block_command, build_quick_unblock_command,
            build_rollback_plan, build_rollback_script_from_parsed, MAX_SYSTEM_SCRIPT_BYTES,
        },
        MikrotikRouterOsDriver,
    },
    model::{
        AddressEntry, AddressGroup, AddressMatch, AddressMatchKind, CanonicalRuleset,
        CoexistenceMode, DefaultPolicies, DriverKind, FirewallRule, FirewallZone, IpFamily,
        LogOptions, ManagementGuard, PolicyAction, PortSpec, Protocol, QuickBlockDirection,
        RejectWith, RuleAction, RuleDirection, RuleOrigin, ServiceEntry, ServiceMatch,
        ServiceMatchKind, TargetKind, ZoneForwarding, ZoneRole,
    },
};
use uuid::Uuid;

fn fixed_now() -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 31, 12, 0, 0)
        .single()
        .expect("timestamp fixo")
}

fn uuid_n(n: u128) -> Uuid {
    Uuid::from_u128(0x2222_0000_0000_4000_8000_0000_0000_0000 + n)
}

fn ctx_with_ifaces(ifaces: Vec<&str>, wg_ifaces: Vec<&str>, ipv6: bool) -> CompileContext {
    CompileContext {
        now: fixed_now(),
        target_meta: TargetEnvironmentMeta {
            target_id: 77,
            target_name: "mk-review".to_owned(),
            os_version: Some("RouterOS 7.16.2 (stable)".to_owned()),
            firewall_backend_version: Some("7.16.2 (stable)".to_owned()),
            interfaces: ifaces.into_iter().map(str::to_owned).collect(),
            management_endpoints: vec!["10.8.0.1/32".to_owned()],
            wireguard_interfaces: wg_ifaces.into_iter().map(str::to_owned).collect(),
            ipv6_enabled: ipv6,
            routeros_major: Some(7),
            routeros_minor: Some(16),
            ..TargetEnvironmentMeta::default()
        },
        observed: None,
        previous_rendered: None,
        coexistence_mode: CoexistenceMode::CoexistIsolatedTable,
        resolved_geoip: BTreeMap::new(),
    }
}

fn minimal_ruleset() -> CanonicalRuleset {
    CanonicalRuleset {
        defaults: DefaultPolicies {
            input: PolicyAction::Drop,
            output: PolicyAction::Accept,
            forward: PolicyAction::Drop,
            syn_flood_protection: false,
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
            preserve_management_cidrs: vec!["10.8.0.0/24".to_owned()],
            preserve_agent_egress: false,
            preserve_established: true,
        },
        ..CanonicalRuleset::default()
    }
}

fn ok_ssh(stdout: &str) -> AppResult<SshExecOutput> {
    Ok(SshExecOutput {
        stdout: stdout.to_owned(),
        stderr: String::new(),
        exit_code: Some(0),
    })
}

struct FakeSsh {
    responses: Mutex<VecDeque<AppResult<SshExecOutput>>>,
    commands: Mutex<Vec<String>>,
    fail_on_confirm_remove: bool,
}

impl FakeSsh {
    fn from_ok(outputs: Vec<&str>) -> Arc<Self> {
        let queue = outputs.into_iter().map(ok_ssh).collect();
        Arc::new(Self {
            responses: Mutex::new(queue),
            commands: Mutex::new(Vec::new()),
            fail_on_confirm_remove: false,
        })
    }

    fn failing_confirm(inspect_raw: &str) -> Arc<Self> {
        Arc::new(Self {
            responses: Mutex::new(VecDeque::from([ok_ssh(inspect_raw)])),
            commands: Mutex::new(Vec::new()),
            fail_on_confirm_remove: true,
        })
    }

    fn recorded(&self) -> Vec<String> {
        self.commands.lock().expect("lock").clone()
    }
}

#[async_trait]
impl SshExecutor for FakeSsh {
    async fn exec(&self, command: &str, _timeout_ms: u64) -> AppResult<SshExecOutput> {
        let mut cmds = self.commands.lock().expect("lock");
        let armed_already = cmds.iter().any(|c| c.contains("on-event="));
        cmds.push(command.to_owned());
        drop(cmds);
        if self.fail_on_confirm_remove
            && armed_already
            && command.contains("scheduler")
            && command.contains("remove")
            && !command.contains("on-event")
        {
            return Err(AppError::business_rule("SSH drop ao desarmar watchdog"));
        }
        self.responses
            .lock()
            .expect("lock")
            .pop_front()
            .unwrap_or_else(|| ok_ssh(""))
    }
}

fn target_handle(ssh: Arc<dyn SshExecutor>) -> TargetHandle {
    TargetHandle {
        target_id: 77,
        target_kind: TargetKind::MikrotikDevice,
        driver_kind: DriverKind::MikrotikRouterOs,
        probe_id: None,
        device_id: Some(77),
        ssh: Some(ssh),
        agent: None,
    }
}

const MINIMAL_OBSERVED_RAW: &str = "\
===VERSION===
7.16.2 (stable)
===IPV6_SETTINGS===
                  disable-ipv6: yes
===IFACES===
 0 R name=ether1 type=ether
 1 R name=bridge type=bridge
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
fn mk01_scheduler_never_uses_invalid_start_time_now() {
    let plan = build_rollback_plan(
        uuid_n(1),
        60,
        "/ip firewall filter remove [find comment~\"^nm:\"]".to_owned(),
    );
    assert!(
        !plan.arm_command.contains("start-time=now"),
        "RouterOS v6/v7 não aceita start-time=now em /system/scheduler (só startup ou HH:MM:SS):\n{}",
        plan.arm_command
    );
}

#[test]
fn mk02_compiler_and_rollback_never_use_numeric_destination_0_in_move() {
    let driver = MikrotikRouterOsDriver;
    let plan = driver
        .compile(
            &minimal_ruleset(),
            &ctx_with_ifaces(vec!["ether1"], vec![], false),
        )
        .expect("compile");
    let script = &plan.rendered_artifacts[0].content;
    assert!(
        !script.contains("destination=0"),
        "move ... destination=0 falha com 'no such item' em SSH não-interativo sem print prévio:\n{script}"
    );

    let parsed = parse_raw_sections(MINIMAL_OBSERVED_RAW);
    let rb = build_rollback_script_from_parsed(&parsed, "deadbeef");
    assert!(
        !rb.contains("destination=0"),
        "rollback não pode usar move ... destination=0 dentro de /system/script/run:\n{rb}"
    );
}

#[tokio::test]
async fn mk03_apply_never_sends_oversized_or_multiline_do_block_in_single_ssh_exec() {
    let driver = MikrotikRouterOsDriver;
    let mut ruleset = minimal_ruleset();
    // Cria ruleset grande o suficiente para garantir que script + rollback passem de 4 KiB.
    for i in 1..=25u128 {
        ruleset.rules.push(FirewallRule {
            id: uuid_n(100 + i),
            name: format!("Regra teste {i}"),
            description: None,
            enabled: true,
            priority: i32::try_from(i * 10).unwrap(),
            direction: RuleDirection::Input,
            family: IpFamily::Ipv4,
            src_zone: Some("wan".to_owned()),
            dest_zone: None,
            src: AddressMatch {
                match_kind: AddressMatchKind::Inline {
                    entries: vec![AddressEntry::Cidr {
                        cidr: format!("198.51.100.{}/32", i % 250),
                    }],
                },
                negate: false,
            },
            dest: AddressMatch::default(),
            service: ServiceMatch {
                match_kind: ServiceMatchKind::Inline {
                    entries: vec![ServiceEntry {
                        protocol: Protocol::Tcp,
                        ports: vec![PortSpec::Single {
                            port: u16::try_from(8000 + i).unwrap(),
                        }],
                        icmp_types: Vec::new(),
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
        });
    }

    let plan = driver
        .compile(&ruleset, &ctx_with_ifaces(vec!["ether1"], vec![], false))
        .expect("compile");

    // Prepara respostas suficientes para vários chunks SSH.
    let mut outputs = vec![MINIMAL_OBSERVED_RAW];
    outputs.extend(std::iter::repeat_n("", 64));
    let ssh = FakeSsh::from_ok(outputs);
    let target = target_handle(ssh.clone());

    let _ = driver
        .apply(
            &target,
            &plan,
            ApplyMode::CommitConfirm { timeout_secs: 60 },
        )
        .await;

    let cmds = ssh.recorded();
    assert!(
        cmds.len() >= 3,
        "esperava envio em múltiplas chamadas SSH, recebeu {}",
        cmds.len()
    );
    for (idx, cmd) in cmds.iter().enumerate() {
        assert!(
            cmd.len() <= 4_000,
            "comando SSH #{idx} excedeu limite seguro de 4000 bytes ({} bytes)",
            cmd.len()
        );
        assert!(
            !(cmd.contains(":do {") && cmd.contains('\n')),
            "comando SSH #{idx} enviou bloco ':do {{ ... }}' multilinha em SSH não-interativo"
        );
    }

    // Também verifica que fallback /file do rollback não empacota todos os chunks em 1 único comando gigante.
    let huge_rb = "/ip firewall filter add chain=input action=drop comment=\"nm:x\"\n"
        .repeat((MAX_SYSTEM_SCRIPT_BYTES / 50) + 20);
    let rb_plan = build_rollback_plan(uuid_n(99), 60, huge_rb);
    assert!(rb_plan.uses_file_fallback);
    assert!(
        rb_plan.arm_command.len() <= 4_000,
        "fallback /file concatenou todos os chunks num único arm_command de {} bytes",
        rb_plan.arm_command.len()
    );
}

#[test]
fn mk04_no_unconditional_nonexistent_wg_interface_or_missing_zone_interface_list() {
    let driver = MikrotikRouterOsDriver;
    let mut ruleset = minimal_ruleset();
    // Zona apenas por subnet (sem interfaces físicas).
    ruleset.zones.push(FirewallZone {
        id: "dmz".to_owned(),
        name: "DMZ".to_owned(),
        interfaces: Vec::new(),
        logical_networks: Vec::new(),
        subnets: vec!["10.50.0.0/24".to_owned()],
        input: PolicyAction::Drop,
        output: PolicyAction::Accept,
        forward: PolicyAction::Drop,
        masquerade: false,
        mss_clamping: false,
        role: ZoneRole::Dmz,
    });
    ruleset.zone_forwardings.push(ZoneForwarding {
        id: "dmz-wan".to_owned(),
        src_zone: "dmz".to_owned(),
        dest_zone: "wan".to_owned(),
        enabled: true,
        family: IpFamily::Ipv4,
    });

    // Roteador SEM wg-netmonitor nas interfaces!
    let ctx = ctx_with_ifaces(vec!["ether1", "bridge"], vec![], false);
    let plan = driver.compile(&ruleset, &ctx).expect("compile");
    let script = &plan.rendered_artifacts[0].content;

    // 1. Não pode emitir `in-interface="wg-netmonitor"` incondicional quando a interface não existe no roteador.
    let has_unguarded_wg = script.lines().any(|line| {
        line.contains("in-interface=\"wg-netmonitor\"")
            && !line.contains("/interface")
            && !line.contains(":if ")
    });
    assert!(
        !has_unguarded_wg,
        "emitiu in-interface=\"wg-netmonitor\" incondicional em roteador sem essa interface:\n{script}"
    );

    // 2. Se emite in-interface-list="nm-z-dmz", a lista nm-z-dmz precisa ser criada (ou a zona usar address-list).
    if script.contains("in-interface-list=\"nm-z-dmz\"") {
        assert!(
            script.contains("name=\"nm-z-dmz\""),
            "referenciou in-interface-list=\"nm-z-dmz\" sem criar /interface/list nm-z-dmz:\n{script}"
        );
    }
}

#[test]
fn mk05_negation_bang_is_never_placed_inside_double_quotes() {
    let driver = MikrotikRouterOsDriver;
    let mut ruleset = minimal_ruleset();
    ruleset.address_groups.push(AddressGroup {
        id: "trusted".to_owned(),
        name: "Trusted".to_owned(),
        description: None,
        entries: vec![AddressEntry::Cidr {
            cidr: "10.99.0.0/24".to_owned(),
        }],
        is_dynamic_blocklist: false,
    });
    ruleset.rules.push(FirewallRule {
        id: uuid_n(5),
        name: "Drop non-trusted non-443".to_owned(),
        description: None,
        enabled: true,
        priority: 10,
        direction: RuleDirection::Input,
        family: IpFamily::Ipv4,
        src_zone: Some("wan".to_owned()),
        dest_zone: None,
        src: AddressMatch {
            match_kind: AddressMatchKind::GroupRef {
                group_id: "trusted".to_owned(),
            },
            negate: true,
        },
        dest: AddressMatch {
            match_kind: AddressMatchKind::Inline {
                entries: vec![AddressEntry::Ip {
                    ip: IpAddr::V4(Ipv4Addr::new(192, 0, 2, 10)),
                }],
            },
            negate: true,
        },
        service: ServiceMatch {
            match_kind: ServiceMatchKind::Inline {
                entries: vec![ServiceEntry {
                    protocol: Protocol::Tcp,
                    ports: vec![PortSpec::Single { port: 443 }],
                    icmp_types: Vec::new(),
                }],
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

    let plan = driver
        .compile(&ruleset, &ctx_with_ifaces(vec!["ether1"], vec![], false))
        .expect("compile");
    let script = &plan.rendered_artifacts[0].content;

    assert!(
        !script.contains("src-address-list=\"!"),
        "RouterOS exige '!' fora das aspas (src-address-list=!\"...\"):\n{script}"
    );
    assert!(
        !script.contains("dst-address=\"!"),
        "RouterOS exige '!' fora das aspas (dst-address=!192.0.2.10):\n{script}"
    );
    assert!(
        !script.contains("dst-port=\"!"),
        "RouterOS exige '!' fora das aspas (dst-port=!443):\n{script}"
    );

    // Também checa rollback de regra negada.
    let raw_with_neg = "\
===VERSION===
7.16.2 (stable)
===IPV6_SETTINGS===
disable-ipv6: yes
===IFACES===
===IFACE_LISTS===
===IFACE_MEMBERS===
===IP_FILTER===
 0   chain=input action=drop in-interface-list=!nm-z-lan src-address=!10.0.0.1 comment=\"nm:neg1\"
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
    let rb = build_rollback_script_from_parsed(&parse_raw_sections(raw_with_neg), "abcd1234");
    assert!(
        !rb.contains("in-interface-list=\"!"),
        "rollback colocou '!' dentro de aspas em in-interface-list:\n{rb}"
    );
    assert!(
        !rb.contains("src-address=\"!"),
        "rollback colocou '!' dentro de aspas em src-address:\n{rb}"
    );
}

#[test]
fn mk06_quick_block_and_addrlist_canonical_routeros_host_normalization() {
    // 1. quick_blocks.rs entrega IPv4 host como "/32"; RouterOS armazena SEM "/32".
    let unb_v4 = build_quick_unblock_command(&QuickBlockRef {
        block_id: 1,
        cidr: "203.0.113.50/32".to_owned(),
        family: IpFamily::Ipv4,
        direction: QuickBlockDirection::Ingress,
    })
    .expect("unblock v4");
    assert!(
        !unb_v4.contains("203.0.113.50/32"),
        "RouterOS remove '/32' ao salvar no address-list IPv4; find com '/32' nunca remove o bloqueio:\n{unb_v4}"
    );

    // 2. IPv6 host sem "/128": RouterOS sempre armazena COM "/128".
    let unb_v6 = build_quick_unblock_command(&QuickBlockRef {
        block_id: 2,
        cidr: "2001:db8::1".to_owned(),
        family: IpFamily::Ipv6,
        direction: QuickBlockDirection::Ingress,
    })
    .expect("unblock v6");
    assert!(
        unb_v6.contains("2001:db8::1/128"),
        "RouterOS sempre armazena host IPv6 com '/128'; find sem '/128' não casa:\n{unb_v6}"
    );

    // 3. Promover quick_block existente para permanente (timeout_secs: None) deve limpar timeout anterior.
    let perm = build_quick_block_command(&QuickBlockEntry {
        block_id: 3,
        cidr: "203.0.113.50/32".to_owned(),
        family: IpFamily::Ipv4,
        direction: QuickBlockDirection::Ingress,
        timeout_secs: None,
        reason: None,
    })
    .expect("perm");
    assert!(
        perm.contains("timeout=none"),
        "ramo else do quick_block permanente deve limpar timeout anterior com timeout=none:\n{perm}"
    );

    // 4. Deduplicação em nm-mgmt-guard entre "10.8.0.1" (de 10.8.0.1:3333) e "10.8.0.1/32".
    let driver = MikrotikRouterOsDriver;
    let mut ruleset = minimal_ruleset();
    ruleset
        .management_guard
        .preserve_management_cidrs
        .push("10.8.0.1/32".to_owned());
    let mut ctx = ctx_with_ifaces(vec!["ether1"], vec![], false);
    ctx.target_meta.management_endpoints = vec!["10.8.0.1:3333".to_owned()];
    let plan = driver.compile(&ruleset, &ctx).expect("compile");
    let script = &plan.rendered_artifacts[0].content;
    let mgmt_adds = script
        .lines()
        .filter(|l| l.contains("nm-mgmt-guard") && l.contains("10.8.0.1"))
        .count();
    assert_eq!(
        mgmt_adds, 1,
        "10.8.0.1 e 10.8.0.1/32 geraram 2 adds duplicados em nm-mgmt-guard (falha 'already have such entry'):\n{script}"
    );
}

#[test]
fn mk07_rollback_uses_valid_where_and_syntax_and_preserves_order_and_interfaces() {
    let raw = "\
===VERSION===
7.16.2 (stable)
===IPV6_SETTINGS===
disable-ipv6: yes
===IFACES===
 0 R name=ether1 type=ether
===IFACE_LISTS===
 0   name=nm-z-wan comment=\"nm:zone:wan\"
===IFACE_MEMBERS===
 0   list=nm-z-wan interface=ether1 comment=\"nm:zone:wan\"
===IP_FILTER===
 0   chain=input action=accept in-interface=ether1 comment=\"nm:guard:ssh\"
 1   chain=input action=accept protocol=tcp dst-port=443 comment=\"nm:11110000-0000-4000-8000-000000000001\"
 2   chain=input action=drop comment=\"defconf: manual drop all\"
===IP_NAT===
===IP_RAW===
 0   chain=prerouting src-address-list=nm-mgmt-guard action=accept comment=\"nm:guard:raw_mgmt_in\"
===IP_MANGLE===
===IP_ADDRLIST===
 0   list=nm-mgmt-guard address=10.8.0.0/24 comment=\"nm:guard:cidr\"
===IPV6_FILTER===
===IPV6_NAT===
===IPV6_RAW===
===IPV6_MANGLE===
===IPV6_ADDRLIST===
===SCHEDULERS===
";
    let parsed = parse_raw_sections(raw);
    let rb = build_rollback_script_from_parsed(&parsed, "deadbeef");

    // 1. Não pode repetir `list!=` sem `where ... and ...`
    assert!(
        !rb.contains("list!=\"nm-quick-block\" list!=\"nm-quick-block-egress\""),
        "find com atributo list!= duplicado sem 'where ... and ...' é inválido no RouterOS:\n{rb}"
    );
    // 2. Deve restaurar regras nm:* acima das regras manuais (via âncora/place-before)
    assert!(
        rb.contains("place-before="),
        "rollback restaura regras nm:* no fim da chain (abaixo de regras manuais drop all):\n{rb}"
    );
    // 3. Deve restaurar /interface/list e membros nm:zone:*
    assert!(
        rb.contains("nm-z-wan"),
        "rollback não restaura /interface/list e membros modificados no apply:\n{rb}"
    );
}

#[test]
fn mk08_demorgan_negated_inline_and_management_super_cidr_and_dst_mac() {
    let driver = MikrotikRouterOsDriver;

    // 1. `negate: true` com 2 IPs inline não pode virar 2 regras `src-address=!ip action=drop` (derrubaria 100%).
    let mut rs1 = minimal_ruleset();
    rs1.rules.push(FirewallRule {
        id: uuid_n(81),
        name: "Drop exceto 2 hosts".to_owned(),
        description: None,
        enabled: true,
        priority: 10,
        direction: RuleDirection::Input,
        family: IpFamily::Ipv4,
        src_zone: Some("wan".to_owned()),
        dest_zone: None,
        src: AddressMatch {
            match_kind: AddressMatchKind::Inline {
                entries: vec![
                    AddressEntry::Ip {
                        ip: IpAddr::V4(Ipv4Addr::new(198, 51, 100, 1)),
                    },
                    AddressEntry::Ip {
                        ip: IpAddr::V4(Ipv4Addr::new(198, 51, 100, 2)),
                    },
                ],
            },
            negate: true,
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
    let plan1 = driver
        .compile(&rs1, &ctx_with_ifaces(vec!["ether1"], vec![], false))
        .expect("compile");
    let script1 = &plan1.rendered_artifacts[0].content;
    let separate_neg_drops = script1
        .lines()
        .filter(|l| l.contains("198.51.100.") && l.contains("action=drop"))
        .count();
    assert!(
        plan1.has_blockers() || separate_neg_drops < 2,
        "Lei de De Morgan violada: expandiu negate=true com 2 IPs em 2 regras drop sequenciais:\n{script1}"
    );

    // 2. Bloquear super-CIDR `10.8.0.0/16` quando ManagementGuard protege `10.8.0.1/32` deve gerar ManagementGuardViolation.
    let mut rs2 = minimal_ruleset();
    rs2.management_guard.preserve_management_cidrs = vec!["10.8.0.1/32".to_owned()];
    rs2.rules.push(FirewallRule {
        id: uuid_n(82),
        name: "Bloquear super-rede".to_owned(),
        description: None,
        enabled: true,
        priority: 10,
        direction: RuleDirection::Input,
        family: IpFamily::Ipv4,
        src_zone: None,
        dest_zone: None,
        src: AddressMatch {
            match_kind: AddressMatchKind::Inline {
                entries: vec![AddressEntry::Cidr {
                    cidr: "10.8.0.0/16".to_owned(),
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
    let plan2 = driver
        .compile(&rs2, &ctx_with_ifaces(vec!["ether1"], vec![], false))
        .expect("compile");
    assert!(
        plan2
            .blockers
            .iter()
            .any(|b| b.code == DriverDiagnosticCode::ManagementGuardViolation),
        "super-CIDR 10.8.0.0/16 cobrindo 10.8.0.1/32 burlou rule_blocks_management"
    );

    // 3. MAC em `dest` não pode desaparecer silenciosamente sem blocker.
    let mut rs3 = minimal_ruleset();
    rs3.rules.push(FirewallRule {
        id: uuid_n(83),
        name: "MAC destino".to_owned(),
        description: None,
        enabled: true,
        priority: 10,
        direction: RuleDirection::Forward,
        family: IpFamily::Ipv4,
        src_zone: None,
        dest_zone: None,
        src: AddressMatch::default(),
        dest: AddressMatch {
            match_kind: AddressMatchKind::Inline {
                entries: vec![AddressEntry::Mac {
                    mac: "AA:BB:CC:DD:EE:FF".to_owned(),
                }],
            },
            negate: false,
        },
        service: ServiceMatch::default(),
        action: RuleAction::Drop,
        rate_limit: None,
        log: LogOptions::default(),
        schedule: None,
        expires_at: None,
        origin: RuleOrigin::Manual,
        counter_enabled: true,
    });
    let plan3 = driver
        .compile(&rs3, &ctx_with_ifaces(vec!["ether1"], vec![], false))
        .expect("compile");
    assert!(
        plan3.has_blockers(),
        "AddressEntry::Mac em dest foi descartado silenciosamente sem blocker"
    );
}

#[test]
fn mk09_ipv6_reject_with_icmp_options_and_ipv6_mss_clamping() {
    let driver = MikrotikRouterOsDriver;
    let mut ruleset = minimal_ruleset();
    ruleset.defaults.ipv6_enabled = true;
    ruleset.zones[0].mss_clamping = true;
    ruleset.rules.push(FirewallRule {
        id: uuid_n(91),
        name: "Rejeitar IPv6 host unreachable".to_owned(),
        description: None,
        enabled: true,
        priority: 10,
        direction: RuleDirection::Input,
        family: IpFamily::Ipv6,
        src_zone: Some("wan".to_owned()),
        dest_zone: None,
        src: AddressMatch::default(),
        dest: AddressMatch::default(),
        service: ServiceMatch::default(),
        action: RuleAction::Reject {
            with: Some(RejectWith::IcmpHostUnreachable),
        },
        rate_limit: None,
        log: LogOptions::default(),
        schedule: None,
        expires_at: None,
        origin: RuleOrigin::Manual,
        counter_enabled: true,
    });
    ruleset.rules.push(FirewallRule {
        id: uuid_n(92),
        name: "Permitir ping + ttl exceeded".to_owned(),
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
                    icmp_types: vec!["echo-request".to_owned(), "time-exceeded".to_owned()],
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
    });

    let plan = driver
        .compile(&ruleset, &ctx_with_ifaces(vec!["ether1"], vec![], true))
        .expect("compile");
    let script = &plan.rendered_artifacts[0].content;

    // 1. IPv6 deve usar `icmp-address-unreachable` (jamais `icmp-host-unreachable`).
    assert!(
        !script.contains("/ipv6") || !script.lines().any(|l| l.contains("ipv6") && l.contains("icmp-host-unreachable")),
        "/ipv6/firewall/filter não aceita reject-with=icmp-host-unreachable (exige icmp-address-unreachable):\n{script}"
    );

    // 2. icmp-options deve ser numérico (8:0 / 11:0), nunca string simbólica "echo-request", e não descartar o 2º tipo!
    assert!(
        !script.contains("echo-request"),
        "RouterOS icmp-options não aceita nome simbólico 'echo-request' (exige type[:code] numérico):\n{script}"
    );
    assert!(
        script.contains("11:0")
            || script.contains("11:0-255")
            || script.contains("icmp-options=11"),
        "2º icmp_type ('time-exceeded' -> 11) foi descartado silenciosamente:\n{script}"
    );

    // 3. MSS clamping IPv6 não pode filtrar tcp-mss=1453-65535 (MSS IPv6 máximo em Ethernet 1500 é 1440!).
    let bad_v6_mss = script.lines().any(|l| {
        l.contains("ipv6") && l.contains("change-mss") && l.contains("tcp-mss=1453-65535")
    });
    assert!(
        !bad_v6_mss,
        "IPv6 MSS clamping com tcp-mss=1453-65535 nunca casa pacotes IPv6 (MTU 1500 -> MSS 1440):\n{script}"
    );
}

#[test]
fn mk10_parser_utf8_panic_unquoted_terse_comment_and_phantom_fwd_nat_drift() {
    // 1. PANIC UTF-8 em extract_counter_rule_id: byte 36 no meio de 'é' (2 bytes).
    let raw_utf8 = "\
===VERSION===
7.16.2 (stable)
===IPV6_SETTINGS===
disable-ipv6: yes
===IFACES===
===IFACE_LISTS===
===IFACE_MEMBERS===
===IP_FILTER===
 0   chain=input action=accept bytes=100 packets=2 comment=\"nm:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaé\"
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
    let parsed_utf8 = parse_raw_sections(raw_utf8);
    let counters = extract_rule_counters(&parsed_utf8);
    assert_eq!(counters.len(), 1);

    // 2. Saída real do RouterOS `print terse` com comment sem aspas contendo espaços.
    let real_terse = "0 comment=defconf: accept established,related,untracked chain=input action=accept connection-state=established,related,untracked log=no log-prefix=\"\"";
    let entry = parse_terse_entry(real_terse).expect("parse terse real");
    assert_eq!(
        entry.comment(),
        Some("defconf: accept established,related,untracked"),
        "parse_terse_entry truncou comentário sem aspas com espaços: {:?}",
        entry.comment()
    );

    // 3. Regras auxiliares `nm:fwd_nat:*` não podem aparecer como FirewallRule fantasma em observed.canonical.
    let raw_fwd_nat = "\
===VERSION===
7.16.2 (stable)
===IPV6_SETTINGS===
disable-ipv6: yes
===IFACES===
===IFACE_LISTS===
===IFACE_MEMBERS===
===IP_FILTER===
 0   chain=forward connection-nat-state=dstnat dst-address=10.0.0.10 protocol=tcp dst-port=443 action=accept comment=\"nm:fwd_nat:22220000-0000-4000-8000-000000000010:0\"
===IP_NAT===
 0   chain=dstnat in-interface-list=nm-z-wan protocol=tcp dst-port=8443 action=dst-nat to-addresses=10.0.0.10 to-ports=443 comment=\"nm:nat:22220000-0000-4000-8000-000000000010\"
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
    let obs = MikrotikRouterOsDriver
        .parse_observed(&RawObservedSnapshot {
            captured_at: fixed_now(),
            driver: DriverKind::MikrotikRouterOs,
            payload: raw_fwd_nat.to_owned(),
            auxiliary: BTreeMap::new(),
            environment: TargetEnvironmentMeta::default(),
        })
        .expect("parse_observed");
    assert!(
        obs.canonical.rules.is_empty(),
        "nm:fwd_nat:* não deve virar FirewallRule fantasma causando falso drift: {:?}",
        obs.canonical.rules
    );
}

#[test]
fn mk11_v6_compatible_space_separated_command_paths() {
    let driver = MikrotikRouterOsDriver;
    let mut ctx = ctx_with_ifaces(vec!["ether1"], vec![], false);
    ctx.target_meta.routeros_major = Some(6);
    ctx.target_meta.routeros_minor = Some(49);
    let plan = driver.compile(&minimal_ruleset(), &ctx).expect("compile");
    let script = &plan.rendered_artifacts[0].content;

    assert!(
        !script.contains("/ip/firewall/"),
        "RouterOS v6 rejeita caminhos com barra (/ip/firewall/...); usar espaço-separado compatível com v6 e v7:\n{script}"
    );
}

#[test]
fn mk12_deleted_address_groups_and_zones_are_cleaned_up() {
    let driver = MikrotikRouterOsDriver;
    let ruleset = minimal_ruleset(); // Nenhum AddressGroup cadastrado!
    let plan = driver
        .compile(&ruleset, &ctx_with_ifaces(vec!["ether1"], vec![], false))
        .expect("compile");
    let script = &plan.rendered_artifacts[0].content;

    assert!(
        script.contains("^nm:grp:"),
        "compilador nunca remove address-lists de grupos deletados (comment~\"^nm:grp:\"):\n{script}"
    );
}

#[tokio::test]
async fn mk13_immediate_apply_does_not_silently_swallow_watchdog_disarm_failure() {
    let driver = MikrotikRouterOsDriver;
    let plan = driver
        .compile(
            &minimal_ruleset(),
            &ctx_with_ifaces(vec!["ether1"], vec![], false),
        )
        .expect("compile");

    let ssh = FakeSsh::failing_confirm(MINIMAL_OBSERVED_RAW);
    let target = target_handle(ssh);

    let res = driver.apply(&target, &plan, ApplyMode::Immediate).await;
    match res {
        Ok(receipt) => {
            assert!(
                receipt.auto_rollback_armed,
                "modo Immediate falhou ao desarmar watchdog mas reportou auto_rollback_armed=false (roteador vai reverter sozinho em 60s!)"
            );
        }
        Err(_) => {
            // Retornar erro ou sinalizar auto_rollback_armed=true ambos evitam ilusão de sucesso definitivo.
        }
    }
}

/// Conta quantas declarações `:local <name>` ocorrem no nível de escopo `target_depth`
/// dentro de um script RouterOS (ignorando texto entre aspas duplas).
fn count_locals_at_depth(script: &str, var_name: &str, target_depth: usize) -> usize {
    let needle = format!(":local {var_name} ");
    let bytes = script.as_bytes();
    let mut depth = 0usize;
    let mut in_quotes = false;
    let mut escaped = false;
    let mut count = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let ch = bytes[i];
        if in_quotes {
            if escaped {
                escaped = false;
            } else if ch == b'\\' {
                escaped = true;
            } else if ch == b'"' {
                in_quotes = false;
            }
            i += 1;
            continue;
        }
        match ch {
            b'"' => in_quotes = true,
            b'{' => depth += 1,
            b'}' => depth = depth.saturating_sub(1),
            b':' if depth == target_depth && script[i..].starts_with(&needle) => {
                count += 1;
            }
            _ => {}
        }
        i += 1;
    }
    count
}

#[test]
fn mk14_no_duplicate_local_var_declarations_in_same_routeros_scope() {
    let driver = MikrotikRouterOsDriver;
    let plan = driver
        .compile(
            &minimal_ruleset(),
            &ctx_with_ifaces(vec!["ether1"], vec![], false),
        )
        .expect("compile");
    let script = &plan.rendered_artifacts[0].content;

    // 1. No próprio `.rsc` (escopo topo depth=0), não pode declarar `:local a` / `:local top` / `:local ids` repetido.
    for var in ["a", "top", "ids"] {
        assert!(
            count_locals_at_depth(script, var, 0) <= 1,
            "script .rsc declara `:local {var}` {} vezes no mesmo escopo raiz (erro de sintaxe no RouterOS):\n{script}",
            count_locals_at_depth(script, var, 0)
        );
    }

    // 2. Dentro de cada comando `:do { ... } on-error={ ... }` (escopo depth=1), idem.
    let apply_cmds = build_apply_commands(uuid_n(14), script, false);
    for (idx, cmd) in apply_cmds.iter().enumerate() {
        for var in ["a", "top", "ids"] {
            let n = count_locals_at_depth(cmd, var, 1);
            assert!(
                n <= 1,
                "comando apply #{idx} declara `:local {var}` {n} vezes dentro do mesmo `:do {{ ... }}`:\n{cmd}"
            );
        }
    }

    // 3. No script de rollback com 2+ regras, não pode declarar `:local a` repetido no escopo topo (depth=0).
    let raw_two_rules = "\
===VERSION===
7.16.2 (stable)
===IPV6_SETTINGS===
disable-ipv6: yes
===IFACES===
===IFACE_LISTS===
===IFACE_MEMBERS===
===IP_FILTER===
 0   chain=input action=accept protocol=tcp dst-port=22 comment=\"nm:guard:ssh\"
 1   chain=input action=accept protocol=tcp dst-port=443 comment=\"nm:11110000-0000-4000-8000-000000000001\"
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
    let rb = build_rollback_script_from_parsed(&parse_raw_sections(raw_two_rules), "deadbeef");
    let rb_locals = count_locals_at_depth(&rb, "a", 0);
    assert!(
        rb_locals <= 1,
        "rollback declara `:local a` {rb_locals} vezes no mesmo escopo raiz:\n{rb}"
    );
}
