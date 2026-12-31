//! Supressões anti-falso positivo (`firewall_threat_suppressions`) e allowlist
//! nativa do NetMonitor (`docs/firewall/deteccao_ameacas.md` §3 e §7).

use std::{collections::HashSet, net::IpAddr};

use chrono::{DateTime, Utc};
use ipnet::IpNet;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use super::types::ThreatKind;

/// ASNs de infraestrutura/CDN globais de baixíssimo sinal geográfico (anycast),
/// ignorados na detecção de "país/ASN inédito" para evitar falsos positivos.
pub const GLOBAL_CDN_ASNS: [u32; 8] = [
    13335, // Cloudflare
    15169, // Google
    54113, // Fastly
    20940, // Akamai
    16509, // Amazon AWS
    8075,  // Microsoft
    32934, // Meta
    36459, // GitHub
];

/// Portas inerentemente periódicas ignoradas pelo detector de beaconing.
pub const PERIODIC_LEGIT_PORTS: [u16; 6] = [53, 67, 68, 123, 853, 51820];

/// Tipo de correspondência em `firewall_threat_suppressions`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum SuppressionMatchType {
    Ip,
    Cidr,
    Country,
    Asn,
    Service,
    BeaconTuple,
    HourlySlot,
}

impl SuppressionMatchType {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ip => "ip",
            Self::Cidr => "cidr",
            Self::Country => "country",
            Self::Asn => "asn",
            Self::Service => "service",
            Self::BeaconTuple => "beacon_tuple",
            Self::HourlySlot => "hourly_slot",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "ip" => Some(Self::Ip),
            "cidr" => Some(Self::Cidr),
            "country" => Some(Self::Country),
            "asn" => Some(Self::Asn),
            "service" => Some(Self::Service),
            "beacon_tuple" => Some(Self::BeaconTuple),
            "hourly_slot" => Some(Self::HourlySlot),
            _ => None,
        }
    }
}

/// Regra de supressão carregada do banco ou passada em teste unitário.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SuppressionRule {
    pub target_id: Option<i64>,
    pub threat_kind: Option<ThreatKind>,
    pub match_type: SuppressionMatchType,
    pub match_value: String,
    pub expires_at: Option<DateTime<Utc>>,
}

/// Contexto de um candidato a alerta para verificar se há supressão ativa.
#[derive(Debug, Clone, Default)]
pub struct SuppressionSubject<'a> {
    pub target_id: i64,
    pub threat_kind: Option<ThreatKind>,
    pub ip: Option<IpAddr>,
    pub country: Option<&'a str>,
    pub asn: Option<u32>,
    /// Ex.: `"tcp:443"`
    pub service: Option<&'a str>,
    /// Ex.: `"192.168.1.10->45.33.32.156:443"`
    pub beacon_tuple: Option<&'a str>,
    /// Ex.: `"weekday:03"` ou `"weekend:14"`
    pub hourly_slot: Option<&'a str>,
}

/// Allowlist nativa derivada do próprio inventário do NetMonitor (central,
/// probes/agentes, scanners ativos, testes de enlace, portas WireGuard e
/// destinos de monitores).
#[derive(Debug, Clone, Default)]
pub struct NativeAllowlist {
    /// IPs da central, probes/agentes e scanners `discovery_runs` ativos.
    pub netmonitor_ips: HashSet<IpAddr>,
    /// Destinos externos monitorados (`monitors`, `dns_servers`, webhooks).
    pub known_monitor_dests: HashSet<IpAddr>,
    /// Portas UDP de WireGuard cadastradas em `vpn_servers`.
    pub wireguard_ports: HashSet<u16>,
    /// Países explicitamente vigiados pelo operador (para `unusual_destination`).
    pub watched_countries: HashSet<String>,
}

impl NativeAllowlist {
    #[must_use]
    pub fn is_netmonitor_origin(&self, ip: IpAddr) -> bool {
        self.netmonitor_ips.contains(&ip)
    }

    #[must_use]
    pub fn is_known_periodic_legit(&self, dst_ip: IpAddr, dst_port: u16) -> bool {
        PERIODIC_LEGIT_PORTS.contains(&dst_port)
            || self.wireguard_ports.contains(&dst_port)
            || self.netmonitor_ips.contains(&dst_ip)
            || self.known_monitor_dests.contains(&dst_ip)
    }

    #[must_use]
    pub fn is_global_cdn_asn(asn: u32) -> bool {
        GLOBAL_CDN_ASNS.contains(&asn)
    }
}

/// Avalia se o candidato está coberto por alguma regra de supressão vigente em `now`.
#[must_use]
pub fn is_suppressed(
    subject: &SuppressionSubject<'_>,
    rules: &[SuppressionRule],
    now: DateTime<Utc>,
) -> bool {
    rules.iter().any(|rule| matches_rule(rule, subject, now))
}

fn matches_rule(
    rule: &SuppressionRule,
    subject: &SuppressionSubject<'_>,
    now: DateTime<Utc>,
) -> bool {
    if rule.expires_at.is_some_and(|exp| exp <= now) {
        return false;
    }
    if let Some(tid) = rule.target_id {
        if tid != subject.target_id {
            return false;
        }
    }
    if let (Some(rule_kind), Some(sub_kind)) = (rule.threat_kind, subject.threat_kind) {
        if rule_kind != sub_kind {
            return false;
        }
    }

    match rule.match_type {
        SuppressionMatchType::Ip => subject
            .ip
            .zip(rule.match_value.trim().parse::<IpAddr>().ok())
            .is_some_and(|(a, b)| a == b),
        SuppressionMatchType::Cidr => subject
            .ip
            .zip(rule.match_value.trim().parse::<IpNet>().ok())
            .is_some_and(|(ip, net)| net.contains(&ip)),
        SuppressionMatchType::Country => subject
            .country
            .is_some_and(|cc| cc.eq_ignore_ascii_case(rule.match_value.trim())),
        SuppressionMatchType::Asn => subject
            .asn
            .zip(
                rule.match_value
                    .trim()
                    .trim_start_matches("AS")
                    .trim_start_matches("as")
                    .parse::<u32>()
                    .ok(),
            )
            .is_some_and(|(a, b)| a == b),
        SuppressionMatchType::Service => subject
            .service
            .is_some_and(|svc| svc.eq_ignore_ascii_case(rule.match_value.trim())),
        SuppressionMatchType::BeaconTuple => subject
            .beacon_tuple
            .is_some_and(|tup| tup.eq_ignore_ascii_case(rule.match_value.trim())),
        SuppressionMatchType::HourlySlot => subject
            .hourly_slot
            .is_some_and(|slot| slot.eq_ignore_ascii_case(rule.match_value.trim())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supressao_respeita_expiracao_escopo_e_cidr() {
        let now = Utc::now();
        let rules = vec![
            SuppressionRule {
                target_id: Some(1),
                threat_kind: Some(ThreatKind::PortScan),
                match_type: SuppressionMatchType::Cidr,
                match_value: "10.20.0.0/16".into(),
                expires_at: Some(now + chrono::Duration::hours(1)),
            },
            SuppressionRule {
                target_id: None,
                threat_kind: None,
                match_type: SuppressionMatchType::Country,
                match_value: "DE".into(),
                expires_at: Some(now - chrono::Duration::minutes(1)), // expirada
            },
        ];

        let inside = SuppressionSubject {
            target_id: 1,
            threat_kind: Some(ThreatKind::PortScan),
            ip: Some("10.20.5.9".parse().unwrap()),
            ..Default::default()
        };
        assert!(is_suppressed(&inside, &rules, now));

        let other_target = SuppressionSubject {
            target_id: 2,
            ..inside.clone()
        };
        assert!(!is_suppressed(&other_target, &rules, now));

        let expired_country = SuppressionSubject {
            target_id: 1,
            threat_kind: Some(ThreatKind::UnusualDestination),
            country: Some("DE"),
            ..Default::default()
        };
        assert!(!is_suppressed(&expired_country, &rules, now));
    }
}
