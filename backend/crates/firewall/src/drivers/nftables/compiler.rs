//! Compilador puro [`CanonicalRuleset`] → script `nftables` isolado em
//! `table inet netmonitor_fw` (compatível com Debian 11/12/13, sem `flush ruleset`).
//!
//! 100% puro e determinístico (ADR 028): recebe `ctx.now`, nunca chama
//! `Utc::now()` internamente, permitindo snapshots `insta` estáveis.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    net::IpAddr,
};

use netmonitor_core::shared::errors::AppResult;

use crate::{
    driver::{
        diff::{plan_changes, unified_diff},
        hash::{
            canonical_sha256, format_log_prefix, is_safe_iface_name, rule_short_id,
            sanitize_nft_comment, unique_slug,
        },
        ApplyPlan, ArtifactFormat, CompileContext, DiagnosticSeverity, DriverDiagnostic,
        DriverDiagnosticCode, ManagementGuardSummary, RenderedArtifact,
    },
    drivers::nftables::coexistence::evaluate_environment,
    model::{
        AddressEntry, AddressGroup, AddressMatch, AddressMatchKind, CanonicalRuleset, FirewallRule,
        FirewallZone, IpFamily, NatKind, NatRule, PolicyAction, PortSpec, Protocol, RejectWith,
        RuleAction, RuleDirection, RuleSchedule, ServiceEntry, ServiceGroup, ServiceMatch,
        ServiceMatchKind, TimeUnit, Weekday, ZoneRole,
    },
};

/// Teto conservador de elementos expandidos por set GeoIP antes de emitir aviso.
const MAX_SET_ENTRIES_WARN: usize = 50_000;
const DEFAULT_LOG_RATE_PER_MIN: u32 = 30;
const DEFAULT_CONFIRM_TIMEOUT_SECS: u32 = 60;

#[derive(Debug, Default)]
struct CompiledAddressGroup {
    v4_set: Option<String>,
    v6_set: Option<String>,
    mac_set: Option<String>,
}

#[derive(Debug, Default)]
struct CompiledServiceGroup {
    tcp_set: Option<String>,
    udp_set: Option<String>,
    extra_entries: Vec<ServiceEntry>,
}

/// Compila [`CanonicalRuleset`] para [`ApplyPlan`] com artefato `nftables`.
///
/// # Errors
///
/// Nunca falha por incompatibilidade de alvo (essas vão em `plan.blockers`);
/// retorna erro apenas em falhas internas inesperadas.
pub fn compile_nftables(desired: &CanonicalRuleset, ctx: &CompileContext) -> AppResult<ApplyPlan> {
    let mut warnings = Vec::new();
    let mut blockers = Vec::new();

    // 1. Diagnósticos de ambiente e coexistência (netns, CAP_NET_ADMIN, ufw/firewalld/Docker).
    evaluate_environment(
        &ctx.target_meta,
        ctx.coexistence_mode,
        &mut warnings,
        &mut blockers,
    );

    // 2. Pré-processa grupos de endereço (desdobramento v4/v6/MAC + expansão GeoIP).
    let mut compiled_addr_groups: BTreeMap<String, CompiledAddressGroup> = BTreeMap::new();
    let mut set_blocks = Vec::<String>::new();
    let mut used_addr_slugs = BTreeSet::<String>::new();

    for group in &desired.address_groups {
        let slug = unique_slug(&group.id, 24, &mut used_addr_slugs);
        let compiled = compile_address_group(
            group,
            &slug,
            ctx,
            &mut set_blocks,
            &mut warnings,
            &mut blockers,
        );
        compiled_addr_groups.insert(group.id.clone(), compiled);
    }

    // 3. Pré-processa grupos de serviço (`nm_svc_<slug>_{tcp,udp}`).
    let mut compiled_svc_groups: BTreeMap<String, CompiledServiceGroup> = BTreeMap::new();
    let mut used_svc_slugs = BTreeSet::<String>::new();
    for group in &desired.service_groups {
        let slug = unique_slug(&group.id, 24, &mut used_svc_slugs);
        let compiled = compile_service_group(group, &slug, &mut set_blocks, &mut blockers);
        compiled_svc_groups.insert(group.id.clone(), compiled);
    }

    // 4. Mapa de zonas sanitizado + interfaces resolvidas (slug único sem colisão).
    let mut zones_by_id: BTreeMap<String, (&FirewallZone, String, Vec<String>)> = BTreeMap::new();
    let mut used_zone_slugs = BTreeSet::<String>::new();
    for zone in &desired.zones {
        let slug = unique_slug(&zone.id, 24, &mut used_zone_slugs);
        let mut ifaces: Vec<String> = zone
            .interfaces
            .iter()
            .filter(|i| is_safe_iface_name(i))
            .cloned()
            .collect();
        if ifaces.is_empty() && !zone.logical_networks.is_empty() {
            warnings.push(DriverDiagnostic {
                code: DriverDiagnosticCode::OpenwrtZoneInterfaceUnresolved,
                severity: DiagnosticSeverity::Warning,
                item_id: Some(zone.id.clone()),
                field: Some("logicalNetworks".into()),
                message: format!(
                    "Zona '{}' define apenas redes lógicas UCI sem interfaces de kernel no Debian.",
                    zone.name
                ),
                fallback_behavior: Some("Usando sub-redes da zona quando disponíveis.".into()),
            });
        }
        ifaces.sort();
        ifaces.dedup();
        zones_by_id.insert(zone.id.clone(), (zone, slug, ifaces));
    }

    // 5. Ordena regras ativas de forma determinística: (priority ASC, id ASC).
    let mut active_rules: Vec<&FirewallRule> = Vec::new();
    for rule in &desired.rules {
        if !rule.enabled {
            continue;
        }
        if let Some(exp) = rule.expires_at {
            if exp <= ctx.now {
                warnings.push(DriverDiagnostic {
                    code: DriverDiagnosticCode::RuleExpiredOmitted,
                    severity: DiagnosticSeverity::Info,
                    item_id: Some(rule.id.to_string()),
                    field: Some("expiresAt".into()),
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
        validate_rule_constraints(
            rule,
            &compiled_addr_groups,
            ctx,
            &mut warnings,
            &mut blockers,
        );
        active_rules.push(rule);
    }
    active_rules.sort_by(|a, b| a.priority.cmp(&b.priority).then_with(|| a.id.cmp(&b.id)));

    // 6. Compila regras por destino (subchain de zona ou base chain) + subchains auxiliares de log.
    let mut log_chains = Vec::<String>::new();
    let mut used_log_chains = BTreeSet::<String>::new();
    let mut zone_in_rules: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut zone_fwd_rules: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut zone_out_rules: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut global_in_rules = Vec::<String>::new();
    let mut global_fwd_rules = Vec::<String>::new();
    let mut global_out_rules = Vec::<String>::new();

    for rule in &active_rules {
        // Rejeita zonas inexistentes em vez de fazer fail-open para chains globais.
        if let Some(src_z) = rule.src_zone.as_deref() {
            if !zones_by_id.contains_key(src_z) {
                blockers.push(DriverDiagnostic {
                    code: DriverDiagnosticCode::ManagementGuardViolation,
                    severity: DiagnosticSeverity::Blocker,
                    item_id: Some(rule.id.to_string()),
                    field: Some("srcZone".into()),
                    message: format!(
                        "Regra '{}' referencia a zona de origem '{src_z}', que não existe (evitando regra aberta global).",
                        rule.name
                    ),
                    fallback_behavior: None,
                });
                continue;
            }
        }
        if let Some(dst_z) = rule.dest_zone.as_deref() {
            if !zones_by_id.contains_key(dst_z) {
                blockers.push(DriverDiagnostic {
                    code: DriverDiagnosticCode::ManagementGuardViolation,
                    severity: DiagnosticSeverity::Blocker,
                    item_id: Some(rule.id.to_string()),
                    field: Some("destZone".into()),
                    message: format!(
                        "Regra '{}' referencia a zona de destino '{dst_z}', que não existe (evitando regra aberta global).",
                        rule.name
                    ),
                    fallback_behavior: None,
                });
                continue;
            }
        }

        let statements = compile_rule_statements(
            rule,
            desired.defaults.ipv6_enabled,
            &zones_by_id,
            &compiled_addr_groups,
            &compiled_svc_groups,
            ctx,
            &mut log_chains,
            &mut used_log_chains,
            &mut warnings,
            &mut blockers,
        );
        match rule.direction {
            RuleDirection::Input => {
                if let Some(src_z) = rule.src_zone.as_deref() {
                    zone_in_rules
                        .entry(src_z.to_string())
                        .or_default()
                        .extend(statements);
                    continue;
                }
                global_in_rules.extend(statements);
            }
            RuleDirection::Forward => {
                if let Some(src_z) = rule.src_zone.as_deref() {
                    zone_fwd_rules
                        .entry(src_z.to_string())
                        .or_default()
                        .extend(statements);
                    continue;
                }
                global_fwd_rules.extend(statements);
            }
            RuleDirection::Output => {
                if let Some(dst_z) = rule.dest_zone.as_deref() {
                    zone_out_rules
                        .entry(dst_z.to_string())
                        .or_default()
                        .extend(statements);
                    continue;
                }
                global_out_rules.extend(statements);
            }
        }
    }

    // 7. Monta o script `nftables` completo.
    let mut nft = String::with_capacity(4096);
    writeln!(
        nft,
        "# Gerado pelo NetMonitor FirewallDriver (DebianNftables)"
    )
    .ok();
    writeln!(
        nft,
        "# Schema: {} | Coexistencia: {:?}",
        desired.schema_version, ctx.coexistence_mode
    )
    .ok();
    writeln!(nft, "table inet netmonitor_fw {{}}").ok();
    writeln!(nft, "flush table inet netmonitor_fw").ok();
    writeln!(nft).ok();
    writeln!(nft, "table inet netmonitor_fw {{").ok();

    // 7.1 Sets dinâmicos de quick-block (ingress e egress, IPv4 e IPv6).
    for (set_name, set_type) in [
        ("nm_quick_block_in_v4", "ipv4_addr"),
        ("nm_quick_block_in_v6", "ipv6_addr"),
        ("nm_quick_block_out_v4", "ipv4_addr"),
        ("nm_quick_block_out_v6", "ipv6_addr"),
    ] {
        writeln!(nft, "    set {set_name} {{").ok();
        writeln!(nft, "        type {set_type}").ok();
        writeln!(nft, "        flags interval, timeout").ok();
        writeln!(nft, "    }}").ok();
    }

    // 7.2 Sets estáticos de grupos de endereço e serviço.
    for block in &set_blocks {
        nft.push_str(block);
    }

    // 7.3 Chains de guarda anti-lockout (sempre presentes quando `management_guard.enabled`).
    let guard_summary = emit_management_guard(desired, ctx, &mut nft, &mut warnings);

    // 7.4 Subchains auxiliares de log com rate-limit (garante que `limit` nunca pule `drop`).
    for chain_block in &log_chains {
        nft.push_str(chain_block);
    }

    // 7.5 Subchains por zona (`zone_<slug>_{in,fwd,out}`).
    for (zone_id, (zone, slug, _ifaces)) in &zones_by_id {
        // Input da zona
        writeln!(nft, "    chain zone_{slug}_in {{").ok();
        if let Some(lines) = zone_in_rules.get(zone_id) {
            for line in lines {
                writeln!(nft, "        {line}").ok();
            }
        }
        writeln!(
            nft,
            "        {} comment \"nm:zone:{slug}:input_policy\"",
            policy_verdict_statement(zone.input)
        )
        .ok();
        writeln!(nft, "    }}").ok();

        // Forward da zona (regras explícitas -> zoneForwardings -> política da zona)
        writeln!(nft, "    chain zone_{slug}_fwd {{").ok();
        if let Some(lines) = zone_fwd_rules.get(zone_id) {
            for line in lines {
                writeln!(nft, "        {line}").ok();
            }
        }
        for fwd in &desired.zone_forwardings {
            if !fwd.enabled || fwd.src_zone != *zone_id {
                continue;
            }
            if !desired.defaults.ipv6_enabled && fwd.family == IpFamily::Ipv6 {
                continue;
            }
            if let Some((_, dest_slug, dest_ifaces)) = zones_by_id.get(&fwd.dest_zone) {
                if !dest_ifaces.is_empty() {
                    let family_prefix = family_meta_prefix(fwd.family);
                    for oif in expand_ifname_clauses("oifname", dest_ifaces) {
                        writeln!(
                            nft,
                            "        {family_prefix}{oif} counter accept comment \"nm:fwd:{slug}_to_{dest_slug}\""
                        )
                        .ok();
                    }
                }
            }
        }
        writeln!(
            nft,
            "        {} comment \"nm:zone:{slug}:forward_policy\"",
            policy_verdict_statement(zone.forward)
        )
        .ok();
        writeln!(nft, "    }}").ok();

        // Output da zona (somente se houver regras de saída dedicadas ou política != accept)
        if zone_out_rules.contains_key(zone_id) || zone.output != PolicyAction::Accept {
            writeln!(nft, "    chain zone_{slug}_out {{").ok();
            if let Some(lines) = zone_out_rules.get(zone_id) {
                for line in lines {
                    writeln!(nft, "        {line}").ok();
                }
            }
            writeln!(
                nft,
                "        {} comment \"nm:zone:{slug}:output_policy\"",
                policy_verdict_statement(zone.output)
            )
            .ok();
            writeln!(nft, "    }}").ok();
        }
    }

    // 7.6 Base chain `input`.
    let input_policy = base_chain_policy(desired.defaults.input);
    writeln!(nft, "    chain input {{").ok();
    writeln!(
        nft,
        "        type filter hook input priority filter; policy {input_policy};"
    )
    .ok();
    if desired.management_guard.enabled {
        writeln!(nft, "        jump management_guard_in").ok();
    } else if desired.defaults.allow_loopback {
        writeln!(
            nft,
            "        iifname \"lo\" accept comment \"nm:default:loopback\""
        )
        .ok();
    }
    if !desired.management_guard.enabled && desired.defaults.allow_established_related {
        writeln!(
            nft,
            "        ct state established,related accept comment \"nm:default:established\""
        )
        .ok();
    }
    // Quick-block ingress (sempre DEPOIS de management_guard_in!)
    writeln!(
        nft,
        "        ip saddr @nm_quick_block_in_v4 limit rate {DEFAULT_LOG_RATE_PER_MIN}/minute burst 10 packets log prefix \"NM_FW:qblock00:drop \""
    )
    .ok();
    writeln!(
        nft,
        "        ip saddr @nm_quick_block_in_v4 counter drop comment \"nm:quick_block:in_v4\""
    )
    .ok();
    if desired.defaults.ipv6_enabled {
        writeln!(
            nft,
            "        ip6 saddr @nm_quick_block_in_v6 limit rate {DEFAULT_LOG_RATE_PER_MIN}/minute burst 10 packets log prefix \"NM_FW:qblock00:drop \""
        )
        .ok();
        writeln!(
            nft,
            "        ip6 saddr @nm_quick_block_in_v6 counter drop comment \"nm:quick_block:in_v6\""
        )
        .ok();
    }
    if desired.defaults.drop_invalid {
        writeln!(
            nft,
            "        ct state invalid counter drop comment \"nm:default:drop_invalid\""
        )
        .ok();
    }
    if desired.defaults.syn_flood_protection {
        writeln!(
            nft,
            "        tcp flags & (fin|syn|rst|ack) == syn limit rate over 25/second burst 50 packets counter drop comment \"nm:default:syn_flood\""
        )
        .ok();
    }
    for line in &global_in_rules {
        writeln!(nft, "        {line}").ok();
    }
    for (_, slug, ifaces) in zones_by_id.values() {
        for iif in expand_ifname_clauses("iifname", ifaces) {
            writeln!(nft, "        {iif} jump zone_{slug}_in").ok();
        }
    }
    if desired.defaults.input == PolicyAction::Reject {
        writeln!(
            nft,
            "        counter reject with icmpx type admin-prohibited comment \"nm:default:input_policy\""
        )
        .ok();
    } else if desired.defaults.input == PolicyAction::Drop {
        writeln!(
            nft,
            "        counter drop comment \"nm:default:input_policy\""
        )
        .ok();
    }
    writeln!(nft, "    }}").ok();

    // 7.7 Base chain `forward` (priority filter - 5 quando Docker detectado).
    let fwd_prio = if ctx.target_meta.docker_detected {
        "filter - 5"
    } else {
        "filter"
    };
    let fwd_policy = base_chain_policy(desired.defaults.forward);
    writeln!(nft, "    chain forward {{").ok();
    writeln!(
        nft,
        "        type filter hook forward priority {fwd_prio}; policy {fwd_policy};"
    )
    .ok();
    if desired.defaults.allow_established_related {
        writeln!(
            nft,
            "        ct state established,related accept comment \"nm:default:fwd_established\""
        )
        .ok();
    }
    // Quick-block ingress e egress no forward
    writeln!(
        nft,
        "        ip saddr @nm_quick_block_in_v4 counter drop comment \"nm:quick_block:fwd_in_v4\""
    )
    .ok();
    writeln!(
        nft,
        "        ip daddr @nm_quick_block_out_v4 limit rate {DEFAULT_LOG_RATE_PER_MIN}/minute burst 10 packets log prefix \"NM_FW:qblock00:drop \""
    )
    .ok();
    writeln!(
        nft,
        "        ip daddr @nm_quick_block_out_v4 counter drop comment \"nm:quick_block:fwd_out_v4\""
    )
    .ok();
    if desired.defaults.ipv6_enabled {
        writeln!(
            nft,
            "        ip6 saddr @nm_quick_block_in_v6 counter drop comment \"nm:quick_block:fwd_in_v6\""
        )
        .ok();
        writeln!(
            nft,
            "        ip6 daddr @nm_quick_block_out_v6 counter drop comment \"nm:quick_block:fwd_out_v6\""
        )
        .ok();
    }
    if desired.defaults.drop_invalid {
        writeln!(
            nft,
            "        ct state invalid counter drop comment \"nm:default:fwd_drop_invalid\""
        )
        .ok();
    }
    // MSS clamping por zona
    for (zone, slug, ifaces) in zones_by_id.values() {
        if zone.mss_clamping {
            for oif in expand_ifname_clauses("oifname", ifaces) {
                writeln!(
                    nft,
                    "        {oif} tcp flags syn tcp option maxseg size set rt mtu comment \"nm:zone:{slug}:mss\""
                )
                .ok();
            }
        }
    }
    // Permite tráfego DNAT criado por PortForward (respeitando `allowed_src`).
    for nat in &desired.nat_rules {
        if !nat.enabled {
            continue;
        }
        if let NatKind::PortForward {
            proto,
            internal_ip,
            internal_port,
            external_port,
            allowed_src,
            ..
        } = &nat.nat
        {
            if !desired.defaults.ipv6_enabled && matches!(internal_ip, IpAddr::V6(_)) {
                continue;
            }
            let target_port = internal_port.as_ref().unwrap_or(external_port);
            let (ip_kw, ip_fam) = match internal_ip {
                IpAddr::V4(_) => ("ip", IpFamily::Ipv4),
                IpAddr::V6(_) => ("ip6", IpFamily::Ipv6),
            };
            let proto_exprs = expand_port_forward_proto_exprs(*proto, target_port);
            for proto_expr in &proto_exprs {
                for src_clause in
                    expand_nat_src_match(allowed_src, Some(ip_fam), &compiled_addr_groups)
                {
                    let src_prefix = src_clause.map(|s| format!("{s} ")).unwrap_or_default();
                    writeln!(
                        nft,
                        "        ct status dnat {src_prefix}{ip_kw} daddr {internal_ip} {proto_expr} counter accept comment \"nm:nat_fwd:{}\"",
                        nat.id
                    )
                    .ok();
                }
            }
        }
    }
    for line in &global_fwd_rules {
        writeln!(nft, "        {line}").ok();
    }
    // Coexistência com Docker: precisa rodar ANTES dos `jump zone_<slug>_fwd` para que
    // tráfego WAN/LAN → container publicado não caia no `drop` terminal da zona de origem
    // (a menos que o usuário configure explicitamente uma zona `ZoneRole::Container`).
    // Wildcards (`br-*`) são emitidos em regras individuais pois nftables rejeita `*` em set anônimo.
    let has_container_zone = desired.zones.iter().any(|z| z.role == ZoneRole::Container);
    if ctx.target_meta.docker_detected && !has_container_zone {
        let docker_ifaces = vec!["docker0".to_string(), "br-*".to_string()];
        for iif in expand_ifname_clauses("iifname", &docker_ifaces) {
            writeln!(nft, "        {iif} accept comment \"nm:coexist:docker_in\"").ok();
        }
        for oif in expand_ifname_clauses("oifname", &docker_ifaces) {
            writeln!(
                nft,
                "        {oif} accept comment \"nm:coexist:docker_out\""
            )
            .ok();
        }
    }
    for (_, slug, ifaces) in zones_by_id.values() {
        for iif in expand_ifname_clauses("iifname", ifaces) {
            writeln!(nft, "        {iif} jump zone_{slug}_fwd").ok();
        }
    }
    if desired.defaults.forward == PolicyAction::Reject {
        writeln!(
            nft,
            "        counter reject with icmpx type admin-prohibited comment \"nm:default:forward_policy\""
        )
        .ok();
    } else if desired.defaults.forward == PolicyAction::Drop {
        writeln!(
            nft,
            "        counter drop comment \"nm:default:forward_policy\""
        )
        .ok();
    }
    writeln!(nft, "    }}").ok();

    // 7.8 Base chain `output`.
    let out_policy = base_chain_policy(desired.defaults.output);
    writeln!(nft, "    chain output {{").ok();
    writeln!(
        nft,
        "        type filter hook output priority filter; policy {out_policy};"
    )
    .ok();
    if desired.management_guard.enabled {
        writeln!(nft, "        jump management_guard_out").ok();
    } else if desired.defaults.allow_loopback {
        writeln!(
            nft,
            "        oifname \"lo\" accept comment \"nm:default:loopback_out\""
        )
        .ok();
    }
    // Quick-block egress (sempre DEPOIS de management_guard_out!)
    writeln!(
        nft,
        "        ip daddr @nm_quick_block_out_v4 limit rate {DEFAULT_LOG_RATE_PER_MIN}/minute burst 10 packets log prefix \"NM_FW:qblock00:drop \""
    )
    .ok();
    writeln!(
        nft,
        "        ip daddr @nm_quick_block_out_v4 counter drop comment \"nm:quick_block:out_v4\""
    )
    .ok();
    if desired.defaults.ipv6_enabled {
        writeln!(
            nft,
            "        ip6 daddr @nm_quick_block_out_v6 limit rate {DEFAULT_LOG_RATE_PER_MIN}/minute burst 10 packets log prefix \"NM_FW:qblock00:drop \""
        )
        .ok();
        writeln!(
            nft,
            "        ip6 daddr @nm_quick_block_out_v6 counter drop comment \"nm:quick_block:out_v6\""
        )
        .ok();
    }
    for line in &global_out_rules {
        writeln!(nft, "        {line}").ok();
    }
    for (zone_id, (zone, slug, ifaces)) in &zones_by_id {
        if zone_out_rules.contains_key(zone_id) || zone.output != PolicyAction::Accept {
            for oif in expand_ifname_clauses("oifname", ifaces) {
                writeln!(nft, "        {oif} jump zone_{slug}_out").ok();
            }
        }
    }
    if desired.defaults.output == PolicyAction::Reject {
        writeln!(
            nft,
            "        counter reject with icmpx type admin-prohibited comment \"nm:default:output_policy\""
        )
        .ok();
    }
    writeln!(nft, "    }}").ok();

    // 7.9 Chains NAT (`prerouting` e `postrouting`), emitidas quando há NAT/masquerade.
    let mut prerouting_lines = Vec::<String>::new();
    let mut postrouting_lines = Vec::<String>::new();

    for (zone, slug, ifaces) in zones_by_id.values() {
        if zone.masquerade {
            for oif in expand_ifname_clauses("oifname", ifaces) {
                postrouting_lines.push(format!(
                    "{oif} masquerade comment \"nm:zone:{slug}:masquerade\""
                ));
            }
        }
    }

    let mut active_nats: Vec<&NatRule> = desired.nat_rules.iter().filter(|n| n.enabled).collect();
    active_nats.sort_by(|a, b| a.priority.cmp(&b.priority).then_with(|| a.id.cmp(&b.id)));
    for nat in active_nats {
        compile_nat_rule(
            nat,
            desired.defaults.ipv6_enabled,
            &zones_by_id,
            &compiled_addr_groups,
            &mut prerouting_lines,
            &mut postrouting_lines,
            &mut warnings,
            &mut blockers,
        );
    }

    if !prerouting_lines.is_empty() {
        writeln!(nft, "    chain prerouting {{").ok();
        writeln!(
            nft,
            "        type nat hook prerouting priority dstnat; policy accept;"
        )
        .ok();
        for line in &prerouting_lines {
            writeln!(nft, "        {line}").ok();
        }
        writeln!(nft, "    }}").ok();
    }
    if !postrouting_lines.is_empty() {
        writeln!(nft, "    chain postrouting {{").ok();
        writeln!(
            nft,
            "        type nat hook postrouting priority srcnat; policy accept;"
        )
        .ok();
        for line in &postrouting_lines {
            writeln!(nft, "        {line}").ok();
        }
        writeln!(nft, "    }}").ok();
    }

    writeln!(nft, "}}").ok();

    // 8. Monta ApplyPlan completo com diff semântico e diff unificado.
    let base_state_hash = ctx
        .observed
        .as_ref()
        .map(|o| o.state_hash.clone())
        .unwrap_or_default();
    let desired_hash = canonical_sha256(desired);
    let changes = plan_changes(ctx.observed.as_ref().map(|o| &o.canonical), desired);
    let udiff = ctx
        .previous_rendered
        .as_deref()
        .and_then(|prev| unified_diff(prev, &nft, "netmonitor.nft"));

    let rendered_artifacts = vec![RenderedArtifact {
        format: ArtifactFormat::Nftables,
        filename: "netmonitor.nft".into(),
        content: nft,
        unified_diff: udiff,
    }];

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

fn compile_address_group(
    group: &AddressGroup,
    slug: &str,
    ctx: &CompileContext,
    set_blocks: &mut Vec<String>,
    warnings: &mut Vec<DriverDiagnostic>,
    blockers: &mut Vec<DriverDiagnostic>,
) -> CompiledAddressGroup {
    let mut v4_elems = BTreeSet::<String>::new();
    let mut v6_elems = BTreeSet::<String>::new();
    let mut mac_elems = BTreeSet::<String>::new();

    for entry in &group.entries {
        match entry {
            AddressEntry::Ip { ip } => match ip {
                IpAddr::V4(v4) => {
                    v4_elems.insert(v4.to_string());
                }
                IpAddr::V6(v6) => {
                    v6_elems.insert(v6.to_string());
                }
            },
            AddressEntry::Cidr { cidr } => {
                if let Ok(net) = cidr.parse::<ipnet::IpNet>() {
                    match net {
                        ipnet::IpNet::V4(n) => {
                            v4_elems.insert(n.to_string());
                        }
                        ipnet::IpNet::V6(n) => {
                            v6_elems.insert(n.to_string());
                        }
                    }
                } else {
                    blockers.push(DriverDiagnostic {
                        code: DriverDiagnosticCode::ManagementGuardViolation,
                        severity: DiagnosticSeverity::Blocker,
                        item_id: Some(group.id.clone()),
                        field: Some("entries".into()),
                        message: format!(
                            "CIDR inválido '{cidr}' no grupo de endereços '{}'.",
                            group.name
                        ),
                        fallback_behavior: None,
                    });
                }
            }
            AddressEntry::Range { start, end } => match (start, end) {
                (IpAddr::V4(a), IpAddr::V4(b)) => {
                    v4_elems.insert(format!("{a}-{b}"));
                }
                (IpAddr::V6(a), IpAddr::V6(b)) => {
                    v6_elems.insert(format!("{a}-{b}"));
                }
                _ => {
                    blockers.push(DriverDiagnostic {
                        code: DriverDiagnosticCode::ManagementGuardViolation,
                        severity: DiagnosticSeverity::Blocker,
                        item_id: Some(group.id.clone()),
                        field: Some("entries".into()),
                        message: format!(
                            "Faixa de IPs com famílias mistas ({start} - {end}) no grupo '{}'.",
                            group.name
                        ),
                        fallback_behavior: None,
                    });
                }
            },
            AddressEntry::Mac { mac } => {
                if is_valid_mac(mac) {
                    mac_elems.insert(mac.trim().to_ascii_lowercase());
                } else {
                    blockers.push(DriverDiagnostic {
                        code: DriverDiagnosticCode::UnsupportedMacInOutput,
                        severity: DiagnosticSeverity::Blocker,
                        item_id: Some(group.id.clone()),
                        field: Some("entries".into()),
                        message: format!(
                            "Endereço MAC inválido '{}' no grupo '{}'. Esperado formato xx:xx:xx:xx:xx:xx.",
                            sanitize_nft_comment(mac),
                            group.name
                        ),
                        fallback_behavior: None,
                    });
                }
            }
            AddressEntry::Country { code } => {
                let iso = code.trim().to_ascii_uppercase();
                match ctx.resolved_geoip.get(&iso) {
                    Some(prefixes) if !prefixes.ipv4.is_empty() || !prefixes.ipv6.is_empty() => {
                        for p in &prefixes.ipv4 {
                            v4_elems.insert(p.clone());
                        }
                        for p in &prefixes.ipv6 {
                            v6_elems.insert(p.clone());
                        }
                    }
                    _ => {
                        blockers.push(DriverDiagnostic {
                            code: DriverDiagnosticCode::UnsupportedGeoipDatabase,
                            severity: DiagnosticSeverity::Blocker,
                            item_id: Some(group.id.clone()),
                            field: Some("entries".into()),
                            message: format!(
                                "Grupo '{}' referencia o país '{iso}', mas a base GeoIP não possui prefixos carregados na central.",
                                group.name
                            ),
                            fallback_behavior: Some("Sincronize a base DB-IP Lite ou substitua por CIDRs manuais.".into()),
                        });
                    }
                }
            }
            AddressEntry::Fqdn { hostname } => {
                warnings.push(DriverDiagnostic {
                    code: DriverDiagnosticCode::UnsupportedFqdnStaticOnly,
                    severity: DiagnosticSeverity::Warning,
                    item_id: Some(group.id.clone()),
                    field: Some("entries".into()),
                    message: format!(
                        "FQDN '{hostname}' no grupo '{}' não é resolvido dinamicamente pelo kernel nftables.",
                        group.name
                    ),
                    fallback_behavior: Some("Use IPs/CIDRs ou resolva antes de aplicar.".into()),
                });
            }
        }
    }

    if !v4_elems.is_empty() && !v6_elems.is_empty() {
        warnings.push(DriverDiagnostic {
            code: DriverDiagnosticCode::IpsetMixedFamilySplit,
            severity: DiagnosticSeverity::Info,
            item_id: Some(group.id.clone()),
            field: None,
            message: format!(
                "Grupo misto '{}' dividido automaticamente em sets IPv4 (nm_grp_{slug}_v4) e IPv6 (nm_grp_{slug}_v6).",
                group.name
            ),
            fallback_behavior: None,
        });
    }

    let total_entries = v4_elems.len() + v6_elems.len();
    if total_entries > MAX_SET_ENTRIES_WARN {
        warnings.push(DriverDiagnostic {
            code: DriverDiagnosticCode::IpsetEntryLimitExceeded,
            severity: DiagnosticSeverity::Warning,
            item_id: Some(group.id.clone()),
            field: None,
            message: format!(
                "Grupo '{}' expandiu para {total_entries} prefixos (acima do limiar recomendado de {MAX_SET_ENTRIES_WARN}).",
                group.name
            ),
            fallback_behavior: None,
        });
    }

    let mut out = CompiledAddressGroup::default();

    if !v4_elems.is_empty() {
        let name = format!("nm_grp_{slug}_v4");
        set_blocks.push(render_static_set(&name, "ipv4_addr", true, &v4_elems));
        out.v4_set = Some(name);
    }
    if !v6_elems.is_empty() {
        let name = format!("nm_grp_{slug}_v6");
        set_blocks.push(render_static_set(&name, "ipv6_addr", true, &v6_elems));
        out.v6_set = Some(name);
    }
    if !mac_elems.is_empty() {
        let name = format!("nm_grp_{slug}_mac");
        set_blocks.push(render_static_set(&name, "ether_addr", false, &mac_elems));
        out.mac_set = Some(name);
    }

    out
}

fn render_static_set(
    name: &str,
    set_type: &str,
    interval: bool,
    elems: &BTreeSet<String>,
) -> String {
    let mut s = String::new();
    writeln!(s, "    set {name} {{").ok();
    writeln!(s, "        type {set_type}").ok();
    if interval {
        writeln!(s, "        flags interval").ok();
        writeln!(s, "        auto-merge").ok();
    }
    let joined = elems.iter().cloned().collect::<Vec<_>>().join(", ");
    writeln!(s, "        elements = {{ {joined} }}").ok();
    writeln!(s, "    }}").ok();
    s
}

fn compile_service_group(
    group: &ServiceGroup,
    slug: &str,
    set_blocks: &mut Vec<String>,
    blockers: &mut Vec<DriverDiagnostic>,
) -> CompiledServiceGroup {
    let mut tcp_ports = BTreeSet::<String>::new();
    let mut udp_ports = BTreeSet::<String>::new();
    let mut extra_entries = Vec::new();

    for entry in &group.entries {
        if let Some(bad_icmp) = entry.icmp_types.iter().find(|t| !is_valid_icmp_type(t)) {
            blockers.push(DriverDiagnostic {
                code: DriverDiagnosticCode::ManagementGuardViolation,
                severity: DiagnosticSeverity::Blocker,
                item_id: Some(group.id.clone()),
                field: Some("entries.icmpTypes".into()),
                message: format!(
                    "Tipo ICMP inválido '{}' no grupo de serviços '{}'.",
                    sanitize_nft_comment(bad_icmp),
                    group.name
                ),
                fallback_behavior: None,
            });
            continue;
        }
        match entry.protocol {
            Protocol::Tcp if !entry.ports.is_empty() => {
                for p in &entry.ports {
                    tcp_ports.insert(format_port_spec(p));
                }
            }
            Protocol::Udp if !entry.ports.is_empty() => {
                for p in &entry.ports {
                    udp_ports.insert(format_port_spec(p));
                }
            }
            Protocol::TcpUdp if !entry.ports.is_empty() => {
                for p in &entry.ports {
                    let fp = format_port_spec(p);
                    tcp_ports.insert(fp.clone());
                    udp_ports.insert(fp);
                }
            }
            _ => extra_entries.push(entry.clone()),
        }
    }

    let mut out = CompiledServiceGroup {
        extra_entries,
        ..Default::default()
    };
    if !tcp_ports.is_empty() {
        let name = format!("nm_svc_{slug}_tcp");
        set_blocks.push(render_static_set(&name, "inet_service", true, &tcp_ports));
        out.tcp_set = Some(name);
    }
    if !udp_ports.is_empty() {
        let name = format!("nm_svc_{slug}_udp");
        set_blocks.push(render_static_set(&name, "inet_service", true, &udp_ports));
        out.udp_set = Some(name);
    }
    out
}

fn emit_management_guard(
    desired: &CanonicalRuleset,
    ctx: &CompileContext,
    nft: &mut String,
    warnings: &mut Vec<DriverDiagnostic>,
) -> ManagementGuardSummary {
    let guard = &desired.management_guard;
    let mut ssh_ports = guard.preserve_ssh_ports.clone();
    if ssh_ports.is_empty() {
        ssh_ports.push(22);
    }
    ssh_ports.sort_unstable();
    ssh_ports.dedup();

    let mut cidrs = guard.preserve_management_cidrs.clone();
    cidrs.sort();
    cidrs.dedup();

    if !guard.enabled {
        warnings.push(DriverDiagnostic {
            code: DriverDiagnosticCode::ManagementGuardViolation,
            severity: DiagnosticSeverity::Warning,
            item_id: None,
            field: Some("managementGuard.enabled".into()),
            message: "ManagementGuard anti-lockout está DESABILITADO neste rascunho. Risco alto de perda de acesso SSH/agente.".into(),
            fallback_behavior: None,
        });
        return ManagementGuardSummary {
            enabled: false,
            ssh_ports,
            management_cidrs: cidrs,
            agent_egress_preserved: false,
            established_preserved: false,
        };
    }

    writeln!(nft, "    chain management_guard_in {{").ok();
    if desired.defaults.allow_loopback {
        writeln!(
            nft,
            "        iifname \"lo\" accept comment \"nm:guard:loopback\""
        )
        .ok();
    }
    if guard.preserve_established {
        writeln!(
            nft,
            "        ct state established,related accept comment \"nm:guard:established\""
        )
        .ok();
    }
    let mut wg_ifaces: Vec<String> = ctx
        .target_meta
        .wireguard_interfaces
        .iter()
        .filter(|i| is_safe_iface_name(i))
        .cloned()
        .collect();
    wg_ifaces.sort();
    wg_ifaces.dedup();
    for iif in expand_ifname_clauses("iifname", &wg_ifaces) {
        writeln!(nft, "        {iif} accept comment \"nm:guard:vpn_iface\"").ok();
    }

    let ssh_expr = if ssh_ports.len() == 1 {
        format!("tcp dport {}", ssh_ports[0])
    } else {
        let joined = ssh_ports
            .iter()
            .map(u16::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        format!("tcp dport {{ {joined} }}")
    };

    if cidrs.is_empty() {
        writeln!(
            nft,
            "        {ssh_expr} counter accept comment \"nm:guard:ssh\""
        )
        .ok();
    } else {
        let (v4, v6) = split_cidrs_by_family(&cidrs);
        if !v4.is_empty() {
            writeln!(
                nft,
                "        ip saddr {{ {} }} {ssh_expr} counter accept comment \"nm:guard:ssh_v4\"",
                v4.join(", ")
            )
            .ok();
        }
        if !v6.is_empty() && desired.defaults.ipv6_enabled {
            writeln!(
                nft,
                "        ip6 saddr {{ {} }} {ssh_expr} counter accept comment \"nm:guard:ssh_v6\"",
                v6.join(", ")
            )
            .ok();
        }
    }
    writeln!(nft, "    }}").ok();

    writeln!(nft, "    chain management_guard_out {{").ok();
    if desired.defaults.allow_loopback {
        writeln!(
            nft,
            "        oifname \"lo\" accept comment \"nm:guard:loopback_out\""
        )
        .ok();
    }
    if guard.preserve_established {
        writeln!(
            nft,
            "        ct state established,related accept comment \"nm:guard:established_out\""
        )
        .ok();
    }
    if guard.preserve_agent_egress {
        for ep in &ctx.target_meta.management_endpoints {
            if let Some(stmt) = format_endpoint_egress(ep) {
                writeln!(
                    nft,
                    "        {stmt} accept comment \"nm:guard:agent_egress\""
                )
                .ok();
            }
        }
        if !cidrs.is_empty() {
            let (v4, v6) = split_cidrs_by_family(&cidrs);
            if !v4.is_empty() {
                writeln!(
                    nft,
                    "        ip daddr {{ {} }} accept comment \"nm:guard:mgmt_out_v4\"",
                    v4.join(", ")
                )
                .ok();
            }
            if !v6.is_empty() && desired.defaults.ipv6_enabled {
                writeln!(
                    nft,
                    "        ip6 daddr {{ {} }} accept comment \"nm:guard:mgmt_out_v6\"",
                    v6.join(", ")
                )
                .ok();
            }
        }
        for oif in expand_ifname_clauses("oifname", &wg_ifaces) {
            writeln!(nft, "        {oif} accept comment \"nm:guard:vpn_out\"").ok();
        }
    }
    writeln!(nft, "    }}").ok();

    warnings.push(DriverDiagnostic {
        code: DriverDiagnosticCode::ManagementGuardInjected,
        severity: DiagnosticSeverity::Info,
        item_id: None,
        field: None,
        message: format!(
            "Guarda anti-lockout injetada no topo (SSH: {:?}, estabelecidas e saída do agente preservadas).",
            ssh_ports
        ),
        fallback_behavior: None,
    });

    ManagementGuardSummary {
        enabled: true,
        ssh_ports,
        management_cidrs: cidrs,
        agent_egress_preserved: guard.preserve_agent_egress,
        established_preserved: guard.preserve_established,
    }
}

fn validate_rule_constraints(
    rule: &FirewallRule,
    groups: &BTreeMap<String, CompiledAddressGroup>,
    _ctx: &CompileContext,
    warnings: &mut Vec<DriverDiagnostic>,
    blockers: &mut Vec<DriverDiagnostic>,
) {
    if rule.direction == RuleDirection::Output && address_match_has_mac(&rule.src, groups) {
        blockers.push(DriverDiagnostic {
            code: DriverDiagnosticCode::UnsupportedMacInOutput,
            severity: DiagnosticSeverity::Blocker,
            item_id: Some(rule.id.to_string()),
            field: Some("src".into()),
            message: format!(
                "Regra '{}' usa filtro de endereço MAC na direção 'output', não suportado pelo netfilter.",
                rule.name
            ),
            fallback_behavior: None,
        });
    }
    if let Some(sched) = &rule.schedule {
        if sched.utc {
            warnings.push(DriverDiagnostic {
                code: DriverDiagnosticCode::UnsupportedScheduleTimezone,
                severity: DiagnosticSeverity::Warning,
                item_id: Some(rule.id.to_string()),
                field: Some("schedule.utc".into()),
                message: format!(
                    "Regra '{}': meta hour no nftables segue o relógio configurado no kernel do servidor.",
                    rule.name
                ),
                fallback_behavior: Some("Aplicado usando o relógio local/UTC do kernel.".into()),
            });
        }
    }
}

fn address_match_has_mac(
    m: &AddressMatch,
    groups: &BTreeMap<String, CompiledAddressGroup>,
) -> bool {
    match &m.match_kind {
        AddressMatchKind::Any => false,
        AddressMatchKind::Inline { entries } => entries
            .iter()
            .any(|e| matches!(e, AddressEntry::Mac { .. })),
        AddressMatchKind::GroupRef { group_id } => {
            groups.get(group_id).is_some_and(|g| g.mac_set.is_some())
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn compile_rule_statements(
    rule: &FirewallRule,
    ipv6_enabled: bool,
    zones_by_id: &BTreeMap<String, (&FirewallZone, String, Vec<String>)>,
    addr_groups: &BTreeMap<String, CompiledAddressGroup>,
    svc_groups: &BTreeMap<String, CompiledServiceGroup>,
    ctx: &CompileContext,
    log_chains: &mut Vec<String>,
    used_log_chains: &mut BTreeSet<String>,
    warnings: &mut Vec<DriverDiagnostic>,
    blockers: &mut Vec<DriverDiagnostic>,
) -> Vec<String> {
    let dest_iface_clauses: Vec<Option<String>> = if rule.direction == RuleDirection::Forward {
        rule.dest_zone
            .as_deref()
            .and_then(|z| zones_by_id.get(z))
            .filter(|(_, _, ifaces)| !ifaces.is_empty())
            .map(|(_, _, ifaces)| {
                expand_ifname_clauses("oifname", ifaces)
                    .into_iter()
                    .map(Some)
                    .collect()
            })
            .unwrap_or_else(|| vec![None])
    } else {
        vec![None]
    };

    let src_clauses =
        expand_address_match(&rule.src, true, addr_groups, ctx, warnings, blockers, rule);
    let dst_clauses = expand_address_match(
        &rule.dest,
        false,
        addr_groups,
        ctx,
        warnings,
        blockers,
        rule,
    );
    let svc_clauses = expand_service_match(&rule.service, svc_groups, blockers, rule);
    if src_clauses.is_empty() || dst_clauses.is_empty() || svc_clauses.is_empty() {
        return Vec::new();
    }
    let sched_clause = rule.schedule.as_ref().map(format_schedule_expr);
    let rate_clause = rule.rate_limit.as_ref().map(format_rate_limit_expr);
    let needs_tcp_reset = matches!(
        rule.action,
        RuleAction::Reject {
            with: Some(RejectWith::TcpReset)
        }
    );

    let mut prefixes = Vec::<Vec<String>>::new();
    let mut tcp_reset_blocked = false;
    for (src_fam, src_expr) in &src_clauses {
        for (dst_fam, dst_expr) in &dst_clauses {
            let Some(addr_fam) = merge_family(rule.family, *src_fam, *dst_fam) else {
                continue;
            };
            for (svc_fam, svc_expr) in &svc_clauses {
                let Some(merged_fam) = merge_two_families(addr_fam, *svc_fam) else {
                    continue;
                };
                if !ipv6_enabled && merged_fam == IpFamily::Ipv6 {
                    continue;
                }
                if needs_tcp_reset && !svc_expr_matches_tcp(svc_expr.as_deref()) {
                    if !tcp_reset_blocked {
                        tcp_reset_blocked = true;
                        blockers.push(DriverDiagnostic {
                            code: DriverDiagnosticCode::ManagementGuardViolation,
                            severity: DiagnosticSeverity::Blocker,
                            item_id: Some(rule.id.to_string()),
                            field: Some("action".into()),
                            message: format!(
                                "Regra '{}' usa 'reject with tcp reset' sem filtro explícito de protocolo TCP.",
                                rule.name
                            ),
                            fallback_behavior: None,
                        });
                    }
                    continue;
                }
                let has_ip_family_expr = src_expr
                    .as_deref()
                    .is_some_and(|s| s.starts_with("ip ") || s.starts_with("ip6 "))
                    || dst_expr
                        .as_deref()
                        .is_some_and(|s| s.starts_with("ip ") || s.starts_with("ip6 "))
                    || svc_expr
                        .as_deref()
                        .is_some_and(|s| s.starts_with("ip ") || s.starts_with("ip6 "));

                for dest_iface_clause in &dest_iface_clauses {
                    let mut parts = Vec::<String>::new();
                    if let Some(di) = dest_iface_clause {
                        parts.push(di.clone());
                    }
                    if !has_ip_family_expr {
                        let fam_p = family_meta_prefix(merged_fam);
                        if !fam_p.is_empty() {
                            parts.push(fam_p.trim().to_string());
                        }
                    }
                    if let Some(s) = src_expr {
                        parts.push(s.clone());
                    }
                    if let Some(d) = dst_expr {
                        parts.push(d.clone());
                    }
                    if let Some(svc) = svc_expr {
                        parts.push(svc.clone());
                    }
                    if let Some(ref sc) = sched_clause {
                        parts.push(sc.clone());
                    }
                    if let Some(ref rl) = rate_clause {
                        parts.push(rl.clone());
                    }
                    prefixes.push(parts);
                }
            }
        }
    }

    if prefixes.is_empty() {
        return Vec::new();
    }

    let verdict_tail = if rule.log.enabled {
        // Subchain auxiliar garante que `limit rate` no log NUNCA anule o veredito `drop`/`reject`!
        let short = rule_short_id(rule.id);
        let verdict_tag = match &rule.action {
            RuleAction::Accept => "accept",
            RuleAction::Drop => "drop",
            RuleAction::Reject { .. } => "reject",
        };
        let base_name = format!("log_{verdict_tag}_{short}");
        let mut chain_name = base_name.clone();
        let mut suffix = 2u32;
        while !used_log_chains.insert(chain_name.clone()) {
            chain_name = format!("{base_name}_{suffix}");
            suffix += 1;
        }
        let prefix = rule
            .log
            .prefix
            .as_deref()
            .filter(|p| !p.trim().is_empty())
            .map(sanitize_nft_comment)
            .unwrap_or_else(|| format_log_prefix(rule.id, &rule.action));
        let rate_min = rule
            .log
            .rate_limit_per_min
            .unwrap_or(DEFAULT_LOG_RATE_PER_MIN)
            .max(1);
        let mut sub = String::new();
        writeln!(sub, "    chain {chain_name} {{").ok();
        writeln!(
            sub,
            "        limit rate {rate_min}/minute burst 10 packets log prefix \"{prefix}\""
        )
        .ok();
        let counter_kw = if rule.counter_enabled { "counter " } else { "" };
        writeln!(
            sub,
            "        {counter_kw}{} comment \"nm:{}\"",
            format_rule_action(&rule.action),
            rule.id
        )
        .ok();
        writeln!(sub, "    }}").ok();
        log_chains.push(sub);
        format!("jump {chain_name}")
    } else {
        let counter_kw = if rule.counter_enabled { "counter " } else { "" };
        format!(
            "{counter_kw}{} comment \"nm:{}\"",
            format_rule_action(&rule.action),
            rule.id
        )
    };

    prefixes
        .into_iter()
        .map(|mut parts| {
            parts.push(verdict_tail.clone());
            parts.join(" ")
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn expand_address_match(
    m: &AddressMatch,
    is_src: bool,
    groups: &BTreeMap<String, CompiledAddressGroup>,
    ctx: &CompileContext,
    warnings: &mut Vec<DriverDiagnostic>,
    blockers: &mut Vec<DriverDiagnostic>,
    rule: &FirewallRule,
) -> Vec<(IpFamily, Option<String>)> {
    let field = if is_src { "saddr" } else { "daddr" };
    let field_name = if is_src { "src" } else { "dest" };
    let op = if m.negate { "!= " } else { "" };

    match &m.match_kind {
        AddressMatchKind::Any => vec![(IpFamily::Any, None)],
        AddressMatchKind::GroupRef { group_id } => {
            let Some(group) = groups.get(group_id) else {
                blockers.push(DriverDiagnostic {
                    code: DriverDiagnosticCode::ManagementGuardViolation,
                    severity: DiagnosticSeverity::Blocker,
                    item_id: Some(rule.id.to_string()),
                    field: Some(field_name.into()),
                    message: format!(
                        "Regra '{}' referencia o grupo de endereços '{group_id}', que não existe.",
                        rule.name
                    ),
                    fallback_behavior: None,
                });
                return Vec::new();
            };
            let mut res = Vec::new();
            if let Some(v4) = &group.v4_set {
                res.push((IpFamily::Ipv4, Some(format!("ip {field} {op}@{v4}"))));
            }
            if let Some(v6) = &group.v6_set {
                res.push((IpFamily::Ipv6, Some(format!("ip6 {field} {op}@{v6}"))));
            }
            if let Some(mac) = &group.mac_set {
                if is_src {
                    res.push((IpFamily::Any, Some(format!("ether saddr {op}@{mac}"))));
                }
            }
            if res.is_empty() {
                blockers.push(DriverDiagnostic {
                    code: DriverDiagnosticCode::ManagementGuardViolation,
                    severity: DiagnosticSeverity::Blocker,
                    item_id: Some(rule.id.to_string()),
                    field: Some(field_name.into()),
                    message: format!(
                        "Regra '{}' referencia o grupo de endereços '{group_id}', sem nenhuma entrada válida para '{field_name}'.",
                        rule.name
                    ),
                    fallback_behavior: None,
                });
            }
            res
        }
        AddressMatchKind::Inline { entries } => {
            if entries.is_empty() {
                return vec![(IpFamily::Any, None)];
            }
            let mut v4 = Vec::new();
            let mut v6 = Vec::new();
            let mut macs = Vec::new();
            let mut had_invalid = false;
            for entry in entries {
                match entry {
                    AddressEntry::Ip { ip: IpAddr::V4(a) } => v4.push(a.to_string()),
                    AddressEntry::Ip { ip: IpAddr::V6(a) } => v6.push(a.to_string()),
                    AddressEntry::Cidr { cidr } => {
                        if let Ok(net) = cidr.parse::<ipnet::IpNet>() {
                            match net {
                                ipnet::IpNet::V4(n) => v4.push(n.to_string()),
                                ipnet::IpNet::V6(n) => v6.push(n.to_string()),
                            }
                        } else {
                            had_invalid = true;
                            blockers.push(DriverDiagnostic {
                                code: DriverDiagnosticCode::ManagementGuardViolation,
                                severity: DiagnosticSeverity::Blocker,
                                item_id: Some(rule.id.to_string()),
                                field: Some(field_name.into()),
                                message: format!(
                                    "CIDR inválido '{}' na regra '{}'.",
                                    sanitize_nft_comment(cidr),
                                    rule.name
                                ),
                                fallback_behavior: None,
                            });
                        }
                    }
                    AddressEntry::Range {
                        start: IpAddr::V4(a),
                        end: IpAddr::V4(b),
                    } => v4.push(format!("{a}-{b}")),
                    AddressEntry::Range {
                        start: IpAddr::V6(a),
                        end: IpAddr::V6(b),
                    } => v6.push(format!("{a}-{b}")),
                    AddressEntry::Range { start, end } => {
                        had_invalid = true;
                        blockers.push(DriverDiagnostic {
                            code: DriverDiagnosticCode::ManagementGuardViolation,
                            severity: DiagnosticSeverity::Blocker,
                            item_id: Some(rule.id.to_string()),
                            field: Some(field_name.into()),
                            message: format!(
                                "Faixa de IPs com famílias mistas ({start} - {end}) na regra '{}'.",
                                rule.name
                            ),
                            fallback_behavior: None,
                        });
                    }
                    AddressEntry::Mac { mac } => {
                        if !is_src {
                            had_invalid = true;
                            blockers.push(DriverDiagnostic {
                                code: DriverDiagnosticCode::UnsupportedMacInOutput,
                                severity: DiagnosticSeverity::Blocker,
                                item_id: Some(rule.id.to_string()),
                                field: Some(field_name.into()),
                                message: format!(
                                    "Endereço MAC não é suportado como destino na regra '{}'.",
                                    rule.name
                                ),
                                fallback_behavior: None,
                            });
                        } else if !is_valid_mac(mac) {
                            had_invalid = true;
                            blockers.push(DriverDiagnostic {
                                code: DriverDiagnosticCode::UnsupportedMacInOutput,
                                severity: DiagnosticSeverity::Blocker,
                                item_id: Some(rule.id.to_string()),
                                field: Some(field_name.into()),
                                message: format!(
                                    "Endereço MAC inválido '{}' na regra '{}'. Esperado formato xx:xx:xx:xx:xx:xx.",
                                    sanitize_nft_comment(mac),
                                    rule.name
                                ),
                                fallback_behavior: None,
                            });
                        } else {
                            macs.push(mac.trim().to_ascii_lowercase());
                        }
                    }
                    AddressEntry::Country { code } => {
                        let iso = code.trim().to_ascii_uppercase();
                        match ctx.resolved_geoip.get(&iso) {
                            Some(prefixes)
                                if !prefixes.ipv4.is_empty() || !prefixes.ipv6.is_empty() =>
                            {
                                v4.extend(prefixes.ipv4.iter().cloned());
                                v6.extend(prefixes.ipv6.iter().cloned());
                            }
                            _ => {
                                had_invalid = true;
                                blockers.push(DriverDiagnostic {
                                    code: DriverDiagnosticCode::UnsupportedGeoipDatabase,
                                    severity: DiagnosticSeverity::Blocker,
                                    item_id: Some(rule.id.to_string()),
                                    field: Some(field_name.into()),
                                    message: format!(
                                        "Regra '{}' referencia o país '{iso}', mas a base GeoIP não possui prefixos carregados.",
                                        rule.name
                                    ),
                                    fallback_behavior: None,
                                });
                            }
                        }
                    }
                    AddressEntry::Fqdn { hostname } => {
                        warnings.push(DriverDiagnostic {
                            code: DriverDiagnosticCode::UnsupportedFqdnStaticOnly,
                            severity: DiagnosticSeverity::Warning,
                            item_id: Some(rule.id.to_string()),
                            field: Some(field_name.into()),
                            message: format!(
                                "FQDN '{hostname}' na regra '{}' requer resolução prévia para IP.",
                                rule.name
                            ),
                            fallback_behavior: None,
                        });
                    }
                }
            }
            let mut res = Vec::new();
            if !v4.is_empty() {
                res.push((
                    IpFamily::Ipv4,
                    Some(format!("ip {field} {op}{}", format_raw_set(&v4))),
                ));
            }
            if !v6.is_empty() {
                res.push((
                    IpFamily::Ipv6,
                    Some(format!("ip6 {field} {op}{}", format_raw_set(&v6))),
                ));
            }
            if !macs.is_empty() {
                res.push((
                    IpFamily::Any,
                    Some(format!("ether saddr {op}{}", format_raw_set(&macs))),
                ));
            }
            if res.is_empty() && !had_invalid {
                blockers.push(DriverDiagnostic {
                    code: DriverDiagnosticCode::ManagementGuardViolation,
                    severity: DiagnosticSeverity::Blocker,
                    item_id: Some(rule.id.to_string()),
                    field: Some(field_name.into()),
                    message: format!(
                        "Regra '{}' definiu filtro '{field_name}' sem nenhum endereço aplicável no nftables (evitando regra aberta).",
                        rule.name
                    ),
                    fallback_behavior: None,
                });
            }
            res
        }
    }
}

fn expand_service_match(
    m: &ServiceMatch,
    groups: &BTreeMap<String, CompiledServiceGroup>,
    blockers: &mut Vec<DriverDiagnostic>,
    rule: &FirewallRule,
) -> Vec<(IpFamily, Option<String>)> {
    let op = if m.negate { "!= " } else { "" };
    match &m.match_kind {
        ServiceMatchKind::Any => vec![(IpFamily::Any, None)],
        ServiceMatchKind::GroupRef { group_id } => {
            let Some(group) = groups.get(group_id) else {
                blockers.push(DriverDiagnostic {
                    code: DriverDiagnosticCode::ManagementGuardViolation,
                    severity: DiagnosticSeverity::Blocker,
                    item_id: Some(rule.id.to_string()),
                    field: Some("service".into()),
                    message: format!(
                        "Regra '{}' referencia o grupo de serviços '{group_id}', que não existe.",
                        rule.name
                    ),
                    fallback_behavior: None,
                });
                return Vec::new();
            };
            let mut res = Vec::new();
            if let Some(tcp) = &group.tcp_set {
                res.push((IpFamily::Any, Some(format!("tcp dport {op}@{tcp}"))));
            }
            if let Some(udp) = &group.udp_set {
                res.push((IpFamily::Any, Some(format!("udp dport {op}@{udp}"))));
            }
            for extra in &group.extra_entries {
                res.push(format_service_entry(extra, op));
            }
            if res.is_empty() {
                blockers.push(DriverDiagnostic {
                    code: DriverDiagnosticCode::ManagementGuardViolation,
                    severity: DiagnosticSeverity::Blocker,
                    item_id: Some(rule.id.to_string()),
                    field: Some("service".into()),
                    message: format!(
                        "Regra '{}' referencia o grupo de serviços '{group_id}', que está vazio.",
                        rule.name
                    ),
                    fallback_behavior: None,
                });
            }
            res
        }
        ServiceMatchKind::Inline { entries } => {
            if entries.is_empty() {
                return vec![(IpFamily::Any, None)];
            }
            let mut res = Vec::new();
            for entry in entries {
                if let Some(bad_icmp) = entry.icmp_types.iter().find(|t| !is_valid_icmp_type(t)) {
                    blockers.push(DriverDiagnostic {
                        code: DriverDiagnosticCode::ManagementGuardViolation,
                        severity: DiagnosticSeverity::Blocker,
                        item_id: Some(rule.id.to_string()),
                        field: Some("service.icmpTypes".into()),
                        message: format!(
                            "Tipo ICMP inválido '{}' na regra '{}'.",
                            sanitize_nft_comment(bad_icmp),
                            rule.name
                        ),
                        fallback_behavior: None,
                    });
                    continue;
                }
                res.push(format_service_entry(entry, op));
            }
            res
        }
    }
}

fn is_valid_mac(raw: &str) -> bool {
    let trimmed = raw.trim();
    let mut count = 0usize;
    for part in trimmed.split(':') {
        count += 1;
        if part.len() != 2 || !part.bytes().all(|b| b.is_ascii_hexdigit()) {
            return false;
        }
    }
    count == 6
}

fn is_valid_icmp_type(raw: &str) -> bool {
    let trimmed = raw.trim();
    !trimmed.is_empty()
        && trimmed.len() <= 40
        && !trimmed.starts_with('-')
        && !trimmed.ends_with('-')
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn format_service_entry(entry: &ServiceEntry, op: &str) -> (IpFamily, Option<String>) {
    match entry.protocol {
        Protocol::Any => (IpFamily::Any, None),
        Protocol::Tcp => {
            if entry.ports.is_empty() {
                (IpFamily::Any, Some(format!("meta l4proto {op}tcp")))
            } else {
                let ports: Vec<String> = entry.ports.iter().map(format_port_spec).collect();
                (
                    IpFamily::Any,
                    Some(format!("tcp dport {op}{}", format_raw_set(&ports))),
                )
            }
        }
        Protocol::Udp => {
            if entry.ports.is_empty() {
                (IpFamily::Any, Some(format!("meta l4proto {op}udp")))
            } else {
                let ports: Vec<String> = entry.ports.iter().map(format_port_spec).collect();
                (
                    IpFamily::Any,
                    Some(format!("udp dport {op}{}", format_raw_set(&ports))),
                )
            }
        }
        Protocol::TcpUdp => {
            if entry.ports.is_empty() {
                (
                    IpFamily::Any,
                    Some(format!("meta l4proto {op}{{ tcp, udp }}")),
                )
            } else {
                let ports: Vec<String> = entry.ports.iter().map(format_port_spec).collect();
                (
                    IpFamily::Any,
                    Some(format!(
                        "meta l4proto {{ tcp, udp }} th dport {op}{}",
                        format_raw_set(&ports)
                    )),
                )
            }
        }
        Protocol::Icmp => {
            if entry.icmp_types.is_empty() {
                if op.is_empty() {
                    (IpFamily::Ipv4, Some("ip protocol icmp".into()))
                } else {
                    (IpFamily::Ipv4, Some(format!("meta l4proto {op}icmp")))
                }
            } else {
                (
                    IpFamily::Ipv4,
                    Some(format!(
                        "ip protocol icmp icmp type {op}{}",
                        format_raw_set(&entry.icmp_types)
                    )),
                )
            }
        }
        Protocol::Icmpv6 => {
            if entry.icmp_types.is_empty() {
                if op.is_empty() {
                    (IpFamily::Ipv6, Some("ip6 nexthdr ipv6-icmp".into()))
                } else {
                    (IpFamily::Ipv6, Some(format!("meta l4proto {op}ipv6-icmp")))
                }
            } else {
                (
                    IpFamily::Ipv6,
                    Some(format!(
                        "ip6 nexthdr ipv6-icmp icmpv6 type {op}{}",
                        format_raw_set(&entry.icmp_types)
                    )),
                )
            }
        }
    }
}

fn svc_expr_matches_tcp(expr: Option<&str>) -> bool {
    let Some(s) = expr else {
        return false;
    };
    s.starts_with("tcp dport ") || s == "meta l4proto tcp"
}

fn parse_validated_dip(raw: Option<&str>, target_family: IpFamily) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        return match (ip, target_family) {
            (IpAddr::V4(v4), IpFamily::Ipv4 | IpFamily::Any) => Some(v4.to_string()),
            (IpAddr::V6(v6), IpFamily::Ipv6 | IpFamily::Any) => Some(v6.to_string()),
            _ => None,
        };
    }
    if let Ok(net) = trimmed.parse::<ipnet::IpNet>() {
        return match (net, target_family) {
            (ipnet::IpNet::V4(n), IpFamily::Ipv4 | IpFamily::Any) => Some(n.to_string()),
            (ipnet::IpNet::V6(n), IpFamily::Ipv6 | IpFamily::Any) => Some(n.to_string()),
            _ => None,
        };
    }
    None
}

fn expand_nat_src_match(
    m: &AddressMatch,
    target_family: Option<IpFamily>,
    groups: &BTreeMap<String, CompiledAddressGroup>,
) -> Vec<Option<String>> {
    let allow_v4 = matches!(target_family, None | Some(IpFamily::Any | IpFamily::Ipv4));
    let allow_v6 = matches!(target_family, None | Some(IpFamily::Any | IpFamily::Ipv6));
    let op = if m.negate { "!= " } else { "" };

    match &m.match_kind {
        AddressMatchKind::Any => vec![None],
        AddressMatchKind::GroupRef { group_id } => {
            let Some(group) = groups.get(group_id) else {
                return Vec::new();
            };
            let mut res = Vec::new();
            if allow_v4 {
                if let Some(v4) = &group.v4_set {
                    res.push(Some(format!("ip saddr {op}@{v4}")));
                }
            }
            if allow_v6 {
                if let Some(v6) = &group.v6_set {
                    res.push(Some(format!("ip6 saddr {op}@{v6}")));
                }
            }
            res
        }
        AddressMatchKind::Inline { entries } => {
            if entries.is_empty() {
                return vec![None];
            }
            let mut v4 = Vec::new();
            let mut v6 = Vec::new();
            for entry in entries {
                match entry {
                    AddressEntry::Ip { ip: IpAddr::V4(a) } => v4.push(a.to_string()),
                    AddressEntry::Ip { ip: IpAddr::V6(a) } => v6.push(a.to_string()),
                    AddressEntry::Cidr { cidr } => {
                        if let Ok(net) = cidr.parse::<ipnet::IpNet>() {
                            match net {
                                ipnet::IpNet::V4(n) => v4.push(n.to_string()),
                                ipnet::IpNet::V6(n) => v6.push(n.to_string()),
                            }
                        }
                    }
                    AddressEntry::Range {
                        start: IpAddr::V4(a),
                        end: IpAddr::V4(b),
                    } => v4.push(format!("{a}-{b}")),
                    AddressEntry::Range {
                        start: IpAddr::V6(a),
                        end: IpAddr::V6(b),
                    } => v6.push(format!("{a}-{b}")),
                    _ => {}
                }
            }
            let mut res = Vec::new();
            if allow_v4 && !v4.is_empty() {
                res.push(Some(format!("ip saddr {op}{}", format_raw_set(&v4))));
            }
            if allow_v6 && !v6.is_empty() {
                res.push(Some(format!("ip6 saddr {op}{}", format_raw_set(&v6))));
            }
            res
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn compile_nat_rule(
    nat: &NatRule,
    ipv6_enabled: bool,
    zones_by_id: &BTreeMap<String, (&FirewallZone, String, Vec<String>)>,
    addr_groups: &BTreeMap<String, CompiledAddressGroup>,
    prerouting: &mut Vec<String>,
    postrouting: &mut Vec<String>,
    warnings: &mut Vec<DriverDiagnostic>,
    blockers: &mut Vec<DriverDiagnostic>,
) {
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
            if !ipv6_enabled && matches!(internal_ip, IpAddr::V6(_)) {
                return;
            }
            let proto_exprs = expand_port_forward_proto_exprs(*proto, external_port);
            if proto_exprs.is_empty() {
                blockers.push(DriverDiagnostic {
                    code: DriverDiagnosticCode::ManagementGuardViolation,
                    severity: DiagnosticSeverity::Blocker,
                    item_id: Some(nat.id.to_string()),
                    field: Some("proto".into()),
                    message: format!(
                        "PortForward '{}' exige protocolo TCP, UDP ou TCP+UDP (recebido {proto:?}).",
                        nat.name
                    ),
                    fallback_behavior: None,
                });
                return;
            }

            let iif_clauses: Vec<String> = zones_by_id
                .get(src_zone)
                .filter(|(_, _, ifaces)| !ifaces.is_empty())
                .map(|(_, _, ifaces)| {
                    expand_ifname_clauses("iifname", ifaces)
                        .into_iter()
                        .map(|c| format!("{c} "))
                        .collect()
                })
                .unwrap_or_else(|| vec![String::new()]);
            let (ip_kw, ip_fam) = match internal_ip {
                IpAddr::V4(_) => ("ip", IpFamily::Ipv4),
                IpAddr::V6(_) => ("ip6", IpFamily::Ipv6),
            };
            let validated_dip = parse_validated_dip(src_dip.as_deref(), ip_fam);
            let dip_clause = validated_dip
                .as_deref()
                .map(|dip| format!("{ip_kw} daddr {dip} "))
                .unwrap_or_default();
            let target = match internal_port {
                Some(port_spec) => {
                    let p = format_port_spec(port_spec);
                    match internal_ip {
                        IpAddr::V4(v4) => format!("{v4}:{p}"),
                        IpAddr::V6(v6) => format!("[{v6}]:{p}"),
                    }
                }
                None => internal_ip.to_string(),
            };
            let counter_kw = if nat.counter_enabled { "counter " } else { "" };
            for iif_clause in &iif_clauses {
                for proto_expr in &proto_exprs {
                    for src_clause in expand_nat_src_match(allowed_src, Some(ip_fam), addr_groups) {
                        let src_prefix = src_clause.map(|s| format!("{s} ")).unwrap_or_default();
                        prerouting.push(format!(
                            "{iif_clause}{src_prefix}{dip_clause}{proto_expr} {counter_kw}dnat {ip_kw} to {target} comment \"nm:nat:{}\"",
                            nat.id
                        ));
                    }
                }
            }

            if *reflection {
                warnings.push(DriverDiagnostic {
                    code: DriverDiagnosticCode::NatReflectionEmulated,
                    severity: DiagnosticSeverity::Info,
                    item_id: Some(nat.id.to_string()),
                    field: Some("reflection".into()),
                    message: format!(
                        "NAT reflection (hairpin) em '{}' emulado com par DNAT/masquerade na zona interna.",
                        nat.name
                    ),
                    fallback_behavior: None,
                });
                if let Some(dz) = dest_zone.as_deref().and_then(|z| zones_by_id.get(z)) {
                    if !dz.2.is_empty() {
                        let dz_iif_clauses = expand_ifname_clauses("iifname", &dz.2);
                        let dz_oif_clauses = expand_ifname_clauses("oifname", &dz.2);
                        if let Some(dip) = validated_dip.as_deref() {
                            for iif in &dz_iif_clauses {
                                for proto_expr in &proto_exprs {
                                    prerouting.push(format!(
                                        "{iif} {ip_kw} daddr {dip} {proto_expr} dnat {ip_kw} to {target} comment \"nm:nat_hairpin_dnat:{}\"",
                                        nat.id
                                    ));
                                }
                            }
                        }
                        let (v4_subs, v6_subs) = split_cidrs_by_family(&dz.0.subnets);
                        let family_subs = match ip_fam {
                            IpFamily::Ipv4 => &v4_subs,
                            IpFamily::Ipv6 => &v6_subs,
                            IpFamily::Any => &v4_subs,
                        };
                        let saddr_clause = if family_subs.is_empty() {
                            String::new()
                        } else {
                            format!("{ip_kw} saddr {} ", format_raw_set(family_subs))
                        };
                        let dst_proto_exprs = expand_port_forward_proto_exprs(
                            *proto,
                            internal_port.as_ref().unwrap_or(external_port),
                        );
                        // Escopa o masquerade de hairpin estritamente à origem interna
                        // (`iifname` + `oifname` da zona interna e sub-redes quando declaradas),
                        // preservando o IP real de clientes externos vindos da WAN.
                        for iif in &dz_iif_clauses {
                            for oif in &dz_oif_clauses {
                                for dst_port_expr in &dst_proto_exprs {
                                    postrouting.push(format!(
                                        "{iif} {oif} {saddr_clause}{ip_kw} daddr {internal_ip} {dst_port_expr} masquerade comment \"nm:nat_hairpin_snat:{}\"",
                                        nat.id
                                    ));
                                }
                            }
                        }
                    }
                }
            }
        }
        NatKind::Masquerade { out_zone, src } => {
            if let Some((_, _, ifaces)) = zones_by_id.get(out_zone) {
                if !ifaces.is_empty() {
                    let counter_kw = if nat.counter_enabled { "counter " } else { "" };
                    let target_fam = if ipv6_enabled {
                        None
                    } else {
                        Some(IpFamily::Ipv4)
                    };
                    for oif in expand_ifname_clauses("oifname", ifaces) {
                        for src_clause in expand_nat_src_match(src, target_fam, addr_groups) {
                            let src_prefix =
                                src_clause.map(|s| format!("{s} ")).unwrap_or_default();
                            postrouting.push(format!(
                                "{oif} {src_prefix}{counter_kw}masquerade comment \"nm:nat:{}\"",
                                nat.id
                            ));
                        }
                    }
                }
            }
        }
        NatKind::Snat {
            out_zone,
            src,
            to_ip,
        } => {
            if !ipv6_enabled && matches!(to_ip, IpAddr::V6(_)) {
                return;
            }
            if let Some((_, _, ifaces)) = zones_by_id.get(out_zone) {
                if !ifaces.is_empty() {
                    let (ip_kw, ip_fam) = match to_ip {
                        IpAddr::V4(_) => ("ip", IpFamily::Ipv4),
                        IpAddr::V6(_) => ("ip6", IpFamily::Ipv6),
                    };
                    let counter_kw = if nat.counter_enabled { "counter " } else { "" };
                    for oif in expand_ifname_clauses("oifname", ifaces) {
                        for src_clause in expand_nat_src_match(src, Some(ip_fam), addr_groups) {
                            let src_prefix =
                                src_clause.map(|s| format!("{s} ")).unwrap_or_default();
                            postrouting.push(format!(
                                "{oif} {src_prefix}{counter_kw}snat {ip_kw} to {to_ip} comment \"nm:nat:{}\"",
                                nat.id
                            ));
                        }
                    }
                }
            }
        }
    }
}

fn merge_two_families(a: IpFamily, b: IpFamily) -> Option<IpFamily> {
    match (a, b) {
        (IpFamily::Any, other) | (other, IpFamily::Any) => Some(other),
        (x, y) if x == y => Some(x),
        _ => None,
    }
}

fn merge_family(rule_fam: IpFamily, src_fam: IpFamily, dst_fam: IpFamily) -> Option<IpFamily> {
    merge_two_families(rule_fam, src_fam).and_then(|f| merge_two_families(f, dst_fam))
}

fn family_meta_prefix(family: IpFamily) -> &'static str {
    match family {
        IpFamily::Any => "",
        IpFamily::Ipv4 => "meta nfproto ipv4 ",
        IpFamily::Ipv6 => "meta nfproto ipv6 ",
    }
}

fn base_chain_policy(action: PolicyAction) -> &'static str {
    match action {
        PolicyAction::Accept => "accept",
        // nftables base chain só aceita `accept` ou `drop`; `reject` é emitido como regra terminal.
        PolicyAction::Drop | PolicyAction::Reject => "drop",
    }
}

fn policy_verdict_statement(action: PolicyAction) -> &'static str {
    match action {
        PolicyAction::Accept => "counter accept",
        PolicyAction::Drop => "counter drop",
        PolicyAction::Reject => "counter reject with icmpx type admin-prohibited",
    }
}

fn format_rule_action(action: &RuleAction) -> &'static str {
    match action {
        RuleAction::Accept => "accept",
        RuleAction::Drop => "drop",
        RuleAction::Reject { with } => match with {
            Some(RejectWith::TcpReset) => "reject with tcp reset",
            Some(RejectWith::IcmpPortUnreachable) => "reject with icmpx type port-unreachable",
            Some(RejectWith::IcmpHostUnreachable) => "reject with icmpx type host-unreachable",
            Some(RejectWith::IcmpAdminProhibited) | None => {
                "reject with icmpx type admin-prohibited"
            }
        },
    }
}

fn format_port_spec(spec: &PortSpec) -> String {
    match spec {
        PortSpec::Single { port } => port.to_string(),
        PortSpec::Range { start, end } => format!("{start}-{end}"),
    }
}

fn expand_port_forward_proto_exprs(proto: Protocol, port: &PortSpec) -> Vec<String> {
    let p = format_port_spec(port);
    match proto {
        Protocol::Tcp => vec![format!("tcp dport {p}")],
        Protocol::Udp => vec![format!("udp dport {p}")],
        // `dnat to ip:port` exige protocolo de transporte específico (`tcp` ou `udp`),
        // não `meta l4proto { tcp, udp } th dport ...`.
        Protocol::TcpUdp => vec![format!("tcp dport {p}"), format!("udp dport {p}")],
        Protocol::Icmp | Protocol::Icmpv6 | Protocol::Any => Vec::new(),
    }
}

/// Expande interfaces em cláusulas `iifname`/`oifname` válidas no `nftables`:
/// interfaces exatas dividem um set anônimo `{ "eth0", "eth1" }`, enquanto
/// wildcards (`*`) são emitidos em cláusulas individuais (`iifname "br-*"`).
fn expand_ifname_clauses(kw: &str, ifaces: &[String]) -> Vec<String> {
    let mut exact = Vec::new();
    let mut wildcards = Vec::new();
    for iface in ifaces {
        if iface.contains('*') {
            wildcards.push(iface.clone());
        } else {
            exact.push(iface.clone());
        }
    }
    let mut out = Vec::new();
    if !exact.is_empty() {
        out.push(format!("{kw} {}", format_string_set(&exact)));
    }
    for wc in wildcards {
        out.push(format!("{kw} \"{wc}\""));
    }
    out
}

fn format_string_set(items: &[String]) -> String {
    if items.len() == 1 {
        format!("\"{}\"", items[0])
    } else {
        let joined = items
            .iter()
            .map(|s| format!("\"{s}\""))
            .collect::<Vec<_>>()
            .join(", ");
        format!("{{ {joined} }}")
    }
}

fn format_raw_set(items: &[String]) -> String {
    if items.len() == 1 {
        items[0].clone()
    } else {
        format!("{{ {} }}", items.join(", "))
    }
}

fn format_schedule_expr(schedule: &RuleSchedule) -> String {
    let mut parts = Vec::new();
    if !schedule.weekdays.is_empty() {
        let days: Vec<&str> = schedule
            .weekdays
            .iter()
            .map(|d| match d {
                Weekday::Mon => "\"Monday\"",
                Weekday::Tue => "\"Tuesday\"",
                Weekday::Wed => "\"Wednesday\"",
                Weekday::Thu => "\"Thursday\"",
                Weekday::Fri => "\"Friday\"",
                Weekday::Sat => "\"Saturday\"",
                Weekday::Sun => "\"Sunday\"",
            })
            .collect();
        parts.push(format!("meta day {{ {} }}", days.join(", ")));
    }
    let start = sanitize_nft_comment(&schedule.start_time);
    let stop = sanitize_nft_comment(&schedule.stop_time);
    parts.push(format!("meta hour \"{start}\"-\"{stop}\""));
    parts.join(" ")
}

fn format_rate_limit_expr(rl: &crate::model::RateLimit) -> String {
    let unit = match rl.per {
        TimeUnit::Second => "second",
        TimeUnit::Minute => "minute",
        TimeUnit::Hour => "hour",
    };
    match rl.burst {
        Some(burst) if burst > 0 => format!("limit rate {}/{unit} burst {burst} packets", rl.count),
        _ => format!("limit rate {}/{unit}", rl.count),
    }
}

fn split_cidrs_by_family(cidrs: &[String]) -> (Vec<String>, Vec<String>) {
    let mut v4 = Vec::new();
    let mut v6 = Vec::new();
    for raw in cidrs {
        if let Ok(net) = raw.parse::<ipnet::IpNet>() {
            match net {
                ipnet::IpNet::V4(n) => v4.push(n.to_string()),
                ipnet::IpNet::V6(n) => v6.push(n.to_string()),
            }
        } else if let Ok(ip) = raw.parse::<IpAddr>() {
            match ip {
                IpAddr::V4(a) => v4.push(a.to_string()),
                IpAddr::V6(a) => v6.push(a.to_string()),
            }
        }
    }
    (v4, v6)
}

fn format_endpoint_egress(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if let Ok(sock) = trimmed.parse::<std::net::SocketAddr>() {
        return match sock.ip() {
            IpAddr::V4(ip) => Some(format!("ip daddr {ip} tcp dport {}", sock.port())),
            IpAddr::V6(ip) => Some(format!("ip6 daddr {ip} tcp dport {}", sock.port())),
        };
    }
    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        return match ip {
            IpAddr::V4(a) => Some(format!("ip daddr {a}")),
            IpAddr::V6(a) => Some(format!("ip6 daddr {a}")),
        };
    }
    None
}
