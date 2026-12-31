//! Catálogo de modelos prontos (presets) do Modo Básico de Firewall (ADR 036 / UX §5.1).
//!
//! Todos os presets produzem fragmentos canônicos puros e determinísticos
//! (UUIDs estáveis v5/constantes), permitindo aplicação repetível nos três
//! drivers (`DebianNftables`, `OpenwrtFw4`, `MikrotikRouterOs`).

use uuid::Uuid;

use crate::{
    model::{
        AddressMatch, DefaultPolicies, DriverKind, FirewallRule, IpFamily, LogOptions,
        PolicyAction, PortSpec, Protocol, RateLimit, RuleAction, RuleDirection, RuleOrigin,
        ServiceEntry, ServiceMatch, ServiceMatchKind, TimeUnit,
    },
    views::FirewallPreset,
};

#[allow(clippy::too_many_arguments)]
fn wizard_rule(
    id: Uuid,
    name: &str,
    priority: i32,
    direction: RuleDirection,
    src_zone: Option<&str>,
    service: ServiceMatch,
    action: RuleAction,
    rate_limit: Option<RateLimit>,
    log: LogOptions,
    template: &str,
) -> FirewallRule {
    FirewallRule {
        id,
        name: name.to_string(),
        description: None,
        enabled: true,
        priority,
        direction,
        family: IpFamily::Any,
        src_zone: src_zone.map(str::to_string),
        dest_zone: None,
        src: AddressMatch::default(),
        dest: AddressMatch::default(),
        service,
        action,
        rate_limit,
        log,
        schedule: None,
        expires_at: None,
        origin: RuleOrigin::Wizard {
            template: template.to_string(),
        },
        counter_enabled: true,
    }
}

fn tcp_port(port: u16) -> ServiceMatch {
    ServiceMatch {
        match_kind: ServiceMatchKind::Inline {
            entries: vec![ServiceEntry {
                protocol: Protocol::Tcp,
                ports: vec![PortSpec::Single { port }],
                icmp_types: Vec::new(),
            }],
        },
        negate: false,
    }
}

fn udp_port(port: u16) -> ServiceMatch {
    ServiceMatch {
        match_kind: ServiceMatchKind::Inline {
            entries: vec![ServiceEntry {
                protocol: Protocol::Udp,
                ports: vec![PortSpec::Single { port }],
                icmp_types: Vec::new(),
            }],
        },
        negate: false,
    }
}

fn icmp_service(icmp_types: Vec<&str>) -> ServiceMatch {
    ServiceMatch {
        match_kind: ServiceMatchKind::Inline {
            entries: vec![ServiceEntry {
                protocol: Protocol::Icmp,
                ports: Vec::new(),
                icmp_types: icmp_types.into_iter().map(str::to_string).collect(),
            }],
        },
        negate: false,
    }
}

/// Retorna o catálogo canônico dos 6 modelos prontos do Modo Básico.
#[must_use]
pub fn catalog() -> Vec<FirewallPreset> {
    vec![
        FirewallPreset {
            id: "web-server-safe".to_string(),
            title: "Servidor Web seguro".to_string(),
            description: "Libera HTTP (80) e HTTPS (443), mantém SSH restrito pelo Anti-Lockout e bloqueia o restante da entrada.".to_string(),
            recommended_for: vec![DriverKind::DebianNftables],
            defaults_override: Some(DefaultPolicies {
                input: PolicyAction::Drop,
                output: PolicyAction::Accept,
                forward: PolicyAction::Drop,
                ..DefaultPolicies::default()
            }),
            rules: vec![
                wizard_rule(
                    Uuid::from_u128(0x1000_0001_0000_4000_8000_0000_0000_0001),
                    "Permitir HTTP (80/TCP)",
                    100,
                    RuleDirection::Input,
                    None,
                    tcp_port(80),
                    RuleAction::Accept,
                    None,
                    LogOptions::default(),
                    "web-server-safe",
                ),
                wizard_rule(
                    Uuid::from_u128(0x1000_0001_0000_4000_8000_0000_0000_0002),
                    "Permitir HTTPS (443/TCP)",
                    110,
                    RuleDirection::Input,
                    None,
                    tcp_port(443),
                    RuleAction::Accept,
                    None,
                    LogOptions::default(),
                    "web-server-safe",
                ),
            ],
        },
        FirewallPreset {
            id: "docker-host-protected".to_string(),
            title: "Servidor Docker protegido".to_string(),
            description: "Preserva as chains do Docker na tabela isolada e restringe o acesso direto ao host.".to_string(),
            recommended_for: vec![DriverKind::DebianNftables],
            defaults_override: Some(DefaultPolicies {
                input: PolicyAction::Drop,
                output: PolicyAction::Accept,
                forward: PolicyAction::Drop,
                ..DefaultPolicies::default()
            }),
            rules: vec![wizard_rule(
                Uuid::from_u128(0x1000_0002_0000_4000_8000_0000_0000_0001),
                "Permitir Proxy HTTPS (443/TCP)",
                100,
                RuleDirection::Input,
                None,
                tcp_port(443),
                RuleAction::Accept,
                None,
                LogOptions::default(),
                "docker-host-protected",
            )],
        },
        FirewallPreset {
            id: "openwrt-router-safe".to_string(),
            title: "Roteador OpenWrt seguro".to_string(),
            description: "Entrada WAN bloqueada, proteção contra SYN flood, ping essencial controlado e saída LAN preservada.".to_string(),
            recommended_for: vec![DriverKind::OpenwrtFw4],
            defaults_override: Some(DefaultPolicies {
                input: PolicyAction::Drop,
                output: PolicyAction::Accept,
                forward: PolicyAction::Drop,
                syn_flood_protection: true,
                drop_invalid: true,
                ..DefaultPolicies::default()
            }),
            rules: vec![wizard_rule(
                Uuid::from_u128(0x1000_0003_0000_4000_8000_0000_0000_0001),
                "Permitir Ping limitado (ICMP)",
                100,
                RuleDirection::Input,
                Some("wan"),
                icmp_service(vec!["echo-request"]),
                RuleAction::Accept,
                Some(RateLimit {
                    count: 10,
                    per: TimeUnit::Second,
                    burst: Some(20),
                }),
                LogOptions::default(),
                "openwrt-router-safe",
            )],
        },
        FirewallPreset {
            id: "mikrotik-router-safe".to_string(),
            title: "Roteador MikroTik seguro".to_string(),
            description: "Entrada WAN bloqueada, Winbox/SSH/API restritos à LAN/VPN, regras manuais do Winbox preservadas e proteção anti-scan.".to_string(),
            recommended_for: vec![DriverKind::MikrotikRouterOs],
            defaults_override: Some(DefaultPolicies {
                input: PolicyAction::Drop,
                output: PolicyAction::Accept,
                forward: PolicyAction::Drop,
                drop_invalid: true,
                ..DefaultPolicies::default()
            }),
            rules: vec![wizard_rule(
                Uuid::from_u128(0x1000_0004_0000_4000_8000_0000_0000_0001),
                "Permitir Winbox pela LAN (8291/TCP)",
                100,
                RuleDirection::Input,
                Some("lan"),
                tcp_port(8291),
                RuleAction::Accept,
                None,
                LogOptions::default(),
                "mikrotik-router-safe",
            )],
        },
        FirewallPreset {
            id: "vpn-wireguard-monitor".to_string(),
            title: "Liberar monitoramento via VPN WireGuard".to_string(),
            description: "Permite ICMP (ping) e SNMP (161/UDP) vindos da interface/zona VPN WireGuard para monitoramento pela central.".to_string(),
            recommended_for: vec![
                DriverKind::DebianNftables,
                DriverKind::OpenwrtFw4,
                DriverKind::MikrotikRouterOs,
            ],
            defaults_override: None,
            rules: vec![
                wizard_rule(
                    Uuid::from_u128(0x1000_0005_0000_4000_8000_0000_0000_0001),
                    "Permitir ICMP pela VPN",
                    90,
                    RuleDirection::Input,
                    Some("vpn"),
                    icmp_service(Vec::new()),
                    RuleAction::Accept,
                    None,
                    LogOptions::default(),
                    "vpn-wireguard-monitor",
                ),
                wizard_rule(
                    Uuid::from_u128(0x1000_0005_0000_4000_8000_0000_0000_0002),
                    "Permitir SNMP pela VPN (161/UDP)",
                    95,
                    RuleDirection::Input,
                    Some("vpn"),
                    udp_port(161),
                    RuleAction::Accept,
                    None,
                    LogOptions::default(),
                    "vpn-wireguard-monitor",
                ),
            ],
        },
        FirewallPreset {
            id: "emergency-lockdown".to_string(),
            title: "Modo emergência (trancar entrada WAN)".to_string(),
            description: "Bloqueia todas as novas conexões de entrada pela WAN preservando Anti-Lockout e conexões já estabelecidas.".to_string(),
            recommended_for: vec![
                DriverKind::DebianNftables,
                DriverKind::OpenwrtFw4,
                DriverKind::MikrotikRouterOs,
            ],
            defaults_override: Some(DefaultPolicies {
                input: PolicyAction::Drop,
                output: PolicyAction::Accept,
                forward: PolicyAction::Drop,
                drop_invalid: true,
                allow_established_related: true,
                ..DefaultPolicies::default()
            }),
            rules: vec![wizard_rule(
                Uuid::from_u128(0x1000_0006_0000_4000_8000_0000_0000_0001),
                "Bloquear novas entradas WAN (emergência)",
                50,
                RuleDirection::Input,
                Some("wan"),
                ServiceMatch::default(),
                RuleAction::Drop,
                None,
                LogOptions {
                    enabled: true,
                    prefix: None,
                    rate_limit_per_min: Some(60),
                },
                "emergency-lockdown",
            )],
        },
    ]
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    #[test]
    fn catalogo_tem_seis_presets_com_ids_unicos() {
        let presets = catalog();
        assert_eq!(presets.len(), 6);
        let ids: BTreeSet<&str> = presets.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids.len(), 6);
        assert!(presets.iter().all(|p| !p.rules.is_empty()));
    }
}
