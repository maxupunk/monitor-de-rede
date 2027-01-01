//! Compilador puro `CanonicalRuleset` → script MikroTik RouterOS (`.rsc`).
//!
//! Invariantes garantidas:
//! - 100% puro e determinístico (recebe `ctx.now`, ADR 028; pronto para snapshots `insta`);
//! - **Zero `place-before=0/1/2` numérico e zero `destination=0` numérico** (usa âncora
//!   por ID interno `*N` em comandos autocontidos de linha única);
//! - Caminhos compatíveis com RouterOS v6 e v7 (separados por espaço: `/ip firewall ...`);
//! - Troca em 3 etapas (`nm-next:<tx8>:*` → remove `nm:*` antigos → promove `nm-next` → `nm:*`)
//!   sem janela desprotegida;
//! - `quick_block` ingress (`nm-quick-block`) e egress (`nm-quick-block-egress`) em
//!   `/ip firewall raw` e `/ipv6 firewall raw`, precedidos por `in-interface` WireGuard
//!   (quando presente no roteador), `src-address-list="nm-mgmt-guard"` e
//!   `dst-address-list="nm-mgmt-guard"`;
//! - Log com rate-limit seguro via regra separada `action=log limit=...` antes do
//!   veredito `drop`/`reject` (jamais `limit=` na própria regra de bloqueio!).

use std::{
    collections::{BTreeMap, BTreeSet},
    net::{IpAddr, SocketAddr},
};

use ipnet::IpNet;
use netmonitor_core::shared::crypto::sha256_hex;

use crate::{
    driver::{
        diff::{plan_changes, unified_diff},
        hash::{format_log_prefix, format_system_log_prefix},
        ApplyPlan, ArtifactFormat, CompileContext, DiagnosticSeverity, DriverDiagnostic,
        DriverDiagnosticCode, ManagementGuardSummary, RenderedArtifact,
    },
    model::{
        AddressEntry, AddressGroup, AddressMatch, AddressMatchKind, CanonicalRuleset, FirewallRule,
        FirewallZone, IpFamily, NatKind, NatRule, PolicyAction, PortSpec, Protocol, RejectWith,
        RuleAction, RuleDirection, RuleSchedule, ServiceEntry, ServiceGroup, ServiceMatch,
        ServiceMatchKind, TimeUnit, Weekday, ZoneRole,
    },
};

use super::{
    helpers::{
        escape_routeros, normalize_routeros_address_list_entry, sanitize_slug, short_hash,
        short_uuid,
    },
    rollback::PLACEHOLDER_NEXT_PREFIX,
    MGMT_GUARD_LIST, QUICK_BLOCK_EGRESS_LIST, QUICK_BLOCK_INGRESS_LIST, VPN_INTERFACE_NAME,
};

const ADDRESS_LIST_WARN_THRESHOLD: usize = 5_000;
const ADDRESS_LIST_BLOCK_THRESHOLD: usize = 15_000;
const DEFAULT_LOG_LIMIT_PER_MIN: u32 = 30;
const DEFAULT_CONFIRM_TIMEOUT_SECS: u32 = 60;

/// Compila [`CanonicalRuleset`] em [`ApplyPlan`] contendo o script `.rsc` e todos os diagnósticos.
#[must_use]
pub fn compile_routeros(desired: &CanonicalRuleset, ctx: &CompileContext) -> ApplyPlan {
    let mut warnings = Vec::new();
    let mut blockers = Vec::new();

    // Diagnósticos inerentes ao RouterOS (sempre informados para transparência na UI).
    warnings.push(DriverDiagnostic {
        code: DriverDiagnosticCode::RouterosDryRunStaticOnly,
        severity: DiagnosticSeverity::Info,
        item_id: None,
        field: None,
        message: "RouterOS não possui dry-run nativo no kernel; a validação combina análise estática na central e conferência de interfaces no roteador.".to_owned(),
        fallback_behavior: Some("Recomenda-se aplicar sempre em modo commit-confirm.".to_owned()),
    });
    warnings.push(DriverDiagnostic {
        code: DriverDiagnosticCode::RouterosNonAtomicApply,
        severity: DiagnosticSeverity::Info,
        item_id: None,
        field: None,
        message: "RouterOS aplica comandos em sequência; o driver usa inserção transitória (nm-next) com âncora por ID + rollback via /system/scheduler.".to_owned(),
        fallback_behavior: None,
    });

    // Checagens de ambiente observado.
    let is_legacy_v6 = ctx.target_meta.routeros_major.is_some_and(|m| m < 7);
    if let Some(major) = ctx.target_meta.routeros_major {
        let minor = ctx.target_meta.routeros_minor.unwrap_or(0);
        if major < 7 || (major == 7 && minor < 12) {
            warnings.push(DriverDiagnostic {
                code: DriverDiagnosticCode::RouterosLegacyV6Limited,
                severity: DiagnosticSeverity::Warning,
                item_id: None,
                field: None,
                message: format!(
                    "RouterOS {major}.{minor} detectado: recomenda-se 7.12+ para chave SSH ed25519 dedicada e suporte completo a IPv6 NAT."
                ),
                fallback_behavior: None,
            });
        }
    }

    if ctx.target_meta.fasttrack_detected
        || ctx.observed.as_ref().is_some_and(|o| {
            o.diagnostics
                .iter()
                .any(|d| d.code == DriverDiagnosticCode::RouterosFasttrackDetected)
        })
    {
        warnings.push(DriverDiagnostic {
            code: DriverDiagnosticCode::RouterosFasttrackDetected,
            severity: DiagnosticSeverity::Warning,
            item_id: None,
            field: None,
            message: "FastTrack ativo detectado no roteador: pacotes acelerados ignoram contadores subsequentes e regras mangle.".to_owned(),
            fallback_behavior: Some("Regra FastTrack preservada fora do escopo nm:*.".to_owned()),
        });
    }

    let has_unmanaged_rules = ctx
        .observed
        .as_ref()
        .is_some_and(|o| !o.unmanaged_detected.is_empty());
    if has_unmanaged_rules {
        warnings.push(DriverDiagnostic {
            code: DriverDiagnosticCode::MikrotikUnmanagedRulesPresent,
            severity: DiagnosticSeverity::Warning,
            item_id: None,
            field: None,
            message: "Existem regras manuais do Winbox fora do escopo nm:*; políticas terminais drop padrão não serão inseridas acima delas.".to_owned(),
            fallback_behavior: Some("Regras manuais preservadas intactas.".to_owned()),
        });
    }

    if ctx
        .observed
        .as_ref()
        .is_some_and(|o| o.drift_diff.has_drift)
    {
        warnings.push(DriverDiagnostic {
            code: DriverDiagnosticCode::DriftDetected,
            severity: DiagnosticSeverity::Warning,
            item_id: None,
            field: None,
            message: "O estado observado do RouterOS divergiu da última revisão aplicada."
                .to_owned(),
            fallback_behavior: Some("Revise o diff antes de aplicar para reconciliar.".to_owned()),
        });
    }

    let emit_ipv6 = desired.defaults.ipv6_enabled && ctx.target_meta.ipv6_enabled;
    if desired.defaults.ipv6_enabled && !ctx.target_meta.ipv6_enabled {
        warnings.push(DriverDiagnostic {
            code: DriverDiagnosticCode::RouterosIpv6Disabled,
            severity: DiagnosticSeverity::Warning,
            item_id: None,
            field: Some("defaults.ipv6Enabled".to_owned()),
            message: "IPv6 está desabilitado no RouterOS; a árvore /ipv6/firewall será omitida."
                .to_owned(),
            fallback_behavior: Some("Apenas regras IPv4 serão aplicadas.".to_owned()),
        });
    }

    if desired.management_guard.enabled {
        warnings.push(DriverDiagnostic {
            code: DriverDiagnosticCode::ManagementGuardInjected,
            severity: DiagnosticSeverity::Info,
            item_id: None,
            field: None,
            message: "ManagementGuard injetado no topo de /ip/firewall/raw e /ip/firewall/filter para preservar SSH, gerência e túnel WireGuard.".to_owned(),
            fallback_behavior: None,
        });
    }

    // Mapas auxiliares de grupos e zonas.
    let addr_groups: BTreeMap<&str, &AddressGroup> = desired
        .address_groups
        .iter()
        .map(|g| (g.id.as_str(), g))
        .collect();
    let svc_groups: BTreeMap<&str, &ServiceGroup> = desired
        .service_groups
        .iter()
        .map(|g| (g.id.as_str(), g))
        .collect();
    let zone_map: BTreeMap<&str, &FirewallZone> =
        desired.zones.iter().map(|z| (z.id.as_str(), z)).collect();

    // 1. Zonas (/interface list + membros + address-list para zonas só por subnet)
    let mut zone_lines = Vec::new();
    let mut zone_list_names = BTreeMap::<String, String>::new();
    let mut zones_with_iface_list = BTreeSet::<String>::new();
    let mut zone_subnet_lists_v4 = BTreeMap::<String, String>::new();
    let mut zone_subnet_lists_v6 = BTreeMap::<String, String>::new();

    // Limpa membros antigos gerenciados para que interfaces removidas de zonas nunca fiquem órfãs.
    zone_lines.push("/interface list member remove [find comment~\"^nm:zone:\"]".to_owned());

    for zone in &desired.zones {
        let slug = sanitize_slug(&zone.id);
        let list_name = format!("nm-z-{slug}");
        zone_list_names.insert(zone.id.clone(), list_name.clone());

        if !zone.interfaces.is_empty() {
            zones_with_iface_list.insert(zone.id.clone());
            zone_lines.push(format!(
                ":if ([:len [/interface list find name=\"{list_name}\"]] = 0) do={{ /interface list add name=\"{list_name}\" comment=\"nm:zone:{slug}\" }}"
            ));
            for iface in &zone.interfaces {
                let esc_iface = escape_routeros(iface);
                zone_lines.push(format!(
                    "/interface list member add list=\"{list_name}\" interface=\"{esc_iface}\" comment=\"nm:zone:{slug}\""
                ));
            }
        }
    }

    // 2. Address-lists (nm-mgmt-guard + grupos canônicos + subnets de zona + listas de negação)
    let mut addrlist_v4_lines = Vec::new();
    let mut addrlist_v6_lines = Vec::new();
    let mut neg_v4_lines = Vec::new();
    let mut neg_v6_lines = Vec::new();
    let mut total_v4_entries: usize = 0;
    let mut total_v6_entries: usize = 0;

    // Monta lista de gerência combinando ManagementGuard + endpoints de targetMeta,
    // normalizando no formato canônico do RouterOS (IPv4 sem /32, IPv6 host com /128)
    // para evitar `already have such entry` quando "10.8.0.1:3333" e "10.8.0.1/32" coexistem.
    let mut mgmt_cidrs: BTreeSet<String> = desired
        .management_guard
        .preserve_management_cidrs
        .iter()
        .filter_map(|raw| normalize_mgmt_endpoint(raw))
        .collect();
    for ep in &ctx.target_meta.management_endpoints {
        if let Some(normalized) = normalize_mgmt_endpoint(ep) {
            mgmt_cidrs.insert(normalized);
        }
    }

    // Limpeza incondicional de escopos gerenciados (inclusive grupos/zonas/negações deletados).
    addrlist_v4_lines.push(format!(
        "/ip firewall address-list remove [find list=\"{MGMT_GUARD_LIST}\" comment~\"^nm:\"]"
    ));
    addrlist_v4_lines
        .push("/ip firewall address-list remove [find comment~\"^nm:grp:\"]".to_owned());
    addrlist_v4_lines
        .push("/ip firewall address-list remove [find comment~\"^nm:zsub:\"]".to_owned());
    addrlist_v4_lines
        .push("/ip firewall address-list remove [find comment~\"^nm:neg:\"]".to_owned());
    if emit_ipv6 {
        addrlist_v6_lines.push(format!(
            "/ipv6 firewall address-list remove [find list=\"{MGMT_GUARD_LIST}\" comment~\"^nm:\"]"
        ));
        addrlist_v6_lines
            .push("/ipv6 firewall address-list remove [find comment~\"^nm:grp:\"]".to_owned());
        addrlist_v6_lines
            .push("/ipv6 firewall address-list remove [find comment~\"^nm:zsub:\"]".to_owned());
        addrlist_v6_lines
            .push("/ipv6 firewall address-list remove [find comment~\"^nm:neg:\"]".to_owned());
    }
    for cidr in &mgmt_cidrs {
        match classify_cidr_or_ip(cidr) {
            Some(IpFamily::Ipv6) if emit_ipv6 => {
                addrlist_v6_lines.push(format!(
                    "/ipv6 firewall address-list add list=\"{MGMT_GUARD_LIST}\" address=\"{}\" comment=\"nm:guard:cidr\"",
                    escape_routeros(cidr)
                ));
            }
            Some(IpFamily::Ipv4) => {
                addrlist_v4_lines.push(format!(
                    "/ip firewall address-list add list=\"{MGMT_GUARD_LIST}\" address=\"{}\" comment=\"nm:guard:cidr\"",
                    escape_routeros(cidr)
                ));
            }
            _ => {}
        }
    }

    // Subnets de zonas (usadas em hairpin NAT e zonas sem interface física).
    for zone in &desired.zones {
        if zone.subnets.is_empty() {
            continue;
        }
        let slug = sanitize_slug(&zone.id);
        let sub_list = format!("nm-zsub-{slug}");
        let mut seen_v4 = BTreeSet::new();
        let mut seen_v6 = BTreeSet::new();
        for subnet in &zone.subnets {
            match classify_cidr_or_ip(subnet) {
                Some(IpFamily::Ipv4) => {
                    if let Ok((norm, _)) =
                        normalize_routeros_address_list_entry(subnet, IpFamily::Ipv4)
                    {
                        if seen_v4.insert(norm.clone()) {
                            addrlist_v4_lines.push(format!(
                                "/ip firewall address-list add list=\"{sub_list}\" address=\"{}\" comment=\"nm:zsub:{slug}\"",
                                escape_routeros(&norm)
                            ));
                        }
                    }
                }
                Some(IpFamily::Ipv6) if emit_ipv6 => {
                    if let Ok((norm, _)) =
                        normalize_routeros_address_list_entry(subnet, IpFamily::Ipv6)
                    {
                        if seen_v6.insert(norm.clone()) {
                            addrlist_v6_lines.push(format!(
                                "/ipv6 firewall address-list add list=\"{sub_list}\" address=\"{}\" comment=\"nm:zsub:{slug}\"",
                                escape_routeros(&norm)
                            ));
                        }
                    }
                }
                _ => {}
            }
        }
        if !seen_v4.is_empty() {
            zone_subnet_lists_v4.insert(zone.id.clone(), sub_list.clone());
        }
        if !seen_v6.is_empty() {
            zone_subnet_lists_v6.insert(zone.id.clone(), sub_list);
        }
    }

    // Grupos de endereço canônicos.
    let mut group_families = BTreeMap::<String, (bool, bool, Vec<String>)>::new();
    for group in &desired.address_groups {
        if group.is_dynamic_blocklist {
            continue;
        }
        let slug = sanitize_slug(&group.id);
        let list_name = format!("nm-grp-{slug}");
        let mut v4_items = Vec::new();
        let mut v6_items = Vec::new();
        let mut seen_v4 = BTreeSet::new();
        let mut seen_v6 = BTreeSet::new();
        let mut mac_items = Vec::new();

        let mut push_v4 = |item: String| {
            if seen_v4.insert(item.clone()) {
                v4_items.push(item);
            }
        };
        let mut push_v6 = |item: String| {
            if seen_v6.insert(item.clone()) {
                v6_items.push(item);
            }
        };

        for entry in &group.entries {
            match entry {
                AddressEntry::Ip { ip } => match ip {
                    IpAddr::V4(v4) => push_v4(v4.to_string()),
                    IpAddr::V6(v6) => push_v6(format!("{v6}/128")),
                },
                AddressEntry::Cidr { cidr } => match classify_cidr_or_ip(cidr) {
                    Some(IpFamily::Ipv4) => {
                        if let Ok((norm, _)) =
                            normalize_routeros_address_list_entry(cidr, IpFamily::Ipv4)
                        {
                            push_v4(norm);
                        }
                    }
                    Some(IpFamily::Ipv6) => {
                        if let Ok((norm, _)) =
                            normalize_routeros_address_list_entry(cidr, IpFamily::Ipv6)
                        {
                            push_v6(norm);
                        }
                    }
                    _ => {}
                },
                AddressEntry::Range { start, end } => match (start, end) {
                    (IpAddr::V4(a), IpAddr::V4(b)) => push_v4(format!("{a}-{b}")),
                    (IpAddr::V6(a), IpAddr::V6(b)) => push_v6(format!("{a}-{b}")),
                    _ => {}
                },
                AddressEntry::Fqdn { hostname } => {
                    // RouterOS address-list resolve FQDN nativamente via DNS do roteador!
                    push_v4(hostname.clone());
                    if emit_ipv6 {
                        push_v6(hostname.clone());
                    }
                }
                AddressEntry::Mac { mac } => {
                    mac_items.push(mac.clone());
                }
                AddressEntry::Country { code } => {
                    let upper = code.to_ascii_uppercase();
                    if let Some(resolved) = ctx.resolved_geoip.get(&upper) {
                        for item in &resolved.ipv4 {
                            if let Ok((norm, _)) =
                                normalize_routeros_address_list_entry(item, IpFamily::Ipv4)
                            {
                                push_v4(norm);
                            }
                        }
                        for item in &resolved.ipv6 {
                            if let Ok((norm, _)) =
                                normalize_routeros_address_list_entry(item, IpFamily::Ipv6)
                            {
                                push_v6(norm);
                            }
                        }
                    } else {
                        blockers.push(DriverDiagnostic {
                            code: DriverDiagnosticCode::UnsupportedGeoipDatabase,
                            severity: DiagnosticSeverity::Blocker,
                            item_id: Some(group.id.clone()),
                            field: Some("entries".to_owned()),
                            message: format!(
                                "Base GeoIP indisponível na central para expandir o país '{upper}' no grupo '{}'.",
                                group.name
                            ),
                            fallback_behavior: Some(
                                "Ative o GeoIP (DB-IP Lite) em Configurações ou informe CIDRs manuais.".to_owned(),
                            ),
                        });
                    }
                }
            }
        }

        let has_v4 = !v4_items.is_empty();
        let has_v6 = !v6_items.is_empty() && emit_ipv6;
        if has_v4 && !v6_items.is_empty() {
            warnings.push(DriverDiagnostic {
                code: DriverDiagnosticCode::IpsetMixedFamilySplit,
                severity: DiagnosticSeverity::Info,
                item_id: Some(group.id.clone()),
                field: None,
                message: format!(
                    "Grupo misto IPv4+IPv6 '{}' dividido entre /ip firewall address-list e /ipv6 firewall address-list.",
                    group.name
                ),
                fallback_behavior: None,
            });
        }

        if has_v4 {
            total_v4_entries += v4_items.len();
            for item in &v4_items {
                addrlist_v4_lines.push(format!(
                    "/ip firewall address-list add list=\"{list_name}\" address=\"{}\" comment=\"nm:grp:{slug}\"",
                    escape_routeros(item)
                ));
            }
        }
        if has_v6 {
            total_v6_entries += v6_items.len();
            for item in &v6_items {
                addrlist_v6_lines.push(format!(
                    "/ipv6 firewall address-list add list=\"{list_name}\" address=\"{}\" comment=\"nm:grp:{slug}\"",
                    escape_routeros(item)
                ));
            }
        }

        group_families.insert(group.id.clone(), (has_v4, has_v6, mac_items));
    }

    let total_entries = total_v4_entries + total_v6_entries;
    if total_entries > ADDRESS_LIST_BLOCK_THRESHOLD {
        blockers.push(DriverDiagnostic {
            code: DriverDiagnosticCode::IpsetEntryLimitExceeded,
            severity: DiagnosticSeverity::Blocker,
            item_id: None,
            field: None,
            message: format!(
                "Total de {total_entries} entradas em address-list excede o teto seguro ({ADDRESS_LIST_BLOCK_THRESHOLD}) para roteadores MikroTik."
            ),
            fallback_behavior: Some("Reduza a quantidade de países/CIDRs para proteger RAM e CPU do roteador.".to_owned()),
        });
    } else if total_entries > ADDRESS_LIST_WARN_THRESHOLD {
        warnings.push(DriverDiagnostic {
            code: DriverDiagnosticCode::IpsetEntryLimitExceeded,
            severity: DiagnosticSeverity::Warning,
            item_id: None,
            field: None,
            message: format!(
                "Total de {total_entries} entradas em address-list é elevado para modelos MikroTik com pouca RAM."
            ),
            fallback_behavior: None,
        });
    }

    // 3. Regras /ip firewall raw e /ipv6 firewall raw (guard VPN existente + mgmt ingress/egress + quick-block)
    // Nunca emite `in-interface="wg-netmonitor"` incondicionalmente quando o roteador não possui essa interface.
    let mut wg_ifaces: BTreeSet<String> = ctx
        .target_meta
        .wireguard_interfaces
        .iter()
        .cloned()
        .collect();
    for iface in &ctx.target_meta.interfaces {
        if iface == VPN_INTERFACE_NAME || iface.starts_with("wg") {
            wg_ifaces.insert(iface.clone());
        }
    }

    let raw_v4_rules = build_raw_rules(false, &wg_ifaces, desired.management_guard.enabled);
    let raw_v6_rules = if emit_ipv6 {
        build_raw_rules(true, &wg_ifaces, desired.management_guard.enabled)
    } else {
        Vec::new()
    };

    // 4. Regras de filtro (/ip/firewall/filter e /ipv6/firewall/filter)
    let mut flt_v4_rules = Vec::new();
    let mut flt_v6_rules = Vec::new();
    let mut guard_v4_comments = Vec::new();
    let mut guard_v6_comments = Vec::new();

    // 4a. ManagementGuard no topo (priority = -1000)
    if desired.management_guard.enabled {
        if desired.management_guard.preserve_established {
            let c = "guard:established";
            flt_v4_rules.push(format!(
                "chain=input connection-state=established,related,untracked action=accept comment=\"{PLACEHOLDER_NEXT_PREFIX}{c}\""
            ));
            guard_v4_comments.push(format!("nm:{c}"));
            if emit_ipv6 {
                flt_v6_rules.push(format!(
                    "chain=input connection-state=established,related,untracked action=accept comment=\"{PLACEHOLDER_NEXT_PREFIX}{c}\""
                ));
                guard_v6_comments.push(format!("nm:{c}"));
            }
        }
        if !desired.management_guard.preserve_ssh_ports.is_empty() {
            let ports = desired
                .management_guard
                .preserve_ssh_ports
                .iter()
                .map(u16::to_string)
                .collect::<Vec<_>>()
                .join(",");
            let c = "guard:ssh";
            let src_clause = if mgmt_cidrs.is_empty() {
                String::new()
            } else {
                format!(" src-address-list=\"{MGMT_GUARD_LIST}\"")
            };
            flt_v4_rules.push(format!(
                "chain=input{src_clause} protocol=tcp dst-port=\"{ports}\" action=accept comment=\"{PLACEHOLDER_NEXT_PREFIX}{c}\""
            ));
            guard_v4_comments.push(format!("nm:{c}"));
            if emit_ipv6 {
                flt_v6_rules.push(format!(
                    "chain=input{src_clause} protocol=tcp dst-port=\"{ports}\" action=accept comment=\"{PLACEHOLDER_NEXT_PREFIX}{c}\""
                ));
                guard_v6_comments.push(format!("nm:{c}"));
            }
        }
        for wg in &wg_ifaces {
            let esc_wg = escape_routeros(wg);
            let c = format!("guard:vpn:{}", sanitize_slug(wg));
            flt_v4_rules.push(format!(
                "chain=input in-interface=\"{esc_wg}\" action=accept comment=\"{PLACEHOLDER_NEXT_PREFIX}{c}\""
            ));
            guard_v4_comments.push(format!("nm:{c}"));
            if emit_ipv6 {
                flt_v6_rules.push(format!(
                    "chain=input in-interface=\"{esc_wg}\" action=accept comment=\"{PLACEHOLDER_NEXT_PREFIX}{c}\""
                ));
                guard_v6_comments.push(format!("nm:{c}"));
            }
        }
    }

    // 4b. Regras de defaults (established forward, drop invalid, syn flood)
    if desired.defaults.allow_established_related {
        flt_v4_rules.push(format!(
            "chain=forward connection-state=established,related,untracked action=accept comment=\"{PLACEHOLDER_NEXT_PREFIX}default:fwd_established\""
        ));
        if emit_ipv6 {
            flt_v6_rules.push(format!(
                "chain=forward connection-state=established,related,untracked action=accept comment=\"{PLACEHOLDER_NEXT_PREFIX}default:fwd_established\""
            ));
        }
    }
    if desired.defaults.drop_invalid {
        flt_v4_rules.push(format!(
            "chain=input connection-state=invalid action=drop comment=\"{PLACEHOLDER_NEXT_PREFIX}default:drop_invalid_in\""
        ));
        flt_v4_rules.push(format!(
            "chain=forward connection-state=invalid action=drop comment=\"{PLACEHOLDER_NEXT_PREFIX}default:drop_invalid_fwd\""
        ));
        if emit_ipv6 {
            flt_v6_rules.push(format!(
                "chain=input connection-state=invalid action=drop comment=\"{PLACEHOLDER_NEXT_PREFIX}default:drop_invalid_in\""
            ));
            flt_v6_rules.push(format!(
                "chain=forward connection-state=invalid action=drop comment=\"{PLACEHOLDER_NEXT_PREFIX}default:drop_invalid_fwd\""
            ));
        }
    }
    if desired.defaults.syn_flood_protection {
        // Subchain `nm-syn-flood`: pacotes SYN dentro da taxa (25/s burst 50) retornam para
        // `chain=input` para avaliação normal das regras de porta; excesso cai em `drop`.
        // Nunca usa `action=accept` direto em `chain=input` (o que abriria todas as portas!).
        let syn_rules = [
            format!(
                "chain=input protocol=tcp tcp-flags=syn connection-state=new action=jump jump-target=\"nm-syn-flood\" comment=\"{PLACEHOLDER_NEXT_PREFIX}default:syn_flood_jump\""
            ),
            format!(
                "chain=nm-syn-flood limit=25/1s,50:packet action=return comment=\"{PLACEHOLDER_NEXT_PREFIX}default:syn_flood_ok\""
            ),
            format!(
                "chain=nm-syn-flood action=drop comment=\"{PLACEHOLDER_NEXT_PREFIX}default:syn_flood_drop\""
            ),
        ];
        flt_v4_rules.extend(syn_rules.iter().cloned());
        if emit_ipv6 {
            flt_v6_rules.extend(syn_rules);
        }
    }

    // 4c. Regras de usuário ordenadas deterministicamente por (priority ASC, id ASC)
    let mut sorted_rules: Vec<&FirewallRule> = desired.rules.iter().collect();
    sorted_rules.sort_by(|a, b| a.priority.cmp(&b.priority).then_with(|| a.id.cmp(&b.id)));

    for rule in sorted_rules {
        if let Some(exp) = rule.expires_at {
            if exp <= ctx.now {
                warnings.push(DriverDiagnostic {
                    code: DriverDiagnosticCode::RuleExpiredOmitted,
                    severity: DiagnosticSeverity::Info,
                    item_id: Some(rule.id.to_string()),
                    field: Some("expiresAt".to_owned()),
                    message: format!(
                        "Regra '{}' expirou em {} e foi omitida da compilação.",
                        rule.name,
                        exp.to_rfc3339()
                    ),
                    fallback_behavior: None,
                });
                continue;
            }
        }

        // Checagem anti-lockout: impede bloqueio explícito ou por super-CIDR/grupo de CIDR de gerência na entrada.
        if desired.management_guard.enabled
            && rule.enabled
            && rule.direction == RuleDirection::Input
            && !matches!(rule.action, RuleAction::Accept)
            && rule_blocks_management(rule, &mgmt_cidrs, &addr_groups)
        {
            blockers.push(DriverDiagnostic {
                code: DriverDiagnosticCode::ManagementGuardViolation,
                severity: DiagnosticSeverity::Blocker,
                item_id: Some(rule.id.to_string()),
                field: Some("src".to_owned()),
                message: format!(
                    "Regra '{}' tenta bloquear um endereço protegido pelo ManagementGuard.",
                    rule.name
                ),
                fallback_behavior: None,
            });
            continue;
        }

        // Valida MAC em output.
        if rule.direction == RuleDirection::Output
            && (match_has_mac(&rule.src, &addr_groups) || match_has_mac(&rule.dest, &addr_groups))
        {
            blockers.push(DriverDiagnostic {
                code: DriverDiagnosticCode::UnsupportedMacInOutput,
                severity: DiagnosticSeverity::Blocker,
                item_id: Some(rule.id.to_string()),
                field: Some("src".to_owned()),
                message: format!(
                    "Regra '{}' usa filtro por endereço MAC na direção output, não suportado no kernel/RouterOS.",
                    rule.name
                ),
                fallback_behavior: None,
            });
            continue;
        }

        emit_canonical_rule(
            rule,
            emit_ipv6,
            &zone_list_names,
            &zones_with_iface_list,
            &zone_subnet_lists_v4,
            &zone_subnet_lists_v6,
            &zone_map,
            &addr_groups,
            &svc_groups,
            &group_families,
            &mut neg_v4_lines,
            &mut neg_v6_lines,
            &mut flt_v4_rules,
            &mut flt_v6_rules,
            &mut warnings,
            &mut blockers,
        );
    }

    // 4d. Zone forwardings
    for fwd in &desired.zone_forwardings {
        if !fwd.enabled {
            continue;
        }
        let h = short_hash(&format!("{}->{}", fwd.src_zone, fwd.dest_zone));
        if matches!(fwd.family, IpFamily::Any | IpFamily::Ipv4) {
            if let (Some(src_c), Some(dst_c)) = (
                resolve_zone_clause(
                    &fwd.src_zone,
                    true,
                    &zone_list_names,
                    &zones_with_iface_list,
                    &zone_subnet_lists_v4,
                    &zone_map,
                ),
                resolve_zone_clause(
                    &fwd.dest_zone,
                    false,
                    &zone_list_names,
                    &zones_with_iface_list,
                    &zone_subnet_lists_v4,
                    &zone_map,
                ),
            ) {
                flt_v4_rules.push(format!(
                    "chain=forward{src_c}{dst_c} action=accept comment=\"{PLACEHOLDER_NEXT_PREFIX}fwd:{h}\""
                ));
            }
        }
        if emit_ipv6 && matches!(fwd.family, IpFamily::Any | IpFamily::Ipv6) {
            if let (Some(src_c), Some(dst_c)) = (
                resolve_zone_clause(
                    &fwd.src_zone,
                    true,
                    &zone_list_names,
                    &zones_with_iface_list,
                    &zone_subnet_lists_v6,
                    &zone_map,
                ),
                resolve_zone_clause(
                    &fwd.dest_zone,
                    false,
                    &zone_list_names,
                    &zones_with_iface_list,
                    &zone_subnet_lists_v6,
                    &zone_map,
                ),
            ) {
                flt_v6_rules.push(format!(
                    "chain=forward{src_c}{dst_c} action=accept comment=\"{PLACEHOLDER_NEXT_PREFIX}fwd:{h}\""
                ));
            }
        }
    }

    // 4d-bis. Compila regras de NAT e coleta as respectivas regras `fwd_nat` ANTES
    // das políticas terminais de zona/default (garantindo que Port Forward não seja
    // bloqueado por `zone:*:forward_policy` / `default:forward` = drop).
    let mut nat_v4_rules = Vec::new();
    let mut nat_v6_rules = Vec::new();
    let mut mangle_v4_rules = Vec::new();
    let mut mangle_v6_rules = Vec::new();

    let mut sorted_nats: Vec<&NatRule> = desired.nat_rules.iter().collect();
    sorted_nats.sort_by(|a, b| a.priority.cmp(&b.priority).then_with(|| a.id.cmp(&b.id)));

    let nat_ctx = NatEmitCtx {
        emit_ipv6,
        is_legacy_v6,
        zone_list_names: &zone_list_names,
        zone_subnet_lists: &zone_subnet_lists_v4,
        zone_map: &zone_map,
        addr_groups: &addr_groups,
        group_families: &group_families,
    };

    for nat in sorted_nats {
        emit_nat_rule(
            nat,
            &nat_ctx,
            &mut neg_v4_lines,
            &mut neg_v6_lines,
            &mut nat_v4_rules,
            &mut nat_v6_rules,
            &mut flt_v4_rules,
            &mut flt_v6_rules,
            &mut warnings,
            &mut blockers,
        );
    }

    // 4e. Políticas por zona (input/forward) e políticas terminais (se sem regras manuais bloqueadas)
    for zone in &desired.zones {
        if zone.interfaces.is_empty() {
            continue;
        }
        let slug = sanitize_slug(&zone.id);
        let list_name = format!("nm-z-{slug}");
        if zone.input != PolicyAction::Accept {
            let act = policy_action_routeros(zone.input);
            let stmt = format!(
                "chain=input in-interface-list=\"{list_name}\" action={act} comment=\"{PLACEHOLDER_NEXT_PREFIX}zone:{slug}:input_policy\""
            );
            flt_v4_rules.push(stmt.clone());
            if emit_ipv6 {
                flt_v6_rules.push(stmt);
            }
        }
        if zone.forward != PolicyAction::Accept {
            let act = policy_action_routeros(zone.forward);
            let stmt = format!(
                "chain=forward in-interface-list=\"{list_name}\" action={act} comment=\"{PLACEHOLDER_NEXT_PREFIX}zone:{slug}:forward_policy\""
            );
            flt_v4_rules.push(stmt.clone());
            if emit_ipv6 {
                flt_v6_rules.push(stmt);
            }
        }
    }

    if !has_unmanaged_rules {
        if desired.defaults.input != PolicyAction::Accept {
            let act = policy_action_routeros(desired.defaults.input);
            flt_v4_rules.push(format!(
                "chain=input action={act} comment=\"{PLACEHOLDER_NEXT_PREFIX}default:input\""
            ));
            if emit_ipv6 {
                flt_v6_rules.push(format!(
                    "chain=input action={act} comment=\"{PLACEHOLDER_NEXT_PREFIX}default:input\""
                ));
            }
        }
        if desired.defaults.forward != PolicyAction::Accept {
            let act = policy_action_routeros(desired.defaults.forward);
            flt_v4_rules.push(format!(
                "chain=forward action={act} comment=\"{PLACEHOLDER_NEXT_PREFIX}default:forward\""
            ));
            if emit_ipv6 {
                flt_v6_rules.push(format!(
                    "chain=forward action={act} comment=\"{PLACEHOLDER_NEXT_PREFIX}default:forward\""
                ));
            }
        }
        if desired.defaults.output != PolicyAction::Accept {
            let act = policy_action_routeros(desired.defaults.output);
            flt_v4_rules.push(format!(
                "chain=output action={act} comment=\"{PLACEHOLDER_NEXT_PREFIX}default:output\""
            ));
            if emit_ipv6 {
                flt_v6_rules.push(format!(
                    "chain=output action={act} comment=\"{PLACEHOLDER_NEXT_PREFIX}default:output\""
                ));
            }
        }
    }

    // 5. NAT de zona (masquerade) e Mangle (MSS clamping)
    for zone in &desired.zones {
        if zone.interfaces.is_empty() {
            continue;
        }
        let slug = sanitize_slug(&zone.id);
        let list_name = format!("nm-z-{slug}");
        if zone.masquerade {
            nat_v4_rules.push(format!(
                "chain=srcnat out-interface-list=\"{list_name}\" action=masquerade comment=\"{PLACEHOLDER_NEXT_PREFIX}zone:{slug}:masquerade\""
            ));
        }
        if zone.mss_clamping {
            mangle_v4_rules.push(format!(
                "chain=forward out-interface-list=\"{list_name}\" protocol=tcp tcp-flags=syn tcp-mss=1453-65535 action=change-mss new-mss=clamp-to-pmtu passthrough=yes comment=\"{PLACEHOLDER_NEXT_PREFIX}zone:{slug}:mss\""
            ));
            if emit_ipv6 {
                // Em IPv6 sobre Ethernet MTU 1500 o MSS máximo é 1440 (nunca filtrar tcp-mss=1453-65535).
                mangle_v6_rules.push(format!(
                    "chain=forward out-interface-list=\"{list_name}\" protocol=tcp tcp-flags=syn action=change-mss new-mss=clamp-to-pmtu passthrough=yes comment=\"{PLACEHOLDER_NEXT_PREFIX}zone:{slug}:mss\""
                ));
            }
        }
    }

    // Incorpora listas sintetizadas de negação multi-item (`nm-neg-*`) antes de emitir as regras.
    addrlist_v4_lines.extend(neg_v4_lines);
    if emit_ipv6 {
        addrlist_v6_lines.extend(neg_v6_lines);
    }

    // 6. Montagem final do script `.rsc` (caminhos separados por espaço compatíveis com v6 e v7)
    let mut script = vec![
        "# Gerado pelo NetMonitor FirewallDriver (MikrotikRouterOs)".to_owned(),
        format!(
            "# Schema: {} | Escopo: gerenciado por tag comment=\"nm:*\" (regras manuais preservadas)",
            desired.schema_version
        ),
        String::new(),
    ];

    if !zone_lines.is_empty() {
        script.push("# 1. Zonas via /interface list".to_owned());
        script.extend(zone_lines);
        script.push(String::new());
    }

    script.push("# 2. Address-lists (gerencia anti-lockout + grupos canonicos)".to_owned());
    script.extend(addrlist_v4_lines);
    if emit_ipv6 && !addrlist_v6_lines.is_empty() {
        script.extend(addrlist_v6_lines);
    }
    script.push(String::new());

    script.push(
        "# 3. Protecao rapida em /ip firewall raw (antes do conntrack; ancora por ID interno)"
            .to_owned(),
    );
    append_anchored_block(&mut script, "/ip firewall raw", &raw_v4_rules);
    if emit_ipv6 && !raw_v6_rules.is_empty() {
        append_anchored_block(&mut script, "/ipv6 firewall raw", &raw_v6_rules);
    }
    script.push(String::new());

    script.push("# 4. Regras de filtro (/ip firewall filter) — ancora por ID interno".to_owned());
    append_anchored_block(&mut script, "/ip firewall filter", &flt_v4_rules);
    if emit_ipv6 && !flt_v6_rules.is_empty() {
        append_anchored_block(&mut script, "/ipv6 firewall filter", &flt_v6_rules);
    }
    script.push(String::new());

    if !nat_v4_rules.is_empty() || !nat_v6_rules.is_empty() {
        script.push("# 5. NAT (/ip firewall nat)".to_owned());
        if !nat_v4_rules.is_empty() {
            append_anchored_block(&mut script, "/ip firewall nat", &nat_v4_rules);
        }
        if emit_ipv6 && !nat_v6_rules.is_empty() {
            append_anchored_block(&mut script, "/ipv6 firewall nat", &nat_v6_rules);
        }
        script.push(String::new());
    }

    if !mangle_v4_rules.is_empty() || !mangle_v6_rules.is_empty() {
        script.push("# 6. Mangle (MSS clamping)".to_owned());
        if !mangle_v4_rules.is_empty() {
            append_anchored_block(&mut script, "/ip firewall mangle", &mangle_v4_rules);
        }
        if emit_ipv6 && !mangle_v6_rules.is_empty() {
            append_anchored_block(&mut script, "/ipv6 firewall mangle", &mangle_v6_rules);
        }
        script.push(String::new());
    }

    // 7. Troca limpa: remove nm:* antigas, promove nm-next:<tx8>:* -> nm:* e fixa guards no topo via ID interno
    script.push(
        "# 7. Troca limpa: remove nm:* antigas, promove nm-next e fixa ManagementGuard no topo"
            .to_owned(),
    );
    let mut tables_to_swap = vec![
        "/ip firewall raw",
        "/ip firewall filter",
        "/ip firewall nat",
        "/ip firewall mangle",
    ];
    if emit_ipv6 {
        tables_to_swap.extend([
            "/ipv6 firewall raw",
            "/ipv6 firewall filter",
            "/ipv6 firewall nat",
            "/ipv6 firewall mangle",
        ]);
    }
    for table in &tables_to_swap {
        script.push(format!("{table} remove [find comment~\"^nm:\"]"));
    }
    for table in &tables_to_swap {
        script.push(format!(
            ":foreach r in=[{table} find comment~\"^{PLACEHOLDER_NEXT_PREFIX}\"] do={{ :local c [{table} get $r comment]; {table} set $r comment=(\"nm:\" . [:pick $c 17 [:len $c]]); }}"
        ));
    }
    // Remove /interface list de zonas deletadas após a remoção das regras antigas que poderiam referenciá-las.
    if zones_with_iface_list.is_empty() {
        script.push("/interface list remove [find comment~\"^nm:zone:\"]".to_owned());
    } else {
        let keep_clauses: Vec<String> = zones_with_iface_list
            .iter()
            .filter_map(|z| zone_list_names.get(z))
            .map(|name| format!("name!=\"{}\"", escape_routeros(name)))
            .collect();
        script.push(format!(
            "/interface list remove [find where comment~\"^nm:zone:\" and {}]",
            keep_clauses.join(" and ")
        ));
    }
    // Move as regras de ManagementGuard para o topo por ID interno (jamais `destination=0` numérico),
    // tanto em /raw (protegendo contra quick-block) quanto em /filter.
    if desired.management_guard.enabled {
        let mut raw_guard_comments = Vec::new();
        for wg in &wg_ifaces {
            raw_guard_comments.push(format!("nm:guard:raw_vpn_{}", sanitize_slug(wg)));
        }
        raw_guard_comments.push("nm:guard:raw_mgmt_in".to_owned());
        raw_guard_comments.push("nm:guard:raw_mgmt_out".to_owned());
        for comment in raw_guard_comments.iter().rev() {
            append_move_to_top(&mut script, "/ip firewall raw", comment);
        }
        if emit_ipv6 {
            for comment in raw_guard_comments.iter().rev() {
                append_move_to_top(&mut script, "/ipv6 firewall raw", comment);
            }
        }
    }
    for comment in guard_v4_comments.iter().rev() {
        append_move_to_top(&mut script, "/ip firewall filter", comment);
    }
    if emit_ipv6 {
        for comment in guard_v6_comments.iter().rev() {
            append_move_to_top(&mut script, "/ipv6 firewall filter", comment);
        }
    }

    let content = format!("{}\n", script.join("\n"));
    let desired_hash = sha256_hex(&content);
    let base_state_hash = ctx
        .observed
        .as_ref()
        .map(|o| o.state_hash.clone())
        .unwrap_or_default();
    let unified_diff = ctx
        .previous_rendered
        .as_deref()
        .and_then(|prev| unified_diff(prev, &content, "netmonitor-firewall.rsc"));

    let changes = plan_changes(ctx.observed.as_ref().map(|o| &o.canonical), desired);

    ApplyPlan {
        target_id: ctx.target_meta.target_id,
        revision_id: None,
        base_state_hash,
        desired_hash,
        changes,
        warnings,
        blockers,
        rendered_artifacts: vec![RenderedArtifact {
            format: ArtifactFormat::RouterosScript,
            filename: "netmonitor-firewall.rsc".to_owned(),
            content,
            unified_diff,
        }],
        management_guard_summary: ManagementGuardSummary {
            enabled: desired.management_guard.enabled,
            ssh_ports: desired.management_guard.preserve_ssh_ports.clone(),
            management_cidrs: mgmt_cidrs.into_iter().collect(),
            agent_egress_preserved: false,
            established_preserved: desired.management_guard.preserve_established,
        },
        requires_commit_confirm: true,
        default_confirm_timeout_secs: DEFAULT_CONFIRM_TIMEOUT_SECS,
    }
}

fn build_raw_rules(
    is_ipv6: bool,
    wg_ifaces: &BTreeSet<String>,
    guard_enabled: bool,
) -> Vec<String> {
    let suffix = if is_ipv6 { "v6" } else { "v4" };
    let mut rules = Vec::new();
    if guard_enabled {
        for wg in wg_ifaces {
            let esc_wg = escape_routeros(wg);
            let slug = sanitize_slug(wg);
            rules.push(format!(
                "chain=prerouting in-interface=\"{esc_wg}\" action=accept comment=\"{PLACEHOLDER_NEXT_PREFIX}guard:raw_vpn_{slug}\""
            ));
        }
        rules.push(format!(
            "chain=prerouting src-address-list=\"{MGMT_GUARD_LIST}\" action=accept comment=\"{PLACEHOLDER_NEXT_PREFIX}guard:raw_mgmt_in\""
        ));
        rules.push(format!(
            "chain=prerouting dst-address-list=\"{MGMT_GUARD_LIST}\" action=accept comment=\"{PLACEHOLDER_NEXT_PREFIX}guard:raw_mgmt_out\""
        ));
    }
    let qb_log_prefix = format_system_log_prefix("qblock00", "drop");
    // Bloqueio rápido Ingress com log rate-limited separado do drop.
    rules.push(format!(
        "chain=prerouting src-address-list=\"{QUICK_BLOCK_INGRESS_LIST}\" limit={DEFAULT_LOG_LIMIT_PER_MIN}/1m,10:packet action=log log-prefix=\"{qb_log_prefix}\" comment=\"{PLACEHOLDER_NEXT_PREFIX}log:quick_block_in_{suffix}\""
    ));
    rules.push(format!(
        "chain=prerouting src-address-list=\"{QUICK_BLOCK_INGRESS_LIST}\" action=drop comment=\"{PLACEHOLDER_NEXT_PREFIX}quick_block:raw_in_{suffix}\""
    ));
    // Bloqueio rápido Egress com log rate-limited separado do drop.
    rules.push(format!(
        "chain=prerouting dst-address-list=\"{QUICK_BLOCK_EGRESS_LIST}\" limit={DEFAULT_LOG_LIMIT_PER_MIN}/1m,10:packet action=log log-prefix=\"{qb_log_prefix}\" comment=\"{PLACEHOLDER_NEXT_PREFIX}log:quick_block_out_{suffix}\""
    ));
    rules.push(format!(
        "chain=prerouting dst-address-list=\"{QUICK_BLOCK_EGRESS_LIST}\" action=drop comment=\"{PLACEHOLDER_NEXT_PREFIX}quick_block:raw_out_{suffix}\""
    ));
    rules
}

/// Emite comandos autocontidos de linha única usando âncora por ID interno (`*N`),
/// sem nunca usar `place-before=0/1/2` numérico e sem depender de `:local` entre chamadas SSH.
///
/// Cada linha é isolada em bloco anônimo `{ ... }` para que declarações `:local a` nunca
/// colidam no mesmo escopo lexical ao empacotar várias linhas no `:do { ... }` ou `/import`.
fn append_anchored_block(out: &mut Vec<String>, table: &str, rule_args: &[String]) {
    for args in rule_args {
        out.push(format!(
            "{{ :local a ([{table} find where !(comment~\"^{PLACEHOLDER_NEXT_PREFIX}\")]->0); :if ([:len $a] > 0) do={{ {table} add {args} place-before=$a }} else={{ {table} add {args} }} }}"
        ));
    }
}

/// Move a regra com `comment` para o topo da tabela usando ID interno (`*N`),
/// jamais usando `destination=0` numérico (que falha em SSH não-interativo).
/// Envolvido em `{ ... }` para isolar o escopo de `:local top` / `:local ids`.
fn append_move_to_top(out: &mut Vec<String>, table: &str, comment: &str) {
    let esc = escape_routeros(comment);
    out.push(format!(
        "{{ :local top ([{table} find]->0); :local ids [{table} find comment=\"{esc}\"]; :if ([:len $top] > 0 && [:len $ids] > 0 && ($ids->0) != $top) do={{ {table} move $ids destination=$top }} }}"
    ));
}

#[allow(clippy::too_many_arguments)]
fn emit_canonical_rule(
    rule: &FirewallRule,
    emit_ipv6: bool,
    zone_list_names: &BTreeMap<String, String>,
    zones_with_iface_list: &BTreeSet<String>,
    zone_subnet_lists_v4: &BTreeMap<String, String>,
    zone_subnet_lists_v6: &BTreeMap<String, String>,
    zone_map: &BTreeMap<&str, &FirewallZone>,
    addr_groups: &BTreeMap<&str, &AddressGroup>,
    svc_groups: &BTreeMap<&str, &ServiceGroup>,
    group_families: &BTreeMap<String, (bool, bool, Vec<String>)>,
    neg_v4_lines: &mut Vec<String>,
    neg_v6_lines: &mut Vec<String>,
    flt_v4: &mut Vec<String>,
    flt_v6: &mut Vec<String>,
    warnings: &mut Vec<DriverDiagnostic>,
    blockers: &mut Vec<DriverDiagnostic>,
) {
    let chain = match rule.direction {
        RuleDirection::Input => "input",
        RuleDirection::Output => "output",
        RuleDirection::Forward => "forward",
    };

    // Resolve serviços (ServiceGroup ou inline) expandindo TcpUdp em TCP + UDP e múltiplos icmp_types.
    // Fail-closed: ServiceGroup ausente/vazio, Inline vazio ou icmp_type inválido gera blocker.
    let expanded_services = match expand_services(&rule.service, svc_groups, rule.id, &rule.name) {
        Ok(svcs) => svcs,
        Err(diag) => {
            blockers.push(diag);
            return;
        }
    };
    if expanded_services.len() > 1 {
        warnings.push(DriverDiagnostic {
            code: DriverDiagnosticCode::ServiceGroupExpanded,
            severity: DiagnosticSeverity::Info,
            item_id: Some(rule.id.to_string()),
            field: Some("service".to_owned()),
            message: format!(
                "Regra '{}' expandida em {} regras RouterOS por combinar múltiplos protocolos ou tipos ICMP.",
                rule.name,
                expanded_services.len()
            ),
            fallback_behavior: None,
        });
    }

    // Resolve janelas de horário (split automático se cruzar meia-noite) com validação estrita `HH:MM[:SS]`.
    let time_clauses = if let Some(sched) = &rule.schedule {
        if sched.utc {
            warnings.push(DriverDiagnostic {
                code: DriverDiagnosticCode::UnsupportedScheduleTimezone,
                severity: DiagnosticSeverity::Warning,
                item_id: Some(rule.id.to_string()),
                field: Some("schedule.utc".to_owned()),
                message: format!(
                    "Regra '{}': RouterOS avalia `time=` sempre no relógio local do roteador (sem flag UTC por regra).",
                    rule.name
                ),
                fallback_behavior: Some("Aplicado no fuso horário configurado em /system clock.".to_owned()),
            });
        }
        match expand_schedule_clauses(sched) {
            Ok(clauses) => clauses,
            Err(err_msg) => {
                blockers.push(DriverDiagnostic {
                    code: DriverDiagnosticCode::UnsupportedScheduleTimezone,
                    severity: DiagnosticSeverity::Blocker,
                    item_id: Some(rule.id.to_string()),
                    field: Some("schedule".to_owned()),
                    message: format!("Regra '{}': {err_msg}", rule.name),
                    fallback_behavior: None,
                });
                return;
            }
        }
    } else {
        vec![None]
    };

    // Determina quais famílias emitir (IPv4 e/ou IPv6).
    let wants_v4 = matches!(rule.family, IpFamily::Any | IpFamily::Ipv4);
    let wants_v6 = emit_ipv6 && matches!(rule.family, IpFamily::Any | IpFamily::Ipv6);

    let src_v4_clauses = if wants_v4 {
        resolve_addr_clauses(
            &rule.src,
            "src",
            IpFamily::Ipv4,
            addr_groups,
            group_families,
            neg_v4_lines,
            blockers,
            rule.id,
        )
    } else {
        Vec::new()
    };
    let dst_v4_clauses = if wants_v4 {
        resolve_addr_clauses(
            &rule.dest,
            "dst",
            IpFamily::Ipv4,
            addr_groups,
            group_families,
            neg_v4_lines,
            blockers,
            rule.id,
        )
    } else {
        Vec::new()
    };
    let src_v6_clauses = if wants_v6 {
        resolve_addr_clauses(
            &rule.src,
            "src",
            IpFamily::Ipv6,
            addr_groups,
            group_families,
            neg_v6_lines,
            blockers,
            rule.id,
        )
    } else {
        Vec::new()
    };
    let dst_v6_clauses = if wants_v6 {
        resolve_addr_clauses(
            &rule.dest,
            "dst",
            IpFamily::Ipv6,
            addr_groups,
            group_families,
            neg_v6_lines,
            blockers,
            rule.id,
        )
    } else {
        Vec::new()
    };

    let zone_clauses_v4 = build_zone_clauses(
        rule,
        zone_list_names,
        zones_with_iface_list,
        zone_subnet_lists_v4,
        zone_map,
    );
    let zone_clauses_v6 = build_zone_clauses(
        rule,
        zone_list_names,
        zones_with_iface_list,
        zone_subnet_lists_v6,
        zone_map,
    );
    let rule_log_prefix = format_log_prefix(rule.id, &rule.action);
    let disabled_clause = if rule.enabled { "" } else { " disabled=yes" };
    let rate_clause = rule.rate_limit.as_ref().map(|rl| {
        let unit = match rl.per {
            TimeUnit::Second => "1s",
            TimeUnit::Minute => "1m",
            TimeUnit::Hour => "1h",
        };
        let burst = rl.burst.unwrap_or(rl.count);
        format!(" limit={}/{unit},{burst}:packet", rl.count)
    });

    // Helper para emitir em uma família específica.
    let emit_family = |is_v6: bool,
                       zone_clauses: &str,
                       src_list: &[String],
                       dst_list: &[String],
                       target: &mut Vec<String>| {
        let action_clause = build_action_clause(&rule.action, is_v6);
        let mut sub_idx = 0usize;
        for svc in &expanded_services {
            if is_v6 && matches!(svc.protocol, Protocol::Icmp) {
                continue;
            }
            if !is_v6 && matches!(svc.protocol, Protocol::Icmpv6) {
                continue;
            }
            let svc_clause = build_service_clause(svc, rule.service.negate);
            for src_c in src_list {
                for dst_c in dst_list {
                    for time_c in &time_clauses {
                        let time_part = time_c
                            .as_deref()
                            .map(|t| format!(" time={t}"))
                            .unwrap_or_default();
                        let comment_suffix = if sub_idx == 0 {
                            rule.id.to_string()
                        } else {
                            format!("{}:{sub_idx}", rule.id)
                        };
                        let common = format!(
                            "chain={chain}{zone_clauses}{src_c}{dst_c}{svc_clause}{time_part}{disabled_clause}"
                        );

                        // Log com rate-limit SEMPRE em regra separada antes do veredito (nunca `limit=` junto do drop!).
                        if rule.log.enabled {
                            let limit_min = rule
                                .log
                                .rate_limit_per_min
                                .unwrap_or(DEFAULT_LOG_LIMIT_PER_MIN)
                                .max(1);
                            target.push(format!(
                                "{common} limit={limit_min}/1m,10:packet action=log log-prefix=\"{rule_log_prefix}\" comment=\"{PLACEHOLDER_NEXT_PREFIX}log:{comment_suffix}\""
                            ));
                        }

                        // Rate-limit de regra só vai direto na regra quando `action == Accept`
                        // (evita que pacotes excedentes escapem de um `drop`).
                        let rl_part = if matches!(rule.action, RuleAction::Accept) {
                            rate_clause.as_deref().unwrap_or("")
                        } else {
                            ""
                        };
                        target.push(format!(
                            "{common}{rl_part} {action_clause} comment=\"{PLACEHOLDER_NEXT_PREFIX}{comment_suffix}\""
                        ));
                        sub_idx += 1;
                    }
                }
            }
        }
    };

    if wants_v4 && !src_v4_clauses.is_empty() && !dst_v4_clauses.is_empty() {
        if let Some(zc) = zone_clauses_v4.as_deref() {
            emit_family(false, zc, &src_v4_clauses, &dst_v4_clauses, flt_v4);
        }
    }
    if wants_v6 && !src_v6_clauses.is_empty() && !dst_v6_clauses.is_empty() {
        if let Some(zc) = zone_clauses_v6.as_deref() {
            emit_family(true, zc, &src_v6_clauses, &dst_v6_clauses, flt_v6);
        }
    }
}

struct NatEmitCtx<'a> {
    emit_ipv6: bool,
    is_legacy_v6: bool,
    zone_list_names: &'a BTreeMap<String, String>,
    zone_subnet_lists: &'a BTreeMap<String, String>,
    zone_map: &'a BTreeMap<&'a str, &'a FirewallZone>,
    addr_groups: &'a BTreeMap<&'a str, &'a AddressGroup>,
    group_families: &'a BTreeMap<String, (bool, bool, Vec<String>)>,
}

#[allow(clippy::too_many_arguments)]
fn emit_nat_rule(
    nat: &NatRule,
    ctx: &NatEmitCtx<'_>,
    neg_v4_lines: &mut Vec<String>,
    neg_v6_lines: &mut Vec<String>,
    nat_v4: &mut Vec<String>,
    nat_v6: &mut Vec<String>,
    flt_v4: &mut Vec<String>,
    flt_v6: &mut Vec<String>,
    warnings: &mut Vec<DriverDiagnostic>,
    blockers: &mut Vec<DriverDiagnostic>,
) {
    let disabled = if nat.enabled { "" } else { " disabled=yes" };
    let log_part = if nat.log {
        format!(" log=yes log-prefix=\"NM_FW:{}:nat \"", short_uuid(nat.id))
    } else {
        String::new()
    };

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
            if internal_ip.is_ipv6() {
                if ctx.is_legacy_v6 {
                    blockers.push(DriverDiagnostic {
                        code: DriverDiagnosticCode::RouterosLegacyV6Limited,
                        severity: DiagnosticSeverity::Blocker,
                        item_id: Some(nat.id.to_string()),
                        field: Some("internalIp".to_owned()),
                        message: format!(
                            "Port forward IPv6 '{}' não é suportado no RouterOS 6.x (exige RouterOS 7+).",
                            nat.name
                        ),
                        fallback_behavior: None,
                    });
                    return;
                }
                if !ctx.emit_ipv6 {
                    return;
                }
            }

            if *reflection && dest_zone.is_none() {
                blockers.push(DriverDiagnostic {
                    code: DriverDiagnosticCode::OpenwrtRedirectMissingDestZone,
                    severity: DiagnosticSeverity::Blocker,
                    item_id: Some(nat.id.to_string()),
                    field: Some("destZone".to_owned()),
                    message: format!(
                        "Port forward '{}' com NAT reflection ativado exige `destZone` definida.",
                        nat.name
                    ),
                    fallback_behavior: None,
                });
                return;
            }

            let target_family = if internal_ip.is_ipv6() {
                IpFamily::Ipv6
            } else {
                IpFamily::Ipv4
            };
            let neg_target = if internal_ip.is_ipv6() {
                neg_v6_lines
            } else {
                neg_v4_lines
            };
            let src_clauses = resolve_addr_clauses(
                allowed_src,
                "src",
                target_family,
                ctx.addr_groups,
                ctx.group_families,
                neg_target,
                blockers,
                nat.id,
            );
            if src_clauses.is_empty() {
                // Fail-closed: `allowed_src` restringiu a outra família IP; nunca abrir para 0.0.0.0/0.
                return;
            }

            let src_list = ctx
                .zone_list_names
                .get(src_zone)
                .cloned()
                .unwrap_or_else(|| format!("nm-z-{}", sanitize_slug(src_zone)));
            let protos = match proto {
                Protocol::TcpUdp => vec!["tcp", "udp"],
                Protocol::Tcp => vec!["tcp"],
                Protocol::Udp => vec!["udp"],
                _ => vec!["tcp"],
            };
            let ext_p = format_port_spec(external_port);
            let int_p = internal_port
                .as_ref()
                .map(format_port_spec)
                .unwrap_or_else(|| ext_p.clone());
            let dip_part = src_dip
                .as_deref()
                .map(|d| format!(" dst-address=\"{}\"", escape_routeros(d)))
                .unwrap_or_default();

            for (idx, p) in protos.iter().enumerate() {
                let match_ingress = if *reflection {
                    format!("dst-address-type=local{dip_part}")
                } else {
                    format!("in-interface-list=\"{src_list}\"{dip_part}")
                };

                for (s_idx, src_clause) in src_clauses.iter().enumerate() {
                    let id_tag = if idx == 0 && s_idx == 0 {
                        format!("nat:{}", nat.id)
                    } else if src_clauses.len() == 1 {
                        format!("nat:{}:{idx}", nat.id)
                    } else {
                        format!("nat:{}:{idx}:{s_idx}", nat.id)
                    };
                    let fwd_tag = if src_clauses.len() == 1 {
                        format!("fwd_nat:{}:{idx}", nat.id)
                    } else {
                        format!("fwd_nat:{}:{idx}:{s_idx}", nat.id)
                    };
                    let stmt = format!(
                        "chain=dstnat {match_ingress}{src_clause} protocol={p} dst-port=\"{ext_p}\" action=dst-nat to-addresses={internal_ip} to-ports=\"{int_p}\"{log_part}{disabled} comment=\"{PLACEHOLDER_NEXT_PREFIX}{id_tag}\""
                    );
                    let fwd_stmt = format!(
                        "chain=forward connection-nat-state=dstnat{src_clause} dst-address={internal_ip} protocol={p} dst-port=\"{int_p}\" action=accept{disabled} comment=\"{PLACEHOLDER_NEXT_PREFIX}{fwd_tag}\""
                    );
                    if internal_ip.is_ipv6() {
                        nat_v6.push(stmt);
                        flt_v6.push(fwd_stmt);
                    } else {
                        nat_v4.push(stmt);
                        flt_v4.push(fwd_stmt);
                    }
                }

                if *reflection && !internal_ip.is_ipv6() {
                    let dz = dest_zone.as_deref().unwrap_or("lan");
                    let src_sub_part = ctx
                        .zone_subnet_lists
                        .get(dz)
                        .map(|sl| format!(" src-address-list=\"{sl}\""))
                        .or_else(|| {
                            ctx.zone_map.get(dz).and_then(|z| {
                                z.subnets
                                    .first()
                                    .map(|s| format!(" src-address=\"{}\"", escape_routeros(s)))
                            })
                        })
                        .unwrap_or_default();
                    let out_list = ctx
                        .zone_list_names
                        .get(dz)
                        .cloned()
                        .unwrap_or_else(|| format!("nm-z-{}", sanitize_slug(dz)));
                    nat_v4.push(format!(
                        "chain=srcnat out-interface-list=\"{out_list}\"{src_sub_part} dst-address={internal_ip} protocol={p} dst-port=\"{int_p}\" action=masquerade{disabled} comment=\"{PLACEHOLDER_NEXT_PREFIX}hairpin:{}:{idx}\"",
                        nat.id
                    ));
                }
            }

            if *reflection {
                warnings.push(DriverDiagnostic {
                    code: DriverDiagnosticCode::NatReflectionEmulated,
                    severity: DiagnosticSeverity::Info,
                    item_id: Some(nat.id.to_string()),
                    field: Some("reflection".to_owned()),
                    message: format!(
                        "NAT reflection (hairpin) em '{}' emulado no RouterOS via dst-address-type=local + regra srcnat masquerade.",
                        nat.name
                    ),
                    fallback_behavior: None,
                });
            }
        }
        NatKind::Masquerade { out_zone, src } => {
            let src_clauses = resolve_addr_clauses(
                src,
                "src",
                IpFamily::Ipv4,
                ctx.addr_groups,
                ctx.group_families,
                neg_v4_lines,
                blockers,
                nat.id,
            );
            if src_clauses.is_empty() {
                return;
            }
            let out_list = ctx
                .zone_list_names
                .get(out_zone)
                .cloned()
                .unwrap_or_else(|| format!("nm-z-{}", sanitize_slug(out_zone)));
            for (s_idx, src_clause) in src_clauses.iter().enumerate() {
                let tag = if s_idx == 0 && src_clauses.len() == 1 {
                    format!("nat:{}", nat.id)
                } else {
                    format!("nat:{}:{s_idx}", nat.id)
                };
                nat_v4.push(format!(
                    "chain=srcnat out-interface-list=\"{out_list}\"{src_clause} action=masquerade{log_part}{disabled} comment=\"{PLACEHOLDER_NEXT_PREFIX}{tag}\""
                ));
            }
        }
        NatKind::Snat {
            out_zone,
            src,
            to_ip,
        } => {
            if to_ip.is_ipv6() {
                if ctx.is_legacy_v6 {
                    blockers.push(DriverDiagnostic {
                        code: DriverDiagnosticCode::RouterosLegacyV6Limited,
                        severity: DiagnosticSeverity::Blocker,
                        item_id: Some(nat.id.to_string()),
                        field: Some("toIp".to_owned()),
                        message: format!("SNAT IPv6 '{}' exige RouterOS 7+.", nat.name),
                        fallback_behavior: None,
                    });
                    return;
                }
                if !ctx.emit_ipv6 {
                    return;
                }
            }
            let target_family = if to_ip.is_ipv6() {
                IpFamily::Ipv6
            } else {
                IpFamily::Ipv4
            };
            let neg_target = if to_ip.is_ipv6() {
                neg_v6_lines
            } else {
                neg_v4_lines
            };
            let src_clauses = resolve_addr_clauses(
                src,
                "src",
                target_family,
                ctx.addr_groups,
                ctx.group_families,
                neg_target,
                blockers,
                nat.id,
            );
            if src_clauses.is_empty() {
                return;
            }
            let out_list = ctx
                .zone_list_names
                .get(out_zone)
                .cloned()
                .unwrap_or_else(|| format!("nm-z-{}", sanitize_slug(out_zone)));
            for (s_idx, src_clause) in src_clauses.iter().enumerate() {
                let tag = if s_idx == 0 && src_clauses.len() == 1 {
                    format!("nat:{}", nat.id)
                } else {
                    format!("nat:{}:{s_idx}", nat.id)
                };
                let stmt = format!(
                    "chain=srcnat out-interface-list=\"{out_list}\"{src_clause} action=src-nat to-addresses={to_ip}{log_part}{disabled} comment=\"{PLACEHOLDER_NEXT_PREFIX}{tag}\""
                );
                if to_ip.is_ipv6() {
                    nat_v6.push(stmt);
                } else {
                    nat_v4.push(stmt);
                }
            }
        }
    }
}

fn resolve_zone_clause(
    zone_id: &str,
    is_src: bool,
    zone_list_names: &BTreeMap<String, String>,
    zones_with_iface_list: &BTreeSet<String>,
    zone_subnet_lists: &BTreeMap<String, String>,
    zone_map: &BTreeMap<&str, &FirewallZone>,
) -> Option<String> {
    if zone_id == "*" {
        return Some(String::new());
    }
    if zones_with_iface_list.contains(zone_id) {
        let list = zone_list_names
            .get(zone_id)
            .cloned()
            .unwrap_or_else(|| format!("nm-z-{}", sanitize_slug(zone_id)));
        let attr = if is_src {
            "in-interface-list"
        } else {
            "out-interface-list"
        };
        return Some(format!(" {attr}=\"{list}\""));
    }
    if let Some(sub_list) = zone_subnet_lists.get(zone_id) {
        let attr = if is_src {
            "src-address-list"
        } else {
            "dst-address-list"
        };
        return Some(format!(" {attr}=\"{sub_list}\""));
    }
    if zone_map.contains_key(zone_id) {
        // Zona existe no ruleset mas sem interfaces nem subnets da família atual: não emitir lista inexistente.
        return None;
    }
    let list = zone_list_names
        .get(zone_id)
        .cloned()
        .unwrap_or_else(|| format!("nm-z-{}", sanitize_slug(zone_id)));
    let attr = if is_src {
        "in-interface-list"
    } else {
        "out-interface-list"
    };
    Some(format!(" {attr}=\"{list}\""))
}

fn build_zone_clauses(
    rule: &FirewallRule,
    zone_list_names: &BTreeMap<String, String>,
    zones_with_iface_list: &BTreeSet<String>,
    zone_subnet_lists: &BTreeMap<String, String>,
    zone_map: &BTreeMap<&str, &FirewallZone>,
) -> Option<String> {
    let mut out = String::new();
    if let Some(sz) = &rule.src_zone {
        out.push_str(&resolve_zone_clause(
            sz,
            true,
            zone_list_names,
            zones_with_iface_list,
            zone_subnet_lists,
            zone_map,
        )?);
    }
    if let Some(dz) = &rule.dest_zone {
        out.push_str(&resolve_zone_clause(
            dz,
            false,
            zone_list_names,
            zones_with_iface_list,
            zone_subnet_lists,
            zone_map,
        )?);
    }
    Some(out)
}

#[allow(clippy::too_many_arguments)]
fn resolve_addr_clauses(
    am: &AddressMatch,
    side: &str, // "src" | "dst"
    family: IpFamily,
    addr_groups: &BTreeMap<&str, &AddressGroup>,
    group_families: &BTreeMap<String, (bool, bool, Vec<String>)>,
    neg_addrlist_lines: &mut Vec<String>,
    blockers: &mut Vec<DriverDiagnostic>,
    rule_id: uuid::Uuid,
) -> Vec<String> {
    let bang = if am.negate { "!" } else { "" };
    match &am.match_kind {
        AddressMatchKind::Any => vec![String::new()],
        AddressMatchKind::GroupRef { group_id } => {
            if let Some((has_v4, has_v6, macs)) = group_families.get(group_id) {
                if side == "dst" && !macs.is_empty() {
                    blockers.push(DriverDiagnostic {
                        code: DriverDiagnosticCode::UnsupportedMacInOutput,
                        severity: DiagnosticSeverity::Blocker,
                        item_id: Some(rule_id.to_string()),
                        field: Some("dest".to_owned()),
                        message: format!(
                            "Grupo '{}' contém endereço MAC usado em destino (`dest`): RouterOS suporta apenas `src-mac-address`.",
                            group_id
                        ),
                        fallback_behavior: None,
                    });
                    return Vec::new();
                }
                let slug = sanitize_slug(group_id);
                let has_ip = match family {
                    IpFamily::Ipv4 | IpFamily::Any => *has_v4,
                    IpFamily::Ipv6 => *has_v6,
                };
                if am.negate && ((has_ip && !macs.is_empty()) || macs.len() > 1) {
                    blockers.push(DriverDiagnostic {
                        code: DriverDiagnosticCode::IpsetEntryLimitExceeded,
                        severity: DiagnosticSeverity::Blocker,
                        item_id: Some(rule_id.to_string()),
                        field: Some(side.to_owned()),
                        message: format!(
                            "Grupo '{}' negado combina múltiplos MACs ou IP+MAC: expandir em múltiplas regras negadas violaria a Lei de De Morgan.",
                            group_id
                        ),
                        fallback_behavior: None,
                    });
                    return Vec::new();
                }
                let mut clauses = Vec::new();
                if has_ip {
                    // RouterOS exige '!' FORA das aspas (`src-address-list=!"nm-grp-..."`).
                    clauses.push(format!(" {side}-address-list={bang}\"nm-grp-{slug}\""));
                }
                if side == "src" {
                    for mac in macs {
                        let esc_mac = escape_routeros(mac);
                        if am.negate {
                            clauses.push(format!(" src-mac-address=!{esc_mac}"));
                        } else {
                            clauses.push(format!(" src-mac-address=\"{esc_mac}\""));
                        }
                    }
                }
                clauses
            } else if addr_groups.contains_key(group_id.as_str()) {
                Vec::new()
            } else {
                blockers.push(DriverDiagnostic {
                    code: DriverDiagnosticCode::IpsetEntryLimitExceeded,
                    severity: DiagnosticSeverity::Blocker,
                    item_id: Some(rule_id.to_string()),
                    field: Some(side.to_owned()),
                    message: format!(
                        "Grupo de endereços '{}' referenciado em '{side}' não existe (bloqueado para evitar fail-open).",
                        group_id
                    ),
                    fallback_behavior: None,
                });
                Vec::new()
            }
        }
        AddressMatchKind::Inline { entries } => {
            let mut ip_items = Vec::new();
            let mut mac_items = Vec::new();
            let mut has_blocker = false;

            for entry in entries {
                match entry {
                    AddressEntry::Ip { ip } => {
                        let matches_fam = match family {
                            IpFamily::Ipv4 | IpFamily::Any => ip.is_ipv4(),
                            IpFamily::Ipv6 => ip.is_ipv6(),
                        };
                        if matches_fam {
                            ip_items.push(ip.to_string());
                        }
                    }
                    AddressEntry::Cidr { cidr } => {
                        if classify_cidr_or_ip(cidr) == Some(family) {
                            ip_items.push(cidr.clone());
                        }
                    }
                    AddressEntry::Range { start, end } => {
                        let matches_fam = match family {
                            IpFamily::Ipv4 | IpFamily::Any => start.is_ipv4() && end.is_ipv4(),
                            IpFamily::Ipv6 => start.is_ipv6() && end.is_ipv6(),
                        };
                        if matches_fam {
                            ip_items.push(format!("{start}-{end}"));
                        }
                    }
                    AddressEntry::Mac { mac } => {
                        if side == "src" {
                            mac_items.push(mac.clone());
                        } else {
                            blockers.push(DriverDiagnostic {
                                code: DriverDiagnosticCode::UnsupportedMacInOutput,
                                severity: DiagnosticSeverity::Blocker,
                                item_id: Some(rule_id.to_string()),
                                field: Some("dest".to_owned()),
                                message: format!(
                                    "Endereço MAC '{}' em destino (`dest`) não é suportado no RouterOS (apenas `src-mac-address`).",
                                    mac
                                ),
                                fallback_behavior: None,
                            });
                            has_blocker = true;
                        }
                    }
                    AddressEntry::Fqdn { hostname } => {
                        blockers.push(DriverDiagnostic {
                            code: DriverDiagnosticCode::UnsupportedFqdnStaticOnly,
                            severity: DiagnosticSeverity::Blocker,
                            item_id: Some(rule_id.to_string()),
                            field: Some(side.to_owned()),
                            message: format!(
                                "FQDN '{}' inline não é aceito em `{side}-address` no RouterOS; cadastre-o em um AddressGroup para resolução nativa via address-list.",
                                hostname
                            ),
                            fallback_behavior: None,
                        });
                        has_blocker = true;
                    }
                    AddressEntry::Country { code } => {
                        blockers.push(DriverDiagnostic {
                            code: DriverDiagnosticCode::UnsupportedGeoipDatabase,
                            severity: DiagnosticSeverity::Blocker,
                            item_id: Some(rule_id.to_string()),
                            field: Some(side.to_owned()),
                            message: format!(
                                "País '{}' inline deve ser referenciado via AddressGroup para expandir em address-list.",
                                code.to_ascii_uppercase()
                            ),
                            fallback_behavior: None,
                        });
                        has_blocker = true;
                    }
                }
            }

            if has_blocker {
                return Vec::new();
            }

            // Lei de De Morgan: `negate: true` com 2+ itens inline NUNCA pode gerar múltiplas regras
            // negadas (que derrubariam 100% do tráfego). Sintetizamos uma address-list dedicada `nm-neg-*`.
            if am.negate && ip_items.len() + mac_items.len() > 1 {
                if !mac_items.is_empty() {
                    blockers.push(DriverDiagnostic {
                        code: DriverDiagnosticCode::IpsetEntryLimitExceeded,
                        severity: DiagnosticSeverity::Blocker,
                        item_id: Some(rule_id.to_string()),
                        field: Some(side.to_owned()),
                        message: "Negação inline com múltiplos MACs ou mistura IP+MAC não pode ser compilada sem violar a Lei de De Morgan no RouterOS.".to_owned(),
                        fallback_behavior: None,
                    });
                    return Vec::new();
                }
                let short = short_uuid(rule_id);
                let list_name = format!("nm-neg-{short}-{side}");
                let table = if family == IpFamily::Ipv6 {
                    "/ipv6 firewall address-list"
                } else {
                    "/ip firewall address-list"
                };
                let mut seen = BTreeSet::new();
                for raw_item in &ip_items {
                    let norm = normalize_routeros_address_list_entry(raw_item, family)
                        .map(|(s, _)| s)
                        .unwrap_or_else(|_| raw_item.clone());
                    if seen.insert(norm.clone()) {
                        neg_addrlist_lines.push(format!(
                            "{table} add list=\"{list_name}\" address=\"{}\" comment=\"nm:neg:{short}\"",
                            escape_routeros(&norm)
                        ));
                    }
                }
                return vec![format!(" {side}-address-list=!\"{list_name}\"")];
            }

            let mut clauses = Vec::new();
            for item in &ip_items {
                let esc = escape_routeros(item);
                if am.negate {
                    clauses.push(format!(" {side}-address=!{esc}"));
                } else {
                    clauses.push(format!(" {side}-address=\"{esc}\""));
                }
            }
            for mac in &mac_items {
                let esc = escape_routeros(mac);
                if am.negate {
                    clauses.push(format!(" src-mac-address=!{esc}"));
                } else {
                    clauses.push(format!(" src-mac-address=\"{esc}\""));
                }
            }
            clauses
        }
    }
}

fn expand_services(
    sm: &ServiceMatch,
    svc_groups: &BTreeMap<&str, &ServiceGroup>,
    rule_id: uuid::Uuid,
    rule_name: &str,
) -> Result<Vec<ServiceEntry>, DriverDiagnostic> {
    let raw: Vec<ServiceEntry> = match &sm.match_kind {
        ServiceMatchKind::Any => {
            return Ok(vec![ServiceEntry {
                protocol: Protocol::Any,
                ports: Vec::new(),
                icmp_types: Vec::new(),
            }]);
        }
        ServiceMatchKind::Inline { entries } => {
            if entries.is_empty() {
                return Err(DriverDiagnostic {
                    code: DriverDiagnosticCode::ServiceGroupExpanded,
                    severity: DiagnosticSeverity::Blocker,
                    item_id: Some(rule_id.to_string()),
                    field: Some("service".to_owned()),
                    message: format!(
                        "Regra '{rule_name}': lista inline de serviços vazia (bloqueado para evitar fail-open)."
                    ),
                    fallback_behavior: None,
                });
            }
            entries.clone()
        }
        ServiceMatchKind::GroupRef { group_id } => match svc_groups.get(group_id.as_str()) {
            Some(group) if !group.entries.is_empty() => group.entries.clone(),
            _ => {
                return Err(DriverDiagnostic {
                    code: DriverDiagnosticCode::ServiceGroupExpanded,
                    severity: DiagnosticSeverity::Blocker,
                    item_id: Some(rule_id.to_string()),
                    field: Some("service".to_owned()),
                    message: format!(
                        "Regra '{rule_name}': grupo de serviço '{group_id}' inexistente ou vazio (bloqueado para evitar fail-open)."
                    ),
                    fallback_behavior: None,
                });
            }
        },
    };

    let mut out = Vec::new();
    for entry in raw {
        if entry.protocol == Protocol::TcpUdp {
            out.push(ServiceEntry {
                protocol: Protocol::Tcp,
                ports: entry.ports.clone(),
                icmp_types: Vec::new(),
            });
            out.push(ServiceEntry {
                protocol: Protocol::Udp,
                ports: entry.ports,
                icmp_types: Vec::new(),
            });
        } else if !entry.icmp_types.is_empty() {
            if sm.negate && entry.icmp_types.len() > 1 {
                return Err(DriverDiagnostic {
                    code: DriverDiagnosticCode::ServiceGroupExpanded,
                    severity: DiagnosticSeverity::Blocker,
                    item_id: Some(rule_id.to_string()),
                    field: Some("service".to_owned()),
                    message: format!(
                        "Regra '{rule_name}': negação com múltiplos tipos ICMP não pode ser expandida em regras separadas no RouterOS (Lei de De Morgan)."
                    ),
                    fallback_behavior: None,
                });
            }
            let is_v6_icmp = entry.protocol == Protocol::Icmpv6;
            for raw_icmp in &entry.icmp_types {
                let mapped = map_routeros_icmp_option(raw_icmp, is_v6_icmp).ok_or_else(|| {
                    DriverDiagnostic {
                        code: DriverDiagnosticCode::ServiceGroupExpanded,
                        severity: DiagnosticSeverity::Blocker,
                        item_id: Some(rule_id.to_string()),
                        field: Some("service.icmpTypes".to_owned()),
                        message: format!(
                            "Regra '{rule_name}': tipo ICMP '{}' não é reconhecido para conversão em `icmp-options` numérico do RouterOS.",
                            raw_icmp
                        ),
                        fallback_behavior: None,
                    }
                })?;
                out.push(ServiceEntry {
                    protocol: entry.protocol,
                    ports: Vec::new(),
                    icmp_types: vec![mapped],
                });
            }
        } else {
            out.push(entry);
        }
    }
    Ok(out)
}

/// Converte nomes simbólicos ICMP/ICMPv6 ou valores numéricos `type[:code[-code2]]`
/// para o formato numérico exigido por `icmp-options=` no RouterOS.
fn map_routeros_icmp_option(raw: &str, is_v6: bool) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Aceita valores já numéricos no formato RouterOS: `8`, `8:0`, `11:0-255`.
    if is_valid_numeric_icmp_option(trimmed) {
        return Some(trimmed.to_owned());
    }
    let lower = trimmed.to_ascii_lowercase().replace('_', "-");
    let mapped = if is_v6 {
        match lower.as_str() {
            "destination-unreachable" | "dest-unreach" => "1:0-255",
            "packet-too-big" => "2:0",
            "time-exceeded" | "ttl-exceeded" => "3:0-255",
            "parameter-problem" => "4:0-255",
            "echo-request" => "128:0",
            "echo-reply" => "129:0",
            "mld-listener-query" => "130:0",
            "mld-listener-report" => "131:0",
            "mld-listener-done" => "132:0",
            "nd-router-solicit" | "router-solicitation" => "133:0",
            "nd-router-advert" | "router-advertisement" => "134:0",
            "nd-neighbor-solicit" | "neighbor-solicitation" => "135:0",
            "nd-neighbor-advert" | "neighbor-advertisement" => "136:0",
            "nd-redirect" | "redirect" => "137:0",
            _ => return None,
        }
    } else {
        match lower.as_str() {
            "echo-reply" => "0:0",
            "destination-unreachable" | "dest-unreach" => "3:0-255",
            "net-unreachable" | "network-unreachable" => "3:0",
            "host-unreachable" => "3:1",
            "protocol-unreachable" => "3:2",
            "port-unreachable" => "3:3",
            "fragmentation-needed" => "3:4",
            "source-quench" => "4:0",
            "redirect" => "5:0-255",
            "echo-request" => "8:0",
            "router-advertisement" => "9:0",
            "router-solicitation" => "10:0",
            "time-exceeded" => "11:0-255",
            "ttl-exceeded" => "11:0",
            "parameter-problem" => "12:0-255",
            "timestamp-request" => "13:0",
            "timestamp-reply" => "14:0",
            _ => return None,
        }
    };
    Some(mapped.to_owned())
}

fn is_valid_numeric_icmp_option(s: &str) -> bool {
    let mut parts = s.split(':');
    let Some(t_str) = parts.next() else {
        return false;
    };
    if t_str.parse::<u8>().is_err() {
        return false;
    }
    match parts.next() {
        None => true,
        Some(code_part) => {
            if parts.next().is_some() {
                return false;
            }
            if let Some((a, b)) = code_part.split_once('-') {
                matches!((a.parse::<u8>(), b.parse::<u8>()), (Ok(x), Ok(y)) if x <= y)
            } else {
                code_part.parse::<u8>().is_ok()
            }
        }
    }
}

fn build_service_clause(svc: &ServiceEntry, negate: bool) -> String {
    let proto_bang = if negate && svc.ports.is_empty() && svc.icmp_types.is_empty() {
        "!"
    } else {
        ""
    };
    let mut out = String::new();
    match svc.protocol {
        Protocol::Any => return out,
        Protocol::Tcp => out.push_str(&format!(" protocol={proto_bang}tcp")),
        Protocol::Udp => out.push_str(&format!(" protocol={proto_bang}udp")),
        Protocol::TcpUdp => out.push_str(&format!(" protocol={proto_bang}tcp")),
        Protocol::Icmp => out.push_str(&format!(" protocol={proto_bang}icmp")),
        Protocol::Icmpv6 => out.push_str(&format!(" protocol={proto_bang}icmpv6")),
    }
    if !svc.ports.is_empty() {
        let joined = svc
            .ports
            .iter()
            .map(format_port_spec)
            .collect::<Vec<_>>()
            .join(",");
        if negate {
            out.push_str(&format!(" dst-port=!{joined}"));
        } else {
            out.push_str(&format!(" dst-port=\"{joined}\""));
        }
    }
    if !svc.icmp_types.is_empty() {
        let first = escape_routeros(&svc.icmp_types[0]);
        if negate {
            out.push_str(&format!(" icmp-options=!{first}"));
        } else {
            out.push_str(&format!(" icmp-options={first}"));
        }
    }
    out
}

fn format_port_spec(spec: &PortSpec) -> String {
    match spec {
        PortSpec::Single { port } => port.to_string(),
        PortSpec::Range { start, end } => format!("{start}-{end}"),
    }
}

fn build_action_clause(action: &RuleAction, is_v6: bool) -> String {
    match action {
        RuleAction::Accept => "action=accept".to_owned(),
        RuleAction::Drop => "action=drop".to_owned(),
        RuleAction::Reject { with } => {
            let rw = match with.unwrap_or(RejectWith::IcmpAdminProhibited) {
                RejectWith::TcpReset => "tcp-reset",
                RejectWith::IcmpAdminProhibited => "icmp-admin-prohibited",
                RejectWith::IcmpHostUnreachable => {
                    if is_v6 {
                        "icmp-address-unreachable"
                    } else {
                        "icmp-host-unreachable"
                    }
                }
                RejectWith::IcmpPortUnreachable => "icmp-port-unreachable",
            };
            format!("action=reject reject-with={rw}")
        }
    }
}

fn policy_action_routeros(action: PolicyAction) -> &'static str {
    match action {
        PolicyAction::Accept => "accept",
        PolicyAction::Drop => "drop",
        PolicyAction::Reject => "reject reject-with=icmp-admin-prohibited",
    }
}

/// Converte [`RuleSchedule`] em 1 ou 2 cláusulas `time=` (split automático se cruzar meia-noite).
///
/// Valida estritamente `start_time` e `stop_time` no formato `HH:MM` ou `HH:MM:SS`
/// (`00..=23`, `00..=59`, `00..=59`) para impedir injeção de comandos RouterOS.
fn expand_schedule_clauses(sched: &RuleSchedule) -> Result<Vec<Option<String>>, String> {
    let start = parse_strict_hhmmss(&sched.start_time).ok_or_else(|| {
        format!(
            "horário inicial inválido em schedule (`startTime`): esperado HH:MM (00:00..23:59), recebido '{}'.",
            escape_routeros(&sched.start_time)
        )
    })?;
    let stop = parse_strict_hhmmss(&sched.stop_time).ok_or_else(|| {
        format!(
            "horário final inválido em schedule (`stopTime`): esperado HH:MM (00:00..23:59), recebido '{}'.",
            escape_routeros(&sched.stop_time)
        )
    })?;
    let days = if sched.weekdays.is_empty() {
        "sun,mon,tue,wed,thu,fri,sat".to_owned()
    } else {
        sched
            .weekdays
            .iter()
            .map(|d| match d {
                Weekday::Mon => "mon",
                Weekday::Tue => "tue",
                Weekday::Wed => "wed",
                Weekday::Thu => "thu",
                Weekday::Fri => "fri",
                Weekday::Sat => "sat",
                Weekday::Sun => "sun",
            })
            .collect::<Vec<_>>()
            .join(",")
    };
    if start <= stop {
        Ok(vec![Some(format!("{start}-{stop},{days}"))])
    } else {
        Ok(vec![
            Some(format!("{start}-23:59:59,{days}")),
            Some(format!("00:00:00-{stop},{days}")),
        ])
    }
}

fn parse_strict_hhmmss(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let parts: Vec<&str> = trimmed.split(':').collect();
    if parts.len() != 2 && parts.len() != 3 {
        return None;
    }
    if parts
        .iter()
        .any(|p| p.len() != 2 || !p.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    let hh: u8 = parts[0].parse().ok()?;
    let mm: u8 = parts[1].parse().ok()?;
    let ss: u8 = if parts.len() == 3 {
        parts[2].parse().ok()?
    } else {
        0
    };
    if hh > 23 || mm > 59 || ss > 59 {
        return None;
    }
    Some(format!("{hh:02}:{mm:02}:{ss:02}"))
}

fn normalize_mgmt_endpoint(raw: &str) -> Option<String> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }
    let ip_or_cidr = if t.parse::<IpNet>().is_ok() || t.parse::<IpAddr>().is_ok() {
        t.to_owned()
    } else if let Ok(sock) = t.parse::<SocketAddr>() {
        sock.ip().to_string()
    } else {
        let inner = t.strip_prefix('[').and_then(|s| s.strip_suffix(']'))?;
        if inner.parse::<IpAddr>().is_ok() {
            inner.to_owned()
        } else {
            return None;
        }
    };
    let fam = classify_cidr_or_ip(&ip_or_cidr)?;
    normalize_routeros_address_list_entry(&ip_or_cidr, fam)
        .ok()
        .map(|(s, _)| s)
}

fn classify_cidr_or_ip(raw: &str) -> Option<IpFamily> {
    let t = raw.trim();
    if let Ok(net) = t.parse::<IpNet>() {
        return Some(match net {
            IpNet::V4(_) => IpFamily::Ipv4,
            IpNet::V6(_) => IpFamily::Ipv6,
        });
    }
    if let Ok(ip) = t.parse::<IpAddr>() {
        return Some(match ip {
            IpAddr::V4(_) => IpFamily::Ipv4,
            IpAddr::V6(_) => IpFamily::Ipv6,
        });
    }
    None
}

fn match_has_mac(am: &AddressMatch, groups: &BTreeMap<&str, &AddressGroup>) -> bool {
    match &am.match_kind {
        AddressMatchKind::Any => false,
        AddressMatchKind::Inline { entries } => entries
            .iter()
            .any(|e| matches!(e, AddressEntry::Mac { .. })),
        AddressMatchKind::GroupRef { group_id } => groups.get(group_id.as_str()).is_some_and(|g| {
            g.entries
                .iter()
                .any(|e| matches!(e, AddressEntry::Mac { .. }))
        }),
    }
}

fn parse_to_ipnet(raw: &str) -> Option<IpNet> {
    let t = raw.trim();
    if let Ok(net) = t.parse::<IpNet>() {
        return Some(net.trunc());
    }
    if let Ok(ip) = t.parse::<IpAddr>() {
        return Some(IpNet::from(ip));
    }
    None
}

fn entry_overlaps_mgmt(entry: &AddressEntry, mgmt_nets: &[IpNet]) -> bool {
    match entry {
        AddressEntry::Ip { ip } => mgmt_nets.iter().any(|m| m.contains(ip)),
        AddressEntry::Cidr { cidr } => parse_to_ipnet(cidr).is_some_and(|net| {
            mgmt_nets
                .iter()
                .any(|m| net.contains(m) || m.contains(&net))
        }),
        AddressEntry::Range { start, end } => mgmt_nets.iter().any(|m| match (start, end, m) {
            (IpAddr::V4(a), IpAddr::V4(b), IpNet::V4(mv)) => {
                *a <= mv.broadcast() && mv.network() <= *b
            }
            (IpAddr::V6(a), IpAddr::V6(b), IpNet::V6(mv)) => {
                *a <= mv.broadcast() && mv.network() <= *b
            }
            _ => false,
        }),
        _ => false,
    }
}

fn rule_blocks_management(
    rule: &FirewallRule,
    mgmt_cidrs: &BTreeSet<String>,
    addr_groups: &BTreeMap<&str, &AddressGroup>,
) -> bool {
    if mgmt_cidrs.is_empty() || rule.src.negate {
        return false;
    }
    let mgmt_nets: Vec<IpNet> = mgmt_cidrs
        .iter()
        .filter_map(|raw| parse_to_ipnet(raw))
        .collect();
    if mgmt_nets.is_empty() {
        return false;
    }
    match &rule.src.match_kind {
        AddressMatchKind::Inline { entries } => entries
            .iter()
            .any(|entry| entry_overlaps_mgmt(entry, &mgmt_nets)),
        AddressMatchKind::GroupRef { group_id } => {
            addr_groups.get(group_id.as_str()).is_some_and(|group| {
                group
                    .entries
                    .iter()
                    .any(|entry| entry_overlaps_mgmt(entry, &mgmt_nets))
            })
        }
        AddressMatchKind::Any => false,
    }
}

/// Garante referência explícita ao `ZoneRole` usado em validações futuras.
#[allow(dead_code)]
pub const fn is_wan_role(role: ZoneRole) -> bool {
    matches!(role, ZoneRole::Wan)
}
