//! Parser puro de `nft -j list ruleset` (`libnftables-json`).
//!
//! Extrai:
//! - Classificação de tabelas (gerenciada `inet netmonitor_fw` vs. externas
//!   `docker`, `ufw`, `firewalld`, `fail2ban`, `iptables-nft`, `custom`);
//! - `state_hash` SHA-256 determinístico **exclusivamente** da superfície
//!   gerenciada (`inet netmonitor_fw`), ignorando `handle`, `packets`/`bytes`,
//!   timestamps e elementos dinâmicos dos 4 sets `nm_quick_block_{in,out}_{v4,v6}`;
//! - Contadores por regra (`RuleCounter`) casados por `comment "nm:<uuid>"`;
//! - Portas expostas (`ExposedPort`) aceitas em `input` / zonas WAN;
//! - Estrutura intermediária usada por `import.rs`.

use std::{
    collections::{BTreeMap, BTreeSet},
    net::IpAddr,
};

use netmonitor_core::shared::errors::{AppError, AppResult};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::{
    driver::{
        hash::{canonical_sha256, normalize_json},
        DiagnosticSeverity, DriverDiagnostic, DriverDiagnosticCode, ExposedPort, ObservedState,
        RawObservedSnapshot, RuleCounter,
    },
    drivers::nftables::coexistence::summarize_unmanaged,
    model::{
        AddressEntry, AddressGroup, AddressMatch, AddressMatchKind, CanonicalRuleset,
        DefaultPolicies, FirewallRule, FirewallZone, IpFamily, LogOptions, ManagementGuard,
        PolicyAction, PortSpec, Protocol, RejectWith, RuleAction, RuleDirection, RuleOrigin,
        ServiceEntry, ServiceGroup, ServiceMatch, ServiceMatchKind, ZoneRole,
    },
};

/// Nomes fixos dos 4 sets dinâmicos de quick-block (excluídos do `state_hash`).
pub const QUICK_BLOCK_SETS: [&str; 4] = [
    "nm_quick_block_in_v4",
    "nm_quick_block_in_v6",
    "nm_quick_block_out_v4",
    "nm_quick_block_out_v6",
];

#[derive(Debug, Clone, Deserialize)]
struct NftJsonRoot {
    #[serde(default)]
    nftables: Vec<Value>,
}

#[derive(Debug, Clone)]
pub struct ParsedNftRule {
    pub family: String,
    pub table: String,
    pub chain: String,
    pub comment: Option<String>,
    pub expr: Vec<Value>,
}

#[derive(Debug, Clone)]
pub struct ParsedNftChain {
    pub family: String,
    pub table: String,
    pub name: String,
    pub chain_type: Option<String>,
    pub hook: Option<String>,
    pub prio: Option<i32>,
    pub policy: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ParsedNftSet {
    pub family: String,
    pub table: String,
    pub name: String,
    pub set_type: String,
    pub elements: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ParsedNftDocument {
    pub nft_version: Option<String>,
    pub tables: Vec<(String, String)>,
    pub chains: Vec<ParsedNftChain>,
    pub sets: Vec<ParsedNftSet>,
    pub rules: Vec<ParsedNftRule>,
    pub table_owners: Vec<(String, String, u32)>,
}

/// Faz o parse estruturado do JSON oficial `nft -j list ruleset`.
///
/// # Errors
///
/// JSON inválido ou sem a chave raiz `nftables`.
pub fn parse_nft_json(raw_json: &str) -> AppResult<ParsedNftDocument> {
    let trimmed = raw_json.trim();
    if trimmed.is_empty() {
        return Ok(ParsedNftDocument {
            nft_version: None,
            tables: Vec::new(),
            chains: Vec::new(),
            sets: Vec::new(),
            rules: Vec::new(),
            table_owners: Vec::new(),
        });
    }
    let root: NftJsonRoot = serde_json::from_str(trimmed).map_err(|error| {
        AppError::validation(format!(
            "Saída JSON inválida de 'nft -j list ruleset': {error}"
        ))
    })?;

    let mut nft_version = None;
    let mut tables = Vec::new();
    let mut chains = Vec::new();
    let mut sets = Vec::new();
    let mut rules = Vec::new();
    let mut rules_per_table: BTreeMap<(String, String), u32> = BTreeMap::new();
    let mut chains_per_table: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();

    for item in root.nftables {
        let Some(obj) = item.as_object() else {
            continue;
        };
        if let Some(meta) = obj.get("metainfo").and_then(Value::as_object) {
            if let Some(ver) = meta.get("version").and_then(Value::as_str) {
                nft_version = Some(ver.to_string());
            }
        } else if let Some(table) = obj.get("table").and_then(Value::as_object) {
            let family = str_field(table, "family");
            let name = str_field(table, "name");
            if !family.is_empty() && !name.is_empty() {
                tables.push((family.clone(), name.clone()));
                rules_per_table.entry((family, name)).or_insert(0);
            }
        } else if let Some(chain) = obj.get("chain").and_then(Value::as_object) {
            let family = str_field(chain, "family");
            let table = str_field(chain, "table");
            let name = str_field(chain, "name");
            if !family.is_empty() && !table.is_empty() && !name.is_empty() {
                chains_per_table
                    .entry((family.clone(), table.clone()))
                    .or_default()
                    .push(name.clone());
                chains.push(ParsedNftChain {
                    family,
                    table,
                    name,
                    chain_type: chain.get("type").and_then(Value::as_str).map(String::from),
                    hook: chain.get("hook").and_then(Value::as_str).map(String::from),
                    prio: chain
                        .get("prio")
                        .and_then(Value::as_i64)
                        .and_then(|v| i32::try_from(v).ok()),
                    policy: chain
                        .get("policy")
                        .and_then(Value::as_str)
                        .map(String::from),
                });
            }
        } else if let Some(set) = obj.get("set").and_then(Value::as_object) {
            let family = str_field(set, "family");
            let table = str_field(set, "table");
            let name = str_field(set, "name");
            let set_type = set
                .get("type")
                .map(|v| {
                    v.as_str()
                        .map(String::from)
                        .unwrap_or_else(|| v.to_string())
                })
                .unwrap_or_default();
            let elements = set
                .get("elem")
                .and_then(Value::as_array)
                .map(|arr| extract_set_elements(arr))
                .unwrap_or_default();
            if !family.is_empty() && !table.is_empty() && !name.is_empty() {
                sets.push(ParsedNftSet {
                    family,
                    table,
                    name,
                    set_type,
                    elements,
                });
            }
        } else if let Some(rule) = obj.get("rule").and_then(Value::as_object) {
            let family = str_field(rule, "family");
            let table = str_field(rule, "table");
            let chain = str_field(rule, "chain");
            let comment = rule
                .get("comment")
                .and_then(Value::as_str)
                .map(String::from);
            let expr = rule
                .get("expr")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            if !family.is_empty() && !table.is_empty() && !chain.is_empty() {
                *rules_per_table
                    .entry((family.clone(), table.clone()))
                    .or_insert(0) += 1;
                rules.push(ParsedNftRule {
                    family,
                    table,
                    chain,
                    comment,
                    expr,
                });
            }
        }
    }

    let mut table_owners = Vec::new();
    for ((family, name), count) in &rules_per_table {
        if family == "inet" && name == "netmonitor_fw" {
            continue;
        }
        let chain_names = chains_per_table
            .get(&(family.clone(), name.clone()))
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let owner = classify_external_table(family, name, chain_names);
        table_owners.push((owner.to_string(), format!("{family} {name}"), *count));
    }

    Ok(ParsedNftDocument {
        nft_version,
        tables,
        chains,
        sets,
        rules,
        table_owners,
    })
}

/// Classifica o dono de uma tabela nftables externa a `inet netmonitor_fw`.
#[must_use]
pub fn classify_external_table(family: &str, name: &str, chains: &[String]) -> &'static str {
    let lower_name = name.to_ascii_lowercase();
    if lower_name == "docker-bridges"
        || lower_name.starts_with("docker")
        || chains
            .iter()
            .any(|c| c == "DOCKER" || c == "DOCKER-USER" || c.starts_with("DOCKER-"))
    {
        return "docker";
    }
    if lower_name == "firewalld" || chains.iter().any(|c| c.starts_with("filter_IN_")) {
        return "firewalld";
    }
    if chains.iter().any(|c| c.starts_with("ufw-")) {
        return "ufw";
    }
    if lower_name.starts_with("f2b") || chains.iter().any(|c| c.starts_with("f2b-")) {
        return "fail2ban";
    }
    if matches!(family, "ip" | "ip6")
        && matches!(lower_name.as_str(), "filter" | "nat" | "mangle" | "raw")
    {
        return "iptables-nft";
    }
    "custom"
}

/// Calcula o `state_hash` SHA-256 determinístico exclusivamente sobre a
/// superfície gerenciada `table inet netmonitor_fw`, removendo `handle`,
/// contadores (`packets`/`bytes`), `timeout`/`expires` e os 4 sets dinâmicos
/// de quick-block.
#[must_use]
pub fn compute_managed_state_hash(doc: &ParsedNftDocument) -> String {
    #[derive(Serialize)]
    struct ManagedSnapshot {
        present: bool,
        chains: BTreeMap<String, NormalizedChain>,
        sets: BTreeMap<String, NormalizedSet>,
    }
    #[derive(Serialize)]
    struct NormalizedChain {
        chain_type: Option<String>,
        hook: Option<String>,
        prio: Option<i32>,
        policy: Option<String>,
        rules: Vec<NormalizedRule>,
    }
    #[derive(Serialize)]
    struct NormalizedRule {
        comment: Option<String>,
        expr: Vec<Value>,
    }
    #[derive(Serialize)]
    struct NormalizedSet {
        set_type: String,
        elements: BTreeSet<String>,
    }

    let present = doc
        .tables
        .iter()
        .any(|(f, n)| f == "inet" && n == "netmonitor_fw");

    let mut chains = BTreeMap::new();
    for ch in &doc.chains {
        if ch.family == "inet" && ch.table == "netmonitor_fw" {
            chains.insert(
                ch.name.clone(),
                NormalizedChain {
                    chain_type: ch.chain_type.clone(),
                    hook: ch.hook.clone(),
                    prio: ch.prio,
                    policy: ch.policy.clone(),
                    rules: Vec::new(),
                },
            );
        }
    }

    for rule in &doc.rules {
        if rule.family == "inet" && rule.table == "netmonitor_fw" {
            let entry = chains
                .entry(rule.chain.clone())
                .or_insert_with(|| NormalizedChain {
                    chain_type: None,
                    hook: None,
                    prio: None,
                    policy: None,
                    rules: Vec::new(),
                });
            let cleaned_expr: Vec<Value> = rule
                .expr
                .iter()
                .filter_map(strip_volatile_expr)
                .map(normalize_json)
                .collect();
            entry.rules.push(NormalizedRule {
                comment: rule.comment.clone(),
                expr: cleaned_expr,
            });
        }
    }

    let mut sets = BTreeMap::new();
    for set in &doc.sets {
        if set.family == "inet" && set.table == "netmonitor_fw" {
            let elements = if QUICK_BLOCK_SETS.contains(&set.name.as_str()) {
                // Elementos dinâmicos com TTL de quick-block nunca causam drift!
                BTreeSet::new()
            } else {
                set.elements.iter().cloned().collect()
            };
            sets.insert(
                set.name.clone(),
                NormalizedSet {
                    set_type: set.set_type.clone(),
                    elements,
                },
            );
        }
    }

    canonical_sha256(&ManagedSnapshot {
        present,
        chains,
        sets,
    })
}

/// Remove expressões puramente voláteis (`counter` com `packets`/`bytes`)
/// preservando a presença estrutural de `counter` como marcador booleano.
fn strip_volatile_expr(expr: &Value) -> Option<Value> {
    let Some(obj) = expr.as_object() else {
        return Some(expr.clone());
    };
    if obj.contains_key("counter") {
        return Some(serde_json::json!({ "counter": true }));
    }
    Some(expr.clone())
}

/// Converte [`RawObservedSnapshot`] de `nft -j list ruleset` em [`ObservedState`].
///
/// # Errors
///
/// JSON malformado.
pub fn parse_observed_snapshot(raw: &RawObservedSnapshot) -> AppResult<ObservedState> {
    let doc = parse_nft_json(&raw.payload)?;
    let state_hash = compute_managed_state_hash(&doc);
    let unmanaged_detected = summarize_unmanaged(&doc.table_owners, &raw.environment);
    let rule_counters = extract_rule_counters(&doc);
    let canonical = reconstruct_managed_canonical(&doc, &raw.environment);
    let exposed_wan_ports = extract_exposed_wan_ports(&doc, &canonical);

    let mut diagnostics = Vec::new();
    if raw.environment.in_container && raw.environment.isolated_netns {
        diagnostics.push(DriverDiagnostic {
            code: DriverDiagnosticCode::AgentIsolatedNetns,
            severity: DiagnosticSeverity::Blocker,
            item_id: None,
            field: None,
            message: "Agente Debian em container com namespace de rede isolado.".into(),
            fallback_behavior: None,
        });
    }

    Ok(ObservedState {
        captured_at: raw.captured_at,
        state_hash,
        unmanaged_detected,
        canonical,
        raw_snapshot: raw.payload.clone(),
        rule_counters,
        exposed_wan_ports,
        drift_diff: Default::default(),
        diagnostics,
    })
}

/// Contadores cumulativos de vereditos (`drop`/`reject`/`invalid`) extraídos
/// da tabela gerenciada `inet netmonitor_fw`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerdictCounters {
    pub dropped_packets: u64,
    pub rejected_packets: u64,
    pub invalid_packets: u64,
}

/// Extrai contadores cumulativos de `drop`, `reject` e `drop_invalid` na tabela
/// gerenciada `inet netmonitor_fw`.
#[must_use]
pub fn extract_verdict_counters(doc: &ParsedNftDocument) -> VerdictCounters {
    let mut out = VerdictCounters::default();
    for rule in &doc.rules {
        if rule.family != "inet" || rule.table != "netmonitor_fw" {
            continue;
        }
        let mut packets = None;
        let mut is_drop = false;
        let mut is_reject = false;
        for expr in &rule.expr {
            if let Some(counter) = expr.get("counter").and_then(Value::as_object) {
                packets = Some(counter.get("packets").and_then(Value::as_u64).unwrap_or(0));
            }
            if expr.get("drop").is_some() {
                is_drop = true;
            }
            if expr.get("reject").is_some() {
                is_reject = true;
            }
        }
        let Some(pkts) = packets else {
            continue;
        };
        if is_reject {
            out.rejected_packets = out.rejected_packets.saturating_add(pkts);
        } else if is_drop {
            out.dropped_packets = out.dropped_packets.saturating_add(pkts);
            if rule
                .comment
                .as_deref()
                .is_some_and(|c| c.contains("drop_invalid"))
            {
                out.invalid_packets = out.invalid_packets.saturating_add(pkts);
            }
        }
    }
    out
}

/// Extrai contadores (`packets`, `bytes`) de todas as regras marcadas com `comment "nm:..."`.
#[must_use]
pub fn extract_rule_counters(doc: &ParsedNftDocument) -> Vec<RuleCounter> {
    let mut out = Vec::new();
    for rule in &doc.rules {
        if rule.family != "inet" || rule.table != "netmonitor_fw" {
            continue;
        }
        let Some(comment) = rule.comment.as_deref() else {
            continue;
        };
        let Some(rule_id) = comment.strip_prefix("nm:") else {
            continue;
        };
        for expr in &rule.expr {
            if let Some(counter) = expr.get("counter").and_then(Value::as_object) {
                let packets = counter.get("packets").and_then(Value::as_u64).unwrap_or(0);
                let bytes = counter.get("bytes").and_then(Value::as_u64).unwrap_or(0);
                out.push(RuleCounter {
                    rule_id: rule_id.to_string(),
                    packets,
                    bytes,
                });
                break;
            }
        }
    }
    out
}

/// Extrai portas locais com `accept` expostas em `input` ou em zonas com `role == Wan`.
#[must_use]
pub fn extract_exposed_wan_ports(
    doc: &ParsedNftDocument,
    canonical: &CanonicalRuleset,
) -> Vec<ExposedPort> {
    let wan_chains: BTreeSet<String> = canonical
        .zones
        .iter()
        .filter(|z| z.role == ZoneRole::Wan)
        .map(|z| format!("zone_{}_in", z.id))
        .collect();

    let sets_by_name: BTreeMap<&str, &[String]> = doc
        .sets
        .iter()
        .filter(|s| s.family == "inet" && s.table == "netmonitor_fw")
        .map(|s| (s.name.as_str(), s.elements.as_slice()))
        .collect();

    let mut seen = BTreeSet::new();
    let mut out = Vec::new();

    for rule in &doc.rules {
        let is_input_surface =
            rule.chain == "input" || rule.chain == "INPUT" || wan_chains.contains(&rule.chain);
        if !is_input_surface {
            continue;
        }
        if !rule_has_accept(&rule.expr) {
            continue;
        }
        // Ignora guarda de loopback / established.
        if rule.comment.as_deref().is_some_and(|c| {
            c.starts_with("nm:guard:loopback") || c.starts_with("nm:guard:established")
        }) {
            continue;
        }

        let zone = rule
            .chain
            .strip_prefix("zone_")
            .and_then(|s| s.strip_suffix("_in"))
            .map(String::from);
        let rule_id = rule
            .comment
            .as_deref()
            .and_then(|c| c.strip_prefix("nm:"))
            .map(String::from);

        for (proto, port) in extract_accepted_dports(&rule.expr, &sets_by_name) {
            if seen.insert((proto, port, zone.clone())) {
                out.push(ExposedPort {
                    proto,
                    port,
                    zone: zone.clone(),
                    rule_id: rule_id.clone(),
                });
            }
        }
    }

    out
}

/// Reconstrói o [`CanonicalRuleset`] aproximado a partir de `table inet netmonitor_fw`.
#[must_use]
pub fn reconstruct_managed_canonical(
    doc: &ParsedNftDocument,
    env: &crate::driver::TargetEnvironmentMeta,
) -> CanonicalRuleset {
    let mut rs = CanonicalRuleset::default();
    let managed_chains: Vec<&ParsedNftChain> = doc
        .chains
        .iter()
        .filter(|c| c.family == "inet" && c.table == "netmonitor_fw")
        .collect();

    if managed_chains.is_empty() {
        return rs;
    }

    let mut defaults = DefaultPolicies::default();
    for ch in &managed_chains {
        match ch.hook.as_deref() {
            Some("input") => defaults.input = parse_policy(ch.policy.as_deref()),
            Some("output") => defaults.output = parse_policy(ch.policy.as_deref()),
            Some("forward") => defaults.forward = parse_policy(ch.policy.as_deref()),
            _ => {}
        }
    }
    defaults.ipv6_enabled = env.ipv6_enabled;
    rs.defaults = defaults;

    // Reconstrói grupos de endereço a partir de sets `nm_grp_*`.
    let mut groups_by_id: BTreeMap<String, AddressGroup> = BTreeMap::new();
    for set in &doc.sets {
        if set.family != "inet" || set.table != "netmonitor_fw" {
            continue;
        }
        let Some(rest) = set.name.strip_prefix("nm_grp_") else {
            continue;
        };
        let group_id = rest
            .strip_suffix("_v4")
            .or_else(|| rest.strip_suffix("_v6"))
            .or_else(|| rest.strip_suffix("_mac"))
            .unwrap_or(rest)
            .to_string();
        let entry = groups_by_id
            .entry(group_id.clone())
            .or_insert_with(|| AddressGroup {
                id: group_id.clone(),
                name: group_id,
                description: None,
                entries: Vec::new(),
                is_dynamic_blocklist: false,
            });
        for elem in &set.elements {
            if let Some(parsed) = parse_address_entry(elem) {
                entry.entries.push(parsed);
            }
        }
    }
    rs.address_groups = groups_by_id.into_values().collect();

    // Reconstrói grupos de serviço a partir de sets `nm_svc_*`.
    let mut svc_groups_by_id: BTreeMap<String, ServiceGroup> = BTreeMap::new();
    for set in &doc.sets {
        if set.family != "inet" || set.table != "netmonitor_fw" {
            continue;
        }
        let Some(rest) = set.name.strip_prefix("nm_svc_") else {
            continue;
        };
        let (group_id, protocol) = if let Some(id) = rest.strip_suffix("_tcp") {
            (id.to_string(), Protocol::Tcp)
        } else if let Some(id) = rest.strip_suffix("_udp") {
            (id.to_string(), Protocol::Udp)
        } else {
            continue;
        };
        let ports: Vec<PortSpec> = set
            .elements
            .iter()
            .filter_map(|e| parse_port_spec_str(e))
            .collect();
        if ports.is_empty() {
            continue;
        }
        let entry = svc_groups_by_id
            .entry(group_id.clone())
            .or_insert_with(|| ServiceGroup {
                id: group_id.clone(),
                name: group_id,
                description: None,
                entries: Vec::new(),
            });
        entry.entries.push(ServiceEntry {
            protocol,
            ports,
            icmp_types: Vec::new(),
        });
    }
    rs.service_groups = svc_groups_by_id.into_values().collect();

    // Reconstrói zonas a partir das subchains `zone_<slug>_in`.
    let mut zones_by_id: BTreeMap<String, FirewallZone> = BTreeMap::new();
    for ch in &managed_chains {
        if let Some(slug) = ch
            .name
            .strip_prefix("zone_")
            .and_then(|s| s.strip_suffix("_in"))
        {
            zones_by_id
                .entry(slug.to_string())
                .or_insert_with(|| FirewallZone {
                    id: slug.to_string(),
                    name: slug.to_string(),
                    interfaces: Vec::new(),
                    logical_networks: Vec::new(),
                    subnets: Vec::new(),
                    input: PolicyAction::Drop,
                    output: PolicyAction::Accept,
                    forward: PolicyAction::Drop,
                    masquerade: false,
                    mss_clamping: false,
                    role: infer_zone_role(slug),
                });
        }
    }

    // Associa interfaces a zonas observando jumps `iifname ... jump zone_<slug>_in`.
    for rule in &doc.rules {
        if rule.family != "inet" || rule.table != "netmonitor_fw" {
            continue;
        }
        if rule.chain == "input" {
            if let Some(target_chain) = extract_jump_target(&rule.expr) {
                if let Some(slug) = target_chain
                    .strip_prefix("zone_")
                    .and_then(|s| s.strip_suffix("_in"))
                {
                    if let Some(zone) = zones_by_id.get_mut(slug) {
                        for iface in extract_match_strings(&rule.expr, "iifname") {
                            if !zone.interfaces.contains(&iface) {
                                zone.interfaces.push(iface);
                            }
                        }
                    }
                }
            }
        }
    }
    rs.zones = zones_by_id.into_values().collect();

    // Reconstrói regras do usuário marcadas com `comment "nm:<uuid>"`.
    let sets_by_name: BTreeMap<&str, &[String]> = doc
        .sets
        .iter()
        .filter(|s| s.family == "inet" && s.table == "netmonitor_fw")
        .map(|s| (s.name.as_str(), s.elements.as_slice()))
        .collect();
    let mut priority_counter = 100i32;
    for rule in &doc.rules {
        if rule.family != "inet" || rule.table != "netmonitor_fw" {
            continue;
        }
        let Some(comment) = rule.comment.as_deref() else {
            continue;
        };
        let Some(raw_id) = comment.strip_prefix("nm:") else {
            continue;
        };
        let Ok(uuid) = Uuid::parse_str(raw_id) else {
            continue;
        };
        if let Ok(canonical_rule) =
            translate_nft_rule_with_reason(rule, uuid, priority_counter, Some(&sets_by_name))
        {
            priority_counter += 10;
            rs.rules.push(canonical_rule);
        }
    }

    // Reconstrói `management_guard` observando a chain `management_guard_in`.
    let has_guard = managed_chains
        .iter()
        .any(|c| c.name == "management_guard_in");
    rs.management_guard = ManagementGuard {
        enabled: has_guard,
        ..ManagementGuard::default()
    };

    rs
}

/// Traduz uma regra `nft` individual para [`FirewallRule`] de forma fail-closed:
/// qualquer expressão ou predicado não modelado retorna `None` em vez de ser
/// descartado silenciosamente (prevenindo fail-open para `ACCEPT ANY`).
#[must_use]
pub fn translate_nft_rule_to_canonical(
    rule: &ParsedNftRule,
    id: Uuid,
    priority: i32,
) -> Option<FirewallRule> {
    translate_nft_rule_with_reason(rule, id, priority, None).ok()
}

/// Versão detalhada de [`translate_nft_rule_to_canonical`] que retorna o motivo
/// exato quando algum predicado/expressão não pode ser traduzido sem perda semântica.
pub(crate) fn translate_nft_rule_with_reason(
    rule: &ParsedNftRule,
    id: Uuid,
    priority: i32,
    sets_by_name: Option<&BTreeMap<&str, &[String]>>,
) -> Result<FirewallRule, String> {
    let Some(action) = extract_rule_action(&rule.expr) else {
        return Err("Regra sem veredito canônico direto (ex.: salto interno ou retorno).".into());
    };
    let (direction, src_zone, dest_zone) = infer_direction_and_zones(&rule.chain);
    let mut family = match rule.family.as_str() {
        "ip" => IpFamily::Ipv4,
        "ip6" => IpFamily::Ipv6,
        _ => IpFamily::Any,
    };

    let mut src: Option<AddressMatch> = None;
    let mut dest: Option<AddressMatch> = None;
    let mut service_group_ref: Option<(String, bool)> = None;
    let mut service_entries: Vec<ServiceEntry> = Vec::new();
    let mut service_negate: Option<bool> = None;
    let mut l4proto_hint: Option<(Protocol, bool)> = None;
    let mut icmp_types_hint: Option<(Protocol, Vec<String>, bool)> = None;
    let mut log = LogOptions::default();
    let mut counter_enabled = false;

    for expr in &rule.expr {
        let Some(obj) = expr.as_object() else {
            return Err("Expressão nftables em formato inesperado.".into());
        };
        if obj.contains_key("accept") || obj.contains_key("drop") || obj.contains_key("reject") {
            continue;
        }
        if obj.contains_key("counter") {
            counter_enabled = true;
            continue;
        }
        if let Some(log_obj) = obj.get("log").and_then(Value::as_object) {
            log = LogOptions {
                enabled: true,
                prefix: log_obj
                    .get("prefix")
                    .and_then(Value::as_str)
                    .map(String::from),
                rate_limit_per_min: None,
            };
            continue;
        }
        let Some(m) = obj.get("match").and_then(Value::as_object) else {
            let key = obj
                .keys()
                .next()
                .map(String::as_str)
                .unwrap_or("desconhecida");
            return Err(format!(
                "Expressão nftables '{key}' não é modelada na importação canônica."
            ));
        };

        let op = m.get("op").and_then(Value::as_str).unwrap_or_default();
        let negate = match op {
            "==" | "in" => false,
            "!=" => true,
            other => {
                return Err(format!(
                    "Operador nftables '{other}' não suportado na tradução canônica."
                ));
            }
        };
        let Some(left) = m.get("left").and_then(Value::as_object) else {
            return Err("Predicado nftables sem operando esquerdo suportado.".into());
        };
        let Some(right) = m.get("right") else {
            return Err("Predicado nftables sem operando direito.".into());
        };

        if let Some(payload) = left.get("payload").and_then(Value::as_object) {
            let proto = payload.get("protocol").and_then(Value::as_str);
            let field = payload.get("field").and_then(Value::as_str);
            match (proto, field) {
                (Some(p @ ("ip" | "ip6")), Some(f @ ("saddr" | "daddr"))) => {
                    let inferred = if p == "ip" {
                        IpFamily::Ipv4
                    } else {
                        IpFamily::Ipv6
                    };
                    family = merge_observed_family(family, inferred)?;
                    let parsed = parse_addr_match_right(right, negate)?;
                    let slot = if f == "saddr" { &mut src } else { &mut dest };
                    if slot.is_some() {
                        return Err(format!(
                            "Múltiplos predicados '{p} {f}' na mesma regra não podem ser mesclados sem perda."
                        ));
                    }
                    *slot = Some(parsed);
                }
                (Some(p @ ("tcp" | "udp" | "th")), Some("dport")) => {
                    let protocol = match p {
                        "tcp" => Protocol::Tcp,
                        "udp" => Protocol::Udp,
                        _ => Protocol::TcpUdp,
                    };
                    if let Some(prev_neg) = service_negate {
                        if prev_neg != negate {
                            return Err(
                                "Predicados de serviço com negações conflitantes na mesma regra."
                                    .into(),
                            );
                        }
                    }
                    service_negate = Some(negate);

                    if let Some(set_ref) = right.as_str().and_then(|s| s.strip_prefix('@')) {
                        if let Some(group_id) = extract_service_group_id(set_ref) {
                            if service_group_ref.is_some() || !service_entries.is_empty() {
                                return Err(
                                    "Múltiplos seletores de porta/grupo na mesma regra.".into()
                                );
                            }
                            service_group_ref = Some((group_id, negate));
                        } else if let Some(elems) = sets_by_name.and_then(|m| m.get(set_ref)) {
                            let ports: Vec<PortSpec> = elems
                                .iter()
                                .filter_map(|e| parse_port_spec_str(e))
                                .collect();
                            if ports.is_empty() {
                                return Err(format!(
                                    "Set de portas '@{set_ref}' sem portas decodificáveis."
                                ));
                            }
                            service_entries.push(ServiceEntry {
                                protocol,
                                ports,
                                icmp_types: Vec::new(),
                            });
                        } else {
                            return Err(format!(
                                "Referência a set de portas '@{set_ref}' não resolvida."
                            ));
                        }
                    } else {
                        let ports = extract_ports_from_value(right);
                        if ports.is_empty() {
                            return Err("Predicado de porta destino sem portas válidas.".into());
                        }
                        service_entries.push(ServiceEntry {
                            protocol,
                            ports,
                            icmp_types: Vec::new(),
                        });
                    }
                }
                (Some("ip"), Some("protocol")) => {
                    family = merge_observed_family(family, IpFamily::Ipv4)?;
                    let mapped = parse_l4_protocol_value(right)?;
                    if !matches!(mapped, Protocol::Tcp | Protocol::Udp | Protocol::Icmp) {
                        return Err(format!(
                            "Protocolo IP '{right}' não suportado no modelo canônico."
                        ));
                    }
                    l4proto_hint = Some((mapped, negate));
                }
                (Some("ip6"), Some("nexthdr")) => {
                    family = merge_observed_family(family, IpFamily::Ipv6)?;
                    let mapped = parse_l4_protocol_value(right)?;
                    if !matches!(mapped, Protocol::Tcp | Protocol::Udp | Protocol::Icmpv6) {
                        return Err(format!(
                            "Next-header IPv6 '{right}' não suportado no modelo canônico."
                        ));
                    }
                    l4proto_hint = Some((mapped, negate));
                }
                (Some(p @ ("icmp" | "icmpv6")), Some("type")) => {
                    let (proto_enum, fam) = if p == "icmp" {
                        (Protocol::Icmp, IpFamily::Ipv4)
                    } else {
                        (Protocol::Icmpv6, IpFamily::Ipv6)
                    };
                    family = merge_observed_family(family, fam)?;
                    let types = extract_icmp_types_from_value(right)?;
                    icmp_types_hint = Some((proto_enum, types, negate));
                }
                _ => {
                    return Err(format!(
                        "Predicado payload '{}.{}' não é modelado na importação canônica.",
                        proto.unwrap_or("?"),
                        field.unwrap_or("?")
                    ));
                }
            }
        } else if let Some(meta) = left.get("meta").and_then(Value::as_object) {
            let key = meta.get("key").and_then(Value::as_str).unwrap_or_default();
            match key {
                "nfproto" if !negate => match right.as_str() {
                    Some("ipv4") => family = merge_observed_family(family, IpFamily::Ipv4)?,
                    Some("ipv6") => family = merge_observed_family(family, IpFamily::Ipv6)?,
                    _ => {
                        return Err(format!("Valor inválido para meta nfproto: {right}"));
                    }
                },
                "l4proto" => {
                    let mapped = parse_l4_protocol_value(right)?;
                    l4proto_hint = Some((mapped, negate));
                }
                other => {
                    return Err(format!(
                        "Predicado 'meta {other}' não é modelado na importação canônica."
                    ));
                }
            }
        } else {
            let left_kind = left
                .keys()
                .next()
                .map(String::as_str)
                .unwrap_or("desconhecido");
            return Err(format!(
                "Predicado nftables '{left_kind}' não é modelado na importação canônica."
            ));
        }
    }

    let service = if let Some((group_id, neg)) = service_group_ref {
        ServiceMatch {
            match_kind: ServiceMatchKind::GroupRef { group_id },
            negate: neg,
        }
    } else if let Some((proto_enum, types, neg)) = icmp_types_hint {
        if let Some(prev_neg) = service_negate {
            if prev_neg != neg {
                return Err("Predicados ICMP com negações conflitantes.".into());
            }
        }
        service_entries.push(ServiceEntry {
            protocol: proto_enum,
            ports: Vec::new(),
            icmp_types: types,
        });
        ServiceMatch {
            match_kind: ServiceMatchKind::Inline {
                entries: service_entries,
            },
            negate: neg,
        }
    } else if !service_entries.is_empty() {
        // Se houve `meta l4proto` junto de `dport` (ex.: `meta l4proto { tcp, udp } th dport 80`),
        // garante que não havia conflito de negação.
        let neg = service_negate.unwrap_or(false);
        if let Some((_, l4_neg)) = l4proto_hint {
            if l4_neg && !neg {
                return Err("Negação em meta l4proto combinada com dport não suportada.".into());
            }
        }
        ServiceMatch {
            match_kind: ServiceMatchKind::Inline {
                entries: service_entries,
            },
            negate: neg,
        }
    } else if let Some((proto_enum, neg)) = l4proto_hint {
        ServiceMatch {
            match_kind: ServiceMatchKind::Inline {
                entries: vec![ServiceEntry {
                    protocol: proto_enum,
                    ports: Vec::new(),
                    icmp_types: Vec::new(),
                }],
            },
            negate: neg,
        }
    } else {
        ServiceMatch::default()
    };

    let name = rule
        .comment
        .clone()
        .unwrap_or_else(|| format!("Regra importada ({})", rule.chain));

    Ok(FirewallRule {
        id,
        name,
        description: None,
        enabled: true,
        priority,
        direction,
        family,
        src_zone,
        dest_zone,
        src: src.unwrap_or_default(),
        dest: dest.unwrap_or_default(),
        service,
        action,
        rate_limit: None,
        log,
        schedule: None,
        expires_at: None,
        origin: RuleOrigin::Imported,
        counter_enabled,
    })
}

fn merge_observed_family(current: IpFamily, next: IpFamily) -> Result<IpFamily, String> {
    match (current, next) {
        (IpFamily::Any, other) | (other, IpFamily::Any) => Ok(other),
        (a, b) if a == b => Ok(a),
        _ => Err("Regra com famílias IP conflitantes.".into()),
    }
}

fn parse_addr_match_right(right: &Value, negate: bool) -> Result<AddressMatch, String> {
    if let Some(set_ref) = right.as_str().and_then(|s| s.strip_prefix('@')) {
        let stripped = set_ref.strip_prefix("nm_grp_").unwrap_or(set_ref);
        let group_id = stripped
            .strip_suffix("_v4")
            .or_else(|| stripped.strip_suffix("_v6"))
            .or_else(|| stripped.strip_suffix("_mac"))
            .unwrap_or(stripped)
            .to_string();
        return Ok(AddressMatch {
            match_kind: AddressMatchKind::GroupRef { group_id },
            negate,
        });
    }
    let entries = extract_address_entries_from_value(right);
    if entries.is_empty() {
        return Err(format!(
            "Operando de endereço '{right}' não pôde ser convertido sem perda."
        ));
    }
    Ok(AddressMatch {
        match_kind: AddressMatchKind::Inline { entries },
        negate,
    })
}

fn extract_service_group_id(set_ref: &str) -> Option<String> {
    let rest = set_ref.strip_prefix("nm_svc_")?;
    let id = rest
        .strip_suffix("_tcp")
        .or_else(|| rest.strip_suffix("_udp"))
        .unwrap_or(rest);
    if id.is_empty() {
        None
    } else {
        Some(id.to_string())
    }
}

fn parse_l4_protocol_value(right: &Value) -> Result<Protocol, String> {
    if let Some(s) = right.as_str() {
        return match s {
            "tcp" => Ok(Protocol::Tcp),
            "udp" => Ok(Protocol::Udp),
            "icmp" => Ok(Protocol::Icmp),
            "ipv6-icmp" | "icmpv6" => Ok(Protocol::Icmpv6),
            other => Err(format!(
                "Protocolo L4 '{other}' não possui equivalente no modelo canônico."
            )),
        };
    }
    if let Some(items) = right.get("set").and_then(Value::as_array) {
        let mut has_tcp = false;
        let mut has_udp = false;
        for item in items {
            match item.as_str() {
                Some("tcp") => has_tcp = true,
                Some("udp") => has_udp = true,
                _ => {
                    return Err(format!(
                        "Conjunto de protocolos L4 '{right}' contém protocolo não modelado."
                    ));
                }
            }
        }
        if has_tcp && has_udp {
            return Ok(Protocol::TcpUdp);
        }
        if has_tcp {
            return Ok(Protocol::Tcp);
        }
        if has_udp {
            return Ok(Protocol::Udp);
        }
    }
    Err(format!("Protocolo L4 '{right}' não suportado."))
}

fn extract_icmp_types_from_value(right: &Value) -> Result<Vec<String>, String> {
    if let Some(s) = right.as_str() {
        return Ok(vec![s.to_string()]);
    }
    if let Some(items) = right.get("set").and_then(Value::as_array) {
        let mut out = Vec::new();
        for item in items {
            let Some(s) = item.as_str() else {
                return Err(format!("Tipo ICMP '{item}' não suportado."));
            };
            out.push(s.to_string());
        }
        if !out.is_empty() {
            return Ok(out);
        }
    }
    Err(format!("Predicado de tipo ICMP '{right}' não suportado."))
}

fn parse_port_spec_str(raw: &str) -> Option<PortSpec> {
    let trimmed = raw.trim();
    if let Ok(port) = trimmed.parse::<u16>() {
        return Some(PortSpec::Single { port });
    }
    if let Some((a, b)) = trimmed.split_once('-') {
        if let (Ok(start), Ok(end)) = (a.trim().parse::<u16>(), b.trim().parse::<u16>()) {
            return Some(PortSpec::Range { start, end });
        }
    }
    None
}

pub(crate) fn extract_rule_action(exprs: &[Value]) -> Option<RuleAction> {
    for expr in exprs {
        let Some(obj) = expr.as_object() else {
            continue;
        };
        if obj.contains_key("accept") {
            return Some(RuleAction::Accept);
        }
        if obj.contains_key("drop") {
            return Some(RuleAction::Drop);
        }
        if let Some(rej) = obj.get("reject") {
            let with = rej
                .as_object()
                .and_then(|o| o.get("type").and_then(Value::as_str))
                .and_then(|t| match t {
                    "tcp reset" => Some(RejectWith::TcpReset),
                    "icmpx" | "icmp" => Some(RejectWith::IcmpAdminProhibited),
                    _ => None,
                });
            return Some(RuleAction::Reject { with });
        }
    }
    None
}

fn rule_has_accept(exprs: &[Value]) -> bool {
    matches!(extract_rule_action(exprs), Some(RuleAction::Accept))
}

fn infer_direction_and_zones(chain: &str) -> (RuleDirection, Option<String>, Option<String>) {
    if let Some(slug) = chain
        .strip_prefix("zone_")
        .and_then(|s| s.strip_suffix("_in"))
    {
        return (RuleDirection::Input, Some(slug.to_string()), None);
    }
    if let Some(slug) = chain
        .strip_prefix("zone_")
        .and_then(|s| s.strip_suffix("_fwd"))
    {
        return (RuleDirection::Forward, Some(slug.to_string()), None);
    }
    if let Some(slug) = chain
        .strip_prefix("zone_")
        .and_then(|s| s.strip_suffix("_out"))
    {
        return (RuleDirection::Output, None, Some(slug.to_string()));
    }
    let lower = chain.to_ascii_lowercase();
    if lower.contains("output") || lower.contains("out") {
        (RuleDirection::Output, None, None)
    } else if lower.contains("forward") || lower.contains("fwd") {
        (RuleDirection::Forward, None, None)
    } else {
        (RuleDirection::Input, None, None)
    }
}

fn extract_accepted_dports(
    exprs: &[Value],
    sets_by_name: &BTreeMap<&str, &[String]>,
) -> Vec<(Protocol, u16)> {
    let mut out = Vec::new();
    for expr in exprs {
        let Some(m) = expr.get("match").and_then(Value::as_object) else {
            continue;
        };
        let Some(payload) = m.get("left").and_then(|l| l.get("payload")) else {
            continue;
        };
        if payload.get("field").and_then(Value::as_str) != Some("dport") {
            continue;
        }
        let proto = match payload.get("protocol").and_then(Value::as_str) {
            Some("tcp") => Protocol::Tcp,
            Some("udp") => Protocol::Udp,
            Some("th") => Protocol::TcpUdp,
            _ => continue,
        };
        let Some(right) = m.get("right") else {
            continue;
        };
        if let Some(set_ref) = right.as_str().and_then(|s| s.strip_prefix('@')) {
            if let Some(elems) = sets_by_name.get(set_ref) {
                for elem in *elems {
                    if let Ok(port) = elem.parse::<u16>() {
                        out.push((proto, port));
                    }
                }
            }
        } else {
            for spec in extract_ports_from_value(right) {
                if let PortSpec::Single { port } = spec {
                    out.push((proto, port));
                }
            }
        }
    }
    out
}

fn extract_ports_from_value(value: &Value) -> Vec<PortSpec> {
    if let Some(n) = value.as_u64().and_then(|v| u16::try_from(v).ok()) {
        return vec![PortSpec::Single { port: n }];
    }
    if let Some(set_items) = value.get("set").and_then(Value::as_array) {
        let mut out = Vec::new();
        for item in set_items {
            out.extend(extract_ports_from_value(item));
        }
        return out;
    }
    if let Some(range) = value.get("range").and_then(Value::as_array) {
        if range.len() == 2 {
            if let (Some(s), Some(e)) = (
                range[0].as_u64().and_then(|v| u16::try_from(v).ok()),
                range[1].as_u64().and_then(|v| u16::try_from(v).ok()),
            ) {
                return vec![PortSpec::Range { start: s, end: e }];
            }
        }
    }
    Vec::new()
}

fn extract_address_entries_from_value(value: &Value) -> Vec<AddressEntry> {
    if let Some(s) = value.as_str() {
        return parse_address_entry(s).into_iter().collect();
    }
    if let Some(prefix) = value.get("prefix").and_then(Value::as_object) {
        if let (Some(addr), Some(len)) = (
            prefix.get("addr").and_then(Value::as_str),
            prefix.get("len").and_then(Value::as_u64),
        ) {
            return vec![AddressEntry::Cidr {
                cidr: format!("{addr}/{len}"),
            }];
        }
    }
    if let Some(range) = value.get("range").and_then(Value::as_array) {
        if range.len() == 2 {
            if let (Some(Ok(start)), Some(Ok(end))) = (
                range[0].as_str().map(str::parse::<IpAddr>),
                range[1].as_str().map(str::parse::<IpAddr>),
            ) {
                return vec![AddressEntry::Range { start, end }];
            }
        }
    }
    if let Some(set_items) = value.get("set").and_then(Value::as_array) {
        let mut out = Vec::new();
        for item in set_items {
            let parsed = extract_address_entries_from_value(item);
            if parsed.is_empty() {
                return Vec::new();
            }
            out.extend(parsed);
        }
        return out;
    }
    Vec::new()
}

fn extract_set_elements(arr: &[Value]) -> Vec<String> {
    let mut out = Vec::new();
    for item in arr {
        if let Some(s) = item.as_str() {
            out.push(s.to_string());
        } else if let Some(n) = item.as_u64() {
            out.push(n.to_string());
        } else if let Some(prefix) = item.get("prefix").and_then(Value::as_object) {
            if let (Some(addr), Some(len)) = (
                prefix.get("addr").and_then(Value::as_str),
                prefix.get("len").and_then(Value::as_u64),
            ) {
                out.push(format!("{addr}/{len}"));
            }
        } else if let Some(elem) = item.get("elem").and_then(Value::as_object) {
            if let Some(val) = elem.get("val") {
                out.extend(extract_set_elements(std::slice::from_ref(val)));
            }
        } else if let Some(range) = item.get("range").and_then(Value::as_array) {
            if range.len() == 2 {
                out.push(format!(
                    "{}-{}",
                    value_scalar(&range[0]),
                    value_scalar(&range[1])
                ));
            }
        }
    }
    out
}

fn value_scalar(v: &Value) -> String {
    v.as_str()
        .map(String::from)
        .or_else(|| v.as_u64().map(|n| n.to_string()))
        .unwrap_or_else(|| v.to_string())
}

fn parse_address_entry(raw: &str) -> Option<AddressEntry> {
    let trimmed = raw.trim();
    if trimmed.contains('/') {
        return Some(AddressEntry::Cidr {
            cidr: trimmed.to_string(),
        });
    }
    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        return Some(AddressEntry::Ip { ip });
    }
    if trimmed.contains('-') {
        let (a, b) = trimmed.split_once('-')?;
        if let (Ok(start), Ok(end)) = (a.trim().parse::<IpAddr>(), b.trim().parse::<IpAddr>()) {
            return Some(AddressEntry::Range { start, end });
        }
    }
    if trimmed.matches(':').count() == 5 {
        return Some(AddressEntry::Mac {
            mac: trimmed.to_ascii_lowercase(),
        });
    }
    None
}

fn extract_jump_target(exprs: &[Value]) -> Option<String> {
    for expr in exprs {
        if let Some(target) = expr
            .get("jump")
            .and_then(|j| j.get("target"))
            .and_then(Value::as_str)
        {
            return Some(target.to_string());
        }
    }
    None
}

fn extract_match_strings(exprs: &[Value], meta_key: &str) -> Vec<String> {
    let mut out = Vec::new();
    for expr in exprs {
        let Some(m) = expr.get("match").and_then(Value::as_object) else {
            continue;
        };
        let is_meta = m
            .get("left")
            .and_then(|l| l.get("meta"))
            .and_then(|meta| meta.get("key"))
            .and_then(Value::as_str)
            == Some(meta_key);
        if !is_meta {
            continue;
        }
        if let Some(right) = m.get("right") {
            if let Some(s) = right.as_str() {
                out.push(s.to_string());
            } else if let Some(set_arr) = right.get("set").and_then(Value::as_array) {
                for item in set_arr {
                    if let Some(s) = item.as_str() {
                        out.push(s.to_string());
                    }
                }
            }
        }
    }
    out
}

fn parse_policy(policy: Option<&str>) -> PolicyAction {
    match policy {
        Some("accept") => PolicyAction::Accept,
        Some("reject") => PolicyAction::Reject,
        _ => PolicyAction::Drop,
    }
}

fn infer_zone_role(slug: &str) -> ZoneRole {
    let lower = slug.to_ascii_lowercase();
    if lower.starts_with("wan") || lower.contains("internet") {
        ZoneRole::Wan
    } else if lower.starts_with("lan") || lower.contains("internal") {
        ZoneRole::Lan
    } else if lower.starts_with("vpn") || lower.starts_with("wg") {
        ZoneRole::Vpn
    } else if lower.starts_with("dmz") {
        ZoneRole::Dmz
    } else if lower.starts_with("mgmt") || lower.contains("manage") {
        ZoneRole::Management
    } else if lower.contains("docker") || lower.contains("container") {
        ZoneRole::Container
    } else {
        ZoneRole::Custom
    }
}

fn str_field(map: &serde_json::Map<String, Value>, key: &str) -> String {
    map.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

#[cfg(test)]
mod tests {
    use chrono::Utc;

    use super::*;
    use crate::{driver::TargetEnvironmentMeta, model::DriverKind};

    fn sample_nft_json(
        packets: u64,
        handle: u64,
        quick_block_ip: Option<&str>,
        docker_rule: bool,
    ) -> String {
        let mut items = vec![
            serde_json::json!({"metainfo": {"version": "1.0.6", "json_schema_version": 1}}),
            serde_json::json!({"table": {"family": "inet", "name": "netmonitor_fw", "handle": 1}}),
            serde_json::json!({"chain": {"family": "inet", "table": "netmonitor_fw", "name": "input", "type": "filter", "hook": "input", "prio": 0, "policy": "drop", "handle": 2}}),
            serde_json::json!({"set": {
                "family": "inet", "table": "netmonitor_fw", "name": "nm_quick_block_in_v4",
                "type": "ipv4_addr",
                "elem": quick_block_ip.map(|ip| vec![serde_json::json!({"elem": {"val": ip, "timeout": 3600}})]).unwrap_or_default()
            }}),
            serde_json::json!({"rule": {
                "family": "inet", "table": "netmonitor_fw", "chain": "input", "handle": handle,
                "comment": "nm:11111111-0000-4000-8000-000000000001",
                "expr": [
                    {"match": {"op": "==", "left": {"payload": {"protocol": "tcp", "field": "dport"}}, "right": 443}},
                    {"counter": {"packets": packets, "bytes": packets * 128}},
                    {"accept": null}
                ]
            }}),
        ];
        if docker_rule {
            items.push(serde_json::json!({"table": {"family": "ip", "name": "docker-bridges", "handle": 99}}));
            items.push(serde_json::json!({"rule": {
                "family": "ip", "table": "docker-bridges", "chain": "filter-FORWARD", "handle": 100,
                "expr": [{"accept": null}]
            }}));
        }
        serde_json::json!({"nftables": items}).to_string()
    }

    #[test]
    fn state_hash_ignora_contadores_handles_quick_blocks_e_docker() {
        let doc1 = parse_nft_json(&sample_nft_json(10, 5, None, false)).expect("doc1");
        let doc2 =
            parse_nft_json(&sample_nft_json(9_999, 88, Some("203.0.113.50"), true)).expect("doc2");

        assert_eq!(
            compute_managed_state_hash(&doc1),
            compute_managed_state_hash(&doc2),
            "contadores, handles, quick-blocks e tabelas Docker não podem causar falso drift"
        );
    }

    #[test]
    fn extrai_contadores_e_portas_expostas_e_classifica_docker() {
        let raw = RawObservedSnapshot {
            captured_at: Utc::now(),
            driver: DriverKind::DebianNftables,
            payload: sample_nft_json(42, 7, None, true),
            auxiliary: BTreeMap::new(),
            environment: TargetEnvironmentMeta {
                ipv6_enabled: true,
                ..Default::default()
            },
        };
        let obs = parse_observed_snapshot(&raw).expect("observed");
        assert_eq!(obs.rule_counters.len(), 1);
        assert_eq!(obs.rule_counters[0].packets, 42);
        assert_eq!(
            obs.rule_counters[0].rule_id,
            "11111111-0000-4000-8000-000000000001"
        );
        assert!(obs.exposed_wan_ports.iter().any(|p| p.port == 443));
        assert!(obs.unmanaged_detected.iter().any(|u| u.manager == "docker"));
    }
}
