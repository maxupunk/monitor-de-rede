//! Serviços de consulta HTTP sob demanda de tráfego (não-live, `AGENTS.md §9`).
//!
//! Expostos para `@orquestracao` conectar nas rotas `/api/firewall/targets/{id}/traffic/*`:
//! - `history` (`GET .../traffic/history?from=&to=&granularity=1m|1h`)
//! - `top` (`GET .../traffic/top?by=talkers|ports|blocked|rules`)
//! - `connections` (`GET .../traffic/connections?page=&limit=&zone=&verdict=&ip=&port=`)
//! - `rule_hits` (`GET .../traffic/rule-hits?days=14`)

use std::collections::HashMap;

use chrono::{DateTime, Duration, Utc};
use netmonitor_core::{
    models::_entities::{firewall_rule_hits_1m, firewall_traffic_1m, firewall_traffic_hourly},
    shared::{
        errors::AppResult,
        pagination::{normalize_limit, normalize_page, PaginatedResponse, PaginationMeta},
    },
};
use sea_orm::{ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, QueryOrder};
use serde::Deserialize;

use super::{
    memory::FirewallTrafficMemory,
    model::{
        RuleHitSummaryDto, TrafficFlowDto, TrafficHistoryResponse, TrafficSeriesPointDto,
        TrafficTopEntryDto, TrafficTopResponse,
    },
};

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryQuery {
    pub from: Option<DateTime<Utc>>,
    pub to: Option<DateTime<Utc>>,
    /// `"1m"` (padrão) ou `"1h"`.
    pub granularity: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TopQuery {
    /// `"talkers"` (padrão), `"ports"`, `"blocked"` ou `"rules"`.
    pub by: Option<String>,
    pub limit: Option<usize>,
    pub days: Option<i64>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionsQuery {
    pub page: Option<u64>,
    pub limit: Option<u64>,
    pub zone: Option<String>,
    pub verdict: Option<String>,
    pub ip: Option<String>,
    pub port: Option<u16>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleHitsQuery {
    pub days: Option<i64>,
}

/// `GET /api/firewall/targets/{id}/traffic/history`
pub async fn history<C: ConnectionTrait>(
    db: &C,
    target_id: i64,
    query: HistoryQuery,
    now: DateTime<Utc>,
) -> AppResult<TrafficHistoryResponse> {
    let granularity = match query.granularity.as_deref() {
        Some("1h") => "1h",
        _ => "1m",
    };
    let to = query.to.unwrap_or(now);
    let default_span = if granularity == "1h" {
        Duration::days(7)
    } else {
        Duration::hours(6)
    };
    let from = query.from.unwrap_or_else(|| to - default_span);

    let mut by_ts: HashMap<DateTime<Utc>, (f64, f64, u32)> = HashMap::new();

    if granularity == "1h" {
        let rows = firewall_traffic_hourly::Entity::find()
            .filter(firewall_traffic_hourly::Column::TargetId.eq(target_id))
            .filter(firewall_traffic_hourly::Column::HourBucket.gte(from.fixed_offset()))
            .filter(firewall_traffic_hourly::Column::HourBucket.lte(to.fixed_offset()))
            .order_by_asc(firewall_traffic_hourly::Column::HourBucket)
            .all(db)
            .await?;

        for row in rows {
            let ts = row.hour_bucket.with_timezone(&Utc);
            let secs = f64::from((row.sample_minutes.max(1)) * 60);
            let bps = (row.allowed_bytes.max(0) as f64 * 8.0) / secs;
            let blocked_pps = (row
                .blocked_packets
                .saturating_add(row.rejected_packets)
                .max(0) as f64)
                / secs;
            let conns = u32::try_from(row.active_conns_max.max(0)).unwrap_or(0);
            let entry = by_ts.entry(ts).or_insert((0.0, 0.0, 0));
            entry.0 += bps;
            entry.1 += blocked_pps;
            entry.2 = entry.2.max(conns);
        }
    } else {
        let rows = firewall_traffic_1m::Entity::find()
            .filter(firewall_traffic_1m::Column::TargetId.eq(target_id))
            .filter(firewall_traffic_1m::Column::BucketAt.gte(from.fixed_offset()))
            .filter(firewall_traffic_1m::Column::BucketAt.lte(to.fixed_offset()))
            .order_by_asc(firewall_traffic_1m::Column::BucketAt)
            .all(db)
            .await?;

        for row in rows {
            let ts = row.bucket_at.with_timezone(&Utc);
            let bps = (row.allowed_bytes.max(0) as f64 * 8.0) / 60.0;
            let blocked_pps = (row
                .blocked_packets
                .saturating_add(row.rejected_packets)
                .max(0) as f64)
                / 60.0;
            let conns = u32::try_from(row.active_conns_max.max(0)).unwrap_or(0);
            let entry = by_ts.entry(ts).or_insert((0.0, 0.0, 0));
            entry.0 += bps;
            entry.1 += blocked_pps;
            entry.2 = entry.2.max(conns);
        }
    }

    let mut ordered: Vec<(DateTime<Utc>, (f64, f64, u32))> = by_ts.into_iter().collect();
    ordered.sort_by_key(|(ts, _)| *ts);

    let points = ordered
        .into_iter()
        .map(|(ts, (bps, blocked_pps, conns))| TrafficSeriesPointDto {
            ts: ts.to_rfc3339(),
            allowed_bps: (bps * 100.0).round() / 100.0,
            blocked_pps: (blocked_pps * 100.0).round() / 100.0,
            active_conns: conns,
        })
        .collect();

    Ok(TrafficHistoryResponse {
        target_id,
        granularity: granularity.to_string(),
        points,
    })
}

/// `GET /api/firewall/targets/{id}/traffic/top`
pub async fn top<C: ConnectionTrait>(
    db: &C,
    memory: &FirewallTrafficMemory,
    target_id: i64,
    query: TopQuery,
    now: DateTime<Utc>,
) -> AppResult<TrafficTopResponse> {
    let by = match query.by.as_deref() {
        Some("ports") => "ports",
        Some("blocked") => "blocked",
        Some("rules") => "rules",
        _ => "talkers",
    };
    let limit = query.limit.unwrap_or(20).clamp(1, 100);

    let items = if by == "rules" {
        let hits = rule_hits_with_memory(
            db,
            Some(memory),
            target_id,
            RuleHitsQuery { days: query.days },
            now,
        )
        .await?;
        hits.into_iter()
            .take(limit)
            .map(|h| TrafficTopEntryDto {
                key: h.rule_id.clone(),
                label: h.rule_id,
                bytes: h.bytes,
                bps: 0.0,
                packets: h.packets,
                blocked_hits: 0,
                conns: 0,
                country: None,
                asn: None,
                asn_org: None,
            })
            .collect()
    } else {
        memory.top_entries(target_id, by, limit)
    };

    Ok(TrafficTopResponse {
        target_id,
        by: by.to_string(),
        items,
    })
}

/// `GET /api/firewall/targets/{id}/traffic/connections`
/// Paginação em memória sobre os até `2_000` fluxos atuais (`FirewallTrafficMemory`).
#[must_use]
pub fn connections(
    memory: &FirewallTrafficMemory,
    target_id: i64,
    query: &ConnectionsQuery,
) -> PaginatedResponse<TrafficFlowDto> {
    let page = normalize_page(query.page);
    let per_page = normalize_limit(query.limit);
    let zone_filter = query
        .zone
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let verdict_filter = query
        .verdict
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let ip_filter = query.ip.as_deref().map(str::trim).filter(|s| !s.is_empty());

    let filtered: Vec<TrafficFlowDto> = memory
        .list_connections(target_id)
        .into_iter()
        .filter(|f| {
            if let Some(z) = zone_filter {
                let matches_src = f
                    .src_zone
                    .as_deref()
                    .is_some_and(|s| s.eq_ignore_ascii_case(z));
                let matches_dst = f
                    .dst_zone
                    .as_deref()
                    .is_some_and(|s| s.eq_ignore_ascii_case(z));
                if !matches_src && !matches_dst {
                    return false;
                }
            }
            if let Some(v) = verdict_filter {
                let matches_verdict = if v.eq_ignore_ascii_case("blocked") {
                    f.verdict.is_blocked()
                } else if v.eq_ignore_ascii_case("allowed") {
                    !f.verdict.is_blocked()
                } else {
                    f.verdict.as_str().eq_ignore_ascii_case(v)
                };
                if !matches_verdict {
                    return false;
                }
            }
            if let Some(ip) = ip_filter {
                if !f.src_ip.contains(ip)
                    && !f.dst_ip.contains(ip)
                    && !f.nat_target.as_deref().is_some_and(|n| n.contains(ip))
                {
                    return false;
                }
            }
            if let Some(port) = query.port {
                if f.dst_port != Some(port) {
                    return false;
                }
            }
            true
        })
        .collect();

    let total = filtered.len() as u64;
    let start = ((page - 1) * per_page) as usize;
    let data = if start >= filtered.len() {
        Vec::new()
    } else {
        filtered
            .into_iter()
            .skip(start)
            .take(per_page as usize)
            .collect()
    };

    PaginatedResponse {
        data,
        meta: PaginationMeta::new(total, per_page, page),
    }
}

/// `GET /api/firewall/targets/{id}/traffic/rule-hits`
pub async fn rule_hits<C: ConnectionTrait>(
    db: &C,
    target_id: i64,
    query: RuleHitsQuery,
    now: DateTime<Utc>,
) -> AppResult<Vec<RuleHitSummaryDto>> {
    rule_hits_with_memory(db, None, target_id, query, now).await
}

/// Variante de [`rule_hits`] que normaliza `rule8 -> UUID` usando o índice em
/// memória (RF-02), mesclando eventuais linhas legadas já persistidas no banco.
pub async fn rule_hits_with_memory<C: ConnectionTrait>(
    db: &C,
    memory: Option<&FirewallTrafficMemory>,
    target_id: i64,
    query: RuleHitsQuery,
    now: DateTime<Utc>,
) -> AppResult<Vec<RuleHitSummaryDto>> {
    let days = query.days.unwrap_or(14).clamp(1, 90);
    let cutoff = (now - Duration::days(days)).fixed_offset();

    let rows = firewall_rule_hits_1m::Entity::find()
        .filter(firewall_rule_hits_1m::Column::TargetId.eq(target_id))
        .filter(firewall_rule_hits_1m::Column::BucketAt.gte(cutoff))
        .all(db)
        .await?;

    let mut acc: HashMap<String, (u64, u64, DateTime<Utc>)> = HashMap::new();
    for row in rows {
        let ts = row.bucket_at.with_timezone(&Utc);
        let packets = u64::try_from(row.packets.max(0)).unwrap_or(0);
        let bytes = u64::try_from(row.bytes.max(0)).unwrap_or(0);
        let resolved_id = memory.map_or(row.rule_id.clone(), |mem| {
            mem.resolve_rule_id(target_id, &row.rule_id)
        });
        acc.entry(resolved_id)
            .and_modify(|(p, b, last)| {
                *p = p.saturating_add(packets);
                *b = b.saturating_add(bytes);
                if ts > *last {
                    *last = ts;
                }
            })
            .or_insert((packets, bytes, ts));
    }

    let mut out: Vec<RuleHitSummaryDto> = acc
        .into_iter()
        .map(|(rule_id, (packets, bytes, last))| RuleHitSummaryDto {
            rule_id,
            packets,
            bytes,
            last_hit_at: Some(last.to_rfc3339()),
        })
        .collect();
    out.sort_by(|a, b| {
        b.packets
            .cmp(&a.packets)
            .then_with(|| b.bytes.cmp(&a.bytes))
    });
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        model::{CanonicalRuleset, DriverKind},
        traffic::{
            geoip::GeoIpEnricher,
            model::{NormalizedFlowDelta, TrafficVerdict},
        },
    };

    #[test]
    fn connections_filtra_verdict_blocked_para_drop_e_reject() {
        let now = Utc::now();
        let mem = FirewallTrafficMemory::new();
        let geo = GeoIpEnricher::new(std::env::temp_dir(), false);
        mem.upsert_target(
            1,
            "gw".into(),
            DriverKind::DebianNftables,
            None,
            Some(10),
            vec!["198.51.100.1".parse().unwrap()],
            &CanonicalRuleset::default(),
        );

        let mk = |dst_port: u16, verdict: TrafficVerdict| NormalizedFlowDelta {
            target_id: 1,
            observed_at: now,
            src_ip: "203.0.113.5".parse().unwrap(),
            dst_ip: "198.51.100.1".parse().unwrap(),
            src_port: Some(40000 + dst_port),
            dst_port: Some(dst_port),
            proto: "tcp".into(),
            in_iface: None,
            out_iface: None,
            verdict,
            nat_target: None,
            rule_id: None,
            delta_bytes_out: 1_000,
            delta_bytes_in: 0,
            delta_packets_out: 5,
            delta_packets_in: 0,
            conns: 1,
            is_new: true,
            is_short: false,
            blocked_hits: if verdict.is_blocked() { 5 } else { 0 },
            tcp_state: None,
        };

        mem.record_deltas(
            1,
            &[
                mk(22, TrafficVerdict::Drop),
                mk(23, TrafficVerdict::Reject),
                mk(443, TrafficVerdict::Allow),
                mk(8080, TrafficVerdict::Nat),
            ],
            &geo,
        );

        let blocked = connections(
            &mem,
            1,
            &ConnectionsQuery {
                verdict: Some("blocked".into()),
                ..Default::default()
            },
        );
        assert_eq!(blocked.data.len(), 2);
        assert!(blocked.data.iter().all(|f| f.verdict.is_blocked()));

        let only_drop = connections(
            &mem,
            1,
            &ConnectionsQuery {
                verdict: Some("drop".into()),
                ..Default::default()
            },
        );
        assert_eq!(only_drop.data.len(), 1);
        assert_eq!(only_drop.data[0].verdict, TrafficVerdict::Drop);

        let allowed = connections(
            &mem,
            1,
            &ConnectionsQuery {
                verdict: Some("allowed".into()),
                ..Default::default()
            },
        );
        assert_eq!(allowed.data.len(), 2);
        assert!(allowed.data.iter().all(|f| !f.verdict.is_blocked()));
    }

    #[test]
    fn rf02_resolve_rule_hits_converte_prefixo_openwrt_8hex_para_uuid() {
        let mem = FirewallTrafficMemory::new();
        let rule_uuid = uuid::Uuid::parse_str("44444444-4444-4444-8444-444444444404").unwrap();
        let mut ruleset = CanonicalRuleset::default();
        ruleset.rules.push(crate::model::FirewallRule {
            id: rule_uuid,
            name: "Regra teste".into(),
            description: None,
            enabled: true,
            priority: 100,
            direction: crate::model::RuleDirection::Input,
            family: crate::model::IpFamily::Ipv4,
            src_zone: None,
            dest_zone: None,
            src: crate::model::AddressMatch::default(),
            dest: crate::model::AddressMatch::default(),
            service: crate::model::ServiceMatch::default(),
            action: crate::model::RuleAction::Accept,
            rate_limit: None,
            log: crate::model::LogOptions::default(),
            schedule: None,
            expires_at: None,
            origin: crate::model::RuleOrigin::Manual,
            counter_enabled: true,
        });
        mem.upsert_target(
            1,
            "gw-openwrt".into(),
            DriverKind::OpenwrtFw4,
            None,
            Some(1),
            vec![],
            &ruleset,
        );

        let resolved = mem.resolve_rule_hits(
            1,
            vec![crate::traffic::model::RuleHitDelta {
                rule_id: "44444444".into(),
                delta_packets: 280,
                delta_bytes: 16_800,
            }],
        );
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].rule_id, rule_uuid.to_string());
        assert_eq!(resolved[0].delta_packets, 280);
    }
}
