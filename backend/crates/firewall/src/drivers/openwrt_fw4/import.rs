//! Importação assistida pura de um roteador OpenWrt (`ObservedState` → `ImportReport`).
//!
//! Nunca descarta seções desconhecidas em silêncio: classifica cada seção UCI em
//! `Exact`, `Approximated`, `UnsupportedRaw` ou `PreservedExternal`.

use std::collections::BTreeMap;

use netmonitor_core::shared::errors::AppResult;

use crate::{
    driver::{ImportFidelity, ImportItem, ImportOptions, ImportReport, ObservedState, PlanSection},
    model::{ManagementGuard, RuleOrigin},
};

use super::{
    parser::{
        is_quick_block_rule_section, parse_protocol_list_strict, parse_uci_show,
        uci_doc_to_canonical,
    },
    uci::{is_quick_block_section, UciSection},
};

/// Converte o estado observado de um OpenWrt em rascunho canônico + relatório
/// detalhado de fidelidade por seção.
pub fn import_openwrt_ruleset(
    observed: &ObservedState,
    options: &ImportOptions,
) -> AppResult<ImportReport> {
    let doc = parse_uci_show(&observed.raw_snapshot);
    let mut canonical = uci_doc_to_canonical(
        &doc,
        &BTreeMap::new(),
        options.include_unmanaged_rules || options.preserve_existing_zones,
    );

    // Regras de guarda anti-lockout (`nm_g_*`) já são sintetizadas por `ManagementGuard`;
    // filtrá-las impede duplicação como regras permanentes `nm_r_*` na recompilação.
    canonical
        .rules
        .retain(|r| r.origin != RuleOrigin::SystemGuard);

    // A zona `vpn_netmonitor` (e regras/encaminhamentos vinculados a ela) pertencem
    // à área VPN e são preservados externamente — nunca adotados em `nm_z_*`.
    canonical
        .zones
        .retain(|z| !z.id.eq_ignore_ascii_case("vpn_netmonitor"));
    canonical.zone_forwardings.retain(|f| {
        !f.src_zone.eq_ignore_ascii_case("vpn_netmonitor")
            && !f.dest_zone.eq_ignore_ascii_case("vpn_netmonitor")
    });
    canonical.rules.retain(|r| {
        r.src_zone
            .as_deref()
            .is_none_or(|z| !z.eq_ignore_ascii_case("vpn_netmonitor"))
            && r.dest_zone
                .as_deref()
                .is_none_or(|z| !z.eq_ignore_ascii_case("vpn_netmonitor"))
    });

    if !options.management_guard_cidrs.is_empty() {
        canonical.management_guard = ManagementGuard {
            enabled: true,
            preserve_management_cidrs: options.management_guard_cidrs.clone(),
            ..ManagementGuard::default()
        };
    }

    let mut items = Vec::new();
    for sec in &doc.sections {
        if is_quick_block_section(&sec.id) || is_quick_block_rule_section(&sec.id) {
            continue;
        }
        items.push(classify_section(sec));
    }

    Ok(ImportReport {
        canonical,
        items,
        warnings: observed.diagnostics.clone(),
        source_state_hash: observed.state_hash.clone(),
    })
}

fn classify_section(sec: &UciSection) -> ImportItem {
    let label = sec
        .option("name")
        .map(str::to_owned)
        .unwrap_or_else(|| format!("{} ({})", sec.id, sec.section_type));

    match sec.section_type.as_str() {
        "defaults" => ImportItem {
            label: "Políticas padrão (defaults)".to_owned(),
            section: PlanSection::Defaults,
            fidelity: ImportFidelity::Exact,
        },
        "zone" => {
            if sec.option("name") == Some("vpn_netmonitor") {
                ImportItem {
                    label,
                    section: PlanSection::Zone,
                    fidelity: ImportFidelity::PreservedExternal {
                        owner: "netmonitor_vpn".to_owned(),
                        table_or_section: format!("firewall.{}", sec.id),
                        rules_count: 1,
                    },
                }
            } else {
                ImportItem {
                    label,
                    section: PlanSection::Zone,
                    fidelity: ImportFidelity::Exact,
                }
            }
        }
        "forwarding" => {
            let src = sec.option("src").unwrap_or("*");
            let dest = sec.option("dest").unwrap_or("*");
            if src.eq_ignore_ascii_case("vpn_netmonitor")
                || dest.eq_ignore_ascii_case("vpn_netmonitor")
            {
                return ImportItem {
                    label: format!("{src} -> {dest}"),
                    section: PlanSection::Forwarding,
                    fidelity: ImportFidelity::PreservedExternal {
                        owner: "netmonitor_vpn".to_owned(),
                        table_or_section: format!("firewall.{}", sec.id),
                        rules_count: 1,
                    },
                };
            }
            ImportItem {
                label: format!("{src} -> {dest}"),
                section: PlanSection::Forwarding,
                fidelity: ImportFidelity::Exact,
            }
        }
        "ipset" => {
            let fidelity = if let Some(loadfile) = sec.option("loadfile") {
                if loadfile.starts_with("/etc/netmonitor/") {
                    ImportFidelity::Exact
                } else {
                    ImportFidelity::Approximated {
                        note: format!(
                            "IPSet usa loadfile externo '{loadfile}'; entradas não são carregadas no modelo canônico automaticamente."
                        ),
                    }
                }
            } else {
                ImportFidelity::Exact
            };
            ImportItem {
                label,
                section: PlanSection::AddressGroup,
                fidelity,
            }
        }
        "rule" => {
            if sec
                .option("src")
                .is_some_and(|z| z.eq_ignore_ascii_case("vpn_netmonitor"))
                || sec
                    .option("dest")
                    .is_some_and(|z| z.eq_ignore_ascii_case("vpn_netmonitor"))
            {
                return ImportItem {
                    label,
                    section: PlanSection::Rule,
                    fidelity: ImportFidelity::PreservedExternal {
                        owner: "netmonitor_vpn".to_owned(),
                        table_or_section: format!("firewall.{}", sec.id),
                        rules_count: 1,
                    },
                };
            }
            let target = sec
                .option("target")
                .unwrap_or("ACCEPT")
                .to_ascii_uppercase();
            if !matches!(target.as_str(), "ACCEPT" | "DROP" | "REJECT") {
                return ImportItem {
                    label,
                    section: PlanSection::Rule,
                    fidelity: ImportFidelity::UnsupportedRaw {
                        raw_snippet: format_section_snippet(sec),
                        reason: format!(
                            "Alvo UCI '{target}' (ex.: MARK/NOTRACK/HELPER) não possui equivalente direto no modelo canônico."
                        ),
                    },
                };
            }
            if let Err(unsupported_protos) = parse_protocol_list_strict(&sec.list_values("proto")) {
                return ImportItem {
                    label,
                    section: PlanSection::Rule,
                    fidelity: ImportFidelity::UnsupportedRaw {
                        raw_snippet: format_section_snippet(sec),
                        reason: format!(
                            "Protocolo(s) UCI '{}' não modelado(s) no modelo canônico; regra preservada no roteador para evitar abertura indevida (fail-open).",
                            unsupported_protos.join(", ")
                        ),
                    },
                };
            }
            if sec.option("extra").is_some()
                || sec.option("mark").is_some()
                || sec.option("src_port").is_some()
                || !sec.list_values("src_port").is_empty()
            {
                return ImportItem {
                    label,
                    section: PlanSection::Rule,
                    fidelity: ImportFidelity::Approximated {
                        note: "Opções avançadas UCI ('extra'/'mark'/'src_port') não são traduzidas integralmente pelo modelo canônico.".to_owned(),
                    },
                };
            }
            ImportItem {
                label,
                section: PlanSection::Rule,
                fidelity: ImportFidelity::Exact,
            }
        }
        "redirect" => {
            let target = sec.option("target").unwrap_or("DNAT").to_ascii_uppercase();
            if target != "DNAT" {
                return ImportItem {
                    label,
                    section: PlanSection::Nat,
                    fidelity: ImportFidelity::UnsupportedRaw {
                        raw_snippet: format_section_snippet(sec),
                        reason: format!("Redirect com target '{target}' não é DNAT canônico."),
                    },
                };
            }
            if let Err(unsupported_protos) = parse_protocol_list_strict(&sec.list_values("proto")) {
                return ImportItem {
                    label,
                    section: PlanSection::Nat,
                    fidelity: ImportFidelity::UnsupportedRaw {
                        raw_snippet: format_section_snippet(sec),
                        reason: format!(
                            "Protocolo(s) UCI '{}' em redirect não modelado(s) no modelo canônico; seção preservada no roteador para evitar fail-open.",
                            unsupported_protos.join(", ")
                        ),
                    },
                };
            }
            ImportItem {
                label,
                section: PlanSection::Nat,
                fidelity: ImportFidelity::Exact,
            }
        }
        "nat" => {
            let target = sec.option("target").unwrap_or("").to_ascii_uppercase();
            if !matches!(target.as_str(), "MASQUERADE" | "SNAT") {
                return ImportItem {
                    label,
                    section: PlanSection::Nat,
                    fidelity: ImportFidelity::UnsupportedRaw {
                        raw_snippet: format_section_snippet(sec),
                        reason: format!(
                            "NAT com target '{target}' não suportado no modelo canônico."
                        ),
                    },
                };
            }
            ImportItem {
                label,
                section: PlanSection::Nat,
                fidelity: ImportFidelity::Exact,
            }
        }
        "include" => ImportItem {
            label,
            section: PlanSection::Rule,
            fidelity: ImportFidelity::PreservedExternal {
                owner: "openwrt_include".to_owned(),
                table_or_section: format!("firewall.{}", sec.id),
                rules_count: 1,
            },
        },
        other => ImportItem {
            label,
            section: PlanSection::Rule,
            fidelity: ImportFidelity::UnsupportedRaw {
                raw_snippet: format_section_snippet(sec),
                reason: format!("Tipo de seção UCI '{other}' fora do catálogo canônico."),
            },
        },
    }
}

fn format_section_snippet(sec: &UciSection) -> String {
    let mut lines = vec![format!("firewall.{}={}", sec.id, sec.section_type)];
    for (k, v) in &sec.options {
        lines.push(format!("firewall.{}.{k}='{v}'", sec.id));
    }
    for (k, vals) in &sec.lists {
        for v in vals {
            lines.push(format!("firewall.{}.{k}+='{v}'", sec.id));
        }
    }
    lines.join("\n")
}
