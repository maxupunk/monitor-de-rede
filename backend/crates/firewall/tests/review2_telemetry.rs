//! Testes de reprodução da revisão independente de telemetria, detecção e
//! reputação (`@rev-telemetria`).
//!
//! Cada teste afirma o comportamento CORRETO esperado para um bug real.
//! Enquanto o bug existir, o teste falha; após a correção por `@fix-central`,
//! todos devem passar.

use std::{
    collections::{HashMap, HashSet},
    io::Write,
    net::IpAddr,
};

use chrono::{Duration, TimeZone, Utc};
use flate2::{write::GzEncoder, Compression};
use netmonitor_firewall::{
    detection::{
        detectors::{
            beaconing, brute_force, flood_ddos,
            hourly_baseline::{
                self, DayKind, HourlyBaselineEvaluationInput, HourlyMetric, HourlySlotStats,
            },
            port_scan, unusual_dest,
        },
        memory::{ThreatDetectionMemory, BEACON_RING_CAPACITY},
        suppressions::NativeAllowlist,
        types::{
            DetectionWindowInput, DropEventSignal, DynamicAddressListHit, EgressFlowSample,
            TcpFlags, ThreatSeverity, ZoneCounterWindow,
        },
        AuthLogEvent, FirewallThreatDataset,
    },
    model::{CanonicalRuleset, DriverKind, Protocol},
    reputation::{
        validate_feed_url, validate_resolved_ips, IndexInputEntry, ReputationFeedKind,
        ReputationIndex, ReputationStore,
    },
    traffic::{
        aggregator::{TargetTrafficAggregator, MAX_TRACKED_FLOWS},
        enrich::TargetEnrichmentIndex,
        flow_collector::{decode_flow_packet, FlowTemplateCache},
        geoip::GeoIpEnricher,
        model::{FirewallDropEvent, NormalizedFlowDelta, TrafficSourceKind, TrafficVerdict},
    },
};

fn make_drop(
    target_id: i64,
    src_ip: IpAddr,
    dst_port: u16,
    at: chrono::DateTime<Utc>,
) -> FirewallDropEvent {
    FirewallDropEvent {
        target_id,
        device_id: Some(1),
        occurred_at: at,
        src_ip,
        dst_ip: "198.51.100.10".parse().unwrap(),
        src_port: Some(50_000),
        dst_port: Some(dst_port),
        proto: "tcp".into(),
        in_iface: Some("eth0".into()),
        out_iface: None,
        verdict: TrafficVerdict::Drop,
        rule_short_id: None,
        tcp_flags: None,
        packet_len: 60,
    }
}

/// T-01: Em operação 24/7 sem aba SSE (`build_sse_payloads` nunca chamado),
/// fluxos antigos (> 60 s) precisam ser podados antes de rejeitar novos fluxos
/// por `MAX_TRACKED_FLOWS`, caso contrário a detecção 24/7 e `list_all_flows`
/// ficam permanentemente cegas.
#[test]
fn t01_aggregator_prunes_expired_flows_without_sse_subscribers() {
    let t0 = Utc.with_ymd_and_hms(2026, 12, 31, 10, 0, 0).unwrap();
    let mut agg = TargetTrafficAggregator::new(1, "gw-openwrt".into(), DriverKind::OpenwrtFw4);
    let index = TargetEnrichmentIndex::default();
    let inv = HashMap::new();
    let geo = GeoIpEnricher::new(std::env::temp_dir(), false);

    // Preenche o teto de MAX_TRACKED_FLOWS (2_000) em t0 sem abrir SSE.
    for i in 0..MAX_TRACKED_FLOWS as u32 {
        let ip = IpAddr::V4(std::net::Ipv4Addr::from(0x2D_21_00_00 + i));
        agg.ingest_drop(&make_drop(1, ip, 22, t0), &index, &inv, &geo);
    }

    // 2 minutos depois (todos os 2.000 fluxos de t0 já expiraram > 60s),
    // um novo ataque chega — ainda SEM nenhum assinante SSE!
    let t2 = t0 + Duration::seconds(120);
    let attacker: IpAddr = "45.33.99.1".parse().unwrap();
    for port in 1..=20_u16 {
        agg.ingest_drop(&make_drop(1, attacker, port, t2), &index, &inv, &geo);
    }

    let summary =
        agg.build_detection_summary(t2, 60, TrafficSourceKind::Rollup1m, Vec::new(), Vec::new());
    assert!(
        summary
            .top_drop_sources
            .iter()
            .any(|s| s.src_ip == attacker && s.distinct_dst_ports >= 20),
        "T-01: sem aba SSE aberta, fluxos expirados lotaram MAX_TRACKED_FLOWS e cegaram o resumo 24/7: {:?}",
        summary.top_drop_sources
    );
}

/// T-02: Anti-SSRF dos feeds de reputação deve bloquear IPv4-mapped IPv6
/// apontando para metadados de nuvem (`169.254.169.254`), benchmark (`198.18.0.1`)
/// e `0.0.0.0`.
#[test]
fn t02_reputation_ssrf_blocks_ipv4_mapped_ipv6_metadata_and_reserved() {
    for bad_url in [
        "https://[::ffff:169.254.169.254]/latest/meta-data",
        "https://[::ffff:198.18.0.1]/list.txt",
        "https://[::ffff:0.0.0.0]/list.txt",
    ] {
        assert!(
            validate_feed_url(bad_url).is_err(),
            "T-02: validate_feed_url aceitou URL SSRF IPv4-mapped IPv6: {bad_url}"
        );
    }

    for bad_ip in [
        "::ffff:169.254.169.254",
        "::ffff:198.18.0.1",
        "::ffff:0.0.0.1",
    ] {
        let ip: IpAddr = bad_ip.parse().unwrap();
        assert!(
            validate_resolved_ips(&[ip]).is_err(),
            "T-02: validate_resolved_ips aceitou IP SSRF IPv4-mapped IPv6: {bad_ip}"
        );
    }
}

/// T-03a: `beaconing` publica `firewallBeaconScore` na escala `0.0..=1.0` (>= 0.80)
/// compatível com o template `fw_egress_beacon` (`>= 0.80`) e `firewallThreatKind`.
#[test]
fn t03a_beaconing_dataset_score_matches_fw_egress_beacon_template() {
    let now = Utc.with_ymd_and_hms(2026, 12, 31, 12, 0, 0).unwrap();
    let mem = ThreatDetectionMemory::new();
    let rep = ReputationStore::new(true);
    let allow = NativeAllowlist::default();

    let base = now - Duration::minutes(40);
    let ts: Vec<_> = (0..12).map(|i| base + Duration::seconds(i * 180)).collect();
    let beacon_win = DetectionWindowInput {
        target_id: 1,
        target_name: "srv-1".into(),
        site_id: Some(1),
        device_id: Some(1),
        window_start: base,
        window_end: now,
        window_secs: 60,
        total_targets_in_fleet: 1,
        geoip_available: true,
        target_history_days: 14,
        active_link_test: false,
        zone_counters: vec![],
        top_drop_sources: vec![],
        auth_port_bursts: vec![],
        egress_flows: vec![EgressFlowSample {
            src_ip: "192.168.1.10".parse().unwrap(),
            src_device_id: None,
            dst_ip: "45.33.32.156".parse().unwrap(),
            dst_port: 4444,
            proto: Protocol::Tcp,
            first_seen_at: base,
            last_seen_at: now,
            seen_timestamps: ts,
            conn_count: 12,
            bytes_out: 12 * 512,
            bytes_in: 12 * 256,
            country: Some("RU".into()),
            asn: Some(64500),
            asn_org: Some("Unknown".into()),
        }],
        inbound_accepted_ports: vec![],
        dynamic_address_list_hits: vec![],
    };
    let findings = beaconing::evaluate_window(&beacon_win, &mem, &rep, &allow, &[], now);
    assert_eq!(findings.len(), 1);
    let ctx = FirewallThreatDataset::new(&findings[0]).into_evaluation_context();
    let score = ctx.dataset["firewallBeaconScore"]
        .as_f64()
        .expect("firewallBeaconScore numérico");
    assert!(
        (0.80..=1.0).contains(&score),
        "T-03a: firewallBeaconScore deve estar na escala 0.80..=1.0 de fw_egress_beacon, mas veio {score}"
    );
    assert_eq!(
        ctx.dataset["firewallThreatKind"],
        serde_json::json!("suspicious_egress_beacon")
    );
}

/// T-03b: `brute_force` (`possibleCompromise`) deve satisfazer `fw_brute_force`
/// (`firewallBruteAttempts >= 10`).
#[test]
fn t03b_brute_force_compromise_matches_fw_brute_force_template() {
    let now = Utc.with_ymd_and_hms(2026, 12, 31, 12, 0, 0).unwrap();
    let mem = ThreatDetectionMemory::new();
    let rep = ReputationStore::new(true);
    let allow = NativeAllowlist::default();

    let fail_ev = AuthLogEvent {
        success: false,
        src_ip: "45.33.32.50".parse().unwrap(),
        username: Some("admin".into()),
        service: "ssh".into(),
        default_port: 22,
    };
    for i in 0..10 {
        let _ = brute_force::evaluate_auth_log(
            1,
            "srv-1",
            None,
            None,
            &fail_ev,
            false,
            &mem,
            &rep,
            &allow,
            &[],
            now + Duration::seconds(i),
        );
    }
    let ok_ev = AuthLogEvent {
        success: true,
        ..fail_ev
    };
    let compromise = brute_force::evaluate_auth_log(
        1,
        "srv-1",
        None,
        None,
        &ok_ev,
        false,
        &mem,
        &rep,
        &allow,
        &[],
        now + Duration::seconds(20),
    )
    .expect("comprometimento detectado");
    let ctx = FirewallThreatDataset::new(&compromise).into_evaluation_context();
    assert!(
        ctx.dataset["firewallBruteAttempts"]
            .as_f64()
            .unwrap_or(0.0)
            >= 10.0,
        "T-03b: possibleCompromise emitiu firewallBruteAttempts={} (< 10 exigido por fw_brute_force)",
        ctx.dataset["firewallBruteAttempts"]
    );
}

/// T-03c: `port_scan` (RouterOS `nm-detect-scan`, stealth scan em 1 porta)
/// deve emitir `firewallThreatKind == "port_scan"` para casar com `fw_port_scan`.
#[test]
fn t03c_port_scan_routeros_and_stealth_match_fw_port_scan_template() {
    let now = Utc.with_ymd_and_hms(2026, 12, 31, 12, 0, 0).unwrap();
    let mem = ThreatDetectionMemory::new();
    let rep = ReputationStore::new(true);
    let allow = NativeAllowlist::default();

    let ps_win = DetectionWindowInput {
        target_id: 2,
        target_name: "gw-mk".into(),
        site_id: None,
        device_id: None,
        window_start: now - Duration::seconds(60),
        window_end: now,
        window_secs: 60,
        total_targets_in_fleet: 2,
        geoip_available: false,
        target_history_days: 10,
        active_link_test: false,
        zone_counters: vec![],
        top_drop_sources: vec![],
        auth_port_bursts: vec![],
        egress_flows: vec![],
        inbound_accepted_ports: vec![],
        dynamic_address_list_hits: vec![DynamicAddressListHit {
            list_name: "nm-detect-scan".into(),
            address: "45.33.32.156".parse().unwrap(),
            timeout_remaining_secs: Some(3600),
            comment: None,
            already_blocked_by_rule: true,
        }],
    };
    let ps_findings = port_scan::evaluate_window(&ps_win, &mem, &rep, &allow, &[], now);
    assert_eq!(ps_findings.len(), 1);
    let ps_ctx = FirewallThreatDataset::new(&ps_findings[0]).into_evaluation_context();
    assert_eq!(
        ps_ctx.dataset["firewallThreatKind"],
        serde_json::json!("port_scan")
    );

    let xmas = TcpFlags {
        fin: true,
        psh: true,
        urg: true,
        ..Default::default()
    };
    let mut hit = None;
    for _ in 0..5 {
        hit = port_scan::evaluate_drop_event(
            &DropEventSignal {
                target_id: 1,
                target_name: "srv-1".into(),
                site_id: None,
                device_id: None,
                occurred_at: now,
                src_ip: "45.33.32.201".parse().unwrap(),
                dst_ip: "203.0.113.10".parse().unwrap(),
                src_port: Some(45_000),
                dst_port: Some(80),
                proto: Protocol::Tcp,
                tcp_flags: Some(xmas),
                from_management_zone: false,
            },
            2,
            &mem,
            &rep,
            &allow,
            &[],
            now,
        );
    }
    let stealth = hit.expect("stealth scan disparado");
    let stealth_ctx = FirewallThreatDataset::new(&stealth).into_evaluation_context();
    assert_eq!(
        stealth_ctx.dataset["firewallThreatKind"],
        serde_json::json!("port_scan")
    );
}

/// T-03d: `unusual_destination` para `watched_country` / `unseen_geo_asn`
/// emite `firewallThreatKind == "unusual_destination"` para casar com `fw_unusual_destination`.
#[test]
fn t03d_unusual_dest_watched_country_populates_alert_fact() {
    let now = Utc.with_ymd_and_hms(2026, 12, 31, 12, 0, 0).unwrap();
    let rep = ReputationStore::new(true);
    let mut watched_allow = NativeAllowlist::default();
    watched_allow.watched_countries.insert("KP".into());
    let ud_win = DetectionWindowInput {
        target_id: 3,
        target_name: "srv-app".into(),
        site_id: None,
        device_id: None,
        window_start: now - Duration::seconds(60),
        window_end: now,
        window_secs: 60,
        total_targets_in_fleet: 1,
        geoip_available: true,
        target_history_days: 14,
        active_link_test: false,
        zone_counters: vec![],
        top_drop_sources: vec![],
        auth_port_bursts: vec![],
        egress_flows: vec![EgressFlowSample {
            src_ip: "192.168.1.25".parse().unwrap(),
            src_device_id: None,
            dst_ip: "45.33.32.10".parse().unwrap(),
            dst_port: 443,
            proto: Protocol::Tcp,
            first_seen_at: now,
            last_seen_at: now,
            seen_timestamps: vec![now],
            conn_count: 5,
            bytes_out: 2_000_000,
            bytes_in: 0,
            country: Some("KP".into()),
            asn: Some(64500),
            asn_org: Some("Transit".into()),
        }],
        inbound_accepted_ports: vec![],
        dynamic_address_list_hits: vec![],
    };
    let ud_findings = unusual_dest::evaluate_window(
        &ud_win,
        &HashSet::new(),
        &HashSet::new(),
        &rep,
        &watched_allow,
        &[],
        now,
    );
    assert_eq!(ud_findings.len(), 1);
    let ud_ctx = FirewallThreatDataset::new(&ud_findings[0]).into_evaluation_context();
    assert_eq!(
        ud_ctx.dataset["firewallThreatKind"],
        serde_json::json!("unusual_destination")
    );
}

/// T-03e (regressão do fix de `templates.rs`): quando `flood_ddos` (ou qualquer
/// detector cuja regra avalia `firewallThreatKind == "..."`) emite recuperação
/// (`recovered: true`), `FirewallThreatDataset::facts()` NÃO pode publicar
/// `firewallThreatKind == "flood_ddos"`, senão `alerts::manager::evaluate`
/// marca `fw_flood_ddos` em `matched` e re-dispara o alerta em vez de fechá-lo!
#[test]
fn t03e_recovery_dataset_must_not_match_threat_kind_rule() {
    let now = Utc.with_ymd_and_hms(2026, 12, 31, 12, 0, 0).unwrap();
    let mem = ThreatDetectionMemory::new();
    let make_win = |syn_pps: f64, dt_secs: i64| DetectionWindowInput {
        target_id: 3,
        target_name: "edge-deb".into(),
        site_id: Some(1),
        device_id: Some(3),
        window_start: now + Duration::seconds(dt_secs - 60),
        window_end: now + Duration::seconds(dt_secs),
        window_secs: 60,
        total_targets_in_fleet: 1,
        geoip_available: false,
        target_history_days: 10,
        active_link_test: false,
        zone_counters: vec![ZoneCounterWindow {
            zone_id: "wan".into(),
            direction: "input".into(),
            syn_pps,
            ..Default::default()
        }],
        top_drop_sources: vec![],
        auth_port_bursts: vec![],
        egress_flows: vec![],
        inbound_accepted_ports: vec![],
        dynamic_address_list_hits: vec![],
    };

    // Ativa flood em t0 e recupera após 2 janelas abaixo de 70%.
    let _ = flood_ddos::evaluate_window(&make_win(300.0, 0), &mem, now);
    let _ = flood_ddos::evaluate_window(&make_win(20.0, 60), &mem, now + Duration::seconds(60));
    let recovered =
        flood_ddos::evaluate_window(&make_win(10.0, 120), &mem, now + Duration::seconds(120));
    assert_eq!(recovered.len(), 1);
    assert!(recovered[0].recovered);

    let ctx = FirewallThreatDataset::new(&recovered[0]).into_evaluation_context();
    assert!(ctx.recovered);
    assert_ne!(
        ctx.dataset.get("firewallThreatKind"),
        Some(&serde_json::json!("flood_ddos")),
        "T-03e: dataset de recuperação manteve firewallThreatKind=\"flood_ddos\"; manager::evaluate vai colocar fw_flood_ddos em `matched` e NUNCA fechar o alerta!"
    );
}

/// T-04a: Template Set IPFIX contendo campo de comprimento variável (`0xFFFF`)
/// não pode dessincronizar o offset e envenenar `FlowTemplateCache` registrando
/// campos seguintes como um novo template forjado.
#[test]
fn t04a_ipfix_variable_length_field_must_not_poison_template_cache() {
    let exporter: IpAddr = "192.168.88.1".parse().unwrap();
    let now = Utc::now();
    let mut cache = FlowTemplateCache::default();

    let mut tpl_set = Vec::new();
    tpl_set.extend_from_slice(&2_u16.to_be_bytes());
    let set_len: u16 = 4 + 4 + 4 * 4;
    tpl_set.extend_from_slice(&set_len.to_be_bytes());
    tpl_set.extend_from_slice(&256_u16.to_be_bytes());
    tpl_set.extend_from_slice(&4_u16.to_be_bytes());
    for (ft, fl) in [(95_u16, 0xFFFF_u16), (257, 2), (8, 4), (12, 4)] {
        tpl_set.extend_from_slice(&ft.to_be_bytes());
        tpl_set.extend_from_slice(&fl.to_be_bytes());
    }

    let total_len = (16 + tpl_set.len()) as u16;
    let mut pkt = Vec::new();
    pkt.extend_from_slice(&10_u16.to_be_bytes());
    pkt.extend_from_slice(&total_len.to_be_bytes());
    pkt.extend_from_slice(&0_u32.to_be_bytes());
    pkt.extend_from_slice(&1_u32.to_be_bytes());
    pkt.extend_from_slice(&99_u32.to_be_bytes());
    pkt.extend_from_slice(&tpl_set);

    let _ = decode_flow_packet(&pkt, exporter, 1, now, &mut cache);
    assert!(
        cache.get(exporter, 99, 256).is_none(),
        "template 256 com campo 0xFFFF deve ser rejeitado"
    );
    assert!(
        cache.get(exporter, 99, 257).is_none(),
        "T-04a: dessincronização em campo 0xFFFF envenenou o cache com template forjado 257!"
    );
}

/// T-04b: Campo IPFIX Enterprise-Specific (`0x8000 | 8`) não pode colidir com
/// o campo IANA 8 (`sourceIPv4Address`) e corromper `src_ip`.
#[test]
fn t04b_ipfix_enterprise_field_must_not_overwrite_iana_src_ip() {
    let exporter: IpAddr = "192.168.88.1".parse().unwrap();
    let now = Utc::now();
    let mut cache = FlowTemplateCache::default();

    let mut tpl_set = Vec::new();
    tpl_set.extend_from_slice(&2_u16.to_be_bytes());
    let tpl_len: u16 = 4 + 4 + 4 + 4 + 8;
    tpl_set.extend_from_slice(&tpl_len.to_be_bytes());
    tpl_set.extend_from_slice(&260_u16.to_be_bytes());
    tpl_set.extend_from_slice(&3_u16.to_be_bytes());
    tpl_set.extend_from_slice(&8_u16.to_be_bytes());
    tpl_set.extend_from_slice(&4_u16.to_be_bytes());
    tpl_set.extend_from_slice(&12_u16.to_be_bytes());
    tpl_set.extend_from_slice(&4_u16.to_be_bytes());
    tpl_set.extend_from_slice(&(0x8000_u16 | 8).to_be_bytes());
    tpl_set.extend_from_slice(&4_u16.to_be_bytes());
    tpl_set.extend_from_slice(&14988_u32.to_be_bytes());

    let mut data_set = Vec::new();
    data_set.extend_from_slice(&260_u16.to_be_bytes());
    data_set.extend_from_slice(&(4_u16 + 12).to_be_bytes());
    data_set.extend_from_slice(&[10, 0, 0, 50]);
    data_set.extend_from_slice(&[1, 1, 1, 1]);
    data_set.extend_from_slice(&[99, 99, 99, 99]);

    let total_len = (16 + tpl_set.len() + data_set.len()) as u16;
    let mut pkt = Vec::new();
    pkt.extend_from_slice(&10_u16.to_be_bytes());
    pkt.extend_from_slice(&total_len.to_be_bytes());
    pkt.extend_from_slice(&0_u32.to_be_bytes());
    pkt.extend_from_slice(&1_u32.to_be_bytes());
    pkt.extend_from_slice(&1_u32.to_be_bytes());
    pkt.extend_from_slice(&tpl_set);
    pkt.extend_from_slice(&data_set);

    let flows = decode_flow_packet(&pkt, exporter, 1, now, &mut cache);
    assert_eq!(flows.len(), 1);
    assert_eq!(
        flows[0].src_ip,
        "10.0.0.50".parse::<IpAddr>().unwrap(),
        "T-04b: campo IPFIX enterprise (0x8000|8) sobrescreveu IANA sourceIPv4Address com {}",
        flows[0].src_ip
    );
}

/// T-05: Arquivo `.csv.gz` corrompido (ex.: HTML 200 ou truncado) não pode ser
/// engolido silenciosamente como `Ok(0)` e apagar a tabela válida já carregada.
#[test]
fn t05_geoip_corrupted_country_gz_must_not_wipe_loaded_country_table() {
    let dir = tempfile::tempdir().expect("tempdir");
    let enricher = GeoIpEnricher::new(dir.path().to_path_buf(), true);
    enricher
        .load_csv_bytes(
            Some(b"200.160.0.0,200.160.255.255,BR\n"),
            Some(b"200.160.0.0,200.160.255.255,22548,\"NIC.br\"\n"),
        )
        .expect("carrega valido");
    assert_eq!(
        enricher
            .lookup("200.160.2.3".parse().unwrap())
            .and_then(|g| g.country),
        Some("BR".into())
    );

    // Disco tem country corrompido (HTML de erro) e ASN válido:
    std::fs::write(
        dir.path().join("dbip-country-lite.csv.gz"),
        b"<html>502 Bad Gateway</html>",
    )
    .unwrap();
    let mut enc = GzEncoder::new(Vec::new(), Compression::fast());
    enc.write_all(b"200.160.0.0,200.160.255.255,22548,\"NIC.br\"\n")
        .unwrap();
    std::fs::write(
        dir.path().join("dbip-asn-lite.csv.gz"),
        enc.finish().unwrap(),
    )
    .unwrap();

    // `load_from_disk` não deve aceitar silenciosamente um `.csv.gz` inválido e
    // apagar a base de países já carregada em memória.
    let _ = enricher.load_from_disk();
    assert_eq!(
        enricher
            .lookup("200.160.2.3".parse().unwrap())
            .and_then(|g| g.country),
        Some("BR".into()),
        "T-05: dbip-country-lite.csv.gz corrompido foi engolido silenciosamente e apagou a tabela Country em RAM!"
    );
}

/// T-07a: Beaconing de 60 s (padrão C2 como Cobalt Strike) durante 40 min
/// precisa ser detectado (`MIN_INTERVAL_SECS = 10 s`), não descartado porque
/// `BEACON_RING_CAPACITY = 24` só cobre `23 * 60 = 1380 s < 1800 s`.
#[test]
fn t07a_beaconing_detects_60s_c2_beacon_over_40_minutes() {
    let mem = ThreatDetectionMemory::new();
    let rep = ReputationStore::new(true);
    let allow = NativeAllowlist::default();
    let base = Utc.with_ymd_and_hms(2026, 12, 31, 2, 0, 0).unwrap();

    let mut detected = false;
    for i in 0..40_i64 {
        let t = base + Duration::seconds(i * 60);
        let win = DetectionWindowInput {
            target_id: 1,
            target_name: "srv-lan".into(),
            site_id: Some(1),
            device_id: Some(1),
            window_start: t - Duration::seconds(60),
            window_end: t,
            window_secs: 60,
            total_targets_in_fleet: 1,
            geoip_available: true,
            target_history_days: 14,
            active_link_test: false,
            zone_counters: vec![],
            top_drop_sources: vec![],
            auth_port_bursts: vec![],
            egress_flows: vec![EgressFlowSample {
                src_ip: "192.168.1.10".parse().unwrap(),
                src_device_id: None,
                dst_ip: "45.33.32.156".parse().unwrap(),
                dst_port: 4444,
                proto: Protocol::Tcp,
                first_seen_at: t,
                last_seen_at: t,
                seen_timestamps: vec![t],
                conn_count: 1,
                bytes_out: 512,
                bytes_in: 256,
                country: Some("RU".into()),
                asn: Some(64500),
                asn_org: Some("Unknown".into()),
            }],
            inbound_accepted_ports: vec![],
            dynamic_address_list_hits: vec![],
        };
        if !beaconing::evaluate_window(&win, &mem, &rep, &allow, &[], t).is_empty() {
            detected = true;
            break;
        }
    }
    assert!(
        detected,
        "T-07a: beacon C2 de 60 s durante 40 min nunca disparou (BEACON_RING_CAPACITY={BEACON_RING_CAPACITY} só alcança 23*60=1380s < 1800s)"
    );
}

/// T-07b: Uma única conexão TCP persistente (`is_new = false`, ex.: SSH/WebSocket
/// amostrada periodicamente sem novas conexões) não pode gerar `seen_timestamps`
/// periódicos no agregador nem disparar falso positivo de beaconing.
#[test]
fn t07b_persistent_connection_without_new_conns_must_not_trigger_beaconing() {
    let base = Utc.with_ymd_and_hms(2026, 12, 31, 2, 0, 0).unwrap();
    let mut agg = TargetTrafficAggregator::new(1, "gw-openwrt".into(), DriverKind::OpenwrtFw4);
    let index = TargetEnrichmentIndex::from_ruleset(
        1,
        "gw-openwrt".into(),
        vec!["192.168.1.1".parse().unwrap()],
        &CanonicalRuleset::default(),
    );
    let inv = HashMap::new();
    let geo = GeoIpEnricher::new(std::env::temp_dir(), false);
    let mem = ThreatDetectionMemory::new();
    let rep = ReputationStore::new(true);
    let allow = NativeAllowlist::default();

    let mut false_positive = false;
    for i in 0..30_i64 {
        let t = base + Duration::seconds(i * 90);
        agg.ingest_deltas(
            &[NormalizedFlowDelta {
                target_id: 1,
                observed_at: t,
                src_ip: "192.168.1.25".parse().unwrap(),
                dst_ip: "45.33.32.156".parse().unwrap(),
                src_port: Some(40_000),
                dst_port: Some(443),
                proto: "tcp".into(),
                in_iface: None,
                out_iface: None,
                verdict: TrafficVerdict::Allow,
                nat_target: None,
                rule_id: None,
                delta_bytes_out: 0,
                delta_bytes_in: 0,
                delta_packets_out: 0,
                delta_packets_in: 0,
                conns: 1,
                is_new: i == 0,
                is_short: false,
                blocked_hits: 0,
                tcp_state: Some("ESTABLISHED".into()),
            }],
            &index,
            &inv,
            &geo,
        );
        let summary =
            agg.build_detection_summary(t, 90, TrafficSourceKind::Rollup1m, Vec::new(), Vec::new());
        let egress: Vec<EgressFlowSample> = summary
            .egress_flows
            .into_iter()
            .map(|f| EgressFlowSample {
                src_ip: f.src_ip,
                src_device_id: f.src_device_id,
                dst_ip: f.dst_ip,
                dst_port: f.dst_port,
                proto: Protocol::Tcp,
                first_seen_at: f.first_seen_at,
                last_seen_at: f.last_seen_at,
                seen_timestamps: f.seen_timestamps,
                conn_count: u64::from(f.conn_count),
                bytes_out: f.bytes_out,
                bytes_in: f.bytes_in,
                country: Some("US".into()),
                asn: Some(64500),
                asn_org: Some("Partner".into()),
            })
            .collect();
        let win = DetectionWindowInput {
            target_id: 1,
            target_name: "gw-openwrt".into(),
            site_id: None,
            device_id: None,
            window_start: t - Duration::seconds(90),
            window_end: t,
            window_secs: 90,
            total_targets_in_fleet: 1,
            geoip_available: true,
            target_history_days: 14,
            active_link_test: false,
            zone_counters: vec![],
            top_drop_sources: vec![],
            auth_port_bursts: vec![],
            egress_flows: egress,
            inbound_accepted_ports: vec![],
            dynamic_address_list_hits: vec![],
        };
        if !beaconing::evaluate_window(&win, &mem, &rep, &allow, &[], t).is_empty() {
            false_positive = true;
            break;
        }
    }
    assert!(
        !false_positive,
        "T-07b: conexão TCP persistente (is_new=false, 0 bytes) gerou falso positivo CRITICAL de beaconing!"
    );
}

/// T-08: `evaluate_hourly_baseline` precisa emitir recuperação (`recovered: true`)
/// quando o tráfego retorna para dentro da banda normal (`z < 2.5`), caso contrário
/// o alerta `hourly_baseline_deviation` fica preso em `active` para sempre.
#[test]
fn t08_hourly_baseline_emits_recovery_when_returning_below_2_5_sigma() {
    let now = Utc.with_ymd_and_hms(2026, 12, 31, 3, 15, 0).unwrap();
    let mib = 1_048_576.0;
    let stats = HourlySlotStats {
        day_kind: DayKind::Weekday,
        local_hour: 3,
        sample_count: 10,
        median: 5.0 * mib,
        scaled_mad: 1.0 * mib,
        upper_band: 12.0 * mib,
    };

    let normal_input = HourlyBaselineEvaluationInput {
        target_id: 1,
        target_name: "srv-db".into(),
        site_id: Some(1),
        device_id: Some(1),
        metric: HourlyMetric::BytesOut,
        current_hourly_rate: 5.0 * mib,
        current_window_bytes: 1_250_000,
        explained_by_maintenance_or_backup: false,
        dominant_dest_ip: None,
    };
    let rec = hourly_baseline::evaluate_hourly_baseline(&normal_input, Some(stats), &[], now);
    assert!(
        rec.as_ref().is_some_and(|f| f.recovered),
        "T-08: retorno abaixo de 2.5σ devolveu {:?} em vez de ThreatFinding {{ recovered: true }}",
        rec.map(|f| (f.recovered, f.severity))
    );
}

/// T-10: `ReputationIndex::build` não pode descartar um feed C2/Botnet (`Critical`)
/// quando o mesmo CIDR também aparece em `firehol_level1` (`Attackers`, `Warning`).
#[test]
fn t10_reputation_index_prioritizes_c2_over_attackers_on_duplicate_cidr() {
    let index = ReputationIndex::build(vec![
        IndexInputEntry {
            feed_slug: "firehol_level1".into(),
            feed_kind: ReputationFeedKind::Attackers,
            cidr: "45.33.32.156/32".parse().unwrap(),
            label: None,
        },
        IndexInputEntry {
            feed_slug: "abusech_feodo".into(),
            feed_kind: ReputationFeedKind::C2Botnet,
            cidr: "45.33.32.156/32".parse().unwrap(),
            label: Some("Emotet".into()),
        },
    ]);

    let hit = index
        .lookup("45.33.32.156".parse().unwrap())
        .expect("deve casar");
    assert_eq!(
        hit.feed_kind,
        ReputationFeedKind::C2Botnet,
        "T-10: dedup_by_key manteve {:?} ({}) e descartou C2Botnet (rebaixando alerta de Critical para Warning)",
        hit.feed_kind,
        hit.feed_slug
    );
    assert_eq!(
        index.len(),
        1,
        "T-10: index.len() inflou com duplicata antes do dedup"
    );
}

/// T-11: Quando `conntrack_usage_pct` está alto (ex.: 95%) mas não houve
/// deltas de fluxos individuais na janela (ex.: MikroTik 24/7 sem NetFlow ou
/// conexões ociosas), `build_detection_summary` ainda deve emitir um
/// `ZoneCounterSummary` sintético (`_all`) para que `flood_ddos` e
/// `firewall_traffic_1m` enxerguem a saturação da tabela conntrack.
#[test]
fn t11_conntrack_saturation_preserved_in_summary_when_no_flow_deltas() {
    let now = Utc.with_ymd_and_hms(2026, 12, 31, 14, 0, 0).unwrap();
    let mut agg =
        TargetTrafficAggregator::new(10, "gw-mikrotik".into(), DriverKind::MikrotikRouterOs);
    agg.active_conns_override = Some(15_565);
    agg.conntrack_usage_pct = Some(95.0);

    let summary =
        agg.build_detection_summary(now, 60, TrafficSourceKind::Rollup1m, Vec::new(), Vec::new());
    assert!(
        !summary.zone_counters.is_empty(),
        "T-11: zone_counters saiu vazio mesmo com conntrack_usage_pct=95% (flood_ddos fica cego!)"
    );

    let mem = ThreatDetectionMemory::new();
    let input = DetectionWindowInput {
        target_id: 10,
        target_name: "gw-mikrotik".into(),
        site_id: None,
        device_id: None,
        window_start: now - Duration::seconds(60),
        window_end: now,
        window_secs: 60,
        total_targets_in_fleet: 1,
        geoip_available: false,
        target_history_days: 10,
        active_link_test: false,
        zone_counters: summary
            .zone_counters
            .iter()
            .map(|z| ZoneCounterWindow {
                zone_id: z.zone_id.clone(),
                direction: format!("{:?}", z.direction).to_ascii_lowercase(),
                conntrack_usage_pct: f64::from(z.conntrack_usage_pct),
                active_conns: z.active_conns,
                ..Default::default()
            })
            .collect(),
        top_drop_sources: vec![],
        auth_port_bursts: vec![],
        egress_flows: vec![],
        inbound_accepted_ports: vec![],
        dynamic_address_list_hits: vec![],
    };
    let hits = flood_ddos::evaluate_window(&input, &mem, now);
    assert!(
        hits.iter()
            .any(|h| h.scope_suffix == "conntrack" && h.severity == ThreatSeverity::Critical),
        "T-11: saturação de conntrack 95% não gerou alerta crítico"
    );
}
