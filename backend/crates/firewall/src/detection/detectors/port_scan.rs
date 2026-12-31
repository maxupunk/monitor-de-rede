//! Detector 1: Varredura de portas (`port_scan`).
//!
//! Cobre 4 vetores:
//! 1. Vertical (1 origem → ≥ 15 portas distintas em 60 s no mesmo alvo).
//! 2. Horizontal / sweep multi-alvo (1 origem → ≥ 5 alvos da frota em 120 s; ou ≥ 3 em frotas de 3–4 alvos).
//! 3. Stealth TCP (`NULL`, `FIN-only`, `Xmas`, `SYN+FIN` — ≥ 5 pacotes em 60 s).
//! 4. Listas dinâmicas RouterOS (`psd` / `nm-detect-scan` em `dynamicAddressListHits[]`).

use chrono::{DateTime, Utc};
use serde_json::{json, Map};

use crate::{
    detection::{
        memory::ThreatDetectionMemory,
        suppressions::{is_suppressed, NativeAllowlist, SuppressionRule, SuppressionSubject},
        types::{
            DetectionWindowInput, DropEventSignal, SuggestedAction, ThreatFinding, ThreatKind,
            ThreatSeverity,
        },
    },
    model::QuickBlockDirection,
    reputation::ReputationStore,
};

pub const VERTICAL_PORT_THRESHOLD: usize = 15;
pub const STEALTH_PACKET_THRESHOLD: u32 = 5;
pub const EPHEMERAL_PORT_MIN: u16 = 32_768;

/// Avalia um evento de drop individual em tempo real (hook `SyslogObserver`).
#[must_use]
pub fn evaluate_drop_event(
    event: &DropEventSignal,
    total_targets_in_fleet: usize,
    memory: &ThreatDetectionMemory,
    reputation: &ReputationStore,
    allowlist: &NativeAllowlist,
    suppressions: &[SuppressionRule],
    now: DateTime<Utc>,
) -> Option<ThreatFinding> {
    if event.from_management_zone || allowlist.is_netmonitor_origin(event.src_ip) {
        return None;
    }

    // Descarta retorno tardio em porta efêmera (ACK/RST/FIN sem SYN).
    if let (Some(port), Some(flags)) = (event.dst_port, event.tcp_flags) {
        if port >= EPHEMERAL_PORT_MIN && flags.is_late_return() {
            return None;
        }
    }

    let subject = SuppressionSubject {
        target_id: event.target_id,
        threat_kind: Some(ThreatKind::PortScan),
        ip: Some(event.src_ip),
        ..Default::default()
    };
    if is_suppressed(&subject, suppressions, now) {
        return None;
    }

    let is_stealth = event.tcp_flags.is_some_and(|f| f.is_stealth_scan());
    let (state, fleet_targets) = memory.record_scan_hit(
        event.target_id,
        event.src_ip,
        event.dst_port,
        is_stealth,
        now,
    );

    let fleet_threshold = fleet_sweep_threshold(total_targets_in_fleet);
    let is_fleet = fleet_threshold.is_some_and(|thr| fleet_targets >= thr);
    let is_vertical = state.ports.len() >= VERTICAL_PORT_THRESHOLD;
    let is_stealth_hit = state.stealth_hits >= STEALTH_PACKET_THRESHOLD;

    if !is_fleet && !is_vertical && !is_stealth_hit {
        return None;
    }

    let rep_hit = reputation.lookup(event.src_ip);
    let severity = if rep_hit.is_some() {
        ThreatSeverity::Critical
    } else {
        ThreatSeverity::Warning
    };
    let mode = if is_fleet {
        "horizontal_fleet_sweep"
    } else if is_stealth_hit {
        "stealth_flags"
    } else {
        "vertical_syn"
    };

    let mut sample_ports: Vec<u16> = state.ports.iter().copied().collect();
    sample_ports.sort_unstable();
    sample_ports.truncate(16);

    let distinct_count = if is_fleet {
        fleet_targets as i64
    } else {
        state.ports.len() as i64
    };
    let score = compute_scan_score(distinct_count, is_stealth_hit, rep_hit.is_some());

    let src_str = event.src_ip.to_string();
    let mut metric_facts = Map::new();
    metric_facts.insert("firewallScanPorts".into(), json!(distinct_count));
    metric_facts.insert("firewallReputationHit".into(), json!(rep_hit.is_some()));

    let mut evidence = Map::new();
    evidence.insert("distinctPorts".into(), json!(state.ports.len()));
    evidence.insert("fleetTargets".into(), json!(fleet_targets));
    evidence.insert("stealthHits".into(), json!(state.stealth_hits));
    evidence.insert("samplePorts".into(), json!(sample_ports));
    evidence.insert(
        "windowSeconds".into(),
        json!(if is_fleet { 120 } else { 60 }),
    );
    evidence.insert("mode".into(), json!(mode));
    evidence.insert("score".into(), json!(score));

    let message = if is_fleet {
        format!(
            "Varredura horizontal detectada: {src_str} sondou {fleet_targets} alvos da frota em 2 min."
        )
    } else if is_stealth_hit {
        format!(
            "Varredura stealth (flags TCP anômalas) de {src_str} em {} ({} pacotes em 60 s).",
            event.target_name, state.stealth_hits
        )
    } else {
        format!(
            "Varredura de portas em {}: {src_str} sondou {} portas distintas em 60 s.",
            event.target_name,
            state.ports.len()
        )
    };

    Some(ThreatFinding {
        kind: ThreatKind::PortScan,
        target_id: event.target_id,
        target_name: event.target_name.clone(),
        site_id: event.site_id,
        device_id: event.device_id,
        scope_suffix: src_str.clone(),
        is_fleet_scope: is_fleet,
        severity,
        score,
        message,
        source_ip: Some(src_str.clone()),
        dest_ip: Some(event.dst_ip.to_string()),
        dest_port: event.dst_port,
        proto: Some(format!("{:?}", event.proto).to_ascii_lowercase()),
        country: None,
        asn: None,
        asn_org: None,
        reputation_feed: rep_hit.map(|h| h.feed_slug),
        metric_facts,
        evidence,
        suggested_actions: vec![
            SuggestedAction::quick_block_ip(
                src_str.clone(),
                QuickBlockDirection::Ingress,
                Some(86_400),
                is_fleet,
            ),
            SuggestedAction::filter_traffic(event.target_id, Some(&src_str)),
            SuggestedAction::AddSuppression {
                label: "Ignorar esta origem".to_owned(),
                requires_admin: true,
                match_type: "ip".to_owned(),
                match_value: src_str,
            },
        ],
        recovered: false,
        refresh_open: false,
        detected_at: now,
    })
}

/// Avalia `topDropSources[]` e `dynamicAddressListHits[]` de um `FlowWindowSummary`.
#[must_use]
pub fn evaluate_window(
    input: &DetectionWindowInput,
    memory: &ThreatDetectionMemory,
    reputation: &ReputationStore,
    allowlist: &NativeAllowlist,
    suppressions: &[SuppressionRule],
    now: DateTime<Utc>,
) -> Vec<ThreatFinding> {
    let mut findings = Vec::new();
    let fleet_threshold = fleet_sweep_threshold(input.total_targets_in_fleet);

    for src in &input.top_drop_sources {
        if src.from_management_zone || allowlist.is_netmonitor_origin(src.src_ip) {
            continue;
        }
        let subject = SuppressionSubject {
            target_id: input.target_id,
            threat_kind: Some(ThreatKind::PortScan),
            ip: Some(src.src_ip),
            country: src.country.as_deref(),
            asn: src.asn,
            ..Default::default()
        };
        if is_suppressed(&subject, suppressions, now) {
            continue;
        }

        // Alimenta rastreamento multi-alvo na memória.
        let mut fleet_targets = 1usize;
        for &port in &src.sample_dst_ports {
            let (_, ft) =
                memory.record_scan_hit(input.target_id, src.src_ip, Some(port), false, now);
            fleet_targets = fleet_targets.max(ft);
        }

        let is_fleet = fleet_threshold.is_some_and(|thr| fleet_targets >= thr);
        let is_vertical = (src.distinct_dst_ports as usize) >= VERTICAL_PORT_THRESHOLD;
        if !is_fleet && !is_vertical {
            continue;
        }

        let rep_hit = reputation.lookup(src.src_ip);
        let severity = if rep_hit.is_some() {
            ThreatSeverity::Critical
        } else {
            ThreatSeverity::Warning
        };
        let distinct_count = i64::from(src.distinct_dst_ports);
        let score = compute_scan_score(distinct_count, false, rep_hit.is_some());
        let src_str = src.src_ip.to_string();

        let mut metric_facts = Map::new();
        metric_facts.insert("firewallScanPorts".into(), json!(distinct_count));
        metric_facts.insert("firewallReputationHit".into(), json!(rep_hit.is_some()));

        let mut evidence = Map::new();
        evidence.insert("distinctPorts".into(), json!(src.distinct_dst_ports));
        evidence.insert("samplePorts".into(), json!(src.sample_dst_ports));
        evidence.insert("dropHits".into(), json!(src.drop_hits));
        evidence.insert("synOnlyCount".into(), json!(src.syn_only_count));
        evidence.insert("fleetTargets".into(), json!(fleet_targets));
        evidence.insert("windowSeconds".into(), json!(input.window_secs));
        evidence.insert(
            "mode".into(),
            json!(if is_fleet {
                "horizontal_fleet_sweep"
            } else {
                "vertical_window"
            }),
        );
        evidence.insert("score".into(), json!(score));

        let message = if is_fleet {
            format!(
                "Varredura horizontal na frota: {src_str} atingiu {fleet_targets} alvos ({} portas em {}).",
                src.distinct_dst_ports, input.target_name
            )
        } else {
            format!(
                "Varredura de portas em {}: {src_str} sondou {} portas distintas ({} drops).",
                input.target_name, src.distinct_dst_ports, src.drop_hits
            )
        };

        findings.push(ThreatFinding {
            kind: ThreatKind::PortScan,
            target_id: input.target_id,
            target_name: input.target_name.clone(),
            site_id: input.site_id,
            device_id: input.device_id,
            scope_suffix: src_str.clone(),
            is_fleet_scope: is_fleet,
            severity,
            score,
            message,
            source_ip: Some(src_str.clone()),
            dest_ip: None,
            dest_port: src.sample_dst_ports.first().copied(),
            proto: Some(format!("{:?}", src.proto).to_ascii_lowercase()),
            country: src.country.clone(),
            asn: src.asn,
            asn_org: src.asn_org.clone(),
            reputation_feed: rep_hit.map(|h| h.feed_slug),
            metric_facts,
            evidence,
            suggested_actions: vec![
                SuggestedAction::quick_block_ip(
                    src_str.clone(),
                    QuickBlockDirection::Ingress,
                    Some(86_400),
                    is_fleet,
                ),
                SuggestedAction::filter_traffic(input.target_id, Some(&src_str)),
                SuggestedAction::AddSuppression {
                    label: "Ignorar esta origem".to_owned(),
                    requires_admin: true,
                    match_type: "ip".to_owned(),
                    match_value: src_str,
                },
            ],
            recovered: false,
            refresh_open: false,
            detected_at: now,
        });
    }

    // Sinal nativo MikroTik RouterOS (psd / address-list dinâmica de scan).
    for hit in &input.dynamic_address_list_hits {
        let lower_list = hit.list_name.to_ascii_lowercase();
        if !lower_list.contains("scan") && !lower_list.contains("psd") {
            continue;
        }
        if allowlist.is_netmonitor_origin(hit.address) {
            continue;
        }
        let subject = SuppressionSubject {
            target_id: input.target_id,
            threat_kind: Some(ThreatKind::PortScan),
            ip: Some(hit.address),
            ..Default::default()
        };
        if is_suppressed(&subject, suppressions, now) {
            continue;
        }

        let rep_hit = reputation.lookup(hit.address);
        let src_str = hit.address.to_string();
        let mut metric_facts = Map::new();
        metric_facts.insert("firewallScanPorts".into(), json!(VERTICAL_PORT_THRESHOLD));
        metric_facts.insert("firewallReputationHit".into(), json!(rep_hit.is_some()));

        let mut evidence = Map::new();
        evidence.insert("routerOsList".into(), json!(hit.list_name));
        evidence.insert(
            "alreadyMitigatedByRouterOsList".into(),
            json!(hit.already_blocked_by_rule),
        );
        evidence.insert(
            "timeoutRemainingSecs".into(),
            json!(hit.timeout_remaining_secs),
        );
        evidence.insert("mode".into(), json!("routeros_dynamic_list"));

        findings.push(ThreatFinding {
            kind: ThreatKind::PortScan,
            target_id: input.target_id,
            target_name: input.target_name.clone(),
            site_id: input.site_id,
            device_id: input.device_id,
            scope_suffix: src_str.clone(),
            is_fleet_scope: false,
            severity: if rep_hit.is_some() {
                ThreatSeverity::Critical
            } else {
                ThreatSeverity::Warning
            },
            score: if rep_hit.is_some() { 0.92 } else { 0.78 },
            message: format!(
                "Varredura sinalizada pela lista dinâmica '{}' do RouterOS em {}: {src_str}.",
                hit.list_name, input.target_name
            ),
            source_ip: Some(src_str.clone()),
            dest_ip: None,
            dest_port: None,
            proto: None,
            country: None,
            asn: None,
            asn_org: None,
            reputation_feed: rep_hit.map(|h| h.feed_slug),
            metric_facts,
            evidence,
            suggested_actions: vec![
                SuggestedAction::quick_block_ip(
                    src_str.clone(),
                    QuickBlockDirection::Ingress,
                    Some(86_400),
                    false,
                ),
                SuggestedAction::filter_traffic(input.target_id, Some(&src_str)),
            ],
            recovered: false,
            refresh_open: false,
            detected_at: now,
        });
    }

    findings
}

fn fleet_sweep_threshold(total_targets: usize) -> Option<usize> {
    if total_targets >= 5 {
        Some(5)
    } else if total_targets >= 3 {
        Some(3)
    } else {
        None
    }
}

fn compute_scan_score(distinct_ports: i64, stealth: bool, rep_hit: bool) -> f64 {
    let base = ((distinct_ports as f64) / 30.0).clamp(0.45, 0.85);
    let bonus = if stealth { 0.1 } else { 0.0 } + if rep_hit { 0.15 } else { 0.0 };
    ((base + bonus).min(1.0) * 100.0).round() / 100.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        detection::types::{DynamicAddressListHit, TcpFlags},
        model::Protocol,
    };

    fn drop_ev(target_id: i64, src: &str, dst_port: u16, flags: TcpFlags) -> DropEventSignal {
        DropEventSignal {
            target_id,
            target_name: format!("srv-{target_id}"),
            site_id: Some(1),
            device_id: Some(target_id),
            occurred_at: Utc::now(),
            src_ip: src.parse().unwrap(),
            dst_ip: "203.0.113.10".parse().unwrap(),
            src_port: Some(45_000),
            dst_port: Some(dst_port),
            proto: Protocol::Tcp,
            tcp_flags: Some(flags),
            from_management_zone: false,
        }
    }

    #[test]
    fn dispara_na_decima_quinta_porta_e_ignora_abaixo_do_limiar() {
        let mem = ThreatDetectionMemory::new();
        let rep = ReputationStore::new(true);
        let allow = NativeAllowlist::default();
        let now = Utc::now();
        let syn = TcpFlags {
            syn: true,
            ..Default::default()
        };

        for port in 1..15 {
            assert!(evaluate_drop_event(
                &drop_ev(1, "45.33.32.156", port, syn),
                2,
                &mem,
                &rep,
                &allow,
                &[],
                now
            )
            .is_none());
        }
        let hit = evaluate_drop_event(
            &drop_ev(1, "45.33.32.156", 15, syn),
            2,
            &mem,
            &rep,
            &allow,
            &[],
            now,
        )
        .expect("15ª porta deve disparar");
        assert_eq!(hit.kind, ThreatKind::PortScan);
        assert_eq!(hit.severity, ThreatSeverity::Warning);
        assert!(!hit.is_fleet_scope);
    }

    #[test]
    fn ignora_scanner_do_proprio_netmonitor_e_retorno_tardio_em_porta_efemera() {
        let mem = ThreatDetectionMemory::new();
        let rep = ReputationStore::new(true);
        let mut allow = NativeAllowlist::default();
        allow.netmonitor_ips.insert("45.33.32.1".parse().unwrap());
        let now = Utc::now();
        let syn = TcpFlags {
            syn: true,
            ..Default::default()
        };

        for port in 1..=25 {
            assert!(evaluate_drop_event(
                &drop_ev(1, "45.33.32.1", port, syn),
                2,
                &mem,
                &rep,
                &allow,
                &[],
                now
            )
            .is_none());
        }

        // Retorno tardio ACK em portas efêmeras >= 32768 não conta como scan.
        let ack = TcpFlags {
            ack: true,
            ..Default::default()
        };
        for port in 40_000..40_030 {
            assert!(evaluate_drop_event(
                &drop_ev(1, "45.33.32.99", port, ack),
                2,
                &mem,
                &rep,
                &allow,
                &[],
                now
            )
            .is_none());
        }
    }

    #[test]
    fn detecta_sweep_horizontal_na_frota_e_stealth_xmas() {
        let mem = ThreatDetectionMemory::new();
        let rep = ReputationStore::new(true);
        let allow = NativeAllowlist::default();
        let now = Utc::now();
        let syn = TcpFlags {
            syn: true,
            ..Default::default()
        };

        // 5 alvos diferentes na porta 22 em 120s -> fleet sweep!
        let mut last = None;
        for tid in 1..=5 {
            last = evaluate_drop_event(
                &drop_ev(tid, "45.33.32.200", 22, syn),
                6,
                &mem,
                &rep,
                &allow,
                &[],
                now,
            );
        }
        let sweep = last.expect("sweep em 5 alvos deve disparar");
        assert!(sweep.is_fleet_scope);

        // Stealth Xmas (FIN+PSH+URG) dispara em 5 pacotes mesmo numa porta só.
        let xmas = TcpFlags {
            fin: true,
            psh: true,
            urg: true,
            ..Default::default()
        };
        let mut stealth = None;
        for _ in 0..5 {
            stealth = evaluate_drop_event(
                &drop_ev(1, "45.33.32.201", 80, xmas),
                2,
                &mem,
                &rep,
                &allow,
                &[],
                now,
            );
        }
        assert!(stealth.is_some());
    }

    #[test]
    fn detecta_lista_dinamica_psd_do_mikrotik() {
        let mem = ThreatDetectionMemory::new();
        let rep = ReputationStore::new(true);
        let allow = NativeAllowlist::default();
        let now = Utc::now();
        let input = DetectionWindowInput {
            target_id: 9,
            target_name: "gw-mikrotik".into(),
            site_id: Some(1),
            device_id: Some(9),
            window_start: now - chrono::Duration::seconds(60),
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
        let findings = evaluate_window(&input, &mem, &rep, &allow, &[], now);
        assert_eq!(findings.len(), 1);
        assert_eq!(
            findings[0].evidence["routerOsList"],
            json!("nm-detect-scan")
        );
    }
}
