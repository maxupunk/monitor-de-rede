//! Compilador puro `CanonicalRuleset` → `uci batch` para OpenWrt (`fw4`).
//!
//! Sem E/S, sem relógio global (`ctx.now` obrigatório — ADR 028) e 100%
//! determinístico para testes com snapshots `insta`.

use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;

use netmonitor_core::shared::{errors::AppResult, shell_escape::escape_uci};

use crate::{
    driver::{
        diff::{plan_changes, unified_diff},
        hash::{
            format_log_prefix, format_system_log_prefix, rule_short_id, sanitize_slug, short_hash8,
        },
        ApplyPlan, ArtifactFormat, CompileContext, DiagnosticSeverity, DriverDiagnostic,
        DriverDiagnosticCode, ManagementGuardSummary, RenderedArtifact,
    },
    model::{
        AddressEntry, AddressGroup, AddressMatch, AddressMatchKind, CanonicalRuleset, FirewallRule,
        IpFamily, NatKind, NatRule, PolicyAction, PortSpec, Protocol, RuleAction, RuleDirection,
        ServiceEntry, ServiceMatchKind, TimeUnit, Weekday, ZoneRole,
    },
};

use super::{
    parser::parse_uci_show,
    uci::{
        compute_managed_state_hash, sanitize_label, UciDocument, UciSection,
        DEFAULT_CONFIRM_TIMEOUT_SECS, DEFAULT_LOG_RATE_PER_MIN,
        DEFAULT_QUICK_BLOCK_SET_TIMEOUT_SECS, IPSET_ENTRY_BLOCK_LIMIT, IPSET_ENTRY_WARN_LIMIT,
        IPSET_LOADFILE_THRESHOLD, LOADFILE_DIR, QB_IN_V4, QB_IN_V6, QB_OUT_V4, QB_OUT_V6,
        SETS_LOADFILE_DIR,
    },
};

const UCI_BATCH_FILENAME: &str = "openwrt-firewall.uci";

/// Conjunto resolvido de endereços de um `AddressGroup` separado por família.
#[derive(Debug, Clone, Default)]
struct CompiledGroupInfo {
    v4_set: Option<String>,
    v6_set: Option<String>,
    mac_set: Option<String>,
}

/// Compila o modelo canônico em um [`ApplyPlan`] completo e determinístico.
pub fn compile_openwrt_plan(
    desired: &CanonicalRuleset,
    ctx: &CompileContext,
) -> AppResult<ApplyPlan> {
    let mut warnings = Vec::<DriverDiagnostic>::new();
    let mut blockers = Vec::<DriverDiagnostic>::new();
    let mut lines = Vec::<String>::new();
    let mut desired_doc = UciDocument::default();

    lines.push("# Gerado pelo NetMonitor FirewallDriver (OpenwrtFw4)".to_owned());

    // 1. Pré-condições de ambiente observadas (`fw3` legado e `uci changes` pendentes).
    check_environment_blockers(ctx, &mut blockers);

    // 2. Coleta seções `nm_*` previamente existentes para limpeza cirúrgica apenas de obsoletas.
    let existing_managed: BTreeSet<String> = ctx
        .observed
        .as_ref()
        .map(|obs| {
            parse_uci_show(&obs.raw_snapshot)
                .managed_section_ids()
                .into_iter()
                .collect()
        })
        .unwrap_or_default();

    let mut emitted_sections = Vec::<UciSection>::new();
    let mut loadfile_blocks = Vec::<(String, Vec<String>)>::new();

    // 3. Defaults.
    emit_defaults(desired, &mut emitted_sections, &mut warnings);

    // 4. Zonas (`nm_z_<slug>`).
    let zone_name_by_id = emit_zones(desired, &mut emitted_sections, &mut warnings);
    let wan_zone_name = resolve_wan_zone_name(desired, &zone_name_by_id);

    // 5. Forwardings (`nm_f_<hash8>`).
    emit_forwardings(desired, &zone_name_by_id, &mut emitted_sections);

    // 6. IPSets dinâmicos de quick-block (ingress + egress, IPv4 + IPv6).
    emit_quick_block_ipsets(desired.defaults.ipv6_enabled, &mut emitted_sections);

    // 7. AddressGroups (`nm_s_<slug>_{v4,v6,mac}`) + GeoIP + proteção de RAM.
    let compiled_groups = emit_address_groups(
        desired,
        ctx,
        &mut emitted_sections,
        &mut loadfile_blocks,
        &mut warnings,
        &mut blockers,
    );

    // 8. ManagementGuard anti-lockout (`nm_g_*`) — sempre ANTES dos quick-blocks e drops.
    let guard_summary = emit_management_guard(
        desired,
        ctx,
        &wan_zone_name,
        &mut emitted_sections,
        &mut warnings,
    );

    // 9. Regras de quick-block (ingress + egress) logo após `nm_g_*`.
    emit_quick_block_rules(
        desired.defaults.ipv6_enabled,
        &wan_zone_name,
        &mut emitted_sections,
    );

    // 10. Regras de filtro ordenadas por `(priority ASC, id ASC)`.
    emit_rules(
        desired,
        ctx,
        &zone_name_by_id,
        &compiled_groups,
        &mut emitted_sections,
        &mut warnings,
        &mut blockers,
    );

    // 11. Regras NAT (`redirect` para PortForward, `nat` para Masquerade/Snat).
    emit_nat_rules(
        desired,
        &zone_name_by_id,
        &compiled_groups,
        &mut emitted_sections,
        &mut warnings,
        &mut blockers,
    );

    // Limpeza cirúrgica: remove seções `nm_*` previamente existentes (obsoletas ou
    // editadas) antes de recriá-las em ordem determinística, evitando opções/listas
    // órfãs em seções modificadas e preservando a ordem de prioridade sem tocar em
    // seções externas (`vpn_netmonitor`, `include`, etc.).
    let mut existing_ids: Vec<String> = existing_managed.iter().cloned().collect();
    existing_ids.sort();
    if !existing_ids.is_empty() {
        lines.push("# Limpeza cirurgica apenas de secoes nm_* existentes".to_owned());
        for sec_id in &existing_ids {
            lines.push(format!("delete firewall.{sec_id}"));
        }
        lines.push(String::new());
    }

    // Renderiza todas as seções UCI em ordem determinística.
    for sec in &emitted_sections {
        render_uci_section(sec, &mut lines);
        lines.push(String::new());
    }

    // Remove linha em branco sobrando no fim mantendo newline final.
    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    let content = format!("{}\n", lines.join("\n"));

    desired_doc.sections = emitted_sections;
    let desired_hash = compute_managed_state_hash(&desired_doc, &BTreeSet::new());
    let base_state_hash = ctx
        .observed
        .as_ref()
        .map(|o| o.state_hash.clone())
        .unwrap_or_default();

    let unified_diff = ctx
        .previous_rendered
        .as_deref()
        .and_then(|prev| unified_diff(prev, &content, UCI_BATCH_FILENAME));

    let mut rendered_artifacts = vec![RenderedArtifact {
        format: ArtifactFormat::UciBatch,
        filename: UCI_BATCH_FILENAME.to_owned(),
        content,
        unified_diff,
    }];

    // Para IPSets grandes (> 200 entradas), anexa os arquivos `loadfile` como artefatos auxiliares.
    for (path, entries) in loadfile_blocks {
        rendered_artifacts.push(RenderedArtifact {
            format: ArtifactFormat::UciBatch,
            filename: path,
            content: format!("{}\n", entries.join("\n")),
            unified_diff: None,
        });
    }

    let changes = plan_changes(ctx.observed.as_ref().map(|o| &o.canonical), desired);

    Ok(ApplyPlan {
        target_id: ctx.target_meta.target_id,
        revision_id: None,
        base_state_hash,
        desired_hash,
        changes,
        warnings,
        blockers,
        rendered_artifacts,
        management_guard_summary: guard_summary,
        requires_commit_confirm: true,
        default_confirm_timeout_secs: DEFAULT_CONFIRM_TIMEOUT_SECS,
    })
}

fn check_environment_blockers(ctx: &CompileContext, blockers: &mut Vec<DriverDiagnostic>) {
    if ctx
        .target_meta
        .firewall_backend_version
        .as_deref()
        .is_some_and(|v| v.eq_ignore_ascii_case("fw3"))
    {
        blockers.push(DriverDiagnostic {
            code: DriverDiagnosticCode::OpenwrtLegacyFw3,
            severity: DiagnosticSeverity::Blocker,
            item_id: None,
            field: None,
            message:
                "Roteador executa fw3 (OpenWrt <= 21.02). O driver exige fw4 (OpenWrt >= 22.03)."
                    .to_owned(),
            fallback_behavior: Some("Somente leitura e exportação estão disponíveis.".to_owned()),
        });
    }

    if let Some(obs) = &ctx.observed {
        for diag in &obs.diagnostics {
            if diag.severity == DiagnosticSeverity::Blocker
                && !blockers.iter().any(|b| b.code == diag.code)
            {
                blockers.push(diag.clone());
            }
        }
    }
}

fn emit_defaults(
    desired: &CanonicalRuleset,
    out: &mut Vec<UciSection>,
    warnings: &mut Vec<DriverDiagnostic>,
) {
    let d = &desired.defaults;
    if !d.allow_established_related {
        warnings.push(DriverDiagnostic {
            code: DriverDiagnosticCode::OpenwrtEstablishedAlwaysOn,
            severity: DiagnosticSeverity::Warning,
            item_id: None,
            field: Some("defaults.allowEstablishedRelated".to_owned()),
            message: "O fw4 do OpenWrt mantém conexões estabelecidas/relacionadas sempre aceitas por padrão.".to_owned(),
            fallback_behavior: Some("A opção será mantida ativa no fw4.".to_owned()),
        });
    }
    if !d.allow_loopback {
        warnings.push(DriverDiagnostic {
            code: DriverDiagnosticCode::OpenwrtLoopbackAlwaysOn,
            severity: DiagnosticSeverity::Warning,
            item_id: None,
            field: Some("defaults.allowLoopback".to_owned()),
            message: "O fw4 do OpenWrt mantém tráfego de loopback sempre aceito.".to_owned(),
            fallback_behavior: Some("A opção será mantida ativa no fw4.".to_owned()),
        });
    }

    let mut sec = UciSection::new("nm_defaults", "defaults", false);
    sec.options
        .insert("input".to_owned(), policy_str(d.input).to_owned());
    sec.options
        .insert("output".to_owned(), policy_str(d.output).to_owned());
    sec.options
        .insert("forward".to_owned(), policy_str(d.forward).to_owned());
    sec.options.insert(
        "synflood_protect".to_owned(),
        bool_uci(d.syn_flood_protection).to_owned(),
    );
    sec.options.insert(
        "drop_invalid".to_owned(),
        bool_uci(d.drop_invalid).to_owned(),
    );
    sec.options.insert(
        "disable_ipv6".to_owned(),
        bool_uci(!d.ipv6_enabled).to_owned(),
    );
    out.push(sec);
}

fn emit_zones(
    desired: &CanonicalRuleset,
    out: &mut Vec<UciSection>,
    warnings: &mut Vec<DriverDiagnostic>,
) -> BTreeMap<String, String> {
    let mut name_by_id = BTreeMap::new();
    for zone in &desired.zones {
        // Nome da zona no fw4 precisa ser curto (<= 15 chars) e seguro.
        let zone_name = sanitize_slug(&zone.id, 15);
        let sec_id = format!("nm_z_{zone_name}");
        name_by_id.insert(zone.id.clone(), zone_name.clone());

        let mut sec = UciSection::new(sec_id, "zone", false);
        sec.options.insert("name".to_owned(), zone_name.clone());
        sec.options
            .insert("input".to_owned(), policy_str(zone.input).to_owned());
        sec.options
            .insert("output".to_owned(), policy_str(zone.output).to_owned());
        sec.options
            .insert("forward".to_owned(), policy_str(zone.forward).to_owned());

        if zone.masquerade {
            sec.options.insert("masq".to_owned(), "1".to_owned());
            if desired.defaults.ipv6_enabled {
                sec.options.insert("masq6".to_owned(), "1".to_owned());
            }
        }
        if zone.mss_clamping {
            sec.options.insert("mtu_fix".to_owned(), "1".to_owned());
        }
        if !zone.logical_networks.is_empty() {
            sec.lists
                .insert("network".to_owned(), zone.logical_networks.clone());
        }
        if !zone.interfaces.is_empty() {
            if zone.logical_networks.is_empty() {
                warnings.push(DriverDiagnostic {
                    code: DriverDiagnosticCode::OpenwrtZoneInterfaceUnresolved,
                    severity: DiagnosticSeverity::Info,
                    item_id: Some(zone.id.clone()),
                    field: Some("interfaces".to_owned()),
                    message: format!(
                        "Zona '{}' sem rede lógica UCI mapeada; interfaces vinculadas diretamente via 'list device'.",
                        zone.name
                    ),
                    fallback_behavior: Some("Aplicado em firewall.zone.device (suportado no fw4).".to_owned()),
                });
            }
            sec.lists
                .insert("device".to_owned(), zone.interfaces.clone());
        }
        if !zone.subnets.is_empty() {
            sec.lists.insert("subnet".to_owned(), zone.subnets.clone());
        }
        out.push(sec);
    }
    name_by_id
}

fn emit_forwardings(
    desired: &CanonicalRuleset,
    zone_name_by_id: &BTreeMap<String, String>,
    out: &mut Vec<UciSection>,
) {
    for fwd in &desired.zone_forwardings {
        if !fwd.enabled {
            continue;
        }
        let src = zone_name_by_id
            .get(&fwd.src_zone)
            .cloned()
            .unwrap_or_else(|| sanitize_slug(&fwd.src_zone, 15));
        let dest = zone_name_by_id
            .get(&fwd.dest_zone)
            .cloned()
            .unwrap_or_else(|| sanitize_slug(&fwd.dest_zone, 15));
        let sec_id = format!(
            "nm_f_{}",
            short_hash8(&format!("{src}->{dest}:{:?}", fwd.family))
        );
        let mut sec = UciSection::new(sec_id, "forwarding", false);
        sec.options.insert("src".to_owned(), src);
        sec.options.insert("dest".to_owned(), dest);
        if fwd.family != IpFamily::Any {
            sec.options
                .insert("family".to_owned(), family_str(fwd.family).to_owned());
        }
        out.push(sec);
    }
}

fn emit_quick_block_ipsets(ipv6_enabled: bool, out: &mut Vec<UciSection>) {
    let mut specs = vec![
        (
            QB_IN_V4,
            "ipv4",
            "src_ip",
            format!("{LOADFILE_DIR}/fw-qb-in-v4.txt"),
        ),
        (
            QB_OUT_V4,
            "ipv4",
            "dest_ip",
            format!("{LOADFILE_DIR}/fw-qb-out-v4.txt"),
        ),
    ];
    if ipv6_enabled {
        specs.push((
            QB_IN_V6,
            "ipv6",
            "src_ip",
            format!("{LOADFILE_DIR}/fw-qb-in-v6.txt"),
        ));
        specs.push((
            QB_OUT_V6,
            "ipv6",
            "dest_ip",
            format!("{LOADFILE_DIR}/fw-qb-out-v6.txt"),
        ));
    }

    for (name, family, match_kind, loadfile) in specs {
        let mut sec = UciSection::new(name, "ipset", false);
        sec.options.insert("name".to_owned(), name.to_owned());
        sec.options.insert("family".to_owned(), family.to_owned());
        sec.options.insert(
            "timeout".to_owned(),
            DEFAULT_QUICK_BLOCK_SET_TIMEOUT_SECS.to_string(),
        );
        sec.options.insert("loadfile".to_owned(), loadfile);
        sec.lists
            .insert("match".to_owned(), vec![match_kind.to_owned()]);
        out.push(sec);
    }
}

fn emit_address_groups(
    desired: &CanonicalRuleset,
    ctx: &CompileContext,
    out: &mut Vec<UciSection>,
    loadfile_blocks: &mut Vec<(String, Vec<String>)>,
    warnings: &mut Vec<DriverDiagnostic>,
    blockers: &mut Vec<DriverDiagnostic>,
) -> BTreeMap<String, CompiledGroupInfo> {
    let mut compiled = BTreeMap::new();
    let mut total_entries_budget: usize = 0;

    for group in &desired.address_groups {
        if group.is_dynamic_blocklist {
            continue;
        }
        let slug = sanitize_slug(&group.id, 18);
        let mut v4_entries = Vec::<String>::new();
        let mut v6_entries = Vec::<String>::new();
        let mut mac_entries = Vec::<String>::new();

        for entry in &group.entries {
            match entry {
                AddressEntry::Ip { ip } => match ip {
                    IpAddr::V4(v4) => v4_entries.push(v4.to_string()),
                    IpAddr::V6(v6) => v6_entries.push(v6.to_string()),
                },
                AddressEntry::Cidr { cidr } => {
                    if cidr.contains(':') {
                        v6_entries.push(cidr.clone());
                    } else {
                        v4_entries.push(cidr.clone());
                    }
                }
                AddressEntry::Range { start, end } => {
                    let formatted = format!("{start}-{end}");
                    if matches!(start, IpAddr::V6(_)) {
                        v6_entries.push(formatted);
                    } else {
                        v4_entries.push(formatted);
                    }
                }
                AddressEntry::Mac { mac } => mac_entries.push(mac.to_ascii_lowercase()),
                AddressEntry::Country { code } => {
                    let upper = code.trim().to_ascii_uppercase();
                    if let Some(prefixes) = ctx.resolved_geoip.get(&upper) {
                        v4_entries.extend(prefixes.ipv4.iter().cloned());
                        if desired.defaults.ipv6_enabled {
                            v6_entries.extend(prefixes.ipv6.iter().cloned());
                        }
                    } else {
                        blockers.push(DriverDiagnostic {
                            code: DriverDiagnosticCode::UnsupportedGeoipDatabase,
                            severity: DiagnosticSeverity::Blocker,
                            item_id: Some(group.id.clone()),
                            field: Some("entries".to_owned()),
                            message: format!(
                                "Grupo '{}' referencia país '{upper}', mas a base GeoIP não está disponível na central.",
                                group.name
                            ),
                            fallback_behavior: Some("Ative a sincronização DB-IP Lite ou substitua por CIDRs manuais.".to_owned()),
                        });
                    }
                }
                AddressEntry::Fqdn { hostname } => {
                    warnings.push(DriverDiagnostic {
                        code: DriverDiagnosticCode::UnsupportedFqdnStaticOnly,
                        severity: DiagnosticSeverity::Warning,
                        item_id: Some(group.id.clone()),
                        field: Some("entries".to_owned()),
                        message: format!(
                            "FQDN '{hostname}' não é resolvido dinamicamente no OpenWrt fw4; resolva para IP/CIDR estático."
                        ),
                        fallback_behavior: Some("Entrada FQDN ignorada no ipset UCI.".to_owned()),
                    });
                }
            }
        }

        if !v4_entries.is_empty() && !v6_entries.is_empty() {
            warnings.push(DriverDiagnostic {
                code: DriverDiagnosticCode::IpsetMixedFamilySplit,
                severity: DiagnosticSeverity::Info,
                item_id: Some(group.id.clone()),
                field: Some("entries".to_owned()),
                message: format!(
                    "Grupo '{}' mistura IPv4 e IPv6 e foi desdobrado em dois IPSets (nm_s_{slug}_v4 e nm_s_{slug}_v6).",
                    group.name
                ),
                fallback_behavior: Some("Regras que usam o grupo recebem correspondência nas duas famílias.".to_owned()),
            });
        }

        total_entries_budget += v4_entries.len() + v6_entries.len() + mac_entries.len();
        let mut info = CompiledGroupInfo::default();

        if !v4_entries.is_empty() {
            let name = format!("nm_s_{slug}_v4");
            push_ipset_section(&name, "ipv4", "net", v4_entries, out, loadfile_blocks);
            info.v4_set = Some(name);
        }
        if !v6_entries.is_empty() && desired.defaults.ipv6_enabled {
            let name = format!("nm_s_{slug}_v6");
            push_ipset_section(&name, "ipv6", "net", v6_entries, out, loadfile_blocks);
            info.v6_set = Some(name);
        }
        if !mac_entries.is_empty() {
            let name = format!("nm_s_{slug}_mac");
            push_ipset_section(&name, "ipv4", "mac", mac_entries, out, loadfile_blocks);
            info.mac_set = Some(name);
        }

        compiled.insert(group.id.clone(), info);
    }

    if total_entries_budget > IPSET_ENTRY_BLOCK_LIMIT {
        blockers.push(DriverDiagnostic {
            code: DriverDiagnosticCode::IpsetEntryLimitExceeded,
            severity: DiagnosticSeverity::Blocker,
            item_id: None,
            field: Some("addressGroups".to_owned()),
            message: format!(
                "Total de {total_entries_budget} entradas em IPSets excede o teto seguro ({IPSET_ENTRY_BLOCK_LIMIT}) para roteadores OpenWrt."
            ),
            fallback_behavior: Some("Reduza países/CIDRs no alvo para proteger a memória RAM do roteador.".to_owned()),
        });
    } else if total_entries_budget > IPSET_ENTRY_WARN_LIMIT {
        warnings.push(DriverDiagnostic {
            code: DriverDiagnosticCode::IpsetEntryLimitExceeded,
            severity: DiagnosticSeverity::Warning,
            item_id: None,
            field: Some("addressGroups".to_owned()),
            message: format!(
                "Total de {total_entries_budget} entradas em IPSets está próximo do limite de RAM recomendado ({IPSET_ENTRY_BLOCK_LIMIT})."
            ),
            fallback_behavior: Some("Listas maiores que 200 itens serão persistidas via loadfile.".to_owned()),
        });
    }

    compiled
}

fn push_ipset_section(
    name: &str,
    family: &str,
    match_kind: &str,
    entries: Vec<String>,
    out: &mut Vec<UciSection>,
    loadfile_blocks: &mut Vec<(String, Vec<String>)>,
) {
    let mut sec = UciSection::new(name, "ipset", false);
    sec.options.insert("name".to_owned(), name.to_owned());
    sec.options.insert("family".to_owned(), family.to_owned());
    sec.lists
        .insert("match".to_owned(), vec![match_kind.to_owned()]);

    if entries.len() > IPSET_LOADFILE_THRESHOLD {
        let path = format!("{SETS_LOADFILE_DIR}/{name}.txt");
        sec.options.insert("loadfile".to_owned(), path.clone());
        loadfile_blocks.push((path, entries));
    } else {
        sec.lists.insert("entry".to_owned(), entries);
    }
    out.push(sec);
}

fn resolve_wan_zone_name(
    desired: &CanonicalRuleset,
    zone_name_by_id: &BTreeMap<String, String>,
) -> String {
    if let Some(wan) = desired.zones.iter().find(|z| z.role == ZoneRole::Wan) {
        if let Some(mapped) = zone_name_by_id.get(&wan.id) {
            return mapped.clone();
        }
    }
    if let Some(mapped) = zone_name_by_id.get("wan") {
        return mapped.clone();
    }
    "wan".to_owned()
}

/// Normaliza entradas de `ManagementGuard` / `management_endpoints` aceitando
/// CIDR, IP puro, `SocketAddr` (`10.8.0.1:3333` / `[2001:db8::1]:3333`) ou URL
/// `http(s)://ip[:port]`, removendo a porta para não quebrar `fw4 check`.
fn normalize_management_cidr(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(net) = trimmed.parse::<ipnet::IpNet>() {
        return Some(net.to_string());
    }
    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        return Some(ip.to_string());
    }
    if let Ok(sock) = trimmed.parse::<std::net::SocketAddr>() {
        return Some(sock.ip().to_string());
    }
    if let Some(rest) = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
    {
        let host_port = rest.split('/').next().unwrap_or_default();
        if let Ok(sock) = host_port.parse::<std::net::SocketAddr>() {
            return Some(sock.ip().to_string());
        }
        let host = host_port.trim_start_matches('[').trim_end_matches(']');
        if let Ok(ip) = host.parse::<IpAddr>() {
            return Some(ip.to_string());
        }
    }
    None
}

fn emit_management_guard(
    desired: &CanonicalRuleset,
    ctx: &CompileContext,
    wan_zone_name: &str,
    out: &mut Vec<UciSection>,
    warnings: &mut Vec<DriverDiagnostic>,
) -> ManagementGuardSummary {
    let guard = &desired.management_guard;
    let mut cidrs = Vec::new();
    for raw in guard
        .preserve_management_cidrs
        .iter()
        .chain(ctx.target_meta.management_endpoints.iter())
    {
        if let Some(normalized) = normalize_management_cidr(raw) {
            if !cidrs.contains(&normalized) {
                cidrs.push(normalized);
            }
        }
    }

    if guard.enabled {
        let ports: Vec<u16> = if guard.preserve_ssh_ports.is_empty() {
            vec![22]
        } else {
            guard.preserve_ssh_ports.clone()
        };
        let port_list = ports
            .iter()
            .map(u16::to_string)
            .collect::<Vec<_>>()
            .join(" ");

        let mut sec = UciSection::new("nm_g_ssh", "rule", false);
        sec.options.insert(
            "name".to_owned(),
            "nm:guard:ssh Acesso gerencia SSH".to_owned(),
        );
        sec.options.insert("enabled".to_owned(), "1".to_owned());
        sec.options.insert("src".to_owned(), "*".to_owned());
        sec.lists.insert("proto".to_owned(), vec!["tcp".to_owned()]);
        sec.options.insert("dest_port".to_owned(), port_list);
        if !cidrs.is_empty() {
            sec.lists.insert("src_ip".to_owned(), cidrs.clone());
        }
        sec.options.insert("target".to_owned(), "ACCEPT".to_owned());
        out.push(sec);

        if !cidrs.is_empty() {
            let mut out_sec = UciSection::new("nm_g_mgmt_out", "rule", false);
            out_sec.options.insert(
                "name".to_owned(),
                "nm:guard:mgmt_out Saida gerencia central".to_owned(),
            );
            out_sec.options.insert("enabled".to_owned(), "1".to_owned());
            out_sec.options.insert("src".to_owned(), "*".to_owned());
            out_sec
                .options
                .insert("dest".to_owned(), wan_zone_name.to_owned());
            out_sec.lists.insert("dest_ip".to_owned(), cidrs.clone());
            out_sec
                .options
                .insert("target".to_owned(), "ACCEPT".to_owned());
            out.push(out_sec);
        }

        warnings.push(DriverDiagnostic {
            code: DriverDiagnosticCode::ManagementGuardInjected,
            severity: DiagnosticSeverity::Info,
            item_id: Some("nm_g_ssh".to_owned()),
            field: None,
            message: "Regra anti-lockout (nm_g_ssh) injetada no topo antes dos bloqueios rápidos e regras de drop.".to_owned(),
            fallback_behavior: None,
        });
    } else {
        warnings.push(DriverDiagnostic {
            code: DriverDiagnosticCode::ManagementGuardViolation,
            severity: DiagnosticSeverity::Warning,
            item_id: None,
            field: Some("managementGuard.enabled".to_owned()),
            message: "Proteção anti-lockout (ManagementGuard) está desativada. Risco elevado de perda de acesso SSH.".to_owned(),
            fallback_behavior: Some("Commit-confirm obrigatório com rollback automático em 60 s.".to_owned()),
        });
    }

    let egress_preserved = guard.enabled && !cidrs.is_empty();
    ManagementGuardSummary {
        enabled: guard.enabled,
        ssh_ports: if guard.preserve_ssh_ports.is_empty() {
            vec![22]
        } else {
            guard.preserve_ssh_ports.clone()
        },
        management_cidrs: cidrs,
        agent_egress_preserved: egress_preserved,
        established_preserved: true,
    }
}

fn emit_quick_block_rules(ipv6_enabled: bool, wan_zone_name: &str, out: &mut Vec<UciSection>) {
    let mut specs = vec![
        (
            "nm_r_qblock_in_v4",
            "nm:qblock00 Bloqueio rapido entrada IPv4",
            "ipv4",
            wan_zone_name,
            None,
            format!("{QB_IN_V4} src"),
        ),
        (
            "nm_r_qblock_out_v4",
            "nm:qblock00 Bloqueio rapido saida IPv4",
            "ipv4",
            "*",
            Some(wan_zone_name),
            format!("{QB_OUT_V4} dest"),
        ),
    ];
    if ipv6_enabled {
        specs.push((
            "nm_r_qblock_in_v6",
            "nm:qblock00 Bloqueio rapido entrada IPv6",
            "ipv6",
            wan_zone_name,
            None,
            format!("{QB_IN_V6} src"),
        ));
        specs.push((
            "nm_r_qblock_out_v6",
            "nm:qblock00 Bloqueio rapido saida IPv6",
            "ipv6",
            "*",
            Some(wan_zone_name),
            format!("{QB_OUT_V6} dest"),
        ));
    }

    for (sec_id, name, family, src, dest, ipset_expr) in specs {
        let mut sec = UciSection::new(sec_id, "rule", false);
        sec.options.insert("name".to_owned(), name.to_owned());
        sec.options.insert("enabled".to_owned(), "1".to_owned());
        sec.options.insert("family".to_owned(), family.to_owned());
        sec.options.insert("src".to_owned(), src.to_owned());
        if let Some(d) = dest {
            sec.options.insert("dest".to_owned(), d.to_owned());
        }
        sec.options.insert("ipset".to_owned(), ipset_expr);
        sec.options.insert("log".to_owned(), "1".to_owned());
        sec.options.insert(
            "log_prefix".to_owned(),
            format_system_log_prefix("qblock00", "drop"),
        );
        sec.options.insert(
            "log_limit".to_owned(),
            format!("{DEFAULT_LOG_RATE_PER_MIN}/minute"),
        );
        sec.options.insert("target".to_owned(), "DROP".to_owned());
        out.push(sec);
    }
}

fn emit_rules(
    desired: &CanonicalRuleset,
    ctx: &CompileContext,
    zone_name_by_id: &BTreeMap<String, String>,
    compiled_groups: &BTreeMap<String, CompiledGroupInfo>,
    out: &mut Vec<UciSection>,
    warnings: &mut Vec<DriverDiagnostic>,
    blockers: &mut Vec<DriverDiagnostic>,
) {
    let mut sorted_rules: Vec<&FirewallRule> = desired.rules.iter().collect();
    sorted_rules.sort_by(|a, b| a.priority.cmp(&b.priority).then_with(|| a.id.cmp(&b.id)));

    let svc_group_map: BTreeMap<&str, &[ServiceEntry]> = desired
        .service_groups
        .iter()
        .map(|g| (g.id.as_str(), g.entries.as_slice()))
        .collect();

    for rule in sorted_rules {
        // Expiração determinística via `ctx.now` (ADR 028).
        if let Some(exp) = rule.expires_at {
            if exp <= ctx.now {
                warnings.push(DriverDiagnostic {
                    code: DriverDiagnosticCode::RuleExpiredOmitted,
                    severity: DiagnosticSeverity::Info,
                    item_id: Some(rule.id.to_string()),
                    field: Some("expiresAt".to_owned()),
                    message: format!(
                        "Regra '{}' expirada em {} foi omitida da compilação.",
                        rule.name,
                        exp.to_rfc3339()
                    ),
                    fallback_behavior: Some("Não aplicada no roteador.".to_owned()),
                });
                continue;
            }
        }

        // Valida MAC em direção Output.
        if rule.direction == RuleDirection::Output
            && address_match_has_mac(&rule.src, &desired.address_groups)
        {
            blockers.push(DriverDiagnostic {
                code: DriverDiagnosticCode::UnsupportedMacInOutput,
                severity: DiagnosticSeverity::Blocker,
                item_id: Some(rule.id.to_string()),
                field: Some("src".to_owned()),
                message: format!(
                    "Regra '{}' usa filtro por MAC na direção 'output', não suportado no kernel/fw4.",
                    rule.name
                ),
                fallback_behavior: None,
            });
            continue;
        }

        // Expande `ServiceMatch` (fail-closed se GroupRef inexistente ou vazio).
        let service_slices = match resolve_service_entries(rule, &svc_group_map) {
            Ok(slices) => slices,
            Err(msg) => {
                blockers.push(DriverDiagnostic {
                    code: DriverDiagnosticCode::ServiceGroupExpanded,
                    severity: DiagnosticSeverity::Blocker,
                    item_id: Some(rule.id.to_string()),
                    field: Some("service".to_owned()),
                    message: msg,
                    fallback_behavior: None,
                });
                continue;
            }
        };
        if service_slices.len() > 1 {
            warnings.push(DriverDiagnostic {
                code: DriverDiagnosticCode::ServiceGroupExpanded,
                severity: DiagnosticSeverity::Info,
                item_id: Some(rule.id.to_string()),
                field: Some("service".to_owned()),
                message: format!(
                    "Regra '{}' usa grupo de serviços multi-protocolo e foi expandida em {} seções UCI.",
                    rule.name,
                    service_slices.len()
                ),
                fallback_behavior: Some("Semântica integral preservada.".to_owned()),
            });
        }

        // Resolve sets de origem/destino (fail-closed se GroupRef inexistente, vazio ou incompatível).
        let family_variants = match resolve_rule_family_variants(
            rule,
            compiled_groups,
            desired.defaults.ipv6_enabled,
        ) {
            Ok(variants) => variants,
            Err((field, msg)) => {
                blockers.push(DriverDiagnostic {
                    code: DriverDiagnosticCode::IpsetMixedFamilySplit,
                    severity: DiagnosticSeverity::Blocker,
                    item_id: Some(rule.id.to_string()),
                    field: Some(field),
                    message: msg,
                    fallback_behavior: None,
                });
                continue;
            }
        };

        let rule8 = rule_short_id(rule.id);
        let mut variant_idx = 0usize;
        let total_variants = service_slices.len() * family_variants.len();

        for svc_entry in &service_slices {
            for (eff_family, src_set_override, dest_set_override) in &family_variants {
                let sec_id = if total_variants == 1 {
                    format!("nm_r_{rule8}")
                } else {
                    format!("nm_r_{rule8}_{variant_idx}")
                };
                variant_idx += 1;

                let sec = build_uci_rule_section(
                    rule,
                    &sec_id,
                    &rule8,
                    *eff_family,
                    svc_entry.as_ref(),
                    src_set_override.as_deref(),
                    dest_set_override.as_deref(),
                    zone_name_by_id,
                    warnings,
                );
                out.push(sec);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn build_uci_rule_section(
    rule: &FirewallRule,
    sec_id: &str,
    rule8: &str,
    family: IpFamily,
    svc: Option<&ServiceEntry>,
    src_set: Option<&str>,
    dest_set: Option<&str>,
    zone_name_by_id: &BTreeMap<String, String>,
    warnings: &mut Vec<DriverDiagnostic>,
) -> UciSection {
    let mut sec = UciSection::new(sec_id, "rule", false);
    let label = sanitize_label(&rule.name, 48);
    sec.options
        .insert("name".to_owned(), format!("nm:{rule8} {label}"));
    sec.options
        .insert("enabled".to_owned(), bool_uci(rule.enabled).to_owned());
    sec.options
        .insert("family".to_owned(), family_str(family).to_owned());

    let map_zone = |z: &str| -> String {
        zone_name_by_id
            .get(z)
            .cloned()
            .unwrap_or_else(|| sanitize_slug(z, 15))
    };

    match rule.direction {
        RuleDirection::Input => {
            let src = rule
                .src_zone
                .as_deref()
                .map(map_zone)
                .unwrap_or_else(|| "*".to_owned());
            sec.options.insert("src".to_owned(), src);
        }
        RuleDirection::Output => {
            let dest = rule
                .dest_zone
                .as_deref()
                .map(map_zone)
                .unwrap_or_else(|| "*".to_owned());
            sec.options.insert("dest".to_owned(), dest);
        }
        RuleDirection::Forward => {
            let src = rule
                .src_zone
                .as_deref()
                .map(map_zone)
                .unwrap_or_else(|| "*".to_owned());
            let dest = rule
                .dest_zone
                .as_deref()
                .map(map_zone)
                .unwrap_or_else(|| "*".to_owned());
            sec.options.insert("src".to_owned(), src);
            sec.options.insert("dest".to_owned(), dest);
        }
    }

    // Endereços de origem (inline ou ipset).
    apply_address_match_to_uci(
        &rule.src,
        src_set,
        "src_ip",
        Some("src_mac"),
        "src",
        family,
        &mut sec,
        warnings,
        &rule.id.to_string(),
    );

    // Endereços de destino (inline ou ipset).
    apply_address_match_to_uci(
        &rule.dest,
        dest_set,
        "dest_ip",
        None,
        "dest",
        family,
        &mut sec,
        warnings,
        &rule.id.to_string(),
    );

    // Serviço / protocolo / portas / ICMP types.
    if let Some(entry) = svc {
        let protos = protocol_to_uci(entry.protocol);
        if !protos.is_empty() {
            sec.lists.insert("proto".to_owned(), protos);
        }
        if !entry.ports.is_empty() {
            let rendered = format_ports_uci(&entry.ports);
            sec.options.insert("dest_port".to_owned(), rendered);
        }
        if !entry.icmp_types.is_empty() {
            sec.lists
                .insert("icmp_type".to_owned(), entry.icmp_types.clone());
        }
    }

    // Rate-limit.
    if let Some(rl) = &rule.rate_limit {
        let unit = match rl.per {
            TimeUnit::Second => "second",
            TimeUnit::Minute => "minute",
            TimeUnit::Hour => "hour",
        };
        sec.options
            .insert("limit".to_owned(), format!("{}/{unit}", rl.count));
        if let Some(burst) = rl.burst {
            sec.options
                .insert("limit_burst".to_owned(), burst.to_string());
        }
    }

    // Schedule.
    if let Some(sched) = &rule.schedule {
        let fmt_time = |t: &str| -> String {
            if t.matches(':').count() == 1 {
                format!("{t}:00")
            } else {
                t.to_owned()
            }
        };
        sec.options
            .insert("start_time".to_owned(), fmt_time(&sched.start_time));
        sec.options
            .insert("stop_time".to_owned(), fmt_time(&sched.stop_time));
        if !sched.weekdays.is_empty() {
            let days = sched
                .weekdays
                .iter()
                .map(|w| match w {
                    Weekday::Mon => "Mon",
                    Weekday::Tue => "Tue",
                    Weekday::Wed => "Wed",
                    Weekday::Thu => "Thu",
                    Weekday::Fri => "Fri",
                    Weekday::Sat => "Sat",
                    Weekday::Sun => "Sun",
                })
                .collect::<Vec<_>>()
                .join(" ");
            sec.options.insert("weekdays".to_owned(), days);
        }
        sec.options
            .insert("utc_time".to_owned(), bool_uci(sched.utc).to_owned());
    }

    // Logging padronizado (`NM_FW:<rule8>:<verdict> `) sempre com `log_limit`.
    let target_str = match &rule.action {
        RuleAction::Accept => "ACCEPT",
        RuleAction::Drop => "DROP",
        RuleAction::Reject { .. } => "REJECT",
    };
    if rule.log.enabled {
        let prefix = rule
            .log
            .prefix
            .as_deref()
            .filter(|p| !p.trim().is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format_log_prefix(rule.id, &rule.action));
        let rate = rule
            .log
            .rate_limit_per_min
            .unwrap_or(DEFAULT_LOG_RATE_PER_MIN)
            .max(1);
        sec.options.insert("log".to_owned(), "1".to_owned());
        sec.options.insert("log_prefix".to_owned(), prefix);
        sec.options
            .insert("log_limit".to_owned(), format!("{rate}/minute"));
    }

    sec.options
        .insert("target".to_owned(), target_str.to_owned());
    sec
}

#[allow(clippy::too_many_arguments)]
fn apply_address_match_to_uci(
    addr_match: &AddressMatch,
    set_override: Option<&str>,
    ip_list_key: &str,
    mac_list_key: Option<&str>,
    dir_tag: &str,
    family: IpFamily,
    sec: &mut UciSection,
    warnings: &mut Vec<DriverDiagnostic>,
    rule_id: &str,
) {
    let neg_prefix = if addr_match.negate { "!" } else { "" };

    if let Some(set_name) = set_override {
        sec.lists
            .entry("ipset".to_owned())
            .or_default()
            .push(format!("{neg_prefix}{set_name} {dir_tag}"));
        return;
    }

    if let AddressMatchKind::Inline { entries } = &addr_match.match_kind {
        let mut ips = Vec::new();
        let mut macs = Vec::new();
        for entry in entries {
            match entry {
                AddressEntry::Ip { ip } => {
                    if family_allows_ip(family, *ip) {
                        ips.push(format!("{neg_prefix}{ip}"));
                    }
                }
                AddressEntry::Cidr { cidr } => {
                    let is_v6 = cidr.contains(':');
                    if (family == IpFamily::Ipv4 && is_v6) || (family == IpFamily::Ipv6 && !is_v6) {
                        continue;
                    }
                    ips.push(format!("{neg_prefix}{cidr}"));
                }
                AddressEntry::Range { start, end } => {
                    if family_allows_ip(family, *start) {
                        ips.push(format!("{neg_prefix}{start}-{end}"));
                    }
                }
                AddressEntry::Mac { mac } => {
                    if mac_list_key.is_some() {
                        macs.push(mac.to_ascii_lowercase());
                    }
                }
                AddressEntry::Fqdn { hostname } => {
                    warnings.push(DriverDiagnostic {
                        code: DriverDiagnosticCode::UnsupportedFqdnStaticOnly,
                        severity: DiagnosticSeverity::Warning,
                        item_id: Some(rule_id.to_owned()),
                        field: Some(ip_list_key.to_owned()),
                        message: format!(
                            "FQDN '{hostname}' em regra inline não é resolvido dinamicamente no fw4."
                        ),
                        fallback_behavior: Some("Omitido na regra UCI; use IP/CIDR.".to_owned()),
                    });
                }
                AddressEntry::Country { .. } => {}
            }
        }
        if !ips.is_empty() {
            sec.lists.insert(ip_list_key.to_owned(), ips);
        }
        if let Some(mk) = mac_list_key {
            if !macs.is_empty() {
                sec.lists.insert(mk.to_owned(), macs);
            }
        }
    }
}

fn emit_nat_rules(
    desired: &CanonicalRuleset,
    zone_name_by_id: &BTreeMap<String, String>,
    compiled_groups: &BTreeMap<String, CompiledGroupInfo>,
    out: &mut Vec<UciSection>,
    warnings: &mut Vec<DriverDiagnostic>,
    blockers: &mut Vec<DriverDiagnostic>,
) {
    let mut sorted_nats: Vec<&NatRule> = desired.nat_rules.iter().collect();
    sorted_nats.sort_by(|a, b| a.priority.cmp(&b.priority).then_with(|| a.id.cmp(&b.id)));

    let map_zone = |z: &str| -> String {
        zone_name_by_id
            .get(z)
            .cloned()
            .unwrap_or_else(|| sanitize_slug(z, 15))
    };

    let resolve_nat_src_set = |addr_match: &AddressMatch,
                               nat_id: uuid::Uuid,
                               nat_name: &str,
                               field: &str,
                               blockers: &mut Vec<DriverDiagnostic>|
     -> Result<Option<String>, ()> {
        let AddressMatchKind::GroupRef { group_id } = &addr_match.match_kind else {
            return Ok(None);
        };
        let resolved = compiled_groups
            .get(group_id)
            .and_then(|g| g.v4_set.clone().or_else(|| g.v6_set.clone()));
        if let Some(set_name) = resolved {
            Ok(Some(set_name))
        } else {
            blockers.push(DriverDiagnostic {
                code: DriverDiagnosticCode::IpsetMixedFamilySplit,
                severity: DiagnosticSeverity::Blocker,
                item_id: Some(nat_id.to_string()),
                field: Some(field.to_owned()),
                message: format!(
                    "Regra NAT '{}' referencia grupo '{}' inexistente ou sem entradas compatíveis (bloqueado para evitar fail-open).",
                    nat_name, group_id
                ),
                fallback_behavior: None,
            });
            Err(())
        }
    };

    for nat in sorted_nats {
        let rule8 = rule_short_id(nat.id);
        let label = sanitize_label(&nat.name, 48);

        match &nat.nat {
            NatKind::PortForward {
                src_zone,
                proto,
                external_port,
                internal_ip,
                internal_port,
                dest_zone,
                src_dip,
                reflection,
                allowed_src,
            } => {
                let Some(dest_z) = dest_zone.as_deref().filter(|s| !s.trim().is_empty()) else {
                    blockers.push(DriverDiagnostic {
                        code: DriverDiagnosticCode::OpenwrtRedirectMissingDestZone,
                        severity: DiagnosticSeverity::Blocker,
                        item_id: Some(nat.id.to_string()),
                        field: Some("destZone".to_owned()),
                        message: format!(
                            "Port Forward '{}' exige 'destZone' (ex.: 'lan') para gerar 'config redirect' no OpenWrt fw4.",
                            nat.name
                        ),
                        fallback_behavior: None,
                    });
                    continue;
                };
                let Ok(src_set) =
                    resolve_nat_src_set(allowed_src, nat.id, &nat.name, "allowedSrc", blockers)
                else {
                    continue;
                };

                let mut sec = UciSection::new(format!("nm_d_{rule8}"), "redirect", false);
                sec.options
                    .insert("name".to_owned(), format!("nm:{rule8} {label}"));
                sec.options
                    .insert("enabled".to_owned(), bool_uci(nat.enabled).to_owned());
                sec.options.insert("target".to_owned(), "DNAT".to_owned());
                sec.options.insert("src".to_owned(), map_zone(src_zone));
                sec.options.insert("dest".to_owned(), map_zone(dest_z));
                let protos = protocol_to_uci(*proto);
                if !protos.is_empty() {
                    sec.lists.insert("proto".to_owned(), protos);
                }
                sec.options
                    .insert("src_dport".to_owned(), format_port_spec(external_port));
                sec.options
                    .insert("dest_ip".to_owned(), internal_ip.to_string());
                if let Some(ip) = internal_port {
                    sec.options
                        .insert("dest_port".to_owned(), format_port_spec(ip));
                }
                if let Some(dip) = src_dip.as_deref().filter(|s| !s.trim().is_empty()) {
                    sec.options.insert("src_dip".to_owned(), dip.to_owned());
                }
                sec.options
                    .insert("reflection".to_owned(), bool_uci(*reflection).to_owned());
                if nat.log {
                    sec.options.insert("log".to_owned(), "1".to_owned());
                }
                apply_address_match_to_uci(
                    allowed_src,
                    src_set.as_deref(),
                    "src_ip",
                    None,
                    "src",
                    IpFamily::Any,
                    &mut sec,
                    warnings,
                    &nat.id.to_string(),
                );
                out.push(sec);
            }
            NatKind::Masquerade { out_zone, src } => {
                let Ok(src_set) = resolve_nat_src_set(src, nat.id, &nat.name, "src", blockers)
                else {
                    continue;
                };
                let mut sec = UciSection::new(format!("nm_n_{rule8}"), "nat", false);
                sec.options
                    .insert("name".to_owned(), format!("nm:{rule8} {label}"));
                sec.options
                    .insert("enabled".to_owned(), bool_uci(nat.enabled).to_owned());
                sec.options
                    .insert("target".to_owned(), "MASQUERADE".to_owned());
                sec.options.insert("src".to_owned(), map_zone(out_zone));
                apply_address_match_to_uci(
                    src,
                    src_set.as_deref(),
                    "src_ip",
                    None,
                    "src",
                    IpFamily::Any,
                    &mut sec,
                    warnings,
                    &nat.id.to_string(),
                );
                out.push(sec);
            }
            NatKind::Snat {
                out_zone,
                src,
                to_ip,
            } => {
                let Ok(src_set) = resolve_nat_src_set(src, nat.id, &nat.name, "src", blockers)
                else {
                    continue;
                };
                let mut sec = UciSection::new(format!("nm_n_{rule8}"), "nat", false);
                sec.options
                    .insert("name".to_owned(), format!("nm:{rule8} {label}"));
                sec.options
                    .insert("enabled".to_owned(), bool_uci(nat.enabled).to_owned());
                sec.options.insert("target".to_owned(), "SNAT".to_owned());
                sec.options.insert("src".to_owned(), map_zone(out_zone));
                sec.options.insert("snat_ip".to_owned(), to_ip.to_string());
                apply_address_match_to_uci(
                    src,
                    src_set.as_deref(),
                    "src_ip",
                    None,
                    "src",
                    IpFamily::Any,
                    &mut sec,
                    warnings,
                    &nat.id.to_string(),
                );
                out.push(sec);
            }
        }
    }
}

/// Renderiza uma seção UCI como linhas idempotentes de `uci batch`.
fn render_uci_section(sec: &UciSection, out: &mut Vec<String>) {
    out.push(format!("set firewall.{}={}", sec.id, sec.section_type));
    for (key, value) in &sec.options {
        out.push(format!(
            "set firewall.{}.{key}='{}'",
            sec.id,
            escape_uci(value)
        ));
    }
    for (key, values) in &sec.lists {
        out.push(format!("delete firewall.{}.{key}", sec.id));
        for val in values {
            out.push(format!(
                "add_list firewall.{}.{key}='{}'",
                sec.id,
                escape_uci(val)
            ));
        }
    }
}

fn resolve_service_entries(
    rule: &FirewallRule,
    svc_group_map: &BTreeMap<&str, &[ServiceEntry]>,
) -> Result<Vec<Option<ServiceEntry>>, String> {
    match &rule.service.match_kind {
        ServiceMatchKind::Any => Ok(vec![None]),
        ServiceMatchKind::Inline { entries } if entries.is_empty() => Ok(vec![None]),
        ServiceMatchKind::Inline { entries } => Ok(entries.iter().cloned().map(Some).collect()),
        ServiceMatchKind::GroupRef { group_id } => match svc_group_map.get(group_id.as_str()) {
            Some(entries) if !entries.is_empty() => {
                Ok(entries.iter().cloned().map(Some).collect())
            }
            _ => Err(format!(
                "Regra '{}' referencia grupo de serviços '{}' inexistente ou vazio (bloqueado para evitar fail-open).",
                rule.name, group_id
            )),
        },
    }
}

type RuleFamilyVariant = (IpFamily, Option<String>, Option<String>);

fn resolve_rule_family_variants(
    rule: &FirewallRule,
    compiled_groups: &BTreeMap<String, CompiledGroupInfo>,
    ipv6_enabled: bool,
) -> Result<Vec<RuleFamilyVariant>, (String, String)> {
    let src_group = match &rule.src.match_kind {
        AddressMatchKind::GroupRef { group_id } => match compiled_groups.get(group_id) {
            Some(info) => Some(info),
            None => {
                return Err((
                    "src".to_owned(),
                    format!(
                        "Regra '{}' referencia grupo de endereços de origem '{}' inexistente ou vazio (bloqueado para evitar fail-open).",
                        rule.name, group_id
                    ),
                ));
            }
        },
        _ => None,
    };
    let dest_group = match &rule.dest.match_kind {
        AddressMatchKind::GroupRef { group_id } => match compiled_groups.get(group_id) {
            Some(info) => Some(info),
            None => {
                return Err((
                    "dest".to_owned(),
                    format!(
                        "Regra '{}' referencia grupo de endereços de destino '{}' inexistente ou vazio (bloqueado para evitar fail-open).",
                        rule.name, group_id
                    ),
                ));
            }
        },
        _ => None,
    };

    if src_group.is_none() && dest_group.is_none() {
        return Ok(vec![(rule.family, None, None)]);
    }

    let mut variants = Vec::new();
    let wants_v4 = matches!(rule.family, IpFamily::Any | IpFamily::Ipv4);
    let wants_v6 = ipv6_enabled && matches!(rule.family, IpFamily::Any | IpFamily::Ipv6);

    if wants_v4 {
        let s4 = src_group.and_then(|g| g.v4_set.clone().or_else(|| g.mac_set.clone()));
        let d4 = dest_group.and_then(|g| g.v4_set.clone());
        if (src_group.is_none() || s4.is_some()) && (dest_group.is_none() || d4.is_some()) {
            variants.push((IpFamily::Ipv4, s4, d4));
        }
    }
    if wants_v6 {
        let s6 = src_group.and_then(|g| g.v6_set.clone());
        let d6 = dest_group.and_then(|g| g.v6_set.clone());
        if (src_group.is_none() || s6.is_some()) && (dest_group.is_none() || d6.is_some()) {
            variants.push((IpFamily::Ipv6, s6, d6));
        }
    }

    if variants.is_empty() {
        return Err((
            if src_group.is_some() { "src" } else { "dest" }.to_owned(),
            format!(
                "Regra '{}' referencia grupo(s) sem entradas compatíveis com a família {:?} (bloqueado para evitar fail-open).",
                rule.name, rule.family
            ),
        ));
    }
    Ok(variants)
}

fn address_match_has_mac(addr_match: &AddressMatch, groups: &[AddressGroup]) -> bool {
    match &addr_match.match_kind {
        AddressMatchKind::Any => false,
        AddressMatchKind::Inline { entries } => entries
            .iter()
            .any(|e| matches!(e, AddressEntry::Mac { .. })),
        AddressMatchKind::GroupRef { group_id } => {
            groups.iter().find(|g| g.id == *group_id).is_some_and(|g| {
                g.entries
                    .iter()
                    .any(|e| matches!(e, AddressEntry::Mac { .. }))
            })
        }
    }
}

const fn policy_str(action: PolicyAction) -> &'static str {
    match action {
        PolicyAction::Accept => "ACCEPT",
        PolicyAction::Drop => "DROP",
        PolicyAction::Reject => "REJECT",
    }
}

const fn family_str(family: IpFamily) -> &'static str {
    match family {
        IpFamily::Any => "any",
        IpFamily::Ipv4 => "ipv4",
        IpFamily::Ipv6 => "ipv6",
    }
}

const fn bool_uci(val: bool) -> &'static str {
    if val {
        "1"
    } else {
        "0"
    }
}

fn family_allows_ip(family: IpFamily, ip: IpAddr) -> bool {
    match family {
        IpFamily::Any => true,
        IpFamily::Ipv4 => ip.is_ipv4(),
        IpFamily::Ipv6 => ip.is_ipv6(),
    }
}

fn protocol_to_uci(proto: Protocol) -> Vec<String> {
    match proto {
        Protocol::Tcp => vec!["tcp".to_owned()],
        Protocol::Udp => vec!["udp".to_owned()],
        Protocol::TcpUdp => vec!["tcp".to_owned(), "udp".to_owned()],
        Protocol::Icmp => vec!["icmp".to_owned()],
        Protocol::Icmpv6 => vec!["icmpv6".to_owned()],
        Protocol::Any => vec!["all".to_owned()],
    }
}

fn format_port_spec(spec: &PortSpec) -> String {
    match spec {
        PortSpec::Single { port } => port.to_string(),
        PortSpec::Range { start, end } => format!("{start}-{end}"),
    }
}

fn format_ports_uci(specs: &[PortSpec]) -> String {
    specs
        .iter()
        .map(format_port_spec)
        .collect::<Vec<_>>()
        .join(" ")
}
