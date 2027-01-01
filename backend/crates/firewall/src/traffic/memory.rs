//! Memória em processo do subsistema de tráfego (`FirewallTrafficMemory`).
//!
//! Implementa [`IdKeyedMemory`] (ADR 028) para compor a `FirewallMemory` única
//! do crate (`FirewallMemory::attach`), zerando todos os mapas chaveados por
//! `target_id`/`device_id`/`probe_id` em `truncate` ou restauração de backup.

use std::{
    collections::{HashMap, HashSet},
    net::IpAddr,
    sync::{Arc, RwLock},
};

use chrono::{DateTime, Utc};
use netmonitor_core::memory::IdKeyedMemory;

use crate::model::{CanonicalRuleset, DriverKind};

use super::{
    aggregator::TargetTrafficAggregator,
    conntrack_parser::ConntrackPrevState,
    enrich::{DeviceHint, TargetEnrichmentIndex},
    geoip::GeoIpEnricher,
    mikrotik_parser::RouterOsConnPrevState,
    model::{
        DynamicAddressListHit, FirewallDropEvent, FlowWindowSummary, NormalizedFlowDelta,
        RuleHitDelta, TrafficFlowDto, TrafficFrameDto, TrafficSnapshotDto, TrafficSourceKind,
        TrafficTopEntryDto,
    },
    nft_counters::RuleCounterPrevState,
};

#[derive(Default)]
struct MemoryInner {
    aggregators: HashMap<i64, TargetTrafficAggregator>,
    indices: HashMap<i64, TargetEnrichmentIndex>,
    device_to_target: HashMap<i64, i64>,
    probe_to_target: HashMap<i64, i64>,
    exporter_ip_to_target: HashMap<IpAddr, i64>,
    inventory: HashMap<IpAddr, DeviceHint>,
    conntrack_prev: HashMap<i64, ConntrackPrevState>,
    mikrotik_prev: HashMap<i64, RouterOsConnPrevState>,
    counter_prev: HashMap<i64, RuleCounterPrevState>,
}

/// Atualização parcial de metadados de capacidade/conntrack de um alvo.
#[derive(Debug, Clone, Default)]
pub struct TargetMetaUpdate {
    pub conntrack_accounting: Option<bool>,
    pub traffic_flow: Option<bool>,
    pub fasttrack_active: Option<bool>,
    pub nlbwmon: Option<bool>,
    pub active_conns: Option<u32>,
    pub conntrack_usage_pct: Option<f32>,
    pub fallback_allowed_bps: Option<f64>,
}

/// Estado compartilhado em memória do subsistema de tráfego (sem `static`).
#[derive(Clone, Default)]
pub struct FirewallTrafficMemory {
    inner: Arc<RwLock<MemoryInner>>,
}

impl FirewallTrafficMemory {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registra ou atualiza os metadados de um alvo e seus índices de lookup.
    #[allow(clippy::too_many_arguments)]
    pub fn upsert_target(
        &self,
        target_id: i64,
        target_name: String,
        driver_kind: DriverKind,
        device_id: Option<i64>,
        probe_id: Option<i64>,
        local_ips: Vec<IpAddr>,
        ruleset: &CanonicalRuleset,
    ) {
        let Ok(mut guard) = self.inner.write() else {
            return;
        };
        // Limpa vínculos reversos antigos deste alvo antes de reinserir (#165),
        // evitando entradas obsoletas se IP, device ou probe mudar em runtime.
        guard.device_to_target.retain(|_, tid| *tid != target_id);
        guard.probe_to_target.retain(|_, tid| *tid != target_id);
        guard
            .exporter_ip_to_target
            .retain(|_, tid| *tid != target_id);

        if let Some(did) = device_id {
            guard.device_to_target.insert(did, target_id);
        }
        if let Some(pid) = probe_id {
            guard.probe_to_target.insert(pid, target_id);
        }
        for &ip in &local_ips {
            guard.exporter_ip_to_target.insert(ip, target_id);
        }
        let idx =
            TargetEnrichmentIndex::from_ruleset(target_id, target_name.clone(), local_ips, ruleset);
        guard.indices.insert(target_id, idx);
        guard
            .aggregators
            .entry(target_id)
            .and_modify(|agg| {
                agg.target_name = target_name.clone();
                agg.driver_kind = driver_kind;
            })
            .or_insert_with(|| TargetTrafficAggregator::new(target_id, target_name, driver_kind));
    }

    pub fn remove_target(&self, target_id: i64) {
        let Ok(mut guard) = self.inner.write() else {
            return;
        };
        guard.aggregators.remove(&target_id);
        guard.indices.remove(&target_id);
        guard.conntrack_prev.remove(&target_id);
        guard.mikrotik_prev.remove(&target_id);
        guard.counter_prev.remove(&target_id);
        guard.device_to_target.retain(|_, tid| *tid != target_id);
        guard.probe_to_target.retain(|_, tid| *tid != target_id);
        guard
            .exporter_ip_to_target
            .retain(|_, tid| *tid != target_id);
    }

    /// Remove alvos em memória que não fazem mais parte do conjunto ativo no banco.
    pub fn retain_targets(&self, active_ids: &HashSet<i64>) {
        let Ok(mut guard) = self.inner.write() else {
            return;
        };
        guard.aggregators.retain(|tid, _| active_ids.contains(tid));
        guard.indices.retain(|tid, _| active_ids.contains(tid));
        guard
            .conntrack_prev
            .retain(|tid, _| active_ids.contains(tid));
        guard
            .mikrotik_prev
            .retain(|tid, _| active_ids.contains(tid));
        guard.counter_prev.retain(|tid, _| active_ids.contains(tid));
        guard
            .device_to_target
            .retain(|_, tid| active_ids.contains(tid));
        guard
            .probe_to_target
            .retain(|_, tid| active_ids.contains(tid));
        guard
            .exporter_ip_to_target
            .retain(|_, tid| active_ids.contains(tid));
    }

    pub fn replace_inventory(&self, items: HashMap<IpAddr, DeviceHint>) {
        if let Ok(mut guard) = self.inner.write() {
            guard.inventory = items;
        }
    }

    #[must_use]
    pub fn target_for_device(&self, device_id: i64) -> Option<i64> {
        self.inner
            .read()
            .ok()?
            .device_to_target
            .get(&device_id)
            .copied()
    }

    #[must_use]
    pub fn target_for_probe(&self, probe_id: i64) -> Option<i64> {
        self.inner
            .read()
            .ok()?
            .probe_to_target
            .get(&probe_id)
            .copied()
    }

    #[must_use]
    pub fn target_for_exporter_ip(&self, ip: IpAddr) -> Option<i64> {
        self.inner
            .read()
            .ok()?
            .exporter_ip_to_target
            .get(&ip)
            .copied()
    }

    /// Resolve prefixo curto (`rule8` do OpenWrt `fw4`) para o UUID completo da
    /// regra canônica usando o `TargetEnrichmentIndex` do alvo (RF-02).
    #[must_use]
    pub fn resolve_rule_id(&self, target_id: i64, raw_id: &str) -> String {
        let Ok(guard) = self.inner.read() else {
            return raw_id.to_owned();
        };
        guard
            .indices
            .get(&target_id)
            .and_then(|idx| idx.resolve_rule_id(Some(raw_id)))
            .unwrap_or_else(|| raw_id.to_owned())
    }

    /// Normaliza os `rule_id` de um lote de [`RuleHitDelta`] resolvendo `rule8 -> UUID`
    /// e mesclando deltas que apontam para o mesmo UUID.
    #[must_use]
    pub fn resolve_rule_hits(&self, target_id: i64, hits: Vec<RuleHitDelta>) -> Vec<RuleHitDelta> {
        if hits.is_empty() {
            return hits;
        }
        let Ok(guard) = self.inner.read() else {
            return hits;
        };
        let Some(index) = guard.indices.get(&target_id) else {
            return hits;
        };
        let mut merged: HashMap<String, (u64, u64)> = HashMap::with_capacity(hits.len());
        for hit in hits {
            let resolved = index
                .resolve_rule_id(Some(&hit.rule_id))
                .unwrap_or(hit.rule_id);
            merged
                .entry(resolved)
                .and_modify(|(p, b)| {
                    *p = p.saturating_add(hit.delta_packets);
                    *b = b.saturating_add(hit.delta_bytes);
                })
                .or_insert((hit.delta_packets, hit.delta_bytes));
        }
        merged
            .into_iter()
            .map(|(rule_id, (delta_packets, delta_bytes))| RuleHitDelta {
                rule_id,
                delta_packets,
                delta_bytes,
            })
            .collect()
    }

    /// Registra um drop vindo do syslog no agregador do alvo.
    pub fn record_drop(&self, ev: &FirewallDropEvent, geoip: &GeoIpEnricher) {
        let Ok(mut guard) = self.inner.write() else {
            return;
        };
        let index = guard
            .indices
            .get(&ev.target_id)
            .cloned()
            .unwrap_or_default();
        let inventory = guard.inventory.clone();
        let agg = guard.aggregators.entry(ev.target_id).or_insert_with(|| {
            TargetTrafficAggregator::new(
                ev.target_id,
                format!("Alvo #{}", ev.target_id),
                DriverKind::DebianNftables,
            )
        });
        agg.ingest_drop(ev, &index, &inventory, geoip);
    }

    /// Registra deltas normalizados (conntrack, MikroTik, Traffic Flow ou agente).
    pub fn record_deltas(
        &self,
        target_id: i64,
        deltas: &[NormalizedFlowDelta],
        geoip: &GeoIpEnricher,
    ) {
        let Ok(mut guard) = self.inner.write() else {
            return;
        };
        let index = guard.indices.get(&target_id).cloned().unwrap_or_default();
        let inventory = guard.inventory.clone();
        let agg = guard.aggregators.entry(target_id).or_insert_with(|| {
            TargetTrafficAggregator::new(
                target_id,
                format!("Alvo #{target_id}"),
                DriverKind::DebianNftables,
            )
        });
        agg.ingest_deltas(deltas, &index, &inventory, geoip);
    }

    /// Atualiza metadados de capacidade/conntrack de um alvo.
    pub fn update_target_meta(&self, target_id: i64, update: TargetMetaUpdate) {
        let Ok(mut guard) = self.inner.write() else {
            return;
        };
        let agg = guard.aggregators.entry(target_id).or_insert_with(|| {
            TargetTrafficAggregator::new(
                target_id,
                format!("Alvo #{target_id}"),
                DriverKind::DebianNftables,
            )
        });
        if let Some(v) = update.conntrack_accounting {
            agg.capabilities.conntrack_accounting = v;
        }
        if let Some(v) = update.traffic_flow {
            agg.capabilities.traffic_flow = v;
        }
        if let Some(v) = update.fasttrack_active {
            agg.capabilities.fasttrack_active = v;
        }
        if let Some(v) = update.nlbwmon {
            agg.capabilities.nlbwmon = v;
        }
        if update.active_conns.is_some() {
            agg.active_conns_override = update.active_conns;
        }
        if update.conntrack_usage_pct.is_some() {
            agg.conntrack_usage_pct = update.conntrack_usage_pct;
        }
        if update.fallback_allowed_bps.is_some() {
            agg.fallback_allowed_bps = update.fallback_allowed_bps;
        }
    }

    /// Acessa o estado diferencial de conntrack do alvo.
    pub fn with_conntrack_prev<R>(
        &self,
        target_id: i64,
        f: impl FnOnce(&mut ConntrackPrevState) -> R,
    ) -> Option<R> {
        let mut guard = self.inner.write().ok()?;
        let entry = guard.conntrack_prev.entry(target_id).or_default();
        Some(f(entry))
    }

    /// Acessa o estado diferencial de conexões MikroTik do alvo.
    pub fn with_mikrotik_prev<R>(
        &self,
        target_id: i64,
        f: impl FnOnce(&mut RouterOsConnPrevState) -> R,
    ) -> Option<R> {
        let mut guard = self.inner.write().ok()?;
        let entry = guard.mikrotik_prev.entry(target_id).or_default();
        Some(f(entry))
    }

    /// Acessa o estado diferencial de contadores de regra do alvo.
    pub fn with_counter_prev<R>(
        &self,
        target_id: i64,
        f: impl FnOnce(&mut RuleCounterPrevState) -> R,
    ) -> Option<R> {
        let mut guard = self.inner.write().ok()?;
        let entry = guard.counter_prev.entry(target_id).or_default();
        Some(f(entry))
    }

    /// Marca recebimento recente de NetFlow/IPFIX para este alvo (evita dump
    /// SSH redundante de `/ip/firewall/connection` no MikroTik).
    pub fn mark_traffic_flow_seen(&self, target_id: i64, now: DateTime<Utc>) {
        let Ok(mut guard) = self.inner.write() else {
            return;
        };
        let agg = guard.aggregators.entry(target_id).or_insert_with(|| {
            TargetTrafficAggregator::new(
                target_id,
                format!("Alvo #{target_id}"),
                DriverKind::MikrotikRouterOs,
            )
        });
        agg.mark_traffic_flow_seen(now);
    }

    /// Informa se há pacotes NetFlow/IPFIX recentes (dentro de `ttl_secs`) para
    /// o alvo. Limpa a capability quando expira.
    #[must_use]
    pub fn has_recent_traffic_flow(
        &self,
        target_id: i64,
        now: DateTime<Utc>,
        ttl_secs: i64,
    ) -> bool {
        let Ok(mut guard) = self.inner.write() else {
            return false;
        };
        guard
            .aggregators
            .get_mut(&target_id)
            .is_some_and(|agg| agg.has_recent_traffic_flow(now, ttl_secs))
    }

    /// Constrói `(Option<snapshot>, frame)` SSE para o alvo.
    pub fn build_sse_payloads(
        &self,
        target_id: i64,
        now: DateTime<Utc>,
        geoip_available: bool,
    ) -> Option<(Option<TrafficSnapshotDto>, TrafficFrameDto)> {
        let mut guard = self.inner.write().ok()?;
        let agg = guard.aggregators.get_mut(&target_id)?;
        Some(agg.build_sse_payloads(now, geoip_available))
    }

    /// Constrói [`FlowWindowSummary`] do alvo para entregar aos detectores.
    pub fn build_detection_summary(
        &self,
        target_id: i64,
        now: DateTime<Utc>,
        window_secs: u32,
        source_kind: TrafficSourceKind,
        rule_hits: Vec<RuleHitDelta>,
        dynamic_address_list_hits: Vec<DynamicAddressListHit>,
    ) -> Option<FlowWindowSummary> {
        let guard = self.inner.read().ok()?;
        let agg = guard.aggregators.get(&target_id)?;
        Some(agg.build_detection_summary(
            now,
            window_secs,
            source_kind,
            rule_hits,
            dynamic_address_list_hits,
        ))
    }

    /// Lista todos os fluxos atuais em memória para paginação sob demanda.
    #[must_use]
    pub fn list_connections(&self, target_id: i64) -> Vec<TrafficFlowDto> {
        let now = Utc::now();
        self.inner
            .read()
            .ok()
            .and_then(|g| g.aggregators.get(&target_id).map(|a| a.list_all_flows(now)))
            .unwrap_or_default()
    }

    /// Ranking em memória (15 min) para `GET .../traffic/top`.
    #[must_use]
    pub fn top_entries(&self, target_id: i64, by: &str, limit: usize) -> Vec<TrafficTopEntryDto> {
        self.inner
            .read()
            .ok()
            .and_then(|g| {
                g.aggregators
                    .get(&target_id)
                    .map(|a| a.top_entries(by, limit))
            })
            .unwrap_or_default()
    }
}

impl IdKeyedMemory for FirewallTrafficMemory {
    fn name(&self) -> &'static str {
        "firewall_traffic"
    }

    fn reset(&self) {
        if let Ok(mut guard) = self.inner.write() {
            *guard = MemoryInner::default();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reset_limpa_todos_os_mapas_id_keyed() {
        let mem = FirewallTrafficMemory::new();
        mem.upsert_target(
            10,
            "gw".into(),
            DriverKind::MikrotikRouterOs,
            Some(99),
            None,
            vec!["192.168.88.1".parse().unwrap()],
            &CanonicalRuleset::default(),
        );
        assert_eq!(mem.target_for_device(99), Some(10));
        assert_eq!(
            mem.target_for_exporter_ip("192.168.88.1".parse().unwrap()),
            Some(10)
        );

        mem.reset();
        assert_eq!(mem.target_for_device(99), None);
        assert_eq!(
            mem.target_for_exporter_ip("192.168.88.1".parse().unwrap()),
            None
        );
    }

    #[test]
    fn traffic_flow_recente_ativa_e_expira_apos_ttl() {
        use chrono::{Duration, TimeZone};

        let mem = FirewallTrafficMemory::new();
        let t0 = Utc.with_ymd_and_hms(2026, 12, 30, 21, 0, 0).unwrap();
        assert!(!mem.has_recent_traffic_flow(10, t0, 120));

        mem.mark_traffic_flow_seen(10, t0);
        assert!(mem.has_recent_traffic_flow(10, t0 + Duration::seconds(60), 120));
        assert!(mem.has_recent_traffic_flow(10, t0 + Duration::seconds(120), 120));
        assert!(!mem.has_recent_traffic_flow(10, t0 + Duration::seconds(121), 120));
    }

    #[test]
    fn update_target_meta_antes_de_upsert_preserva_metadados_e_upsert_limpa_obsoletos() {
        let mem = FirewallTrafficMemory::new();
        // Primeiro poll antes de upsert_target não descarta metadados (BT-03b).
        mem.update_target_meta(
            7,
            TargetMetaUpdate {
                conntrack_accounting: Some(true),
                active_conns: Some(42),
                ..Default::default()
            },
        );
        let (_, frame) = mem
            .build_sse_payloads(7, Utc::now(), false)
            .expect("agregador criado em update_target_meta");
        assert_eq!(frame.totals.active_conns, 42);

        // Alterar IP/device em upsert_target limpa vínculos reversos antigos (#165).
        mem.upsert_target(
            7,
            "gw".into(),
            DriverKind::OpenwrtFw4,
            Some(100),
            Some(10),
            vec!["192.168.1.1".parse().unwrap()],
            &CanonicalRuleset::default(),
        );
        assert_eq!(mem.target_for_device(100), Some(7));
        assert_eq!(
            mem.target_for_exporter_ip("192.168.1.1".parse().unwrap()),
            Some(7)
        );

        mem.upsert_target(
            7,
            "gw".into(),
            DriverKind::OpenwrtFw4,
            Some(200),
            None,
            vec!["192.168.2.1".parse().unwrap()],
            &CanonicalRuleset::default(),
        );
        assert_eq!(mem.target_for_device(100), None);
        assert_eq!(mem.target_for_probe(10), None);
        assert_eq!(
            mem.target_for_exporter_ip("192.168.1.1".parse().unwrap()),
            None
        );
        assert_eq!(mem.target_for_device(200), Some(7));
        assert_eq!(
            mem.target_for_exporter_ip("192.168.2.1".parse().unwrap()),
            Some(7)
        );
    }
}
