//! Importação pura de estado existente no Debian (`nft -j list ruleset`)
//! para [`CanonicalRuleset`] + [`ImportReport`] sem descarte silencioso.

use std::collections::BTreeMap;

use netmonitor_core::shared::errors::AppResult;
use serde_json::Value;
use uuid::Uuid;

use crate::{
    driver::{
        DiagnosticSeverity, DriverDiagnostic, DriverDiagnosticCode, ImportFidelity, ImportItem,
        ImportOptions, ImportReport, ObservedState, PlanSection,
    },
    drivers::nftables::parser::{
        classify_external_table, parse_nft_json, translate_nft_rule_with_reason,
    },
    model::{CanonicalRuleset, FirewallRule},
};

/// Expressões avançadas do nftables que não possuem equivalente direto no modelo canônico.
const UNSUPPORTED_EXPR_KEYS: [&str; 6] = ["tproxy", "queue", "flow", "meter", "dup", "fwd"];

/// Converte o estado observado (`nft -j list ruleset`) em [`ImportReport`].
///
/// - Regras de `inet netmonitor_fw` são importadas com fidelidade `Exact`.
/// - Tabelas de Docker e Fail2ban são sempre marcadas como `PreservedExternal`.
/// - Cadeias `ufw-user-*`, `inet firewalld` e tabelas customizadas são
///   traduzidas quando `options.include_unmanaged_rules` está ativo (ou
///   reportadas como `UnsupportedRaw` quando contêm expressões fora do modelo).
///
/// # Errors
///
/// JSON inválido no `observed.raw_snapshot`.
pub fn import_from_observed(
    observed: &ObservedState,
    options: &ImportOptions,
) -> AppResult<ImportReport> {
    let doc = parse_nft_json(&observed.raw_snapshot)?;
    let mut canonical: CanonicalRuleset = observed.canonical.clone();
    if !options.management_guard_cidrs.is_empty() {
        canonical.management_guard.preserve_management_cidrs =
            options.management_guard_cidrs.clone();
    }

    let mut items = Vec::new();
    let mut warnings = Vec::new();

    // Registra itens já reconstruídos de `inet netmonitor_fw` como Exact.
    for rule in &canonical.rules {
        items.push(ImportItem {
            label: rule.name.clone(),
            section: PlanSection::Rule,
            fidelity: ImportFidelity::Exact,
        });
    }

    // Mapeia cadeias por tabela externa para classificação consistente.
    let mut chains_by_table: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
    for ch in &doc.chains {
        chains_by_table
            .entry((ch.family.clone(), ch.table.clone()))
            .or_default()
            .push(ch.name.clone());
    }

    let mut sets_by_table: BTreeMap<(&str, &str), BTreeMap<&str, &[String]>> = BTreeMap::new();
    for s in &doc.sets {
        sets_by_table
            .entry((s.family.as_str(), s.table.as_str()))
            .or_default()
            .insert(s.name.as_str(), s.elements.as_slice());
    }

    let mut external_counts: BTreeMap<(String, String), u32> = BTreeMap::new();
    let mut next_priority = canonical
        .rules
        .iter()
        .map(|r| r.priority)
        .max()
        .unwrap_or(100)
        + 10;

    for (idx, rule) in doc.rules.iter().enumerate() {
        if rule.family == "inet" && rule.table == "netmonitor_fw" {
            continue;
        }
        let table_key = (rule.family.clone(), rule.table.clone());
        let chains = chains_by_table
            .get(&table_key)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let owner = classify_external_table(&rule.family, &rule.table, chains);

        // Docker e Fail2ban são sempre preservados fora da tabela gerenciada.
        if matches!(owner, "docker" | "fail2ban") {
            *external_counts
                .entry((owner.to_string(), format!("{} {}", rule.family, rule.table)))
                .or_insert(0) += 1;
            continue;
        }

        if !options.include_unmanaged_rules {
            *external_counts
                .entry((owner.to_string(), format!("{} {}", rule.family, rule.table)))
                .or_insert(0) += 1;
            continue;
        }

        // Em UFW, importamos apenas as cadeias de usuário (`ufw-user-*`) e
        // ignoramos o boilerplate interno (`ufw-before-*`/`ufw-after-*`).
        if owner == "ufw" && !rule.chain.starts_with("ufw-user-") {
            continue;
        }

        if let Some(unsupported_key) = find_unsupported_expr(&rule.expr) {
            items.push(ImportItem {
                label: format!("{} {}::{}", rule.family, rule.table, rule.chain),
                section: PlanSection::Rule,
                fidelity: ImportFidelity::UnsupportedRaw {
                    raw_snippet: serde_json::to_string(&rule.expr).unwrap_or_default(),
                    reason: format!(
                        "Expressão nftables '{unsupported_key}' não possui equivalente canônico."
                    ),
                },
            });
            continue;
        }

        // UUIDv5 determinístico (prefixos de 8 hex distintos, sem colisão em `log_*`).
        let det_seed = format!(
            "netmonitor-nft-import:{}:{}:{}:{}",
            rule.family, rule.table, rule.chain, idx
        );
        let det_id = Uuid::new_v5(&Uuid::NAMESPACE_OID, det_seed.as_bytes());
        let table_sets = sets_by_table.get(&(rule.family.as_str(), rule.table.as_str()));
        match translate_nft_rule_with_reason(rule, det_id, next_priority, table_sets) {
            Ok(mut translated) => {
                next_priority += 10;
                rename_imported_rule(&mut translated, owner, &rule.chain, idx + 1);
                let fidelity = if owner == "ufw" {
                    ImportFidelity::Exact
                } else {
                    ImportFidelity::Approximated {
                        note: format!(
                            "Importada da tabela externa '{} {}' (chain {}). Revise zonas e ordem.",
                            rule.family, rule.table, rule.chain
                        ),
                    }
                };
                items.push(ImportItem {
                    label: translated.name.clone(),
                    section: PlanSection::Rule,
                    fidelity,
                });
                canonical.rules.push(translated);
            }
            Err(reason) => {
                items.push(ImportItem {
                    label: format!("{} {}::{}", rule.family, rule.table, rule.chain),
                    section: PlanSection::Rule,
                    fidelity: ImportFidelity::UnsupportedRaw {
                        raw_snippet: serde_json::to_string(&rule.expr).unwrap_or_default(),
                        reason,
                    },
                });
            }
        }
    }

    for ((owner, table_label), count) in external_counts {
        if owner == "docker" {
            warnings.push(DriverDiagnostic {
                code: DriverDiagnosticCode::CoexistenceDockerDetected,
                severity: DiagnosticSeverity::Info,
                item_id: None,
                field: None,
                message: format!(
                    "Tabela Docker '{table_label}' ({count} regra(s)) preservada externamente."
                ),
                fallback_behavior: None,
            });
        }
        items.push(ImportItem {
            label: format!("Preservado ({owner}): {table_label}"),
            section: PlanSection::Rule,
            fidelity: ImportFidelity::PreservedExternal {
                owner,
                table_or_section: table_label,
                rules_count: count,
            },
        });
    }

    Ok(ImportReport {
        canonical,
        items,
        warnings,
        source_state_hash: observed.state_hash.clone(),
    })
}

fn find_unsupported_expr(exprs: &[Value]) -> Option<&'static str> {
    for expr in exprs {
        let Some(obj) = expr.as_object() else {
            continue;
        };
        for key in UNSUPPORTED_EXPR_KEYS {
            if obj.contains_key(key) {
                return Some(key);
            }
        }
    }
    None
}

fn rename_imported_rule(rule: &mut FirewallRule, owner: &str, chain: &str, seq: usize) {
    if rule.name.starts_with("Regra importada") {
        rule.name = format!("Importada ({owner}/{chain} #{seq})");
    }
}

#[cfg(test)]
mod tests {
    use chrono::Utc;

    use super::*;
    use crate::{
        driver::{RawObservedSnapshot, TargetEnvironmentMeta},
        drivers::nftables::parser::parse_observed_snapshot,
        model::DriverKind,
    };

    #[test]
    fn importa_regras_ufw_preserva_docker_e_reporta_unsupported() {
        let payload = serde_json::json!({
            "nftables": [
                {"table": {"family": "ip", "name": "filter"}},
                {"chain": {"family": "ip", "table": "filter", "name": "ufw-user-input"}},
                {"rule": {
                    "family": "ip", "table": "filter", "chain": "ufw-user-input",
                    "expr": [
                        {"match": {"op": "==", "left": {"payload": {"protocol": "tcp", "field": "dport"}}, "right": 8080}},
                        {"accept": null}
                    ]
                }},
                {"rule": {
                    "family": "ip", "table": "filter", "chain": "ufw-user-input",
                    "expr": [
                        {"tproxy": {"port": 3128}}
                    ]
                }},
                {"table": {"family": "ip", "name": "docker-bridges"}},
                {"rule": {
                    "family": "ip", "table": "docker-bridges", "chain": "filter-FORWARD",
                    "expr": [{"accept": null}]
                }}
            ]
        })
        .to_string();

        let observed = parse_observed_snapshot(&RawObservedSnapshot {
            captured_at: Utc::now(),
            driver: DriverKind::DebianNftables,
            payload,
            auxiliary: BTreeMap::new(),
            environment: TargetEnvironmentMeta::default(),
        })
        .expect("observed");

        let report = import_from_observed(
            &observed,
            &ImportOptions {
                include_unmanaged_rules: true,
                preserve_existing_zones: true,
                management_guard_cidrs: vec!["10.8.0.0/24".into()],
            },
        )
        .expect("import");

        assert_eq!(report.canonical.rules.len(), 1);
        assert!(report
            .items
            .iter()
            .any(|i| matches!(i.fidelity, ImportFidelity::Exact)));
        assert!(report
            .items
            .iter()
            .any(|i| matches!(i.fidelity, ImportFidelity::UnsupportedRaw { .. })));
        assert!(report.items.iter().any(|i| matches!(
            &i.fidelity,
            ImportFidelity::PreservedExternal { owner, .. } if owner == "docker"
        )));
    }
}
