//! Utilitários puros do driver MikroTik RouterOS.
//!
//! Reaproveita os helpers canônicos do `core` (`netmonitor_core::shared::shell_escape`)
//! e de `crate::driver::hash` sem duplicação (DRY / AGENTS.md §11).

use std::{collections::BTreeMap, net::IpAddr};

use ipnet::IpNet;
use netmonitor_core::shared::{
    crypto::sha256_hex,
    errors::{AppError, AppResult},
    shell_escape::{
        escape_routeros as core_escape_routeros, routeros_failure_message, split_terse_tokens,
    },
};

use crate::{driver::SshExecOutput, model::IpFamily};

pub use crate::driver::hash::{rule_short_id as short_uuid, short_hash8 as short_hash};
pub use netmonitor_core::shared::shell_escape::split_terse_tokens as split_routeros_terse_tokens;

/// Escape seguro para strings interpoladas entre aspas duplas em scripts RouterOS.
///
/// Reaproveita [`netmonitor_core::shared::shell_escape::escape_routeros`] e
/// escapa adicionalmente `$` para impedir interpolação acidental de variáveis.
#[must_use]
pub fn escape_routeros(s: &str) -> String {
    core_escape_routeros(s).replace('$', "\\$")
}

/// Escape multilinha para `source="..."` de `/system/script` e `contents="..."`
/// de `/file` no RouterOS, preservando quebras de linha como `\n` literais
/// (em vez de apagá-las via `strip_controls`, o que fundiria comandos).
#[must_use]
pub fn escape_routeros_multiline(s: &str) -> String {
    s.lines()
        .map(escape_routeros)
        .collect::<Vec<_>>()
        .join("\\n")
}

/// Detecta erro na saída SSH do RouterOS (que quase sempre devolve `exit_code = 0`),
/// delegando ao helper canônico do `core`.
#[must_use]
pub fn detect_routeros_error(output: &SshExecOutput) -> Option<String> {
    routeros_failure_message(&output.stdout, &output.stderr, output.exit_code)
}

/// Extrai `(major, minor)` de uma string de versão do RouterOS (ex.: `"7.15.2 (stable)"` → `(7, 15)`).
#[must_use]
pub fn parse_routeros_version(raw: &str) -> Option<(u32, u32)> {
    let version = raw.split_whitespace().next()?;
    let mut parts = version.split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts
        .next()
        .map(|part| {
            part.chars()
                .take_while(char::is_ascii_digit)
                .collect::<String>()
        })
        .and_then(|digits| digits.parse::<u32>().ok())
        .unwrap_or(0);
    Some((major, minor))
}

/// Entrada estruturada lida de `print terse without-paging`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerseEntry {
    pub flags: String,
    pub fields: BTreeMap<String, String>,
    pub raw_line: String,
}

impl TerseEntry {
    #[must_use]
    pub fn has_flag(&self, ch: char) -> bool {
        self.flags.contains(ch)
    }

    #[must_use]
    pub fn is_dynamic(&self) -> bool {
        self.has_flag('D') || self.is_yes("dynamic")
    }

    #[must_use]
    pub fn is_disabled(&self) -> bool {
        self.has_flag('X') || self.is_yes("disabled")
    }

    #[must_use]
    pub fn is_invalid(&self) -> bool {
        self.has_flag('I') || self.is_yes("invalid")
    }

    #[must_use]
    pub fn get(&self, key: &str) -> Option<&str> {
        self.fields.get(key).map(String::as_str)
    }

    #[must_use]
    pub fn is_yes(&self, key: &str) -> bool {
        self.get(key)
            .is_some_and(|v| v.eq_ignore_ascii_case("yes") || v.eq_ignore_ascii_case("true"))
    }

    #[must_use]
    pub fn comment(&self) -> Option<&str> {
        self.get("comment")
    }

    /// Indica se esta entrada pertence ao escopo gerenciado pelo NetMonitor (`comment` inicia com `"nm:"`).
    #[must_use]
    pub fn is_netmonitor_managed(&self) -> bool {
        self.comment().is_some_and(|c| c.starts_with("nm:"))
    }
}

/// Interpreta uma linha `print terse without-paging` do RouterOS usando [`split_terse_tokens`].
#[must_use]
pub fn parse_terse_entry(line: &str) -> Option<TerseEntry> {
    let trimmed = line.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('#')
        || trimmed.starts_with("Flags:")
        || trimmed.starts_with("Columns:")
    {
        return None;
    }

    let tokens = split_terse_tokens(trimmed);
    if tokens.is_empty() {
        return None;
    }

    let mut flags = String::new();
    let mut fields = BTreeMap::<String, String>::new();
    let mut seen_kv = false;
    let mut last_key: Option<String> = None;

    for (idx, token) in tokens.iter().enumerate() {
        if let Some((key, value)) = token.split_once('=') {
            seen_kv = true;
            let k = key.to_ascii_lowercase();
            fields.insert(k.clone(), value.to_owned());
            last_key = Some(k);
        } else if !seen_kv {
            if idx == 0 && (token.starts_with('*') || token.chars().all(|c| c.is_ascii_digit())) {
                continue;
            }
            if token.chars().all(|c| c.is_ascii_alphabetic()) {
                flags.push_str(token);
            }
        } else if let Some(ref key) = last_key {
            // RouterOS `print terse` real frequentemente emite valores com espaços sem aspas
            // (ex.: `comment=defconf: accept established,related,untracked chain=input`):
            // tokens sem `=` após `seen_kv` continuam o valor do campo anterior.
            if let Some(prev) = fields.get_mut(key) {
                if !prev.is_empty() {
                    prev.push(' ');
                }
                prev.push_str(token);
            }
        }
    }

    if !seen_kv {
        return None;
    }

    Some(TerseEntry {
        flags,
        fields,
        raw_line: trimmed.to_owned(),
    })
}

/// Normaliza um IP/CIDR para o formato exato que o RouterOS armazena em
/// `/ip firewall address-list` e `/ipv6 firewall address-list`:
/// - IPv4 host (`/32`) é armazenado **sem** `/32` (`203.0.113.50`);
/// - IPv6 host é sempre armazenado **com** `/128` (`2001:db8::1/128`);
/// - Sub-redes têm os bits de host truncados para o endereço de rede canônico.
///
/// # Errors
///
/// Retorna `AppError::Validation` para entradas inválidas ou família incompatível.
pub fn normalize_routeros_address_list_entry(
    raw: &str,
    expected_family: IpFamily,
) -> AppResult<(String, IpFamily)> {
    let trimmed = raw.trim();
    let (normalized, detected) = if let Ok(net) = trimmed.parse::<IpNet>() {
        match net {
            IpNet::V4(v4) => {
                let s = if v4.prefix_len() == 32 {
                    v4.addr().to_string()
                } else {
                    v4.trunc().to_string()
                };
                (s, IpFamily::Ipv4)
            }
            IpNet::V6(v6) => (v6.trunc().to_string(), IpFamily::Ipv6),
        }
    } else if let Ok(ip) = trimmed.parse::<IpAddr>() {
        match ip {
            IpAddr::V4(v4) => (v4.to_string(), IpFamily::Ipv4),
            IpAddr::V6(v6) => (format!("{v6}/128"), IpFamily::Ipv6),
        }
    } else {
        return Err(AppError::Validation(format!(
            "endereço/CIDR inválido para address-list RouterOS: {trimmed}"
        )));
    };

    if expected_family != IpFamily::Any && expected_family != detected {
        return Err(AppError::Validation(format!(
            "endereço {normalized} não corresponde à família solicitada ({expected_family:?})"
        )));
    }
    Ok((normalized, detected))
}

/// Sanitiza um identificador para slug seguro em nomes de lista do RouterOS (`[a-z0-9-]`, máx. 24 chars).
#[must_use]
pub fn sanitize_slug(raw: &str) -> String {
    let mut slug = String::with_capacity(raw.len().min(24));
    for ch in raw.chars() {
        if slug.len() >= 24 {
            break;
        }
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
        } else if (ch == '-' || ch == '_' || ch == ' ') && !slug.ends_with('-') && !slug.is_empty()
        {
            slug.push('-');
        }
    }
    let trimmed = slug.trim_matches('-');
    if trimmed.is_empty() {
        let hash = sha256_hex(raw);
        format!("z{}", &hash[..6])
    } else {
        trimmed.to_owned()
    }
}

/// Converte segundos para duração compacta do RouterOS (ex.: `3600` → `"1h"`, `90` → `"1m30s"`).
#[must_use]
pub fn format_routeros_duration(secs: u32) -> String {
    if secs == 0 {
        return "0s".to_owned();
    }
    let days = secs / 86_400;
    let rem = secs % 86_400;
    let hours = rem / 3_600;
    let rem = rem % 3_600;
    let mins = rem / 60;
    let s = rem % 60;

    let mut out = String::new();
    if days > 0 {
        out.push_str(&format!("{days}d"));
    }
    if hours > 0 {
        out.push_str(&format!("{hours}h"));
    }
    if mins > 0 {
        out.push_str(&format!("{mins}m"));
    }
    if s > 0 || out.is_empty() {
        out.push_str(&format!("{s}s"));
    }
    out
}
