//! Importação pura do estado observado do MikroTik RouterOS para [`CanonicalRuleset`].
//!
//! Classifica cada item observado como [`ImportFidelity::Exact`],
//! [`ImportFidelity::Approximated`], [`ImportFidelity::UnsupportedRaw`] ou
//! [`ImportFidelity::PreservedExternal`] — nenhuma regra desconhecida (FastTrack,
//! mark-routing, layer7, add-src-to-address-list etc.) é descartada em silêncio.

use crate::{
    driver::{
        DiagnosticSeverity, DriverDiagnostic, DriverDiagnosticCode, ImportFidelity, ImportItem,
        ImportOptions, ImportReport, ObservedState, PlanSection,
    },
    model::{IpFamily, RuleOrigin},
};

use super::{
    helpers::TerseEntry,
    parser::{
        parse_raw_sections, reconstruct_canonical, terse_to_firewall_rule, terse_to_nat_rule,
    },
    QUICK_BLOCK_EGRESS_LIST, QUICK_BLOCK_INGRESS_LIST,
};

/// Ações exclusivas do RouterOS sem equivalente direto no modelo canônico.
const UNSUPPORTED_ROUTEROS_ACTIONS: [&str; 9] = [
    "fasttrack-connection",
    "mark-routing",
    "mark-packet",
    "mark-connection",
    "add-src-to-address-list",
    "add-dst-to-address-list",
    "tarpit",
    "jump",
    "return",
];

/// Converte [`ObservedState`] em [`ImportReport`] de forma 100% pura.
#[must_use]
pub fn import_observed_ruleset(observed: &ObservedState, options: &ImportOptions) -> ImportReport {
    let parsed = parse_raw_sections(&observed.raw_snapshot);
    let (mut canonical, _) = reconstruct_canonical(&parsed, options.include_unmanaged_rules);

    // Mescla CIDRs de gerência informados na importação no ManagementGuard.
    for cidr in &options.management_guard_cidrs {
        if !canonical
            .management_guard
            .preserve_management_cidrs
            .contains(cidr)
        {
            canonical
                .management_guard
                .preserve_management_cidrs
                .push(cidr.clone());
        }
    }

    let mut items = Vec::new();
    let mut warnings = observed.diagnostics.clone();

    // 1. Zonas (/interface/list)
    for list in &parsed.iface_lists {
        let name = list.get("name").unwrap_or("unnamed");
        let fidelity = if list.is_netmonitor_managed() || options.preserve_existing_zones {
            ImportFidelity::Exact
        } else {
            ImportFidelity::PreservedExternal {
                owner: "mikrotik_manual".to_owned(),
                table_or_section: format!("/interface/list:{name}"),
                rules_count: 1,
            }
        };
        items.push(ImportItem {
            label: format!("Lista de interfaces {name}"),
            section: PlanSection::Zone,
            fidelity,
        });
    }

    // 2. Address-lists (classifica listas dinâmicas separadamente)
    let dynamic_other_count = parsed
        .ip_addrlist
        .iter()
        .chain(parsed.ipv6_addrlist.iter())
        .filter(|e| {
            e.is_dynamic()
                && !matches!(
                    e.get("list"),
                    Some(QUICK_BLOCK_INGRESS_LIST | QUICK_BLOCK_EGRESS_LIST)
                )
        })
        .count();
    if dynamic_other_count > 0 {
        items.push(ImportItem {
            label: "Entradas dinâmicas de address-list do RouterOS".to_owned(),
            section: PlanSection::AddressGroup,
            fidelity: ImportFidelity::PreservedExternal {
                owner: "routeros_dynamic".to_owned(),
                table_or_section: "/ip/firewall/address-list".to_owned(),
                rules_count: u32::try_from(dynamic_other_count).unwrap_or(u32::MAX),
            },
        });
    }

    // 3. Regras de filtro IPv4 e IPv6
    let mut preserved_manual_filter = 0u32;
    for (idx, (fam, entry)) in parsed
        .ip_filter
        .iter()
        .map(|e| (IpFamily::Ipv4, e))
        .chain(parsed.ipv6_filter.iter().map(|e| (IpFamily::Ipv6, e)))
        .enumerate()
    {
        if entry.is_dynamic() {
            continue;
        }
        if entry.is_netmonitor_managed() {
            let label = entry
                .comment()
                .map(str::to_owned)
                .unwrap_or_else(|| format!("Regra gerenciada #{}", idx + 1));
            items.push(ImportItem {
                label,
                section: PlanSection::Rule,
                fidelity: ImportFidelity::Exact,
            });
            continue;
        }
        if let Some(reason) = unsupported_filter_reason(entry) {
            items.push(ImportItem {
                label: entry
                    .comment()
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("Regra RouterOS #{}", idx + 1)),
                section: PlanSection::Rule,
                fidelity: ImportFidelity::UnsupportedRaw {
                    raw_snippet: entry.raw_line.clone(),
                    reason,
                },
            });
            continue;
        }
        if !options.include_unmanaged_rules {
            preserved_manual_filter = preserved_manual_filter.saturating_add(1);
            continue;
        }
        match terse_to_firewall_rule(entry, fam, idx) {
            Some(rule) => {
                let fidelity = if has_approximated_fields(entry) {
                    ImportFidelity::Approximated {
                        note: "Atributos avançados do RouterOS (ex.: connection-state/in-interface direta) foram normalizados na importação.".to_owned(),
                    }
                } else {
                    ImportFidelity::Exact
                };
                items.push(ImportItem {
                    label: rule.name,
                    section: PlanSection::Rule,
                    fidelity,
                });
            }
            None => {
                items.push(ImportItem {
                    label: format!("Regra não traduzida #{}", idx + 1),
                    section: PlanSection::Rule,
                    fidelity: ImportFidelity::UnsupportedRaw {
                        raw_snippet: entry.raw_line.clone(),
                        reason: "Chain ou ação fora do modelo canônico.".to_owned(),
                    },
                });
            }
        }
    }

    if preserved_manual_filter > 0 {
        items.push(ImportItem {
            label: "Regras manuais do RouterOS preservadas fora do escopo nm:*".to_owned(),
            section: PlanSection::Rule,
            fidelity: ImportFidelity::PreservedExternal {
                owner: "mikrotik_manual".to_owned(),
                table_or_section: "/ip/firewall/filter".to_owned(),
                rules_count: preserved_manual_filter,
            },
        });
    }

    // 4. Regras de NAT
    let mut preserved_manual_nat = 0u32;
    for (idx, entry) in parsed
        .ip_nat
        .iter()
        .chain(parsed.ipv6_nat.iter())
        .enumerate()
    {
        if entry.is_dynamic() {
            continue;
        }
        if entry.is_netmonitor_managed() {
            items.push(ImportItem {
                label: entry
                    .comment()
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("NAT gerenciado #{}", idx + 1)),
                section: PlanSection::Nat,
                fidelity: ImportFidelity::Exact,
            });
            continue;
        }
        if !options.include_unmanaged_rules {
            preserved_manual_nat = preserved_manual_nat.saturating_add(1);
            continue;
        }
        match terse_to_nat_rule(entry, idx) {
            Some(nat) => items.push(ImportItem {
                label: nat.name,
                section: PlanSection::Nat,
                fidelity: ImportFidelity::Exact,
            }),
            None => items.push(ImportItem {
                label: format!("NAT RouterOS #{}", idx + 1),
                section: PlanSection::Nat,
                fidelity: ImportFidelity::UnsupportedRaw {
                    raw_snippet: entry.raw_line.clone(),
                    reason: "Ação NAT sem equivalente canônico direto (ex.: netmap/redirect)."
                        .to_owned(),
                },
            }),
        }
    }
    if preserved_manual_nat > 0 {
        items.push(ImportItem {
            label: "Regras NAT manuais preservadas".to_owned(),
            section: PlanSection::Nat,
            fidelity: ImportFidelity::PreservedExternal {
                owner: "mikrotik_manual".to_owned(),
                table_or_section: "/ip/firewall/nat".to_owned(),
                rules_count: preserved_manual_nat,
            },
        });
    }

    // 5. Regras mangle não gerenciadas (QoS / PBR) preservadas como UnsupportedRaw informativo
    for (idx, entry) in parsed
        .ip_mangle
        .iter()
        .chain(parsed.ipv6_mangle.iter())
        .enumerate()
    {
        if entry.is_dynamic() || entry.is_netmonitor_managed() {
            continue;
        }
        items.push(ImportItem {
            label: entry
                .comment()
                .map(str::to_owned)
                .unwrap_or_else(|| format!("Mangle RouterOS #{}", idx + 1)),
            section: PlanSection::Rule,
            fidelity: ImportFidelity::UnsupportedRaw {
                raw_snippet: entry.raw_line.clone(),
                reason: "Regra /mangle (QoS/PBR) preservada fora do modelo canônico.".to_owned(),
            },
        });
    }

    // Marca origem Imported nas regras não gerenciadas adotadas.
    if options.include_unmanaged_rules {
        for rule in &mut canonical.rules {
            if !rule.name.starts_with("nm:") {
                rule.origin = RuleOrigin::Imported;
            }
        }
    }

    if items
        .iter()
        .any(|i| matches!(i.fidelity, ImportFidelity::UnsupportedRaw { .. }))
    {
        warnings.push(DriverDiagnostic {
            code: DriverDiagnosticCode::MikrotikUnmanagedRulesPresent,
            severity: DiagnosticSeverity::Warning,
            item_id: None,
            field: None,
            message: "Algumas regras exclusivas do RouterOS (ex.: FastTrack, mangle/PBR, layer7) não têm equivalente canônico e permanecerão preservadas fora do escopo nm:*.".to_owned(),
            fallback_behavior: Some(
                "Essas regras não serão removidas nem sobrescritas pelo NetMonitor.".to_owned(),
            ),
        });
    }

    ImportReport {
        canonical,
        items,
        warnings,
        source_state_hash: observed.state_hash.clone(),
    }
}

fn unsupported_filter_reason(entry: &TerseEntry) -> Option<String> {
    if let Some(action) = entry.get("action") {
        let lower = action.to_ascii_lowercase();
        if UNSUPPORTED_ROUTEROS_ACTIONS.contains(&lower.as_str()) {
            return Some(format!(
                "Ação exclusiva do RouterOS (`action={lower}`) não tem equivalente canônico direto."
            ));
        }
    }
    if entry.get("layer7-protocol").is_some() || entry.get("tls-host").is_some() {
        return Some(
            "Inspeção L7/TLS (`layer7-protocol`/`tls-host`) é exclusiva do RouterOS.".to_owned(),
        );
    }
    None
}

fn has_approximated_fields(entry: &TerseEntry) -> bool {
    entry.get("connection-state").is_some()
        || entry.get("in-interface").is_some()
        || entry.get("out-interface").is_some()
        || entry.get("connection-nat-state").is_some()
}
