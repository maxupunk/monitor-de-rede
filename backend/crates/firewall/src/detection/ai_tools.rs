//! Ferramentas de IA da frente de detecção (`ToolGroup::Firewall`, ADR 036 §9).
//!
//! Exporta [`detection_ai_tools`] para composição em `crates/firewall/src/ai/`
//! por `@orquestracao` (zero conflito de edição de arquivo — #60/#62):
//! - `get_firewall_threats` (`ToolKind::Passive`, **`external_text() = true`**)
//! - `get_firewall_hourly_pattern` (`ToolKind::Passive`, gráfico `AiChart`)

use async_trait::async_trait;
use chrono::{Duration, FixedOffset, Local, Offset, Utc};
use loco_rs::app::AppContext;
use netmonitor_core::{
    ai::{
        args::ToolArgs,
        chart::{AiChart, AiChartAxis, AiChartPoint, AiChartSeries, AiChartUnit},
        tools::{AiToolHandler, ToolGroup, ToolKind, ToolOutput},
    },
    alerts::contracts::AlertStatus,
    areas::Area,
    models::_entities::alert_events,
    shared::errors::AppResult,
};
use sea_orm::{ColumnTrait, Condition, EntityTrait, QueryFilter, QueryOrder, QuerySelect};
use serde_json::{json, Value};

use crate::{
    detection::detectors::hourly_baseline::{
        build_hourly_pattern_profile, DayKind, HourlyBucketSample, HourlyMetric,
    },
    entities::{
        firewall_quick_blocks, firewall_targets, firewall_threat_suppressions,
        firewall_traffic_hourly,
    },
    reputation::ReputationStore,
};

/// Devolve as 2 ferramentas de IA de detecção de ameaças do módulo Firewall.
#[must_use]
pub fn detection_ai_tools() -> Vec<Box<dyn AiToolHandler>> {
    vec![
        Box::new(GetFirewallThreats),
        Box::new(GetFirewallHourlyPattern),
    ]
}

/// Consulta ameaças ativas/recentes, bloqueios rápidos ativos e estado de reputação.
pub struct GetFirewallThreats;

#[async_trait]
impl AiToolHandler for GetFirewallThreats {
    fn area(&self) -> Area {
        Area::Core
    }

    fn name(&self) -> &'static str {
        "get_firewall_threats"
    }

    fn group(&self) -> ToolGroup {
        ToolGroup::Firewall
    }

    fn kind(&self) -> ToolKind {
        ToolKind::Passive
    }

    /// Retorna evidências que podem conter nomes de host/logs externos:
    /// obrigatoriamente passa por `external_text::clean_value` (ADR 036 §9).
    fn external_text(&self) -> bool {
        true
    }

    fn description(&self) -> &'static str {
        "Lista alertas de ameaça de firewall abertos ou recentes (varredura de portas, força bruta, flood, drift, beaconing, destinos suspeitos), bloqueios rápidos ativos e supressões."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "target_id": {
                    "type": "integer",
                    "description": "ID opcional do alvo de firewall para filtrar."
                },
                "include_resolved": {
                    "type": "boolean",
                    "description": "Inclui alertas resolvidos nas últimas 24 h (padrão false)."
                },
                "limit": {
                    "type": "integer",
                    "description": "Máximo de alertas retornados (1 a 50, padrão 20)."
                }
            }
        })
    }

    async fn execute(&self, ctx: &AppContext, args: &ToolArgs) -> AppResult<ToolOutput> {
        let target_id = args.integer("target_id");
        let include_resolved = args
            .raw("include_resolved")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let limit = args.integer_in("limit", 20, 1, 50) as u64;

        let mut alert_query = alert_events::Entity::find()
            .filter(alert_events::Column::ScopeKey.starts_with("firewall:"))
            .order_by_desc(alert_events::Column::StartedAt);
        if !include_resolved {
            alert_query = alert_query.filter(alert_events::Column::Status.is_in(AlertStatus::OPEN));
        }
        if let Some(tid) = target_id {
            // Filtra no SQL por alvo antes do `.limit(...)` para não perder
            // ameaças do alvo `tid` atrás de alertas recentes de outros alvos (BDet-04).
            let target_segment = format!(":{tid}:");
            alert_query = alert_query
                .filter(
                    Condition::any()
                        .add(alert_events::Column::ScopeKey.contains(target_segment))
                        .add(alert_events::Column::ScopeKey.starts_with("firewall:fleet_scan:")),
                )
                .limit(limit.saturating_mul(10).max(200));
        } else {
            alert_query = alert_query.limit(limit);
        }
        let alerts = alert_query.all(&ctx.db).await?;

        let mut threat_rows = Vec::new();
        for ev in alerts {
            if threat_rows.len() >= limit as usize {
                break;
            }
            let data = ev.data.as_ref();
            let ev_target = data.and_then(|d| d.get("targetId")).and_then(Value::as_i64);
            if let Some(tid) = target_id {
                if ev_target != Some(tid) {
                    continue;
                }
            }
            threat_rows.push(json!({
                "alertId": ev.id,
                "targetId": ev_target,
                "targetName": data.and_then(|d| d.get("targetName")).and_then(Value::as_str),
                "threatKind": data.and_then(|d| d.get("threatKind")).and_then(Value::as_str),
                "severity": ev.severity,
                "status": ev.status,
                "sourceIp": data.and_then(|d| d.get("sourceIp")).and_then(Value::as_str),
                "destIp": data.and_then(|d| d.get("destIp")).and_then(Value::as_str),
                "destPort": data.and_then(|d| d.get("destPort")).and_then(Value::as_u64),
                "country": data.and_then(|d| d.get("country")).and_then(Value::as_str),
                "reputationFeed": data.and_then(|d| d.get("reputationFeed")).and_then(Value::as_str),
                "message": ev.message,
                "startedAt": ev.started_at.to_rfc3339(),
            }));
        }

        let mut block_query = firewall_quick_blocks::Entity::find()
            .filter(firewall_quick_blocks::Column::Status.eq("active"))
            .order_by_desc(firewall_quick_blocks::Column::CreatedAt)
            .limit(30);
        if let Some(tid) = target_id {
            block_query = block_query.filter(firewall_quick_blocks::Column::TargetId.eq(tid));
        }
        let blocks = block_query.all(&ctx.db).await?;
        let block_rows: Vec<Value> = blocks
            .into_iter()
            .map(|b| {
                json!({
                    "blockId": b.id,
                    "targetId": b.target_id,
                    "cidr": b.cidr,
                    "direction": b.direction,
                    "reason": b.reason,
                    "expiresAt": b.expires_at.map(|t| t.to_rfc3339()),
                })
            })
            .collect();

        let sup_count = firewall_threat_suppressions::Entity::find()
            .all(&ctx.db)
            .await?
            .len();
        let rep = ReputationStore::from_context(ctx);

        Ok(ToolOutput::data(json!({
            "openThreatsCount": threat_rows.len(),
            "threats": threat_rows,
            "activeQuickBlocks": block_rows,
            "suppressionsCount": sup_count,
            "reputation": {
                "enabled": rep.is_enabled(),
                "loadedEntries": rep.entry_count(),
            },
        })))
    }
}

/// Padrão horário estratificado (dia útil vs. fim de semana, 0..23h) de um
/// alvo de firewall — análoga a `get_hourly_pattern` do núcleo.
pub struct GetFirewallHourlyPattern;

#[async_trait]
impl AiToolHandler for GetFirewallHourlyPattern {
    fn area(&self) -> Area {
        Area::Core
    }

    fn name(&self) -> &'static str {
        "get_firewall_hourly_pattern"
    }

    fn group(&self) -> ToolGroup {
        ToolGroup::Firewall
    }

    fn kind(&self) -> ToolKind {
        ToolKind::Passive
    }

    /// Retorna nomes de alvo e rótulos de séries que podem conter texto
    /// externo: passa por `external_text::clean_value` (ADR 036 §9).
    fn external_text(&self) -> bool {
        true
    }

    fn description(&self) -> &'static str {
        "Padrão de tráfego do firewall por hora do dia (00h–23h, separado em dia útil vs. fim de semana) nos últimos 28 dias, com mediana histórica e banda de anomalia (3.5σ). Exibe gráfico."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "target_id": {
                    "type": "integer",
                    "description": "ID do alvo de firewall."
                },
                "metric": {
                    "type": "string",
                    "enum": ["bytes_out", "bytes_in", "new_conns", "dropped_conns"],
                    "description": "Métrica analisada (padrão bytes_out)."
                },
                "day_kind": {
                    "type": "string",
                    "enum": ["weekday", "weekend"],
                    "description": "Dia útil ou fim de semana (padrão weekday)."
                },
                "days": {
                    "type": "integer",
                    "description": "Dias analisados (7 a 30, padrão 28)."
                }
            }
        })
    }

    async fn execute(&self, ctx: &AppContext, args: &ToolArgs) -> AppResult<ToolOutput> {
        let target = match args.integer("target_id") {
            Some(tid) => {
                firewall_targets::Entity::find_by_id(tid)
                    .one(&ctx.db)
                    .await?
            }
            None => {
                firewall_targets::Entity::find()
                    .order_by_asc(firewall_targets::Column::Id)
                    .one(&ctx.db)
                    .await?
            }
        };
        let Some(target) = target else {
            return Ok(ToolOutput::not_found(
                "Nenhum alvo de firewall encontrado para calcular padrão horário.",
            ));
        };

        let metric = match args.text("metric").as_deref() {
            Some("bytes_in") => HourlyMetric::BytesIn,
            Some("new_conns") => HourlyMetric::NewConns,
            Some("dropped_conns") => HourlyMetric::DroppedConns,
            _ => HourlyMetric::BytesOut,
        };
        let day_kind = match args.text("day_kind").as_deref() {
            Some("weekend") => DayKind::Weekend,
            _ => DayKind::Weekday,
        };
        let days = args.integer_in("days", 28, 7, 30);
        let since = Utc::now() - Duration::days(days);

        let rows = firewall_traffic_hourly::Entity::find()
            .filter(firewall_traffic_hourly::Column::TargetId.eq(target.id))
            .filter(firewall_traffic_hourly::Column::HourBucket.gte(since))
            .order_by_asc(firewall_traffic_hourly::Column::HourBucket)
            .all(&ctx.db)
            .await?;

        let buckets = aggregate_hourly_rows(&rows);
        if buckets.is_empty() {
            return Ok(ToolOutput::not_found(format!(
                "Sem histórico horário suficiente para {} nos últimos {days} dias.",
                target.name
            )));
        }

        let tz = local_fixed_offset();
        let profile = build_hourly_pattern_profile(&buckets, metric, day_kind, tz);

        let mut points = Vec::new();
        let mut slots_json = Vec::new();
        for (hour, slot_opt) in profile.into_iter().enumerate() {
            if let Some(slot) = slot_opt {
                points.push(AiChartPoint {
                    time: format!("{hour:02}h"),
                    value: slot.median.round(),
                });
                slots_json.push(json!({
                    "hour": hour,
                    "median": slot.median.round(),
                    "upperBand": slot.upper_band.round(),
                    "samples": slot.sample_count,
                }));
            }
        }

        let summary = json!({
            "targetId": target.id,
            "targetName": target.name,
            "metric": metric.as_str(),
            "dayKind": day_kind.as_str(),
            "days": days,
            "timezone": tz.to_string(),
            "hoursWithBaseline": slots_json.len(),
            "slots": slots_json,
            "chartShown": !points.is_empty(),
        });

        if points.is_empty() {
            return Ok(ToolOutput::data(summary));
        }

        let unit = match metric {
            HourlyMetric::BytesOut | HourlyMetric::BytesIn => AiChartUnit::Bytes,
            HourlyMetric::NewConns | HourlyMetric::DroppedConns => AiChartUnit::Generic,
        };
        let chart = AiChart {
            title: format!("Padrão horário ({}) — {}", metric.label_pt(), target.name),
            subtitle: Some(format!(
                "mediana dos últimos {days} dias ({})",
                day_kind.as_str()
            )),
            unit,
            x_axis: AiChartAxis::Label,
            series: vec![AiChartSeries {
                id: "firewall-hourly-median".into(),
                label: "Mediana histórica".into(),
                points,
            }],
            avg_value: None,
        };

        Ok(ToolOutput::with_chart(summary, chart))
    }
}

/// Retorna o offset local atual da instância (ex.: `-03:00` em `America/Fortaleza`),
/// evitando deslocar a janela noturna `00h–05h` e os buckets horários para UTC.
#[must_use]
pub fn local_fixed_offset() -> FixedOffset {
    Local::now().offset().fix()
}

/// Classifica os bytes de uma linha de tráfego em `(bytes_in, bytes_out)`.
///
/// `output`, `egress` e `forward` (usado pelo rollup do agente Debian e pelo
/// tráfego LAN→WAN de roteadores OpenWrt/MikroTik) alimentam `bytes_out` para
/// que detecção de exfiltração noturna e baseline de saída não fiquem zerados.
#[must_use]
pub fn classify_direction_bytes(direction: &str, bytes: u64) -> (u64, u64) {
    if direction.eq_ignore_ascii_case("output")
        || direction.eq_ignore_ascii_case("egress")
        || direction.eq_ignore_ascii_case("forward")
    {
        (0, bytes)
    } else {
        (bytes, 0)
    }
}

/// Agrega linhas de `firewall_traffic_hourly` (que são por `zone_id` + `direction`)
/// num vetor consolidado por `hour_bucket` para a baseline horária.
#[must_use]
pub fn aggregate_hourly_rows(rows: &[firewall_traffic_hourly::Model]) -> Vec<HourlyBucketSample> {
    let mut by_hour: std::collections::BTreeMap<chrono::DateTime<Utc>, HourlyBucketSample> =
        std::collections::BTreeMap::new();
    for row in rows {
        let ts = row.hour_bucket.with_timezone(&Utc);
        let entry = by_hour.entry(ts).or_insert(HourlyBucketSample {
            bucket_utc: ts,
            bytes_in: 0,
            bytes_out: 0,
            new_conns: 0,
            dropped_conns: 0,
        });
        let bytes = u64::try_from(row.allowed_bytes).unwrap_or(0);
        let (in_b, out_b) = classify_direction_bytes(&row.direction, bytes);
        entry.bytes_in = entry.bytes_in.saturating_add(in_b);
        entry.bytes_out = entry.bytes_out.saturating_add(out_b);
        entry.new_conns = entry
            .new_conns
            .saturating_add(u64::try_from(row.new_conns).unwrap_or(0));
        let dropped = u64::try_from(row.blocked_packets).unwrap_or(0)
            + u64::try_from(row.rejected_packets).unwrap_or(0);
        entry.dropped_conns = entry.dropped_conns.saturating_add(dropped);
    }
    by_hour.into_values().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detection_tools_have_expected_metadata_and_external_text() {
        let tools = detection_ai_tools();
        assert_eq!(tools.len(), 2);
        let names: Vec<&str> = tools.iter().map(|t| t.name()).collect();
        assert_eq!(
            names,
            vec!["get_firewall_threats", "get_firewall_hourly_pattern"]
        );
        for tool in &tools {
            assert_eq!(tool.area(), Area::Core);
            assert_eq!(tool.group(), ToolGroup::Firewall);
            assert_eq!(tool.kind(), ToolKind::Passive);
            assert!(
                tool.external_text(),
                "tool {} deve marcar external_text = true",
                tool.name()
            );
        }
    }

    #[test]
    fn aggregate_hourly_rows_merges_directions_per_hour() {
        let t0 = chrono::DateTime::parse_from_rfc3339("2026-12-01T10:00:00Z").unwrap();
        let rows = vec![
            firewall_traffic_hourly::Model {
                id: 1,
                target_id: 1,
                hour_bucket: t0,
                zone_id: "wan".into(),
                direction: "input".into(),
                allowed_bytes: 1_000,
                allowed_packets: 10,
                blocked_packets: 3,
                rejected_packets: 2,
                new_conns: 5,
                active_conns_max: 20,
                syn_packets: 12,
                conntrack_usage_pct_max: 4.0,
                sample_minutes: 60,
                created_at: t0,
            },
            firewall_traffic_hourly::Model {
                id: 2,
                target_id: 1,
                hour_bucket: t0,
                zone_id: "lan".into(),
                direction: "output".into(),
                allowed_bytes: 2_500,
                allowed_packets: 20,
                blocked_packets: 1,
                rejected_packets: 0,
                new_conns: 8,
                active_conns_max: 25,
                syn_packets: 18,
                conntrack_usage_pct_max: 5.0,
                sample_minutes: 60,
                created_at: t0,
            },
        ];
        let agg = aggregate_hourly_rows(&rows);
        assert_eq!(agg.len(), 1);
        assert_eq!(agg[0].bytes_in, 1_000);
        assert_eq!(agg[0].bytes_out, 2_500);
        assert_eq!(agg[0].new_conns, 13);
        assert_eq!(agg[0].dropped_conns, 6);
    }
}
