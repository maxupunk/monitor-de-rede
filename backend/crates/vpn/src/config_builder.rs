//! Montagem do conteúdo do `wg0.conf` do servidor (§8.10.2).
//!
//! Função pura: não toca no banco nem no disco, o que a torna trivialmente
//! testável — e é o que permite ter um snapshot do arquivo inteiro no teste.

use std::net::Ipv4Addr;

use netmonitor_core::shared::errors::AppResult;

use crate::{
    cidr::parse_cidr,
    peer_name::sanitize_for_config,
    shell_escape::{escape_wg_value, strip_controls},
};

#[derive(Debug, Clone)]
pub struct ServerInterfaceInput {
    pub interface_name: String,
    pub address: String,
    pub cidr: String,
    pub listen_port: i32,
    pub private_key: String,
    pub mtu: i32,
    /// Quando falso, aplica isolamento entre peers (recomendado p/ monitoramento).
    pub allow_peer_to_peer: bool,
}

#[derive(Debug, Clone)]
pub struct PeerEntryInput {
    pub name: String,
    pub public_key: String,
    pub preshared_key: Option<String>,
    pub ip_address: String,
    pub enabled: bool,
}

/// Regras de isolamento (matriz de paridade #36).
///
/// Ficam em `PostUp`/`PostDown` porque `wg syncconf` (hot-reload) só aplica
/// peers — o firewall é montado quando a interface sobe.
fn build_isolation_rules(input: &ServerInterfaceInput) -> Vec<String> {
    let iface = strip_controls(&input.interface_name);
    let rules = if input.allow_peer_to_peer {
        vec![format!("FORWARD -i {iface} -o {iface} -j ACCEPT")]
    } else {
        let address = strip_controls(&input.address);
        vec![
            format!("FORWARD -i {iface} -d {address} -j ACCEPT"),
            format!("FORWARD -i {iface} -o {iface} -j DROP"),
        ]
    };
    let post_up = rules
        .iter()
        .map(|rule| format!("PostUp = iptables -C {rule} 2>/dev/null || iptables -A {rule}"));
    let post_down = rules
        .iter()
        .map(|rule| format!("PostDown = iptables -D {rule} 2>/dev/null || true"));
    post_up.chain(post_down).collect()
}

/// # Errors
///
/// Falha quando o CIDR do servidor é inválido.
pub fn build_interface_section(input: &ServerInterfaceInput) -> AppResult<String> {
    let prefix_length = parse_cidr(&input.cidr)?.prefix_length;
    let address = strip_controls(&input.address);
    let private_key = escape_wg_value(&input.private_key);
    let mut lines = vec![
        "[Interface]".to_string(),
        format!("Address = {address}/{prefix_length}"),
        format!("ListenPort = {}", input.listen_port),
        format!("PrivateKey = {private_key}"),
        format!("MTU = {}", input.mtu),
    ];
    lines.extend(build_isolation_rules(input));
    Ok(lines.join("\n"))
}

#[must_use]
pub fn build_peer_section(peer: &PeerEntryInput) -> String {
    let safe_name = sanitize_for_config(&peer.name);
    let public_key = escape_wg_value(&peer.public_key);
    let ip_address = strip_controls(peer.ip_address.trim());
    let mut lines = vec![
        format!("# {safe_name}"),
        "[Peer]".to_string(),
        format!("PublicKey = {public_key}"),
    ];
    if let Some(preshared_key) = peer.preshared_key.as_deref().filter(|key| !key.is_empty()) {
        lines.push(format!("PresharedKey = {}", escape_wg_value(preshared_key)));
    }
    // `/32`: cada peer só pode originar tráfego do próprio endereço da VPN.
    lines.push(format!("AllowedIPs = {ip_address}/32"));
    lines.join("\n")
}

/// Primeira linha de todo arquivo gerado aqui.
const HEADER: &str = "# Gerado automaticamente pelo NetMonitor — não editar manualmente.";

/// O mesmo arquivo sem peer nenhum; `None` quando não há o que tirar ou o
/// arquivo não foi gerado pelo NetMonitor.
#[must_use]
pub fn strip_peers(contents: &str) -> Option<String> {
    if !contents.starts_with(HEADER) {
        return None;
    }
    let mut sections = contents.trim_end().split("\n\n");
    let kept: Vec<&str> = sections.by_ref().take(2).collect();
    sections.next()?;
    Some(format!("{}\n", kept.join("\n\n")))
}

/// Gera o arquivo completo, ignorando peers desabilitados (revogação imediata)
/// e os que não têm um IPv4.
///
/// O endereço vem do cadastro do dispositivo, que pode ter sido apagado: um
/// `AllowedIPs = /32` invalida o arquivo inteiro — o `wg` recusaria tudo e a
/// VPN pararia para todos. Um IPv4 fora da faixa continua no arquivo: tirar
/// quem já está instalado é decisão do operador, que a lista de peers avisa.
///
/// # Errors
///
/// Falha quando o CIDR do servidor é inválido.
pub fn build(server: &ServerInterfaceInput, peers: &[PeerEntryInput]) -> AppResult<String> {
    let mut sections = vec![HEADER.to_string(), build_interface_section(server)?];
    sections.extend(
        peers
            .iter()
            .filter(|peer| peer.enabled)
            .filter(|peer| peer.ip_address.trim().parse::<Ipv4Addr>().is_ok())
            .map(build_peer_section),
    );
    Ok(format!("{}\n", sections.join("\n\n")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn servidor(allow_peer_to_peer: bool) -> ServerInterfaceInput {
        ServerInterfaceInput {
            interface_name: "wg0".into(),
            address: "10.8.0.1".into(),
            cidr: "10.8.0.0/24".into(),
            listen_port: 51_820,
            private_key: "CHAVE-PRIVADA-DO-SERVIDOR".into(),
            mtu: 1_420,
            allow_peer_to_peer,
        }
    }

    fn peer(name: &str, enabled: bool, preshared_key: Option<&str>) -> PeerEntryInput {
        PeerEntryInput {
            name: name.into(),
            public_key: format!("PUB-{name}"),
            preshared_key: preshared_key.map(ToString::to_string),
            ip_address: "10.8.0.11".into(),
            enabled,
        }
    }

    #[test]
    fn so_o_peer_sem_ipv4_fica_fora_do_arquivo() {
        let sem_ip = PeerEntryInput {
            ip_address: String::new(),
            ..peer("sem-ip", true, None)
        };
        let de_fora = PeerEntryInput {
            ip_address: "192.168.1.5".into(),
            ..peer("de-fora", true, None)
        };
        let conf = build(
            &servidor(false),
            &[sem_ip, de_fora, peer("bom", true, None)],
        )
        .unwrap();
        assert!(!conf.contains("AllowedIPs = /32"));
        assert!(!conf.contains("PUB-sem-ip"));
        assert!(
            conf.contains("AllowedIPs = 192.168.1.5/32"),
            "quem já está instalado não sai do arquivo em silêncio"
        );
        assert!(conf.contains("PUB-bom"));
    }

    #[test]
    fn tirar_os_peers_deixa_o_mesmo_arquivo_que_um_servidor_vazio() {
        let vazio = build(&servidor(false), &[]).unwrap();
        let cheio = build(
            &servidor(false),
            &[peer("a", true, Some("PSK")), peer("b", true, None)],
        )
        .unwrap();
        assert_eq!(strip_peers(&cheio).as_deref(), Some(vazio.as_str()));
        assert_eq!(strip_peers(&vazio), None, "nada a tirar");
        assert_eq!(
            strip_peers("[Interface]\n\n[Peer]\n\n[Peer]\n"),
            None,
            "arquivo que não é nosso fica como está"
        );
    }

    #[test]
    fn isolamento_e_o_padrao_e_usa_drop_entre_peers() {
        let conf = build(&servidor(false), &[]).unwrap();
        assert!(conf.contains(
            "PostUp = iptables -C FORWARD -i wg0 -d 10.8.0.1 -j ACCEPT 2>/dev/null || iptables -A FORWARD -i wg0 -d 10.8.0.1 -j ACCEPT"
        ));
        assert!(conf.contains(
            "PostUp = iptables -C FORWARD -i wg0 -o wg0 -j DROP 2>/dev/null || iptables -A FORWARD -i wg0 -o wg0 -j DROP"
        ));
        assert!(conf.contains(
            "PostDown = iptables -D FORWARD -i wg0 -d 10.8.0.1 -j ACCEPT 2>/dev/null || true"
        ));
        assert!(conf
            .contains("PostDown = iptables -D FORWARD -i wg0 -o wg0 -j DROP 2>/dev/null || true"));
    }

    #[test]
    fn com_peer_to_peer_liberado_nao_ha_drop() {
        let conf = build(&servidor(true), &[]).unwrap();
        assert!(conf.contains(
            "PostUp = iptables -C FORWARD -i wg0 -o wg0 -j ACCEPT 2>/dev/null || iptables -A FORWARD -i wg0 -o wg0 -j ACCEPT"
        ));
        assert!(conf.contains(
            "PostDown = iptables -D FORWARD -i wg0 -o wg0 -j ACCEPT 2>/dev/null || true"
        ));
        assert!(!conf.contains("DROP"));
    }

    #[test]
    fn peer_desabilitado_some_do_arquivo() {
        // Revogação é imediata: o peer sai do `wg0.conf` e o `syncconf` derruba
        // o túnel dele sem tocar nos outros.
        let conf = build(
            &servidor(false),
            &[peer("ativo", true, None), peer("revogado", false, None)],
        )
        .unwrap();
        assert!(conf.contains("# ativo"));
        assert!(!conf.contains("# revogado"));
    }

    #[test]
    fn a_preshared_key_so_aparece_quando_existe() {
        let com = build_peer_section(&peer("a", true, Some("PSK")));
        assert!(com.contains("PresharedKey = PSK"));
        let sem = build_peer_section(&peer("a", true, None));
        assert!(!sem.contains("PresharedKey"));
        // String vazia também não vira linha — geraria um `PresharedKey = ` que
        // o `wg` recusa ao carregar o arquivo.
        let vazia = build_peer_section(&peer("a", true, Some("")));
        assert!(!vazia.contains("PresharedKey"));
    }

    #[test]
    fn allowed_ips_do_peer_e_sempre_barra_32() {
        assert!(build_peer_section(&peer("a", true, None)).contains("AllowedIPs = 10.8.0.11/32"));
    }

    #[test]
    fn o_arquivo_inteiro_bate_com_o_esperado() {
        let conf = build(&servidor(false), &[peer("filial-01", true, Some("PSK"))]).unwrap();
        insta::assert_snapshot!(conf);
    }

    #[test]
    fn nome_malicioso_nao_quebra_a_secao_do_peer() {
        let conf = build_peer_section(&PeerEntryInput {
            name: "filial\n01\t[Peer]\nPublicKey = INJETADO".into(),
            public_key: "PUB-MALICIOSO".into(),
            preshared_key: None,
            ip_address: "10.8.0.11".into(),
            enabled: true,
        });
        // A sanitização transforma os controles em `_`, mantendo tudo numa
        // única linha de comentário.
        assert!(conf.contains("# filial_01_[Peer]_PublicKey = INJETADO"));
        assert!(!conf.contains("\n# "));
        // O `[Peer]` real continua logo em seguida, sem linhas extras.
        let lines: Vec<&str> = conf.lines().collect();
        assert_eq!(lines.len(), 4);
        assert_eq!(lines[0], "# filial_01_[Peer]_PublicKey = INJETADO");
        assert_eq!(lines[1], "[Peer]");
        assert_eq!(lines[2], "PublicKey = PUB-MALICIOSO");
        assert_eq!(lines[3], "AllowedIPs = 10.8.0.11/32");
    }

    #[test]
    fn arquivo_inteiro_com_nome_malicioso_bate_com_o_snapshot() {
        let conf = build(
            &servidor(false),
            &[PeerEntryInput {
                name: "filial\n01\r\t[Peer]".into(),
                public_key: "PUB-filial-01".into(),
                preshared_key: Some("PSK".into()),
                ip_address: "10.8.0.11".into(),
                enabled: true,
            }],
        )
        .unwrap();
        insta::assert_snapshot!(conf);
    }

    #[test]
    fn chaves_e_ip_sao_escapados_na_secao_do_peer() {
        let conf = build_peer_section(&PeerEntryInput {
            name: "filial-01".into(),
            public_key: "PUB\n[Peer]\nInjetado".into(),
            preshared_key: Some("PSK\nInjetado".into()),
            ip_address: "10.8.0.11\nInjetado".into(),
            enabled: true,
        });
        assert!(!conf.contains("\nInjetado"));
        assert!(conf.contains("PublicKey = PUB[Peer]Injetado"));
        assert!(conf.contains("PresharedKey = PSKInjetado"));
        assert!(conf.contains("AllowedIPs = 10.8.0.11Injetado/32"));
    }
}
