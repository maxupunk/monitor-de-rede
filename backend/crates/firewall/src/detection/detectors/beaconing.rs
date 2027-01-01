//! Detector 8: Saída suspeita / Beaconing (`suspicious_egress_beacon`).
//!
//! Algoritmo puro inspirado no método RITA/Zeek simplificado para baixo custo:
//! analisa o anel circular de até 24 timestamps outbound (janela de 2 h),
//! descarta rajadas `< 2 s`, exige `N >= 10` intervalos sobre `>= 30 min`,
//! calcula $CV_r$ (regularidade temporal), $CV_{\text{bytes}}$ (regularidade
//! de payload) e raridade do destino (penalizando destinos contactados por ≥ 3
//! hosts internos e aplicando allowlist nativa de DNS/NTP/DoT/WireGuard/central).

use chrono::{DateTime, Utc};
use serde_json::{json, Map};

use crate::{
    detection::{
        detectors::hourly_baseline::median_of,
        memory::{BeaconTupleState, ThreatDetectionMemory},
        suppressions::{is_suppressed, NativeAllowlist, SuppressionRule, SuppressionSubject},
        types::{DetectionWindowInput, SuggestedAction, ThreatFinding, ThreatKind, ThreatSeverity},
    },
    model::QuickBlockDirection,
    reputation::{is_public_ip, ReputationStore},
};

pub const MIN_BEACON_INTERVALS: usize = 10;
pub const MIN_OBSERVATION_SPAN_SECS: i64 = 1_800; // 30 min
pub const MIN_INTERVAL_SECS: f64 = 10.0;
pub const MAX_INTERVAL_SECS: f64 = 3_600.0;
pub const MAX_CV_TIME: f64 = 0.15;
pub const MAX_CV_BYTES: f64 = 0.25;
pub const MAX_BEACON_MEDIAN_BYTES: f64 = 65_536.0; // 64 KiB
pub const BEACON_SCORE_WARNING: f64 = 0.80;
pub const BEACON_SCORE_CRITICAL: f64 = 0.90;

/// Resultado puro da pontuação de periodicidade de um anel de amostras.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BeaconScoreResult {
    pub intervals_count: usize,
    pub median_interval_secs: f64,
    pub cv_time: f64,
    pub cv_bytes: f64,
    pub median_bytes_out: f64,
    pub score: f64,
}

/// Calcula o score de beaconing puramente a partir do histórico de timestamps e bytes.
#[must_use]
pub fn compute_beacon_score(
    state: &BeaconTupleState,
    destination_rarity: f64,
) -> Option<BeaconScoreResult> {
    if state.timestamps.len() < MIN_BEACON_INTERVALS + 1 {
        return None;
    }

    let first = *state.timestamps.front()?;
    let last = *state.timestamps.back()?;
    if (last - first).num_seconds() < MIN_OBSERVATION_SPAN_SECS {
        return None;
    }

    // Calcula intervalos Δt descartando rajadas sub-janela (< 2 s).
    let mut deltas = Vec::with_capacity(state.timestamps.len());
    let mut prev = first;
    for &ts in state.timestamps.iter().skip(1) {
        let dt = (ts - prev).num_seconds() as f64;
        if dt >= 2.0 {
            deltas.push(dt);
            prev = ts;
        }
    }
    if deltas.len() < MIN_BEACON_INTERVALS {
        return None;
    }

    let median_dt = median_of(&deltas)?;
    if !(MIN_INTERVAL_SECS..=MAX_INTERVAL_SECS).contains(&median_dt) {
        return None;
    }

    let abs_devs_t: Vec<f64> = deltas.iter().map(|d| (d - median_dt).abs()).collect();
    let mad_t = median_of(&abs_devs_t).unwrap_or(0.0);
    let cv_time = (1.4826 * mad_t) / median_dt;

    // Regularidade de bytes de saída. Quando `median_bytes == 0.0` (ex.: `nf_conntrack_acct=0`),
    // não pontua regularidade máxima artificial (`s_bytes = 0.0` neutro) para evitar falso positivo.
    let bytes_f: Vec<f64> = state.bytes_out_samples.iter().map(|&b| b as f64).collect();
    let median_bytes = median_of(&bytes_f).unwrap_or(0.0);
    let (cv_bytes, s_bytes) = if median_bytes > 0.0 {
        let abs_devs_b: Vec<f64> = bytes_f.iter().map(|b| (b - median_bytes).abs()).collect();
        let mad_b = median_of(&abs_devs_b).unwrap_or(0.0);
        let cv = (1.4826 * mad_b) / median_bytes;
        if cv > MAX_CV_BYTES {
            return None;
        }
        (cv, (1.0 - (cv / 0.50)).clamp(0.0, 1.0))
    } else {
        (0.0, 0.0)
    };

    if cv_time > MAX_CV_TIME || median_bytes > MAX_BEACON_MEDIAN_BYTES {
        return None;
    }

    let s_time = (1.0 - (cv_time / 0.25)).clamp(0.0, 1.0);
    let s_dest = destination_rarity.clamp(0.0, 1.0);

    let score = 0.50 * s_time + 0.25 * s_bytes + 0.25 * s_dest;
    Some(BeaconScoreResult {
        intervals_count: deltas.len(),
        median_interval_secs: median_dt,
        cv_time,
        cv_bytes,
        median_bytes_out: median_bytes,
        score: (score * 100.0).round() / 100.0,
    })
}

/// Avalia `egressFlows[]` na janela para detectar comunicação periódica suspeita (C2).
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

    for flow in &input.egress_flows {
        if !is_public_ip(flow.dst_ip)
            || allowlist.is_known_periodic_legit(flow.dst_ip, flow.dst_port)
        {
            continue;
        }

        let tuple_str = format!("{}->{}:{}", flow.src_ip, flow.dst_ip, flow.dst_port);
        let subject = SuppressionSubject {
            target_id: input.target_id,
            threat_kind: Some(ThreatKind::SuspiciousEgressBeacon),
            ip: Some(flow.dst_ip),
            country: flow.country.as_deref(),
            asn: flow.asn,
            beacon_tuple: Some(&tuple_str),
            ..Default::default()
        };
        if is_suppressed(&subject, suppressions, now) {
            continue;
        }

        // T-07b: sem instantes de novas conexões (`seen_timestamps` vazio), trata-se
        // de fluxo persistente já estabelecido — não registra novo pulso de beacon.
        if flow.seen_timestamps.is_empty() {
            continue;
        }
        let timestamps = flow.seen_timestamps.clone();
        let bytes_per_conn = flow.bytes_out / flow.conn_count.max(1);
        let state = memory.record_beacon_samples(
            input.target_id,
            flow.src_ip,
            flow.dst_ip,
            flow.dst_port,
            &timestamps,
            bytes_per_conn,
            now,
        );

        let rep_hit = reputation.lookup(flow.dst_ip);
        let prevalence =
            memory.internal_host_prevalence(input.target_id, flow.dst_ip, flow.dst_port, now);
        let is_cdn = flow.asn.is_some_and(NativeAllowlist::is_global_cdn_asn);

        let dest_rarity = if rep_hit.is_some() {
            1.0
        } else if prevalence >= 3 || is_cdn {
            0.1
        } else {
            0.75
        };

        let Some(result) = compute_beacon_score(&state, dest_rarity) else {
            continue;
        };
        if result.score < BEACON_SCORE_WARNING {
            continue;
        }

        let is_critical = result.score >= BEACON_SCORE_CRITICAL
            || rep_hit
                .as_ref()
                .is_some_and(|h| h.feed_kind.is_high_severity_c2());

        let src_str = flow.src_ip.to_string();
        let dst_str = flow.dst_ip.to_string();

        let mut metric_facts = Map::new();
        metric_facts.insert("firewallBeaconScore".into(), json!(result.score));
        metric_facts.insert("firewallReputationHit".into(), json!(rep_hit.is_some()));

        let mut evidence = Map::new();
        evidence.insert("beaconScore".into(), json!(result.score));
        evidence.insert("intervalsCount".into(), json!(result.intervals_count));
        evidence.insert(
            "medianIntervalSecs".into(),
            json!(result.median_interval_secs.round()),
        );
        evidence.insert(
            "cvTime".into(),
            json!((result.cv_time * 1000.0).round() / 1000.0),
        );
        evidence.insert(
            "cvBytes".into(),
            json!((result.cv_bytes * 1000.0).round() / 1000.0),
        );
        evidence.insert(
            "medianBytesOut".into(),
            json!(result.median_bytes_out.round()),
        );
        evidence.insert("internalHostPrevalence".into(), json!(prevalence));

        findings.push(ThreatFinding {
            kind: ThreatKind::SuspiciousEgressBeacon,
            target_id: input.target_id,
            target_name: input.target_name.clone(),
            site_id: input.site_id,
            device_id: input.device_id,
            scope_suffix: format!("{src_str}:{dst_str}:{}", flow.dst_port),
            is_fleet_scope: false,
            severity: if is_critical {
                ThreatSeverity::Critical
            } else {
                ThreatSeverity::Warning
            },
            score: result.score,
            message: format!(
                "Comunicação periódica suspeita (beaconing, score {:.2}) em {}: {src_str} → {dst_str}:{} a cada ~{:.0} s.",
                result.score, input.target_name, flow.dst_port, result.median_interval_secs
            ),
            source_ip: Some(src_str.clone()),
            dest_ip: Some(dst_str.clone()),
            dest_port: Some(flow.dst_port),
            proto: Some(format!("{:?}", flow.proto).to_ascii_lowercase()),
            country: flow.country.clone(),
            asn: flow.asn,
            asn_org: flow.asn_org.clone(),
            reputation_feed: rep_hit.map(|h| h.feed_slug),
            metric_facts,
            evidence,
            suggested_actions: vec![
                SuggestedAction::quick_block_ip(
                    dst_str.clone(),
                    QuickBlockDirection::Egress,
                    Some(86_400),
                    false,
                ),
                SuggestedAction::filter_traffic(input.target_id, Some(&src_str)),
                SuggestedAction::AddSuppression {
                    label: "Marcar como comunicação legítima".to_owned(),
                    requires_admin: true,
                    match_type: "beacon_tuple".to_owned(),
                    match_value: tuple_str,
                },
            ],
            recovered: false,
            refresh_open: true,
            detected_at: now,
        });
    }

    findings
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{detection::types::EgressFlowSample, model::Protocol};

    #[test]
    fn detecta_beacon_periodico_regular_e_ignora_ntp_e_cdn_compartilhada() {
        let mem = ThreatDetectionMemory::new();
        let rep = ReputationStore::new(true);
        let allow = NativeAllowlist::default();
        let base = Utc::now() - chrono::Duration::minutes(40);
        // 12 pulsos a cada 180s (3 min) com jitter mínimo (±2s) e payload fixo ~512 B.
        let timestamps: Vec<DateTime<Utc>> = (0..12)
            .map(|i| base + chrono::Duration::seconds(i * 180 + (i % 3)))
            .collect();
        let now = *timestamps.last().unwrap();

        let make_window =
            |src: &str, dst: &str, port: u16, asn: Option<u32>| DetectionWindowInput {
                target_id: 1,
                target_name: "srv-lan".into(),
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
                    src_ip: src.parse().unwrap(),
                    src_device_id: None,
                    dst_ip: dst.parse().unwrap(),
                    dst_port: port,
                    proto: Protocol::Tcp,
                    first_seen_at: base,
                    last_seen_at: now,
                    seen_timestamps: timestamps.clone(),
                    conn_count: 12,
                    bytes_out: 12 * 512,
                    bytes_in: 12 * 256,
                    country: Some("RU".into()),
                    asn,
                    asn_org: Some("Unknown Host".into()),
                }],
                inbound_accepted_ports: vec![],
                dynamic_address_list_hits: vec![],
            };

        // Porta 123 (NTP) é allowlist nativa -> zero falso positivo!
        assert!(evaluate_window(
            &make_window("192.168.1.10", "45.33.32.156", 123, Some(64500)),
            &mem,
            &rep,
            &allow,
            &[],
            now,
        )
        .is_empty());

        // CDN Cloudflare (AS13335) rebaixa raridade para 0.1 -> score = 0.50 + 0.25 + 0.025 = 0.775 < 0.80 -> zero FP!
        assert!(evaluate_window(
            &make_window("192.168.1.10", "1.1.1.1", 443, Some(13335)),
            &mem,
            &rep,
            &allow,
            &[],
            now,
        )
        .is_empty());

        // Destino incomum (AS64500) porta 4444 -> dispara beaconing!
        let hits = evaluate_window(
            &make_window("192.168.1.10", "45.33.32.156", 4444, Some(64500)),
            &mem,
            &rep,
            &allow,
            &[],
            now,
        );
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].kind, ThreatKind::SuspiciousEgressBeacon);
        assert!(hits[0].score >= 0.90);
        assert_eq!(hits[0].severity, ThreatSeverity::Critical);
    }
}
