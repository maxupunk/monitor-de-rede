//! Parser puro de snapshots do OpenWrt (`uci -X show firewall`, `uci -X show network`,
//! `ubus call network.interface dump` e `nft -j list table inet fw4`).
//!
//! Sem E/S e sem relógio global: recebe [`RawObservedSnapshot`] e devolve
//! [`ObservedState`] pronto para detecção de drift, importação e alimentação de
//! contadores e `exposedWanPorts`.

use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;

use netmonitor_core::shared::errors::AppResult;
use serde_json::Value;

use crate::{
    driver::{
        DiagnosticSeverity, DriftDiff, DriverDiagnostic, DriverDiagnosticCode, ExposedPort,
        ObservedState, RawObservedSnapshot, RuleCounter, UnmanagedFirewallInfo,
    },
    model::{
        AddressEntry, AddressGroup, AddressMatch, AddressMatchKind, CanonicalRuleset,
        DefaultPolicies, FirewallRule, FirewallZone, IpFamily, LogOptions, ManagementGuard,
        NatKind, NatRule, PolicyAction, PortSpec, Protocol, RateLimit, RuleAction, RuleDirection,
        RuleOrigin, RuleSchedule, ServiceEntry, ServiceMatch, ServiceMatchKind, TimeUnit, Weekday,
        ZoneForwarding, ZoneRole, CANONICAL_SCHEMA_VERSION,
    },
};

use super::uci::{
    compute_managed_state_hash, deterministic_uuid, is_managed_section, is_quick_block_section,
    UciDocument, UciSection,
};

/// Chaves auxiliares dentro de `RawObservedSnapshot.auxiliary`.
pub const AUX_RELEASE: &str = "release";
pub const AUX_FW4_BINARIES: &str = "fw4_binaries";
pub const AUX_UCI_CHANGES: &str = "uci_changes";
pub const AUX_UCI_NETWORK: &str = "uci_network";
pub const AUX_NET_DUMP: &str = "net_dump";
pub const AUX_NFT_FW4: &str = "nft_fw4";
pub const AUX_PENDING_TX: &str = "pending_tx";

/// Interpreta a saída bruta de `uci -X show firewall` em [`UciDocument`]
/// preservando a ordem exata das seções e decodificando aspas simples escapadas.
#[must_use]
pub fn parse_uci_show(input: &str) -> UciDocument {
    let mut sections = Vec::<UciSection>::new();
    let mut index_by_id = BTreeMap::<String, usize>::new();

    for raw_line in input.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((lhs, rhs)) = line.split_once('=') else {
            continue;
        };
        let parts: Vec<&str> = lhs.split('.').collect();
        if parts.len() < 2 || parts[0] != "firewall" {
            continue;
        }

        let sec_id = parts[1].to_owned();
        if parts.len() == 2 {
            // Declaração de seção: `firewall.<sec>=<type>`
            let sec_type = unquote_single(rhs).unwrap_or_else(|| rhs.to_owned());
            let anonymous = sec_id.starts_with("cfg") || sec_id.starts_with('@');
            if let Some(&idx) = index_by_id.get(&sec_id) {
                sections[idx].section_type = sec_type;
            } else {
                let idx = sections.len();
                sections.push(UciSection::new(sec_id.clone(), sec_type, anonymous));
                index_by_id.insert(sec_id, idx);
            }
            continue;
        }

        let opt_name = parts[2].to_owned();
        let idx = if let Some(&idx) = index_by_id.get(&sec_id) {
            idx
        } else {
            let idx = sections.len();
            let anonymous = sec_id.starts_with("cfg") || sec_id.starts_with('@');
            sections.push(UciSection::new(sec_id.clone(), "unknown", anonymous));
            index_by_id.insert(sec_id, idx);
            idx
        };

        let parsed_values = split_uci_values(rhs);
        let section = &mut sections[idx];
        if parsed_values.len() > 1 || is_known_uci_list(&section.section_type, &opt_name) {
            section
                .lists
                .entry(opt_name)
                .or_default()
                .extend(parsed_values);
        } else if let Some(val) = parsed_values.into_iter().next() {
            // Se a mesma opção aparecer novamente, promove para lista.
            if let Some(prev) = section.options.remove(&opt_name) {
                section
                    .lists
                    .entry(opt_name)
                    .or_default()
                    .extend([prev, val]);
            } else if let Some(list) = section.lists.get_mut(&opt_name) {
                list.push(val);
            } else {
                section.options.insert(opt_name, val);
            }
        }
    }

    UciDocument { sections }
}

/// Decodifica um valor UCI único entre aspas simples (`'valor'`, com `'\''`).
fn unquote_single(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('\'') && trimmed.ends_with('\'') {
        let inner = &trimmed[1..trimmed.len() - 1];
        return Some(inner.replace("'\\''", "'"));
    }
    None
}

/// Separa uma lista UCI emitida por `uci show` (ex.: `'lan' 'wan'` ou `'10.0.0.0/24'`).
#[must_use]
pub fn split_uci_values(raw: &str) -> Vec<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if !trimmed.contains('\'') {
        return vec![trimmed.to_owned()];
    }

    let bytes = trimmed.as_bytes();
    let mut values = Vec::new();
    let mut i = 0;

    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        if bytes[i] == b'\'' {
            i += 1;
            let mut val = String::new();
            while i < bytes.len() {
                if bytes[i] == b'\'' {
                    // Verifica padrão POSIX `'\''` (aspas simples escapada).
                    if i + 3 < bytes.len()
                        && bytes[i + 1] == b'\\'
                        && bytes[i + 2] == b'\''
                        && bytes[i + 3] == b'\''
                    {
                        val.push('\'');
                        i += 4;
                        continue;
                    }
                    i += 1;
                    break;
                }
                let ch = trimmed[i..].chars().next().unwrap_or('\0');
                val.push(ch);
                i += ch.len_utf8();
            }
            values.push(val);
        } else {
            let start = i;
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            values.push(trimmed[start..i].to_owned());
        }
    }

    values
}

fn is_known_uci_list(sec_type: &str, opt: &str) -> bool {
    match sec_type {
        "zone" => matches!(opt, "network" | "device" | "subnet"),
        "ipset" => matches!(opt, "match" | "entry"),
        "rule" => matches!(
            opt,
            "proto" | "src_ip" | "dest_ip" | "src_mac" | "icmp_type"
        ),
        // Em `fw4`, `redirect` e `nat` usam `src_ip`/`dest_ip` escalares (`option`), não listas.
        "redirect" => matches!(opt, "proto" | "src_mac"),
        "nat" => matches!(opt, "proto"),
        _ => false,
    }
}

/// Extrai a lista ordenada e sem duplicatas de interfaces físicas/L3 observadas
/// em `ubus call network.interface dump` (complementada por `device`/`ports` de
/// `uci -X show network`), excluindo `lo`.
#[must_use]
pub fn extract_openwrt_interfaces(net_dump: &str, uci_network: &str) -> Vec<String> {
    let mut set = BTreeSet::<String>::new();
    if let Ok(root) = serde_json::from_str::<Value>(net_dump) {
        if let Some(interfaces) = root.get("interface").and_then(Value::as_array) {
            for iface in interfaces {
                for key in ["l3_device", "device"] {
                    if let Some(dev) = iface.get(key).and_then(Value::as_str).map(str::trim) {
                        if !dev.is_empty() && dev != "lo" {
                            set.insert(dev.to_owned());
                        }
                    }
                }
            }
        }
    }
    for raw_line in uci_network.lines() {
        let line = raw_line.trim();
        let Some((lhs, rhs)) = line.split_once('=') else {
            continue;
        };
        let parts: Vec<&str> = lhs.split('.').collect();
        if parts.len() == 3 && parts[0] == "network" && matches!(parts[2], "device" | "ports") {
            for val in split_uci_values(rhs) {
                let dev = val.trim();
                if !dev.is_empty() && dev != "lo" {
                    set.insert(dev.to_owned());
                }
            }
        }
    }
    set.into_iter().collect()
}

/// Extrai mapa `rede_logica -> l3_device (ou device)` do JSON de
/// `ubus call network.interface dump`.
#[must_use]
pub fn parse_network_interface_dump(ubus_json: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let Ok(root) = serde_json::from_str::<Value>(ubus_json) else {
        return map;
    };
    let Some(interfaces) = root.get("interface").and_then(Value::as_array) else {
        return map;
    };
    for iface in interfaces {
        let Some(name) = iface.get("interface").and_then(Value::as_str) else {
            continue;
        };
        let dev = iface
            .get("l3_device")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                iface
                    .get("device")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
            });
        if let Some(device) = dev {
            map.insert(name.to_owned(), device.to_owned());
        }
    }
    map
}

/// Extrai `DISTRIB_RELEASE` de `/etc/openwrt_release`.
#[must_use]
pub fn parse_openwrt_release(release_text: &str) -> Option<String> {
    for line in release_text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("DISTRIB_RELEASE=") {
            return Some(unquote_single(rest).unwrap_or_else(|| rest.trim_matches('"').to_owned()));
        }
    }
    None
}

/// Extrai contadores por regra de `nft -j list table inet fw4`, casando o
/// comentário `!fw4: nm:<rule8> ...` (ou `nm:<uuid>`).
#[must_use]
pub fn parse_nft_fw4_counters(nft_json: &str) -> Vec<RuleCounter> {
    let Ok(root) = serde_json::from_str::<Value>(nft_json) else {
        return Vec::new();
    };
    let Some(items) = root.get("nftables").and_then(Value::as_array) else {
        return Vec::new();
    };

    let mut totals = BTreeMap::<String, (u64, u64)>::new();
    for item in items {
        let Some(rule) = item.get("rule") else {
            continue;
        };
        let Some(comment) = rule.get("comment").and_then(Value::as_str) else {
            continue;
        };
        let Some(rule_id) = extract_nm_rule_id_from_comment(comment) else {
            continue;
        };
        let Some(exprs) = rule.get("expr").and_then(Value::as_array) else {
            continue;
        };
        for expr in exprs {
            if let Some(counter) = expr.get("counter") {
                let packets = counter.get("packets").and_then(Value::as_u64).unwrap_or(0);
                let bytes = counter.get("bytes").and_then(Value::as_u64).unwrap_or(0);
                let entry = totals.entry(rule_id.clone()).or_insert((0, 0));
                entry.0 = entry.0.saturating_add(packets);
                entry.1 = entry.1.saturating_add(bytes);
            }
        }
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

/// Extrai `nm:<id>` de um comentário gerado pelo `fw4` (`"!fw4: nm:a1b2c3d4 Bloquear Telnet"`).
#[must_use]
pub fn extract_nm_rule_id_from_comment(comment: &str) -> Option<String> {
    let pos = comment.find("nm:")?;
    let rest = &comment[pos + 3..];
    let token = rest.split_whitespace().next()?;
    if token.is_empty() {
        None
    } else {
        Some(token.to_owned())
    }
}

/// Converte [`RawObservedSnapshot`] em [`ObservedState`] puro.
pub fn parse_observed_snapshot(raw: &RawObservedSnapshot) -> AppResult<ObservedState> {
    let doc = parse_uci_show(&raw.payload);
    let net_map = raw
        .auxiliary
        .get(AUX_NET_DUMP)
        .map(|s| parse_network_interface_dump(s))
        .unwrap_or_default();
    let rule_counters = raw
        .auxiliary
        .get(AUX_NFT_FW4)
        .map(|s| parse_nft_fw4_counters(s))
        .unwrap_or_default();

    let mut diagnostics = Vec::new();

    // Verifica presença de `fw4` vs `fw3` legado.
    let fw4_present = raw
        .auxiliary
        .get(AUX_FW4_BINARIES)
        .map(|s| {
            s.lines()
                .any(|l| l.trim().ends_with("/fw4") || l.trim() == "fw4")
        })
        .unwrap_or_else(|| {
            raw.environment
                .firewall_backend_version
                .as_deref()
                .map(|v| !v.eq_ignore_ascii_case("fw3"))
                .unwrap_or(true)
        });

    if !fw4_present {
        diagnostics.push(DriverDiagnostic {
            code: DriverDiagnosticCode::OpenwrtLegacyFw3,
            severity: DiagnosticSeverity::Blocker,
            item_id: None,
            field: None,
            message: "Este roteador OpenWrt não possui fw4 (provavelmente OpenWrt <= 21.02 com fw3/iptables). Atualize para OpenWrt >= 22.03 para aplicar regras.".to_owned(),
            fallback_behavior: Some("Apenas leitura e exportação do estado UCI estão liberadas.".to_owned()),
        });
    }

    // Verifica alterações UCI não commitadas.
    let uci_changes = raw
        .auxiliary
        .get(AUX_UCI_CHANGES)
        .map(|s| s.trim())
        .unwrap_or("");
    if !uci_changes.is_empty() {
        let count = uci_changes.lines().count();
        diagnostics.push(DriverDiagnostic {
            code: DriverDiagnosticCode::OpenwrtUncommittedUciChanges,
            severity: DiagnosticSeverity::Blocker,
            item_id: None,
            field: None,
            message: format!(
                "Há {count} alteração(ões) UCI não commitadas em 'firewall' no roteador. Confirme ou reverta no LuCI/CLI antes de aplicar pelo NetMonitor."
            ),
            fallback_behavior: Some("Dry-run e aplicação bloqueados para não descartar edições pendentes.".to_owned()),
        });
    }

    // Classifica seções externas não gerenciadas pelo NetMonitor.
    let unmanaged_detected = detect_unmanaged_sections(&doc);

    // Reconstrói visão canônica atual das seções existentes.
    let canonical = uci_doc_to_canonical(&doc, &net_map, true);
    let exposed_wan_ports = extract_exposed_wan_ports(&canonical);
    let state_hash = compute_managed_state_hash(&doc, &BTreeSet::new());

    Ok(ObservedState {
        captured_at: raw.captured_at,
        state_hash,
        unmanaged_detected,
        canonical,
        raw_snapshot: raw.payload.clone(),
        rule_counters,
        exposed_wan_ports,
        drift_diff: DriftDiff::default(),
        diagnostics,
    })
}

fn detect_unmanaged_sections(doc: &UciDocument) -> Vec<UnmanagedFirewallInfo> {
    let mut includes = 0_u32;
    let mut custom_sections = 0_u32;
    let mut has_vpn_netmonitor = false;

    for sec in &doc.sections {
        if is_managed_section(&sec.id) {
            continue;
        }
        if sec.section_type == "include" {
            includes += 1;
        } else if sec.section_type == "zone" && sec.option("name") == Some("vpn_netmonitor") {
            has_vpn_netmonitor = true;
        } else if sec.section_type != "defaults" {
            custom_sections += 1;
        }
    }

    let mut out = Vec::new();
    if includes > 0 {
        out.push(UnmanagedFirewallInfo {
            manager: "openwrt_include".to_owned(),
            active: true,
            summary: format!(
                "{includes} bloco(s) 'config include' externos preservados (ex.: /etc/nftables.d, banip, miniupnpd)."
            ),
            rules_count: includes,
        });
    }
    if has_vpn_netmonitor {
        out.push(UnmanagedFirewallInfo {
            manager: "netmonitor_vpn".to_owned(),
            active: true,
            summary: "Zona 'vpn_netmonitor' criada pela área VPN preservada automaticamente."
                .to_owned(),
            rules_count: 1,
        });
    }
    if custom_sections > 0 {
        out.push(UnmanagedFirewallInfo {
            manager: "openwrt_uci_unmanaged".to_owned(),
            active: true,
            summary: format!(
                "{custom_sections} seção(ões) UCI fora do prefixo 'nm_' (nativas do OpenWrt/LuCI) preservadas."
            ),
            rules_count: custom_sections,
        });
    }
    out
}

/// Converte [`UciDocument`] para [`CanonicalRuleset`] (usado tanto na visão
/// observada quanto como base da importação assistida).
#[must_use]
pub fn uci_doc_to_canonical(
    doc: &UciDocument,
    net_map: &BTreeMap<String, String>,
    include_unmanaged: bool,
) -> CanonicalRuleset {
    let mut ruleset = CanonicalRuleset {
        schema_version: CANONICAL_SCHEMA_VERSION,
        defaults: DefaultPolicies::default(),
        zones: Vec::new(),
        zone_forwardings: Vec::new(),
        address_groups: Vec::new(),
        service_groups: Vec::new(),
        rules: Vec::new(),
        nat_rules: Vec::new(),
        management_guard: ManagementGuard::default(),
    };

    let mut rule_priority: i32 = 10;
    let mut nat_priority: i32 = 10;

    for sec in &doc.sections {
        if !include_unmanaged && !is_managed_section(&sec.id) && sec.section_type != "defaults" {
            continue;
        }
        match sec.section_type.as_str() {
            "defaults" => {
                ruleset.defaults = parse_defaults_section(sec);
            }
            "zone" => {
                ruleset.zones.push(parse_zone_section(sec, net_map));
            }
            "forwarding" => {
                if let Some(fwd) = parse_forwarding_section(sec) {
                    ruleset.zone_forwardings.push(fwd);
                }
            }
            "ipset" => {
                if !is_quick_block_section(&sec.id) {
                    if let Some(group) = parse_ipset_section(sec) {
                        ruleset.address_groups.push(group);
                    }
                }
            }
            "rule" => {
                if is_quick_block_rule_section(&sec.id) {
                    continue;
                }
                if let Some(rule) = parse_rule_section(sec, rule_priority) {
                    rule_priority += 10;
                    ruleset.rules.push(rule);
                }
            }
            "redirect" => {
                if let Some(nat) = parse_redirect_section(sec, nat_priority) {
                    nat_priority += 10;
                    ruleset.nat_rules.push(nat);
                }
            }
            "nat" => {
                if let Some(nat) = parse_nat_section(sec, nat_priority) {
                    nat_priority += 10;
                    ruleset.nat_rules.push(nat);
                }
            }
            _ => {}
        }
    }

    ruleset
}

pub(crate) fn is_quick_block_rule_section(id: &str) -> bool {
    matches!(
        id,
        "nm_r_qblock_in_v4"
            | "nm_r_qblock_in_v6"
            | "nm_r_qblock_fwd_in_v4"
            | "nm_r_qblock_fwd_in_v6"
            | "nm_r_qblock_out_v4"
            | "nm_r_qblock_out_v6"
    )
}

fn parse_policy_action(raw: Option<&str>, fallback: PolicyAction) -> PolicyAction {
    match raw.map(str::trim).map(str::to_ascii_uppercase).as_deref() {
        Some("ACCEPT") => PolicyAction::Accept,
        Some("DROP") => PolicyAction::Drop,
        Some("REJECT") => PolicyAction::Reject,
        _ => fallback,
    }
}

fn parse_defaults_section(sec: &UciSection) -> DefaultPolicies {
    DefaultPolicies {
        input: parse_policy_action(sec.option("input"), PolicyAction::Drop),
        output: parse_policy_action(sec.option("output"), PolicyAction::Accept),
        forward: parse_policy_action(sec.option("forward"), PolicyAction::Drop),
        syn_flood_protection: sec
            .option_bool("synflood_protect")
            .or_else(|| sec.option_bool("syn_flood"))
            .unwrap_or(true),
        drop_invalid: sec.option_bool("drop_invalid").unwrap_or(true),
        allow_established_related: true,
        allow_loopback: true,
        ipv6_enabled: !sec.option_bool("disable_ipv6").unwrap_or(false),
    }
}

fn infer_zone_role(name: &str, masq: bool) -> ZoneRole {
    let lower = name.to_ascii_lowercase();
    if lower.starts_with("wan") || masq {
        ZoneRole::Wan
    } else if lower.starts_with("lan") {
        ZoneRole::Lan
    } else if lower.starts_with("vpn") || lower.starts_with("wg") {
        ZoneRole::Vpn
    } else if lower.starts_with("dmz") {
        ZoneRole::Dmz
    } else if lower.starts_with("mgmt") || lower.starts_with("management") {
        ZoneRole::Management
    } else if lower.starts_with("docker") || lower.starts_with("container") {
        ZoneRole::Container
    } else {
        ZoneRole::Custom
    }
}

fn parse_zone_section(sec: &UciSection, net_map: &BTreeMap<String, String>) -> FirewallZone {
    let name = sec.option("name").unwrap_or(&sec.id).to_owned();
    let logical_networks = sec.list_values("network");
    let mut interfaces = sec.list_values("device");
    for net in &logical_networks {
        if let Some(dev) = net_map.get(net) {
            if !interfaces.contains(dev) {
                interfaces.push(dev.clone());
            }
        }
    }
    let masq = sec.option_bool("masq").unwrap_or(false);
    FirewallZone {
        id: name.clone(),
        name: name.clone(),
        interfaces,
        logical_networks,
        subnets: sec.list_values("subnet"),
        input: parse_policy_action(sec.option("input"), PolicyAction::Drop),
        output: parse_policy_action(sec.option("output"), PolicyAction::Accept),
        forward: parse_policy_action(sec.option("forward"), PolicyAction::Drop),
        masquerade: masq,
        mss_clamping: sec.option_bool("mtu_fix").unwrap_or(false),
        role: infer_zone_role(&name, masq),
    }
}

fn parse_forwarding_section(sec: &UciSection) -> Option<ZoneForwarding> {
    let src_zone = sec.option("src")?.to_owned();
    let dest_zone = sec.option("dest")?.to_owned();
    Some(ZoneForwarding {
        id: sec.id.clone(),
        src_zone,
        dest_zone,
        enabled: sec.option_bool("enabled").unwrap_or(true),
        family: parse_family(sec.option("family")),
    })
}

fn parse_ipset_section(sec: &UciSection) -> Option<AddressGroup> {
    let name = sec.option("name").unwrap_or(&sec.id).to_owned();
    let mut entries = Vec::new();
    for raw_entry in sec.list_values("entry") {
        if let Some(parsed) = parse_address_entry(&raw_entry) {
            entries.push(parsed);
        }
    }
    Some(AddressGroup {
        id: name.clone(),
        name,
        description: sec.option("loadfile").map(|lf| format!("loadfile:{lf}")),
        entries,
        is_dynamic_blocklist: false,
    })
}

fn parse_address_entry(raw: &str) -> Option<AddressEntry> {
    let cleaned = raw.trim().trim_start_matches('!').trim();
    if cleaned.is_empty() {
        return None;
    }
    if cleaned.contains('/') {
        return Some(AddressEntry::Cidr {
            cidr: cleaned.to_owned(),
        });
    }
    if let Ok(ip) = cleaned.parse::<IpAddr>() {
        return Some(AddressEntry::Ip { ip });
    }
    if cleaned.len() == 17 && cleaned.matches(':').count() == 5 {
        return Some(AddressEntry::Mac {
            mac: cleaned.to_ascii_lowercase(),
        });
    }
    if let Some((a, b)) = cleaned.split_once('-') {
        if let (Ok(start), Ok(end)) = (a.trim().parse::<IpAddr>(), b.trim().parse::<IpAddr>()) {
            if start.is_ipv4() == end.is_ipv4() {
                return Some(AddressEntry::Range { start, end });
            }
        }
    }
    None
}

pub(crate) fn parse_family(raw: Option<&str>) -> IpFamily {
    match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("ipv4") => IpFamily::Ipv4,
        Some("ipv6") => IpFamily::Ipv6,
        _ => IpFamily::Any,
    }
}

/// Interpreta `proto` UCI de forma estrita (fail-closed): protocolos fora do
/// modelo canônico (ex.: `igmp`, `esp`, `ah`, `gre`, `sctp`, números L4) ou
/// combinações incompatíveis nunca caem em `Protocol::Any` — retornam `Err`
/// com os protocolos não modelados para que a seção seja preservada como
/// `UnsupportedRaw`.
pub(crate) fn parse_protocol_list_strict(protos: &[String]) -> Result<Protocol, Vec<String>> {
    parse_protocol_list_strict_with_default(protos, Protocol::Any)
}

pub(crate) fn parse_protocol_list_strict_with_default(
    protos: &[String],
    default_when_empty: Protocol,
) -> Result<Protocol, Vec<String>> {
    let lower: Vec<String> = protos
        .iter()
        .flat_map(|p| p.split_whitespace())
        .map(|t| t.trim().to_ascii_lowercase())
        .filter(|t| !t.is_empty())
        .collect();
    if lower.is_empty() {
        return Ok(default_when_empty);
    }

    let mut has_any = false;
    let mut has_tcp = false;
    let mut has_udp = false;
    let mut has_icmp = false;
    let mut has_icmpv6 = false;
    let mut unsupported = Vec::new();

    for token in &lower {
        match token.as_str() {
            "all" | "any" => has_any = true,
            "tcp" => has_tcp = true,
            "udp" => has_udp = true,
            "tcpudp" => {
                has_tcp = true;
                has_udp = true;
            }
            "icmp" => has_icmp = true,
            "icmpv6" | "ipv6-icmp" => has_icmpv6 = true,
            _ => unsupported.push(token.clone()),
        }
    }

    if !unsupported.is_empty() {
        return Err(unsupported);
    }
    if has_any {
        return Ok(Protocol::Any);
    }

    let distinct_groups =
        usize::from(has_tcp || has_udp) + usize::from(has_icmp) + usize::from(has_icmpv6);
    if distinct_groups > 1 {
        return Err(lower);
    }

    if has_tcp && has_udp {
        Ok(Protocol::TcpUdp)
    } else if has_tcp {
        Ok(Protocol::Tcp)
    } else if has_udp {
        Ok(Protocol::Udp)
    } else if has_icmpv6 {
        Ok(Protocol::Icmpv6)
    } else if has_icmp {
        Ok(Protocol::Icmp)
    } else {
        Ok(Protocol::Any)
    }
}

/// Interpreta `option log` no formato real do `fw4`, onde valores não-booleanos
/// são o próprio prefixo de log (ex.: `option log 'NM_FW:<rule8>:<verdict> '`).
fn parse_rule_log_option(sec: &UciSection) -> (bool, Option<String>) {
    let Some(raw) = sec.option("log") else {
        return (false, None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || matches!(
            trimmed.to_ascii_lowercase().as_str(),
            "0" | "false" | "no" | "off"
        )
    {
        return (false, None);
    }
    if matches!(
        trimmed.to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    ) {
        return (true, sec.option("log_prefix").map(str::to_owned));
    }
    (true, Some(raw.to_owned()))
}

fn parse_ports(raw: Option<&str>) -> Vec<PortSpec> {
    let Some(text) = raw else {
        return Vec::new();
    };
    let mut ports = Vec::new();
    for token in text.split(|c: char| c.is_whitespace() || c == ',') {
        let token = token.trim().trim_start_matches('!').trim();
        if token.is_empty() {
            continue;
        }
        if let Some((a, b)) = token.split_once('-').or_else(|| token.split_once(':')) {
            if let (Ok(start), Ok(end)) = (a.trim().parse::<u16>(), b.trim().parse::<u16>()) {
                ports.push(PortSpec::Range { start, end });
            }
        } else if let Ok(port) = token.parse::<u16>() {
            ports.push(PortSpec::Single { port });
        }
    }
    ports
}

fn parse_address_match(
    ips: Vec<String>,
    macs: Vec<String>,
    ipset: Option<&str>,
    dir_tag: &str,
) -> AddressMatch {
    if let Some(set_expr) = ipset {
        let trimmed = set_expr.trim();
        let (negate, rest) = if let Some(s) = trimmed.strip_prefix('!') {
            (true, s.trim())
        } else {
            (false, trimmed)
        };
        let mut parts = rest.split_whitespace();
        let set_name = parts.next().unwrap_or_default();
        let dir = parts.next().unwrap_or(dir_tag);
        if !set_name.is_empty() && dir.contains(dir_tag) {
            return AddressMatch {
                match_kind: AddressMatchKind::GroupRef {
                    group_id: set_name.to_owned(),
                },
                negate,
            };
        }
    }

    let mut negate = false;
    let mut entries = Vec::new();
    for raw in ips {
        // `fw4` aceita múltiplos IPs/CIDRs separados por espaço dentro de uma única `option src_ip`.
        for token in raw.split_whitespace() {
            if token.starts_with('!') {
                negate = true;
            }
            if let Some(entry) = parse_address_entry(token) {
                entries.push(entry);
            }
        }
    }
    for mac in macs {
        for token in mac.split_whitespace() {
            if token.starts_with('!') {
                negate = true;
            }
            if let Some(entry) = parse_address_entry(token) {
                entries.push(entry);
            }
        }
    }
    if entries.is_empty() {
        AddressMatch::default()
    } else {
        AddressMatch {
            match_kind: AddressMatchKind::Inline { entries },
            negate,
        }
    }
}

fn parse_rate_limit(sec: &UciSection) -> Option<RateLimit> {
    let raw = sec.option("limit")?;
    let (count_str, unit_str) = raw.split_once('/')?;
    let count = count_str.trim().parse::<u32>().ok()?;
    let per = match unit_str.trim().to_ascii_lowercase().as_str() {
        "s" | "sec" | "second" => TimeUnit::Second,
        "m" | "min" | "minute" => TimeUnit::Minute,
        "h" | "hr" | "hour" => TimeUnit::Hour,
        _ => return None,
    };
    let burst = sec
        .option("limit_burst")
        .and_then(|v| v.trim().parse::<u32>().ok());
    Some(RateLimit { count, per, burst })
}

fn parse_schedule(sec: &UciSection) -> Option<RuleSchedule> {
    let start_raw = sec.option("start_time")?;
    let stop_raw = sec.option("stop_time")?;
    let normalize_hhmm = |s: &str| -> String {
        let parts: Vec<&str> = s.trim().split(':').collect();
        if parts.len() >= 2 {
            format!("{}:{}", parts[0], parts[1])
        } else {
            s.trim().to_owned()
        }
    };
    let weekdays: Vec<Weekday> = sec
        .list_values("weekdays")
        .iter()
        .flat_map(|w| w.split_whitespace())
        .filter_map(|d| match d.to_ascii_lowercase().as_str() {
            "mon" | "monday" => Some(Weekday::Mon),
            "tue" | "tuesday" => Some(Weekday::Tue),
            "wed" | "wednesday" => Some(Weekday::Wed),
            "thu" | "thursday" => Some(Weekday::Thu),
            "fri" | "friday" => Some(Weekday::Fri),
            "sat" | "saturday" => Some(Weekday::Sat),
            "sun" | "sunday" => Some(Weekday::Sun),
            _ => None,
        })
        .collect();
    Some(RuleSchedule {
        start_time: normalize_hhmm(start_raw),
        stop_time: normalize_hhmm(stop_raw),
        weekdays,
        utc: sec.option_bool("utc_time").unwrap_or(false),
    })
}

fn parse_rule_section(sec: &UciSection, default_priority: i32) -> Option<FirewallRule> {
    let target = sec.option("target").unwrap_or("ACCEPT");
    let action = match target.to_ascii_uppercase().as_str() {
        "ACCEPT" => RuleAction::Accept,
        "DROP" => RuleAction::Drop,
        "REJECT" => RuleAction::Reject { with: None },
        // Outros alvos específicos do fw4 (MARK, NOTRACK, HELPER) ficam para o ImportReport como UnsupportedRaw.
        _ => return None,
    };

    let src_zone = sec.option("src").filter(|s| *s != "*").map(str::to_owned);
    let dest_zone = sec.option("dest").filter(|s| *s != "*").map(str::to_owned);
    // No `fw4.uc`, regras sem `src` (tanto `(None, Some(_))` quanto `(None, None)`)
    // entram em `chain output` do próprio roteador.
    let direction = match (sec.option("src"), sec.option("dest")) {
        (Some(_), Some(_)) => RuleDirection::Forward,
        (None, Some(_)) | (None, None) => RuleDirection::Output,
        (Some(_), None) => RuleDirection::Input,
    };

    let ipset_opt = sec.option("ipset");
    let src = parse_address_match(
        sec.list_values("src_ip"),
        sec.list_values("src_mac"),
        ipset_opt,
        "src",
    );
    let dest = parse_address_match(sec.list_values("dest_ip"), Vec::new(), ipset_opt, "dest");

    let raw_dest_port = sec.option("dest_port");
    let port_negated = raw_dest_port.is_some_and(|p| {
        p.split(|c: char| c.is_whitespace() || c == ',')
            .any(|t| t.trim().starts_with('!'))
    });
    let ports = parse_ports(raw_dest_port);
    let icmp_types = sec.list_values("icmp_type");
    // No `fw4`, omitir `option proto` em `config rule` assume `tcpudp` (nunca `all`).
    let default_proto = if !icmp_types.is_empty() {
        if parse_family(sec.option("family")) == IpFamily::Ipv6 {
            Protocol::Icmpv6
        } else {
            Protocol::Icmp
        }
    } else if !ports.is_empty() {
        Protocol::TcpUdp
    } else {
        Protocol::Any
    };
    let proto =
        parse_protocol_list_strict_with_default(&sec.list_values("proto"), default_proto).ok()?;
    let service = if proto == Protocol::Any && ports.is_empty() && icmp_types.is_empty() {
        ServiceMatch::default()
    } else {
        ServiceMatch {
            match_kind: ServiceMatchKind::Inline {
                entries: vec![ServiceEntry {
                    protocol: proto,
                    ports,
                    icmp_types,
                }],
            },
            negate: port_negated,
        }
    };

    let (log_enabled, log_prefix) = parse_rule_log_option(sec);
    let log_rate = sec.option("log_limit").and_then(|l| {
        l.split_once('/')
            .and_then(|(n, _)| n.trim().parse::<u32>().ok())
    });

    let origin = if sec.id.starts_with("nm_g_") {
        RuleOrigin::SystemGuard
    } else {
        RuleOrigin::Imported
    };
    let priority = if matches!(origin, RuleOrigin::SystemGuard) {
        -1000
    } else {
        default_priority
    };

    let name = sec.option("name").unwrap_or(&sec.id).to_owned();
    let deterministic_id = deterministic_uuid(&format!("openwrt:{}", sec.id));

    Some(FirewallRule {
        id: deterministic_id,
        name,
        description: Some(format!("uci:{}", sec.id)),
        enabled: sec.option_bool("enabled").unwrap_or(true),
        priority,
        direction,
        family: parse_family(sec.option("family")),
        src_zone,
        dest_zone,
        src,
        dest,
        service,
        action,
        rate_limit: parse_rate_limit(sec),
        log: LogOptions {
            enabled: log_enabled,
            prefix: log_prefix,
            rate_limit_per_min: log_rate,
        },
        schedule: parse_schedule(sec),
        expires_at: None,
        origin,
        counter_enabled: true,
    })
}

fn parse_redirect_section(sec: &UciSection, priority: i32) -> Option<NatRule> {
    let target = sec.option("target").unwrap_or("DNAT");
    if !target.eq_ignore_ascii_case("DNAT") {
        return None;
    }
    let src_zone = sec.option("src")?.to_owned();
    let dest_ip: IpAddr = sec.option("dest_ip")?.trim().parse().ok()?;
    let external_port = parse_ports(sec.option("src_dport")).into_iter().next()?;
    let internal_port = parse_ports(sec.option("dest_port")).into_iter().next();
    // No `fw4`, omitir `option proto` em `config redirect` assume `tcpudp` (nunca `all`).
    let proto =
        parse_protocol_list_strict_with_default(&sec.list_values("proto"), Protocol::TcpUdp)
            .ok()?;
    let allowed_src = parse_address_match(
        sec.list_values("src_ip"),
        sec.list_values("src_mac"),
        sec.option("ipset"),
        "src",
    );

    let name = sec.option("name").unwrap_or(&sec.id).to_owned();
    let deterministic_id = deterministic_uuid(&format!("openwrt:redirect:{}", sec.id));

    Some(NatRule {
        id: deterministic_id,
        name,
        enabled: sec.option_bool("enabled").unwrap_or(true),
        priority,
        nat: NatKind::PortForward {
            src_zone,
            proto,
            external_port,
            internal_ip: dest_ip,
            internal_port,
            dest_zone: sec.option("dest").map(str::to_owned),
            src_dip: sec.option("src_dip").map(str::to_owned),
            reflection: sec.option_bool("reflection").unwrap_or(false),
            allowed_src,
        },
        log: parse_rule_log_option(sec).0,
        counter_enabled: true,
    })
}

fn parse_nat_section(sec: &UciSection, priority: i32) -> Option<NatRule> {
    let target = sec.option("target")?.to_ascii_uppercase();
    let out_zone = sec.option("src")?.to_owned();
    let src = parse_address_match(sec.list_values("src_ip"), Vec::new(), None, "src");
    let nat = match target.as_str() {
        "MASQUERADE" => NatKind::Masquerade { out_zone, src },
        "SNAT" => {
            let to_ip: IpAddr = sec.option("snat_ip")?.trim().parse().ok()?;
            NatKind::Snat {
                out_zone,
                src,
                to_ip,
            }
        }
        _ => return None,
    };

    let name = sec.option("name").unwrap_or(&sec.id).to_owned();
    let deterministic_id = deterministic_uuid(&format!("openwrt:nat:{}", sec.id));

    Some(NatRule {
        id: deterministic_id,
        name,
        enabled: sec.option_bool("enabled").unwrap_or(true),
        priority,
        nat,
        log: parse_rule_log_option(sec).0,
        counter_enabled: true,
    })
}

/// Extrai portas expostas com `accept` ou `PortForward` a partir de zona WAN
/// (alimenta o detector `new_exposed_service` de `crates/firewall/src/detection/`).
#[must_use]
pub fn extract_exposed_wan_ports(canonical: &CanonicalRuleset) -> Vec<ExposedPort> {
    let wan_zones: BTreeSet<&str> = canonical
        .zones
        .iter()
        .filter(|z| z.role == ZoneRole::Wan)
        .map(|z| z.id.as_str())
        .collect();

    let mut seen = BTreeSet::<(Protocol, u16, Option<String>)>::new();
    let mut out = Vec::new();

    for rule in &canonical.rules {
        if !rule.enabled || rule.action != RuleAction::Accept {
            continue;
        }
        let from_wan = match rule.src_zone.as_deref() {
            Some(z) => wan_zones.contains(z) || z.eq_ignore_ascii_case("wan"),
            None => rule.direction == RuleDirection::Input,
        };
        if !from_wan {
            continue;
        }
        if let ServiceMatchKind::Inline { entries } = &rule.service.match_kind {
            for entry in entries {
                for spec in &entry.ports {
                    let port = match spec {
                        PortSpec::Single { port } => *port,
                        PortSpec::Range { start, .. } => *start,
                    };
                    let key = (entry.protocol, port, rule.src_zone.clone());
                    if seen.insert(key) {
                        out.push(ExposedPort {
                            proto: entry.protocol,
                            port,
                            zone: rule.src_zone.clone(),
                            rule_id: Some(rule.id.to_string()),
                        });
                    }
                }
            }
        }
    }

    for nat in &canonical.nat_rules {
        if !nat.enabled {
            continue;
        }
        if let NatKind::PortForward {
            src_zone,
            proto,
            external_port,
            ..
        } = &nat.nat
        {
            if wan_zones.contains(src_zone.as_str()) || src_zone.eq_ignore_ascii_case("wan") {
                let port = match external_port {
                    PortSpec::Single { port } => *port,
                    PortSpec::Range { start, .. } => *start,
                };
                let key = (*proto, port, Some(src_zone.clone()));
                if seen.insert(key) {
                    out.push(ExposedPort {
                        proto: *proto,
                        port,
                        zone: Some(src_zone.clone()),
                        rule_id: Some(nat.id.to_string()),
                    });
                }
            }
        }
    }

    out
}
