//! Diff unificado de texto e diff semântico entre [`CanonicalRuleset`]s.
//!
//! Compartilhado pelos três drivers para gerar `ApplyPlan.changes`,
//! `RenderedArtifact.unified_diff` e `ObservedState.drift_diff` sem duplicação.

use std::collections::BTreeMap;

use crate::{
    driver::{DriftDiff, PlanChange, PlanChangeKind, PlanSection},
    model::CanonicalRuleset,
};

/// Gera um diff unificado simples linha a linha entre `before` e `after`.
///
/// Retorna `None` quando ambos os textos são idênticos.
#[must_use]
pub fn unified_diff(before: &str, after: &str, label: &str) -> Option<String> {
    if before == after {
        return None;
    }
    let old_lines: Vec<&str> = before.lines().collect();
    let new_lines: Vec<&str> = after.lines().collect();
    let ops = lcs_diff(&old_lines, &new_lines);

    let mut out = String::new();
    out.push_str(&format!("--- a/{label}\n+++ b/{label}\n"));
    let mut old_line_no = 1usize;
    let mut new_line_no = 1usize;
    let mut hunk = String::new();
    let mut hunk_old_start = 1usize;
    let mut hunk_new_start = 1usize;
    let mut hunk_old_len = 0usize;
    let mut hunk_new_len = 0usize;
    let mut in_hunk = false;

    for op in ops {
        match op {
            DiffOp::Equal(line) => {
                if in_hunk {
                    out.push_str(&format!(
                        "@@ -{hunk_old_start},{hunk_old_len} +{hunk_new_start},{hunk_new_len} @@\n"
                    ));
                    out.push_str(&hunk);
                    hunk.clear();
                    in_hunk = false;
                }
                old_line_no += 1;
                new_line_no += 1;
                let _ = line;
            }
            DiffOp::Remove(line) => {
                if !in_hunk {
                    in_hunk = true;
                    hunk_old_start = old_line_no;
                    hunk_new_start = new_line_no;
                    hunk_old_len = 0;
                    hunk_new_len = 0;
                }
                hunk.push('-');
                hunk.push_str(line);
                hunk.push('\n');
                hunk_old_len += 1;
                old_line_no += 1;
            }
            DiffOp::Add(line) => {
                if !in_hunk {
                    in_hunk = true;
                    hunk_old_start = old_line_no;
                    hunk_new_start = new_line_no;
                    hunk_old_len = 0;
                    hunk_new_len = 0;
                }
                hunk.push('+');
                hunk.push_str(line);
                hunk.push('\n');
                hunk_new_len += 1;
                new_line_no += 1;
            }
        }
    }
    if in_hunk {
        out.push_str(&format!(
            "@@ -{hunk_old_start},{hunk_old_len} +{hunk_new_start},{hunk_new_len} @@\n"
        ));
        out.push_str(&hunk);
    }
    Some(out)
}

enum DiffOp<'a> {
    Equal(&'a str),
    Remove(&'a str),
    Add(&'a str),
}

fn lcs_diff<'a>(old: &[&'a str], new: &[&'a str]) -> Vec<DiffOp<'a>> {
    // Limite de proteção O(N*M) para artefatos muito grandes (ex.: listas GeoIP inline).
    if old.len().saturating_mul(new.len()) > 250_000 {
        let mut ops = Vec::with_capacity(old.len() + new.len());
        for line in old {
            ops.push(DiffOp::Remove(line));
        }
        for line in new {
            ops.push(DiffOp::Add(line));
        }
        return ops;
    }

    let n = old.len();
    let m = new.len();
    let mut dp = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i][j] = if old[i] == new[j] {
                dp[i + 1][j + 1] + 1
            } else {
                dp[i + 1][j].max(dp[i][j + 1])
            };
        }
    }

    let mut ops = Vec::with_capacity(n + m);
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if old[i] == new[j] {
            ops.push(DiffOp::Equal(old[i]));
            i += 1;
            j += 1;
        } else if dp[i + 1][j] >= dp[i][j + 1] {
            ops.push(DiffOp::Remove(old[i]));
            i += 1;
        } else {
            ops.push(DiffOp::Add(new[j]));
            j += 1;
        }
    }
    while i < n {
        ops.push(DiffOp::Remove(old[i]));
        i += 1;
    }
    while j < m {
        ops.push(DiffOp::Add(new[j]));
        j += 1;
    }
    ops
}

/// Calcula o diff semântico entre o ruleset anterior (ou vazio) e o desejado.
#[must_use]
pub fn plan_changes(
    previous: Option<&CanonicalRuleset>,
    desired: &CanonicalRuleset,
) -> Vec<PlanChange> {
    let mut changes = Vec::new();
    let empty = CanonicalRuleset::default();
    let prev = previous.unwrap_or(&empty);

    if prev.defaults != desired.defaults {
        changes.push(PlanChange {
            kind: PlanChangeKind::Modified,
            section: PlanSection::Defaults,
            item_id: "defaults".into(),
            label: "Políticas padrão".into(),
            before: serde_json::to_string(&prev.defaults).ok(),
            after: serde_json::to_string(&desired.defaults).ok(),
        });
    }

    if prev.management_guard != desired.management_guard {
        changes.push(PlanChange {
            kind: PlanChangeKind::Modified,
            section: PlanSection::ManagementGuard,
            item_id: "management_guard".into(),
            label: "Guarda de gerência anti-lockout".into(),
            before: serde_json::to_string(&prev.management_guard).ok(),
            after: serde_json::to_string(&desired.management_guard).ok(),
        });
    }

    diff_keyed_slice(
        &mut changes,
        PlanSection::Zone,
        &prev.zones,
        &desired.zones,
        |z| z.id.clone(),
        |z| z.name.clone(),
    );
    diff_keyed_slice(
        &mut changes,
        PlanSection::Forwarding,
        &prev.zone_forwardings,
        &desired.zone_forwardings,
        |f| f.id.clone(),
        |f| format!("{} → {}", f.src_zone, f.dest_zone),
    );
    diff_keyed_slice(
        &mut changes,
        PlanSection::AddressGroup,
        &prev.address_groups,
        &desired.address_groups,
        |g| g.id.clone(),
        |g| g.name.clone(),
    );
    diff_keyed_slice(
        &mut changes,
        PlanSection::ServiceGroup,
        &prev.service_groups,
        &desired.service_groups,
        |g| g.id.clone(),
        |g| g.name.clone(),
    );
    diff_keyed_slice(
        &mut changes,
        PlanSection::Rule,
        &prev.rules,
        &desired.rules,
        |r| r.id.to_string(),
        |r| r.name.clone(),
    );
    diff_keyed_slice(
        &mut changes,
        PlanSection::Nat,
        &prev.nat_rules,
        &desired.nat_rules,
        |n| n.id.to_string(),
        |n| n.name.clone(),
    );

    changes
}

fn diff_keyed_slice<T, K, L>(
    out: &mut Vec<PlanChange>,
    section: PlanSection,
    before: &[T],
    after: &[T],
    key_fn: K,
    label_fn: L,
) where
    T: PartialEq + serde::Serialize,
    K: Fn(&T) -> String,
    L: Fn(&T) -> String,
{
    let before_map: BTreeMap<String, &T> = before.iter().map(|item| (key_fn(item), item)).collect();
    let after_map: BTreeMap<String, &T> = after.iter().map(|item| (key_fn(item), item)).collect();

    for (key, item) in &after_map {
        match before_map.get(key) {
            None => out.push(PlanChange {
                kind: PlanChangeKind::Added,
                section,
                item_id: key.clone(),
                label: label_fn(item),
                before: None,
                after: serde_json::to_string(item).ok(),
            }),
            Some(old) if *old != *item => out.push(PlanChange {
                kind: PlanChangeKind::Modified,
                section,
                item_id: key.clone(),
                label: label_fn(item),
                before: serde_json::to_string(old).ok(),
                after: serde_json::to_string(item).ok(),
            }),
            Some(_) => {}
        }
    }

    for (key, old) in &before_map {
        if !after_map.contains_key(key) {
            out.push(PlanChange {
                kind: PlanChangeKind::Removed,
                section,
                item_id: key.clone(),
                label: label_fn(old),
                before: serde_json::to_string(old).ok(),
                after: None,
            });
        }
    }
}

/// Compara a revisão aplicada esperada com o estado observado para produzir [`DriftDiff`].
#[must_use]
pub fn compute_drift_diff(
    expected: &CanonicalRuleset,
    observed: &CanonicalRuleset,
    expected_hash: &str,
    observed_hash: &str,
) -> DriftDiff {
    if expected_hash == observed_hash {
        return DriftDiff::default();
    }
    let changes = plan_changes(Some(expected), observed);
    let mut added_items = Vec::new();
    let mut removed_items = Vec::new();
    let mut modified_items = Vec::new();

    for change in changes {
        let entry = format!(
            "{:?}: {} ({})",
            change.section, change.label, change.item_id
        );
        match change.kind {
            PlanChangeKind::Added => added_items.push(entry),
            PlanChangeKind::Removed => removed_items.push(entry),
            PlanChangeKind::Modified => modified_items.push(entry),
        }
    }

    let total = added_items.len() + removed_items.len() + modified_items.len();
    let summary = if total == 0 {
        Some("Hash divergiu em metadados/ordem da tabela gerenciada no alvo.".into())
    } else {
        Some(format!(
            "Divergência detectada: {} adicionado(s), {} alterado(s), {} removido(s).",
            added_items.len(),
            modified_items.len(),
            removed_items.len()
        ))
    };

    DriftDiff {
        has_drift: true,
        added_items,
        removed_items,
        modified_items,
        summary,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unified_diff_vazio_quando_igual_e_marca_mudancas() {
        assert!(unified_diff("a\nb\n", "a\nb\n", "rules.nft").is_none());
        let diff = unified_diff("line1\nline2\n", "line1\nline3\n", "rules.nft").expect("diff");
        assert!(diff.contains("--- a/rules.nft"));
        assert!(diff.contains("-line2"));
        assert!(diff.contains("+line3"));
    }

    #[test]
    fn drift_diff_zero_quando_hashes_iguais() {
        let rs = CanonicalRuleset::default();
        let drift = compute_drift_diff(&rs, &rs, "abc", "abc");
        assert!(!drift.has_drift);
        assert!(drift.summary.is_none());
    }
}
