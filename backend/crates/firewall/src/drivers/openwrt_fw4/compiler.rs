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
            unique_slug,
        },
        ApplyPlan, ArtifactFormat, CompileContext, DiagnosticSeverity, DriverDiagnostic,
        DriverDiagnosticCode, ManagementGuardSummary, RenderedArtifact,
    },
    model::{
        AddressEntry, AddressGroup, AddressMatch, AddressMatchKind, CanonicalRuleset, FirewallRule,
        IpFamily, NatKind, NatRule, PolicyAction, PortSpec, Protocol, RuleAction, RuleDirection,
        RuleOrigin, ServiceEntry, ServiceMatchKind, TimeUnit, Weekday, ZoneRole,
    },
};

use super::{
    parser::{parse_family, parse_uci_show},
    uci::{
        compute_managed_state_hash, deterministic_uuid, is_managed_section, sanitize_label,
        UciDocument, UciSection, DEFAULT_CONFIRM_TIMEOUT_SECS, DEFAULT_LOG_RATE_PER_MIN,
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
    mac_set_v6: Option<String>,
    v4_entries: Vec<String>,
    v6_entries: Vec<String>,
    mac_entries: Vec<String>,
}

/// Variante de família + sets/MACs inline resolvida para uma regra UCI.
#[derive(Debug, Clone)]
struct RuleFamilyVariant {
    family: IpFamily,
    src_set: Option<String>,
    dest_set: Option<String>,
    inline_src_macs: Option<Vec<String>>,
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

    // 2. Parseia o snapshot UCI observado (se houver) para limpeza cirúrgica de `nm_*`
    // e conciliação segura de seções de fábrica conflitantes/adotadas.
    let observed_doc: Option<UciDocument> = ctx
        .observed
        .as_ref()
        .map(|obs| parse_uci_show(&obs.raw_snapshot));
    let existing_managed: BTreeSet<String> = observed_doc
        .as_ref()
        .map(|doc| doc.managed_section_ids().into_iter().collect())
        .unwrap_or_default();
    let has_external_vpn_zone = observed_doc.as_ref().is_some_and(|doc| {
        doc.sections.iter().any(|sec| {
            !is_managed_section(&sec.id)
                && sec.section_type == "zone"
                && (sec.id.eq_ignore_ascii_case("vpn_netmonitor")
                    || sec
                        .option("name")
                        .is_some_and(|n| n.eq_ignore_ascii_case("vpn_netmonitor")))
        })
    });

    let mut emitted_sections = Vec::<UciSection>::new();
    let mut loadfile_blocks = Vec::<(String, Vec<String>)>::new();

    // 3. Defaults.
    emit_defaults(desired, &mut emitted_sections, &mut warnings);

    // 4. Zonas (`nm_z_<slug>`).
    let zone_name_by_id = emit_zones(
        desired,
        has_external_vpn_zone,
        &mut emitted_sections,
        &mut warnings,
    );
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

    // Conciliação de seções de fábrica conflitantes (`defaults`, zonas de mesmo nome)
    // ou explicitamente adotadas na importação (`forwarding`/`rule`/`redirect`/`nat`),
    // preservando integralmente seções externas (`vpn_netmonitor`, `include`, regras
    // `UnsupportedRaw` como `Allow-IGMP`/`Allow-IPSec-ESP`/`MARK`).
    let reconciled_factory_ids = observed_doc
        .as_ref()
        .map(|doc| collect_reconciled_factory_sections(doc, desired, &emitted_sections))
        .unwrap_or_default();
    if !reconciled_factory_ids.is_empty() {
        lines.push("# Conciliacao de secoes de fabrica adotadas ou conflitantes".to_owned());
        for sec_id in &reconciled_factory_ids {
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
    out.push(sec);
}

fn emit_zones(
    desired: &CanonicalRuleset,
    has_external_vpn_zone: bool,
    out: &mut Vec<UciSection>,
    warnings: &mut Vec<DriverDiagnostic>,
) -> BTreeMap<String, String> {
    let mut name_by_id = BTreeMap::new();
    let mut used_zone_slugs = BTreeSet::new();
    for zone in &desired.zones {
        // Nome da zona no fw4 precisa ser curto (<= 15 chars), seguro e sem colisão.
        let zone_name = unique_slug(&zone.id, 15, &mut used_zone_slugs);
        name_by_id.insert(zone.id.clone(), zone_name.clone());

        // Se a zona externa `vpn_netmonitor` já existe no roteador, preserva-a sem
        // emitir `nm_z_vpn_netmonitor` duplicada (evita redefinição de símbolo no fw4).
        if has_external_vpn_zone && zone_name.eq_ignore_ascii_case("vpn_netmonitor") {
            continue;
        }

        let sec_id = format!("nm_z_{zone_name}");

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
            "src_net",
            format!("{LOADFILE_DIR}/fw-qb-in-v4.txt"),
        ),
        (
            QB_OUT_V4,
            "ipv4",
            "dest_net",
            format!("{LOADFILE_DIR}/fw-qb-out-v4.txt"),
        ),
    ];
    if ipv6_enabled {
        specs.push((
            QB_IN_V6,
            "ipv6",
            "src_net",
            format!("{LOADFILE_DIR}/fw-qb-in-v6.txt"),
        ));
        specs.push((
            QB_OUT_V6,
            "ipv6",
            "dest_net",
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
    let mut used_group_slugs = BTreeSet::new();
    let mut total_entries_budget: usize = 0;

    for group in &desired.address_groups {
        if group.is_dynamic_blocklist {
            continue;
        }
        let slug = unique_slug(&group.id, 18, &mut used_group_slugs);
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
                    // No `fw4`, `ipset` com `match='net'` não aceita `start-end` (produz `<ip>/null`);
                    // decompomos a faixa em CIDRs exatos equivalentes.
                    match ip_range_to_cidrs(*start, *end) {
                        Some(cidrs) => {
                            if matches!(start, IpAddr::V6(_)) {
                                v6_entries.extend(cidrs);
                            } else {
                                v4_entries.extend(cidrs);
                            }
                        }
                        None => {
                            blockers.push(DriverDiagnostic {
                                code: DriverDiagnosticCode::IpsetMixedFamilySplit,
                                severity: DiagnosticSeverity::Blocker,
                                item_id: Some(group.id.clone()),
                                field: Some("entries".to_owned()),
                                message: format!(
                                    "Faixa de IPs inválida ({start}-{end}) no grupo '{}' para ipset fw4.",
                                    group.name
                                ),
                                fallback_behavior: None,
                            });
                        }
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
            info.v4_entries = v4_entries.clone();
            push_ipset_section(&name, "ipv4", "net", v4_entries, out, loadfile_blocks);
            info.v4_set = Some(name);
        }
        if !v6_entries.is_empty() && desired.defaults.ipv6_enabled {
            let name = format!("nm_s_{slug}_v6");
            info.v6_entries = v6_entries.clone();
            push_ipset_section(&name, "ipv6", "net", v6_entries, out, loadfile_blocks);
            info.v6_set = Some(name);
        }
        if !mac_entries.is_empty() {
            info.mac_entries = mac_entries.clone();
            // Grupos pequenos de MAC expandem inline via `list src_mac` (nativo para any/ipv4/ipv6 no fw4).
            // Emitimos ipsets dedicados por família (`ipv4` e `ipv6`) para suportar grupos grandes ou negação multi-MAC.
            let name_v4 = format!("nm_s_{slug}_mac");
            push_ipset_section(
                &name_v4,
                "ipv4",
                "mac",
                mac_entries.clone(),
                out,
                loadfile_blocks,
            );
            info.mac_set = Some(name_v4);
            if desired.defaults.ipv6_enabled {
                let name_v6 = format!("nm_s_{slug}_mac_v6");
                push_ipset_section(&name_v6, "ipv6", "mac", mac_entries, out, loadfile_blocks);
                info.mac_set_v6 = Some(name_v6);
            }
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
            // Sem `src`, a regra entra em `chain output` do próprio roteador (e não em `forward`),
            // protegendo o tráfego de saída de gerência com `proto='all'` (incluindo ICMP/WG).
            let mut out_sec = UciSection::new("nm_g_mgmt_out", "rule", false);
            out_sec.options.insert(
                "name".to_owned(),
                "nm:guard:mgmt_out Saida gerencia central".to_owned(),
            );
            out_sec.options.insert("enabled".to_owned(), "1".to_owned());
            out_sec
                .options
                .insert("dest".to_owned(), wan_zone_name.to_owned());
            out_sec
                .lists
                .insert("proto".to_owned(), vec!["all".to_owned()]);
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
    // Quick-block de entrada precisa cobrir TANTO `input_wan` (`dest=None`) QUANTO
    // `forward_wan` (`dest=Some("*")`, impedindo IPs bloqueados de alcançar Port Forwards).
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
            "nm_r_qblock_fwd_in_v4",
            "nm:qblock00 Bloqueio rapido forward entrada IPv4",
            "ipv4",
            wan_zone_name,
            Some("*"),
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
            "nm_r_qblock_fwd_in_v6",
            "nm:qblock00 Bloqueio rapido forward entrada IPv6",
            "ipv6",
            wan_zone_name,
            Some("*"),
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
        // `proto='all'` garante que o `fw4` bloqueie todos os protocolos (incluindo
        // ICMP/ICMPv6), e não apenas o default `tcp udp`.
        sec.lists.insert("proto".to_owned(), vec!["all".to_owned()]);
        // No `fw4`, `option log` aceita string direta como prefixo (`log_prefix` não existe).
        sec.options.insert(
            "log".to_owned(),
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
        // Regras de guarda anti-lockout (`nm_g_*`) são emitidas exclusivamente por
        // `emit_management_guard`, nunca duplicadas em `nm_r_*`.
        if rule.origin == RuleOrigin::SystemGuard {
            continue;
        }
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
            for variant in &family_variants {
                let sec_id = if total_variants == 1 {
                    format!("nm_r_{rule8}")
                } else {
                    format!("nm_r_{rule8}_{variant_idx}")
                };
                variant_idx += 1;

                if let Some(sec) = build_uci_rule_section(
                    rule,
                    &sec_id,
                    &rule8,
                    variant.family,
                    svc_entry.as_ref(),
                    variant.src_set.as_deref(),
                    variant.dest_set.as_deref(),
                    variant.inline_src_macs.as_deref(),
                    zone_name_by_id,
                    compiled_groups,
                    warnings,
                    blockers,
                ) {
                    out.push(sec);
                }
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
    inline_src_macs: Option<&[String]>,
    zone_name_by_id: &BTreeMap<String, String>,
    compiled_groups: &BTreeMap<String, CompiledGroupInfo>,
    warnings: &mut Vec<DriverDiagnostic>,
    blockers: &mut Vec<DriverDiagnostic>,
) -> Option<UciSection> {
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

    // No `fw4`, `option ipset` é escalar (apenas 1 por regra). Quando TANTO `src`
    // quanto `dest` são `GroupRef`, expandimos o menor grupo inline em `src_ip`/`dest_ip`
    // (se couber abaixo do limiar de loadfile) ou bloqueamos (fail-closed) para nunca
    // sobrescrever `sec.options["ipset"]` descartando `src`.
    let (eff_src_set, eff_dest_set, inline_src_from_group, inline_dest_from_group) = match (
        src_set, dest_set,
    ) {
        (Some(s_set), Some(d_set)) => {
            let src_vals = group_inline_entries_for_family(
                &rule.src.match_kind,
                compiled_groups,
                family,
                s_set,
            );
            let dst_vals = group_inline_entries_for_family(
                &rule.dest.match_kind,
                compiled_groups,
                family,
                d_set,
            );
            match (src_vals, dst_vals) {
                (Some((s_ips, s_macs)), Some((d_ips, _)))
                    if (s_ips.len() + s_macs.len()) <= d_ips.len()
                        && (s_ips.len() + s_macs.len()) <= IPSET_LOADFILE_THRESHOLD =>
                {
                    (None, Some(d_set), Some((s_ips, s_macs)), None)
                }
                (_, Some((d_ips, _))) if d_ips.len() <= IPSET_LOADFILE_THRESHOLD => {
                    (Some(s_set), None, None, Some(d_ips))
                }
                (Some((s_ips, s_macs)), _)
                    if (s_ips.len() + s_macs.len()) <= IPSET_LOADFILE_THRESHOLD =>
                {
                    (None, Some(d_set), Some((s_ips, s_macs)), None)
                }
                _ => {
                    blockers.push(DriverDiagnostic {
                            code: DriverDiagnosticCode::IpsetEntryLimitExceeded,
                            severity: DiagnosticSeverity::Blocker,
                            item_id: Some(rule.id.to_string()),
                            field: Some("dest".to_owned()),
                            message: format!(
                                "Regra '{}' usa dois grupos grandes simultaneamente em origem e destino; o fw4 suporta apenas 1 'option ipset' por regra.",
                                rule.name
                            ),
                            fallback_behavior: None,
                        });
                    return None;
                }
            }
        }
        (s, d) => (s, d, None, None),
    };

    // Endereços de origem (MAC inline expandido de grupo, IP inline expandido de grupo, ou ipset).
    if let Some(macs) = inline_src_macs {
        let neg_prefix = if rule.src.negate { "!" } else { "" };
        if !macs.is_empty() {
            sec.lists.insert(
                "src_mac".to_owned(),
                macs.iter().map(|m| format!("{neg_prefix}{m}")).collect(),
            );
        }
    } else if let Some((ips, macs)) = inline_src_from_group {
        let neg_prefix = if rule.src.negate { "!" } else { "" };
        if !ips.is_empty() {
            sec.lists.insert(
                "src_ip".to_owned(),
                ips.into_iter()
                    .map(|v| format!("{neg_prefix}{v}"))
                    .collect(),
            );
        }
        if !macs.is_empty() {
            sec.lists.insert(
                "src_mac".to_owned(),
                macs.into_iter()
                    .map(|v| format!("{neg_prefix}{v}"))
                    .collect(),
            );
        }
    } else if !apply_address_match_to_uci(
        &rule.src,
        eff_src_set,
        "src_ip",
        Some("src_mac"),
        "src",
        family,
        &mut sec,
        warnings,
        blockers,
        &rule.id.to_string(),
        &rule.name,
    ) {
        return None;
    }

    // Endereços de destino (inline, expandido de grupo ou ipset).
    if let Some(ips) = inline_dest_from_group {
        let neg_prefix = if rule.dest.negate { "!" } else { "" };
        if !ips.is_empty() {
            sec.lists.insert(
                "dest_ip".to_owned(),
                ips.into_iter()
                    .map(|v| format!("{neg_prefix}{v}"))
                    .collect(),
            );
        }
    } else if !apply_address_match_to_uci(
        &rule.dest,
        eff_dest_set,
        "dest_ip",
        None,
        "dest",
        family,
        &mut sec,
        warnings,
        blockers,
        &rule.id.to_string(),
        &rule.name,
    ) {
        return None;
    }

    // Serviço / protocolo / portas / ICMP types.
    if let Some(entry) = svc {
        // No `fw4`, `proto='all'` descarta `dest_port` silenciosamente (fail-open).
        // Quando há portas com `Protocol::Any`, compilamos para `tcp udp`.
        let effective_proto = if entry.protocol == Protocol::Any && !entry.ports.is_empty() {
            Protocol::TcpUdp
        } else {
            entry.protocol
        };
        let mut protos = protocol_to_uci(effective_proto);
        let svc_negate = rule.service.negate;
        if svc_negate && entry.ports.is_empty() && entry.icmp_types.is_empty() {
            if effective_proto == Protocol::Any {
                blockers.push(DriverDiagnostic {
                    code: DriverDiagnosticCode::ManagementGuardViolation,
                    severity: DiagnosticSeverity::Blocker,
                    item_id: Some(rule.id.to_string()),
                    field: Some("service".to_owned()),
                    message: format!(
                        "Regra '{}' nega serviço 'Any' sem protocolo/porta específica.",
                        rule.name
                    ),
                    fallback_behavior: None,
                });
                return None;
            }
            protos = protos.into_iter().map(|p| format!("!{p}")).collect();
        }
        if !protos.is_empty() {
            sec.lists.insert("proto".to_owned(), protos);
        }
        if !entry.ports.is_empty() {
            // No `fw4.uc`, `to_array("!80 443")` trata `!` por token:
            // cada porta precisa do prefixo `!` para negar o conjunto inteiro.
            let value = format_ports_uci(&entry.ports, svc_negate);
            sec.options.insert("dest_port".to_owned(), value);
        }
        if !entry.icmp_types.is_empty() {
            let types = if svc_negate {
                entry.icmp_types.iter().map(|t| format!("!{t}")).collect()
            } else {
                entry.icmp_types.clone()
            };
            sec.lists.insert("icmp_type".to_owned(), types);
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
        // No `fw4`, `option log` aceita string direta como prefixo (`log_prefix` não existe).
        sec.options.insert("log".to_owned(), prefix);
        sec.options
            .insert("log_limit".to_owned(), format!("{rate}/minute"));
    }

    sec.options
        .insert("target".to_owned(), target_str.to_owned());
    Some(sec)
}

fn group_inline_entries_for_family(
    match_kind: &AddressMatchKind,
    compiled_groups: &BTreeMap<String, CompiledGroupInfo>,
    family: IpFamily,
    selected_set: &str,
) -> Option<(Vec<String>, Vec<String>)> {
    let AddressMatchKind::GroupRef { group_id } = match_kind else {
        return None;
    };
    let info = compiled_groups.get(group_id)?;
    if info.mac_set.as_deref() == Some(selected_set) {
        return Some((Vec::new(), info.mac_entries.clone()));
    }
    match family {
        IpFamily::Ipv4 => Some((info.v4_entries.clone(), Vec::new())),
        IpFamily::Ipv6 => Some((info.v6_entries.clone(), Vec::new())),
        IpFamily::Any => {
            if info.v4_set.as_deref() == Some(selected_set) {
                Some((info.v4_entries.clone(), Vec::new()))
            } else if info.v6_set.as_deref() == Some(selected_set) {
                Some((info.v6_entries.clone(), Vec::new()))
            } else {
                None
            }
        }
    }
}

/// Extrai endereços IP/CIDR/faixa inline compatíveis com `family`, retornando
/// `(entradas_sem_negacao, entradas_com_eventual_negacao)` e MACs opcionais.
fn collect_inline_address_values(
    entries: &[AddressEntry],
    family: IpFamily,
    negate: bool,
    collect_macs: bool,
    ip_field: &str,
    rule_id: &str,
    warnings: &mut Vec<DriverDiagnostic>,
) -> (Vec<String>, Vec<String>, Vec<String>) {
    let neg_prefix = if negate { "!" } else { "" };
    let mut raw_ips = Vec::new();
    let mut prefixed_ips = Vec::new();
    let mut macs = Vec::new();

    for entry in entries {
        match entry {
            AddressEntry::Ip { ip } => {
                if family_allows_ip(family, *ip) {
                    let s = ip.to_string();
                    prefixed_ips.push(format!("{neg_prefix}{s}"));
                    raw_ips.push(s);
                }
            }
            AddressEntry::Cidr { cidr } => {
                let is_v6 = cidr.contains(':');
                if (family == IpFamily::Ipv4 && is_v6) || (family == IpFamily::Ipv6 && !is_v6) {
                    continue;
                }
                prefixed_ips.push(format!("{neg_prefix}{cidr}"));
                raw_ips.push(cidr.clone());
            }
            AddressEntry::Range { start, end } => {
                if family_allows_ip(family, *start) {
                    let s = format!("{start}-{end}");
                    prefixed_ips.push(format!("{neg_prefix}{s}"));
                    raw_ips.push(s);
                }
            }
            AddressEntry::Mac { mac } => {
                if collect_macs {
                    macs.push(format!("{neg_prefix}{}", mac.to_ascii_lowercase()));
                }
            }
            AddressEntry::Fqdn { hostname } => {
                warnings.push(DriverDiagnostic {
                    code: DriverDiagnosticCode::UnsupportedFqdnStaticOnly,
                    severity: DiagnosticSeverity::Warning,
                    item_id: Some(rule_id.to_owned()),
                    field: Some(ip_field.to_owned()),
                    message: format!(
                        "FQDN '{hostname}' em regra inline não é resolvido dinamicamente no fw4."
                    ),
                    fallback_behavior: Some("Omitido na regra UCI; use IP/CIDR.".to_owned()),
                });
            }
            AddressEntry::Country { .. } => {}
        }
    }

    (raw_ips, prefixed_ips, macs)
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
    blockers: &mut Vec<DriverDiagnostic>,
    rule_id: &str,
    rule_name: &str,
) -> bool {
    let neg_prefix = if addr_match.negate { "!" } else { "" };

    if let Some(set_name) = set_override {
        sec.options.insert(
            "ipset".to_owned(),
            format!("{neg_prefix}{set_name} {dir_tag}"),
        );
        return true;
    }

    if let AddressMatchKind::Inline { entries } = &addr_match.match_kind {
        if entries.is_empty() {
            return true;
        }
        let (_, ips, macs) = collect_inline_address_values(
            entries,
            family,
            addr_match.negate,
            mac_list_key.is_some(),
            ip_list_key,
            rule_id,
            warnings,
        );
        if ips.is_empty() && macs.is_empty() {
            let has_country = entries
                .iter()
                .any(|e| matches!(e, AddressEntry::Country { .. }));
            let has_fqdn = entries
                .iter()
                .any(|e| matches!(e, AddressEntry::Fqdn { .. }));
            let code = if has_country {
                DriverDiagnosticCode::UnsupportedGeoipDatabase
            } else if has_fqdn {
                DriverDiagnosticCode::UnsupportedFqdnStaticOnly
            } else {
                DriverDiagnosticCode::IpsetMixedFamilySplit
            };
            blockers.push(DriverDiagnostic {
                code,
                severity: DiagnosticSeverity::Blocker,
                item_id: Some(rule_id.to_owned()),
                field: Some(dir_tag.to_owned()),
                message: format!(
                    "Regra '{rule_name}' definiu filtro inline em '{dir_tag}' sem nenhuma entrada compilável para {family:?} no fw4 (bloqueado para evitar fail-open)."
                ),
                fallback_behavior: None,
            });
            return false;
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
    true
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
                               target_family: IpFamily,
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
            .and_then(|g| match target_family {
                IpFamily::Ipv4 => g.v4_set.clone(),
                IpFamily::Ipv6 => g.v6_set.clone(),
                IpFamily::Any => g.v4_set.clone().or_else(|| g.v6_set.clone()),
            });
        if let Some(set_name) = resolved {
            Ok(Some(set_name))
        } else {
            blockers.push(DriverDiagnostic {
                code: DriverDiagnosticCode::IpsetMixedFamilySplit,
                severity: DiagnosticSeverity::Blocker,
                item_id: Some(nat_id.to_string()),
                field: Some(field.to_owned()),
                message: format!(
                    "Regra NAT '{}' referencia grupo '{}' inexistente ou sem entradas compatíveis para {target_family:?} (bloqueado para evitar fail-open).",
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
                let target_family = if internal_ip.is_ipv6() {
                    IpFamily::Ipv6
                } else {
                    IpFamily::Ipv4
                };
                let Ok(src_set) = resolve_nat_src_set(
                    allowed_src,
                    target_family,
                    nat.id,
                    &nat.name,
                    "allowedSrc",
                    blockers,
                ) else {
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
                // Em `config redirect` há sempre `src_dport`; `proto='all'` faria o `fw4`
                // ignorar `src_dport` (fail-open). Converte `Any` para `tcp udp`.
                let eff_proto = if *proto == Protocol::Any {
                    Protocol::TcpUdp
                } else {
                    *proto
                };
                let protos = protocol_to_uci(eff_proto);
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

                // No `fw4`, `redirect.src_ip` é escalar (`[ "network" ]`, não lista):
                // 1 entrada vai em `option src_ip`; múltiplas entradas usam um `ipset` dedicado (`match='net'`),
                // decompondo `AddressEntry::Range` em CIDRs exatos (ipset `match='net'` rejeita `start-end`).
                let neg_prefix = if allowed_src.negate { "!" } else { "" };
                if let Some(set_name) = src_set {
                    sec.options
                        .insert("ipset".to_owned(), format!("{neg_prefix}{set_name} src"));
                } else if let AddressMatchKind::Inline { entries } = &allowed_src.match_kind {
                    if !entries.is_empty() {
                        let mut resolved_cidrs = Vec::<String>::new();
                        let mut range_failed = false;
                        for entry in entries {
                            match entry {
                                AddressEntry::Ip { ip } => {
                                    if family_allows_ip(target_family, *ip) {
                                        resolved_cidrs.push(ip.to_string());
                                    }
                                }
                                AddressEntry::Cidr { cidr } => {
                                    let is_v6 = cidr.contains(':');
                                    if (target_family == IpFamily::Ipv4 && is_v6)
                                        || (target_family == IpFamily::Ipv6 && !is_v6)
                                    {
                                        continue;
                                    }
                                    resolved_cidrs.push(cidr.clone());
                                }
                                AddressEntry::Range { start, end } => {
                                    if family_allows_ip(target_family, *start) {
                                        match ip_range_to_cidrs(*start, *end) {
                                            Some(cidrs) => resolved_cidrs.extend(cidrs),
                                            None => {
                                                blockers.push(DriverDiagnostic {
                                                    code: DriverDiagnosticCode::IpsetMixedFamilySplit,
                                                    severity: DiagnosticSeverity::Blocker,
                                                    item_id: Some(nat.id.to_string()),
                                                    field: Some("allowedSrc".to_owned()),
                                                    message: format!(
                                                        "Port Forward '{}' contém faixa de IPs inválida ({start}-{end}) em allowedSrc.",
                                                        nat.name
                                                    ),
                                                    fallback_behavior: None,
                                                });
                                                range_failed = true;
                                            }
                                        }
                                    }
                                }
                                AddressEntry::Fqdn { hostname } => {
                                    warnings.push(DriverDiagnostic {
                                        code: DriverDiagnosticCode::UnsupportedFqdnStaticOnly,
                                        severity: DiagnosticSeverity::Warning,
                                        item_id: Some(nat.id.to_string()),
                                        field: Some("allowedSrc".to_owned()),
                                        message: format!(
                                            "FQDN '{hostname}' em allowedSrc não é resolvido dinamicamente no fw4."
                                        ),
                                        fallback_behavior: Some(
                                            "Omitido no redirect UCI; use IP/CIDR.".to_owned(),
                                        ),
                                    });
                                }
                                AddressEntry::Mac { .. } | AddressEntry::Country { .. } => {}
                            }
                        }
                        if range_failed {
                            continue;
                        }
                        if resolved_cidrs.is_empty() {
                            blockers.push(DriverDiagnostic {
                                code: DriverDiagnosticCode::UnsupportedFqdnStaticOnly,
                                severity: DiagnosticSeverity::Blocker,
                                item_id: Some(nat.id.to_string()),
                                field: Some("allowedSrc".to_owned()),
                                message: format!(
                                    "Port Forward '{}' definiu allowedSrc inline sem nenhuma entrada compilável para {target_family:?} (bloqueado para evitar fail-open).",
                                    nat.name
                                ),
                                fallback_behavior: None,
                            });
                            continue;
                        }
                        if resolved_cidrs.len() == 1 {
                            sec.options.insert(
                                "src_ip".to_owned(),
                                format!("{neg_prefix}{}", resolved_cidrs[0]),
                            );
                        } else {
                            let set_name = format!("nm_s_nat_{rule8}");
                            let mut ipset = UciSection::new(&set_name, "ipset", false);
                            ipset.options.insert("name".to_owned(), set_name.clone());
                            ipset
                                .options
                                .insert("family".to_owned(), family_str(target_family).to_owned());
                            ipset
                                .lists
                                .insert("match".to_owned(), vec!["net".to_owned()]);
                            ipset.lists.insert("entry".to_owned(), resolved_cidrs);
                            out.push(ipset);
                            sec.options
                                .insert("ipset".to_owned(), format!("{neg_prefix}{set_name} src"));
                        }
                    }
                }
                out.push(sec);
            }
            NatKind::Masquerade { out_zone, src } => {
                emit_scalar_nat_sections(
                    nat,
                    &rule8,
                    &label,
                    "MASQUERADE",
                    &map_zone(out_zone),
                    None,
                    src,
                    compiled_groups,
                    IpFamily::Any,
                    out,
                    warnings,
                    blockers,
                );
            }
            NatKind::Snat {
                out_zone,
                src,
                to_ip,
            } => {
                let target_family = if to_ip.is_ipv6() {
                    IpFamily::Ipv6
                } else {
                    IpFamily::Ipv4
                };
                emit_scalar_nat_sections(
                    nat,
                    &rule8,
                    &label,
                    "SNAT",
                    &map_zone(out_zone),
                    Some(to_ip.to_string()),
                    src,
                    compiled_groups,
                    target_family,
                    out,
                    warnings,
                    blockers,
                );
            }
        }
    }
}

/// Emite uma ou mais seções `config nat` garantindo que `src_ip` seja sempre
/// escalar (`option src_ip`), nunca emitindo `option ipset` (UNSUPPORTED em
/// `config nat` no `fw4.uc`) nem violando De Morgan em `negate: true`.
#[allow(clippy::too_many_arguments)]
fn emit_scalar_nat_sections(
    nat: &NatRule,
    rule8: &str,
    label: &str,
    target: &str,
    out_zone: &str,
    snat_ip: Option<String>,
    src: &AddressMatch,
    compiled_groups: &BTreeMap<String, CompiledGroupInfo>,
    family: IpFamily,
    out: &mut Vec<UciSection>,
    warnings: &mut Vec<DriverDiagnostic>,
    blockers: &mut Vec<DriverDiagnostic>,
) {
    let build_base = |sec_id: String| -> UciSection {
        let mut sec = UciSection::new(sec_id, "nat", false);
        sec.options
            .insert("name".to_owned(), format!("nm:{rule8} {label}"));
        sec.options
            .insert("enabled".to_owned(), bool_uci(nat.enabled).to_owned());
        sec.options.insert("target".to_owned(), target.to_owned());
        sec.options.insert("src".to_owned(), out_zone.to_owned());
        if let Some(ip) = &snat_ip {
            sec.options.insert("snat_ip".to_owned(), ip.clone());
        }
        if nat.log {
            sec.options.insert("log".to_owned(), "1".to_owned());
        }
        sec
    };

    let neg_prefix = if src.negate { "!" } else { "" };

    let resolved_ips: Option<Vec<String>> = match &src.match_kind {
        AddressMatchKind::Any => None,
        AddressMatchKind::GroupRef { group_id } => {
            // `fw4` não suporta `option ipset` em `config nat`: expande o grupo para
            // entradas `src_ip` escalares quando seguro, ou bloqueia (fail-closed).
            let Some(info) = compiled_groups.get(group_id) else {
                blockers.push(DriverDiagnostic {
                    code: DriverDiagnosticCode::IpsetMixedFamilySplit,
                    severity: DiagnosticSeverity::Blocker,
                    item_id: Some(nat.id.to_string()),
                    field: Some("src".to_owned()),
                    message: format!(
                        "Regra NAT '{}' referencia grupo '{}' inexistente (bloqueado para evitar fail-open).",
                        nat.name, group_id
                    ),
                    fallback_behavior: None,
                });
                return;
            };
            let entries: Vec<String> = match family {
                IpFamily::Ipv4 => info.v4_entries.clone(),
                IpFamily::Ipv6 => info.v6_entries.clone(),
                IpFamily::Any => {
                    if !info.v4_entries.is_empty() {
                        info.v4_entries.clone()
                    } else {
                        info.v6_entries.clone()
                    }
                }
            };
            if entries.is_empty() || entries.len() > 32 {
                blockers.push(DriverDiagnostic {
                    code: DriverDiagnosticCode::IpsetEntryLimitExceeded,
                    severity: DiagnosticSeverity::Blocker,
                    item_id: Some(nat.id.to_string()),
                    field: Some("src".to_owned()),
                    message: format!(
                        "Regra NAT '{}' usa grupo '{}' incompatível com expansão escalar em 'config nat' do fw4 (bloqueado para evitar fail-open).",
                        nat.name, group_id
                    ),
                    fallback_behavior: None,
                });
                return;
            }
            Some(
                entries
                    .into_iter()
                    .map(|ip| format!("{neg_prefix}{ip}"))
                    .collect(),
            )
        }
        AddressMatchKind::Inline { entries } if entries.is_empty() => None,
        AddressMatchKind::Inline { entries } => {
            let (_, prefixed_ips, _) = collect_inline_address_values(
                entries,
                family,
                src.negate,
                false,
                "src_ip",
                &nat.id.to_string(),
                warnings,
            );
            if prefixed_ips.is_empty() {
                blockers.push(DriverDiagnostic {
                    code: DriverDiagnosticCode::IpsetMixedFamilySplit,
                    severity: DiagnosticSeverity::Blocker,
                    item_id: Some(nat.id.to_string()),
                    field: Some("src".to_owned()),
                    message: format!(
                        "Regra NAT '{}' definiu src inline sem nenhuma entrada compilável para {family:?} (bloqueado para evitar fail-open).",
                        nat.name
                    ),
                    fallback_behavior: None,
                });
                return;
            }
            Some(prefixed_ips)
        }
    };

    if let Some(prefixed_ips) = resolved_ips {
        if src.negate && prefixed_ips.len() > 1 {
            blockers.push(DriverDiagnostic {
                code: DriverDiagnosticCode::ManagementGuardViolation,
                severity: DiagnosticSeverity::Blocker,
                item_id: Some(nat.id.to_string()),
                field: Some("src".to_owned()),
                message: format!(
                    "Regra NAT '{}' com negação e múltiplos CIDRs não pode ser dividida em múltiplas seções 'config nat' (violaria De Morgan / fail-open).",
                    nat.name
                ),
                fallback_behavior: None,
            });
            return;
        }
        if prefixed_ips.len() == 1 {
            let mut sec = build_base(format!("nm_n_{rule8}"));
            sec.options
                .insert("src_ip".to_owned(), prefixed_ips[0].clone());
            out.push(sec);
            return;
        }
        for (idx, ip) in prefixed_ips.into_iter().enumerate() {
            let mut sec = build_base(format!("nm_n_{rule8}_{idx}"));
            sec.options.insert("src_ip".to_owned(), ip);
            out.push(sec);
        }
        return;
    }

    out.push(build_base(format!("nm_n_{rule8}")));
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
        return Ok(vec![RuleFamilyVariant {
            family: rule.family,
            src_set: None,
            dest_set: None,
            inline_src_macs: None,
        }]);
    }

    let mut variants = Vec::new();
    let wants_v4 = matches!(rule.family, IpFamily::Any | IpFamily::Ipv4);
    let wants_v6 = ipv6_enabled && matches!(rule.family, IpFamily::Any | IpFamily::Ipv6);

    if wants_v4 {
        let s4 = src_group.and_then(|g| g.v4_set.clone());
        let d4 = dest_group.and_then(|g| g.v4_set.clone());
        if (src_group.is_none() || s4.is_some()) && (dest_group.is_none() || d4.is_some()) {
            variants.push(RuleFamilyVariant {
                family: IpFamily::Ipv4,
                src_set: s4,
                dest_set: d4,
                inline_src_macs: None,
            });
        }
    }
    if wants_v6 {
        let s6 = src_group.and_then(|g| g.v6_set.clone());
        let d6 = dest_group.and_then(|g| g.v6_set.clone());
        if (src_group.is_none() || s6.is_some()) && (dest_group.is_none() || d6.is_some()) {
            variants.push(RuleFamilyVariant {
                family: IpFamily::Ipv6,
                src_set: s6,
                dest_set: d6,
                inline_src_macs: None,
            });
        }
    }
    // Se `src_group` possui entradas MAC:
    // - Quando couber inline (`<= IPSET_LOADFILE_THRESHOLD`) e não for negação multi-MAC,
    //   expande em `list src_mac` (nativo para `family='any'`, `'ipv4'` e `'ipv6'` no `fw4`,
    //   evitando que um ipset MAC `family='ipv4'` descarte regras IPv6 ou restrinja `any`!).
    // - Caso contrário, usa ipsets MAC separados por família (`_mac` IPv4 e `_mac_v6` IPv6).
    if let Some(sg) = src_group.filter(|g| !g.mac_entries.is_empty()) {
        let can_inline_mac = sg.mac_entries.len() <= IPSET_LOADFILE_THRESHOLD
            && !(rule.src.negate && sg.mac_entries.len() > 1);
        if can_inline_mac {
            if let Some(dg) = dest_group {
                if wants_v4 {
                    if let Some(d4) = dg.v4_set.clone() {
                        variants.push(RuleFamilyVariant {
                            family: IpFamily::Ipv4,
                            src_set: None,
                            dest_set: Some(d4),
                            inline_src_macs: Some(sg.mac_entries.clone()),
                        });
                    }
                }
                if wants_v6 {
                    if let Some(d6) = dg.v6_set.clone() {
                        variants.push(RuleFamilyVariant {
                            family: IpFamily::Ipv6,
                            src_set: None,
                            dest_set: Some(d6),
                            inline_src_macs: Some(sg.mac_entries.clone()),
                        });
                    }
                }
            } else {
                let eff_fam = if !ipv6_enabled && rule.family == IpFamily::Any {
                    IpFamily::Ipv4
                } else {
                    rule.family
                };
                if eff_fam != IpFamily::Ipv6 || ipv6_enabled {
                    variants.push(RuleFamilyVariant {
                        family: eff_fam,
                        src_set: None,
                        dest_set: None,
                        inline_src_macs: Some(sg.mac_entries.clone()),
                    });
                }
            }
        } else {
            if wants_v4 {
                if let Some(mac_v4) = sg.mac_set.clone() {
                    let d4 = dest_group.and_then(|g| g.v4_set.clone());
                    if dest_group.is_none() || d4.is_some() {
                        variants.push(RuleFamilyVariant {
                            family: IpFamily::Ipv4,
                            src_set: Some(mac_v4),
                            dest_set: d4,
                            inline_src_macs: None,
                        });
                    }
                }
            }
            if wants_v6 {
                if let Some(mac_v6) = sg.mac_set_v6.clone() {
                    let d6 = dest_group.and_then(|g| g.v6_set.clone());
                    if dest_group.is_none() || d6.is_some() {
                        variants.push(RuleFamilyVariant {
                            family: IpFamily::Ipv6,
                            src_set: Some(mac_v6),
                            dest_set: d6,
                            inline_src_macs: None,
                        });
                    }
                }
            }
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

fn format_ports_uci(specs: &[PortSpec], negate: bool) -> String {
    specs
        .iter()
        .map(|spec| {
            let s = format_port_spec(spec);
            if negate {
                format!("!{s}")
            } else {
                s
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Identifica seções UCI não-`nm_*` que precisam ser substituídas para que
/// `fw4 check` valide sem duplicidade (`defaults`, zonas de mesmo nome, ipsets
/// colidentes) e sem duplicar `forwarding`/`rule`/`redirect`/`nat` adotados na
/// importação, preservando sempre seções externas (`vpn_netmonitor`, `include`,
/// regras `UnsupportedRaw` como `Allow-IGMP`, `Allow-IPSec-ESP`, `MARK`).
fn collect_reconciled_factory_sections(
    observed_doc: &UciDocument,
    desired: &CanonicalRuleset,
    emitted_sections: &[UciSection],
) -> Vec<String> {
    let emitted_zone_names: BTreeSet<String> = emitted_sections
        .iter()
        .filter(|s| s.section_type == "zone")
        .filter_map(|s| s.option("name").map(|n| n.to_ascii_lowercase()))
        .collect();

    let emitted_forwardings: BTreeSet<(String, String, &'static str)> = emitted_sections
        .iter()
        .filter(|s| s.section_type == "forwarding")
        .filter_map(|s| {
            let src = s.option("src")?.to_ascii_lowercase();
            let dest = s.option("dest")?.to_ascii_lowercase();
            let fam = family_str(parse_family(s.option("family")));
            Some((src, dest, fam))
        })
        .collect();

    let emitted_ipset_names: BTreeSet<String> = emitted_sections
        .iter()
        .filter(|s| s.section_type == "ipset")
        .filter_map(|s| s.option("name").map(|n| n.to_ascii_lowercase()))
        .collect();

    let adopted_forwarding_ids: BTreeSet<&str> = desired
        .zone_forwardings
        .iter()
        .map(|f| f.id.as_str())
        .collect();

    let mut named_deletes = Vec::<String>::new();
    let mut indexed_deletes = Vec::<(String, usize, String)>::new();

    for sec in &observed_doc.sections {
        if is_managed_section(&sec.id) || is_protected_external_section(sec) {
            continue;
        }

        let should_delete = match sec.section_type.as_str() {
            // `fw4` aceita apenas uma seção `defaults`; `nm_defaults` substitui a de fábrica.
            "defaults" => true,
            // Duas zonas com o mesmo `name` causam `Error: redefinition of symbol '<name>_devices'`.
            "zone" => {
                let raw_name = sec.option("name").unwrap_or(&sec.id);
                let normalized = sanitize_slug(raw_name, 15).to_ascii_lowercase();
                emitted_zone_names.contains(&normalized)
                    || emitted_zone_names.contains(&raw_name.to_ascii_lowercase())
            }
            // Substitui encaminhamentos de fábrica adotados ou duplicados por `nm_f_*`.
            "forwarding" => {
                adopted_forwarding_ids.contains(sec.id.as_str())
                    || match (sec.option("src"), sec.option("dest")) {
                        (Some(src), Some(dest)) => {
                            let fam = family_str(parse_family(sec.option("family")));
                            emitted_forwardings.contains(&(
                                src.to_ascii_lowercase(),
                                dest.to_ascii_lowercase(),
                                fam,
                            ))
                        }
                        _ => false,
                    }
            }
            // Substitui apenas regras explicitamente adotadas na importação (por UUID
            // determinístico ou marcador `uci:<id>`), preservando `Allow-IGMP`,
            // `Allow-IPSec-ESP`, `MARK` e regras manuais externas.
            "rule" => {
                let expected_id = deterministic_uuid(&format!("openwrt:{}", sec.id));
                let expected_desc = format!("uci:{}", sec.id);
                desired.rules.iter().any(|r| {
                    r.id == expected_id || r.description.as_deref() == Some(expected_desc.as_str())
                })
            }
            "redirect" => {
                let expected_id = deterministic_uuid(&format!("openwrt:redirect:{}", sec.id));
                desired.nat_rules.iter().any(|n| n.id == expected_id)
            }
            "nat" => {
                let expected_id = deterministic_uuid(&format!("openwrt:nat:{}", sec.id));
                desired.nat_rules.iter().any(|n| n.id == expected_id)
            }
            "ipset" => {
                let raw_name = sec.option("name").unwrap_or(&sec.id).to_ascii_lowercase();
                emitted_ipset_names.contains(&raw_name)
            }
            _ => false,
        };

        if should_delete {
            if let Some((sec_type, idx)) = parse_indexed_uci_id(&sec.id) {
                indexed_deletes.push((sec_type, idx, sec.id.clone()));
            } else {
                named_deletes.push(sec.id.clone());
            }
        }
    }

    named_deletes.sort();
    named_deletes.dedup();
    // Se algum fixture usar `@type[idx]`, remove do maior índice para o menor
    // para evitar deslocamento de índices no UCI.
    indexed_deletes.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.cmp(&a.1)));
    indexed_deletes.dedup_by(|a, b| a.2 == b.2);

    named_deletes.extend(indexed_deletes.into_iter().map(|(_, _, id)| id));
    named_deletes
}

fn is_protected_external_section(sec: &UciSection) -> bool {
    if sec.section_type == "include" {
        return true;
    }
    if sec.id.eq_ignore_ascii_case("vpn_netmonitor")
        || sec
            .option("name")
            .is_some_and(|n| n.eq_ignore_ascii_case("vpn_netmonitor"))
    {
        return true;
    }
    if matches!(sec.section_type.as_str(), "forwarding" | "rule")
        && (sec
            .option("src")
            .is_some_and(|z| z.eq_ignore_ascii_case("vpn_netmonitor"))
            || sec
                .option("dest")
                .is_some_and(|z| z.eq_ignore_ascii_case("vpn_netmonitor")))
    {
        return true;
    }
    false
}

fn parse_indexed_uci_id(id: &str) -> Option<(String, usize)> {
    let rest = id.strip_prefix('@')?;
    let open = rest.find('[')?;
    let close = rest.strip_suffix(']')?;
    let sec_type = &rest[..open];
    let idx_str = &close[open + 1..];
    let idx = idx_str.parse::<usize>().ok()?;
    Some((sec_type.to_owned(), idx))
}

/// Decompõe uma faixa inclusiva `[start, end]` de IPv4 ou IPv6 no conjunto mínimo
/// de prefixos CIDR exatos (exigido por `ipset match='net'` no OpenWrt `fw4`).
fn ip_range_to_cidrs(start: IpAddr, end: IpAddr) -> Option<Vec<String>> {
    match (start, end) {
        (IpAddr::V4(a), IpAddr::V4(b)) => {
            let mut cur = u32::from(a);
            let last = u32::from(b);
            if cur > last {
                return None;
            }
            let mut out = Vec::new();
            loop {
                let mut prefix_len: u8 = 32;
                while prefix_len > 0 {
                    let next_len = prefix_len - 1;
                    let shift = 32 - u32::from(next_len);
                    let size_minus_one = if shift == 32 {
                        u32::MAX
                    } else {
                        (1u32 << shift) - 1
                    };
                    if (cur & size_minus_one) == 0 && cur.saturating_add(size_minus_one) <= last {
                        prefix_len = next_len;
                    } else {
                        break;
                    }
                }
                let shift = 32 - u32::from(prefix_len);
                let size_minus_one = if shift == 32 {
                    u32::MAX
                } else {
                    (1u32 << shift) - 1
                };
                out.push(format!("{}/{prefix_len}", std::net::Ipv4Addr::from(cur)));
                let block_end = cur.saturating_add(size_minus_one);
                if block_end >= last {
                    break;
                }
                cur = block_end.checked_add(1)?;
            }
            Some(out)
        }
        (IpAddr::V6(a), IpAddr::V6(b)) => {
            let mut cur = u128::from(a);
            let last = u128::from(b);
            if cur > last {
                return None;
            }
            let mut out = Vec::new();
            loop {
                let mut prefix_len: u8 = 128;
                while prefix_len > 0 {
                    let next_len = prefix_len - 1;
                    let shift = 128 - u32::from(next_len);
                    let size_minus_one = if shift == 128 {
                        u128::MAX
                    } else {
                        (1u128 << shift) - 1
                    };
                    if (cur & size_minus_one) == 0 && cur.saturating_add(size_minus_one) <= last {
                        prefix_len = next_len;
                    } else {
                        break;
                    }
                }
                let shift = 128 - u32::from(prefix_len);
                let size_minus_one = if shift == 128 {
                    u128::MAX
                } else {
                    (1u128 << shift) - 1
                };
                out.push(format!("{}/{prefix_len}", std::net::Ipv6Addr::from(cur)));
                let block_end = cur.saturating_add(size_minus_one);
                if block_end >= last {
                    break;
                }
                cur = block_end.checked_add(1)?;
            }
            Some(out)
        }
        _ => None,
    }
}
