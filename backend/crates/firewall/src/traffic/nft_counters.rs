//! Parser puro de contadores `nft -j list table` (Debian `inet netmonitor_fw`
//! e OpenWrt `inet fw4`) + cálculo seguro de delta contra reset/reload.

use std::collections::HashMap;

use serde_json::Value;

use super::model::RuleHitDelta;

/// Contador lido de uma regra `nftables`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NftRuleCounter {
    pub rule_id: String,
    pub packets: u64,
    pub bytes: u64,
    pub verdict_hint: Option<String>,
}

/// Calcula o delta entre leituras protegendo contra reset de contador
/// (ex.: `nft -f`, `fw4 reload` ou reinício do host).
#[must_use]
pub const fn counter_delta(prev: u64, cur: u64) -> u64 {
    if cur >= prev {
        cur - prev
    } else {
        cur
    }
}

/// Extrai o identificador canônico `nm:<id>` de um comentário `nftables`:
/// - Debian: `"nm:<uuid>"`
/// - OpenWrt `fw4`: `"!fw4: nm:<rule8> <label>"`
#[must_use]
pub fn extract_nm_rule_id(comment: &str) -> Option<String> {
    let trimmed = comment.trim();
    let rest = trimmed
        .strip_prefix("nm:")
        .or_else(|| trimmed.split_once("nm:").map(|(_, tail)| tail))?;
    let id = rest.split_whitespace().next()?.trim();
    if id.is_empty() {
        None
    } else {
        Some(id.to_string())
    }
}

/// Parseia a saída JSON de `nft -j list table inet netmonitor_fw` ou
/// `nft -j list table inet fw4`.
#[must_use]
pub fn parse_nft_json_counters(json_text: &str) -> Vec<NftRuleCounter> {
    let Ok(root) = serde_json::from_str::<Value>(json_text) else {
        return Vec::new();
    };
    let Some(items) = root.get("nftables").and_then(Value::as_array) else {
        return Vec::new();
    };

    let mut out = Vec::new();
    for item in items {
        let Some(rule) = item.get("rule") else {
            continue;
        };
        let Some(exprs) = rule.get("expr").and_then(Value::as_array) else {
            continue;
        };

        let mut packets = None;
        let mut bytes = None;
        let mut verdict_hint = None;

        for expr in exprs {
            if let Some(counter) = expr.get("counter") {
                packets = counter.get("packets").and_then(Value::as_u64);
                bytes = counter.get("bytes").and_then(Value::as_u64);
            }
            if expr.get("accept").is_some() {
                verdict_hint = Some("accept".to_string());
            } else if expr.get("drop").is_some() {
                verdict_hint = Some("drop".to_string());
            } else if expr.get("reject").is_some() {
                verdict_hint = Some("reject".to_string());
            }
        }

        let (Some(packets), Some(bytes)) = (packets, bytes) else {
            continue;
        };

        let rule_id = rule
            .get("comment")
            .and_then(Value::as_str)
            .and_then(extract_nm_rule_id)
            .or_else(|| {
                let chain = rule.get("chain").and_then(Value::as_str)?;
                let handle = rule.get("handle").and_then(Value::as_u64)?;
                Some(format!("nft:{chain}:{handle}"))
            });

        if let Some(rule_id) = rule_id {
            out.push(NftRuleCounter {
                rule_id,
                packets,
                bytes,
                verdict_hint,
            });
        }
    }
    out
}

/// Estado anterior dos contadores de regras de um alvo.
#[derive(Debug, Default, Clone)]
pub struct RuleCounterPrevState {
    prev: HashMap<String, (u64, u64)>,
}

impl RuleCounterPrevState {
    /// Calcula deltas desde a leitura anterior (emite apenas regras com delta > 0).
    pub fn diff(&mut self, current: &[NftRuleCounter]) -> Vec<RuleHitDelta> {
        let mut deltas = Vec::new();
        for item in current {
            let (dp, db) = match self.prev.get(&item.rule_id) {
                Some(&(pp, pb)) => (
                    counter_delta(pp, item.packets),
                    counter_delta(pb, item.bytes),
                ),
                None => (0, 0),
            };
            self.prev
                .insert(item.rule_id.clone(), (item.packets, item.bytes));
            if dp > 0 || db > 0 {
                deltas.push(RuleHitDelta {
                    rule_id: item.rule_id.clone(),
                    delta_packets: dp,
                    delta_bytes: db,
                });
            }
        }
        deltas
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extrai_ids_debian_e_openwrt_fw4() {
        assert_eq!(
            extract_nm_rule_id("nm:8f3c1a20-0000-4000-8000-000000000001").as_deref(),
            Some("8f3c1a20-0000-4000-8000-000000000001")
        );
        assert_eq!(
            extract_nm_rule_id("!fw4: nm:a1b2c3d4 Permitir HTTPS").as_deref(),
            Some("a1b2c3d4")
        );
        assert_eq!(extract_nm_rule_id("!fw4: Allow-Ping"), None);
    }

    #[test]
    fn parseia_nft_json_e_calcula_delta_com_reset() {
        let json1 = r#"{
            "nftables": [
                { "rule": { "chain": "input", "handle": 10, "comment": "nm:rule-1",
                    "expr": [ { "counter": { "packets": 100, "bytes": 5000 } }, { "accept": null } ] } },
                { "rule": { "chain": "input_wan", "handle": 11, "comment": "!fw4: nm:rule-2 SSH",
                    "expr": [ { "counter": { "packets": 50, "bytes": 3000 } }, { "drop": null } ] } }
            ]
        }"#;
        let c1 = parse_nft_json_counters(json1);
        assert_eq!(c1.len(), 2);
        assert_eq!(c1[0].rule_id, "rule-1");
        assert_eq!(c1[1].rule_id, "rule-2");

        let mut prev = RuleCounterPrevState::default();
        // Primeira leitura semeia baseline (não dispara pico falso histórico).
        assert!(prev.diff(&c1).is_empty());

        // Segunda leitura: rule-1 avançou, rule-2 resetou por reload (cur < prev).
        let c2 = vec![
            NftRuleCounter {
                rule_id: "rule-1".into(),
                packets: 140,
                bytes: 7200,
                verdict_hint: Some("accept".into()),
            },
            NftRuleCounter {
                rule_id: "rule-2".into(),
                packets: 12,
                bytes: 720,
                verdict_hint: Some("drop".into()),
            },
        ];
        let deltas = prev.diff(&c2);
        assert_eq!(deltas.len(), 2);
        assert_eq!(deltas[0].delta_packets, 40);
        assert_eq!(deltas[0].delta_bytes, 2200);
        assert_eq!(deltas[1].delta_packets, 12);
        assert_eq!(deltas[1].delta_bytes, 720);
    }
}
