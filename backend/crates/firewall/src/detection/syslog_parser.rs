//! Parsers puros de syslog para autenticação (força bruta + comprometimento)
//! e alterações de configuração (correlação de drift) nos 3 alvos:
//! Debian (OpenSSH/PostgreSQL), OpenWrt (Dropbear/uci) e MikroTik RouterOS
//! (WinBox/SSH/API/Web/FTP/Telnet + `system,info` firewall changes).
//!
//! Usa `OnceLock<Regex>` (estático imutável permitido pelo ADR 028).

use std::{net::IpAddr, sync::OnceLock};

use regex::Regex;

/// Evento de autenticação extraído de uma linha de syslog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthLogEvent {
    pub success: bool,
    pub src_ip: IpAddr,
    pub username: Option<String>,
    /// Serviço atacado: `"ssh"`, `"winbox"`, `"api"`, `"api-ssl"`, `"web"`, `"ftp"`, `"telnet"`, `"postgres"`.
    pub service: String,
    pub default_port: u16,
}

/// Evento de alteração de configuração extraído de uma linha de syslog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigChangeLogEvent {
    pub user: Option<String>,
    pub summary: String,
}

/// Extrai falha ou sucesso de autenticação de uma mensagem de syslog.
///
/// Fast-path barato (~20 ns) descarta linhas sem palavras-chave de autenticação
/// antes de acionar qualquer regex.
#[must_use]
pub fn parse_auth_log(message: &str, topics: Option<&str>) -> Option<AuthLogEvent> {
    let lower = message.to_ascii_lowercase();
    let looks_like_auth = lower.contains("failed")
        || lower.contains("invalid user")
        || lower.contains("bad password")
        || lower.contains("nonexistent user")
        || lower.contains("login failure")
        || lower.contains("accepted ")
        || lower.contains("password auth succeeded")
        || lower.contains("logged in from");
    if !looks_like_auth {
        return None;
    }

    // 1. MikroTik RouterOS: `login failure for user admin from 1.2.3.4 via winbox`
    static ROUTEROS_FAIL: OnceLock<Regex> = OnceLock::new();
    let re = ROUTEROS_FAIL.get_or_init(|| {
        Regex::new(
            r"(?i)login failure for user (?P<user>\S+) from (?P<ip>[0-9a-fA-F:.]+)(?:\s+via\s+(?P<svc>[a-z0-9_-]+))?",
        )
        .expect("regex routeros fail")
    });
    if let Some(caps) = re.captures(message) {
        if let Some(ip) = caps.name("ip").and_then(|m| parse_ip_token(m.as_str())) {
            let service = caps
                .name("svc")
                .map_or_else(|| "winbox".to_owned(), |m| m.as_str().to_ascii_lowercase());
            let default_port = port_for_service(&service);
            return Some(AuthLogEvent {
                success: false,
                src_ip: ip,
                username: caps.name("user").map(|m| m.as_str().to_owned()),
                service,
                default_port,
            });
        }
    }

    // 2. MikroTik RouterOS sucesso: `user admin logged in from 1.2.3.4 via winbox`
    static ROUTEROS_OK: OnceLock<Regex> = OnceLock::new();
    let re = ROUTEROS_OK.get_or_init(|| {
        Regex::new(
            r"(?i)user (?P<user>\S+) logged in from (?P<ip>[0-9a-fA-F:.]+)(?:\s+via\s+(?P<svc>[a-z0-9_-]+))?",
        )
        .expect("regex routeros ok")
    });
    if let Some(caps) = re.captures(message) {
        if let Some(ip) = caps.name("ip").and_then(|m| parse_ip_token(m.as_str())) {
            let service = caps
                .name("svc")
                .map_or_else(|| "winbox".to_owned(), |m| m.as_str().to_ascii_lowercase());
            let default_port = port_for_service(&service);
            return Some(AuthLogEvent {
                success: true,
                src_ip: ip,
                username: caps.name("user").map(|m| m.as_str().to_owned()),
                service,
                default_port,
            });
        }
    }

    // 3. OpenSSH falha: `Failed password for [invalid user] root from 1.2.3.4 port 54321 ssh2`
    static OPENSSH_FAIL: OnceLock<Regex> = OnceLock::new();
    let re = OPENSSH_FAIL.get_or_init(|| {
        Regex::new(
            r"(?i)(?:Failed (?:password|publickey) for (?:invalid user )?|Invalid user )(?P<user>\S+) from (?P<ip>[0-9a-fA-F:.]+)",
        )
        .expect("regex openssh fail")
    });
    if let Some(caps) = re.captures(message) {
        if let Some(ip) = caps.name("ip").and_then(|m| parse_ip_token(m.as_str())) {
            return Some(AuthLogEvent {
                success: false,
                src_ip: ip,
                username: caps.name("user").map(|m| m.as_str().to_owned()),
                service: "ssh".to_owned(),
                default_port: 22,
            });
        }
    }

    // 4. OpenSSH sucesso: `Accepted password/publickey for admin from 1.2.3.4`
    static OPENSSH_OK: OnceLock<Regex> = OnceLock::new();
    let re = OPENSSH_OK.get_or_init(|| {
        Regex::new(
            r"(?i)Accepted (?:password|publickey|keyboard-interactive/pam) for (?P<user>\S+) from (?P<ip>[0-9a-fA-F:.]+)",
        )
        .expect("regex openssh ok")
    });
    if let Some(caps) = re.captures(message) {
        if let Some(ip) = caps.name("ip").and_then(|m| parse_ip_token(m.as_str())) {
            return Some(AuthLogEvent {
                success: true,
                src_ip: ip,
                username: caps.name("user").map(|m| m.as_str().to_owned()),
                service: "ssh".to_owned(),
                default_port: 22,
            });
        }
    }

    // 5. Dropbear (OpenWrt): `Bad password attempt for 'root' from 1.2.3.4:54321`
    //    ou `Login attempt for nonexistent user from 1.2.3.4:54321`
    static DROPBEAR_FAIL: OnceLock<Regex> = OnceLock::new();
    let re = DROPBEAR_FAIL.get_or_init(|| {
        Regex::new(
            r"(?i)(?:Bad password attempt for '(?P<user>[^']+)'|Login attempt for nonexistent user(?: '[^']+')?) from (?P<ip>\[?[0-9a-fA-F:.]+\]?)(?::\d+)?",
        )
        .expect("regex dropbear fail")
    });
    if let Some(caps) = re.captures(message) {
        if let Some(ip) = caps.name("ip").and_then(|m| parse_ip_token(m.as_str())) {
            return Some(AuthLogEvent {
                success: false,
                src_ip: ip,
                username: caps.name("user").map(|m| m.as_str().to_owned()),
                service: "ssh".to_owned(),
                default_port: 22,
            });
        }
    }

    // 6. Dropbear sucesso: `Password auth succeeded for 'root' from 1.2.3.4:54321`
    static DROPBEAR_OK: OnceLock<Regex> = OnceLock::new();
    let re = DROPBEAR_OK.get_or_init(|| {
        Regex::new(
            r"(?i)(?:Password|Pubkey) auth succeeded for '(?P<user>[^']+)' from (?P<ip>\[?[0-9a-fA-F:.]+\]?)(?::\d+)?",
        )
        .expect("regex dropbear ok")
    });
    if let Some(caps) = re.captures(message) {
        if let Some(ip) = caps.name("ip").and_then(|m| parse_ip_token(m.as_str())) {
            return Some(AuthLogEvent {
                success: true,
                src_ip: ip,
                username: caps.name("user").map(|m| m.as_str().to_owned()),
                service: "ssh".to_owned(),
                default_port: 22,
            });
        }
    }

    // Ignore topics warning unused
    let _ = topics;
    None
}

/// Extrai eventos de alteração manual de firewall/configuração no syslog para
/// enriquecer alertas de `config_drift`.
#[must_use]
pub fn parse_config_change_log(
    message: &str,
    topics: Option<&str>,
) -> Option<ConfigChangeLogEvent> {
    let lower = message.to_ascii_lowercase();
    let is_routeros_fw_change = lower.contains("firewall")
        && (lower.contains("changed by")
            || lower.contains("added by")
            || lower.contains("removed by")
            || lower.contains("moved by"));
    let is_generic_config = lower.contains("config changed")
        || lower.contains("configuration changed")
        || lower.contains("commit complete")
        || (lower.contains("uci") && lower.contains("commit"))
        || (lower.contains("nft") && (lower.contains("flush") || lower.contains("delete")));

    if !is_routeros_fw_change && !is_generic_config {
        let _ = topics;
        return None;
    }

    static BY_USER: OnceLock<Regex> = OnceLock::new();
    let re = BY_USER.get_or_init(|| {
        Regex::new(r"(?i)\bby\s+(?P<user>[a-zA-Z0-9_.-]+)").expect("regex by user")
    });
    let user = re
        .captures(message)
        .and_then(|caps| caps.name("user"))
        .map(|m| m.as_str().to_owned());

    Some(ConfigChangeLogEvent {
        user,
        summary: message.chars().take(240).collect(),
    })
}

fn parse_ip_token(raw: &str) -> Option<IpAddr> {
    let cleaned = raw.trim().trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = cleaned.parse::<IpAddr>() {
        return Some(ip);
    }
    // `1.2.3.4:54321` (IPv4 com porta colada no Dropbear)
    if let Some((host, _)) = cleaned.rsplit_once(':') {
        return host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse()
            .ok();
    }
    None
}

fn port_for_service(service: &str) -> u16 {
    match service {
        "winbox" => 8291,
        "api" => 8728,
        "api-ssl" => 8729,
        "ssh" => 22,
        "telnet" => 23,
        "ftp" => 21,
        "web" | "http" => 80,
        "https" | "rest" => 443,
        _ => 22,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extrai_falha_e_sucesso_routeros_winbox_ssh_api() {
        let fail = parse_auth_log(
            "login failure for user admin from 45.33.32.156 via winbox",
            Some("system,error,critical"),
        )
        .expect("falha routeros");
        assert!(!fail.success);
        assert_eq!(fail.src_ip, "45.33.32.156".parse::<IpAddr>().unwrap());
        assert_eq!(fail.service, "winbox");
        assert_eq!(fail.default_port, 8291);
        assert_eq!(fail.username.as_deref(), Some("admin"));

        let api_fail = parse_auth_log(
            "login failure for user root from 45.33.32.156 via api",
            Some("system,error,critical"),
        )
        .expect("falha api");
        assert_eq!(api_fail.service, "api");
        assert_eq!(api_fail.default_port, 8728);

        let ok = parse_auth_log(
            "user admin logged in from 45.33.32.156 via winbox",
            Some("system,info,account"),
        )
        .expect("sucesso routeros");
        assert!(ok.success);
        assert_eq!(ok.service, "winbox");
    }

    #[test]
    fn extrai_openssh_e_dropbear() {
        let ssh = parse_auth_log(
            "Failed password for invalid user deploy from 45.33.32.10 port 51234 ssh2",
            None,
        )
        .expect("openssh");
        assert!(!ssh.success);
        assert_eq!(ssh.username.as_deref(), Some("deploy"));
        assert_eq!(ssh.default_port, 22);

        let dropbear = parse_auth_log(
            "Bad password attempt for 'root' from 45.33.32.11:44210",
            None,
        )
        .expect("dropbear");
        assert!(!dropbear.success);
        assert_eq!(dropbear.src_ip, "45.33.32.11".parse::<IpAddr>().unwrap());
        assert_eq!(dropbear.username.as_deref(), Some("root"));

        let dropbear_ok = parse_auth_log(
            "Password auth succeeded for 'root' from 45.33.32.11:44210",
            None,
        )
        .expect("dropbear ok");
        assert!(dropbear_ok.success);
    }

    #[test]
    fn extrai_log_de_alteracao_de_config_routeros() {
        let ev = parse_config_change_log(
            "firewall filter rule changed by maxuel",
            Some("system,info"),
        )
        .expect("config change");
        assert_eq!(ev.user.as_deref(), Some("maxuel"));
    }
}
