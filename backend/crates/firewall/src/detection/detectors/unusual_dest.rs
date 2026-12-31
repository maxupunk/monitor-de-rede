//! Detector 4: Conexões para IPs / países / ASNs incomuns (`unusual_destination`).
//!
//! Avalia `egressFlows[]` aceitos cruzando para a zona `wan`:
//! 1. Match em `ReputationIndex` (C2/botnet/DROP) → imediato (`critical` em C2/hijack).
//! 2. País na lista `watched_countries` do operador → ≥ 64 KiB ou ≥ 3 conexões.
//! 3. País ou ASN inédito nos últimos 14 dias → exige aprendizado ≥ 7 dias,
//!    ignora CDNs globais (`GLOBAL_CDN_ASNS`) e destinos do próprio NetMonitor,
//!    e exige volume ≥ 1 MiB ou ≥ 5 conexões.

use std::collections::HashSet;

use chrono::{DateTime, Utc};
use serde_json::{json, Map};

use crate::{
    detection::{
        suppressions::{is_suppressed, NativeAllowlist, SuppressionRule, SuppressionSubject},
        types::{DetectionWindowInput, SuggestedAction, ThreatFinding, ThreatKind, ThreatSeverity},
    },
    model::QuickBlockDirection,
    reputation::{is_public_ip, ReputationStore},
};

pub const MIN_LEARNING_DAYS: u32 = 7;
pub const UNSEEN_BYTES_THRESHOLD: u64 = 1_048_576; // 1 MiB
pub const UNSEEN_CONN_THRESHOLD: u64 = 5;
pub const WATCHED_COUNTRY_BYTES_THRESHOLD: u64 = 65_536; // 64 KiB
pub const WATCHED_COUNTRY_CONN_THRESHOLD: u64 = 3;

/// Avalia fluxos outbound aceitos contra reputação, países vigiados e perfil histórico.
#[must_use]
pub fn evaluate_window(
    input: &DetectionWindowInput,
    known_countries: &HashSet<String>,
    known_asns: &HashSet<u32>,
    reputation: &ReputationStore,
    allowlist: &NativeAllowlist,
    suppressions: &[SuppressionRule],
    now: DateTime<Utc>,
) -> Vec<ThreatFinding> {
    let mut findings = Vec::new();
    let learning_complete = input.target_history_days >= MIN_LEARNING_DAYS;

    for flow in &input.egress_flows {
        if !is_public_ip(flow.dst_ip)
            || allowlist.is_netmonitor_origin(flow.dst_ip)
            || allowlist.known_monitor_dests.contains(&flow.dst_ip)
        {
            continue;
        }

        let subject = SuppressionSubject {
            target_id: input.target_id,
            threat_kind: Some(ThreatKind::UnusualDestination),
            ip: Some(flow.dst_ip),
            country: flow.country.as_deref(),
            asn: flow.asn,
            ..Default::default()
        };
        if is_suppressed(&subject, suppressions, now) {
            continue;
        }

        let dst_str = flow.dst_ip.to_string();
        let src_str = flow.src_ip.to_string();
        let total_bytes = flow.bytes_out.saturating_add(flow.bytes_in);

        // 1. Match em lista de reputação (dispara mesmo durante aprendizado ou sem GeoIP).
        if let Some(rep_hit) = reputation.lookup(flow.dst_ip) {
            let severity = if rep_hit.feed_kind.is_high_severity_c2() {
                ThreatSeverity::Critical
            } else {
                ThreatSeverity::Warning
            };
            let score = if severity == ThreatSeverity::Critical {
                0.96
            } else {
                0.82
            };

            let mut metric_facts = Map::new();
            metric_facts.insert("firewallReputationHit".into(), json!(true));

            let mut evidence = Map::new();
            evidence.insert("reason".into(), json!("reputation_match"));
            evidence.insert("reputationFeed".into(), json!(rep_hit.feed_slug));
            evidence.insert("reputationKind".into(), json!(rep_hit.feed_kind.as_str()));
            evidence.insert("matchedCidr".into(), json!(rep_hit.cidr));
            evidence.insert("bytesOut".into(), json!(flow.bytes_out));
            evidence.insert("bytesIn".into(), json!(flow.bytes_in));
            evidence.insert("connCount".into(), json!(flow.conn_count));

            findings.push(ThreatFinding {
                kind: ThreatKind::UnusualDestination,
                target_id: input.target_id,
                target_name: input.target_name.clone(),
                site_id: input.site_id,
                device_id: input.device_id,
                scope_suffix: format!("rep:{dst_str}"),
                is_fleet_scope: false,
                severity,
                score,
                message: format!(
                    "Conexão de saída para IP em lista de reputação ({}) em {}: {src_str} → {dst_str}:{}.",
                    rep_hit.feed_slug, input.target_name, flow.dst_port
                ),
                source_ip: Some(src_str.clone()),
                dest_ip: Some(dst_str.clone()),
                dest_port: Some(flow.dst_port),
                proto: Some(format!("{:?}", flow.proto).to_ascii_lowercase()),
                country: flow.country.clone(),
                asn: flow.asn,
                asn_org: flow.asn_org.clone(),
                reputation_feed: Some(rep_hit.feed_slug),
                metric_facts,
                evidence,
                suggested_actions: vec![
                    SuggestedAction::quick_block_ip(
                        dst_str.clone(),
                        QuickBlockDirection::Egress,
                        Some(86_400),
                        false,
                    ),
                    SuggestedAction::filter_traffic(input.target_id, Some(&dst_str)),
                    SuggestedAction::AddSuppression {
                        label: "Confiar neste destino".to_owned(),
                        requires_admin: true,
                        match_type: "ip".to_owned(),
                        match_value: dst_str,
                    },
                ],
                recovered: false,
                refresh_open: false,
                detected_at: now,
            });
            continue;
        }

        // Sem GeoIP instalado, degrada graciosamente após checar reputação.
        if !input.geoip_available {
            continue;
        }

        // 2. País monitorado explicitamente pelo operador.
        if let Some(cc) = flow.country.as_deref() {
            let cc_upper = cc.to_ascii_uppercase();
            let watched = allowlist
                .watched_countries
                .iter()
                .any(|w| w.eq_ignore_ascii_case(&cc_upper));
            if watched
                && (total_bytes >= WATCHED_COUNTRY_BYTES_THRESHOLD
                    || flow.conn_count >= WATCHED_COUNTRY_CONN_THRESHOLD)
            {
                let mut evidence = Map::new();
                evidence.insert("reason".into(), json!("watched_country"));
                evidence.insert("country".into(), json!(cc_upper));
                evidence.insert("bytesOut".into(), json!(flow.bytes_out));
                evidence.insert("connCount".into(), json!(flow.conn_count));

                findings.push(ThreatFinding {
                    kind: ThreatKind::UnusualDestination,
                    target_id: input.target_id,
                    target_name: input.target_name.clone(),
                    site_id: input.site_id,
                    device_id: input.device_id,
                    scope_suffix: format!("country:{cc_upper}"),
                    is_fleet_scope: false,
                    severity: ThreatSeverity::Warning,
                    score: 0.78,
                    message: format!(
                        "Tráfego de saída para país monitorado ({cc_upper}) em {}: {src_str} → {dst_str}:{}.",
                        input.target_name, flow.dst_port
                    ),
                    source_ip: Some(src_str),
                    dest_ip: Some(dst_str.clone()),
                    dest_port: Some(flow.dst_port),
                    proto: Some(format!("{:?}", flow.proto).to_ascii_lowercase()),
                    country: Some(cc_upper.clone()),
                    asn: flow.asn,
                    asn_org: flow.asn_org.clone(),
                    reputation_feed: None,
                    metric_facts: Map::new(),
                    evidence,
                    suggested_actions: vec![
                        SuggestedAction::quick_block_ip(
                            dst_str.clone(),
                            QuickBlockDirection::Egress,
                            Some(86_400),
                            false,
                        ),
                        SuggestedAction::AddSuppression {
                            label: format!("Confiar no país {cc_upper}"),
                            requires_admin: true,
                            match_type: "country".to_owned(),
                            match_value: cc_upper,
                        },
                        SuggestedAction::filter_traffic(input.target_id, Some(&dst_str)),
                    ],
                    recovered: false,
                    refresh_open: false,
                    detected_at: now,
                });
                continue;
            }
        }

        // 3. País ou ASN inédito (só após período de aprendizado de 7 dias).
        if !learning_complete {
            continue;
        }
        if flow.asn.is_some_and(NativeAllowlist::is_global_cdn_asn) {
            continue;
        }
        if total_bytes < UNSEEN_BYTES_THRESHOLD && flow.conn_count < UNSEEN_CONN_THRESHOLD {
            continue;
        }

        let unseen_country = flow
            .country
            .as_deref()
            .filter(|cc| !known_countries.contains(&cc.to_ascii_uppercase()));
        let unseen_asn = flow.asn.filter(|asn| !known_asns.contains(asn));

        if unseen_country.is_none() && unseen_asn.is_none() {
            continue;
        }

        let (scope_suffix, match_type, match_value, label_trust, desc_label) =
            if let Some(asn) = unseen_asn {
                let org = flow.asn_org.as_deref().unwrap_or("ASN desconhecido");
                (
                    format!("asn:{asn}"),
                    "asn".to_owned(),
                    asn.to_string(),
                    format!("Confiar no AS{asn}"),
                    format!("AS{asn} ({org})"),
                )
            } else {
                let cc = unseen_country.unwrap_or("??").to_ascii_uppercase();
                (
                    format!("country:{cc}"),
                    "country".to_owned(),
                    cc.clone(),
                    format!("Confiar no país {cc}"),
                    format!("país {cc}"),
                )
            };

        let mut evidence = Map::new();
        evidence.insert("reason".into(), json!("unseen_geo_asn"));
        evidence.insert("bytesOut".into(), json!(flow.bytes_out));
        evidence.insert("bytesIn".into(), json!(flow.bytes_in));
        evidence.insert("connCount".into(), json!(flow.conn_count));

        findings.push(ThreatFinding {
            kind: ThreatKind::UnusualDestination,
            target_id: input.target_id,
            target_name: input.target_name.clone(),
            site_id: input.site_id,
            device_id: input.device_id,
            scope_suffix,
            is_fleet_scope: false,
            severity: ThreatSeverity::Warning,
            score: 0.68,
            message: format!(
                "Destino externo inédito nos últimos 14 dias ({desc_label}) em {}: {src_str} → {dst_str}:{}.",
                input.target_name, flow.dst_port
            ),
            source_ip: Some(src_str),
            dest_ip: Some(dst_str.clone()),
            dest_port: Some(flow.dst_port),
            proto: Some(format!("{:?}", flow.proto).to_ascii_lowercase()),
            country: flow.country.clone(),
            asn: flow.asn,
            asn_org: flow.asn_org.clone(),
            reputation_feed: None,
            metric_facts: Map::new(),
            evidence,
            suggested_actions: vec![
                SuggestedAction::quick_block_ip(
                    dst_str.clone(),
                    QuickBlockDirection::Egress,
                    Some(86_400),
                    false,
                ),
                SuggestedAction::AddSuppression {
                    label: label_trust,
                    requires_admin: true,
                    match_type,
                    match_value,
                },
                SuggestedAction::filter_traffic(input.target_id, Some(&dst_str)),
            ],
            recovered: false,
            refresh_open: false,
            detected_at: now,
        });
    }

    findings
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        detection::types::EgressFlowSample,
        model::Protocol,
        reputation::{IndexInputEntry, ReputationFeedKind, ReputationIndex},
    };

    fn flow(
        dst: &str,
        country: Option<&str>,
        asn: Option<u32>,
        bytes_out: u64,
        conns: u64,
    ) -> EgressFlowSample {
        let now = Utc::now();
        EgressFlowSample {
            src_ip: "192.168.1.25".parse().unwrap(),
            src_device_id: Some(10),
            dst_ip: dst.parse().unwrap(),
            dst_port: 443,
            proto: Protocol::Tcp,
            first_seen_at: now,
            last_seen_at: now,
            seen_timestamps: vec![now],
            conn_count: conns,
            bytes_out,
            bytes_in: 0,
            country: country.map(ToOwned::to_owned),
            asn,
            asn_org: Some("Transit Example".into()),
        }
    }

    fn window(
        flows: Vec<EgressFlowSample>,
        history_days: u32,
        geoip: bool,
    ) -> DetectionWindowInput {
        let now = Utc::now();
        DetectionWindowInput {
            target_id: 2,
            target_name: "srv-app".into(),
            site_id: Some(1),
            device_id: Some(2),
            window_start: now - chrono::Duration::seconds(60),
            window_end: now,
            window_secs: 60,
            total_targets_in_fleet: 1,
            geoip_available: geoip,
            target_history_days: history_days,
            active_link_test: false,
            zone_counters: vec![],
            top_drop_sources: vec![],
            auth_port_bursts: vec![],
            egress_flows: flows,
            inbound_accepted_ports: vec![],
            dynamic_address_list_hits: vec![],
        }
    }

    #[test]
    fn reputacao_c2_dispara_critico_mesmo_em_aprendizado_e_sem_geoip() {
        let rep = ReputationStore::new(true);
        rep.replace_index(ReputationIndex::build(vec![IndexInputEntry {
            feed_slug: "abusech_feodo".into(),
            feed_kind: ReputationFeedKind::C2Botnet,
            cidr: "45.33.32.156/32".parse().unwrap(),
            label: Some("QakBot".into()),
        }]));
        let now = Utc::now();
        let hits = evaluate_window(
            &window(vec![flow("45.33.32.156", None, None, 1024, 1)], 1, false),
            &HashSet::new(),
            &HashSet::new(),
            &rep,
            &NativeAllowlist::default(),
            &[],
            now,
        );
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].severity, ThreatSeverity::Critical);
        assert_eq!(hits[0].reputation_feed.as_deref(), Some("abusech_feodo"));
    }

    #[test]
    fn respeita_aprendizado_7_dias_e_ignora_cdn_global() {
        let rep = ReputationStore::new(true);
        let now = Utc::now();
        let known_cc: HashSet<String> = ["BR", "US"].into_iter().map(ToOwned::to_owned).collect();
        let known_asn: HashSet<u32> = [28573].into_iter().collect();

        // Com 3 dias de histórico não dispara por país/ASN inédito.
        assert!(evaluate_window(
            &window(
                vec![flow("45.33.32.10", Some("RU"), Some(64500), 2_000_000, 10)],
                3,
                true
            ),
            &known_cc,
            &known_asn,
            &rep,
            &NativeAllowlist::default(),
            &[],
            now,
        )
        .is_empty());

        // Cloudflare (AS13335) é ignorado mesmo com 14 dias.
        assert!(evaluate_window(
            &window(
                vec![flow("1.1.1.1", Some("NL"), Some(13335), 5_000_000, 20)],
                14,
                true
            ),
            &known_cc,
            &known_asn,
            &rep,
            &NativeAllowlist::default(),
            &[],
            now,
        )
        .is_empty());

        // ASN desconhecido com 14 dias e >= 1 MiB dispara!
        let hits = evaluate_window(
            &window(
                vec![flow("45.33.32.10", Some("RU"), Some(64500), 2_000_000, 10)],
                14,
                true,
            ),
            &known_cc,
            &known_asn,
            &rep,
            &NativeAllowlist::default(),
            &[],
            now,
        );
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].scope_suffix, "asn:64500");
    }
}
