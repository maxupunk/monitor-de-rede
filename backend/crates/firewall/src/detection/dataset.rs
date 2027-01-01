//! Adaptação de [`ThreatFinding`] para [`AlertDataset`] (`eventType: "firewall_threat"`).
//!
//! Nenhum detector grava diretamente em `alert_events` nem dispara canais de
//! notificação: todos entregam [`FirewallThreatDataset`] ao motor existente
//! (`crates/nucleo/src/services/alerts/manager.rs`) via
//! `CentralServices::evaluate_alert` (DRY absoluto — AGENTS §10/§11).

use netmonitor_core::alerts::{
    contracts::{
        AlertDataset, AlertEvaluationContext, AlertEvaluationScope, AlertFacts, AlertScopeKey,
        AlertTarget,
    },
    fields,
};
use serde_json::{json, Map, Value};

use super::types::{ThreatFinding, ThreatKind};

/// `eventType` canônico gravado em `alert_events.data` (consumido pelo
/// `AlertActionContribution` em `frontend/lib/areas/core_area.dart`).
pub const EVENT_TYPE: &str = "firewall_threat";

/// Dataset de alerta produzido por qualquer um dos 8 detectores de firewall.
#[derive(Debug, Clone)]
pub struct FirewallThreatDataset<'a> {
    finding: &'a ThreatFinding,
}

impl<'a> FirewallThreatDataset<'a> {
    #[must_use]
    pub const fn new(finding: &'a ThreatFinding) -> Self {
        Self { finding }
    }

    /// Monta a `scope_key` determinística para deduplicação em `alert_events`.
    #[must_use]
    pub fn scope_key(finding: &ThreatFinding) -> String {
        if finding.is_fleet_scope && finding.kind == ThreatKind::PortScan {
            AlertScopeKey::firewall_fleet_scan(&finding.scope_suffix)
        } else {
            AlertScopeKey::firewall_threat(
                finding.kind.as_str(),
                finding.target_id,
                &finding.scope_suffix,
            )
        }
    }

    /// Monta o [`AlertTarget`] completo em `camelCase` (`tests/conventions/camel_case.rs`).
    #[must_use]
    pub fn target(finding: &ThreatFinding) -> AlertTarget {
        let mut data = Map::new();
        data.insert("threatKind".into(), json!(finding.kind.as_str()));
        data.insert("targetId".into(), json!(finding.target_id));
        data.insert("targetName".into(), json!(finding.target_name));
        if let Some(src) = &finding.source_ip {
            data.insert("sourceIp".into(), json!(src));
        }
        if let Some(dst) = &finding.dest_ip {
            data.insert("destIp".into(), json!(dst));
        }
        if let Some(port) = finding.dest_port {
            data.insert("destPort".into(), json!(port));
        }
        if let Some(proto) = &finding.proto {
            data.insert("proto".into(), json!(proto));
        }
        if let Some(cc) = &finding.country {
            data.insert("country".into(), json!(cc));
        }
        if let Some(asn) = finding.asn {
            data.insert("asn".into(), json!(asn));
        }
        if let Some(org) = &finding.asn_org {
            data.insert("asnOrg".into(), json!(org));
        }
        if let Some(feed) = &finding.reputation_feed {
            data.insert("reputationFeed".into(), json!(feed));
        }
        data.insert("mitigatedByBlockId".into(), Value::Null);
        data.insert("suggestedSeverity".into(), json!(finding.severity.as_str()));
        data.insert("evidence".into(), Value::Object(finding.evidence.clone()));
        data.insert("suggestedActions".into(), json!(finding.suggested_actions));

        AlertTarget {
            scope: AlertEvaluationScope {
                site_id: finding.site_id,
                device_id: finding.device_id,
                monitor_id: None,
            },
            scope_key: Self::scope_key(finding),
            label: finding.target_name.clone(),
            data,
        }
    }

    /// Monta o [`AlertEvaluationContext`] pronto para `CentralServices::evaluate_alert`.
    #[must_use]
    pub fn into_evaluation_context(self) -> AlertEvaluationContext {
        let target = Self::target(self.finding);
        AlertEvaluationContext::of(&self, target)
    }
}

impl AlertDataset for FirewallThreatDataset<'_> {
    fn event_type(&self) -> &'static str {
        EVENT_TYPE
    }

    fn facts(&self) -> AlertFacts {
        let mut facts = Map::new();
        // T-12: na recuperação (`recovered == true`), omite `firewallThreatKind`
        // dos fatos de avaliação para que regras baseadas em `firewallThreatKind == ...`
        // não voltem a casar e impeçam `recovery::resolve_scope` de fechar o alerta.
        if !self.finding.recovered {
            facts.insert(
                fields::FIREWALL_THREAT_KIND.into(),
                json!(self.finding.kind.as_str()),
            );
        }
        facts.insert(
            fields::FIREWALL_THREAT_SCORE.into(),
            json!(self.finding.score),
        );
        for (k, v) in &self.finding.metric_facts {
            facts.insert(k.clone(), v.clone());
        }
        facts
    }

    fn describe(&self) -> String {
        self.finding.message.clone()
    }

    fn is_recovery(&self) -> bool {
        self.finding.recovered
    }

    fn source_label(&self) -> Option<&'static str> {
        Some("Firewall · Segurança")
    }

    fn closes_when(&self) -> Option<&'static str> {
        Some(self.finding.kind.closes_when_pt())
    }

    fn refreshes_open_alert(&self) -> bool {
        self.finding.refresh_open
    }
}

#[cfg(test)]
mod tests {
    use chrono::Utc;

    use super::*;
    use crate::{
        detection::types::{SuggestedAction, ThreatSeverity},
        model::QuickBlockDirection,
    };

    #[test]
    fn dataset_serializa_contrato_camel_case_para_alert_action_contribution() {
        let finding = ThreatFinding {
            kind: ThreatKind::PortScan,
            target_id: 4,
            target_name: "srv-edge-01".into(),
            site_id: Some(1),
            device_id: Some(12),
            scope_suffix: "45.33.32.156".into(),
            is_fleet_scope: false,
            severity: ThreatSeverity::Warning,
            score: 0.92,
            message: "Varredura de portas".into(),
            source_ip: Some("45.33.32.156".into()),
            dest_ip: Some("203.0.113.10".into()),
            dest_port: Some(22),
            proto: Some("tcp".into()),
            country: Some("RU".into()),
            asn: Some(64512),
            asn_org: Some("Example Transit".into()),
            reputation_feed: Some("firehol_level1".into()),
            metric_facts: Map::from_iter([
                ("firewallScanPorts".into(), json!(28)),
                ("firewallReputationHit".into(), json!(true)),
            ]),
            evidence: Map::from_iter([("distinctPorts".into(), json!(28))]),
            suggested_actions: vec![SuggestedAction::quick_block_ip(
                "45.33.32.156",
                QuickBlockDirection::Ingress,
                Some(86_400),
                false,
            )],
            recovered: false,
            refresh_open: false,
            detected_at: Utc::now(),
        };

        let ctx = FirewallThreatDataset::new(&finding).into_evaluation_context();
        assert_eq!(ctx.scope_key, "firewall:port_scan:4:45.33.32.156");
        assert_eq!(ctx.data["eventType"], json!("firewall_threat"));
        assert_eq!(ctx.data["threatKind"], json!("port_scan"));
        assert_eq!(ctx.data["asnOrg"], json!("Example Transit"));
        assert_eq!(ctx.data["sourceLabel"], json!("Firewall · Segurança"));
        assert_eq!(ctx.dataset["firewallScanPorts"], json!(28));
        assert_eq!(ctx.dataset["firewallThreatScore"], json!(0.92));
        assert_eq!(
            ctx.data["suggestedActions"][0]["kind"],
            json!("quick_block_ip")
        );
        assert_eq!(
            ctx.data["suggestedActions"][0]["defaultTtlSecs"],
            json!(86_400)
        );
    }
}
