//! Testes de integração em SQLite em memória (migrations PG+SQLite,
//! `begin_write`, reputação, `known_services`, `suppressions`, `FirewallMemory`).

use chrono::Utc;
use sea_orm::{
    ActiveModelTrait, ConnectionTrait, Database, DatabaseBackend, EntityTrait, Set, Statement,
};
use serde_json::json;

use crate::{
    detection::{
        consumer::convert_flow_window,
        known_services::{self, ApproveKnownServiceInput},
        suppressions_service::{self, CreateSuppressionInput},
        DetectionEngine, KnownServiceKey, NativeAllowlist, ThreatKind,
    },
    driver::ExposedPort,
    entities::{firewall_reputation_entries, firewall_reputation_feeds, firewall_targets},
    memory::FirewallMemory,
    migrations::{MigratorTrait, TestMigrator},
    model::{Protocol, RuleDirection},
    reputation::{self, CreateCustomFeedInput, ReputationStore},
    traffic::model::{
        DynamicAddressListHit, FlowWindowSummary, TopDropSource, TrafficSourceKind,
        ZoneCounterSummary,
    },
};

async fn sqlite_db() -> sea_orm::DatabaseConnection {
    let db = Database::connect("sqlite::memory:")
        .await
        .expect("sqlite memory");
    db.execute_raw(Statement::from_string(
        DatabaseBackend::Sqlite,
        "PRAGMA foreign_keys = ON;",
    ))
    .await
    .expect("pragma");
    TestMigrator::up(&db, None).await.expect("migrations up");
    db
}

async fn seed_target(db: &sea_orm::DatabaseConnection, name: &str) -> firewall_targets::Model {
    let now = Utc::now();
    firewall_targets::ActiveModel {
        name: Set(name.to_owned()),
        target_kind: Set("linux_agent".to_owned()),
        driver_kind: Set("debian_nftables".to_owned()),
        probe_id: Set(None),
        device_id: Set(None),
        site_id: Set(None),
        enabled: Set(true),
        coexistence_mode: Set("coexist_isolated_table".to_owned()),
        management_guard_json: Set(json!({})),
        desired_revision_id: Set(None),
        applied_revision_id: Set(None),
        pending_revision_id: Set(None),
        observed_state_hash: Set(None),
        drift_status: Set("synced".to_owned()),
        last_inspected_at: Set(None),
        pending_tx_id: Set(None),
        pending_confirm_deadline: Set(None),
        capabilities_json: Set(None),
        unmanaged_warning_json: Set(None),
        created_at: Set(now.into()),
        updated_at: Set(now.into()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("seed target")
}

#[tokio::test]
async fn feeds_basicos_nascem_ligados_e_recarregam_indice_em_memoria() {
    let db = sqlite_db().await;
    let store = ReputationStore::new(true);

    reputation::ensure_builtin_feeds(&db)
        .await
        .expect("seed feeds");
    // Idempotência: chamar de novo não duplica.
    reputation::ensure_builtin_feeds(&db)
        .await
        .expect("seed feeds idempotente");

    let overview = reputation::list_feeds(&db, &store).await.expect("list");
    assert!(overview.enabled, "reputação nasce ligada por padrão (#45)");
    assert_eq!(overview.feeds.len(), 5);
    let enabled_slugs: Vec<&str> = overview
        .feeds
        .iter()
        .filter(|f| f.enabled)
        .map(|f| f.slug.as_str())
        .collect();
    assert_eq!(
        enabled_slugs,
        vec!["spamhaus_drop", "firehol_level1", "abusech_feodo"]
    );

    // Insere uma entrada simulada no feed ativo e recarrega o índice.
    let feodo = overview
        .feeds
        .iter()
        .find(|f| f.slug == "abusech_feodo")
        .unwrap();
    firewall_reputation_entries::ActiveModel {
        feed_id: Set(feodo.id),
        cidr: Set("45.33.32.156/32".to_owned()),
        ip_version: Set(4),
        label: Set(Some("BotnetC2".to_owned())),
        updated_at: Set(Utc::now().into()),
        ..Default::default()
    }
    .insert(&db)
    .await
    .expect("entry");

    let loaded = reputation::reload_index_from_db(&db, &store)
        .await
        .expect("reload");
    assert_eq!(loaded, 1);
    assert!(store.lookup("45.33.32.156".parse().unwrap()).is_some());

    // Desligar globalmente persiste em system_settings e desativa lookups.
    let _ = reputation::set_global_enabled(&db, &store, None, false)
        .await
        .expect("disable global");
    assert!(!reputation::is_globally_enabled(&db).await.unwrap());
    assert!(store.lookup("45.33.32.156".parse().unwrap()).is_none());

    // Anti-SSRF bloqueia criação de feed customizado apontando para loopback/metadados.
    assert!(reputation::create_custom_feed(
        &db,
        CreateCustomFeedInput {
            name: "Interno".into(),
            url: "https://169.254.169.254/latest".into(),
            kind: None,
            enabled: None,
        },
    )
    .await
    .is_err());

    // Não permite excluir feed embutido.
    assert!(reputation::delete_custom_feed(&db, &store, None, feodo.id)
        .await
        .is_err());

    // Permite criar e excluir feed customizado HTTPS público válido.
    let custom = reputation::create_custom_feed(
        &db,
        CreateCustomFeedInput {
            name: "Minha Lista".into(),
            url: "https://example.org/blocklist.txt".into(),
            kind: Some("attackers".into()),
            enabled: Some(true),
        },
    )
    .await
    .expect("custom feed");
    assert!(!custom.is_builtin);
    reputation::delete_custom_feed(&db, &store, None, custom.id)
        .await
        .expect("delete custom");
    let remaining = firewall_reputation_feeds::Entity::find()
        .all(&db)
        .await
        .unwrap();
    assert_eq!(remaining.len(), 5);
}

#[tokio::test]
async fn known_services_e_suppressions_funcionam_ponta_a_ponta() {
    let db = sqlite_db().await;
    let target = seed_target(&db, "srv-web").await;
    let now = Utc::now();

    let created = known_services::bootstrap_imported_ports(
        &db,
        target.id,
        &[
            ExposedPort {
                proto: Protocol::Tcp,
                port: 443,
                zone: Some("wan".into()),
                rule_id: None,
            },
            ExposedPort {
                proto: Protocol::Tcp,
                port: 80,
                zone: Some("wan".into()),
                rule_id: None,
            },
        ],
        now,
    )
    .await
    .expect("bootstrap");
    assert_eq!(created, 2);
    // Idempotência
    assert_eq!(
        known_services::bootstrap_imported_ports(
            &db,
            target.id,
            &[ExposedPort {
                proto: Protocol::Tcp,
                port: 443,
                zone: Some("wan".into()),
                rule_id: None,
            }],
            now,
        )
        .await
        .unwrap(),
        0
    );

    let keys = known_services::load_approved_keys(&db, target.id)
        .await
        .unwrap();
    assert!(keys.contains(&KnownServiceKey::new("tcp", 443)));

    // Supressão válida + supressão expirada.
    let active = suppressions_service::create(
        &db,
        CreateSuppressionInput {
            target_id: Some(target.id),
            threat_kind: Some("port_scan".into()),
            match_type: "cidr".into(),
            match_value: "10.20.0.0/16".into(),
            reason: Some("Scanner interno".into()),
            expires_at: Some(now + chrono::Duration::hours(2)),
        },
        None,
        now,
    )
    .await
    .expect("create active");

    let _expired = suppressions_service::create(
        &db,
        CreateSuppressionInput {
            target_id: None,
            threat_kind: None,
            match_type: "country".into(),
            match_value: "br".into(),
            reason: None,
            expires_at: Some(now - chrono::Duration::minutes(5)),
        },
        None,
        now,
    )
    .await
    .expect("create expired");

    let rules = suppressions_service::load_active_rules(&db, target.id, now)
        .await
        .unwrap();
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0].match_value, "10.20.0.0/16");

    suppressions_service::delete(&db, active.id)
        .await
        .expect("delete");
    assert!(suppressions_service::load_active_rules(&db, target.id, now)
        .await
        .unwrap()
        .is_empty());

    // ApproveKnownServiceInput valida porta/proto.
    let _ = ApproveKnownServiceInput {
        proto: "tcp".into(),
        port: 8443,
        status: Some("approved".into()),
        notes: None,
    };
}

#[tokio::test]
async fn ponte_flow_window_summary_alimenta_detectores_e_firewall_memory_reset_zera() {
    use netmonitor_core::memory::IdKeyedMemory;

    let db = sqlite_db().await;
    let target = seed_target(&db, "gw-mikrotik").await;
    let fw_mem = FirewallMemory::new();
    let engine = DetectionEngine::new(&fw_mem, ReputationStore::new(true));
    let now = Utc::now();

    let summary = FlowWindowSummary {
        target_id: target.id,
        window_start: now - chrono::Duration::seconds(60),
        window_end: now,
        window_secs: 60,
        source_kind: TrafficSourceKind::Rollup1m,
        zone_counters: vec![ZoneCounterSummary {
            zone_id: "wan".into(),
            direction: RuleDirection::Input,
            allowed_bytes: 100_000,
            allowed_packets: 100,
            allowed_pps: 2.0,
            dropped_packets: 500,
            dropped_pps: 8.0,
            rejected_packets: 0,
            rejected_pps: 0.0,
            syn_packets: 500,
            syn_pps: 10.0,
            udp_packets: 0,
            udp_pps: 0.0,
            icmp_packets: 0,
            icmp_pps: 0.0,
            invalid_packets: 0,
            invalid_pps: 0.0,
            new_conns: 100,
            new_conns_per_sec: 2.0,
            active_conns: 50,
            conntrack_usage_pct: 5.0,
        }],
        top_drop_sources: vec![TopDropSource {
            src_ip: "45.33.32.156".parse().unwrap(),
            distinct_dst_ports: 22,
            sample_dst_ports: vec![22, 23, 80, 443, 8291],
            drop_hits: 44,
            syn_only_count: 44,
            proto: "tcp".into(),
            country: Some("RU".into()),
            asn: Some(64500),
            asn_org: Some("Transit".into()),
        }],
        auth_port_bursts: vec![],
        egress_flows: vec![],
        inbound_accepted_ports: vec![],
        dynamic_address_list_hits: vec![DynamicAddressListHit {
            list_name: "nm-detect-brute".into(),
            address: "45.33.32.200".into(),
            timeout_remaining_secs: Some(3600),
            comment: None,
            already_blocked_by_rule: true,
        }],
        rule_hits: vec![],
    };

    let input = convert_flow_window(&summary, &target, 1, 14);
    let findings = engine.evaluate_window_pure(
        &input,
        &std::collections::HashSet::new(),
        &std::collections::HashSet::new(),
        &std::collections::HashSet::new(),
        &[],
        &NativeAllowlist::default(),
        &[],
        now,
    );
    assert!(findings.iter().any(|f| f.kind == ThreatKind::PortScan));
    assert!(findings.iter().any(|f| f.kind == ThreatKind::BruteForce));

    // ADR 028: reset na FirewallMemory composta limpa ThreatDetectionMemory!
    fw_mem.reset();
    let (st, _) = engine.memory().record_scan_hit(
        target.id,
        "45.33.32.156".parse().unwrap(),
        Some(80),
        false,
        now,
    );
    assert_eq!(st.ports.len(), 1);
}

#[tokio::test]
async fn allowlist_nativa_hidrata_do_banco_e_management_guard_marca_origens() {
    use netmonitor_core::models::_entities::{devices, monitors, probes};

    let db = sqlite_db().await;
    let now = Utc::now();

    // Dispositivo próprio do NetMonitor + syslog_server_address.
    let central_dev = devices::ActiveModel {
        name: Set("NetMonitor Central".into()),
        r#type: Set("server".into()),
        ip_address: Set(Some("10.0.0.10".into())),
        syslog_server_address: Set(Some("10.0.0.11".into())),
        system_key: Set(Some("netmonitor".into())),
        is_monitored: Set(true),
        snmp_enabled: Set(false),
        created_at: Set(now.into()),
        updated_at: Set(now.into()),
        ..Default::default()
    }
    .insert(&db)
    .await
    .expect("seed central dev");

    probes::ActiveModel {
        name: Set("probe-edge".into()),
        token_hash: Set("hash-probe-edge".into()),
        status: Set("online".into()),
        device_id: Set(Some(central_dev.id)),
        configuration: Set(Some(json!({ "ip": "10.0.0.12" }))),
        created_at: Set(now.into()),
        updated_at: Set(now.into()),
        ..Default::default()
    }
    .insert(&db)
    .await
    .expect("seed probe");

    monitors::ActiveModel {
        name: Set("Ping DNS".into()),
        r#type: Set("ping".into()),
        configuration: Set(json!({ "host": "1.1.1.1" })),
        interval_seconds: Set(60),
        timeout_seconds: Set(5),
        retry_count: Set(1),
        enabled: Set(true),
        status: Set("up".into()),
        created_at: Set(now.into()),
        updated_at: Set(now.into()),
        ..Default::default()
    }
    .insert(&db)
    .await
    .expect("seed monitor");

    let fw_mem = FirewallMemory::new();
    let engine = DetectionEngine::new(&fw_mem, ReputationStore::new(true));
    engine.refresh_allowlist_if_stale(&db).await;

    let allow = engine.current_allowlist();
    assert!(allow.is_netmonitor_origin("10.0.0.10".parse().unwrap()));
    assert!(allow.is_netmonitor_origin("10.0.0.11".parse().unwrap()));
    assert!(allow.is_netmonitor_origin("10.0.0.12".parse().unwrap()));
    assert!(allow
        .known_monitor_dests
        .contains(&"1.1.1.1".parse().unwrap()));

    // `convert_flow_window` marca `from_management_zone` a partir de `management_guard_json`.
    let mut target = seed_target(&db, "gw-mgmt").await;
    target.management_guard_json = json!({
        "enabled": true,
        "preserveManagementCidrs": ["10.99.0.0/24"]
    });
    let summary = FlowWindowSummary {
        target_id: target.id,
        window_start: now - chrono::Duration::seconds(60),
        window_end: now,
        window_secs: 60,
        source_kind: TrafficSourceKind::Rollup1m,
        zone_counters: vec![],
        top_drop_sources: vec![TopDropSource {
            src_ip: "10.99.0.5".parse().unwrap(),
            distinct_dst_ports: 20,
            sample_dst_ports: vec![22, 80],
            drop_hits: 30,
            syn_only_count: 30,
            proto: "tcp".into(),
            country: None,
            asn: None,
            asn_org: None,
        }],
        auth_port_bursts: vec![],
        egress_flows: vec![],
        inbound_accepted_ports: vec![],
        dynamic_address_list_hits: vec![],
        rule_hits: vec![],
    };
    let input = convert_flow_window(&summary, &target, 1, 10);
    assert!(input.top_drop_sources[0].from_management_zone);
}

#[tokio::test]
async fn get_firewall_threats_filtra_target_id_antes_do_limit() {
    use netmonitor_core::{
        ai::{args::ToolArgs, tools::AiToolHandler},
        models::_entities::alert_events,
    };

    let db = sqlite_db().await;
    let target_a = seed_target(&db, "srv-a").await;
    let target_b = seed_target(&db, "srv-b").await;
    let now = Utc::now();

    // Insere 2 alertas abertos mais antigos para o alvo B.
    for i in 1..=2 {
        let started = now - chrono::Duration::minutes(60 - i);
        alert_events::ActiveModel {
            scope_key: Set(Some(format!(
                "firewall:port_scan:{}:45.33.9.{i}",
                target_b.id
            ))),
            status: Set("active".into()),
            severity: Set("warning".into()),
            started_at: Set(started.into()),
            message: Set(Some(format!("Scan alvo B #{i}"))),
            data: Set(Some(json!({
                "targetId": target_b.id,
                "targetName": target_b.name,
                "threatKind": "port_scan",
            }))),
            created_at: Set(started.into()),
            updated_at: Set(started.into()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .expect("insert alert B");
    }

    // Insere 25 alertas abertos MAIS RECENTES para o alvo A (mais que o limite padrão 20).
    for i in 1..=25 {
        let started = now - chrono::Duration::seconds(30 - i);
        alert_events::ActiveModel {
            scope_key: Set(Some(format!(
                "firewall:port_scan:{}:45.33.1.{i}",
                target_a.id
            ))),
            status: Set("active".into()),
            severity: Set("warning".into()),
            started_at: Set(started.into()),
            message: Set(Some(format!("Scan alvo A #{i}"))),
            data: Set(Some(json!({
                "targetId": target_a.id,
                "targetName": target_a.name,
                "threatKind": "port_scan",
            }))),
            created_at: Set(started.into()),
            updated_at: Set(started.into()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .expect("insert alert A");
    }

    let mut ctx = loco_rs::tests_cfg::app::get_app_context().await;
    ctx.db = db;

    let tool = crate::detection::ai_tools::GetFirewallThreats;
    let output = tool
        .execute(
            &ctx,
            &ToolArgs::from_value(json!({ "target_id": target_b.id, "limit": 10 })),
        )
        .await
        .expect("execute tool");

    let threats = output.data["threats"].as_array().expect("threats array");
    assert_eq!(
        threats.len(),
        2,
        "deve devolver os 2 alertas do alvo B mesmo atrás de 25 alertas recentes do alvo A"
    );
    assert!(threats
        .iter()
        .all(|t| t["targetId"].as_i64() == Some(target_b.id)));
}
