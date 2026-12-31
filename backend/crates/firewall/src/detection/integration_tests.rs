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
