//! Teste de pré-voo: descobre o endereço público e diagnostica se roteadores
//! remotos conseguirão iniciar o túnel (§8.10.4).
//!
//! O CGNAT é a única condição realmente impeditiva — e ele é detectável pela
//! faixa 100.64.0.0/10 (RFC 6598).

use std::{net::Ipv4Addr, time::Duration};

use serde::Serialize;
use ts_rs::TS;

/// Teto para a resolução DNS do endpoint configurado.
const DNS_TIMEOUT: Duration = Duration::from_secs(5);

/// Faixa reservada ao CGNAT (RFC 6598).
const CGNAT_RANGE: (Ipv4Addr, Ipv4Addr) = (
    Ipv4Addr::new(100, 64, 0, 0),
    Ipv4Addr::new(100, 127, 255, 255),
);

const PRIVATE_RANGES: [(Ipv4Addr, Ipv4Addr); 5] = [
    (Ipv4Addr::new(10, 0, 0, 0), Ipv4Addr::new(10, 255, 255, 255)),
    (
        Ipv4Addr::new(172, 16, 0, 0),
        Ipv4Addr::new(172, 31, 255, 255),
    ),
    (
        Ipv4Addr::new(192, 168, 0, 0),
        Ipv4Addr::new(192, 168, 255, 255),
    ),
    (
        Ipv4Addr::new(169, 254, 0, 0),
        Ipv4Addr::new(169, 254, 255, 255),
    ),
    (
        Ipv4Addr::new(127, 0, 0, 0),
        Ipv4Addr::new(127, 255, 255, 255),
    ),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum PreflightStatus {
    Reachable,
    PortForwardRequired,
    Cgnat,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "lowercase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum PreflightLevel {
    Success,
    Warning,
    Error,
}

#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct PreflightResult {
    pub status: PreflightStatus,
    pub level: PreflightLevel,
    pub message: String,
    pub recommendation: String,
    pub public_ip: Option<String>,
    pub resolved_ip: Option<String>,
    pub port: i32,
    pub is_cgnat: bool,
    pub behind_nat: bool,
    /// Falso quando não houve confirmação externa real da porta UDP.
    pub verified: bool,
}

fn in_range(ip: Ipv4Addr, (start, end): (Ipv4Addr, Ipv4Addr)) -> bool {
    let target = u32::from(ip);
    target >= u32::from(start) && target <= u32::from(end)
}

#[must_use]
pub fn is_cgnat_address(ip: Ipv4Addr) -> bool {
    in_range(ip, CGNAT_RANGE)
}

#[must_use]
pub fn is_private_address(ip: Ipv4Addr) -> bool {
    PRIVATE_RANGES.iter().any(|range| in_range(ip, *range))
}

/// A descoberta do IP público é do núcleo (o assistente inicial também a
/// usa); o caminho da área continua valendo.
pub use netmonitor_core::network_tools::public_ip::detect_public_ip;

/// Resolve o host do endpoint para IPv4. Já sendo IP, devolve como está.
async fn resolve_host(host: &str) -> Option<Ipv4Addr> {
    if host.trim().is_empty() {
        return None;
    }
    if let Ok(ip) = host.parse::<Ipv4Addr>() {
        return Some(ip);
    }
    // `lookup_host` exige porta; a 0 serve porque só interessa o endereço.
    let target = format!("{}:0", host.trim());
    let resolved = tokio::net::lookup_host(target).await.ok()?;
    resolved.into_iter().find_map(|address| match address.ip() {
        std::net::IpAddr::V4(ip) => Some(ip),
        std::net::IpAddr::V6(_) => None,
    })
}

/// Diagnostica a acessibilidade externa do endpoint configurado.
///
/// **Observação honesta:** sem um verificador externo, o sistema não consegue
/// *provar* que a porta UDP está aberta de fora. O que ele faz é identificar as
/// condições que impedem a conexão (CGNAT) e as que exigem ação do usuário
/// (servidor atrás de NAT sem port-forward). Por isso `verified` é `false` em
/// quase todos os caminhos — inventar um `true` ali seria mentir para quem
/// depende do diagnóstico.
pub async fn run(endpoint_host: Option<&str>, port: i32) -> PreflightResult {
    let host_to_resolve = endpoint_host.filter(|host| !host.trim().is_empty());
    let (public_ip, resolved_host, locals) = tokio::join!(
        detect_public_ip(),
        async {
            match host_to_resolve {
                Some(host) => tokio::time::timeout(DNS_TIMEOUT, resolve_host(host))
                    .await
                    .ok()
                    .flatten(),
                None => None,
            }
        },
        local_addresses(),
    );
    diagnose(host_to_resolve, resolved_host, public_ip, &locals, port)
}

/// O diagnóstico a partir do que já foi observado — sem rede, para cada
/// situação ser testada.
fn diagnose(
    host: Option<&str>,
    resolved_host: Option<Ipv4Addr>,
    public_ip: Option<Ipv4Addr>,
    locals: &[Ipv4Addr],
    port: i32,
) -> PreflightResult {
    let resolved_ip = if host.is_some() {
        resolved_host
    } else {
        public_ip
    };

    let base =
        |status, level, message: String, recommendation: String, is_cgnat, behind_nat, verified| {
            PreflightResult {
                status,
                level,
                message,
                recommendation,
                public_ip: public_ip.map(|ip| ip.to_string()),
                resolved_ip: resolved_ip.map(|ip| ip.to_string()),
                port,
                is_cgnat,
                behind_nat,
                verified,
            }
        };

    if let (Some(host), None) = (host, resolved_ip) {
        return base(
            PreflightStatus::Unknown,
            PreflightLevel::Error,
            format!("O endereço {host} não resolve para um IPv4 a partir desta central."),
            "Confira se o nome está certo e se o registro DNS (tipo A) ou o DDNS está ativo."
                .to_string(),
            false,
            false,
            false,
        );
    }

    let Some(candidate) = resolved_ip else {
        return base(
            PreflightStatus::Unknown,
            PreflightLevel::Warning,
            "Não foi possível determinar o endereço público do servidor.".to_string(),
            "Verifique a conectividade de saída do servidor ou informe o endereço público (ou DDNS) manualmente."
                .to_string(),
            false,
            false,
            false,
        );
    };

    if is_cgnat_address(candidate) {
        return base(
            PreflightStatus::Cgnat,
            PreflightLevel::Error,
            format!("CGNAT detectado (IP {candidate}). Seu provedor não permite conexões de entrada."),
            "Solicite um IP público ao provedor ou hospede um relay WireGuard em uma VPS de baixo custo."
                .to_string(),
            true,
            true,
            // Este é o único `true`: a faixa 100.64/10 é prova por si só.
            true,
        );
    }

    if is_private_address(candidate) {
        return base(
            PreflightStatus::Unknown,
            PreflightLevel::Warning,
            format!(
                "{candidate} é um endereço de rede interna. Quem está fora desta rede não conecta."
            ),
            "Para dispositivos em outros locais, informe o IP público ou o domínio desta central."
                .to_string(),
            false,
            true,
            false,
        );
    }

    if let Some(public_ip) = public_ip.filter(|ip| *ip != candidate && !locals.contains(&candidate))
    {
        return base(
            PreflightStatus::Unknown,
            PreflightLevel::Warning,
            format!(
                "O endereço configurado aponta para {candidate}, mas este servidor sai para a internet por {public_ip}."
            ),
            format!(
                "Atualize o DNS ou o DDNS. Se o domínio passa por um proxy (ex.: Cloudflare), use um nome sem proxy: o WireGuard é UDP. Se {candidate} é outro link desta rede, redirecione nele a porta UDP {port}."
            ),
            false,
            true,
            false,
        );
    }

    if locals.contains(&candidate) {
        return base(
            PreflightStatus::Reachable,
            PreflightLevel::Success,
            format!("Porta UDP {port} publicada em {candidate}. Roteadores podem conectar."),
            "Nenhuma ação necessária. Gere os scripts dos equipamentos.".to_string(),
            false,
            false,
            false,
        );
    }

    let private_locals: Vec<String> = locals
        .iter()
        .filter(|ip| is_private_address(**ip))
        .map(ToString::to_string)
        .collect();
    let listed = if private_locals.is_empty() {
        "não identificados".to_string()
    } else {
        private_locals.join(", ")
    };

    base(
        PreflightStatus::PortForwardRequired,
        PreflightLevel::Warning,
        format!(
            "O servidor está atrás de NAT (endereço público {candidate}, endereços locais {listed})."
        ),
        format!("Configure no seu roteador o redirecionamento da porta UDP {port} para este servidor."),
        false,
        true,
        false,
    )
}

/// Endereços IPv4 atribuídos às interfaces locais.
///
/// A `std` não enumera interfaces, e trazer uma crate só para isso não se paga:
/// o que interessa é saber se o IP público **é** um endereço desta máquina, e
/// um `UDP connect` para fora revela o endereço de saída sem enviar pacote
/// algum. Cobre o caso real (servidor com IP público direto) sem dependência.
async fn local_addresses() -> Vec<Ipv4Addr> {
    let Ok(socket) = tokio::net::UdpSocket::bind("0.0.0.0:0").await else {
        return Vec::new();
    };
    // 203.0.113.1 é TEST-NET-3 (RFC 5737): nunca roteável, e `connect` em UDP
    // só escolhe a rota de saída — não há tráfego.
    if socket.connect("203.0.113.1:9").await.is_err() {
        return Vec::new();
    }
    match socket.local_addr() {
        Ok(std::net::SocketAddr::V4(address)) => vec![*address.ip()],
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(text: &str) -> Ipv4Addr {
        text.parse().expect("IPv4 do teste")
    }

    #[test]
    fn reconhece_a_faixa_de_cgnat() {
        assert!(is_cgnat_address(ip("100.64.0.1")));
        assert!(is_cgnat_address(ip("100.127.255.255")));
        // Limites: 100.63 e 100.128 estão fora.
        assert!(!is_cgnat_address(ip("100.63.255.255")));
        assert!(!is_cgnat_address(ip("100.128.0.0")));
        assert!(!is_cgnat_address(ip("203.0.113.1")));
    }

    #[test]
    fn reconhece_as_faixas_privadas() {
        for privado in [
            "10.0.0.1",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.1",
            "127.0.0.1",
        ] {
            assert!(is_private_address(ip(privado)), "{privado}");
        }
        for publico in ["172.32.0.1", "8.8.8.8", "203.0.113.1"] {
            assert!(!is_private_address(ip(publico)), "{publico}");
        }
        // CGNAT não é faixa privada: é justamente o que confunde o diagnóstico.
        assert!(!is_private_address(ip("100.64.0.1")));
    }

    fn diagnostico(host: Option<&str>, resolvido: Option<&str>) -> PreflightResult {
        diagnose(
            host,
            resolvido.map(ip),
            Some(ip("203.0.113.7")),
            &[ip("172.18.0.2")],
            51_820,
        )
    }

    #[test]
    fn nome_que_nao_resolve_nao_vira_diagnostico_do_ip_publico() {
        let result = diagnostico(Some("vpn.errado.com.br"), None);
        assert_eq!(result.level, PreflightLevel::Error);
        assert!(result.message.contains("vpn.errado.com.br"));
        assert!(result.message.contains("não resolve"));
    }

    #[test]
    fn dns_apontando_para_outro_ip_e_endereco_interno_sao_avisados() {
        let outro = diagnostico(Some("vpn.exemplo.com.br"), Some("198.51.100.9"));
        assert_eq!(outro.level, PreflightLevel::Warning);
        assert!(outro.message.contains("198.51.100.9") && outro.message.contains("203.0.113.7"));

        let interno = diagnostico(Some("192.168.0.10"), Some("192.168.0.10"));
        assert!(interno.message.contains("rede interna"));
    }

    #[test]
    fn endereco_certo_continua_pedindo_o_redirecionamento_ou_ok() {
        let nat = diagnostico(Some("vpn.exemplo.com.br"), Some("203.0.113.7"));
        assert_eq!(nat.status, PreflightStatus::PortForwardRequired);
        assert_eq!(
            diagnostico(None, None).status,
            PreflightStatus::PortForwardRequired,
            "sem endereço configurado vale o IP público detectado"
        );
        let direto = diagnose(
            None,
            None,
            Some(ip("203.0.113.7")),
            &[ip("203.0.113.7")],
            51_820,
        );
        assert_eq!(direto.status, PreflightStatus::Reachable);
        let cgnat = diagnostico(Some("100.70.0.1"), Some("100.70.0.1"));
        assert!(cgnat.is_cgnat && cgnat.verified);
    }

    #[tokio::test]
    async fn host_que_ja_e_ip_nao_passa_pelo_dns() {
        assert_eq!(resolve_host("203.0.113.7").await, Some(ip("203.0.113.7")));
        assert_eq!(resolve_host("").await, None);
        assert_eq!(resolve_host("   ").await, None);
    }

    #[tokio::test]
    async fn localhost_resolve_para_ipv4() {
        assert_eq!(resolve_host("localhost").await, Some(ip("127.0.0.1")));
    }

    #[test]
    fn o_status_serializa_no_vocabulario_do_frontend() {
        assert_eq!(
            serde_json::to_value(PreflightStatus::PortForwardRequired).unwrap(),
            serde_json::json!("port_forward_required")
        );
        assert_eq!(
            serde_json::to_value(PreflightLevel::Error).unwrap(),
            serde_json::json!("error")
        );
    }
}
