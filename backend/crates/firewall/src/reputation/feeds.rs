//! Catálogo curado de feeds públicos de reputação, parsers puros e validação
//! anti-SSRF para URLs customizadas (ADR 036 / `docs/firewall/deteccao_ameacas.md`).
//!
//! Os 3 feeds públicos básicos (`spamhaus_drop`, `firehol_level1`,
//! `abusech_feodo`) nascem **ligados por padrão** conforme decisão do usuário
//! (#45), com chave global e por feed para desligar. Todos operam em
//! *fail-open* quando não há internet.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use ipnet::IpNet;
use netmonitor_core::shared::{
    client_addr::TrustedProxies,
    errors::{AppError, AppResult},
};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// Limite máximo de bytes baixados por feed (10 MiB).
pub const MAX_FEED_RESPONSE_BYTES: usize = 10 * 1024 * 1024;

/// Teto global de prefixos carregados na memória.
pub const MAX_TOTAL_REPUTATION_ENTRIES: usize = 250_000;

/// Timeout HTTP por feed em segundos.
pub const FEED_FETCH_TIMEOUT_SECS: u64 = 15;

/// Categoria de ameaça do feed de reputação.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum ReputationFeedKind {
    BotnetHijack,
    Attackers,
    C2Botnet,
    Compromised,
    Anonymizer,
    Custom,
}

impl ReputationFeedKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BotnetHijack => "botnet_hijack",
            Self::Attackers => "attackers",
            Self::C2Botnet => "c2_botnet",
            Self::Compromised => "compromised",
            Self::Anonymizer => "anonymizer",
            Self::Custom => "custom",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "botnet_hijack" => Self::BotnetHijack,
            "attackers" => Self::Attackers,
            "c2_botnet" => Self::C2Botnet,
            "compromised" => Self::Compromised,
            "anonymizer" => Self::Anonymizer,
            _ => Self::Custom,
        }
    }

    /// `true` quando o feed representa C2/botnet/hijack de alta gravidade
    /// (eleva conexões outbound para `critical`).
    #[must_use]
    pub const fn is_high_severity_c2(self) -> bool {
        matches!(self, Self::C2Botnet | Self::BotnetHijack)
    }
}

/// Definição estática de um feed curado embutido.
#[derive(Debug, Clone, Copy)]
pub struct BuiltinFeedSpec {
    pub slug: &'static str,
    pub name: &'static str,
    pub url: &'static str,
    pub kind: ReputationFeedKind,
    pub sync_interval_hours: u32,
    pub default_enabled: bool,
    pub description: &'static str,
}

/// Catálogo embutido de feeds públicos gratuitos.
///
/// Os três feeds de baixíssimo falso positivo (`spamhaus_drop`,
/// `firehol_level1`, `abusech_feodo`) vêm ativados por padrão.
pub const BUILTIN_FEEDS: [BuiltinFeedSpec; 5] = [
    BuiltinFeedSpec {
        slug: "spamhaus_drop",
        name: "Spamhaus DROP",
        url: "https://www.spamhaus.org/drop/drop.txt",
        kind: ReputationFeedKind::BotnetHijack,
        sync_interval_hours: 24,
        default_enabled: true,
        description: "Blocos de rede sequestrados/spammers com baixíssimo falso positivo.",
    },
    BuiltinFeedSpec {
        slug: "firehol_level1",
        name: "FireHOL Level 1",
        url: "https://iplists.firehol.org/files/firehol_level1.netset",
        kind: ReputationFeedKind::Attackers,
        sync_interval_hours: 12,
        default_enabled: true,
        description: "Agregação curada de atacantes ativos na internet.",
    },
    BuiltinFeedSpec {
        slug: "abusech_feodo",
        name: "Abuse.ch Feodo Tracker",
        url: "https://feodotracker.abuse.ch/downloads/ipblocklist_recommended.txt",
        kind: ReputationFeedKind::C2Botnet,
        sync_interval_hours: 6,
        default_enabled: true,
        description: "IPs ativos de comando e controle (C2) de botnets.",
    },
    BuiltinFeedSpec {
        slug: "et_compromised",
        name: "Emerging Threats Compromised",
        url: "https://rules.emergingthreats.net/blockrules/compromised-ips.txt",
        kind: ReputationFeedKind::Compromised,
        sync_interval_hours: 24,
        default_enabled: false,
        description: "Hosts conhecidos como comprometidos.",
    },
    BuiltinFeedSpec {
        slug: "tor_exit_nodes",
        name: "Nós de saída Tor",
        url: "https://check.torproject.org/torbulkexitlist",
        kind: ReputationFeedKind::Anonymizer,
        sync_interval_hours: 12,
        default_enabled: false,
        description: "Sinalização contextual de tráfego vindo ou indo para nós de saída Tor.",
    },
];

/// Entrada normalizada extraída de um arquivo de feed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedReputationEntry {
    pub cidr: IpNet,
    pub label: Option<String>,
}

/// Faz o parse tolerante de listas Spamhaus DROP (`cidr ; SBL...`), FireHOL
/// `.netset` (`# comentário`, IP ou CIDR) e listas simples de IPs.
///
/// Descarta linhas vazias, comentários, IPs privados/loopback/multicast e
/// prefixos inválidos ou amplos demais (`< /8` em IPv4 ou `< /16` em IPv6),
/// respeitando `max_entries`.
#[must_use]
pub fn parse_feed_text(raw: &str, max_entries: usize) -> Vec<ParsedReputationEntry> {
    let mut entries = Vec::new();
    for line in raw.lines() {
        if entries.len() >= max_entries {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }

        // Spamhaus DROP usa `1.10.16.0/20 ; SBL256894`
        let (addr_part, label) = if let Some((left, right)) = trimmed.split_once(';') {
            let lbl = right.trim();
            (left.trim(), (!lbl.is_empty()).then(|| lbl.to_owned()))
        } else if let Some((left, right)) = trimmed.split_once('#') {
            let lbl = right.trim();
            (left.trim(), (!lbl.is_empty()).then(|| lbl.to_owned()))
        } else {
            (trimmed, None)
        };

        // Pega o primeiro token (alguns feeds trazem colunas extras separadas por espaço/vírgula).
        let token = addr_part
            .split(|ch: char| ch.is_whitespace() || ch == ',')
            .next()
            .unwrap_or("")
            .trim();
        if token.is_empty() {
            continue;
        }

        let parsed = token
            .parse::<IpNet>()
            .or_else(|_| token.parse::<IpAddr>().map(IpNet::from));
        let Ok(net) = parsed else {
            continue;
        };
        let net = net.trunc();

        if !is_safe_reputation_net(&net) {
            continue;
        }

        entries.push(ParsedReputationEntry { cidr: net, label });
    }
    entries
}

/// Garante que um feed nunca polua o índice com redes privadas, loopback,
/// multicast ou prefixos absurdamente amplos (ex.: `0.0.0.0/0`).
#[must_use]
pub fn is_safe_reputation_net(net: &IpNet) -> bool {
    match net {
        IpNet::V4(v4) => {
            if v4.prefix_len() < 8 {
                return false;
            }
            is_public_ipv4(v4.network()) && is_public_ipv4(v4.broadcast())
        }
        IpNet::V6(v6) => {
            if v6.prefix_len() < 16 {
                return false;
            }
            is_public_ipv6(v6.network())
        }
    }
}

#[must_use]
pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_ipv4(v4),
        IpAddr::V6(v6) => is_public_ipv6(v6),
    }
}

fn is_public_ipv4(ip: Ipv4Addr) -> bool {
    if ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_multicast()
        || ip.is_broadcast()
        || ip.is_unspecified()
        || ip.is_documentation()
    {
        return false;
    }
    let octets = ip.octets();
    // "This network" RFC 1122: 0.0.0.0/8
    if octets[0] == 0 {
        return false;
    }
    // CGNAT 100.64.0.0/10
    if octets[0] == 100 && (octets[1] & 0b1100_0000) == 64 {
        return false;
    }
    // IETF Protocol Assignments 192.0.0.0/24
    if octets[0] == 192 && octets[1] == 0 && octets[2] == 0 {
        return false;
    }
    // Benchmarking RFC 2544: 198.18.0.0/15
    if octets[0] == 198 && (octets[1] & 0b1111_1110) == 18 {
        return false;
    }
    // Reserved 240.0.0.0/4
    if octets[0] >= 240 {
        return false;
    }
    !TrustedProxies::private_networks().contains(IpAddr::V4(ip))
}

fn is_public_ipv6(ip: Ipv6Addr) -> bool {
    if ip.is_loopback() || ip.is_multicast() || ip.is_unspecified() {
        return false;
    }
    // T-02: bloqueia IPv4-mapped (`::ffff:a.b.c.d`) e IPv4-compatible (`::a.b.c.d`)
    // delegando à checagem completa de IPv4 (inclui 169.254.0.0/16, 198.18.0.0/15, 0.0.0.0/8).
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_public_ipv4(v4);
    }
    if ip.segments()[..6] == [0, 0, 0, 0, 0, 0] {
        let [s6, s7] = [ip.segments()[6], ip.segments()[7]];
        let v4 = Ipv4Addr::new((s6 >> 8) as u8, s6 as u8, (s7 >> 8) as u8, s7 as u8);
        return is_public_ipv4(v4);
    }
    let seg0 = ip.segments()[0];
    // ULA fc00::/7, link-local fe80::/10, documentation 2001:db8::/32
    if (seg0 & 0xfe00) == 0xfc00 || (seg0 & 0xffc0) == 0xfe80 {
        return false;
    }
    if seg0 == 0x2001 && ip.segments()[1] == 0x0db8 {
        return false;
    }
    !TrustedProxies::private_networks().contains(IpAddr::V6(ip))
}

/// Valida a URL de um feed de reputação contra SSRF (AGENTS §7).
///
/// Exige HTTPS, recusa credenciais embutidas, `localhost`, `.local`/`.internal`
/// e literais de IPs privados/loopback/metadados.
///
/// # Errors
///
/// Retorna `AppError::Validation` quando a URL viola a política anti-SSRF.
pub fn validate_feed_url(raw_url: &str) -> AppResult<reqwest::Url> {
    let trimmed = raw_url.trim();
    let parsed = reqwest::Url::parse(trimmed)
        .map_err(|_| AppError::validation("URL de feed de reputação inválida."))?;

    if parsed.scheme() != "https" {
        return Err(AppError::validation(
            "Feeds de reputação exigem HTTPS para evitar interceptação.",
        ));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(AppError::validation(
            "URL de feed de reputação não pode conter credenciais embutidas.",
        ));
    }
    let Some(host) = parsed.host_str() else {
        return Err(AppError::validation("URL de feed sem host válido."));
    };
    let lower_host = host.to_ascii_lowercase();
    if lower_host == "localhost"
        || lower_host.ends_with(".localhost")
        || lower_host.ends_with(".local")
        || lower_host.ends_with(".internal")
        || lower_host == "metadata.google.internal"
    {
        return Err(AppError::validation(
            "Host interno não é permitido para feeds de reputação (proteção anti-SSRF).",
        ));
    }
    // Se o host for literal IP (v4 ou [v6]), exige endereço público.
    let unbracketed = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = unbracketed.parse::<IpAddr>() {
        if !is_public_ip(ip) {
            return Err(AppError::validation(
                "Endereço IP privado/loopback/link-local não é permitido (proteção anti-SSRF).",
            ));
        }
    }
    Ok(parsed)
}

/// Valida os IPs resolvidos pelo DNS antes de efetuar a conexão HTTP,
/// impedindo DNS rebinding para redes internas ou metadados de nuvem.
///
/// # Errors
///
/// Retorna `AppError::Validation` se qualquer IP resolvido não for público.
pub fn validate_resolved_ips(ips: &[IpAddr]) -> AppResult<()> {
    if ips.is_empty() {
        return Err(AppError::validation(
            "Host do feed de reputação não resolveu nenhum endereço IP.",
        ));
    }
    if ips.iter().any(|ip| !is_public_ip(*ip)) {
        return Err(AppError::validation(
            "Feed de reputação resolveu para endereço privado/interno (bloqueado por anti-SSRF).",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalogo_embutido_tem_tres_feeds_basicos_ligados_por_padrao() {
        let enabled: Vec<&str> = BUILTIN_FEEDS
            .iter()
            .filter(|f| f.default_enabled)
            .map(|f| f.slug)
            .collect();
        assert_eq!(
            enabled,
            vec!["spamhaus_drop", "firehol_level1", "abusech_feodo"]
        );
        for spec in BUILTIN_FEEDS {
            assert!(
                validate_feed_url(spec.url).is_ok(),
                "URL embutida inválida: {}",
                spec.url
            );
        }
    }

    #[test]
    fn parser_le_spamhaus_firehol_e_ip_puro_descartando_privados_e_lixo() {
        let sample = r#"
; Spamhaus DROP List
# Comentário FireHOL
1.10.16.0/20 ; SBL256894
198.51.100.42 # Feodo C2
10.0.0.0/8 ; privado deve sair
127.0.0.1
169.254.169.254
0.0.0.0/0 ; amplo demais
2001:470:1::/48 ; ipv6 publico
fc00::/7 ; ula deve sair
linha_invalida_xyz
198.51.100.99
"#;
        let parsed = parse_feed_text(sample, 100);
        // 198.51.100.0/24 é documentação RFC 5737, então is_public_ipv4 a rejeita!
        // Vamos testar com IPs públicos reais (ex.: 1.10.16.0/20, 45.33.32.156, 2001:470:1::/48).
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].cidr.to_string(), "1.10.16.0/20");
        assert_eq!(parsed[0].label.as_deref(), Some("SBL256894"));
        assert_eq!(parsed[1].cidr.to_string(), "2001:470:1::/48");
    }

    #[test]
    fn parser_aceita_ips_publicos_avulsos_e_respeita_teto() {
        let sample = "45.33.32.156\n8.8.8.8 # teste\n9.9.9.9\n";
        let parsed = parse_feed_text(sample, 2);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].cidr.to_string(), "45.33.32.156/32");
        assert_eq!(parsed[1].cidr.to_string(), "8.8.8.8/32");
        assert_eq!(parsed[1].label.as_deref(), Some("teste"));
    }

    #[test]
    fn anti_ssrf_recusa_http_localhost_privado_e_metadados() {
        assert!(validate_feed_url("http://example.com/list.txt").is_err());
        assert!(validate_feed_url("https://localhost/list.txt").is_err());
        assert!(validate_feed_url("https://127.0.0.1/list.txt").is_err());
        assert!(validate_feed_url("https://10.0.0.1/list.txt").is_err());
        assert!(validate_feed_url("https://169.254.169.254/latest/meta-data").is_err());
        assert!(validate_feed_url("https://[::1]/list.txt").is_err());
        assert!(validate_feed_url("https://user:pass@example.com/list.txt").is_err());
        assert!(validate_feed_url("https://printer.local/list.txt").is_err());
        assert!(
            validate_feed_url("https://iplists.firehol.org/files/firehol_level1.netset").is_ok()
        );

        assert!(validate_resolved_ips(&["10.0.0.5".parse().unwrap()]).is_err());
        assert!(validate_resolved_ips(&["169.254.169.254".parse().unwrap()]).is_err());
        assert!(validate_resolved_ips(&["198.18.0.1".parse().unwrap()]).is_err());
        assert!(validate_resolved_ips(&["192.0.0.1".parse().unwrap()]).is_err());
        assert!(validate_resolved_ips(&["45.33.32.156".parse().unwrap()]).is_ok());
    }
}
