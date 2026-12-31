//! Detector 3: Flood / DDoS (`flood_ddos`).
//!
//! Avalia taxas agregadas (`synPps`, `udpPps`, `icmpPps`, `invalidPps`) e
//! ocupação da tabela `conntrack` (`conntrackUsagePct`), exigindo sustentação
//! em 2 janelas consecutivas (ou 1 janela completa de 60 s no rollup) e
//! histerese de saída em 70% do limiar. Ignora testes de enlace ativos
//! (`link_tests`, ADR 015).

use chrono::{DateTime, Utc};
use serde_json::{json, Map};

use crate::{
    detection::{
        memory::ThreatDetectionMemory,
        types::{DetectionWindowInput, SuggestedAction, ThreatFinding, ThreatKind, ThreatSeverity},
    },
    model::QuickBlockDirection,
};

pub const SYN_PPS_THRESHOLD: f64 = 200.0;
pub const UDP_PPS_THRESHOLD: f64 = 1_000.0;
pub const ICMP_PPS_THRESHOLD: f64 = 300.0;
pub const INVALID_PPS_THRESHOLD: f64 = 200.0;
pub const CONNTRACK_WARNING_PCT: f64 = 80.0;
pub const CONNTRACK_CRITICAL_PCT: f64 = 92.0;

#[derive(Debug, Clone, Copy)]
struct FloodCheck {
    kind: &'static str,
    label: &'static str,
    value: f64,
    threshold: f64,
    critical_threshold: f64,
    is_conntrack: bool,
    allow_single_source_block: bool,
}

/// Avalia `zoneCounters[]` + `topDropSources[]` para detectar flood / saturação.
#[must_use]
pub fn evaluate_window(
    input: &DetectionWindowInput,
    memory: &ThreatDetectionMemory,
    now: DateTime<Utc>,
) -> Vec<ThreatFinding> {
    // Teste de enlace ativo (iperf3/btest, ADR 015) gera milhares de pps legítimos.
    if input.active_link_test {
        return Vec::new();
    }

    let mut syn_pps = 0.0_f64;
    let mut udp_pps = 0.0_f64;
    let mut icmp_pps = 0.0_f64;
    let mut invalid_pps = 0.0_f64;
    let mut conntrack_pct = 0.0_f64;
    let mut new_conns_ps = 0.0_f64;

    for z in &input.zone_counters {
        syn_pps += z.syn_pps;
        udp_pps += z.udp_pps;
        icmp_pps += z.icmp_pps;
        invalid_pps += z.invalid_pps;
        new_conns_ps += z.new_conns_per_sec;
        conntrack_pct = conntrack_pct.max(z.conntrack_usage_pct);
    }

    // No rollup 60 s, uma única janela cheia já representa sustentação de 60 s.
    let single_window_sustained = input.window_secs >= 60;

    let checks = [
        FloodCheck {
            kind: "syn",
            label: "SYN flood",
            value: syn_pps,
            threshold: SYN_PPS_THRESHOLD,
            critical_threshold: SYN_PPS_THRESHOLD * 5.0,
            is_conntrack: false,
            allow_single_source_block: true,
        },
        FloodCheck {
            kind: "udp",
            label: "UDP flood",
            value: udp_pps,
            threshold: UDP_PPS_THRESHOLD,
            critical_threshold: UDP_PPS_THRESHOLD * 5.0,
            is_conntrack: false,
            // UDP é suscetível a IP spoofing: preferir rate-limit na zona/porta.
            allow_single_source_block: false,
        },
        FloodCheck {
            kind: "icmp",
            label: "ICMP flood",
            value: icmp_pps,
            threshold: ICMP_PPS_THRESHOLD,
            critical_threshold: ICMP_PPS_THRESHOLD * 5.0,
            is_conntrack: false,
            allow_single_source_block: false,
        },
        FloodCheck {
            kind: "invalid",
            label: "tempestade de pacotes INVALID",
            value: invalid_pps,
            threshold: INVALID_PPS_THRESHOLD,
            critical_threshold: INVALID_PPS_THRESHOLD * 5.0,
            is_conntrack: false,
            allow_single_source_block: true,
        },
        FloodCheck {
            kind: "conntrack",
            label: "saturação da tabela conntrack",
            value: conntrack_pct,
            threshold: CONNTRACK_WARNING_PCT,
            critical_threshold: CONNTRACK_CRITICAL_PCT,
            is_conntrack: true,
            allow_single_source_block: false,
        },
    ];

    // Verifica se há 1 origem dominante (≥ 50% dos drops na janela).
    let total_drops: u64 = input.top_drop_sources.iter().map(|s| s.drop_hits).sum();
    let dominant_source = input
        .top_drop_sources
        .iter()
        .max_by_key(|s| s.drop_hits)
        .filter(|top| {
            total_drops > 0 && (top.drop_hits * 2) >= total_drops && !top.from_management_zone
        });

    let mut findings = Vec::new();
    let required_consecutive = if single_window_sustained { 1 } else { 2 };
    for check in checks {
        let above = check.value >= check.threshold;
        let below_release = check.value < check.threshold * 0.70;
        let state = memory.update_flood_state(
            input.target_id,
            check.kind,
            above,
            below_release,
            required_consecutive,
            now,
        );

        if !state.active {
            // Só emite recuperação se o flood realmente estava ativo e caiu abaixo da histerese.
            if state.just_recovered {
                findings.push(build_recovery(input, check, now));
            }
            continue;
        }

        let severity =
            if check.value >= check.critical_threshold || conntrack_pct >= CONNTRACK_CRITICAL_PCT {
                ThreatSeverity::Critical
            } else {
                ThreatSeverity::Warning
            };
        let score = if severity == ThreatSeverity::Critical {
            0.95
        } else {
            0.80
        };

        let mut metric_facts = Map::new();
        if check.is_conntrack {
            metric_facts.insert("firewallConntrackPct".into(), json!(round1(check.value)));
        } else {
            metric_facts.insert("firewallFloodPps".into(), json!(round1(check.value)));
        }

        let mut evidence = Map::new();
        evidence.insert("floodKind".into(), json!(check.kind));
        evidence.insert("observedValue".into(), json!(round1(check.value)));
        evidence.insert("threshold".into(), json!(check.threshold));
        evidence.insert("conntrackUsagePct".into(), json!(round1(conntrack_pct)));
        evidence.insert("newConnsPerSec".into(), json!(round1(new_conns_ps)));
        evidence.insert(
            "singleSource".into(),
            json!(dominant_source.map(|s| s.src_ip.to_string())),
        );

        let mut actions = Vec::new();
        let source_ip = if check.allow_single_source_block {
            if let Some(top) = dominant_source {
                let ip_str = top.src_ip.to_string();
                actions.push(SuggestedAction::quick_block_ip(
                    ip_str.clone(),
                    QuickBlockDirection::Ingress,
                    Some(3_600),
                    false,
                ));
                Some(ip_str)
            } else {
                None
            }
        } else {
            None
        };
        actions.push(SuggestedAction::ApplyRateLimit {
            label: "Ativar proteção SYN flood / rate-limit".to_owned(),
            requires_admin: true,
            target_id: input.target_id,
            route: format!(
                "/firewall/rules?target={}&wizard=rate_limit",
                input.target_id
            ),
        });
        actions.push(SuggestedAction::filter_traffic(
            input.target_id,
            source_ip.as_deref(),
        ));

        let unit = if check.is_conntrack { "%" } else { " pps" };
        let message = format!(
            "{} em {}: {:.1}{unit} (limiar {:.0}{unit}).",
            check.label, input.target_name, check.value, check.threshold
        );

        findings.push(ThreatFinding {
            kind: ThreatKind::FloodDdos,
            target_id: input.target_id,
            target_name: input.target_name.clone(),
            site_id: input.site_id,
            device_id: input.device_id,
            scope_suffix: check.kind.to_owned(),
            is_fleet_scope: false,
            severity,
            score,
            message,
            source_ip,
            dest_ip: None,
            dest_port: None,
            proto: None,
            country: dominant_source.and_then(|s| s.country.clone()),
            asn: dominant_source.and_then(|s| s.asn),
            asn_org: dominant_source.and_then(|s| s.asn_org.clone()),
            reputation_feed: None,
            metric_facts,
            evidence,
            suggested_actions: actions,
            recovered: false,
            refresh_open: true,
            detected_at: now,
        });
    }

    findings
}

fn build_recovery(
    input: &DetectionWindowInput,
    check: FloodCheck,
    now: DateTime<Utc>,
) -> ThreatFinding {
    let mut metric_facts = Map::new();
    if check.is_conntrack {
        metric_facts.insert("firewallConntrackPct".into(), json!(round1(check.value)));
    } else {
        metric_facts.insert("firewallFloodPps".into(), json!(round1(check.value)));
    }
    ThreatFinding {
        kind: ThreatKind::FloodDdos,
        target_id: input.target_id,
        target_name: input.target_name.clone(),
        site_id: input.site_id,
        device_id: input.device_id,
        scope_suffix: check.kind.to_owned(),
        is_fleet_scope: false,
        severity: ThreatSeverity::Info,
        score: 0.0,
        message: format!("{} normalizado em {}.", check.label, input.target_name),
        source_ip: None,
        dest_ip: None,
        dest_port: None,
        proto: None,
        country: None,
        asn: None,
        asn_org: None,
        reputation_feed: None,
        metric_facts,
        evidence: Map::new(),
        suggested_actions: Vec::new(),
        recovered: true,
        refresh_open: false,
        detected_at: now,
    }
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::detection::types::{TopDropSource, ZoneCounterWindow};
    use crate::model::Protocol;

    fn window(
        syn_pps: f64,
        conntrack_pct: f64,
        secs: u64,
        link_test: bool,
    ) -> DetectionWindowInput {
        let now = Utc::now();
        DetectionWindowInput {
            target_id: 3,
            target_name: "edge-deb".into(),
            site_id: Some(1),
            device_id: Some(3),
            window_start: now - chrono::Duration::seconds(secs as i64),
            window_end: now,
            window_secs: secs,
            total_targets_in_fleet: 1,
            geoip_available: false,
            target_history_days: 10,
            active_link_test: link_test,
            zone_counters: vec![ZoneCounterWindow {
                zone_id: "wan".into(),
                direction: "input".into(),
                syn_pps,
                conntrack_usage_pct: conntrack_pct,
                ..Default::default()
            }],
            top_drop_sources: vec![TopDropSource {
                src_ip: "45.33.32.77".parse().unwrap(),
                distinct_dst_ports: 1,
                sample_dst_ports: vec![443],
                drop_hits: 500,
                syn_only_count: 500,
                proto: Protocol::Tcp,
                country: None,
                asn: None,
                asn_org: None,
                from_management_zone: false,
            }],
            auth_port_bursts: vec![],
            egress_flows: vec![],
            inbound_accepted_ports: vec![],
            dynamic_address_list_hits: vec![],
        }
    }

    #[test]
    fn exige_duas_janelas_no_live_para_evitar_microburst_e_ignora_teste_de_enlace() {
        let mem = ThreatDetectionMemory::new();
        let now = Utc::now();

        // Teste de enlace ativo nunca dispara.
        assert!(evaluate_window(&window(500.0, 40.0, 60, true), &mem, now).is_empty());

        // No modo live (2s), 1ª janela não dispara (evita microburst).
        assert!(evaluate_window(&window(250.0, 40.0, 2, false), &mem, now).is_empty());

        // 2ª janela consecutiva confirma SYN flood com quick_block na origem dominante.
        let hits = evaluate_window(
            &window(260.0, 40.0, 2, false),
            &mem,
            now + chrono::Duration::seconds(2),
        );
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].severity, ThreatSeverity::Warning);
        assert_eq!(hits[0].source_ip.as_deref(), Some("45.33.32.77"));

        // Queda abaixo de 70% por 2 janelas emite exatamente 1 recuperação; 3ª janela ociosa não reemite.
        let still_active = evaluate_window(
            &window(50.0, 40.0, 2, false),
            &mem,
            now + chrono::Duration::seconds(4),
        );
        assert_eq!(still_active.len(), 1);
        assert!(!still_active[0].recovered);

        let recovered = evaluate_window(
            &window(40.0, 40.0, 2, false),
            &mem,
            now + chrono::Duration::seconds(6),
        );
        assert_eq!(recovered.len(), 1);
        assert!(recovered[0].recovered);
        assert_eq!(recovered[0].scope_suffix, "syn");

        assert!(evaluate_window(
            &window(30.0, 40.0, 2, false),
            &mem,
            now + chrono::Duration::seconds(8),
        )
        .is_empty());
    }

    #[test]
    fn conntrack_acima_de_92_e_critico() {
        let mem = ThreatDetectionMemory::new();
        let now = Utc::now();
        let hits = evaluate_window(&window(10.0, 94.5, 60, false), &mem, now);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].severity, ThreatSeverity::Critical);
        assert_eq!(hits[0].scope_suffix, "conntrack");
    }
}
