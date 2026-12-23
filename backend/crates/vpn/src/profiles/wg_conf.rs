//! Gerador do `.conf` padrão do WireGuard (§8.10.5).
//!
//! Consumido pelos clientes oficiais (Linux, Windows, Android e iOS). O mesmo
//! formato serve ao QR Code.

use super::{
    contract::{
        artifact_summary, ascii_safe, ArtifactAgentInstall, ArtifactDelivery, ArtifactVariant,
        GeneratedArtifact, PeerConfigContext, VpnProfileGenerator, PERSISTENT_KEEPALIVE_SECONDS,
        WG_TUNNEL_NAME,
    },
    variants::{linux_bash_variant, windows_winget_variant},
};
use crate::shell_escape::{escape_wg_value, strip_controls};

/// Constrói os scripts de terminal a partir do `.conf` já renderizado.
type VariantBuilder = fn(&PeerConfigContext, &str) -> ArtifactVariant;

/// Regras de firewall no dialeto do sistema do cliente.
type FirewallHints = fn(&PeerConfigContext) -> String;

pub struct WgConfProfileGenerator {
    profile: &'static str,
    label: &'static str,
    icon: &'static str,
    delivery: ArtifactDelivery,
    instructions: Vec<String>,
    supports_qr_code: bool,
    variant_builders: Vec<VariantBuilder>,
    firewall_hints: FirewallHints,
}

impl VpnProfileGenerator for WgConfProfileGenerator {
    fn profile(&self) -> &'static str {
        self.profile
    }
    fn label(&self) -> &'static str {
        self.label
    }
    fn icon(&self) -> &'static str {
        self.icon
    }
    fn supports_qr_code(&self) -> bool {
        self.supports_qr_code
    }

    fn firewall_hints(&self, context: &PeerConfigContext) -> String {
        (self.firewall_hints)(context)
    }

    fn generate(&self, context: &PeerConfigContext) -> GeneratedArtifact {
        let client_private_key = escape_wg_value(&context.client_private_key);
        let peer_ip_address = escape_wg_value(&context.peer_ip_address);
        let server_public_key = escape_wg_value(&context.server_public_key);
        let endpoint_host = escape_wg_value(&context.endpoint_host);
        let vpn_cidr = escape_wg_value(&context.vpn_cidr);
        let mut lines = vec![
            "[Interface]".to_string(),
            format!("PrivateKey = {client_private_key}"),
            format!("Address = {peer_ip_address}/{}", context.prefix_length()),
            format!("MTU = {}", context.mtu),
        ];
        if let Some(dns) = context.dns_servers.as_deref().filter(|v| !v.is_empty()) {
            let safe_dns = escape_wg_value(dns);
            if !safe_dns.is_empty() {
                lines.push(format!("DNS = {safe_dns}"));
            }
        }
        lines.extend([
            String::new(),
            "[Peer]".to_string(),
            format!("PublicKey = {server_public_key}"),
        ]);
        if let Some(preshared_key) = context.preshared_key.as_deref() {
            lines.push(format!("PresharedKey = {}", escape_wg_value(preshared_key)));
        }
        lines.extend([
            // Somente a faixa da VPN: com `0.0.0.0/0` a internet do cliente
            // cairia dentro do túnel.
            format!("AllowedIPs = {vpn_cidr}"),
            format!("Endpoint = {endpoint_host}:{}", context.endpoint_port),
            format!("PersistentKeepalive = {PERSISTENT_KEEPALIVE_SECONDS}"),
        ]);

        let content = format!("{}\n", lines.join("\n"));
        let variants = self
            .variant_builders
            .iter()
            .map(|build| build(context, &content))
            .collect();
        let agent_install = (self.profile == "linux")
            .then_some(context.agent.as_ref())
            .flatten()
            .map(|agent| ArtifactAgentInstall {
                enroll_code: agent.enroll_code.clone(),
                policy: agent.policy.clone(),
            });

        GeneratedArtifact {
            profile: self.profile.to_string(),
            label: self.label.to_string(),
            delivery: self.delivery,
            file_name: format!("{}.conf", tunnel_file_stem(&context.peer_name)),
            language: "ini".to_string(),
            content,
            instructions: self.instructions.clone(),
            supports_qr_code: self.supports_qr_code,
            summary: artifact_summary(context),
            variants,
            agent_install,
        }
    }
}

/// Teto do nome de um túnel no Android e no Linux (o Windows aceita 32).
const TUNNEL_NAME_LIMIT: usize = 15;

/// Nome do arquivo `.conf` sem a extensão.
///
/// Os aplicativos do WireGuard usam o nome do arquivo como nome do túnel e
/// recusam a importação quando ele tem espaço, acento ou passa do limite: o
/// nome do dispositivo não pode ir como o operador o escreveu.
fn tunnel_file_stem(peer_name: &str) -> String {
    let slug = ascii_safe(peer_name)
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    if slug.is_empty() {
        return WG_TUNNEL_NAME.to_string();
    }
    let stem: String = format!("nm-{slug}")
        .chars()
        .take(TUNNEL_NAME_LIMIT)
        .collect();
    stem.trim_end_matches('-').to_string()
}

/// O túnel do cliente Linux chama-se [`WG_TUNNEL_NAME`], não `wg0`: uma regra
/// com o nome do servidor nunca casaria. Entram no topo da chain, porque no fim
/// ficariam depois do bloqueio que se quer contornar.
fn linux_firewall_hints(_context: &PeerConfigContext) -> String {
    let allow = |rule: &str| {
        format!(
            "iptables -C INPUT -i {WG_TUNNEL_NAME} {rule} -j ACCEPT 2>/dev/null || iptables -I INPUT -i {WG_TUNNEL_NAME} {rule} -j ACCEPT"
        )
    };
    [
        "# Libera ICMP e SNMP vindos do NetMonitor pela interface WireGuard (execute como root)"
            .to_string(),
        allow("-p icmp"),
        allow("-p udp --dport 161"),
        "# Vale até o próximo reinício: grave a regra no firewall da distribuição (ufw, firewalld ou nftables)."
            .to_string(),
    ]
    .join("\n")
}

fn windows_firewall_hints(context: &PeerConfigContext) -> String {
    let server = strip_controls(&context.server_vpn_address).replace('\'', "''");
    let rule = |name: &str, filter: &str| {
        [
            format!("Remove-NetFirewallRule -DisplayName '{name}' -ErrorAction SilentlyContinue"),
            format!(
                "New-NetFirewallRule -DisplayName '{name}' -Direction Inbound {filter} -RemoteAddress '{server}' -Action Allow"
            ),
        ]
    };
    let mut lines = vec![
        "# Libera ICMP e SNMP vindos do NetMonitor (PowerShell como administrador)".to_string(),
    ];
    lines.extend(rule("NetMonitor ICMP", "-Protocol ICMPv4 -IcmpType 8"));
    lines.extend(rule("NetMonitor SNMP", "-Protocol UDP -LocalPort 161"));
    lines.join("\n")
}

fn mobile_firewall_hints(_context: &PeerConfigContext) -> String {
    [
        "# O celular não tem regra de firewall para aplicar. Confira no aparelho:",
        "# 1. o túnel está ativo no aplicativo WireGuard;",
        "# 2. a economia de bateria está desligada para o WireGuard;",
        "# 3. nenhum antivírus ou aplicativo de firewall bloqueia o ping.",
    ]
    .join("\n")
}

#[must_use]
pub fn linux_generator() -> WgConfProfileGenerator {
    WgConfProfileGenerator {
        profile: "linux",
        label: "Linux",
        icon: "mdi-linux",
        delivery: ArtifactDelivery::Download,
        instructions: vec![
            format!("Salve o arquivo como /etc/wireguard/{WG_TUNNEL_NAME}.conf (chmod 600)."),
            format!("Suba o túnel com: sudo wg-quick up {WG_TUNNEL_NAME}."),
            format!(
                "Habilite na inicialização com: sudo systemctl enable wg-quick@{WG_TUNNEL_NAME}."
            ),
        ],
        supports_qr_code: false,
        variant_builders: vec![linux_bash_variant],
        firewall_hints: linux_firewall_hints,
    }
}

#[must_use]
pub fn windows_generator() -> WgConfProfileGenerator {
    WgConfProfileGenerator {
        profile: "windows",
        label: "Windows",
        icon: "mdi-microsoft-windows",
        delivery: ArtifactDelivery::Download,
        instructions: vec![
            "Instale o aplicativo oficial WireGuard para Windows.".to_string(),
            "Clique em \"Adicionar túnel\" e selecione o arquivo baixado.".to_string(),
            "Clique em \"Ativar\" para conectar.".to_string(),
        ],
        supports_qr_code: false,
        variant_builders: vec![windows_winget_variant],
        firewall_hints: windows_firewall_hints,
    }
}

#[must_use]
pub fn mobile_generator() -> WgConfProfileGenerator {
    WgConfProfileGenerator {
        profile: "mobile",
        label: "Celular (Android / iOS)",
        icon: "mdi-cellphone",
        delivery: ArtifactDelivery::Qrcode,
        instructions: vec![
            "Instale o aplicativo WireGuard na loja do seu celular.".to_string(),
            "Toque em \"+\" e escolha \"Ler a partir do código QR\".".to_string(),
            "Aponte a câmera para o código exibido nesta tela.".to_string(),
        ],
        supports_qr_code: true,
        variant_builders: Vec::new(),
        firewall_hints: mobile_firewall_hints,
    }
}

#[cfg(test)]
mod tests {
    use super::super::contract::tests::contexto;
    use super::*;

    #[test]
    fn o_conf_bate_com_o_esperado() {
        insta::assert_snapshot!(linux_generator().generate(&contexto()).content);
    }

    #[test]
    fn allowed_ips_nunca_captura_a_internet_do_cliente() {
        let content = linux_generator().generate(&contexto()).content;
        assert!(content.contains("AllowedIPs = 10.8.0.0/24"));
        assert!(!content.contains("0.0.0.0/0"));
    }

    #[test]
    fn dns_e_psk_so_aparecem_quando_configurados() {
        let mut context = contexto();
        context.preshared_key = None;
        let sem = linux_generator().generate(&context).content;
        assert!(!sem.contains("DNS ="));
        assert!(!sem.contains("PresharedKey"));

        context.dns_servers = Some("10.8.0.1".into());
        context.preshared_key = Some("PSK".into());
        let com = linux_generator().generate(&context).content;
        assert!(com.contains("DNS = 10.8.0.1"));
        assert!(com.contains("PresharedKey = PSK"));
    }

    #[test]
    fn o_arquivo_baixado_tem_nome_que_o_app_wireguard_importa() {
        for nome in [
            "Roteador São João",
            "filial-01",
            "../etc/passwd",
            "um nome de dispositivo bem comprido",
            "— —",
        ] {
            let stem = tunnel_file_stem(nome);
            assert!((1..=15).contains(&stem.len()), "{nome:?} -> {stem}");
            assert!(
                stem.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'),
                "{nome:?} -> {stem}"
            );
        }
        assert_eq!(tunnel_file_stem("filial-01"), "nm-filial-01");
        assert_eq!(tunnel_file_stem("— —"), "netmonitor");
    }

    #[test]
    fn as_dicas_de_firewall_falam_o_dialeto_de_cada_sistema() {
        let context = contexto();
        let linux = linux_generator().firewall_hints(&context);
        assert!(linux.contains("-I INPUT -i netmonitor -p icmp"));
        assert!(
            !linux.contains("wg0"),
            "a interface do cliente não é a do servidor"
        );

        let windows = windows_generator().firewall_hints(&context);
        assert!(windows.contains("New-NetFirewallRule"));
        assert!(windows.contains("-RemoteAddress '10.8.0.1'"));

        for perfil in [windows_generator(), mobile_generator()] {
            assert!(!perfil.firewall_hints(&context).contains("iptables"));
        }
    }

    #[test]
    fn so_o_perfil_movel_entrega_qr_code() {
        assert!(!linux_generator().supports_qr_code());
        assert!(!windows_generator().supports_qr_code());
        assert!(mobile_generator().supports_qr_code());
        assert_eq!(
            mobile_generator().generate(&contexto()).delivery,
            ArtifactDelivery::Qrcode
        );
    }

    #[test]
    fn cada_perfil_traz_a_variante_do_seu_sistema() {
        assert_eq!(
            linux_generator().generate(&contexto()).variants[0].id,
            "bash"
        );
        assert_eq!(
            windows_generator().generate(&contexto()).variants[0].id,
            "winget"
        );
        // O celular instala pelo QR Code: script de terminal não faz sentido.
        assert!(mobile_generator().generate(&contexto()).variants.is_empty());
    }

    #[test]
    fn os_tres_perfis_compartilham_o_mesmo_conf() {
        let context = contexto();
        let linux = linux_generator().generate(&context).content;
        assert_eq!(linux, windows_generator().generate(&context).content);
        assert_eq!(linux, mobile_generator().generate(&context).content);
    }

    #[test]
    fn conf_com_strings_maliciosas_bate_com_o_snapshot() {
        let mut context = contexto();
        context.client_private_key = "CHAVE\n[Peer]\nInjetado".into();
        context.server_public_key = "PUB\nInjetado".into();
        context.preshared_key = Some("PSK\nInjetado".into());
        context.endpoint_host = "vpn.exemplo.com\nInjetado".into();
        context.vpn_cidr = "10.8.0.0/24\nInjetado".into();
        context.peer_name = "filial\n../etc".into();
        insta::assert_snapshot!(linux_generator().generate(&context).content);
    }
}
