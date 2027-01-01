//! Utilitários determinísticos de hash, identificadores e prefixos de log
//! compartilhados pelos 3 drivers (`DebianNftables`, `OpenwrtFw4`,
//! `MikrotikRouterOs`) — DRY.

use std::collections::BTreeMap;

use netmonitor_core::shared::crypto::sha256_hex;
use serde::Serialize;
use serde_json::Value;
use uuid::Uuid;

use crate::model::RuleAction;

/// Prefixo fixo de log consumido por `SyslogObserver` (`docs/firewall/monitoramento_trafego.md`).
pub const LOG_PREFIX_NAMESPACE: &str = "NM_FW";

/// Os 8 primeiros caracteres hexadecimais (sem hífens) de um UUID de regra.
#[must_use]
pub fn rule_short_id(id: Uuid) -> String {
    let simple = id.simple().to_string();
    simple[..8].to_string()
}

/// Formata o prefixo padronizado `NM_FW:<rule8>:<verdict> ` (com espaço final).
#[must_use]
pub fn format_log_prefix(rule_id: Uuid, action: &RuleAction) -> String {
    let verdict = match action {
        RuleAction::Accept => "accept",
        RuleAction::Drop => "drop",
        RuleAction::Reject { .. } => "reject",
    };
    format!(
        "{LOG_PREFIX_NAMESPACE}:{}:{verdict} ",
        rule_short_id(rule_id)
    )
}

/// Formata prefixo de log especial para regras de sistema (`qblock00`, `dflt0000`).
#[must_use]
pub fn format_system_log_prefix(tag8: &str, verdict: &str) -> String {
    format!("{LOG_PREFIX_NAMESPACE}:{tag8}:{verdict} ")
}

/// Sanitiza um nome livre para slug seguro em identificadores `nftables`,
/// seções `uci` (`nm_*`) e `/interface/list` do RouterOS (`[a-z0-9_]`, até `max_len`).
///
/// Em caso de entrada vazia ou só símbolos, deriva um fallback estável via hash.
#[must_use]
pub fn sanitize_slug(raw: &str, max_len: usize) -> String {
    let mut out = String::with_capacity(raw.len().min(max_len));
    let mut prev_underscore = false;
    for ch in raw.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() {
            out.push(lower);
            prev_underscore = false;
        } else if !prev_underscore && !out.is_empty() {
            out.push('_');
            prev_underscore = true;
        }
        if out.len() >= max_len {
            break;
        }
    }
    let trimmed = out.trim_end_matches('_');
    if trimmed.is_empty() {
        let digest = sha256_hex(raw);
        let prefix = &digest[..8.min(max_len.saturating_sub(2).max(1))];
        format!("id_{prefix}")
    } else if trimmed.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        let mut prefixed = format!("z_{trimmed}");
        prefixed.truncate(max_len);
        prefixed.trim_end_matches('_').to_string()
    } else {
        trimmed.to_string()
    }
}

/// Remove caracteres de controle e aspas problemáticas para comentários em `nftables`.
#[must_use]
pub fn sanitize_nft_comment(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_control() && *c != '"' && *c != '\\')
        .take(120)
        .collect()
}

/// Valida nome seguro de interface de rede Linux (`eth0`, `ens18`, `br-lan`, `wg0`, `br-*`).
#[must_use]
pub fn is_safe_iface_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':' | '*' | '+'))
}

/// Normaliza recursivamente qualquer `serde_json::Value` ordenando todas as
/// chaves de objetos (`BTreeMap`) para garantir hashing determinístico.
#[must_use]
pub fn normalize_json(value: Value) -> Value {
    match value {
        Value::Object(map) => {
            let sorted: BTreeMap<String, Value> = map
                .into_iter()
                .map(|(k, v)| (k, normalize_json(v)))
                .collect();
            let mut out = serde_json::Map::with_capacity(sorted.len());
            for (k, v) in sorted {
                out.insert(k, v);
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.into_iter().map(normalize_json).collect()),
        other => other,
    }
}

/// Calcula o SHA-256 hexadecimal determinístico sobre qualquer estrutura
/// serializável (ordenando chaves JSON recursivamente).
#[must_use]
pub fn canonical_sha256<T: Serialize>(value: &T) -> String {
    let json = serde_json::to_value(value).unwrap_or(Value::Null);
    let normalized = normalize_json(json);
    let encoded = serde_json::to_string(&normalized).unwrap_or_default();
    sha256_hex(&encoded)
}

/// Hash curto de 8 dígitos hexadecimais sobre uma string (útil para seções `nm_f_<hash8>`).
#[must_use]
pub fn short_hash8(input: &str) -> String {
    sha256_hex(input)[..8].to_string()
}

/// Gera um slug determinístico único dentro de `used` (máx. `max_len` chars).
/// Quando dois IDs distintos sanitizam para o mesmo slug, desambigua com `_<hash4>`
/// (`docs/firewall/drivers.md` §3).
pub fn unique_slug(
    raw_id: &str,
    max_len: usize,
    used: &mut std::collections::BTreeSet<String>,
) -> String {
    let base = sanitize_slug(raw_id, max_len);
    if used.insert(base.clone()) {
        return base;
    }
    let hash4 = &short_hash8(raw_id)[..4];
    let prefix_max = max_len.saturating_sub(5);
    let prefix: String = base.chars().take(prefix_max).collect();
    let candidate = format!("{}_{hash4}", prefix.trim_end_matches('_'));
    if used.insert(candidate.clone()) {
        return candidate;
    }
    let mut seq = 2u32;
    loop {
        let suffix = format!("_{hash4}_{seq}");
        let pmax = max_len.saturating_sub(suffix.len());
        let p: String = base.chars().take(pmax).collect();
        let next = format!("{}{suffix}", p.trim_end_matches('_'));
        if used.insert(next.clone()) {
            return next;
        }
        seq += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefixo_de_log_segue_formato_padronizado() {
        let id = Uuid::parse_str("a1b2c3d4-0000-4000-8000-000000000001").expect("uuid");
        assert_eq!(rule_short_id(id), "a1b2c3d4");
        assert_eq!(
            format_log_prefix(id, &RuleAction::Drop),
            "NM_FW:a1b2c3d4:drop "
        );
        assert_eq!(
            format_log_prefix(id, &RuleAction::Accept),
            "NM_FW:a1b2c3d4:accept "
        );
        assert_eq!(
            format_log_prefix(id, &RuleAction::Reject { with: None }),
            "NM_FW:a1b2c3d4:reject "
        );
    }

    #[test]
    fn sanitize_slug_produz_identificador_valido() {
        assert_eq!(sanitize_slug("WAN Principal!", 24), "wan_principal");
        assert_eq!(sanitize_slug("123-dmz", 24), "z_123_dmz");
        assert!(sanitize_slug("///", 24).starts_with("id_"));
    }

    #[test]
    fn canonical_sha256_ignora_ordem_de_chaves_json() {
        let a = serde_json::json!({"b": 2, "a": {"y": 1, "x": 0}});
        let b = serde_json::json!({"a": {"x": 0, "y": 1}, "b": 2});
        assert_eq!(canonical_sha256(&a), canonical_sha256(&b));
    }

    #[test]
    fn is_safe_iface_name_bloqueia_injecao() {
        assert!(is_safe_iface_name("eth0"));
        assert!(is_safe_iface_name("br-*"));
        assert!(is_safe_iface_name("wg_nm"));
        assert!(!is_safe_iface_name("eth0\"; flush ruleset; #"));
        assert!(!is_safe_iface_name(""));
    }
}
