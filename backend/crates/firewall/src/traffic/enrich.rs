//! Enriquecimento puro de fluxos e eventos de drop:
//! - Resolução de zonas a partir de `CanonicalRuleset` (por interface/rede lógica e CIDR);
//! - Resolução de hosts internos via cache de inventário (`devices.ip_address`);
//! - Mapeamento `ruleShortId -> ruleId` canônico;
//! - Classificação nas 4 camadas da visualização (`internet`, `edge`, `zone`, `host`);
//! - Enriquecimento opcional GeoIP/ASN via [`GeoIpEnricher`].

use std::{collections::HashMap, net::IpAddr};

use ipnet::IpNet;

use crate::model::{CanonicalRuleset, FirewallZone, ZoneRole};

use super::{
    geoip::{is_non_public_ip, GeoIpEnricher},
    model::{GeoInfo, TrafficNodeKind},
};

/// Dica de dispositivo do inventário (`devices.ip_address` / `device_interfaces`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceHint {
    pub device_id: i64,
    pub name: String,
}

/// Metadados pré-indexados do ruleset de um alvo para lookup O(1) / O(zonas).
#[derive(Debug, Clone, Default)]
pub struct TargetEnrichmentIndex {
    pub target_id: i64,
    pub target_name: String,
    pub local_ips: Vec<IpAddr>,
    pub zones: Vec<CompiledZone>,
    /// `rule_short_id` (8 chars) → `rule_uuid` completo.
    pub rule_short_to_full: HashMap<String, String>,
}

#[derive(Debug, Clone)]
pub struct CompiledZone {
    pub id: String,
    pub name: String,
    pub role: ZoneRole,
    pub interfaces: Vec<String>,
    pub cidrs: Vec<IpNet>,
}

impl TargetEnrichmentIndex {
    #[must_use]
    pub fn from_ruleset(
        target_id: i64,
        target_name: String,
        local_ips: Vec<IpAddr>,
        ruleset: &CanonicalRuleset,
    ) -> Self {
        let zones = ruleset.zones.iter().map(compile_zone).collect();
        let mut rule_short_to_full = HashMap::new();
        for rule in &ruleset.rules {
            let full = rule.id.to_string();
            let short8: String = full.chars().filter(|c| *c != '-').take(8).collect();
            rule_short_to_full.insert(short8, full.clone());
            rule_short_to_full.insert(full.clone(), full);
        }
        for nat in &ruleset.nat_rules {
            let full = nat.id.to_string();
            let short8: String = full.chars().filter(|c| *c != '-').take(8).collect();
            rule_short_to_full.insert(short8, full.clone());
            rule_short_to_full.insert(full.clone(), full);
        }
        Self {
            target_id,
            target_name,
            local_ips,
            zones,
            rule_short_to_full,
        }
    }

    /// Resolve uma zona a partir do nome da interface ou do IP.
    #[must_use]
    pub fn resolve_zone(&self, iface: Option<&str>, ip: IpAddr) -> Option<&CompiledZone> {
        if let Some(iface) = iface.filter(|s| !s.is_empty()) {
            if let Some(z) = self.zones.iter().find(|z| {
                z.interfaces
                    .iter()
                    .any(|cand| cand.eq_ignore_ascii_case(iface))
            }) {
                return Some(z);
            }
        }
        if let Some(z) = self
            .zones
            .iter()
            .find(|z| z.cidrs.iter().any(|net| net.contains(&ip)))
        {
            return Some(z);
        }
        // IP público sem zona casada cai na zona `wan` se existir.
        if !is_non_public_ip(ip) {
            return self.zones.iter().find(|z| z.role == ZoneRole::Wan);
        }
        None
    }

    /// Resolve `rule_short_id` (ex.: `a1b2c3d4`) para o UUID completo da regra.
    #[must_use]
    pub fn resolve_rule_id(&self, short_or_full: Option<&str>) -> Option<String> {
        let raw = short_or_full?.trim();
        if raw.is_empty() {
            return None;
        }
        self.rule_short_to_full
            .get(raw)
            .cloned()
            .or_else(|| Some(raw.to_string()))
    }

    #[must_use]
    pub fn is_local_ip(&self, ip: IpAddr) -> bool {
        self.local_ips.contains(&ip)
    }
}

fn compile_zone(zone: &FirewallZone) -> CompiledZone {
    let mut interfaces = zone.interfaces.clone();
    interfaces.extend(zone.logical_networks.iter().cloned());
    let cidrs = zone
        .subnets
        .iter()
        .filter_map(|raw| raw.trim().parse::<IpNet>().ok())
        .collect();
    CompiledZone {
        id: zone.id.clone(),
        name: zone.name.clone(),
        role: zone.role,
        interfaces,
        cidrs,
    }
}

/// Extremidade classificada nas 4 camadas (`internet`, `edge`, `zone`, `host`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedEndpoint {
    pub node_id: String,
    pub label: String,
    pub kind: TrafficNodeKind,
    pub zone_id: Option<String>,
    pub zone_role: Option<ZoneRole>,
    pub ip: Option<IpAddr>,
    pub device_id: Option<i64>,
    pub geo: Option<GeoInfo>,
}

/// Classifica um IP/interface numa das 4 camadas da visualização animada.
#[must_use]
pub fn resolve_endpoint(
    ip: IpAddr,
    iface: Option<&str>,
    index: &TargetEnrichmentIndex,
    inventory: &HashMap<IpAddr, DeviceHint>,
    geoip: &GeoIpEnricher,
) -> ResolvedEndpoint {
    let zone = index.resolve_zone(iface, ip);
    let zone_id = zone.map(|z| z.id.clone());
    let zone_role = zone.map(|z| z.role);

    if index.is_local_ip(ip) {
        return ResolvedEndpoint {
            node_id: format!("edge:{}", index.target_id),
            label: if index.target_name.is_empty() {
                format!("Alvo #{}", index.target_id)
            } else {
                index.target_name.clone()
            },
            kind: TrafficNodeKind::Edge,
            zone_id,
            zone_role,
            ip: Some(ip),
            device_id: None,
            geo: None,
        };
    }

    if !is_non_public_ip(ip) && zone_role.is_none_or(|r| r == ZoneRole::Wan) {
        return ResolvedEndpoint {
            node_id: "internet".to_string(),
            label: "Internet".to_string(),
            kind: TrafficNodeKind::Internet,
            zone_id: zone_id.or_else(|| Some("wan".to_string())),
            zone_role: Some(ZoneRole::Wan),
            ip: Some(ip),
            device_id: None,
            geo: geoip.lookup(ip),
        };
    }

    // Host interno: cruza com inventário de dispositivos.
    if let Some(hint) = inventory.get(&ip) {
        return ResolvedEndpoint {
            node_id: format!("host:{ip}"),
            label: hint.name.clone(),
            kind: TrafficNodeKind::Host,
            zone_id,
            zone_role,
            ip: Some(ip),
            device_id: Some(hint.device_id),
            geo: None,
        };
    }

    ResolvedEndpoint {
        node_id: format!("host:{ip}"),
        label: ip.to_string(),
        kind: TrafficNodeKind::Host,
        zone_id,
        zone_role,
        ip: Some(ip),
        device_id: None,
        geo: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{FirewallZone, ZoneRole};

    #[test]
    fn resolve_internet_borda_e_host_com_inventario() {
        let mut ruleset = CanonicalRuleset::default();
        ruleset.zones.push(FirewallZone {
            id: "wan".into(),
            name: "WAN".into(),
            interfaces: vec!["eth0".into()],
            logical_networks: vec!["wan".into()],
            subnets: vec![],
            role: ZoneRole::Wan,
            input: Default::default(),
            output: Default::default(),
            forward: Default::default(),
            masquerade: true,
            mss_clamping: false,
        });
        ruleset.zones.push(FirewallZone {
            id: "lan".into(),
            name: "LAN".into(),
            interfaces: vec!["br-lan".into()],
            logical_networks: vec!["lan".into()],
            subnets: vec!["192.168.10.0/24".into()],
            role: ZoneRole::Lan,
            input: Default::default(),
            output: Default::default(),
            forward: Default::default(),
            masquerade: false,
            mss_clamping: false,
        });

        let index = TargetEnrichmentIndex::from_ruleset(
            12,
            "gw-matriz".into(),
            vec!["192.168.10.1".parse().unwrap()],
            &ruleset,
        );
        let mut inv = HashMap::new();
        inv.insert(
            "192.168.10.20".parse().unwrap(),
            DeviceHint {
                device_id: 47,
                name: "NAS-Synology".into(),
            },
        );
        let geo = GeoIpEnricher::new(std::env::temp_dir(), false);

        let inet = resolve_endpoint("1.1.1.1".parse().unwrap(), None, &index, &inv, &geo);
        assert_eq!(inet.kind, TrafficNodeKind::Internet);
        assert_eq!(inet.node_id, "internet");

        let edge = resolve_endpoint("192.168.10.1".parse().unwrap(), None, &index, &inv, &geo);
        assert_eq!(edge.kind, TrafficNodeKind::Edge);
        assert_eq!(edge.node_id, "edge:12");

        let host = resolve_endpoint("192.168.10.20".parse().unwrap(), None, &index, &inv, &geo);
        assert_eq!(host.kind, TrafficNodeKind::Host);
        assert_eq!(host.label, "NAS-Synology");
        assert_eq!(host.device_id, Some(47));
        assert_eq!(host.zone_id.as_deref(), Some("lan"));
    }
}
