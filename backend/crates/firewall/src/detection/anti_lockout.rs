//! Trava anti-lockout para bloqueios rápidos de 1 clique (`QuickBlock`).
//!
//! Validação pura compartilhável com `@orquestracao` (`services/quick_blocks.rs`):
//! recusa com `AppError::Unprocessable` / `Validation` (HTTP 422) qualquer
//! tentativa de bloquear IP/CIDR da gerência, sessão atual do operador
//! (`shared::client_addr`), central, agentes/probes, VPN ou prefixos amplos
//! demais (`< /16` IPv4 ou `< /48` IPv6).

use std::net::IpAddr;

use ipnet::IpNet;
use netmonitor_core::shared::errors::{AppError, AppResult};

use crate::model::ManagementGuard;

/// Contexto de endereços protegidos usados pela trava anti-lockout.
#[derive(Debug, Clone, Default)]
pub struct QuickBlockSafetyContext {
    pub management_guard: Option<ManagementGuard>,
    /// IP da sessão HTTP atual do operador (`shared::client_addr::client_ip`).
    pub operator_ip: Option<IpAddr>,
    /// IPs da central NetMonitor, dos probes/agentes e dos túneis VPN.
    pub protected_ips: Vec<IpAddr>,
    /// Sub-redes protegidas extras (ex.: sub-rede do servidor WireGuard).
    pub protected_cidrs: Vec<IpNet>,
}

/// Valida e normaliza o IP ou CIDR de um `QuickBlock`.
///
/// # Errors
///
/// Retorna `AppError::Validation` (HTTP 422) em formato inválido ou colisão
/// com qualquer endereço de gerência/sessão/infraestrutura.
pub fn validate_quick_block_safety(
    raw_ip_or_cidr: &str,
    ctx: &QuickBlockSafetyContext,
) -> AppResult<IpNet> {
    let trimmed = raw_ip_or_cidr.trim();
    let candidate = trimmed
        .parse::<IpNet>()
        .or_else(|_| trimmed.parse::<IpAddr>().map(IpNet::from))
        .map_err(|_| AppError::validation("Endereço IP ou CIDR inválido para bloqueio rápido."))?
        .trunc();

    // 1. Limite de amplitude da máscara no bloqueio rápido (blocos gigantes exigem editor + commit-confirm).
    match candidate {
        IpNet::V4(v4) if v4.prefix_len() < 16 => {
            return Err(AppError::validation(
                "Bloqueio rápido aceita no máximo /16 em IPv4; para faixas maiores use o editor de regras com prévia e commit-confirm.",
            ));
        }
        IpNet::V6(v6) if v6.prefix_len() < 48 => {
            return Err(AppError::validation(
                "Bloqueio rápido aceita no máximo /48 em IPv6; para faixas maiores use o editor de regras com prévia e commit-confirm.",
            ));
        }
        _ => {}
    }

    // 2. Recusa loopback, multicast, link-local e broadcast/unspecified.
    if is_reserved_non_blockable(&candidate) {
        return Err(AppError::validation(
            "Bloqueio recusado: endereços loopback, link-local, multicast ou não especificados não podem ser bloqueados.",
        ));
    }

    // 3. Sessão atual do operador (`shared::client_addr`).
    if let Some(op_ip) = ctx.operator_ip {
        if candidate.contains(&op_ip) {
            return Err(AppError::validation(
                "Bloqueio recusado pela trava anti-lockout: o endereço pertence à sua sessão atual.",
            ));
        }
    }

    // 4. `ManagementGuard` do alvo.
    if let Some(guard) = &ctx.management_guard {
        for raw_cidr in &guard.preserve_management_cidrs {
            if let Ok(mgmt_net) = raw_cidr
                .trim()
                .parse::<IpNet>()
                .or_else(|_| raw_cidr.trim().parse::<IpAddr>().map(IpNet::from))
            {
                if nets_overlap(candidate, mgmt_net.trunc()) {
                    return Err(AppError::validation(format!(
                        "Bloqueio recusado pela trava anti-lockout: o endereço colide com o CIDR de gerência protegido ({raw_cidr})."
                    )));
                }
            }
        }
    }

    // 5. IPs e sub-redes da central, agentes e túnel VPN.
    for &protected_ip in &ctx.protected_ips {
        if candidate.contains(&protected_ip) {
            return Err(AppError::validation(
                "Bloqueio recusado pela trava anti-lockout: o endereço pertence à central, a um agente ou à VPN.",
            ));
        }
    }
    for &protected_net in &ctx.protected_cidrs {
        if nets_overlap(candidate, protected_net.trunc()) {
            return Err(AppError::validation(format!(
                "Bloqueio recusado pela trava anti-lockout: o endereço colide com a rede protegida ({protected_net})."
            )));
        }
    }

    Ok(candidate)
}

fn nets_overlap(a: IpNet, b: IpNet) -> bool {
    match (a, b) {
        (IpNet::V4(x), IpNet::V4(y)) => x.contains(&y) || y.contains(&x),
        (IpNet::V6(x), IpNet::V6(y)) => x.contains(&y) || y.contains(&x),
        _ => false,
    }
}

fn is_reserved_non_blockable(net: &IpNet) -> bool {
    match net {
        IpNet::V4(v4) => {
            let ip = v4.network();
            ip.is_loopback() || ip.is_link_local() || ip.is_multicast() || ip.is_unspecified()
        }
        IpNet::V6(v6) => {
            let ip = v6.network();
            let seg0 = ip.segments()[0];
            ip.is_loopback()
                || ip.is_multicast()
                || ip.is_unspecified()
                || (seg0 & 0xffc0) == 0xfe80
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn safety_ctx() -> QuickBlockSafetyContext {
        QuickBlockSafetyContext {
            management_guard: Some(ManagementGuard {
                enabled: true,
                preserve_ssh_ports: vec![22],
                preserve_management_cidrs: vec!["10.8.0.0/24".into(), "192.168.10.0/24".into()],
                preserve_agent_egress: true,
                preserve_established: true,
            }),
            operator_ip: Some("203.0.113.5".parse().unwrap()),
            protected_ips: vec!["198.51.100.1".parse().unwrap()],
            protected_cidrs: vec!["10.8.0.0/24".parse().unwrap()],
        }
    }

    #[test]
    fn recusa_operador_gerencia_central_vpn_loopback_e_mascara_ampla() {
        let ctx = safety_ctx();
        assert!(validate_quick_block_safety("203.0.113.5", &ctx).is_err());
        assert!(validate_quick_block_safety("203.0.113.0/24", &ctx).is_err());
        assert!(validate_quick_block_safety("10.8.0.12", &ctx).is_err());
        assert!(validate_quick_block_safety("192.168.10.50", &ctx).is_err());
        assert!(validate_quick_block_safety("198.51.100.1", &ctx).is_err());
        assert!(validate_quick_block_safety("127.0.0.1", &ctx).is_err());
        assert!(validate_quick_block_safety("0.0.0.0/0", &ctx).is_err());
        assert!(validate_quick_block_safety("45.0.0.0/8", &ctx).is_err());
        assert!(validate_quick_block_safety("2001:470::/32", &ctx).is_err());
    }

    #[test]
    fn aceita_ip_e_cidr_atacante_seguros() {
        let ctx = safety_ctx();
        assert_eq!(
            validate_quick_block_safety("45.33.32.156", &ctx)
                .unwrap()
                .to_string(),
            "45.33.32.156/32"
        );
        assert_eq!(
            validate_quick_block_safety("45.33.32.0/24", &ctx)
                .unwrap()
                .to_string(),
            "45.33.32.0/24"
        );
    }
}
