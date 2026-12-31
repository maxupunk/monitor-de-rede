//! Modelo intermediário UCI e utilitários puros para o driver OpenWrt (`fw4`/`uci`).
//!
//! Mantém nomes determinísticos com prefixo `nm_` (mesmo princípio idempotente
//! de `crates/vpn/src/profiles/openwrt.rs`) e reaproveita os utilitários
//! compartilhados de `netmonitor_core::shared::shell_escape` e
//! `crate::driver::hash` (DRY).

use std::collections::{BTreeMap, BTreeSet};

use netmonitor_core::shared::shell_escape::strip_controls;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::driver::hash::canonical_sha256;

/// Prefixo de todas as seções UCI gerenciadas pelo NetMonitor.
pub const MANAGED_PREFIX: &str = "nm_";

/// Nomes fixos dos 4 IPSets dinâmicos de resposta rápida (ingress + egress, IPv4 + IPv6).
pub const QB_IN_V4: &str = "nm_qb_in_v4";
pub const QB_IN_V6: &str = "nm_qb_in_v6";
pub const QB_OUT_V4: &str = "nm_qb_out_v4";
pub const QB_OUT_V6: &str = "nm_qb_out_v6";

/// Diretório persistente no roteador para `loadfile` de IPSets grandes e quick-blocks longos.
pub const LOADFILE_DIR: &str = "/etc/netmonitor";
pub const SETS_LOADFILE_DIR: &str = "/etc/netmonitor/sets";

/// Acima deste número de entradas num IPSet estático, o driver usa `option loadfile`
/// para não inflar `/etc/config/firewall` na flash.
pub const IPSET_LOADFILE_THRESHOLD: usize = 200;

/// Limiares de proteção de RAM para roteadores OpenWrt ao expandir GeoIP/grupos grandes.
pub const IPSET_ENTRY_WARN_LIMIT: usize = 10_000;
pub const IPSET_ENTRY_BLOCK_LIMIT: usize = 15_000;

/// Taxa padrão de log quando a regra liga logging sem especificar `rateLimitPerMin`.
pub const DEFAULT_LOG_RATE_PER_MIN: u32 = 30;

/// Timeout `0` declarado nos 4 IPSets `nm_qb_*` para que o `fw4` habilite
/// `flags timeout` no set `nftables` sem impor expiração padrão global.
/// Assim, elementos com TTL usam `timeout <N>s` e elementos permanentes
/// (ou recarregados do `loadfile`) são inseridos sem `timeout` e nunca expiram.
pub const DEFAULT_QUICK_BLOCK_SET_TIMEOUT_SECS: u32 = 0;

/// Tempo padrão do `commit-confirm` (segundos).
pub const DEFAULT_CONFIRM_TIMEOUT_SECS: u32 = 60;

/// Tabela nftables compilada pelo `fw4`.
pub const NFT_FW4_TABLE: &str = "inet fw4";

/// Seção UCI individual (preserva opções escalares e listas ordenadas).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UciSection {
    pub id: String,
    pub section_type: String,
    pub anonymous: bool,
    pub options: BTreeMap<String, String>,
    pub lists: BTreeMap<String, Vec<String>>,
}

impl UciSection {
    #[must_use]
    pub fn new(id: impl Into<String>, section_type: impl Into<String>, anonymous: bool) -> Self {
        Self {
            id: id.into(),
            section_type: section_type.into(),
            anonymous,
            options: BTreeMap::new(),
            lists: BTreeMap::new(),
        }
    }

    #[must_use]
    pub fn option(&self, key: &str) -> Option<&str> {
        self.options.get(key).map(String::as_str)
    }

    #[must_use]
    pub fn option_bool(&self, key: &str) -> Option<bool> {
        self.option(key).and_then(|v| match v.trim() {
            "1" | "true" | "yes" | "on" => Some(true),
            "0" | "false" | "no" | "off" => Some(false),
            _ => None,
        })
    }

    #[must_use]
    pub fn list_values(&self, key: &str) -> Vec<String> {
        if let Some(items) = self.lists.get(key) {
            return items.clone();
        }
        if let Some(single) = self.options.get(key) {
            if !single.is_empty() {
                return vec![single.clone()];
            }
        }
        Vec::new()
    }
}

/// Documento UCI ordenado (a ordem das seções define precedência no `fw4`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UciDocument {
    pub sections: Vec<UciSection>,
}

impl UciDocument {
    #[must_use]
    pub fn managed_section_ids(&self) -> Vec<String> {
        self.sections
            .iter()
            .filter(|sec| is_managed_section(&sec.id))
            .map(|sec| sec.id.clone())
            .collect()
    }

    #[must_use]
    pub fn find_by_id(&self, id: &str) -> Option<&UciSection> {
        self.sections.iter().find(|sec| sec.id == id)
    }
}

#[must_use]
pub fn is_managed_section(id: &str) -> bool {
    id.starts_with(MANAGED_PREFIX)
}

#[must_use]
pub fn is_quick_block_section(id: &str) -> bool {
    matches!(id, QB_IN_V4 | QB_IN_V6 | QB_OUT_V4 | QB_OUT_V6)
}

/// Deriva um UUID v5-compatível determinístico a partir de uma semente textual
/// (sem exigir a feature `v5` na crate `uuid` do workspace).
#[must_use]
pub fn deterministic_uuid(seed: &str) -> Uuid {
    let digest = Sha256::digest(seed.as_bytes());
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x50;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Uuid::from_bytes(bytes)
}

/// Calcula o `stateHash` SHA-256 determinístico estritamente da superfície
/// gerenciada do OpenWrt (`nm_defaults` + seções `nm_*` + seções adotadas),
/// excluindo entradas dinâmicas de `nm_qb_*` e seções externas não adotadas
/// (zero falso positivo em `vpn_netmonitor`, `miniupnpd`, contadores ou
/// bloqueios rápidos com TTL).
#[must_use]
pub fn compute_managed_state_hash(
    doc: &UciDocument,
    adopted_external_ids: &BTreeSet<String>,
) -> String {
    let mut canonical_sections = Vec::<serde_json::Value>::new();

    for sec in &doc.sections {
        let include = is_managed_section(&sec.id)
            || adopted_external_ids.contains(&sec.id)
            || (sec.section_type == "defaults" && sec.id == "nm_defaults");
        if !include {
            continue;
        }
        let mut options = sec.options.clone();
        let mut lists = sec.lists.clone();

        // Exclui conteúdo dinâmico dos IPSets de quick-block (têm TTL próprio).
        if is_quick_block_section(&sec.id) {
            lists.remove("entry");
            options.remove("entry");
        }

        // Ordena listas que representam conjuntos (IPs/interfaces) para estabilidade,
        // preservando ordem de `match` (onde a ordem importa no fw4!).
        for (key, vals) in &mut lists {
            if key != "match" {
                vals.sort();
            }
        }

        canonical_sections.push(serde_json::json!({
            "id": sec.id,
            "type": sec.section_type,
            "options": options,
            "lists": lists,
        }));
    }

    canonical_sha256(&canonical_sections)
}

/// Sanitiza um texto livre para rótulo seguro no `option name` do UCI.
#[must_use]
pub fn sanitize_label(raw: &str, max_len: usize) -> String {
    let cleaned = strip_controls(raw);
    let trimmed = cleaned.trim();
    if trimmed.chars().count() <= max_len {
        trimmed.to_owned()
    } else {
        trimmed.chars().take(max_len).collect()
    }
}
