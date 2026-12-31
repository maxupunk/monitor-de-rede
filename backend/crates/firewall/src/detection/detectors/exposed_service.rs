//! Detector 6: Novo serviço exposto (`new_exposed_service`).
//!
//! Combina duas fontes:
//! 1. Configuração (`ObservedState.exposed_wan_ports`): porta `accept` na WAN ou
//!    `PortForward` / `/ip/service` MikroTik não presente em `firewall_known_services`.
//! 2. Tráfego real (`FlowWindowSummary.inboundAcceptedPorts[]`): ≥ 3 conexões
//!    aceitas vindas de `wan` numa porta desconhecida (captura inclusive
//!    containers Docker publicados por fora do ruleset gerenciado).

use std::collections::HashSet;

use chrono::{DateTime, Utc};
use serde_json::{json, Map};

use crate::{
    detection::{
        suppressions::{is_suppressed, NativeAllowlist, SuppressionRule, SuppressionSubject},
        types::{InboundAcceptedPort, SuggestedAction, ThreatFinding, ThreatKind, ThreatSeverity},
    },
    driver::ExposedPort,
    model::Protocol,
};

pub const INBOUND_CONN_THRESHOLD: u64 = 3;

/// Portas administrativas / banco / daemon cuja exposição na WAN é `critical`.
pub const SENSITIVE_EXPOSED_PORTS: [u16; 15] = [
    22,    // SSH
    23,    // Telnet
    161,   // SNMP
    445,   // SMB
    2375,  // Docker HTTP
    2376,  // Docker TLS
    3306,  // MySQL
    3389,  // RDP
    5432,  // PostgreSQL
    6379,  // Redis
    8291,  // MikroTik WinBox
    8728,  // MikroTik API
    8729,  // MikroTik API-SSL
    9200,  // Elasticsearch
    27017, // MongoDB
];

/// Identidade canônica `(proto, port)` de um serviço conhecido/aprovado.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct KnownServiceKey {
    pub proto: String,
    pub port: u16,
}

impl KnownServiceKey {
    #[must_use]
    pub fn new(proto: &str, port: u16) -> Self {
        Self {
            proto: proto.to_ascii_lowercase(),
            port,
        }
    }
}

/// Avalia portas expostas tanto no `ObservedState` quanto no tráfego `inboundAcceptedPorts[]`.
#[allow(clippy::too_many_arguments)]
#[must_use]
pub fn evaluate_exposed_services(
    target_id: i64,
    target_name: &str,
    site_id: Option<i64>,
    device_id: Option<i64>,
    observed_wan_ports: &[ExposedPort],
    inbound_accepted: &[InboundAcceptedPort],
    known_services: &HashSet<KnownServiceKey>,
    allowlist: &NativeAllowlist,
    suppressions: &[SuppressionRule],
    now: DateTime<Utc>,
) -> Vec<ThreatFinding> {
    let mut findings = Vec::new();
    let mut emitted: HashSet<KnownServiceKey> = HashSet::new();

    // 1. Portas expostas no ruleset observado.
    for ep in observed_wan_ports {
        for proto_str in expand_proto(ep.proto) {
            let key = KnownServiceKey::new(proto_str, ep.port);
            if should_skip(
                target_id,
                &key,
                known_services,
                allowlist,
                suppressions,
                now,
            ) || !emitted.insert(key.clone())
            {
                continue;
            }
            findings.push(build_finding(
                target_id,
                target_name,
                site_id,
                device_id,
                &key.proto,
                ep.port,
                "observed_ruleset",
                ep.rule_id.as_deref(),
                None,
                now,
            ));
        }
    }

    // 2. Portas recebendo conexões aceitas reais vindas da zona WAN.
    for acc in inbound_accepted {
        if acc.conns_count < INBOUND_CONN_THRESHOLD {
            continue;
        }
        for proto_str in expand_proto(acc.proto) {
            let key = KnownServiceKey::new(proto_str, acc.dst_port);
            if should_skip(
                target_id,
                &key,
                known_services,
                allowlist,
                suppressions,
                now,
            ) || !emitted.insert(key.clone())
            {
                continue;
            }
            findings.push(build_finding(
                target_id,
                target_name,
                site_id,
                device_id,
                &key.proto,
                acc.dst_port,
                "wan_accepted_traffic",
                acc.rule_id.as_deref(),
                Some(acc.conns_count),
                now,
            ));
        }
    }

    findings
}

fn should_skip(
    target_id: i64,
    key: &KnownServiceKey,
    known_services: &HashSet<KnownServiceKey>,
    allowlist: &NativeAllowlist,
    suppressions: &[SuppressionRule],
    now: DateTime<Utc>,
) -> bool {
    if known_services.contains(key) {
        return true;
    }
    // Porta UDP do próprio servidor WireGuard cadastrado no NetMonitor.
    if key.proto == "udp" && allowlist.wireguard_ports.contains(&key.port) {
        return true;
    }
    let svc_label = format!("{}:{}", key.proto, key.port);
    let subject = SuppressionSubject {
        target_id,
        threat_kind: Some(ThreatKind::NewExposedService),
        service: Some(&svc_label),
        ..Default::default()
    };
    is_suppressed(&subject, suppressions, now)
}

#[allow(clippy::too_many_arguments)]
fn build_finding(
    target_id: i64,
    target_name: &str,
    site_id: Option<i64>,
    device_id: Option<i64>,
    proto: &str,
    port: u16,
    source: &str,
    rule_id: Option<&str>,
    conns_count: Option<u64>,
    now: DateTime<Utc>,
) -> ThreatFinding {
    let sensitive = SENSITIVE_EXPOSED_PORTS.contains(&port);
    let severity = if sensitive {
        ThreatSeverity::Critical
    } else {
        ThreatSeverity::Warning
    };
    let score = if sensitive { 0.94 } else { 0.72 };

    let mut metric_facts = Map::new();
    metric_facts.insert("firewallExposedPort".into(), json!(port));

    let mut evidence = Map::new();
    evidence.insert("proto".into(), json!(proto));
    evidence.insert("port".into(), json!(port));
    evidence.insert("sensitive".into(), json!(sensitive));
    evidence.insert("detectionSource".into(), json!(source));
    if let Some(rid) = rule_id {
        evidence.insert("ruleId".into(), json!(rid));
    }
    if let Some(c) = conns_count {
        evidence.insert("connsCount".into(), json!(c));
    }

    let message = if sensitive {
        format!(
            "Porta sensível exposta na WAN em {target_name}: {proto}/{port} (não aprovada no inventário)."
        )
    } else {
        format!("Novo serviço exposto na WAN em {target_name}: {proto}/{port}.")
    };

    ThreatFinding {
        kind: ThreatKind::NewExposedService,
        target_id,
        target_name: target_name.to_owned(),
        site_id,
        device_id,
        scope_suffix: format!("{proto}:{port}"),
        is_fleet_scope: false,
        severity,
        score,
        message,
        source_ip: None,
        dest_ip: None,
        dest_port: Some(port),
        proto: Some(proto.to_owned()),
        country: None,
        asn: None,
        asn_org: None,
        reputation_feed: None,
        metric_facts,
        evidence,
        suggested_actions: vec![
            SuggestedAction::ApproveExposedService {
                label: "Reconhecer como serviço esperado".to_owned(),
                requires_admin: true,
                target_id,
                proto: proto.to_owned(),
                port,
            },
            SuggestedAction::BlockExposedPort {
                label: format!("Bloquear {proto}/{port} na WAN"),
                requires_admin: true,
                target_id,
                proto: proto.to_owned(),
                port,
                route: format!(
                    "/firewall/rules?target={target_id}&wizard=block_port&proto={proto}&port={port}"
                ),
            },
        ],
        recovered: false,
        refresh_open: false,
        detected_at: now,
    }
}

fn expand_proto(proto: Protocol) -> &'static [&'static str] {
    match proto {
        Protocol::Tcp => &["tcp"],
        Protocol::Udp => &["udp"],
        Protocol::TcpUdp => &["tcp", "udp"],
        Protocol::Icmp => &["icmp"],
        Protocol::Icmpv6 => &["icmpv6"],
        Protocol::Any => &["tcp"],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifica_winbox_e_postgres_como_criticos_e_ignora_aprovados_e_wireguard() {
        let now = Utc::now();
        let mut known = HashSet::new();
        known.insert(KnownServiceKey::new("tcp", 443));

        let mut allow = NativeAllowlist::default();
        allow.wireguard_ports.insert(51820);

        let observed = vec![
            ExposedPort {
                proto: Protocol::Tcp,
                port: 443,
                zone: Some("wan".into()),
                rule_id: None,
            },
            ExposedPort {
                proto: Protocol::Udp,
                port: 51820,
                zone: Some("wan".into()),
                rule_id: None,
            },
            ExposedPort {
                proto: Protocol::Tcp,
                port: 8291,
                zone: Some("wan".into()),
                rule_id: Some("mk-winbox".into()),
            },
        ];
        let traffic = vec![InboundAcceptedPort {
            dst_ip: "203.0.113.10".parse().unwrap(),
            dst_port: 5432,
            proto: Protocol::Tcp,
            rule_id: None,
            conns_count: 5,
            bytes_in: 4096,
        }];

        let hits = evaluate_exposed_services(
            1,
            "gw-mk",
            Some(1),
            Some(1),
            &observed,
            &traffic,
            &known,
            &allow,
            &[],
            now,
        );
        assert_eq!(hits.len(), 2);
        assert!(hits.iter().all(|h| h.severity == ThreatSeverity::Critical));
        assert!(hits.iter().any(|h| h.dest_port == Some(8291)));
        assert!(hits.iter().any(|h| h.dest_port == Some(5432)));
    }
}
