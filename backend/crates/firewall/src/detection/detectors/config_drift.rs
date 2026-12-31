//! Detector 7: Regra alterada fora do sistema (`config_drift`).
//!
//! Compara `ObservedState.state_hash` com `expected_state_hash` da revisão
//! ativa, exigindo 2 leituras divergentes consecutivas para evitar falso
//! positivo durante reloads transitórios (ex.: `fw4` no OpenWrt), suprimindo
//! durante `Applying`/`PendingConfirm`, correlacionando com logs de syslog
//! (`firewall filter rule changed by <user>`) e elevando para `critical` se o
//! `ManagementGuard` ou a política padrão `input` foram enfraquecidos.

use chrono::{DateTime, Utc};
use serde_json::{json, Map};

use crate::{
    detection::{
        memory::ThreatDetectionMemory,
        types::{SuggestedAction, ThreatFinding, ThreatKind, ThreatSeverity},
    },
    driver::ObservedState,
    model::{FirewallTargetStatus, PolicyAction},
};

/// Entrada para avaliação de drift de um alvo após `FirewallDriver::inspect`.
#[derive(Debug, Clone)]
pub struct DriftCheckInput<'a> {
    pub target_id: i64,
    pub target_name: &'a str,
    pub site_id: Option<i64>,
    pub device_id: Option<i64>,
    pub current_status: FirewallTargetStatus,
    pub expected_state_hash: &'a str,
    pub expected_input_policy: PolicyAction,
    pub expected_guard_enabled: bool,
    pub observed: &'a ObservedState,
}

/// Avalia se o alvo sofreu drift fora do NetMonitor (ou se recuperou).
#[must_use]
pub fn evaluate_drift(
    input: &DriftCheckInput<'_>,
    memory: &ThreatDetectionMemory,
    now: DateTime<Utc>,
) -> Option<ThreatFinding> {
    // Nunca acusa drift durante aplicação ou janela de commit-confirm.
    if matches!(
        input.current_status,
        FirewallTargetStatus::Applying | FirewallTargetStatus::PendingConfirm
    ) {
        return None;
    }

    let consecutive = memory.record_drift_observation(
        input.target_id,
        &input.observed.state_hash,
        input.expected_state_hash,
        now,
    );

    if consecutive == 0 {
        // Estado sincronizado novamente: emite recuperação para fechar eventual alerta aberto.
        return Some(ThreatFinding {
            kind: ThreatKind::ConfigDrift,
            target_id: input.target_id,
            target_name: input.target_name.to_owned(),
            site_id: input.site_id,
            device_id: input.device_id,
            scope_suffix: "state".to_owned(),
            is_fleet_scope: false,
            severity: ThreatSeverity::Info,
            score: 0.0,
            message: format!(
                "Regras de {} sincronizadas com a revisão ativa do NetMonitor.",
                input.target_name
            ),
            source_ip: None,
            dest_ip: None,
            dest_port: None,
            proto: None,
            country: None,
            asn: None,
            asn_org: None,
            reputation_feed: None,
            metric_facts: Map::from_iter([("firewallDriftChanges".into(), json!(0))]),
            evidence: Map::new(),
            suggested_actions: Vec::new(),
            recovered: true,
            refresh_open: true,
            detected_at: now,
        });
    }

    // Exige 2 leituras divergentes consecutivas contra reload transitório.
    if consecutive < 2 {
        return None;
    }

    let diff = &input.observed.drift_diff;
    let total_changes =
        (diff.added_items.len() + diff.removed_items.len() + diff.modified_items.len()).max(1);

    let guard_weakened =
        input.expected_guard_enabled && !input.observed.canonical.management_guard.enabled;
    let input_loosened = input.expected_input_policy != PolicyAction::Accept
        && input.observed.canonical.defaults.input == PolicyAction::Accept;
    let is_critical = guard_weakened || input_loosened;

    let recent_log = input
        .device_id
        .and_then(|did| memory.latest_config_log(did, now));

    let mut metric_facts = Map::new();
    metric_facts.insert("firewallDriftChanges".into(), json!(total_changes));

    let mut evidence = Map::new();
    evidence.insert("expectedHash".into(), json!(input.expected_state_hash));
    evidence.insert("observedHash".into(), json!(input.observed.state_hash));
    evidence.insert("addedCount".into(), json!(diff.added_items.len()));
    evidence.insert("removedCount".into(), json!(diff.removed_items.len()));
    evidence.insert("modifiedCount".into(), json!(diff.modified_items.len()));
    evidence.insert("guardWeakened".into(), json!(guard_weakened));
    evidence.insert("inputPolicyLoosened".into(), json!(input_loosened));
    if let Some(summary) = &diff.summary {
        evidence.insert("diffSummary".into(), json!(summary));
    }
    if let Some(log) = &recent_log {
        evidence.insert("syslogUser".into(), json!(log.user));
        evidence.insert("syslogMessage".into(), json!(log.message));
    }

    let who = recent_log
        .as_ref()
        .and_then(|l| l.user.as_deref())
        .map(|u| format!(" (syslog: alterado por {u})"))
        .unwrap_or_default();

    let message = if is_critical {
        format!(
            "Divergência crítica em {}: política de entrada ou guarda anti-lockout alterada fora do NetMonitor{who}.",
            input.target_name
        )
    } else {
        format!(
            "Regras alteradas fora do NetMonitor em {}: {total_changes} divergência(s) detectada(s){who}.",
            input.target_name
        )
    };

    Some(ThreatFinding {
        kind: ThreatKind::ConfigDrift,
        target_id: input.target_id,
        target_name: input.target_name.to_owned(),
        site_id: input.site_id,
        device_id: input.device_id,
        scope_suffix: "state".to_owned(),
        is_fleet_scope: false,
        severity: if is_critical {
            ThreatSeverity::Critical
        } else {
            ThreatSeverity::Warning
        },
        score: if is_critical { 0.96 } else { 0.78 },
        message,
        source_ip: None,
        dest_ip: None,
        dest_port: None,
        proto: None,
        country: None,
        asn: None,
        asn_org: None,
        reputation_feed: None,
        metric_facts,
        evidence,
        suggested_actions: vec![SuggestedAction::ReviewDrift {
            label: "Revisar divergência".to_owned(),
            requires_admin: false,
            target_id: input.target_id,
            route: format!("/firewall/rules?target={}&action=drift", input.target_id),
        }],
        recovered: false,
        refresh_open: true,
        detected_at: now,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{driver::DriftDiff, model::CanonicalRuleset};

    fn observed(hash: &str, guard_enabled: bool, input_policy: PolicyAction) -> ObservedState {
        let mut canonical = CanonicalRuleset::default();
        canonical.management_guard.enabled = guard_enabled;
        canonical.defaults.input = input_policy;
        ObservedState {
            captured_at: Utc::now(),
            state_hash: hash.into(),
            unmanaged_detected: vec![],
            canonical,
            raw_snapshot: String::new(),
            rule_counters: vec![],
            exposed_wan_ports: vec![],
            drift_diff: DriftDiff {
                has_drift: true,
                added_items: vec!["manual-rule-1".into()],
                removed_items: vec![],
                modified_items: vec![],
                summary: Some("1 regra adicionada manualmente".into()),
            },
            diagnostics: vec![],
        }
    }

    #[test]
    fn suprime_durante_pending_confirm_e_exige_duas_leituras_consecutivas() {
        let mem = ThreatDetectionMemory::new();
        let now = Utc::now();
        let obs = observed("hash-novo", true, PolicyAction::Drop);

        // Em pending_confirm não dispara nunca.
        let pending = DriftCheckInput {
            target_id: 1,
            target_name: "fw-1",
            site_id: None,
            device_id: Some(1),
            current_status: FirewallTargetStatus::PendingConfirm,
            expected_state_hash: "hash-ativo",
            expected_input_policy: PolicyAction::Drop,
            expected_guard_enabled: true,
            observed: &obs,
        };
        assert!(evaluate_drift(&pending, &mem, now).is_none());

        // 1ª leitura divergente apenas arma confirmação.
        let mut synced = pending;
        synced.current_status = FirewallTargetStatus::Synced;
        assert!(evaluate_drift(&synced, &mem, now).is_none());

        // 2ª leitura confirma drift e enriquece com usuário do syslog.
        mem.record_config_log(
            1,
            Some("maxuel".into()),
            "firewall filter rule changed by maxuel".into(),
            now,
        );
        let hit = evaluate_drift(&synced, &mem, now + chrono::Duration::seconds(30))
            .expect("2ª leitura deve confirmar drift");
        assert_eq!(hit.severity, ThreatSeverity::Warning);
        assert_eq!(hit.evidence["syslogUser"], json!("maxuel"));
    }

    #[test]
    fn remover_management_guard_escala_para_critico() {
        let mem = ThreatDetectionMemory::new();
        let now = Utc::now();
        let obs = observed("hash-sem-guard", false, PolicyAction::Accept);
        let inp = DriftCheckInput {
            target_id: 2,
            target_name: "fw-2",
            site_id: None,
            device_id: None,
            current_status: FirewallTargetStatus::Synced,
            expected_state_hash: "hash-ok",
            expected_input_policy: PolicyAction::Drop,
            expected_guard_enabled: true,
            observed: &obs,
        };
        assert!(evaluate_drift(&inp, &mem, now).is_none());
        let hit =
            evaluate_drift(&inp, &mem, now + chrono::Duration::seconds(30)).expect("drift crítico");
        assert_eq!(hit.severity, ThreatSeverity::Critical);
        assert_eq!(hit.evidence["guardWeakened"], json!(true));
    }
}
