//! Testes de regressão da Revisão 2 — F0 / Core (`@rev-core`).
//!
//! Cobre os bugs reais encontrados na auditoria de F0:
//! - `CORE-01`: bypass de RBAC em ferramentas `admin_only()` da IA (`ToolPolicy` /
//!   `ToolRegistry` e defesa em profundidade em `ApplyFirewallQuickBlockTool`).
//! - `CORE-02`: contratos de fatos emitidos pelos detectores de ameaças que
//!   evidenciam a divergência com os 8 templates padrão em `nucleo/alerts/templates.rs`.
//! - `CORE-03`: notificação multi-processo `Notice::ReputationReloaded` e
//!   recarga do `ReputationStore` em instâncias não-líderes.

use std::collections::{BTreeMap, HashSet};

use chrono::{Duration, Utc};
use netmonitor_core::{
    ai::{
        args::ToolArgs,
        automation::AiAutomationMode,
        tools::{install_catalog, AiToolHandler, ToolPolicy, ToolRegistry},
    },
    alerts::{contracts::AlertDataset, fields},
    areas::AreaSet,
    audit::AuditActor,
    events::{notice::Notice, EventBus},
    migrations::{CoreMigrator, MigratorTrait},
    models::_entities::users,
    roles::{AreaAccess, Role},
};
use netmonitor_firewall::{
    ai::ApplyFirewallQuickBlockTool,
    detection::{
        detectors::{beaconing, brute_force, flood_ddos, port_scan, unusual_dest},
        memory::ThreatDetectionMemory,
        suppressions::NativeAllowlist,
        syslog_parser::AuthLogEvent,
        types::{
            DetectionWindowInput, DropEventSignal, EgressFlowSample, TcpFlags, ZoneCounterWindow,
        },
        FirewallThreatDataset,
    },
    migrations::migrations as firewall_migrations,
    model::Protocol,
    reputation::{IndexInputEntry, ReputationFeedKind, ReputationIndex, ReputationStore},
};
use sea_orm::{
    ActiveModelTrait, ConnectionTrait, Database, DatabaseBackend, DatabaseConnection, Set,
    Statement,
};
use serde_json::json;

/// Política interativa típica de chat com testes ativos e ações sob confirmação.
fn interactive_chat_policy() -> ToolPolicy {
    ToolPolicy {
        allow_active: true,
        actions: AiAutomationMode::Confirm,
        confirm_active: true,
        interactive: true,
        container_actions: AiAutomationMode::Confirm,
        areas: AreaSet::ALL,
        writable: AreaSet::ALL,
        ..ToolPolicy::unattended()
    }
}

/// `CORE-01`: `ToolPolicy::with_access` + `ToolRegistry::new` NÃO podem admitir
/// ferramentas `admin_only()` (como `apply_firewall_quick_block`) para `Operator`
/// ou `Viewer` no chat nem em `POST /api/ai/tools/execute`.
#[test]
fn core01_tool_registry_bloqueia_admin_only_para_operator_e_viewer() {
    install_catalog(netmonitor_firewall::ai_tools);

    let operator_access = AreaAccess::new(Role::Operator, BTreeMap::new());
    let operator_policy = interactive_chat_policy().with_access(&operator_access);
    let operator_registry = ToolRegistry::new(operator_policy);
    assert!(
        operator_registry
            .kind_of("apply_firewall_quick_block")
            .is_none(),
        "CORE-01: Role::Operator não pode ver nem executar ferramenta admin_only 'apply_firewall_quick_block'"
    );

    let viewer_access = AreaAccess::new(Role::Viewer, BTreeMap::new());
    let viewer_policy = interactive_chat_policy().with_access(&viewer_access);
    let viewer_registry = ToolRegistry::new(viewer_policy);
    assert!(
        viewer_registry
            .kind_of("apply_firewall_quick_block")
            .is_none(),
        "CORE-01: Role::Viewer não pode ver nem executar 'apply_firewall_quick_block'"
    );

    let admin_access = AreaAccess::new(Role::Admin, BTreeMap::new());
    let admin_policy = interactive_chat_policy().with_access(&admin_access);
    let admin_registry = ToolRegistry::new(admin_policy);
    assert!(
        admin_registry
            .kind_of("apply_firewall_quick_block")
            .is_some(),
        "Role::Admin deve continuar tendo acesso a 'apply_firewall_quick_block'"
    );
}

async fn setup_db_with_firewall() -> DatabaseConnection {
    let db = Database::connect("sqlite::memory:")
        .await
        .expect("sqlite memory");
    db.execute_raw(Statement::from_string(
        DatabaseBackend::Sqlite,
        "PRAGMA foreign_keys = ON;",
    ))
    .await
    .expect("fk on");
    CoreMigrator::up(&db, None).await.expect("core migrations");
    let manager = sea_orm_migration::SchemaManager::new(&db);
    for migration in firewall_migrations() {
        migration.up(&manager).await.expect("firewall migration");
    }
    db
}

/// `CORE-01` (defesa em profundidade): mesmo se chamado diretamente,
/// `ApplyFirewallQuickBlockTool::execute` deve recusar ator não-admin (`Operator`).
#[tokio::test]
async fn core01_apply_firewall_quick_block_exige_admin_em_defesa_em_profundidade() {
    let db = setup_db_with_firewall().await;
    let operator = users::ActiveModel {
        email: Set("operador-core01@example.com".into()),
        password: Set("hash".into()),
        name: Set("Operador".into()),
        role: Set("operator".into()),
        active: Set(true),
        ..Default::default()
    }
    .insert(&db)
    .await
    .expect("criar operator");

    let mut ctx = loco_rs::tests_cfg::app::get_app_context().await;
    ctx.db = db;

    let actor = AuditActor {
        user_id: Some(operator.id),
        ip: Some("10.0.0.50".into()),
        user_agent: None,
    };
    let args = ToolArgs::from_value(json!({
        "target_id": 999,
        "cidr": "203.0.113.5",
        "ttl_secs": 300
    }))
    .with_actor(actor);

    let tool = ApplyFirewallQuickBlockTool;
    let result = tool.execute(&ctx, &args).await;
    match result {
        Err(netmonitor_core::shared::errors::AppError::Forbidden(_)) => {}
        Ok(output) => {
            let err_text = output.data["error"].as_str().unwrap_or("");
            assert!(
                err_text.to_lowercase().contains("administrador")
                    || err_text.to_lowercase().contains("permiss"),
                "CORE-01: ApplyFirewallQuickBlockTool deveria recusar Operator por falta de permissão (recebeu: {:?})",
                output.data
            );
        }
        Err(other) => panic!("CORE-01: esperava Forbidden para Operator, recebeu: {other}"),
    }
}

/// `CORE-02`: valida a escala e os campos realmente emitidos pelos 5 detectores
/// cujos templates padrão em `nucleo/alerts/catalog/templates.rs` divergem:
/// - `beaconing` emite `firewallBeaconScore` em `0.0..=1.0` (template exige `>= 80`)
/// - `flood_ddos` (conntrack) emite `firewallConntrackPct` sem `firewallFloodPps`
/// - `brute_force` (possível comprometimento) emite `firewallBruteAttempts == 10` (template exige `>= 15`)
/// - `port_scan` (vertical 15 portas) emite `firewallScanPorts == 15` (template exige `>= 20`)
/// - `unusual_dest` (país monitorado) NÃO emite `firewallReputationHit` (template exige `>= 1`)
#[test]
fn core02_fatos_dos_detectores_provam_incompatibilidade_com_templates_padrao() {
    let now = Utc::now();
    let allowlist = NativeAllowlist::default();

    // 1. Beaconing: score fica em [0.0, 1.0], nunca >= 80.
    let mem = ThreatDetectionMemory::new();
    let rep = ReputationStore::new(true);
    let timestamps: Vec<_> = (0..12)
        .map(|i| now - Duration::minutes(40) + Duration::seconds(i * 180))
        .collect();
    let beacon_window = DetectionWindowInput {
        target_id: 1,
        target_name: "edge".into(),
        site_id: None,
        device_id: None,
        window_start: now - Duration::seconds(60),
        window_end: now,
        window_secs: 60,
        total_targets_in_fleet: 1,
        geoip_available: false,
        target_history_days: 14,
        active_link_test: false,
        zone_counters: vec![],
        top_drop_sources: vec![],
        auth_port_bursts: vec![],
        egress_flows: vec![EgressFlowSample {
            src_ip: "192.168.1.50".parse().unwrap(),
            src_device_id: None,
            dst_ip: "45.33.32.156".parse().unwrap(),
            dst_port: 4444,
            proto: Protocol::Tcp,
            first_seen_at: timestamps[0],
            last_seen_at: *timestamps.last().unwrap(),
            seen_timestamps: timestamps,
            conn_count: 12,
            bytes_out: 12 * 512,
            bytes_in: 12 * 256,
            country: Some("RU".into()),
            asn: Some(64512),
            asn_org: Some("Example".into()),
        }],
        inbound_accepted_ports: vec![],
        dynamic_address_list_hits: vec![],
    };
    let beacon_hits = beaconing::evaluate_window(&beacon_window, &mem, &rep, &allowlist, &[], now);
    assert_eq!(beacon_hits.len(), 1);
    let beacon_facts = FirewallThreatDataset::new(&beacon_hits[0]).facts();
    let beacon_score = beacon_facts[fields::FIREWALL_BEACON_SCORE]
        .as_f64()
        .expect("beacon score");
    assert!(
        (0.80..=1.0).contains(&beacon_score),
        "beaconing emite escala 0.0..=1.0 (veio {beacon_score})"
    );
    assert_eq!(
        beacon_facts[fields::FIREWALL_THREAT_KIND],
        json!("suspicious_egress_beacon")
    );

    // 2. Flood conntrack saturation: emite firewallConntrackPct, sem firewallFloodPps.
    let conntrack_window = DetectionWindowInput {
        zone_counters: vec![ZoneCounterWindow {
            zone_id: "_all".into(),
            direction: "forward".into(),
            allowed_bytes: 0,
            allowed_pps: 0.0,
            dropped_pps: 5.0,
            rejected_pps: 0.0,
            syn_pps: 10.0,
            udp_pps: 10.0,
            icmp_pps: 0.0,
            invalid_pps: 0.0,
            new_conns_per_sec: 5.0,
            active_conns: 9500,
            conntrack_usage_pct: 95.0,
        }],
        egress_flows: vec![],
        ..beacon_window.clone()
    };
    let flood_hits = flood_ddos::evaluate_window(&conntrack_window, &mem, now);
    assert_eq!(flood_hits.len(), 1);
    let flood_facts = FirewallThreatDataset::new(&flood_hits[0]).facts();
    assert_eq!(
        flood_facts[fields::FIREWALL_THREAT_KIND],
        json!("flood_ddos")
    );
    assert_eq!(flood_facts[fields::FIREWALL_CONNTRACK_PCT], json!(95.0));
    assert!(flood_facts.get(fields::FIREWALL_FLOOD_PPS).is_none());

    // 3. Brute-force possível comprometimento (critical): emite firewallBruteAttempts == 10.
    let mut last_finding = None;
    for i in 0..10 {
        let ev = AuthLogEvent {
            src_ip: "203.0.113.99".parse().unwrap(),
            username: Some("root".into()),
            service: "ssh".into(),
            default_port: 22,
            success: false,
        };
        last_finding = brute_force::evaluate_auth_log(
            1,
            "edge",
            None,
            None,
            &ev,
            false,
            &mem,
            &rep,
            &allowlist,
            &[],
            now + Duration::seconds(i),
        );
    }
    assert!(last_finding.is_some());
    let compromise_ev = AuthLogEvent {
        src_ip: "203.0.113.99".parse().unwrap(),
        username: Some("root".into()),
        service: "ssh".into(),
        default_port: 22,
        success: true,
    };
    let compromise = brute_force::evaluate_auth_log(
        1,
        "edge",
        None,
        None,
        &compromise_ev,
        false,
        &mem,
        &rep,
        &allowlist,
        &[],
        now + Duration::seconds(11),
    )
    .expect("possível comprometimento deve disparar");
    let brute_facts = FirewallThreatDataset::new(&compromise).facts();
    assert_eq!(brute_facts[fields::FIREWALL_BRUTE_ATTEMPTS], json!(10));
    assert_eq!(
        brute_facts[fields::FIREWALL_THREAT_KIND],
        json!("brute_force")
    );

    // 4. Port scan vertical com 15 portas (limiar do detector) + IP em feed de reputação:
    // emite firewallScanPorts == 15 e firewallReputationHit == true.
    let rep_with_ip = ReputationStore::new(true);
    rep_with_ip.replace_index(ReputationIndex::build(vec![IndexInputEntry {
        feed_slug: "spamhaus_drop".into(),
        feed_kind: ReputationFeedKind::BotnetHijack,
        cidr: "45.33.32.158/32".parse().unwrap(),
        label: None,
    }]));
    let mut scan_finding = None;
    for port in 1000..1015 {
        let drop_sig = DropEventSignal {
            target_id: 1,
            target_name: "edge".into(),
            site_id: None,
            device_id: None,
            src_ip: "45.33.32.158".parse().unwrap(),
            dst_ip: "10.0.0.1".parse().unwrap(),
            dst_port: Some(port),
            proto: Protocol::Tcp,
            tcp_flags: Some(TcpFlags {
                syn: true,
                ack: false,
                fin: false,
                rst: false,
                psh: false,
                urg: false,
            }),
            src_port: Some(40_000 + port),
            from_management_zone: false,
            occurred_at: now,
        };
        scan_finding =
            port_scan::evaluate_drop_event(&drop_sig, 1, &mem, &rep_with_ip, &allowlist, &[], now);
    }
    let scan_finding = scan_finding.expect("port scan em 15 portas");
    let scan_facts = FirewallThreatDataset::new(&scan_finding).facts();
    assert_eq!(scan_facts[fields::FIREWALL_SCAN_PORTS], json!(15));
    assert_eq!(scan_facts[fields::FIREWALL_REPUTATION_HIT], json!(true));
    assert_eq!(scan_facts[fields::FIREWALL_THREAT_KIND], json!("port_scan"));

    // 5. Unusual destination por país monitorado: NÃO emite firewallReputationHit.
    let mut watched_allow = NativeAllowlist::default();
    watched_allow.watched_countries.insert("KP".into());
    let watched_window = DetectionWindowInput {
        geoip_available: true,
        egress_flows: vec![EgressFlowSample {
            src_ip: "192.168.1.50".parse().unwrap(),
            src_device_id: None,
            dst_ip: "45.33.32.157".parse().unwrap(),
            dst_port: 443,
            proto: Protocol::Tcp,
            first_seen_at: now,
            last_seen_at: now,
            seen_timestamps: vec![now],
            conn_count: 5,
            bytes_out: 100_000,
            bytes_in: 0,
            country: Some("KP".into()),
            asn: Some(64501),
            asn_org: None,
        }],
        ..beacon_window
    };
    let unusual_hits = unusual_dest::evaluate_window(
        &watched_window,
        &HashSet::new(),
        &HashSet::new(),
        &rep,
        &watched_allow,
        &[],
        now,
    );
    assert_eq!(unusual_hits.len(), 1);
    let unusual_facts = FirewallThreatDataset::new(&unusual_hits[0]).facts();
    assert_eq!(
        unusual_facts[fields::FIREWALL_THREAT_KIND],
        json!("unusual_destination")
    );
    assert!(unusual_facts.get(fields::FIREWALL_REPUTATION_HIT).is_none());
}

/// `CORE-03`: verifica que `Notice::ReputationReloaded` faz ida e volta no fio
/// e incrementa `EventBus::reputation_generation` ao ser entregue de outro processo.
#[test]
fn core03_notice_reputation_reloaded_roundtrip_e_avanca_geracao() {
    let notice = Notice::ReputationReloaded {
        origin: "lider-a".into(),
    };
    let encoded = notice.encode().expect("cabe no pg_notify");
    assert_eq!(Notice::decode(&encoded).unwrap(), notice);

    let bus = EventBus::create();
    assert_eq!(bus.reputation_generation(), 0);
    bus.apply_remote_reputation_reloaded();
    assert_eq!(bus.reputation_generation(), 1);
}
