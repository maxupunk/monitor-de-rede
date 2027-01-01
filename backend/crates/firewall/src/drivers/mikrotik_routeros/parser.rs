//! Parser puro de saída `print terse without-paging` do MikroTik RouterOS.
//!
//! Interpreta a coleta única delimitada (`===SECTION===`) em estado estruturado,
//! extrai contadores por regra, detecta FastTrack, IPv6 desabilitado, versão
//! legada v6, regras manuais não gerenciadas, portas WAN expostas e calcula o
//! `stateHash` determinístico da superfície gerenciada (`comment~"^nm:"`).

use std::{
    collections::{BTreeMap, BTreeSet},
    net::IpAddr,
};

use netmonitor_core::shared::crypto::sha256_hex;
use serde::Serialize;
use uuid::Uuid;

use crate::{
    driver::{
        DiagnosticSeverity, DriftDiff, DriverDiagnostic, DriverDiagnosticCode, ExposedPort,
        ObservedState, RawObservedSnapshot, RuleCounter, TargetEnvironmentMeta,
        UnmanagedFirewallInfo,
    },
    model::{
        AddressEntry, AddressGroup, AddressMatch, AddressMatchKind, CanonicalRuleset,
        DefaultPolicies, FirewallRule, FirewallZone, IpFamily, LogOptions, ManagementGuard,
        NatKind, NatRule, PolicyAction, PortSpec, Protocol, RejectWith, RuleAction, RuleDirection,
        RuleOrigin, ServiceEntry, ServiceMatch, ServiceMatchKind, ZoneRole,
    },
};

use super::{
    helpers::{parse_routeros_version, parse_terse_entry, sanitize_slug, TerseEntry},
    MGMT_GUARD_LIST, QUICK_BLOCK_EGRESS_LIST, QUICK_BLOCK_INGRESS_LIST,
};

/// Comando único somente-leitura executado no `inspect` (RouterOS v6 e v7).
/// Usa `print stats terse without-paging` nas tabelas de firewall para incluir `bytes=`/`packets=`.
pub const INSPECT_COMMAND: &str = concat!(
    ":put \"===VERSION===\"; :put [/system resource get version]; ",
    ":put \"===IPV6_SETTINGS===\"; :do { /ipv6 settings print without-paging } on-error={ :put \"disabled\" }; ",
    ":put \"===IFACES===\"; /interface print terse without-paging; ",
    ":put \"===IFACE_LISTS===\"; /interface list print terse without-paging; ",
    ":put \"===IFACE_MEMBERS===\"; /interface list member print terse without-paging; ",
    ":put \"===IP_FILTER===\"; /ip firewall filter print stats terse without-paging; ",
    ":put \"===IP_NAT===\"; /ip firewall nat print stats terse without-paging; ",
    ":put \"===IP_RAW===\"; /ip firewall raw print stats terse without-paging; ",
    ":put \"===IP_MANGLE===\"; /ip firewall mangle print stats terse without-paging; ",
    ":put \"===IP_ADDRLIST===\"; /ip firewall address-list print terse without-paging; ",
    ":put \"===IPV6_FILTER===\"; :do { /ipv6 firewall filter print stats terse without-paging } on-error={}; ",
    ":put \"===IPV6_NAT===\"; :do { /ipv6 firewall nat print stats terse without-paging } on-error={}; ",
    ":put \"===IPV6_RAW===\"; :do { /ipv6 firewall raw print stats terse without-paging } on-error={}; ",
    ":put \"===IPV6_MANGLE===\"; :do { /ipv6 firewall mangle print stats terse without-paging } on-error={}; ",
    ":put \"===IPV6_ADDRLIST===\"; :do { /ipv6 firewall address-list print terse without-paging } on-error={}; ",
    ":put \"===SCHEDULERS===\"; /system scheduler print terse without-paging where name~\"^nm-fw-wd-\""
);

/// Snapshot estruturado extraído de [`INSPECT_COMMAND`].
#[derive(Debug, Clone, Default)]
pub struct ParsedRouterOsSnapshot {
    pub version_raw: String,
    pub version: Option<(u32, u32)>,
    pub ipv6_enabled: bool,
    pub interfaces: Vec<String>,
    pub iface_lists: Vec<TerseEntry>,
    pub iface_members: Vec<TerseEntry>,
    pub ip_filter: Vec<TerseEntry>,
    pub ip_nat: Vec<TerseEntry>,
    pub ip_raw: Vec<TerseEntry>,
    pub ip_mangle: Vec<TerseEntry>,
    pub ip_addrlist: Vec<TerseEntry>,
    pub ipv6_filter: Vec<TerseEntry>,
    pub ipv6_nat: Vec<TerseEntry>,
    pub ipv6_raw: Vec<TerseEntry>,
    pub ipv6_mangle: Vec<TerseEntry>,
    pub ipv6_addrlist: Vec<TerseEntry>,
    pub pending_watchdogs: Vec<TerseEntry>,
}

/// Divide a saída delimitada por `===SECTION===` em seções estruturadas.
#[must_use]
pub fn parse_raw_sections(raw: &str) -> ParsedRouterOsSnapshot {
    let mut sections = BTreeMap::<String, Vec<&str>>::new();
    let mut current: Option<String> = None;

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("===") && trimmed.ends_with("===") && trimmed.len() > 6 {
            let name = trimmed[3..trimmed.len() - 3].to_ascii_uppercase();
            current = Some(name.clone());
            sections.entry(name).or_default();
            continue;
        }
        if let Some(sec) = &current {
            sections.entry(sec.clone()).or_default().push(line);
        }
    }

    let parse_entries = |key: &str| -> Vec<TerseEntry> {
        sections
            .get(key)
            .map(|lines| {
                lines
                    .iter()
                    .filter_map(|line| parse_terse_entry(line))
                    .collect()
            })
            .unwrap_or_default()
    };

    let version_raw = sections
        .get("VERSION")
        .and_then(|lines| lines.iter().find(|l| !l.trim().is_empty()))
        .map(|l| l.trim().to_owned())
        .unwrap_or_default();
    let version = parse_routeros_version(&version_raw);

    let ipv6_text = sections
        .get("IPV6_SETTINGS")
        .map(|l| l.join("\n").to_ascii_lowercase())
        .unwrap_or_default();
    let ipv6_enabled = !ipv6_text.contains("disable-ipv6: yes")
        && !ipv6_text.contains("disable-ipv6=yes")
        && ipv6_text.trim() != "disabled";

    let interfaces = parse_entries("IFACES")
        .into_iter()
        .filter_map(|e| e.get("name").map(str::to_owned))
        .collect();

    ParsedRouterOsSnapshot {
        version_raw,
        version,
        ipv6_enabled,
        interfaces,
        iface_lists: parse_entries("IFACE_LISTS"),
        iface_members: parse_entries("IFACE_MEMBERS"),
        ip_filter: parse_entries("IP_FILTER"),
        ip_nat: parse_entries("IP_NAT"),
        ip_raw: parse_entries("IP_RAW"),
        ip_mangle: parse_entries("IP_MANGLE"),
        ip_addrlist: parse_entries("IP_ADDRLIST"),
        ipv6_filter: parse_entries("IPV6_FILTER"),
        ipv6_nat: parse_entries("IPV6_NAT"),
        ipv6_raw: parse_entries("IPV6_RAW"),
        ipv6_mangle: parse_entries("IPV6_MANGLE"),
        ipv6_addrlist: parse_entries("IPV6_ADDRLIST"),
        pending_watchdogs: parse_entries("SCHEDULERS"),
    }
}

/// Representação normalizada de um item gerenciado para cálculo determinístico de `stateHash`.
///
/// Exclui propositalmente campos voláteis (`.id`, `bytes`, `packets`, `creation-time`,
/// `timeout`, flags dinâmicas `D`), listas de quick-block e regras manuais sem `nm:`.
#[derive(Serialize)]
struct NormalizedEntry {
    table: &'static str,
    disabled: bool,
    fields: BTreeMap<String, String>,
}

const VOLATILE_FIELDS: [&str; 7] = [
    "bytes",
    "packets",
    "creation-time",
    "timeout",
    "dynamic",
    "invalid",
    ".id",
];

fn normalize_managed_entries(
    table: &'static str,
    entries: &[TerseEntry],
    skip_quick_block_lists: bool,
) -> Vec<NormalizedEntry> {
    entries
        .iter()
        .filter(|e| e.is_netmonitor_managed() && !e.is_dynamic())
        .filter(|e| {
            if !skip_quick_block_lists {
                return true;
            }
            !matches!(
                e.get("list"),
                Some(QUICK_BLOCK_INGRESS_LIST | QUICK_BLOCK_EGRESS_LIST)
            )
        })
        .map(|e| {
            let mut fields = BTreeMap::new();
            for (k, v) in &e.fields {
                if !VOLATILE_FIELDS.contains(&k.as_str()) {
                    fields.insert(k.clone(), v.clone());
                }
            }
            NormalizedEntry {
                table,
                disabled: e.is_disabled(),
                fields,
            }
        })
        .collect()
}

/// Calcula o SHA-256 determinístico da superfície gerenciada (`comment~"^nm:"`) no RouterOS.
#[must_use]
pub fn compute_managed_state_hash(parsed: &ParsedRouterOsSnapshot) -> String {
    let mut all = Vec::new();
    all.extend(normalize_managed_entries(
        "iface_list",
        &parsed.iface_lists,
        false,
    ));
    all.extend(normalize_managed_entries(
        "iface_member",
        &parsed.iface_members,
        false,
    ));
    all.extend(normalize_managed_entries(
        "ip_addrlist",
        &parsed.ip_addrlist,
        true,
    ));
    all.extend(normalize_managed_entries(
        "ipv6_addrlist",
        &parsed.ipv6_addrlist,
        true,
    ));
    all.extend(normalize_managed_entries("ip_raw", &parsed.ip_raw, false));
    all.extend(normalize_managed_entries(
        "ipv6_raw",
        &parsed.ipv6_raw,
        false,
    ));
    all.extend(normalize_managed_entries(
        "ip_filter",
        &parsed.ip_filter,
        false,
    ));
    all.extend(normalize_managed_entries(
        "ipv6_filter",
        &parsed.ipv6_filter,
        false,
    ));
    all.extend(normalize_managed_entries("ip_nat", &parsed.ip_nat, false));
    all.extend(normalize_managed_entries(
        "ipv6_nat",
        &parsed.ipv6_nat,
        false,
    ));
    all.extend(normalize_managed_entries(
        "ip_mangle",
        &parsed.ip_mangle,
        false,
    ));
    all.extend(normalize_managed_entries(
        "ipv6_mangle",
        &parsed.ipv6_mangle,
        false,
    ));

    crate::driver::hash::canonical_sha256(&all)
}

/// Enriquece [`TargetEnvironmentMeta`] com metadados observados do snapshot.
#[must_use]
pub fn build_environment_meta(
    base: &TargetEnvironmentMeta,
    parsed: &ParsedRouterOsSnapshot,
) -> TargetEnvironmentMeta {
    let mut meta = base.clone();
    if !parsed.version_raw.is_empty() {
        meta.os_version = Some(format!("RouterOS {}", parsed.version_raw));
        meta.firewall_backend_version = Some(parsed.version_raw.clone());
    }
    if let Some((major, minor)) = parsed.version {
        meta.routeros_major = Some(major);
        meta.routeros_minor = Some(minor);
    }
    if !parsed.interfaces.is_empty() {
        meta.interfaces.clone_from(&parsed.interfaces);
    }
    meta.wireguard_interfaces = parsed
        .interfaces
        .iter()
        .filter(|name| name.to_ascii_lowercase().starts_with("wg"))
        .cloned()
        .collect();
    meta.ipv6_enabled = parsed.ipv6_enabled;
    meta.fasttrack_detected = has_active_fasttrack(parsed);
    meta
}

/// Verifica se existe regra ativa `action=fasttrack-connection` em `/ip/firewall/filter`.
#[must_use]
pub fn has_active_fasttrack(parsed: &ParsedRouterOsSnapshot) -> bool {
    parsed.ip_filter.iter().any(|e| {
        !e.is_disabled()
            && e.get("action")
                .is_some_and(|a| a.eq_ignore_ascii_case("fasttrack-connection"))
    })
}

/// Extrai contadores (`bytes`/`packets`) das regras gerenciadas pelo NetMonitor,
/// agregando sub-regras expandidas (`:0`, `:1`) sob o mesmo `rule_id`.
#[must_use]
pub fn extract_rule_counters(parsed: &ParsedRouterOsSnapshot) -> Vec<RuleCounter> {
    let mut totals = BTreeMap::<String, (u64, u64)>::new();
    let all_tables = parsed
        .ip_filter
        .iter()
        .chain(parsed.ip_nat.iter())
        .chain(parsed.ip_raw.iter())
        .chain(parsed.ip_mangle.iter())
        .chain(parsed.ipv6_filter.iter())
        .chain(parsed.ipv6_nat.iter())
        .chain(parsed.ipv6_raw.iter())
        .chain(parsed.ipv6_mangle.iter());

    for entry in all_tables {
        let Some(comment) = entry.comment() else {
            continue;
        };
        let Some(rule_id) = extract_counter_rule_id(comment) else {
            continue;
        };
        let packets = entry
            .get("packets")
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0);
        let bytes = entry
            .get("bytes")
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0);
        let acc = totals.entry(rule_id).or_insert((0, 0));
        acc.0 = acc.0.saturating_add(packets);
        acc.1 = acc.1.saturating_add(bytes);
    }
    totals
        .into_iter()
        .map(|(rule_id, (packets, bytes))| RuleCounter {
            rule_id,
            packets,
            bytes,
        })
        .collect()
}

fn extract_counter_rule_id(comment: &str) -> Option<String> {
    let rest = comment.strip_prefix("nm:")?;
    // Ignora regras auxiliares de log (`nm:log:<uuid>`) para não duplicar contagem.
    if rest.starts_with("log:") {
        return None;
    }
    let token = rest.split_whitespace().next().unwrap_or(rest);
    let body = token.strip_prefix("nat:").unwrap_or(token);
    // Usa `.get(..36)` para evitar panic quando o byte 36 cai no meio de caractere UTF-8,
    // e extrai o UUID base removendo sufixos de expansão (`:0`, `:1`).
    if let Some(prefix) = body.get(..36) {
        if Uuid::parse_str(prefix).is_ok() {
            return Some(prefix.to_owned());
        }
    }
    Some(body.to_owned())
}

/// Identifica portas `accept` ou `dst-nat` expostas a partir de zonas WAN (ou sem filtro de origem).
#[must_use]
pub fn extract_exposed_wan_ports(
    parsed: &ParsedRouterOsSnapshot,
    wan_lists: &BTreeSet<String>,
) -> Vec<ExposedPort> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::<(String, u16, Option<String>)>::new();

    for entry in parsed.ip_filter.iter().chain(parsed.ipv6_filter.iter()) {
        if entry.is_disabled() || entry.is_dynamic() {
            continue;
        }
        let chain = entry.get("chain").unwrap_or_default();
        let action = entry.get("action").unwrap_or_default();
        if !chain.eq_ignore_ascii_case("input") || !action.eq_ignore_ascii_case("accept") {
            continue;
        }
        // Regras apenas para `established,related` não expõem serviço novo.
        if entry
            .get("connection-state")
            .is_some_and(|cs| cs.contains("established"))
        {
            continue;
        }
        let in_list = entry.get("in-interface-list");
        let is_wan_or_any = match in_list {
            None => entry.get("in-interface").is_none(),
            Some(list) => {
                wan_lists.contains(&list.to_ascii_lowercase())
                    || list.to_ascii_lowercase().contains("wan")
            }
        };
        if !is_wan_or_any {
            continue;
        }
        let Some(proto) = entry.get("protocol").and_then(parse_protocol) else {
            continue;
        };
        let Some(ports_raw) = entry.get("dst-port") else {
            continue;
        };
        let rule_id = entry.comment().and_then(extract_counter_rule_id);
        let zone = in_list.map(str::to_owned);
        for port in expand_port_numbers(ports_raw) {
            let key = (format!("{proto:?}"), port, zone.clone());
            if seen.insert(key) {
                out.push(ExposedPort {
                    proto,
                    port,
                    zone: zone.clone(),
                    rule_id: rule_id.clone(),
                });
            }
        }
    }

    for entry in parsed.ip_nat.iter().chain(parsed.ipv6_nat.iter()) {
        if entry.is_disabled() || entry.is_dynamic() {
            continue;
        }
        if !entry
            .get("chain")
            .is_some_and(|c| c.eq_ignore_ascii_case("dstnat"))
            || !entry
                .get("action")
                .is_some_and(|a| a.eq_ignore_ascii_case("dst-nat"))
        {
            continue;
        }
        let Some(proto) = entry.get("protocol").and_then(parse_protocol) else {
            continue;
        };
        let Some(ports_raw) = entry.get("dst-port") else {
            continue;
        };
        let zone = entry.get("in-interface-list").map(str::to_owned);
        let rule_id = entry.comment().and_then(extract_counter_rule_id);
        for port in expand_port_numbers(ports_raw) {
            let key = (format!("{proto:?}"), port, zone.clone());
            if seen.insert(key) {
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

fn expand_port_numbers(raw: &str) -> Vec<u16> {
    let mut ports = Vec::new();
    for token in raw.split(',') {
        let t = token.trim();
        if let Ok(port) = t.parse::<u16>() {
            ports.push(port);
        } else if let Some((start, _end)) = t.split_once('-') {
            if let Ok(port) = start.trim().parse::<u16>() {
                ports.push(port);
            }
        }
    }
    ports
}

/// Converte [`RawObservedSnapshot`] do MikroTik em [`ObservedState`] canônico.
#[must_use]
pub fn parse_observed_snapshot(raw: &RawObservedSnapshot) -> ObservedState {
    let parsed = parse_raw_sections(&raw.payload);
    let state_hash = compute_managed_state_hash(&parsed);
    let mut diagnostics = Vec::new();
    let mut unmanaged_detected = Vec::new();

    if let Some((major, minor)) = parsed.version {
        if major < 7 || (major == 7 && minor < 12) {
            diagnostics.push(DriverDiagnostic {
                code: DriverDiagnosticCode::RouterosLegacyV6Limited,
                severity: DiagnosticSeverity::Warning,
                item_id: None,
                field: None,
                message: format!(
                    "RouterOS {major}.{minor} detectado: recursos avançados (chave ed25519 dedicada e NAT IPv6) exigem RouterOS 7.12+."
                ),
                fallback_behavior: Some(
                    "Operação sob demanda disponível; recomenda-se atualizar para RouterOS 7.12+."
                        .to_owned(),
                ),
            });
        }
    }

    if has_active_fasttrack(&parsed) {
        diagnostics.push(DriverDiagnostic {
            code: DriverDiagnosticCode::RouterosFasttrackDetected,
            severity: DiagnosticSeverity::Warning,
            item_id: None,
            field: None,
            message: "Regra fasttrack-connection ativa detectada: fluxos acelerados pulam contadores de regras subsequentes e mangle.".to_owned(),
            fallback_behavior: Some(
                "Regra FastTrack preservada; contadores podem refletir apenas pacotes fora do FastTrack.".to_owned(),
            ),
        });
    }

    if !parsed.ipv6_enabled {
        diagnostics.push(DriverDiagnostic {
            code: DriverDiagnosticCode::RouterosIpv6Disabled,
            severity: DiagnosticSeverity::Warning,
            item_id: None,
            field: None,
            message: "IPv6 está desabilitado no RouterOS (/ipv6/settings disable-ipv6=yes)."
                .to_owned(),
            fallback_behavior: Some(
                "Regras exclusivas de IPv6 serão omitidas até o IPv6 ser habilitado no roteador."
                    .to_owned(),
            ),
        });
    }

    let unmanaged_filter_count = parsed
        .ip_filter
        .iter()
        .chain(parsed.ip_nat.iter())
        .chain(parsed.ipv6_filter.iter())
        .filter(|e| !e.is_dynamic() && !e.is_netmonitor_managed())
        .count();
    if unmanaged_filter_count > 0 {
        let count_u32 = u32::try_from(unmanaged_filter_count).unwrap_or(u32::MAX);
        unmanaged_detected.push(UnmanagedFirewallInfo {
            manager: "mikrotik_manual".to_owned(),
            active: true,
            summary: format!(
                "{count_u32} regra(s) manual(is) do RouterOS/Winbox fora do escopo gerenciado (comment nm:*)."
            ),
            rules_count: count_u32,
        });
        diagnostics.push(DriverDiagnostic {
            code: DriverDiagnosticCode::MikrotikUnmanagedRulesPresent,
            severity: DiagnosticSeverity::Info,
            item_id: None,
            field: None,
            message: format!(
                "Encontradas {count_u32} regra(s) manual(is) no RouterOS; o NetMonitor gerencia apenas itens com comment \"nm:*\" e preserva o restante."
            ),
            fallback_behavior: Some(
                "Use a importação assistida para adotar regras existentes quando desejar.".to_owned(),
            ),
        });
    }

    let (canonical, wan_lists) = reconstruct_canonical(&parsed, false);
    let rule_counters = extract_rule_counters(&parsed);
    let exposed_wan_ports = extract_exposed_wan_ports(&parsed, &wan_lists);

    ObservedState {
        captured_at: raw.captured_at,
        state_hash,
        unmanaged_detected,
        canonical,
        raw_snapshot: raw.payload.clone(),
        rule_counters,
        exposed_wan_ports,
        drift_diff: DriftDiff::default(),
        diagnostics,
    }
}

/// Reconstrói um [`CanonicalRuleset`] a partir do snapshot RouterOS.
///
/// Quando `include_unmanaged == false`, reconstrói apenas a superfície `nm:*`
/// (mais zonas/listas referenciadas). Quando `true`, inclui também regras
/// manuais traduzíveis (usado na importação assistida).
#[must_use]
pub fn reconstruct_canonical(
    parsed: &ParsedRouterOsSnapshot,
    include_unmanaged: bool,
) -> (CanonicalRuleset, BTreeSet<String>) {
    let mut members_by_list = BTreeMap::<String, Vec<String>>::new();
    for member in &parsed.iface_members {
        if member.is_disabled() {
            continue;
        }
        if let (Some(list), Some(iface)) = (member.get("list"), member.get("interface")) {
            members_by_list
                .entry(list.to_owned())
                .or_default()
                .push(iface.to_owned());
        }
    }

    let mut zones = Vec::new();
    let mut wan_lists = BTreeSet::new();
    let mut seen_zone_ids = BTreeSet::new();

    for list in &parsed.iface_lists {
        let Some(name) = list.get("name") else {
            continue;
        };
        if !include_unmanaged && !list.is_netmonitor_managed() {
            if name.to_ascii_lowercase().contains("wan") {
                wan_lists.insert(name.to_ascii_lowercase());
            }
            continue;
        }
        let id = name
            .strip_prefix("nm-z-")
            .map(str::to_owned)
            .unwrap_or_else(|| sanitize_slug(name));
        if !seen_zone_ids.insert(id.clone()) {
            continue;
        }
        let role = infer_zone_role(&id);
        if role == ZoneRole::Wan {
            wan_lists.insert(name.to_ascii_lowercase());
        }
        let interfaces = members_by_list.remove(name).unwrap_or_default();
        let masquerade = parsed.ip_nat.iter().any(|n| {
            !n.is_disabled()
                && n.get("action")
                    .is_some_and(|a| a.eq_ignore_ascii_case("masquerade"))
                && n.get("out-interface-list")
                    .is_some_and(|ol| ol.eq_ignore_ascii_case(name))
        });
        let mss_clamping = parsed.ip_mangle.iter().any(|m| {
            !m.is_disabled()
                && m.get("action")
                    .is_some_and(|a| a.eq_ignore_ascii_case("change-mss"))
                && m.get("out-interface-list")
                    .is_some_and(|ol| ol.eq_ignore_ascii_case(name))
        });
        zones.push(FirewallZone {
            id,
            name: name.to_owned(),
            interfaces,
            logical_networks: vec![name.to_owned()],
            subnets: Vec::new(),
            input: PolicyAction::Drop,
            output: PolicyAction::Accept,
            forward: PolicyAction::Drop,
            masquerade,
            mss_clamping,
            role,
        });
    }

    let mut groups_map = BTreeMap::<String, Vec<AddressEntry>>::new();
    let mut mgmt_cidrs = Vec::new();
    for entry in parsed.ip_addrlist.iter().chain(parsed.ipv6_addrlist.iter()) {
        if entry.is_disabled() || entry.is_dynamic() {
            continue;
        }
        let (Some(list), Some(addr_raw)) = (entry.get("list"), entry.get("address")) else {
            continue;
        };
        if matches!(list, QUICK_BLOCK_INGRESS_LIST | QUICK_BLOCK_EGRESS_LIST) {
            continue;
        }
        if list == MGMT_GUARD_LIST {
            mgmt_cidrs.push(addr_raw.to_owned());
            continue;
        }
        if !include_unmanaged && !entry.is_netmonitor_managed() {
            continue;
        }
        let group_id = list
            .strip_prefix("nm-grp-")
            .map(str::to_owned)
            .unwrap_or_else(|| sanitize_slug(list));
        if let Some(parsed_entry) = parse_address_entry(addr_raw) {
            groups_map.entry(group_id).or_default().push(parsed_entry);
        }
    }

    let address_groups: Vec<AddressGroup> = groups_map
        .into_iter()
        .map(|(id, entries)| AddressGroup {
            name: id.clone(),
            id,
            description: None,
            entries,
            is_dynamic_blocklist: false,
        })
        .collect();

    let mut rules = Vec::new();
    let mut defaults = DefaultPolicies {
        ipv6_enabled: parsed.ipv6_enabled,
        ..DefaultPolicies::default()
    };

    for (idx, entry) in parsed
        .ip_filter
        .iter()
        .map(|e| (IpFamily::Ipv4, e))
        .chain(parsed.ipv6_filter.iter().map(|e| (IpFamily::Ipv6, e)))
        .enumerate()
    {
        if entry.1.is_dynamic() {
            continue;
        }
        let is_managed = entry.1.is_netmonitor_managed();
        if !include_unmanaged && !is_managed {
            continue;
        }
        if let Some(comment) = entry.1.comment() {
            if comment.starts_with("nm:guard:") || comment.starts_with("nm:log:") {
                continue;
            }
            if comment == "nm:default:input" {
                if let Some(pa) = entry.1.get("action").and_then(parse_policy_action) {
                    defaults.input = pa;
                }
                continue;
            }
            if comment == "nm:default:forward" {
                if let Some(pa) = entry.1.get("action").and_then(parse_policy_action) {
                    defaults.forward = pa;
                }
                continue;
            }
            if comment == "nm:default:output" {
                if let Some(pa) = entry.1.get("action").and_then(parse_policy_action) {
                    defaults.output = pa;
                }
                continue;
            }
            if comment.starts_with("nm:default:")
                || comment.starts_with("nm:zone:")
                || comment.starts_with("nm:fwd_nat:")
                || comment.starts_with("nm:fwd:")
            {
                continue;
            }
        }
        if let Some(rule) = terse_to_firewall_rule(entry.1, entry.0, idx) {
            rules.push(rule);
        }
    }

    let mut nat_rules = Vec::new();
    for (idx, entry) in parsed
        .ip_nat
        .iter()
        .chain(parsed.ipv6_nat.iter())
        .enumerate()
    {
        if entry.is_dynamic() {
            continue;
        }
        if !include_unmanaged && !entry.is_netmonitor_managed() {
            continue;
        }
        if entry
            .comment()
            .is_some_and(|c| c.starts_with("nm:zone:") || c.starts_with("nm:hairpin:"))
        {
            continue;
        }
        if let Some(nat) = terse_to_nat_rule(entry, idx) {
            nat_rules.push(nat);
        }
    }

    let management_guard = ManagementGuard {
        enabled: true,
        preserve_ssh_ports: vec![22],
        preserve_management_cidrs: mgmt_cidrs,
        preserve_agent_egress: false,
        preserve_established: true,
    };

    let ruleset = CanonicalRuleset {
        defaults,
        zones,
        zone_forwardings: Vec::new(),
        address_groups,
        service_groups: Vec::new(),
        rules,
        nat_rules,
        management_guard,
        ..CanonicalRuleset::default()
    };

    (ruleset, wan_lists)
}

/// Converte uma entrada `terse` de `/ip/firewall/filter` para [`FirewallRule`], se traduzível.
#[must_use]
pub fn terse_to_firewall_rule(
    entry: &TerseEntry,
    family: IpFamily,
    order_index: usize,
) -> Option<FirewallRule> {
    let direction = match entry.get("chain")?.to_ascii_lowercase().as_str() {
        "input" => RuleDirection::Input,
        "output" => RuleDirection::Output,
        "forward" => RuleDirection::Forward,
        _ => return None,
    };
    let action = match entry.get("action")?.to_ascii_lowercase().as_str() {
        "accept" => RuleAction::Accept,
        "drop" => RuleAction::Drop,
        "reject" => {
            let with = entry.get("reject-with").and_then(|rw| match rw {
                "tcp-reset" => Some(RejectWith::TcpReset),
                "icmp-admin-prohibited" => Some(RejectWith::IcmpAdminProhibited),
                "icmp-host-unreachable" | "icmp-address-unreachable" => {
                    Some(RejectWith::IcmpHostUnreachable)
                }
                "icmp-port-unreachable" => Some(RejectWith::IcmpPortUnreachable),
                _ => None,
            });
            RuleAction::Reject { with }
        }
        _ => return None,
    };

    let comment = entry.comment().unwrap_or_default();
    let id = extract_uuid_from_comment(comment)
        .unwrap_or_else(|| deterministic_uuid(&format!("rule:{order_index}:{}", entry.raw_line)));
    let name = if comment.is_empty() {
        format!("Regra importada #{}", order_index + 1)
    } else {
        comment.to_owned()
    };

    let src_zone = entry
        .get("in-interface-list")
        .map(|s| s.strip_prefix("nm-z-").unwrap_or(s).to_owned());
    let dest_zone = entry
        .get("out-interface-list")
        .map(|s| s.strip_prefix("nm-z-").unwrap_or(s).to_owned());

    let src = parse_terse_addr_match(
        entry.get("src-address"),
        entry.get("src-address-list"),
        entry.get("src-mac-address"),
    );
    let dest = parse_terse_addr_match(
        entry.get("dst-address"),
        entry.get("dst-address-list"),
        None,
    );
    let service = parse_terse_service_match(entry.get("protocol"), entry.get("dst-port"));

    let log = LogOptions {
        enabled: entry.is_yes("log"),
        prefix: entry.get("log-prefix").map(str::to_owned),
        rate_limit_per_min: None,
    };

    let origin = if entry.is_netmonitor_managed() {
        RuleOrigin::Manual
    } else {
        RuleOrigin::Imported
    };

    Some(FirewallRule {
        id,
        name,
        description: None,
        enabled: !entry.is_disabled(),
        priority: i32::try_from(order_index * 10).unwrap_or(1000),
        direction,
        family,
        src_zone,
        dest_zone,
        src,
        dest,
        service,
        action,
        rate_limit: None,
        log,
        schedule: None,
        expires_at: None,
        origin,
        counter_enabled: true,
    })
}

/// Converte uma entrada `terse` de `/ip/firewall/nat` para [`NatRule`], se traduzível.
#[must_use]
pub fn terse_to_nat_rule(entry: &TerseEntry, order_index: usize) -> Option<NatRule> {
    let chain = entry.get("chain")?.to_ascii_lowercase();
    let action = entry.get("action")?.to_ascii_lowercase();
    let comment = entry.comment().unwrap_or_default();
    let id = extract_uuid_from_comment(comment)
        .unwrap_or_else(|| deterministic_uuid(&format!("nat:{order_index}:{}", entry.raw_line)));
    let name = if comment.is_empty() {
        format!("NAT importado #{}", order_index + 1)
    } else {
        comment.to_owned()
    };

    let nat = match (chain.as_str(), action.as_str()) {
        ("dstnat", "dst-nat") => {
            let internal_ip = entry.get("to-addresses")?.parse::<IpAddr>().ok()?;
            let proto = entry
                .get("protocol")
                .and_then(parse_protocol)
                .unwrap_or(Protocol::Tcp);
            let external_port = entry
                .get("dst-port")
                .and_then(parse_port_spec)
                .unwrap_or(PortSpec::Single { port: 80 });
            let internal_port = entry.get("to-ports").and_then(parse_port_spec);
            let src_zone = entry
                .get("in-interface-list")
                .map(|s| s.strip_prefix("nm-z-").unwrap_or(s).to_owned())
                .unwrap_or_else(|| "wan".to_owned());
            NatKind::PortForward {
                src_zone,
                proto,
                external_port,
                internal_ip,
                internal_port,
                dest_zone: None,
                src_dip: entry.get("dst-address").map(str::to_owned),
                reflection: false,
                allowed_src: parse_terse_addr_match(
                    entry.get("src-address"),
                    entry.get("src-address-list"),
                    None,
                ),
            }
        }
        ("srcnat", "masquerade") => NatKind::Masquerade {
            out_zone: entry
                .get("out-interface-list")
                .map(|s| s.strip_prefix("nm-z-").unwrap_or(s).to_owned())
                .unwrap_or_else(|| "wan".to_owned()),
            src: parse_terse_addr_match(
                entry.get("src-address"),
                entry.get("src-address-list"),
                None,
            ),
        },
        ("srcnat", "src-nat") => NatKind::Snat {
            out_zone: entry
                .get("out-interface-list")
                .map(|s| s.strip_prefix("nm-z-").unwrap_or(s).to_owned())
                .unwrap_or_else(|| "wan".to_owned()),
            src: parse_terse_addr_match(
                entry.get("src-address"),
                entry.get("src-address-list"),
                None,
            ),
            to_ip: entry.get("to-addresses")?.parse::<IpAddr>().ok()?,
        },
        _ => return None,
    };

    Some(NatRule {
        id,
        name,
        enabled: !entry.is_disabled(),
        priority: i32::try_from(order_index * 10).unwrap_or(1000),
        nat,
        log: entry.is_yes("log"),
        counter_enabled: true,
    })
}

/// Compara dois [`CanonicalRuleset`] delegando ao diff canônico compartilhado (`crate::driver::diff`).
#[must_use]
pub fn compute_drift_diff(
    expected: &CanonicalRuleset,
    observed: &CanonicalRuleset,
    expected_hash: &str,
    observed_hash: &str,
) -> DriftDiff {
    crate::driver::diff::compute_drift_diff(expected, observed, expected_hash, observed_hash)
}

fn infer_zone_role(id: &str) -> ZoneRole {
    let lower = id.to_ascii_lowercase();
    if lower.contains("wan") {
        ZoneRole::Wan
    } else if lower.contains("lan") {
        ZoneRole::Lan
    } else if lower.contains("vpn") || lower.contains("wg") {
        ZoneRole::Vpn
    } else if lower.contains("dmz") {
        ZoneRole::Dmz
    } else if lower.contains("mgmt") || lower.contains("manage") {
        ZoneRole::Management
    } else {
        ZoneRole::Custom
    }
}

fn parse_policy_action(raw: &str) -> Option<PolicyAction> {
    match raw.to_ascii_lowercase().as_str() {
        "accept" => Some(PolicyAction::Accept),
        "drop" => Some(PolicyAction::Drop),
        "reject" => Some(PolicyAction::Reject),
        _ => None,
    }
}

fn parse_protocol(raw: &str) -> Option<Protocol> {
    match raw.trim_start_matches('!').to_ascii_lowercase().as_str() {
        "tcp" => Some(Protocol::Tcp),
        "udp" => Some(Protocol::Udp),
        "icmp" => Some(Protocol::Icmp),
        "icmpv6" => Some(Protocol::Icmpv6),
        "all" => Some(Protocol::Any),
        _ => None,
    }
}

fn parse_port_spec(raw: &str) -> Option<PortSpec> {
    let t = raw.trim().trim_start_matches('!');
    if let Some((a, b)) = t.split_once('-') {
        let start = a.trim().parse::<u16>().ok()?;
        let end = b.trim().parse::<u16>().ok()?;
        Some(PortSpec::Range { start, end })
    } else {
        let port = t.parse::<u16>().ok()?;
        Some(PortSpec::Single { port })
    }
}

fn parse_address_entry(raw: &str) -> Option<AddressEntry> {
    let trimmed = raw.trim().trim_start_matches('!');
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.contains('/') {
        return Some(AddressEntry::Cidr {
            cidr: trimmed.to_owned(),
        });
    }
    if let Some((start, end)) = trimmed.split_once('-') {
        if let (Ok(s), Ok(e)) = (start.trim().parse::<IpAddr>(), end.trim().parse::<IpAddr>()) {
            return Some(AddressEntry::Range { start: s, end: e });
        }
    }
    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        return Some(AddressEntry::Ip { ip });
    }
    Some(AddressEntry::Fqdn {
        hostname: trimmed.to_owned(),
    })
}

fn parse_terse_addr_match(
    addr: Option<&str>,
    list: Option<&str>,
    mac: Option<&str>,
) -> AddressMatch {
    if let Some(raw_list) = list {
        let (negate, clean) = strip_negation(raw_list);
        let group_id = clean.strip_prefix("nm-grp-").unwrap_or(clean).to_owned();
        return AddressMatch {
            match_kind: AddressMatchKind::GroupRef { group_id },
            negate,
        };
    }
    if let Some(raw_addr) = addr {
        let (negate, clean) = strip_negation(raw_addr);
        if let Some(entry) = parse_address_entry(clean) {
            return AddressMatch {
                match_kind: AddressMatchKind::Inline {
                    entries: vec![entry],
                },
                negate,
            };
        }
    }
    if let Some(raw_mac) = mac {
        let (negate, clean) = strip_negation(raw_mac);
        return AddressMatch {
            match_kind: AddressMatchKind::Inline {
                entries: vec![AddressEntry::Mac {
                    mac: clean.to_owned(),
                }],
            },
            negate,
        };
    }
    AddressMatch::default()
}

fn parse_terse_service_match(proto: Option<&str>, dst_port: Option<&str>) -> ServiceMatch {
    let Some(raw_proto) = proto else {
        return ServiceMatch::default();
    };
    let (negate, clean_proto) = strip_negation(raw_proto);
    let Some(protocol) = parse_protocol(clean_proto) else {
        return ServiceMatch::default();
    };
    let mut ports = Vec::new();
    let mut port_negate = false;
    if let Some(raw_ports) = dst_port {
        let (pn, clean_ports) = strip_negation(raw_ports);
        port_negate = pn;
        for part in clean_ports.split(',') {
            if let Some(spec) = parse_port_spec(part) {
                ports.push(spec);
            }
        }
    }
    ServiceMatch {
        match_kind: ServiceMatchKind::Inline {
            entries: vec![ServiceEntry {
                protocol,
                ports,
                icmp_types: Vec::new(),
            }],
        },
        negate: negate || port_negate,
    }
}

fn strip_negation(raw: &str) -> (bool, &str) {
    if let Some(rest) = raw.strip_prefix('!') {
        (true, rest)
    } else {
        (false, raw)
    }
}

fn extract_uuid_from_comment(comment: &str) -> Option<Uuid> {
    let rest = comment.strip_prefix("nm:")?;
    let body = rest.strip_prefix("nat:").unwrap_or(rest);
    let candidate = body.get(..36)?;
    Uuid::parse_str(candidate).ok()
}

/// Gera UUID v5-like determinístico (SHA-256) para regras importadas sem UUID prévio.
#[must_use]
pub fn deterministic_uuid(seed: &str) -> Uuid {
    let hex_hash = sha256_hex(seed);
    let bytes = hex::decode(&hex_hash[..32]).unwrap_or_else(|_| vec![0u8; 16]);
    let mut arr = [0u8; 16];
    arr.copy_from_slice(&bytes[..16]);
    // Marca versão 4 / variante RFC 4122 para validade estrutural.
    arr[6] = (arr[6] & 0x0f) | 0x40;
    arr[8] = (arr[8] & 0x3f) | 0x80;
    Uuid::from_bytes(arr)
}
