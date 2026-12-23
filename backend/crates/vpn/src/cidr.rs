//! Cálculo IPv4/CIDR do IPAM da VPN (§8.10.1).
//!
//! Reexporta e delega para o módulo unificado [`netmonitor_core::shared::cidr`].

use std::net::Ipv4Addr;

use netmonitor_core::shared::{
    cidr::{self, Ipv4Cidr},
    errors::{AppError, AppResult},
};

pub type CidrRange = Ipv4Cidr;

/// Faz o parsing da faixa CIDR da VPN.
///
/// # Errors
///
/// Falha quando o endereço ou o prefixo não são IPv4/CIDR válidos.
pub fn parse_cidr(cidr: &str) -> AppResult<CidrRange> {
    cidr::parse_vpn_cidr(cidr)
}

/// Como [`parse_cidr`], para a faixa que o operador escolhe: precisa caber o
/// servidor e ao menos um dispositivo, e não engolir metade da internet.
///
/// # Errors
///
/// CIDR malformado ou prefixo fora de `/8`–`/30`.
pub fn parse_server_cidr(cidr: &str) -> AppResult<CidrRange> {
    let range = parse_cidr(cidr)?;
    if !(8..=30).contains(&range.prefix_length) {
        return Err(AppError::validation(
            "A faixa da VPN precisa ter prefixo entre /8 e /30 (ex.: 10.8.0.0/24).",
        ));
    }
    Ok(range)
}

/// Primeiro endereço utilizável da faixa — por convenção, o servidor da VPN.
pub fn first_usable_address(cidr: &str) -> AppResult<Ipv4Addr> {
    cidr::first_usable_address(cidr)
}

/// Verifica pertinência à faixa.
pub fn is_ip_in_cidr(ip: Ipv4Addr, cidr: &str) -> AppResult<bool> {
    cidr::is_ip_in_cidr(ip, cidr)
}

/// Itera os endereços utilizáveis da faixa da VPN (exclui rede e broadcast;
/// `/31` e `/32` não possuem faixa de hosts para peers WireGuard).
pub fn iterate_usable_addresses(cidr: &str) -> AppResult<impl Iterator<Item = Ipv4Addr>> {
    let range = parse_cidr(cidr)?;
    let (start, end) = if range.usable_hosts == 0 {
        (1_u32, 0_u32)
    } else {
        (
            u32::from(range.network_address).saturating_add(1),
            u32::from(range.broadcast_address).saturating_sub(1),
        )
    };
    Ok((start..=end).map(Ipv4Addr::from))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(text: &str) -> Ipv4Addr {
        text.parse().expect("IPv4 do teste")
    }

    #[test]
    fn calcula_a_faixa_padrao_da_vpn() {
        let range = parse_cidr("10.8.0.0/24").unwrap();
        assert_eq!(range.network_address, ip("10.8.0.0"));
        assert_eq!(range.broadcast_address, ip("10.8.0.255"));
        assert_eq!(range.netmask, ip("255.255.255.0"));
        assert_eq!(range.usable_hosts, 254);
        assert_eq!(first_usable_address("10.8.0.0/24").unwrap(), ip("10.8.0.1"));
    }

    #[test]
    fn normaliza_endereco_que_nao_e_o_da_rede() {
        let range = parse_cidr("10.8.0.37/24").unwrap();
        assert_eq!(range.network_address, ip("10.8.0.0"));
    }

    #[test]
    fn prefixos_pequenos_e_extremos() {
        assert_eq!(parse_cidr("10.8.0.0/30").unwrap().usable_hosts, 2);
        assert_eq!(parse_cidr("10.8.0.0/31").unwrap().usable_hosts, 0);
        assert_eq!(parse_cidr("10.8.0.5/32").unwrap().usable_hosts, 0);
        assert_eq!(parse_cidr("0.0.0.0/0").unwrap().usable_hosts, u32::MAX - 1);
    }

    #[test]
    fn cidr_invalido_e_erro_e_nao_panico() {
        for candidato in [
            "",
            "10.8.0.0",
            "10.8.0.0/33",
            "10.8.0.0/abc",
            "999.1.1.1/24",
        ] {
            assert!(parse_cidr(candidato).is_err(), "aceitou {candidato:?}");
        }
    }

    #[test]
    fn a_faixa_do_servidor_precisa_caber_dispositivos() {
        for aceita in ["10.8.0.0/24", "10.0.0.0/8", "10.8.0.0/30"] {
            assert!(parse_server_cidr(aceita).is_ok(), "{aceita}");
        }
        for recusada in ["10.8.0.0/31", "10.8.0.1/32", "0.0.0.0/0", "10.8.0.0"] {
            assert!(parse_server_cidr(recusada).is_err(), "{recusada}");
        }
    }

    #[test]
    fn pertinencia_respeita_os_limites_da_faixa() {
        assert!(is_ip_in_cidr(ip("10.8.0.1"), "10.8.0.0/24").unwrap());
        assert!(is_ip_in_cidr(ip("10.8.0.255"), "10.8.0.0/24").unwrap());
        assert!(!is_ip_in_cidr(ip("10.8.1.1"), "10.8.0.0/24").unwrap());
    }

    #[test]
    fn a_iteracao_exclui_rede_e_broadcast() {
        let enderecos: Vec<_> = iterate_usable_addresses("10.8.0.0/29").unwrap().collect();
        assert_eq!(enderecos.len(), 6);
        assert_eq!(enderecos.first(), Some(&ip("10.8.0.1")));
        assert_eq!(enderecos.last(), Some(&ip("10.8.0.6")));
    }

    #[test]
    fn faixa_sem_hosts_nao_itera() {
        assert_eq!(iterate_usable_addresses("10.8.0.0/31").unwrap().count(), 0);
        assert_eq!(iterate_usable_addresses("10.8.0.5/32").unwrap().count(), 0);
    }
}
