//! Coletor SSH compartilhado para roteadores OpenWrt (`fw4`) e MikroTik (`RouterOS`).
//!
//! - Toda E/S passa por `netmonitor_core::devices::access::DeviceAccess::exec_ssh`
//!   em modo `DeviceSshMode::BackgroundKeyOnly` (ADR 016 — chave dedicada `ed25519`
//!   + TOFU, sem senha no banco e sem agente extra nos roteadores).
//! - Roda **apenas no líder** (`LeaderRole::Scheduler`) evitando chamadas SSH
//!   duplicadas em instalações multi-instância (ADR 025).
//! - Proteção anti-sobreposição por alvo (`in_flight: HashSet<i64>`), `head -n 4096`
//!   no OpenWrt e conferência de `MIKROTIK_SSH_CT_LIMIT = 2_000` no MikroTik.

use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
};

use chrono::{DateTime, Utc};
use loco_rs::app::AppContext;
use netmonitor_core::{
    devices::access::{self, DeviceSshMode},
    models::_entities::firewall_targets,
    shared::errors::AppResult,
};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};

use crate::model::DriverKind;

use super::{
    aggregator::TRAFFIC_FLOW_ACTIVE_TTL_SECS,
    conntrack_parser::{parse_conntrack_meta, parse_conntrack_table},
    geoip::GeoIpEnricher,
    memory::{FirewallTrafficMemory, TargetMetaUpdate},
    mikrotik_parser::{
        parse_routeros_connections, parse_routeros_ct_meta, parse_routeros_dynamic_address_list,
        parse_routeros_rule_counters, MIKROTIK_CONNECTIONS_COMMAND, MIKROTIK_COUNTERS_COMMAND,
        MIKROTIK_SSH_CT_LIMIT,
    },
    model::{DynamicAddressListHit, RuleHitDelta, TrafficSourceKind},
    nft_counters::parse_nft_json_counters,
    pipeline::FirewallTrafficConsumers,
    store,
};

const OPENWRT_LIVE_TIMEOUT_MS: u64 = 4_000;
const OPENWRT_BG_TIMEOUT_MS: u64 = 8_000;
const MIKROTIK_LIVE_TIMEOUT_MS: u64 = 4_000;
const MIKROTIK_BG_TIMEOUT_MS: u64 = 8_000;
const OPENWRT_MAX_CT_LINES: usize = 4_096;

/// Comando POSIX estritamente somente-leitura para OpenWrt `fw4`.
pub const OPENWRT_TRAFFIC_COMMAND: &str = concat!(
    "printf '===CT_META===\\n'; ",
    "cat /proc/sys/net/netfilter/nf_conntrack_count ",
    "/proc/sys/net/netfilter/nf_conntrack_max ",
    "/proc/sys/net/netfilter/nf_conntrack_acct 2>/dev/null; ",
    "printf '===CT===\\n'; ",
    "head -n 4096 /proc/net/nf_conntrack 2>/dev/null; ",
    "printf '===NFT===\\n'; ",
    "nft -j list table inet fw4 2>/dev/null"
);

/// Resultado de uma leitura remota bem-sucedida de um roteador.
#[derive(Debug, Clone)]
pub struct RemotePollOutcome {
    pub target_id: i64,
    pub rule_hits: Vec<RuleHitDelta>,
    pub dynamic_address_list_hits: Vec<DynamicAddressListHit>,
}

/// Guarda de concorrência por alvo: impede duas coletas SSH simultâneas no
/// mesmo roteador (análogo ao `LiveStep::Busy` de `network-wifi/src/live.rs`).
#[derive(Clone, Default)]
pub struct InFlightGuard {
    active: Arc<Mutex<HashSet<i64>>>,
}

impl InFlightGuard {
    pub fn try_acquire(&self, target_id: i64) -> Option<TargetLock> {
        let mut set = self
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if set.insert(target_id) {
            Some(TargetLock {
                target_id,
                active: Arc::clone(&self.active),
            })
        } else {
            None
        }
    }
}

pub struct TargetLock {
    target_id: i64,
    active: Arc<Mutex<HashSet<i64>>>,
}

impl Drop for TargetLock {
    fn drop(&mut self) {
        if let Ok(mut set) = self.active.lock() {
            set.remove(&self.target_id);
        }
    }
}

/// Coleta todos os alvos OpenWrt e MikroTik habilitados.
/// - `live = true`: timeout curto (4 s), janela de 5 s, publica SSE se houver assinante.
/// - `live = false`: rotina 24/7 no líder (60 s), grava `firewall_traffic_1m` e `firewall_rule_hits_1m`.
pub async fn poll_all_remote_targets(
    ctx: &AppContext,
    memory: &FirewallTrafficMemory,
    geoip: &GeoIpEnricher,
    consumers: &FirewallTrafficConsumers,
    in_flight: &InFlightGuard,
    live: bool,
    now: DateTime<Utc>,
) -> AppResult<Vec<RemotePollOutcome>> {
    let Some(device_access) = access::from_context(ctx) else {
        return Ok(Vec::new());
    };

    let targets = firewall_targets::Entity::find()
        .filter(firewall_targets::Column::Enabled.eq(true))
        .all(&ctx.db)
        .await?;

    let mut outcomes = Vec::new();
    for target in targets {
        let Some(device_id) = target.device_id else {
            continue;
        };
        let driver = match target.driver_kind.as_str() {
            "openwrt_fw4" => DriverKind::OpenwrtFw4,
            "mikrotik_routeros" => DriverKind::MikrotikRouterOs,
            _ => continue,
        };
        let Some(_lock) = in_flight.try_acquire(target.id) else {
            continue;
        };

        let result = match driver {
            DriverKind::OpenwrtFw4 => {
                poll_openwrt_one(
                    ctx,
                    device_access.as_ref(),
                    target.id,
                    device_id,
                    memory,
                    geoip,
                    live,
                    now,
                )
                .await
            }
            DriverKind::MikrotikRouterOs => {
                poll_mikrotik_one(
                    ctx,
                    device_access.as_ref(),
                    target.id,
                    device_id,
                    memory,
                    geoip,
                    live,
                    now,
                )
                .await
            }
            DriverKind::DebianNftables => continue,
        };

        match result {
            Ok(outcome) => {
                let window_secs = if live { 5 } else { 60 };
                let source_kind = if live {
                    TrafficSourceKind::Live
                } else {
                    TrafficSourceKind::Rollup1m
                };
                if let Some(summary) = memory.build_detection_summary(
                    target.id,
                    now,
                    window_secs,
                    source_kind,
                    outcome.rule_hits.clone(),
                    outcome.dynamic_address_list_hits.clone(),
                ) {
                    if !live {
                        let _ = store::save_traffic_1m(
                            &ctx.db,
                            target.id,
                            now,
                            &summary.zone_counters,
                            now,
                        )
                        .await;
                        let _ = store::save_rule_hits_1m(
                            &ctx.db,
                            target.id,
                            now,
                            &outcome.rule_hits,
                            now,
                        )
                        .await;
                    }
                    consumers.dispatch_window(&summary).await;
                }
                outcomes.push(outcome);
            }
            Err(err) => {
                tracing::debug!(
                    target_id = target.id,
                    device_id,
                    %err,
                    "coleta SSH de tráfego falhou (alvo offline ou sem chave dedicada)"
                );
            }
        }
    }

    Ok(outcomes)
}

#[allow(clippy::too_many_arguments)]
async fn poll_openwrt_one(
    ctx: &AppContext,
    device_access: &dyn access::DeviceAccess,
    target_id: i64,
    device_id: i64,
    memory: &FirewallTrafficMemory,
    geoip: &GeoIpEnricher,
    live: bool,
    now: DateTime<Utc>,
) -> AppResult<RemotePollOutcome> {
    let timeout_ms = if live {
        OPENWRT_LIVE_TIMEOUT_MS
    } else {
        OPENWRT_BG_TIMEOUT_MS
    };
    let output = device_access
        .exec_ssh(
            ctx,
            device_id,
            OPENWRT_TRAFFIC_COMMAND,
            timeout_ms,
            DeviceSshMode::BackgroundKeyOnly,
        )
        .await?;

    let (meta_sec, ct_sec, nft_sec) = split_openwrt_sections(&output.stdout);
    let meta = parse_conntrack_meta(meta_sec);
    let entries = parse_conntrack_table(ct_sec, OPENWRT_MAX_CT_LINES);
    let (deltas, detected_acct) = memory
        .with_conntrack_prev(target_id, |prev| prev.diff(target_id, now, &entries))
        .unwrap_or_default();

    let nft_counters = parse_nft_json_counters(nft_sec);
    let raw_rule_hits = memory
        .with_counter_prev(target_id, |prev| prev.diff(&nft_counters))
        .unwrap_or_default();
    // RF-02: resolve prefixos curtos de 8 hex (`!fw4: nm:<rule8>`) para o UUID completo da regra.
    let rule_hits = memory.resolve_rule_hits(target_id, raw_rule_hits);
    let fallback_bytes: u64 = rule_hits.iter().map(|r| r.delta_bytes).sum();
    let dt = if live { 5.0 } else { 60.0 };
    let fallback_bps = (fallback_bytes > 0).then(|| (fallback_bytes as f64 * 8.0) / dt);

    memory.record_deltas(target_id, &deltas, geoip);
    memory.update_target_meta(
        target_id,
        TargetMetaUpdate {
            conntrack_accounting: Some(meta.accounting_enabled || detected_acct),
            active_conns: Some(meta.active_conns),
            conntrack_usage_pct: Some(meta.usage_pct()),
            fallback_allowed_bps: fallback_bps,
            ..Default::default()
        },
    );

    Ok(RemotePollOutcome {
        target_id,
        rule_hits,
        dynamic_address_list_hits: Vec::new(),
    })
}

#[allow(clippy::too_many_arguments)]
async fn poll_mikrotik_one(
    ctx: &AppContext,
    device_access: &dyn access::DeviceAccess,
    target_id: i64,
    device_id: i64,
    memory: &FirewallTrafficMemory,
    geoip: &GeoIpEnricher,
    live: bool,
    now: DateTime<Utc>,
) -> AppResult<RemotePollOutcome> {
    let timeout_ms = if live {
        MIKROTIK_LIVE_TIMEOUT_MS
    } else {
        MIKROTIK_BG_TIMEOUT_MS
    };
    let counters_out = device_access
        .exec_ssh(
            ctx,
            device_id,
            MIKROTIK_COUNTERS_COMMAND,
            timeout_ms,
            DeviceSshMode::BackgroundKeyOnly,
        )
        .await?;

    let (meta_sec, filter_sec, nat_sec, addrlist_sec) =
        split_mikrotik_sections(&counters_out.stdout);
    let meta = parse_routeros_ct_meta(meta_sec);
    let (mut counters, fasttrack) = parse_routeros_rule_counters(filter_sec);
    let (nat_counters, nat_ft) = parse_routeros_rule_counters(nat_sec);
    counters.extend(nat_counters);
    let dynamic_hits = parse_routeros_dynamic_address_list(addrlist_sec);

    let raw_rule_hits = memory
        .with_counter_prev(target_id, |prev| prev.diff(&counters))
        .unwrap_or_default();
    let rule_hits = memory.resolve_rule_hits(target_id, raw_rule_hits);
    let fallback_bytes: u64 = rule_hits.iter().map(|r| r.delta_bytes).sum();
    let dt = if live { 5.0 } else { 60.0 };
    let fallback_bps = (fallback_bytes > 0).then(|| (fallback_bytes as f64 * 8.0) / dt);

    // No modo live, lê `/ip/firewall/connection` apenas quando NetFlow/IPFIX não
    // está ativo no alvo e `active_conns <= MIKROTIK_SSH_CT_LIMIT`.
    let traffic_flow_active =
        memory.has_recent_traffic_flow(target_id, now, TRAFFIC_FLOW_ACTIVE_TTL_SECS);
    if live && !traffic_flow_active && meta.active_conns <= MIKROTIK_SSH_CT_LIMIT {
        if let Ok(conn_out) = device_access
            .exec_ssh(
                ctx,
                device_id,
                MIKROTIK_CONNECTIONS_COMMAND,
                timeout_ms,
                DeviceSshMode::BackgroundKeyOnly,
            )
            .await
        {
            let conns =
                parse_routeros_connections(&conn_out.stdout, MIKROTIK_SSH_CT_LIMIT as usize);
            let deltas = memory
                .with_mikrotik_prev(target_id, |prev| prev.diff(target_id, now, &conns))
                .unwrap_or_default();
            memory.record_deltas(target_id, &deltas, geoip);
        }
    }

    memory.update_target_meta(
        target_id,
        TargetMetaUpdate {
            conntrack_accounting: Some(true),
            fasttrack_active: Some(fasttrack || nat_ft),
            active_conns: Some(meta.active_conns),
            conntrack_usage_pct: Some(meta.usage_pct()),
            fallback_allowed_bps: fallback_bps,
            ..Default::default()
        },
    );

    Ok(RemotePollOutcome {
        target_id,
        rule_hits,
        dynamic_address_list_hits: dynamic_hits,
    })
}

fn split_openwrt_sections(stdout: &str) -> (&str, &str, &str) {
    let after_meta = stdout
        .split_once("===CT_META===")
        .map_or("", |(_, rest)| rest);
    let (meta, after_ct) = after_meta
        .split_once("===CT===")
        .unwrap_or((after_meta, ""));
    let (ct, nft) = after_ct.split_once("===NFT===").unwrap_or((after_ct, ""));
    (meta, ct, nft)
}

fn split_mikrotik_sections(stdout: &str) -> (&str, &str, &str, &str) {
    let after_meta = stdout
        .split_once("===CT_META===")
        .map_or("", |(_, rest)| rest);
    let (meta, after_filter) = after_meta
        .split_once("===FILTER===")
        .unwrap_or((after_meta, ""));
    let (filter, after_nat) = after_filter
        .split_once("===NAT===")
        .unwrap_or((after_filter, ""));
    let (nat, addrlist) = after_nat
        .split_once("===ADDRLIST===")
        .unwrap_or((after_nat, ""));
    (meta, filter, nat, addrlist)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn in_flight_guard_impede_sobreposicao_no_mesmo_alvo() {
        let guard = InFlightGuard::default();
        let l1 = guard.try_acquire(10);
        assert!(l1.is_some());
        assert!(guard.try_acquire(10).is_none());
        assert!(guard.try_acquire(11).is_some());
        drop(l1);
        assert!(guard.try_acquire(10).is_some());
    }
}
