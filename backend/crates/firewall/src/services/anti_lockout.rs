//! Validações puras anti-lockout do módulo Firewall (ADR 036 §5 e `deteccao_ameacas.md` §6).
//!
//! 100% puro (sem banco e sem E/S): recebe os endereços protegidos já carregados
//! e devolve `AppError::Validation` (HTTP `422`) sempre que um bloqueio rápido
//! ou edição de `ManagementGuard` puder isolar a central, a VPN ou a sessão do
//! operador.

use std::net::{IpAddr, SocketAddr};

use ipnet::{IpNet, Ipv4Net};
use netmonitor_core::shared::errors::{AppError, AppResult};

use crate::model::{IpFamily, ManagementGuard};

/// Prefixo mínimo admitido no bloqueio rápido (blocos gigantes exigem editor + commit-confirm).
pub const MIN_QUICK_BLOCK_IPV4_PREFIX: u8 = 16;
pub const MIN_QUICK_BLOCK_IPV6_PREFIX: u8 = 48;

/// Endereços e faixas que nunca podem ser atingidos por um bloqueio rápido.
#[derive(Debug, Clone, Default)]
pub struct ProtectedAddresses {
    /// CIDRs configurados em `ManagementGuard.preserve_management_cidrs`.
    pub management_cidrs: Vec<String>,
    /// Endereço IP do operador na requisição atual (`shared::client_addr::client_ip`).
    pub requester_ip: Option<IpAddr>,
    /// IPs/CIDRs conhecidos da central NetMonitor, da VPN (`vpn_servers`/`vpn_peers`)
    /// e do próprio equipamento/agente gerenciado.
    pub infrastructure_cidrs: Vec<String>,
}

/// Resultado da normalização de um IP ou CIDR de entrada.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedQuickBlockTarget {
    pub cidr: String,
    pub family: IpFamily,
    pub net: IpNet,
}

/// Normaliza uma string IP ou CIDR (`"198.51.100.42"` → `"198.51.100.42/32"`).
///
/// # Errors
///
/// `AppError::Validation` (422) se o valor não for um IPv4/IPv6 ou CIDR válido.
pub fn parse_normalized_cidr(raw: &str) -> AppResult<NormalizedQuickBlockTarget> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AppError::validation(
            "Informe um endereço IP ou faixa CIDR válida para o bloqueio.",
        ));
    }

    let net = if let Ok(parsed) = trimmed.parse::<IpNet>() {
        parsed.trunc()
    } else if let Ok(ip) = trimmed.parse::<IpAddr>() {
        IpNet::from(ip)
    } else {
        return Err(AppError::validation(format!(
            "Endereço IP ou faixa CIDR inválido: \"{trimmed}\"."
        )));
    };

    let family = match net {
        IpNet::V4(_) => IpFamily::Ipv4,
        IpNet::V6(_) => IpFamily::Ipv6,
    };

    Ok(NormalizedQuickBlockTarget {
        cidr: net.to_string(),
        family,
        net,
    })
}

/// Converte endereços IPv4-mapeados em IPv6 (`::ffff:a.b.c.d` / `/96..=128`) para
/// sua forma canônica IPv4 para que comparações e checagens de faixa especial
/// funcionem corretamente em ambientes dual-stack.
fn canonicalize_net(net: IpNet) -> IpNet {
    match net {
        IpNet::V6(v6) if v6.prefix_len() >= 96 => {
            if let Some(v4_addr) = v6.network().to_ipv4_mapped() {
                if let Ok(v4_net) = Ipv4Net::new(v4_addr, v6.prefix_len() - 96) {
                    return IpNet::V4(v4_net.trunc());
                }
            }
            net
        }
        other => other,
    }
}

fn canonicalize_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        v4 => v4,
    }
}

/// Verifica se duas faixas `IpNet` se intersectam (em qualquer direção),
/// normalizando endereços IPv4-mapeados em IPv6 (`::ffff:x.x.x.x`).
#[must_use]
pub fn nets_overlap(a: IpNet, b: IpNet) -> bool {
    match (canonicalize_net(a), canonicalize_net(b)) {
        (IpNet::V4(na), IpNet::V4(nb)) => na.contains(&nb.network()) || nb.contains(&na.network()),
        (IpNet::V6(na), IpNet::V6(nb)) => na.contains(&nb.network()) || nb.contains(&na.network()),
        _ => false,
    }
}

fn parse_optional_net(raw: &str) -> Option<IpNet> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(net) = trimmed.parse::<IpNet>() {
        return Some(canonicalize_net(net.trunc()));
    }
    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        return Some(IpNet::from(canonicalize_ip(ip)));
    }
    if let Ok(sock) = trimmed.parse::<SocketAddr>() {
        return Some(IpNet::from(canonicalize_ip(sock.ip())));
    }
    None
}

fn is_forbidden_special_range(net: IpNet) -> Option<&'static str> {
    match canonicalize_net(net) {
        IpNet::V4(v4) => {
            if v4.prefix_len() == 0 {
                return Some("não é permitido bloquear toda a internet (0.0.0.0/0)");
            }
            if v4.prefix_len() < MIN_QUICK_BLOCK_IPV4_PREFIX {
                return Some(
                    "a máscara IPv4 é ampla demais para bloqueio rápido (mínimo /16; use o editor de regras com commit-confirm)",
                );
            }
            let addr = v4.network();
            if addr.is_loopback() || nets_overlap(net, "127.0.0.0/8".parse().expect("loopback v4"))
            {
                return Some("não é permitido bloquear endereços de loopback (127.0.0.0/8)");
            }
            if addr.is_multicast()
                || nets_overlap(net, "224.0.0.0/4".parse().expect("multicast v4"))
            {
                return Some("não é permitido bloquear faixas multicast (224.0.0.0/4)");
            }
            if addr.is_link_local()
                || nets_overlap(net, "169.254.0.0/16".parse().expect("link-local v4"))
            {
                return Some("não é permitido bloquear endereços link-local (169.254.0.0/16)");
            }
            if addr.is_unspecified() || addr.is_broadcast() {
                return Some("não é permitido bloquear endereço reservado ou broadcast");
            }
            None
        }
        IpNet::V6(v6) => {
            if v6.prefix_len() == 0 {
                return Some("não é permitido bloquear todo o espaço IPv6 (::/0)");
            }
            if v6.prefix_len() < MIN_QUICK_BLOCK_IPV6_PREFIX {
                return Some(
                    "a máscara IPv6 é ampla demais para bloqueio rápido (mínimo /48; use o editor de regras com commit-confirm)",
                );
            }
            let addr = v6.network();
            if addr.is_loopback() || nets_overlap(net, "::1/128".parse().expect("loopback v6")) {
                return Some("não é permitido bloquear o loopback IPv6 (::1)");
            }
            if addr.is_multicast() || nets_overlap(net, "ff00::/8".parse().expect("multicast v6")) {
                return Some("não é permitido bloquear faixas multicast IPv6 (ff00::/8)");
            }
            if nets_overlap(net, "fe80::/10".parse().expect("link-local v6")) {
                return Some("não é permitido bloquear faixas link-local IPv6 (fe80::/10)");
            }
            if addr.is_unspecified() {
                return Some("não é permitido bloquear o endereço IPv6 não especificado (::)");
            }
            None
        }
    }
}

/// Valida um bloqueio rápido contra todas as proteções anti-lockout (ADR 036 §5).
///
/// # Errors
///
/// Retorna `AppError::Validation` (HTTP `422`) caso o alvo seja inválido,
/// especial/excessivamente amplo ou colida com a gerência, central, VPN ou a
/// sessão atual do operador.
pub fn validate_quick_block_safety(
    raw_cidr: &str,
    protected: &ProtectedAddresses,
) -> AppResult<NormalizedQuickBlockTarget> {
    let target = parse_normalized_cidr(raw_cidr)?;

    if let Some(reason) = is_forbidden_special_range(target.net) {
        return Err(AppError::validation(format!(
            "Bloqueio recusado pela trava anti-lockout: {reason}."
        )));
    }

    if let Some(req_ip) = protected.requester_ip {
        let req_net = IpNet::from(canonicalize_ip(req_ip));
        if nets_overlap(target.net, req_net) {
            return Err(AppError::validation(format!(
                "Bloqueio recusado pela trava anti-lockout: {} atinge o endereço da sua sessão atual ({req_ip}).",
                target.cidr
            )));
        }
    }

    for raw_mgmt in &protected.management_cidrs {
        if let Some(mgmt_net) = parse_optional_net(raw_mgmt) {
            if nets_overlap(target.net, mgmt_net) {
                return Err(AppError::validation(format!(
                    "Bloqueio recusado pela trava anti-lockout: {} colide com a faixa protegida de gerência ({raw_mgmt}).",
                    target.cidr
                )));
            }
        }
    }

    for raw_infra in &protected.infrastructure_cidrs {
        if let Some(infra_net) = parse_optional_net(raw_infra) {
            if nets_overlap(target.net, infra_net) {
                return Err(AppError::validation(format!(
                    "Bloqueio recusado pela trava anti-lockout: {} colide com o endereço da central, VPN ou do próprio alvo ({raw_infra}).",
                    target.cidr
                )));
            }
        }
    }

    Ok(target)
}

/// Exige confirmação digitando o nome exato do alvo ao desabilitar `ManagementGuard`.
///
/// # Errors
///
/// `AppError::Validation` (HTTP `422`) quando `guard.enabled == false` sem o
/// nome exato do alvo confirmado.
pub fn validate_management_guard_change(
    guard: &ManagementGuard,
    target_name: &str,
    confirm_disable_target_name: Option<&str>,
) -> AppResult<()> {
    if guard.enabled {
        return Ok(());
    }
    let confirmed = confirm_disable_target_name
        .map(str::trim)
        .is_some_and(|typed| !typed.is_empty() && typed == target_name.trim());
    if !confirmed {
        return Err(AppError::validation(format!(
            "Desabilitar a proteção anti-lockout exige confirmar digitando o nome exato do alvo (\"{target_name}\")."
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_protected() -> ProtectedAddresses {
        ProtectedAddresses {
            management_cidrs: vec!["192.168.10.0/24".into()],
            requester_ip: Some("203.0.113.5".parse().expect("ip")),
            infrastructure_cidrs: vec!["10.8.0.0/24".into(), "198.51.100.1".into()],
        }
    }

    #[test]
    fn aceita_ip_publico_fora_da_gerencia() {
        let ok = validate_quick_block_safety("198.51.100.42", &sample_protected())
            .expect("ip público livre");
        assert_eq!(ok.cidr, "198.51.100.42/32");
        assert_eq!(ok.family, IpFamily::Ipv4);
    }

    #[test]
    fn recusa_sessao_atual_gerencia_e_vpn_em_ambas_direcoes() {
        let p = sample_protected();
        assert!(validate_quick_block_safety("203.0.113.5", &p).is_err());
        assert!(validate_quick_block_safety("203.0.113.0/24", &p).is_err());
        assert!(validate_quick_block_safety("192.168.10.50", &p).is_err());
        assert!(validate_quick_block_safety("192.168.0.0/16", &p).is_err());
        assert!(validate_quick_block_safety("10.8.0.1", &p).is_err());
        assert!(validate_quick_block_safety("198.51.100.1/32", &p).is_err());
    }

    #[test]
    fn recusa_loopback_multicast_link_local_e_mascara_ampla() {
        let p = ProtectedAddresses::default();
        assert!(validate_quick_block_safety("127.0.0.1", &p).is_err());
        assert!(validate_quick_block_safety("::1", &p).is_err());
        assert!(validate_quick_block_safety("224.0.0.1", &p).is_err());
        assert!(validate_quick_block_safety("169.254.1.1", &p).is_err());
        assert!(validate_quick_block_safety("fe80::1", &p).is_err());
        assert!(validate_quick_block_safety("0.0.0.0/0", &p).is_err());
        assert!(validate_quick_block_safety("45.0.0.0/8", &p).is_err());
        assert!(validate_quick_block_safety("2001:db8::/32", &p).is_err());
        assert!(validate_quick_block_safety("2001:db8:abcd::/48", &p).is_ok());
    }

    #[test]
    fn desligar_management_guard_exige_nome_exato_do_alvo() {
        let disabled = ManagementGuard {
            enabled: false,
            ..ManagementGuard::default()
        };
        assert!(validate_management_guard_change(&disabled, "srv-edge-01", None).is_err());
        assert!(validate_management_guard_change(&disabled, "srv-edge-01", Some("outro")).is_err());
        assert!(
            validate_management_guard_change(&disabled, "srv-edge-01", Some("srv-edge-01")).is_ok()
        );
        assert!(
            validate_management_guard_change(&ManagementGuard::default(), "srv-edge-01", None)
                .is_ok()
        );
    }
}
