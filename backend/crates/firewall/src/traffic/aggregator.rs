//! Agregação pura em janela deslizante para a visualização animada (SSE) e
//! para o `FlowWindowSummary` consumido pelos 8 detectores (`deteccao_ameacas.md`).
//!
//! Invariantes garantidos por construção:
//! - Toda função recebe `now: DateTime<Utc>` como parâmetro (ADR 028 — testável sem `sleep`).
//! - Teto de cardinalidade `MAX_TRACKED_FLOWS = 2_000` por alvo (proteção contra IP spoofing).
//! - Top-40 no SSE com **15 vagas garantidas para bloqueios** + `overflow` consolidado.
//! - **Garantia rígida `<= 6_000` bytes** no JSON de `firewall:traffic_frame`
//!   para trafegar inline no `pg_notify` (limite 7.900 B do ADR 025) sem gravar
//!   no `event_outbox`.

use std::{
    collections::{BTreeSet, HashMap, VecDeque},
    net::IpAddr,
};

use chrono::{DateTime, Duration, Utc};

use crate::model::{DriverKind, RuleDirection};

use super::{
    enrich::{resolve_endpoint, DeviceHint, ResolvedEndpoint, TargetEnrichmentIndex},
    geoip::GeoIpEnricher,
    model::{
        is_critical_auth_port, AuthPortBurst, DynamicAddressListHit, EgressFlowSummary,
        FirewallDropEvent, FlowWindowSummary, GeoInfo, InboundAcceptedPort, NormalizedFlowDelta,
        RuleHitDelta, TopDropSource, TrafficCapabilitiesDto, TrafficFlowDto, TrafficFrameDto,
        TrafficNodeDto, TrafficNodeKind, TrafficOverflowDto, TrafficSeriesPointDto,
        TrafficSnapshotDto, TrafficSourceKind, TrafficTopEntryDto, TrafficTotalsDto,
        TrafficVerdict, ZoneCounterSummary,
    },
};

/// Janela deslizante para suavizar taxas da visualização animada (10 s).
pub const ANIMATION_WINDOW_SECS: i64 = 10;
/// Janela de retenção em memória dos fluxos individuais (60 s) para preservar
/// intacto o resumo de 60 s dos detectores mesmo com frames live de 10 s.
pub const FLOW_RETENTION_WINDOW_SECS: i64 = 60;
/// Intervalo mínimo entre republicações do snapshot completo no `EventBus` (10 s).
pub const SNAPSHOT_PUBLISH_INTERVAL_SECS: i64 = 10;
/// Tempo máximo sem pacotes UDP para considerar NetFlow/IPFIX ainda ativo (120 s).
pub const TRAFFIC_FLOW_ACTIVE_TTL_SECS: i64 = 120;
/// Janela em memória para consultas sob demanda de Top Talkers (15 min).
pub const TOP_TALKERS_WINDOW_SECS: i64 = 15 * 60;
/// Teto rígido de fluxos rastreados por alvo (proteção contra alta cardinalidade).
pub const MAX_TRACKED_FLOWS: usize = 2_000;
/// Teto de fluxos enviados em cada frame SSE.
pub const SSE_TOP_FLOWS: usize = 40;
/// Vagas mínimas garantidas para fluxos `drop`/`reject` no Top-40.
pub const SSE_RESERVED_BLOCKED: usize = 15;
/// Teto de hosts individuais exibidos como nós separados no grafo.
pub const MAX_HOST_NODES: usize = 12;
/// Capacidade do anel de série temporal ao vivo entregue no snapshot inicial.
pub const SERIES_RING_CAPACITY: usize = 30;
/// Teto máximo de payload JSON para `firewall:traffic_frame` (ADR 025 `pg_notify` < 7.900 B).
pub const MAX_FRAME_JSON_BYTES: usize = 6_000;
/// Teto máximo de payload JSON para `firewall:traffic_snapshot` inline no `pg_notify` (< 7.900 B).
pub const MAX_SNAPSHOT_JSON_BYTES: usize = 7_500;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct FlowAggKey {
    src_ip: IpAddr,
    dst_ip: IpAddr,
    dst_port: Option<u16>,
    proto: String,
    verdict: TrafficVerdict,
}

#[derive(Debug, Clone)]
struct FlowSample {
    at: DateTime<Utc>,
    bytes_out: u64,
    bytes_in: u64,
    packets_out: u64,
    packets_in: u64,
    conns: u32,
    blocked_hits: u64,
    is_new: bool,
    is_short: bool,
    syn_only: bool,
}

#[derive(Debug, Clone)]
struct TrackedFlow {
    key: FlowAggKey,
    src: ResolvedEndpoint,
    dst: ResolvedEndpoint,
    nat_target: Option<String>,
    rule_id: Option<String>,
    geo: Option<GeoInfo>,
    samples: VecDeque<FlowSample>,
    last_seen: DateTime<Utc>,
}

impl TrackedFlow {
    fn prune(&mut self, cutoff: DateTime<Utc>) {
        while self.samples.front().is_some_and(|s| s.at < cutoff) {
            self.samples.pop_front();
        }
    }

    fn totals_in_window(&self, cutoff: DateTime<Utc>, window_secs: f64) -> Option<FlowWindowStats> {
        let mut bytes_out = 0_u64;
        let mut bytes_in = 0_u64;
        let mut packets = 0_u64;
        let mut blocked_hits = 0_u64;
        let mut max_conns = 0_u32;
        let mut new_conns = 0_u32;
        let mut short_conns = 0_u32;
        let mut syn_only = 0_u64;
        let mut first_seen: Option<DateTime<Utc>> = None;
        let mut last_seen: Option<DateTime<Utc>> = None;

        for s in &self.samples {
            if s.at < cutoff {
                continue;
            }
            first_seen = Some(first_seen.map_or(s.at, |cur| cur.min(s.at)));
            last_seen = Some(last_seen.map_or(s.at, |cur| cur.max(s.at)));
            bytes_out = bytes_out.saturating_add(s.bytes_out);
            bytes_in = bytes_in.saturating_add(s.bytes_in);
            packets = packets
                .saturating_add(s.packets_out)
                .saturating_add(s.packets_in);
            blocked_hits = blocked_hits.saturating_add(s.blocked_hits);
            max_conns = max_conns.max(s.conns);
            if s.is_new {
                new_conns = new_conns.saturating_add(s.conns.max(1));
            }
            if s.is_short {
                short_conns = short_conns.saturating_add(1);
            }
            if s.syn_only {
                syn_only = syn_only.saturating_add(1);
            }
        }

        let (first_seen, last_seen) = (first_seen?, last_seen?);
        let total_bytes = bytes_out.saturating_add(bytes_in);
        let dt = window_secs.max(1.0);
        let bps = (total_bytes as f64 * 8.0) / dt;
        let pps = if packets > 0 {
            packets as f64 / dt
        } else {
            blocked_hits as f64 / dt
        };

        Some(FlowWindowStats {
            bytes_out,
            bytes_in,
            packets,
            bps,
            pps,
            conns: max_conns,
            blocked_hits,
            new_conns,
            short_conns,
            syn_only,
            first_seen,
            last_seen,
        })
    }
}

#[derive(Debug, Clone, Copy)]
struct FlowWindowStats {
    bytes_out: u64,
    bytes_in: u64,
    packets: u64,
    bps: f64,
    pps: f64,
    conns: u32,
    blocked_hits: u64,
    new_conns: u32,
    short_conns: u32,
    syn_only: u64,
    first_seen: DateTime<Utc>,
    last_seen: DateTime<Utc>,
}

#[derive(Debug, Clone)]
struct RecentTalkerSample {
    at: DateTime<Utc>,
    key: FlowAggKey,
    bytes: u64,
    packets: u64,
    blocked_hits: u64,
    geo: Option<GeoInfo>,
    src_label: Option<String>,
}

/// Estado agregado de tráfego para **um alvo** (`target_id`).
#[derive(Debug, Clone)]
pub struct TargetTrafficAggregator {
    pub target_id: i64,
    pub target_name: String,
    pub driver_kind: DriverKind,
    pub sample_interval_ms: u32,
    pub capabilities: TrafficCapabilitiesDto,
    pub seq: u64,
    pub active_conns_override: Option<u32>,
    pub conntrack_usage_pct: Option<f32>,
    pub fallback_allowed_bps: Option<f64>,
    last_snapshot_at: Option<DateTime<Utc>>,
    last_snapshot_caps: Option<TrafficCapabilitiesDto>,
    last_traffic_flow_at: Option<DateTime<Utc>>,
    flows: HashMap<FlowAggKey, TrackedFlow>,
    overflow_allowed_bytes: u64,
    overflow_blocked_hits: u64,
    overflow_count: u32,
    series: VecDeque<TrafficSeriesPointDto>,
    /// Acumulador de 15 min para `GET .../traffic/top`.
    recent_talkers: VecDeque<RecentTalkerSample>,
}

impl TargetTrafficAggregator {
    #[must_use]
    pub fn new(target_id: i64, target_name: String, driver_kind: DriverKind) -> Self {
        let sample_interval_ms = match driver_kind {
            DriverKind::DebianNftables => 2_000,
            DriverKind::OpenwrtFw4 | DriverKind::MikrotikRouterOs => 5_000,
        };
        Self {
            target_id,
            target_name,
            driver_kind,
            sample_interval_ms,
            capabilities: TrafficCapabilitiesDto {
                rule_counters: true,
                ..Default::default()
            },
            seq: 0,
            active_conns_override: None,
            conntrack_usage_pct: None,
            fallback_allowed_bps: None,
            last_snapshot_at: None,
            last_snapshot_caps: None,
            last_traffic_flow_at: None,
            flows: HashMap::new(),
            overflow_allowed_bytes: 0,
            overflow_blocked_hits: 0,
            overflow_count: 0,
            series: VecDeque::with_capacity(SERIES_RING_CAPACITY),
            recent_talkers: VecDeque::new(),
        }
    }

    /// Ingere um evento de drop/reject em tempo real vindo do syslog.
    pub fn ingest_drop(
        &mut self,
        ev: &FirewallDropEvent,
        index: &TargetEnrichmentIndex,
        inventory: &HashMap<IpAddr, DeviceHint>,
        geoip: &GeoIpEnricher,
    ) {
        self.capabilities.syslog_drops = true;
        let delta = NormalizedFlowDelta {
            target_id: self.target_id,
            observed_at: ev.occurred_at,
            src_ip: ev.src_ip,
            dst_ip: ev.dst_ip,
            src_port: ev.src_port,
            dst_port: ev.dst_port,
            proto: ev.proto.clone(),
            in_iface: ev.in_iface.clone(),
            out_iface: ev.out_iface.clone(),
            verdict: ev.verdict,
            nat_target: None,
            rule_id: index.resolve_rule_id(ev.rule_short_id.as_deref()),
            delta_bytes_out: u64::from(ev.packet_len),
            delta_bytes_in: 0,
            delta_packets_out: 1,
            delta_packets_in: 0,
            conns: 0,
            is_new: true,
            is_short: true,
            blocked_hits: 1,
            tcp_state: None,
        };
        let syn_only = ev.tcp_flags.is_some_and(|f| f.is_syn_only());
        self.ingest_delta_inner(&delta, syn_only, index, inventory, geoip);
    }

    /// Ingere um lote de deltas (conntrack, MikroTik ou NetFlow/IPFIX).
    pub fn ingest_deltas(
        &mut self,
        deltas: &[NormalizedFlowDelta],
        index: &TargetEnrichmentIndex,
        inventory: &HashMap<IpAddr, DeviceHint>,
        geoip: &GeoIpEnricher,
    ) {
        for delta in deltas {
            let syn_only = delta.tcp_state.as_deref().is_some_and(|s| {
                s.eq_ignore_ascii_case("SYN_SENT") || s.eq_ignore_ascii_case("syn-sent")
            });
            self.ingest_delta_inner(delta, syn_only, index, inventory, geoip);
        }
    }

    fn ingest_delta_inner(
        &mut self,
        delta: &NormalizedFlowDelta,
        syn_only: bool,
        index: &TargetEnrichmentIndex,
        inventory: &HashMap<IpAddr, DeviceHint>,
        geoip: &GeoIpEnricher,
    ) {
        let key = FlowAggKey {
            src_ip: delta.src_ip,
            dst_ip: delta.dst_ip,
            dst_port: delta.dst_port,
            proto: delta.proto.clone(),
            verdict: delta.verdict,
        };

        let sample = FlowSample {
            at: delta.observed_at,
            bytes_out: delta.delta_bytes_out,
            bytes_in: delta.delta_bytes_in,
            packets_out: delta.delta_packets_out,
            packets_in: delta.delta_packets_in,
            conns: delta.conns,
            blocked_hits: delta.blocked_hits,
            is_new: delta.is_new,
            is_short: delta.is_short,
            syn_only,
        };

        if let Some(existing) = self.flows.get_mut(&key) {
            // T-01: poda amostras expiradas mesmo sem assinantes SSE (operação 24/7).
            let cutoff = delta.observed_at - Duration::seconds(FLOW_RETENTION_WINDOW_SECS);
            existing.prune(cutoff);
            if existing.samples.len() >= 128 {
                existing.samples.pop_front();
            }
            existing.samples.push_back(sample);
            existing.last_seen = delta.observed_at;
            if existing.nat_target.is_none() && delta.nat_target.is_some() {
                existing.nat_target = delta.nat_target.clone();
            }
            if existing.rule_id.is_none() && delta.rule_id.is_some() {
                existing.rule_id = delta.rule_id.clone();
            }
            // RF-09: em top_entries agrupado por `src_ip`, usar exclusivamente GeoIP da origem.
            let src_geo = existing.src.geo.clone();
            let src_label = Some(existing.src.label.clone());
            self.push_recent_talker(delta, key, src_geo, src_label);
            return;
        }

        // Proteção contra alta cardinalidade (`MAX_TRACKED_FLOWS = 2_000`).
        // T-01: poda fluxos expirados antes de rejeitar para overflow (sem depender de SSE).
        if self.flows.len() >= MAX_TRACKED_FLOWS {
            self.prune(delta.observed_at);
        }
        if self.flows.len() >= MAX_TRACKED_FLOWS {
            self.overflow_count = self.overflow_count.saturating_add(1);
            if delta.verdict.is_blocked() {
                self.overflow_blocked_hits = self
                    .overflow_blocked_hits
                    .saturating_add(delta.blocked_hits.max(1));
            } else {
                self.overflow_allowed_bytes = self
                    .overflow_allowed_bytes
                    .saturating_add(delta.total_bytes());
            }
            return;
        }

        let src = resolve_endpoint(
            delta.src_ip,
            delta.in_iface.as_deref(),
            index,
            inventory,
            geoip,
        );
        let dst = resolve_endpoint(
            delta.dst_ip,
            delta.out_iface.as_deref(),
            index,
            inventory,
            geoip,
        );
        let geo = src.geo.clone().or_else(|| dst.geo.clone());
        let src_geo = src.geo.clone();
        let src_label = Some(src.label.clone());

        let mut samples = VecDeque::with_capacity(8);
        samples.push_back(sample);
        self.flows.insert(
            key.clone(),
            TrackedFlow {
                key: key.clone(),
                src,
                dst,
                nat_target: delta.nat_target.clone(),
                rule_id: delta.rule_id.clone(),
                geo,
                samples,
                last_seen: delta.observed_at,
            },
        );
        // RF-09: preserva apenas GeoIP da origem no anel de top talkers / bloqueados.
        self.push_recent_talker(delta, key, src_geo, src_label);
    }

    fn push_recent_talker(
        &mut self,
        delta: &NormalizedFlowDelta,
        key: FlowAggKey,
        geo: Option<GeoInfo>,
        src_label: Option<String>,
    ) {
        if self.recent_talkers.len() >= 10_000 {
            self.recent_talkers.pop_front();
        }
        self.recent_talkers.push_back(RecentTalkerSample {
            at: delta.observed_at,
            key,
            bytes: delta.total_bytes(),
            packets: delta.total_packets(),
            blocked_hits: delta.blocked_hits,
            geo,
            src_label,
        });
    }

    /// Marca recebimento de pacote NetFlow/IPFIX para este alvo.
    pub fn mark_traffic_flow_seen(&mut self, now: DateTime<Utc>) {
        self.last_traffic_flow_at = Some(now);
        self.capabilities.traffic_flow = true;
        self.capabilities.conntrack_accounting = true;
    }

    /// Indica se este alvo recebeu NetFlow/IPFIX dentro da janela `ttl_secs`.
    /// Quando expira, limpa `capabilities.traffic_flow` para o UI refletir a queda.
    pub fn has_recent_traffic_flow(&mut self, now: DateTime<Utc>, ttl_secs: i64) -> bool {
        let active = self
            .last_traffic_flow_at
            .is_some_and(|seen| (now - seen) <= Duration::seconds(ttl_secs));
        if !active && self.capabilities.traffic_flow {
            self.capabilities.traffic_flow = false;
        }
        active
    }

    /// Remove amostras expiradas da janela de retenção de 60 s e do anel de 15 min.
    pub fn prune(&mut self, now: DateTime<Utc>) {
        let cutoff = now - Duration::seconds(FLOW_RETENTION_WINDOW_SECS);
        self.flows.retain(|_, flow| {
            flow.prune(cutoff);
            !flow.samples.is_empty()
        });
        let top_cutoff = now - Duration::seconds(TOP_TALKERS_WINDOW_SECS);
        while self
            .recent_talkers
            .front()
            .is_some_and(|sample| sample.at < top_cutoff)
        {
            self.recent_talkers.pop_front();
        }
    }

    /// Constrói o par `(Option<TrafficSnapshotDto>, TrafficFrameDto)` para o
    /// instante `now`, garantindo `<= 6_000` bytes no JSON do `TrafficFrameDto`.
    ///
    /// O `TrafficSnapshotDto` completo (com `series` e `capabilities`) só é
    /// emitido na primeira amostra, em mudança de `capabilities` ou a cada
    /// `SNAPSHOT_PUBLISH_INTERVAL_SECS` (10 s), evitando trafegar o snapshot
    /// inteiro pelo `pg_notify` a cada tick de 2 s.
    pub fn build_sse_payloads(
        &mut self,
        now: DateTime<Utc>,
        geoip_available: bool,
    ) -> (Option<TrafficSnapshotDto>, TrafficFrameDto) {
        self.prune(now);
        self.capabilities.geoip = geoip_available;
        self.seq = self.seq.saturating_add(1);

        let window_secs = ANIMATION_WINDOW_SECS as f64;
        let anim_cutoff = now - Duration::seconds(ANIMATION_WINDOW_SECS);
        let (all_flows, mut totals, raw_nodes) =
            self.project_flows_and_nodes(anim_cutoff, window_secs);

        let (selected, overflow) = select_top_flows_with_overflow(
            all_flows,
            SSE_TOP_FLOWS,
            SSE_RESERVED_BLOCKED,
            self.overflow_count,
            self.overflow_allowed_bytes as f64 * 8.0 / window_secs,
            self.overflow_blocked_hits as f64 / window_secs,
        );

        // Reseta acumuladores de overflow para o próximo intervalo.
        self.overflow_count = 0;
        self.overflow_allowed_bytes = 0;
        self.overflow_blocked_hits = 0;

        if !self.capabilities.conntrack_accounting {
            if let Some(fb_bps) = self.fallback_allowed_bps {
                totals.allowed_bps = totals.allowed_bps.max(fb_bps);
                totals.estimated_bytes = true;
            } else if totals.allowed_bps == 0.0 && totals.active_conns > 0 {
                totals.estimated_bytes = true;
            }
        }

        let point = TrafficSeriesPointDto {
            ts: now.to_rfc3339(),
            allowed_bps: round2(totals.allowed_bps),
            blocked_pps: round2(totals.blocked_pps),
            active_conns: totals.active_conns,
        };
        if self.series.len() >= SERIES_RING_CAPACITY {
            self.series.pop_front();
        }
        self.series.push_back(point.clone());

        let mut frame = TrafficFrameDto {
            target_id: self.target_id,
            seq: self.seq,
            sample_interval_ms: self.sample_interval_ms,
            window_ms: (ANIMATION_WINDOW_SECS * 1000) as u32,
            totals: totals.clone(),
            nodes: raw_nodes.clone(),
            flows: selected,
            overflow,
            point: Some(point),
        };
        enforce_frame_size_budget(&mut frame);

        let should_publish_snapshot = self
            .last_snapshot_at
            .is_none_or(|last| (now - last) >= Duration::seconds(SNAPSHOT_PUBLISH_INTERVAL_SECS))
            || self.last_snapshot_caps != Some(self.capabilities);

        let snapshot = if should_publish_snapshot {
            self.last_snapshot_at = Some(now);
            self.last_snapshot_caps = Some(self.capabilities);
            let mut snap = TrafficSnapshotDto {
                target_id: self.target_id,
                target_name: self.target_name.clone(),
                driver_kind: self.driver_kind,
                collected_at: now.to_rfc3339(),
                sample_interval_ms: self.sample_interval_ms,
                window_ms: (ANIMATION_WINDOW_SECS * 1000) as u32,
                capabilities: self.capabilities,
                totals,
                nodes: frame.nodes.clone(),
                flows: frame.flows.clone(),
                overflow: frame.overflow.clone(),
                series: self.series.iter().cloned().collect(),
                seq: self.seq,
            };
            enforce_snapshot_size_budget(&mut snap);
            Some(snap)
        } else {
            None
        };

        (snapshot, frame)
    }

    /// Lista completa de fluxos ativos na janela de retenção (até
    /// `MAX_TRACKED_FLOWS`) para `GET /api/firewall/targets/{id}/traffic/connections`.
    #[must_use]
    pub fn list_all_flows(&self, now: DateTime<Utc>) -> Vec<TrafficFlowDto> {
        let cutoff = now - Duration::seconds(FLOW_RETENTION_WINDOW_SECS);
        let (mut flows, _, _) =
            self.project_flows_and_nodes(cutoff, FLOW_RETENTION_WINDOW_SECS as f64);
        flows.sort_by(|a, b| {
            b.bps
                .total_cmp(&a.bps)
                .then_with(|| b.blocked_hits.cmp(&a.blocked_hits))
        });
        flows
    }

    /// Ranking em memória (janela de 15 min) para `GET .../traffic/top?by=...`.
    #[must_use]
    pub fn top_entries(&self, by: &str, limit: usize) -> Vec<TrafficTopEntryDto> {
        #[derive(Default)]
        struct Acc {
            label: String,
            bytes: u64,
            packets: u64,
            blocked_hits: u64,
            conns: u32,
            geo: Option<GeoInfo>,
        }
        let mut map: HashMap<String, Acc> = HashMap::new();
        for sample in &self.recent_talkers {
            let (entry_key, label) = match by {
                "ports" => {
                    let Some(port) = sample.key.dst_port else {
                        continue;
                    };
                    let k = format!("{}/{port}", sample.key.proto);
                    (k.clone(), k)
                }
                "blocked" => {
                    if sample.blocked_hits == 0 {
                        continue;
                    }
                    let k = sample.key.src_ip.to_string();
                    (k.clone(), k)
                }
                _ => {
                    // "talkers" (default)
                    let k = sample.key.src_ip.to_string();
                    let lbl = sample.src_label.clone().unwrap_or_else(|| k.clone());
                    (k, lbl)
                }
            };
            let acc = map.entry(entry_key).or_insert_with(|| Acc {
                label,
                ..Default::default()
            });
            acc.bytes = acc.bytes.saturating_add(sample.bytes);
            acc.packets = acc.packets.saturating_add(sample.packets);
            acc.blocked_hits = acc.blocked_hits.saturating_add(sample.blocked_hits);
            acc.conns = acc.conns.saturating_add(1);
            if acc.geo.is_none() && sample.geo.is_some() {
                acc.geo = sample.geo.clone();
            }
        }

        let dt = TOP_TALKERS_WINDOW_SECS as f64;
        let mut items: Vec<TrafficTopEntryDto> = map
            .into_iter()
            .map(|(k, acc)| TrafficTopEntryDto {
                key: k,
                label: acc.label,
                bytes: acc.bytes,
                bps: round2((acc.bytes as f64 * 8.0) / dt),
                packets: acc.packets,
                blocked_hits: acc.blocked_hits,
                conns: acc.conns,
                country: acc.geo.as_ref().and_then(|g| g.country.clone()),
                asn: acc.geo.as_ref().and_then(|g| g.asn),
                asn_org: acc.geo.as_ref().and_then(|g| g.asn_org.clone()),
            })
            .collect();

        if by == "blocked" {
            items.sort_by_key(|a| std::cmp::Reverse(a.blocked_hits));
        } else {
            items.sort_by(|a, b| {
                b.bytes
                    .cmp(&a.bytes)
                    .then_with(|| b.packets.cmp(&a.packets))
            });
        }
        items.truncate(limit);
        items
    }

    /// Monta o [`FlowWindowSummary`] exato consumido pelos 8 detectores (`deteccao_ameacas.md §2`).
    #[must_use]
    pub fn build_detection_summary(
        &self,
        now: DateTime<Utc>,
        window_secs: u32,
        source_kind: TrafficSourceKind,
        rule_hits: Vec<RuleHitDelta>,
        dynamic_address_list_hits: Vec<DynamicAddressListHit>,
    ) -> FlowWindowSummary {
        let dt = f64::from(window_secs.max(1));
        let window_start = now - Duration::seconds(i64::from(window_secs));

        // 1. Zone counters
        #[derive(Default)]
        struct ZoneAcc {
            allowed_bytes: u64,
            allowed_packets: u64,
            dropped_packets: u64,
            rejected_packets: u64,
            syn_packets: u64,
            udp_packets: u64,
            icmp_packets: u64,
            invalid_packets: u64,
            new_conns: u32,
            active_conns: u32,
        }
        let mut zones_map: HashMap<(String, RuleDirection), ZoneAcc> = HashMap::new();

        // 2. Top drop sources
        #[derive(Default)]
        struct DropSrcAcc {
            ports: BTreeSet<u16>,
            drop_hits: u64,
            syn_only_count: u64,
            proto: String,
            geo: Option<GeoInfo>,
        }
        let mut drop_srcs: HashMap<IpAddr, DropSrcAcc> = HashMap::new();

        // 3. Auth port bursts
        #[derive(Default)]
        struct AuthAcc {
            new_conns: u32,
            short_conns: u32,
            drop_hits: u64,
            geo: Option<GeoInfo>,
        }
        let mut auth_bursts: HashMap<(IpAddr, u16, String), AuthAcc> = HashMap::new();

        // 4. Egress flows
        let mut egress_flows: Vec<EgressFlowSummary> = Vec::new();

        // 5. Inbound accepted ports from WAN
        let mut inbound_map: HashMap<(IpAddr, u16, String), InboundAcceptedPort> = HashMap::new();

        for flow in self.flows.values() {
            let Some(st) = flow.totals_in_window(window_start, dt) else {
                continue;
            };
            let direction = classify_direction(&flow.src, &flow.dst);
            let zone_id = flow
                .src
                .zone_id
                .clone()
                .or_else(|| flow.dst.zone_id.clone())
                .unwrap_or_else(|| "_all".to_string());

            let z = zones_map.entry((zone_id, direction)).or_default();
            match flow.key.verdict {
                TrafficVerdict::Allow | TrafficVerdict::Nat => {
                    z.allowed_bytes = z
                        .allowed_bytes
                        .saturating_add(st.bytes_out.saturating_add(st.bytes_in));
                    z.allowed_packets = z.allowed_packets.saturating_add(st.packets);
                }
                TrafficVerdict::Drop => {
                    z.dropped_packets = z
                        .dropped_packets
                        .saturating_add(st.blocked_hits.max(st.packets));
                }
                TrafficVerdict::Reject => {
                    z.rejected_packets = z
                        .rejected_packets
                        .saturating_add(st.blocked_hits.max(st.packets));
                }
            }
            z.syn_packets = z.syn_packets.saturating_add(st.syn_only);
            if flow.key.proto == "udp" {
                z.udp_packets = z
                    .udp_packets
                    .saturating_add(st.packets.max(st.blocked_hits));
            } else if flow.key.proto.starts_with("icmp") {
                z.icmp_packets = z
                    .icmp_packets
                    .saturating_add(st.packets.max(st.blocked_hits));
            }
            z.new_conns = z.new_conns.saturating_add(st.new_conns);
            z.active_conns = z.active_conns.saturating_add(st.conns);

            if flow.key.verdict.is_blocked() {
                let d = drop_srcs.entry(flow.key.src_ip).or_default();
                if let Some(p) = flow.key.dst_port {
                    d.ports.insert(p);
                }
                d.drop_hits = d.drop_hits.saturating_add(st.blocked_hits.max(1));
                d.syn_only_count = d.syn_only_count.saturating_add(st.syn_only);
                if d.proto.is_empty() {
                    d.proto = flow.key.proto.clone();
                }
                if d.geo.is_none() {
                    d.geo = flow.geo.clone();
                }
            }

            if let Some(dport) = flow.key.dst_port {
                if is_critical_auth_port(dport) {
                    let a = auth_bursts
                        .entry((flow.key.src_ip, dport, flow.key.proto.clone()))
                        .or_default();
                    a.new_conns = a.new_conns.saturating_add(st.new_conns);
                    a.short_conns = a.short_conns.saturating_add(st.short_conns);
                    a.drop_hits = a.drop_hits.saturating_add(st.blocked_hits);
                    if a.geo.is_none() {
                        a.geo = flow.geo.clone();
                    }
                }

                // Egress aceito cruzando para internet/WAN
                if !flow.key.verdict.is_blocked() && flow.dst.kind == TrafficNodeKind::Internet {
                    // T-07b: registra apenas instantes de novas conexões (`is_new`),
                    // evitando que conexões TCP persistentes ociosas gerem falsos beacons.
                    let seen_timestamps: Vec<DateTime<Utc>> = flow
                        .samples
                        .iter()
                        .filter(|s| s.at >= window_start && s.is_new)
                        .take(32)
                        .map(|s| s.at)
                        .collect();
                    egress_flows.push(EgressFlowSummary {
                        src_ip: flow.key.src_ip,
                        src_device_id: flow.src.device_id,
                        dst_ip: flow.key.dst_ip,
                        dst_port: dport,
                        proto: flow.key.proto.clone(),
                        first_seen_at: st.first_seen,
                        last_seen_at: st.last_seen,
                        seen_timestamps,
                        conn_count: st.conns.max(1),
                        bytes_out: st.bytes_out,
                        bytes_in: st.bytes_in,
                        country: flow.geo.as_ref().and_then(|g| g.country.clone()),
                        asn: flow.geo.as_ref().and_then(|g| g.asn),
                        asn_org: flow.geo.as_ref().and_then(|g| g.asn_org.clone()),
                    });
                }

                // Inbound aceito vindo de WAN/internet
                if !flow.key.verdict.is_blocked() && flow.src.kind == TrafficNodeKind::Internet {
                    let entry = inbound_map
                        .entry((flow.key.dst_ip, dport, flow.key.proto.clone()))
                        .or_insert_with(|| InboundAcceptedPort {
                            dst_ip: flow.key.dst_ip,
                            dst_port: dport,
                            proto: flow.key.proto.clone(),
                            rule_id: flow.rule_id.clone(),
                            conns_count: 0,
                            bytes_in: 0,
                        });
                    entry.conns_count = entry.conns_count.saturating_add(st.conns.max(1));
                    entry.bytes_in = entry.bytes_in.saturating_add(st.bytes_out);
                }
            }
        }

        let ct_pct = self.conntrack_usage_pct.unwrap_or(0.0);
        let mut zone_counters: Vec<ZoneCounterSummary> = zones_map
            .into_iter()
            .map(|((zone_id, direction), acc)| ZoneCounterSummary {
                zone_id,
                direction,
                allowed_bytes: acc.allowed_bytes,
                allowed_packets: acc.allowed_packets,
                allowed_pps: round2(acc.allowed_packets as f64 / dt),
                dropped_packets: acc.dropped_packets,
                dropped_pps: round2(acc.dropped_packets as f64 / dt),
                rejected_packets: acc.rejected_packets,
                rejected_pps: round2(acc.rejected_packets as f64 / dt),
                syn_packets: acc.syn_packets,
                syn_pps: round2(acc.syn_packets as f64 / dt),
                udp_packets: acc.udp_packets,
                udp_pps: round2(acc.udp_packets as f64 / dt),
                icmp_packets: acc.icmp_packets,
                icmp_pps: round2(acc.icmp_packets as f64 / dt),
                invalid_packets: acc.invalid_packets,
                invalid_pps: round2(acc.invalid_packets as f64 / dt),
                new_conns: acc.new_conns,
                new_conns_per_sec: round2(f64::from(acc.new_conns) / dt),
                active_conns: acc.active_conns,
                conntrack_usage_pct: ct_pct,
            })
            .collect();

        // T-11: quando não houve deltas individuais (ex.: MikroTik 24/7 sem NetFlow
        // ou tabela conntrack saturada com conexões ociosas), preserva a leitura de
        // conntrack/vazão fallback em `_all` para o detector `flood_ddos` e histórico 1m.
        if zone_counters.is_empty()
            && (ct_pct > 0.0
                || self.active_conns_override.is_some_and(|c| c > 0)
                || self.fallback_allowed_bps.is_some_and(|b| b > 0.0))
        {
            let fallback_bytes = self
                .fallback_allowed_bps
                .map(|bps| ((bps * dt) / 8.0).max(0.0) as u64)
                .unwrap_or(0);
            zone_counters.push(ZoneCounterSummary {
                zone_id: "_all".to_owned(),
                direction: RuleDirection::Forward,
                allowed_bytes: fallback_bytes,
                allowed_packets: 0,
                allowed_pps: 0.0,
                dropped_packets: 0,
                dropped_pps: 0.0,
                rejected_packets: 0,
                rejected_pps: 0.0,
                syn_packets: 0,
                syn_pps: 0.0,
                udp_packets: 0,
                udp_pps: 0.0,
                icmp_packets: 0,
                icmp_pps: 0.0,
                invalid_packets: 0,
                invalid_pps: 0.0,
                new_conns: 0,
                new_conns_per_sec: 0.0,
                active_conns: self.active_conns_override.unwrap_or(0),
                conntrack_usage_pct: ct_pct,
            });
        }

        let mut top_drop_sources: Vec<TopDropSource> = drop_srcs
            .into_iter()
            .map(|(src_ip, acc)| TopDropSource {
                src_ip,
                distinct_dst_ports: acc.ports.len() as u32,
                sample_dst_ports: acc.ports.into_iter().take(16).collect(),
                drop_hits: acc.drop_hits,
                syn_only_count: acc.syn_only_count,
                proto: acc.proto,
                country: acc.geo.as_ref().and_then(|g| g.country.clone()),
                asn: acc.geo.as_ref().and_then(|g| g.asn),
                asn_org: acc.geo.as_ref().and_then(|g| g.asn_org.clone()),
            })
            .collect();
        top_drop_sources.sort_by(|a, b| {
            b.drop_hits
                .cmp(&a.drop_hits)
                .then_with(|| b.distinct_dst_ports.cmp(&a.distinct_dst_ports))
        });
        top_drop_sources.truncate(15);

        let mut auth_port_bursts: Vec<AuthPortBurst> = auth_bursts
            .into_iter()
            .map(|((src_ip, dst_port, proto), acc)| AuthPortBurst {
                src_ip,
                dst_port,
                proto,
                new_conns_count: acc.new_conns,
                short_conn_count: acc.short_conns,
                drop_hits: acc.drop_hits,
                country: acc.geo.as_ref().and_then(|g| g.country.clone()),
                asn: acc.geo.as_ref().and_then(|g| g.asn),
                asn_org: acc.geo.as_ref().and_then(|g| g.asn_org.clone()),
            })
            .collect();
        auth_port_bursts.sort_by(|a, b| {
            b.drop_hits
                .cmp(&a.drop_hits)
                .then_with(|| b.short_conn_count.cmp(&a.short_conn_count))
                .then_with(|| b.new_conns_count.cmp(&a.new_conns_count))
        });
        auth_port_bursts.truncate(30);

        egress_flows.sort_by_key(|a| std::cmp::Reverse(a.bytes_out));
        egress_flows.truncate(50);

        let inbound_accepted_ports: Vec<InboundAcceptedPort> = inbound_map.into_values().collect();

        FlowWindowSummary {
            target_id: self.target_id,
            window_start,
            window_end: now,
            window_secs,
            source_kind,
            zone_counters,
            top_drop_sources,
            auth_port_bursts,
            egress_flows,
            inbound_accepted_ports,
            dynamic_address_list_hits,
            rule_hits,
        }
    }

    fn project_flows_and_nodes(
        &self,
        cutoff: DateTime<Utc>,
        window_secs: f64,
    ) -> (Vec<TrafficFlowDto>, TrafficTotalsDto, Vec<TrafficNodeDto>) {
        let mut nodes_map: HashMap<String, TrafficNodeDto> = HashMap::new();
        let mut flows_out = Vec::with_capacity(self.flows.len());
        let mut allowed_bps = 0.0_f64;
        let mut allowed_pps = 0.0_f64;
        let mut blocked_pps = 0.0_f64;
        let mut conns_sum = 0_u32;

        // Sempre garante o nó de borda do próprio alvo.
        let edge_id = format!("edge:{}", self.target_id);
        nodes_map.insert(
            edge_id.clone(),
            TrafficNodeDto {
                id: edge_id.clone(),
                label: if self.target_name.is_empty() {
                    format!("Alvo #{}", self.target_id)
                } else {
                    self.target_name.clone()
                },
                kind: TrafficNodeKind::Edge,
                zone_id: None,
                zone_role: None,
                ip: None,
                device_id: None,
                in_bps: 0.0,
                out_bps: 0.0,
                blocked_pps: 0.0,
            },
        );

        for flow in self.flows.values() {
            let Some(st) = flow.totals_in_window(cutoff, window_secs) else {
                continue;
            };
            let is_blocked = flow.key.verdict.is_blocked();

            if is_blocked {
                blocked_pps += st.pps;
            } else {
                allowed_bps += st.bps;
                allowed_pps += st.pps;
                conns_sum = conns_sum.saturating_add(st.conns);
            }

            // Registra nós src e dst (e nó da zona se for host).
            touch_node(
                &mut nodes_map,
                &flow.src,
                0.0,
                st.bps,
                if is_blocked { st.pps } else { 0.0 },
            );
            touch_node(&mut nodes_map, &flow.dst, st.bps, 0.0, 0.0);
            if let Some(edge) = nodes_map.get_mut(&edge_id) {
                if is_blocked {
                    edge.blocked_pps += st.pps;
                } else {
                    edge.in_bps += st.bps;
                    edge.out_bps += st.bps;
                }
            }

            let port_part = flow
                .key
                .dst_port
                .map_or_else(String::new, |p| format!(":{p}"));
            let flow_id = format!(
                "f:{}>{}{}/{}:{}",
                flow.key.src_ip,
                flow.key.dst_ip,
                port_part,
                flow.key.proto,
                flow.key.verdict.as_str()
            );

            flows_out.push(TrafficFlowDto {
                id: flow_id,
                src_node_id: flow.src.node_id.clone(),
                dst_node_id: flow.dst.node_id.clone(),
                src_zone: flow.src.zone_id.clone(),
                dst_zone: flow.dst.zone_id.clone(),
                src_ip: flow.key.src_ip.to_string(),
                dst_ip: flow.key.dst_ip.to_string(),
                dst_port: flow.key.dst_port,
                proto: flow.key.proto.clone(),
                verdict: flow.key.verdict,
                nat_target: flow.nat_target.clone(),
                rule_id: flow.rule_id.clone(),
                bps: round2(st.bps),
                pps: round2(st.pps),
                conns: st.conns,
                blocked_hits: st.blocked_hits,
                country: flow.geo.as_ref().and_then(|g| g.country.clone()),
                asn: flow.geo.as_ref().and_then(|g| g.asn),
                asn_org: flow.geo.as_ref().and_then(|g| g.asn_org.clone()),
            });
        }

        // Limita a `MAX_HOST_NODES` hosts individuais para manter o canvas limpo.
        let mut non_hosts: Vec<TrafficNodeDto> = Vec::new();
        let mut hosts: Vec<TrafficNodeDto> = Vec::new();
        for mut n in nodes_map.into_values() {
            n.in_bps = round2(n.in_bps);
            n.out_bps = round2(n.out_bps);
            n.blocked_pps = round2(n.blocked_pps);
            if n.kind == TrafficNodeKind::Host {
                hosts.push(n);
            } else {
                non_hosts.push(n);
            }
        }
        hosts.sort_by(|a, b| {
            (b.in_bps + b.out_bps)
                .total_cmp(&(a.in_bps + a.out_bps))
                .then_with(|| b.blocked_pps.total_cmp(&a.blocked_pps))
        });
        hosts.truncate(MAX_HOST_NODES);
        non_hosts.extend(hosts);

        let totals = TrafficTotalsDto {
            allowed_bps: round2(allowed_bps),
            allowed_pps: round2(allowed_pps),
            blocked_pps: round2(blocked_pps),
            active_conns: self.active_conns_override.unwrap_or(conns_sum),
            conntrack_usage_pct: self.conntrack_usage_pct,
            estimated_bytes: !self.capabilities.conntrack_accounting,
        };

        (flows_out, totals, non_hosts)
    }
}

fn touch_node(
    map: &mut HashMap<String, TrafficNodeDto>,
    ep: &ResolvedEndpoint,
    in_bps: f64,
    out_bps: f64,
    blocked_pps: f64,
) {
    let entry = map
        .entry(ep.node_id.clone())
        .or_insert_with(|| TrafficNodeDto {
            id: ep.node_id.clone(),
            label: ep.label.clone(),
            kind: ep.kind,
            zone_id: ep.zone_id.clone(),
            zone_role: ep.zone_role,
            ip: ep.ip.map(|ip| ip.to_string()),
            device_id: ep.device_id,
            in_bps: 0.0,
            out_bps: 0.0,
            blocked_pps: 0.0,
        });
    entry.in_bps += in_bps;
    entry.out_bps += out_bps;
    entry.blocked_pps += blocked_pps;

    // Também acumula no nó de zona correspondente quando o endpoint é um host interno.
    if ep.kind == TrafficNodeKind::Host {
        if let Some(zone_id) = &ep.zone_id {
            let znode_id = format!("zone:{zone_id}");
            let zentry = map
                .entry(znode_id.clone())
                .or_insert_with(|| TrafficNodeDto {
                    id: znode_id,
                    label: zone_id.to_uppercase(),
                    kind: TrafficNodeKind::Zone,
                    zone_id: Some(zone_id.clone()),
                    zone_role: ep.zone_role,
                    ip: None,
                    device_id: None,
                    in_bps: 0.0,
                    out_bps: 0.0,
                    blocked_pps: 0.0,
                });
            zentry.in_bps += in_bps;
            zentry.out_bps += out_bps;
            zentry.blocked_pps += blocked_pps;
        }
    }
}

fn classify_direction(src: &ResolvedEndpoint, dst: &ResolvedEndpoint) -> RuleDirection {
    if dst.kind == TrafficNodeKind::Edge {
        RuleDirection::Input
    } else if src.kind == TrafficNodeKind::Edge {
        RuleDirection::Output
    } else {
        RuleDirection::Forward
    }
}

/// Seleciona Top-N fluxos garantindo até `reserved_blocked` vagas para
/// bloqueios (`drop`/`reject`) e somando o excedente em `TrafficOverflowDto`.
fn select_top_flows_with_overflow(
    all_flows: Vec<TrafficFlowDto>,
    max_total: usize,
    reserved_blocked: usize,
    extra_overflow_count: u32,
    extra_allowed_bps: f64,
    extra_blocked_pps: f64,
) -> (Vec<TrafficFlowDto>, TrafficOverflowDto) {
    let mut allowed: Vec<TrafficFlowDto> = Vec::new();
    let mut blocked: Vec<TrafficFlowDto> = Vec::new();

    for f in all_flows {
        if f.verdict.is_blocked() {
            blocked.push(f);
        } else {
            allowed.push(f);
        }
    }

    allowed.sort_by(|a, b| b.bps.total_cmp(&a.bps).then_with(|| b.conns.cmp(&a.conns)));
    blocked.sort_by(|a, b| {
        b.blocked_hits
            .cmp(&a.blocked_hits)
            .then_with(|| b.pps.total_cmp(&a.pps))
    });

    let blocked_quota = blocked.len().min(reserved_blocked).min(max_total);
    let allowed_quota = max_total.saturating_sub(blocked_quota);
    let take_allowed = allowed.len().min(allowed_quota);
    let remaining_slots = max_total.saturating_sub(take_allowed + blocked_quota);
    let take_blocked = blocked.len().min(blocked_quota + remaining_slots);

    let mut overflow = TrafficOverflowDto {
        other_flows_count: extra_overflow_count,
        other_allowed_bps: extra_allowed_bps,
        other_blocked_pps: extra_blocked_pps,
    };

    for dropped in allowed.drain(take_allowed..) {
        overflow.other_flows_count = overflow.other_flows_count.saturating_add(1);
        overflow.other_allowed_bps += dropped.bps;
    }
    for dropped in blocked.drain(take_blocked..) {
        overflow.other_flows_count = overflow.other_flows_count.saturating_add(1);
        overflow.other_blocked_pps += dropped.pps;
    }

    overflow.other_allowed_bps = round2(overflow.other_allowed_bps);
    overflow.other_blocked_pps = round2(overflow.other_blocked_pps);

    let mut selected = allowed;
    selected.extend(blocked);
    (selected, overflow)
}

fn trim_nodes_for_budget(nodes: &mut Vec<TrafficNodeDto>, max_hosts: usize, max_zones: usize) {
    let mut keep = Vec::with_capacity(nodes.len());
    let mut zones = Vec::new();
    let mut hosts = Vec::new();
    for node in nodes.drain(..) {
        match node.kind {
            TrafficNodeKind::Edge | TrafficNodeKind::Internet => keep.push(node),
            TrafficNodeKind::Zone => zones.push(node),
            TrafficNodeKind::Host => hosts.push(node),
        }
    }
    let sort_desc = |list: &mut Vec<TrafficNodeDto>| {
        list.sort_by(|a, b| {
            (b.in_bps + b.out_bps)
                .total_cmp(&(a.in_bps + a.out_bps))
                .then_with(|| b.blocked_pps.total_cmp(&a.blocked_pps))
        });
    };
    sort_desc(&mut zones);
    zones.truncate(max_zones);
    sort_desc(&mut hosts);
    hosts.truncate(max_hosts);
    keep.extend(zones);
    keep.extend(hosts);
    *nodes = keep;
}

fn reduce_flows_preserving_blocked(
    flows: &mut Vec<TrafficFlowDto>,
    overflow: &mut TrafficOverflowDto,
    limit: usize,
) {
    if flows.len() <= limit {
        return;
    }
    let reserved = (limit * SSE_RESERVED_BLOCKED).div_ceil(SSE_TOP_FLOWS);
    let (kept, next_overflow) = select_top_flows_with_overflow(
        std::mem::take(flows),
        limit,
        reserved,
        overflow.other_flows_count,
        overflow.other_allowed_bps,
        overflow.other_blocked_pps,
    );
    *flows = kept;
    *overflow = next_overflow;
}

/// Garante teto rígido de `<= 6_000` bytes no JSON do `firewall:traffic_frame`
/// (ADR 025: `pg_notify` inline < 7.900 B sem tocar em `event_outbox`).
///
/// Passo 1: omite `asnOrg` nos itens `flows[]`.
/// Passo 2: reduz `flows` (25, 15, 10) preservando a reserva de bloqueios.
/// Passo 3: reduz `nodes` (hosts primeiro, depois zonas menos ativas) antes de
/// zerar `flows`, preservando sempre `edge` e `internet`.
/// Passo 4: fallback final de `flows` (5, 2, 0).
pub fn enforce_frame_size_budget(frame: &mut TrafficFrameDto) {
    let encoded_len = |f: &TrafficFrameDto| serde_json::to_vec(f).map_or(usize::MAX, |v| v.len());
    if encoded_len(frame) <= MAX_FRAME_JSON_BYTES {
        return;
    }
    for flow in &mut frame.flows {
        flow.asn_org = None;
    }
    if encoded_len(frame) <= MAX_FRAME_JSON_BYTES {
        return;
    }
    for limit in [25usize, 15, 10] {
        reduce_flows_preserving_blocked(&mut frame.flows, &mut frame.overflow, limit);
        if encoded_len(frame) <= MAX_FRAME_JSON_BYTES {
            return;
        }
    }
    for (max_hosts, max_zones) in [(6usize, 12usize), (3, 12), (0, 12), (0, 6), (0, 3), (0, 0)] {
        trim_nodes_for_budget(&mut frame.nodes, max_hosts, max_zones);
        if encoded_len(frame) <= MAX_FRAME_JSON_BYTES {
            return;
        }
    }
    for limit in [5usize, 2, 0] {
        reduce_flows_preserving_blocked(&mut frame.flows, &mut frame.overflow, limit);
        if encoded_len(frame) <= MAX_FRAME_JSON_BYTES {
            return;
        }
    }
}

/// Garante teto rígido de `<= 7_500` bytes no JSON do `firewall:traffic_snapshot`
/// para trafegar inline no `pg_notify` (< 7.900 B, ADR 025) sem vazar para o
/// `event_outbox` a cada 10 s.
pub fn enforce_snapshot_size_budget(snapshot: &mut TrafficSnapshotDto) {
    let encoded_len =
        |s: &TrafficSnapshotDto| serde_json::to_vec(s).map_or(usize::MAX, |v| v.len());
    if encoded_len(snapshot) <= MAX_SNAPSHOT_JSON_BYTES {
        return;
    }
    for flow in &mut snapshot.flows {
        flow.asn_org = None;
    }
    if encoded_len(snapshot) <= MAX_SNAPSHOT_JSON_BYTES {
        return;
    }
    for limit in [20usize, 12, 6] {
        reduce_flows_preserving_blocked(&mut snapshot.flows, &mut snapshot.overflow, limit);
        if encoded_len(snapshot) <= MAX_SNAPSHOT_JSON_BYTES {
            return;
        }
    }
    for (max_hosts, max_zones) in [(6usize, 12usize), (0, 12), (0, 6), (0, 3), (0, 0)] {
        trim_nodes_for_budget(&mut snapshot.nodes, max_hosts, max_zones);
        if encoded_len(snapshot) <= MAX_SNAPSHOT_JSON_BYTES {
            return;
        }
    }
    for keep_series in [15usize, 8, 4, 1, 0] {
        if snapshot.series.len() > keep_series {
            let drop_n = snapshot.series.len() - keep_series;
            snapshot.series.drain(..drop_n);
        }
        if encoded_len(snapshot) <= MAX_SNAPSHOT_JSON_BYTES {
            return;
        }
    }
    for limit in [3usize, 0] {
        reduce_flows_preserving_blocked(&mut snapshot.flows, &mut snapshot.overflow, limit);
        if encoded_len(snapshot) <= MAX_SNAPSHOT_JSON_BYTES {
            return;
        }
    }
}

#[must_use]
fn round2(val: f64) -> f64 {
    (val * 100.0).round() / 100.0
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;
    use crate::model::CanonicalRuleset;

    #[test]
    fn reserva_vagas_para_bloqueios_e_garante_teto_de_6kb_no_frame() {
        let now = Utc.with_ymd_and_hms(2026, 12, 30, 21, 0, 0).unwrap();
        let mut agg =
            TargetTrafficAggregator::new(1, "srv-edge".into(), DriverKind::DebianNftables);
        agg.capabilities.conntrack_accounting = true;
        let index = TargetEnrichmentIndex::from_ruleset(
            1,
            "srv-edge".into(),
            vec!["198.51.100.10".parse().unwrap()],
            &CanonicalRuleset::default(),
        );
        let inv = HashMap::new();
        let geo = GeoIpEnricher::new(std::env::temp_dir(), false);

        // 50 fluxos allow grandes (download alto)
        let mut deltas = Vec::new();
        for i in 1..=50_u16 {
            deltas.push(NormalizedFlowDelta {
                target_id: 1,
                observed_at: now,
                src_ip: format!("10.0.0.{}", (i % 200) + 1).parse().unwrap(),
                dst_ip: format!("1.1.1.{}", (i % 200) + 1).parse().unwrap(),
                src_port: Some(40000 + i),
                dst_port: Some(443),
                proto: "tcp".into(),
                in_iface: None,
                out_iface: None,
                verdict: TrafficVerdict::Allow,
                nat_target: None,
                rule_id: None,
                delta_bytes_out: 500_000 * u64::from(i),
                delta_bytes_in: 1_000_000 * u64::from(i),
                delta_packets_out: 100,
                delta_packets_in: 200,
                conns: 1,
                is_new: true,
                is_short: false,
                blocked_hits: 0,
                tcp_state: Some("ESTABLISHED".into()),
            });
        }
        agg.ingest_deltas(&deltas, &index, &inv, &geo);

        // 20 fluxos drop pequenos (port scan)
        for p in 1..=20_u16 {
            agg.ingest_drop(
                &FirewallDropEvent {
                    target_id: 1,
                    device_id: None,
                    occurred_at: now,
                    src_ip: "185.220.101.4".parse().unwrap(),
                    dst_ip: "198.51.100.10".parse().unwrap(),
                    src_port: Some(50000 + p),
                    dst_port: Some(20 + p),
                    proto: "tcp".into(),
                    in_iface: Some("eth0".into()),
                    out_iface: None,
                    verdict: TrafficVerdict::Drop,
                    rule_short_id: Some("a1b2c3d4".into()),
                    tcp_flags: None,
                    packet_len: 60,
                },
                &index,
                &inv,
                &geo,
            );
        }

        let (_snap, frame) = agg.build_sse_payloads(now, false);
        let bytes = serde_json::to_vec(&frame).unwrap().len();
        assert!(
            bytes <= MAX_FRAME_JSON_BYTES,
            "frame excedeu 6 KiB: {bytes} bytes"
        );
        assert!(
            frame
                .flows
                .iter()
                .any(|f| f.verdict == TrafficVerdict::Drop),
            "bloqueios precisam aparecer mesmo atrás de downloads grandes"
        );
        assert!(frame.overflow.other_flows_count > 0);
    }

    #[test]
    fn protecao_alta_cardinalidade_respeita_teto_de_2000_fluxos() {
        let now = Utc.with_ymd_and_hms(2026, 12, 30, 21, 0, 0).unwrap();
        let mut agg = TargetTrafficAggregator::new(2, "gw".into(), DriverKind::OpenwrtFw4);
        let index = TargetEnrichmentIndex::default();
        let inv = HashMap::new();
        let geo = GeoIpEnricher::new(std::env::temp_dir(), false);

        for i in 0..2_500_u32 {
            agg.ingest_drop(
                &FirewallDropEvent {
                    target_id: 2,
                    device_id: None,
                    occurred_at: now,
                    src_ip: IpAddr::V4(std::net::Ipv4Addr::from(0xC6_33_64_00 + i)),
                    dst_ip: "192.168.1.1".parse().unwrap(),
                    src_port: Some(12345),
                    dst_port: Some(22),
                    proto: "tcp".into(),
                    in_iface: None,
                    out_iface: None,
                    verdict: TrafficVerdict::Drop,
                    rule_short_id: None,
                    tcp_flags: None,
                    packet_len: 40,
                },
                &index,
                &inv,
                &geo,
            );
        }

        assert_eq!(agg.flows.len(), MAX_TRACKED_FLOWS);
        assert_eq!(agg.overflow_count, 500);
    }

    #[test]
    fn snapshot_throttled_em_10s_e_republicado_em_mudanca_de_capacidade() {
        let t0 = Utc.with_ymd_and_hms(2026, 12, 30, 21, 0, 0).unwrap();
        let mut agg =
            TargetTrafficAggregator::new(1, "srv-edge".into(), DriverKind::DebianNftables);

        let (s0, _) = agg.build_sse_payloads(t0, false);
        assert!(s0.is_some(), "primeiro tick sempre publica snapshot");

        let (s1, _) = agg.build_sse_payloads(t0 + Duration::seconds(2), false);
        assert!(s1.is_none(), "tick de 2s nao republica snapshot completo");

        // Mudanca de capacidade (GeoIP ficou disponivel) forca republicacao imediata.
        let (s2, _) = agg.build_sse_payloads(t0 + Duration::seconds(4), true);
        assert!(s2.is_some(), "mudanca de capability republica snapshot");

        // Apos 10s do ultimo snapshot, republica normalmente.
        let (s3, _) = agg.build_sse_payloads(t0 + Duration::seconds(14), true);
        assert!(s3.is_some(), "apos 10s republica snapshot");
    }

    #[test]
    fn janela_de_60s_dos_detectores_sobrevive_a_frames_live_de_10s() {
        let t0 = Utc.with_ymd_and_hms(2026, 12, 30, 21, 0, 0).unwrap();
        let t45 = t0 + Duration::seconds(45);
        let mut agg = TargetTrafficAggregator::new(3, "gw-openwrt".into(), DriverKind::OpenwrtFw4);
        let index = TargetEnrichmentIndex::default();
        let inv = HashMap::new();
        let geo = GeoIpEnricher::new(std::env::temp_dir(), false);

        // Drop ocorrido em t0 (45s antes do frame live em t45).
        agg.ingest_drop(
            &FirewallDropEvent {
                target_id: 3,
                device_id: None,
                occurred_at: t0,
                src_ip: "185.220.101.4".parse().unwrap(),
                dst_ip: "198.51.100.10".parse().unwrap(),
                src_port: Some(50000),
                dst_port: Some(22),
                proto: "tcp".into(),
                in_iface: Some("wan".into()),
                out_iface: None,
                verdict: TrafficVerdict::Drop,
                rule_short_id: None,
                tcp_flags: None,
                packet_len: 60,
            },
            &index,
            &inv,
            &geo,
        );

        // Frame live em t45 (janela 10s): nao deve incluir o drop de t0,
        // mas tambem nao pode poda-lo antes dos 60s.
        let (_snap, frame) = agg.build_sse_payloads(t45, false);
        assert!(
            frame.flows.is_empty(),
            "amostra de 45s atras fica fora da janela live de 10s"
        );

        // Resumo de deteccao de 60s em t45 ainda enxerga o drop intacto!
        let summary =
            agg.build_detection_summary(t45, 60, TrafficSourceKind::Rollup1m, vec![], vec![]);
        assert_eq!(summary.top_drop_sources.len(), 1);
        assert_eq!(summary.top_drop_sources[0].drop_hits, 1);

        // Apos 61s, o prune limpa o fluxo expirado.
        let _ = agg.build_sse_payloads(t0 + Duration::seconds(61), false);
        let expired = agg.build_detection_summary(
            t0 + Duration::seconds(61),
            60,
            TrafficSourceKind::Rollup1m,
            vec![],
            vec![],
        );
        assert!(expired.top_drop_sources.is_empty());
    }

    #[test]
    fn rf09_top_talkers_nao_vaza_geoip_do_destino_para_origem_rfc1918() {
        let now = Utc.with_ymd_and_hms(2026, 12, 31, 12, 0, 0).unwrap();
        let mut agg = TargetTrafficAggregator::new(1, "gw-openwrt".into(), DriverKind::OpenwrtFw4);
        let index = TargetEnrichmentIndex::default();
        let inv = HashMap::new();
        let geo = GeoIpEnricher::new(std::env::temp_dir(), true);
        geo.load_csv_bytes(
            Some(b"200.160.0.0,200.160.255.255,BR\n"),
            Some(b"200.160.0.0,200.160.255.255,22548,\"NIC.br\"\n"),
        )
        .expect("geo loaded");

        agg.ingest_deltas(
            &[NormalizedFlowDelta {
                target_id: 1,
                observed_at: now,
                src_ip: "10.220.20.2".parse().unwrap(),
                dst_ip: "200.160.0.8".parse().unwrap(),
                src_port: Some(123),
                dst_port: Some(123),
                proto: "udp".into(),
                in_iface: None,
                out_iface: None,
                verdict: TrafficVerdict::Allow,
                nat_target: None,
                rule_id: None,
                delta_bytes_out: 4_096,
                delta_bytes_in: 4_096,
                delta_packets_out: 10,
                delta_packets_in: 10,
                conns: 1,
                is_new: true,
                is_short: false,
                blocked_hits: 0,
                tcp_state: None,
            }],
            &index,
            &inv,
            &geo,
        );

        let talkers = agg.top_entries("talkers", 10);
        assert_eq!(talkers.len(), 1);
        assert_eq!(talkers[0].key, "10.220.20.2");
        assert!(
            talkers[0].country.is_none() && talkers[0].asn.is_none(),
            "RF-09: origem privada RFC 1918 não pode herdar GeoIP/ASN do destino: {:?}",
            talkers[0]
        );
    }
}
