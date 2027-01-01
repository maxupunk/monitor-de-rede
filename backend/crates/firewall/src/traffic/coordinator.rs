//! Coordenador de tempo real SSE (`Interests::FIREWALL_TRAFFIC`), despacho de
//! eventos de tráfego dos agentes Debian (`AgentCommandDispatcher`) e boot do
//! coletor NetFlow/IPFIX na central (`docs/firewall/monitoramento_trafego.md`).

use std::{
    collections::{HashMap, HashSet},
    net::{IpAddr, SocketAddr},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

use agent_protocol::{
    firewall::{FirewallTrafficLiveSample, FirewallTrafficRollupPayload},
    policy::Permission,
    AgentEvent, Command,
};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use loco_rs::app::AppContext;
use netmonitor_core::{
    agents::{command::AgentCommandDispatcher, hub::AgentHub, session::AgentSession},
    areas::Area,
    events::{interest, notice::Notice, EventBus, Interests},
    models::_entities::{devices, firewall_revisions, firewall_targets, probes},
    routines::{cadence, Cycle, Routine},
    shared::errors::AppResult,
};
use sea_orm::{ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter};
use tokio_util::sync::CancellationToken;

use crate::{
    memory::FirewallMemory,
    model::{CanonicalRuleset, DriverKind},
};

use super::{
    enrich::DeviceHint,
    flow_collector::{spawn_udp_collector, FlowCollectorConfig},
    geoip::{self, GeoIpEnricher},
    memory::{FirewallTrafficMemory, TargetMetaUpdate},
    model::{
        traffic_snapshot_key, NormalizedFlowDelta, RuleHitDelta, TrafficSourceKind, TrafficVerdict,
        ZoneCounterSummary, TRAFFIC_FRAME_EVENT, TRAFFIC_SNAPSHOT_EVENT,
    },
    pipeline::FirewallTrafficConsumers,
    remote_poller::{poll_all_remote_targets, InFlightGuard},
    store,
    syslog_observer::FirewallTrafficSyslogObserver,
};

pub const DEBIAN_LIVE_INTERVAL_MS: u64 = 2_000;
const REMOTE_LIVE_INTERVAL: Duration = Duration::from_secs(5);
const LIVE_CHECK_INTERVAL: Duration = Duration::from_secs(2);
const INTEREST_ANNOUNCE_INTERVAL: Duration = Duration::from_secs(10);
const INTEREST_TTL_SECS: u64 = 15;
const LIVE_GRACE_SECS: u64 = 6;
const CONTROL_TIMEOUT: Duration = Duration::from_secs(10);
const REMOTE_BG_CADENCE_SECS: i64 = 60;

/// Intervalo de live desejado para agentes Debian: `2000 ms` se há assinante
/// em qualquer instância, `0` caso contrário (`AGENTS.md §9`).
#[must_use]
pub const fn desired_firewall_live_interval(watching: bool) -> u64 {
    if watching {
        DEBIAN_LIVE_INTERVAL_MS
    } else {
        0
    }
}

/// Serviço fachada do subsistema de tráfego instalado no `shared_store`.
#[derive(Clone)]
pub struct FirewallTrafficService {
    pub memory: FirewallTrafficMemory,
    pub geoip: GeoIpEnricher,
    pub consumers: FirewallTrafficConsumers,
    pub in_flight: InFlightGuard,
    live_active: Arc<AtomicBool>,
    /// Sessões (`probe_id -> connected_at`) já notificadas com `SetFirewallLive > 0`.
    /// Permite ativar imediatamente agentes que conectam/reconectam com a tela aberta.
    live_notified_sessions: Arc<Mutex<HashMap<i64, DateTime<Utc>>>>,
}

impl Default for FirewallTrafficService {
    fn default() -> Self {
        Self::new()
    }
}

impl FirewallTrafficService {
    #[must_use]
    pub fn new() -> Self {
        let geoip = GeoIpEnricher::default();
        let _ = geoip.load_from_disk();
        Self {
            memory: FirewallTrafficMemory::new(),
            geoip,
            consumers: FirewallTrafficConsumers::new(),
            in_flight: InFlightGuard::default(),
            live_active: Arc::new(AtomicBool::new(false)),
            live_notified_sessions: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Instala no `shared_store` e anexa `FirewallTrafficMemory` à
    /// `FirewallMemory` única do crate (ADR 028).
    pub fn install(ctx: &AppContext, service: Self) {
        FirewallMemory::from_context(ctx).attach(Arc::new(service.memory.clone()));
        ctx.shared_store.insert(service);
    }

    #[must_use]
    pub fn from_context(ctx: &AppContext) -> Option<Self> {
        ctx.shared_store.get::<Self>()
    }

    /// Hidrata `FirewallTrafficMemory` (alvos habilitados, índices de zonas/regras,
    /// vínculos `probe_id`/`device_id`/`exporter_ip` e inventário de hosts) a partir
    /// do banco de dados. Deve ser chamado no boot (`FirewallInitializer`) e em
    /// sincronizações periódicas.
    pub async fn sync_targets_from_db<C: ConnectionTrait>(&self, db: &C) -> AppResult<usize> {
        sync_targets_from_db(db, &self.memory).await
    }

    /// Sincroniza um único alvo em `FirewallTrafficMemory` após criação, edição,
    /// aplicação ou confirmação de revisão. Remove da memória se ausente ou desabilitado.
    pub async fn sync_target_from_db<C: ConnectionTrait>(
        &self,
        db: &C,
        target_id: i64,
    ) -> AppResult<bool> {
        sync_target_from_db(db, &self.memory, target_id).await
    }

    /// Remove um alvo de `FirewallTrafficMemory` (ex.: exclusão do alvo).
    pub fn remove_target(&self, target_id: i64) {
        self.memory.remove_target(target_id);
    }

    /// Cria o `SyslogObserver` deste serviço para registro em `SyslogObservers`.
    #[must_use]
    pub fn syslog_observer(&self) -> Arc<FirewallTrafficSyslogObserver> {
        Arc::new(FirewallTrafficSyslogObserver::new(
            self.memory.clone(),
            self.geoip.clone(),
            self.consumers.clone(),
        ))
    }

    /// Cria o `AgentCommandDispatcher` que recebe `FirewallTrafficLive` e `FirewallTrafficRollup`.
    #[must_use]
    pub fn agent_dispatcher(&self) -> Arc<FirewallAgentTrafficDispatcher> {
        Arc::new(FirewallAgentTrafficDispatcher {
            service: self.clone(),
        })
    }

    /// Publica `firewall:traffic_snapshot` (cache SSE, quando devido) e
    /// `firewall:traffic_frame` (efêmero `<= 6 KiB`) para um alvo quando há assinante.
    pub fn publish_target_sse(&self, ctx: &AppContext, target_id: i64, now: DateTime<Utc>) {
        let Ok(bus) = EventBus::from_context(ctx) else {
            return;
        };
        let Some((snapshot, frame)) =
            self.memory
                .build_sse_payloads(target_id, now, self.geoip.is_available())
        else {
            return;
        };
        if let Some(snapshot) = snapshot {
            if let Ok(snap_val) = serde_json::to_value(&snapshot) {
                bus.publish_snapshot(
                    TRAFFIC_SNAPSHOT_EVENT,
                    traffic_snapshot_key(target_id),
                    snap_val,
                );
            }
        }
        if let Ok(frame_val) = serde_json::to_value(&frame) {
            bus.publish_ephemeral(TRAFFIC_FRAME_EVENT, frame_val);
        }
    }

    /// Processa uma amostra live recebida de um agente Debian (`Body::Event`).
    pub async fn handle_agent_live(
        &self,
        ctx: &AppContext,
        probe_id: i64,
        sample: &FirewallTrafficLiveSample,
    ) {
        let Some(target_id) = self.memory.target_for_probe(probe_id) else {
            return;
        };
        let now = sample.collected_at;
        let deltas: Vec<NormalizedFlowDelta> = sample
            .flows
            .iter()
            .filter_map(|f| {
                let src_ip: IpAddr = f.src_ip.parse().ok()?;
                let dst_ip: IpAddr = f.dst_ip.parse().ok()?;
                let verdict = if f.nat_target.is_some() {
                    TrafficVerdict::Nat
                } else {
                    TrafficVerdict::Allow
                };
                Some(NormalizedFlowDelta {
                    target_id,
                    observed_at: now,
                    src_ip,
                    dst_ip,
                    src_port: (f.src_port > 0).then_some(f.src_port),
                    dst_port: (f.dst_port > 0).then_some(f.dst_port),
                    proto: f.proto.to_ascii_lowercase(),
                    in_iface: None,
                    out_iface: None,
                    verdict,
                    nat_target: f.nat_target.clone(),
                    rule_id: None,
                    delta_bytes_out: f.bytes_out,
                    delta_bytes_in: f.bytes_in,
                    delta_packets_out: f.packets_out,
                    delta_packets_in: f.packets_in,
                    conns: f.conns.max(1),
                    is_new: true,
                    is_short: f.packets_out.saturating_add(f.packets_in) <= 4
                        && f.bytes_out.saturating_add(f.bytes_in) < 4096,
                    blocked_hits: 0,
                    tcp_state: f.tcp_state.clone(),
                })
            })
            .collect();

        let rule_hits: Vec<RuleHitDelta> = self.memory.resolve_rule_hits(
            target_id,
            sample
                .rule_counters
                .iter()
                .map(|c| RuleHitDelta {
                    rule_id: c.rule_id.clone(),
                    delta_packets: c.packets,
                    delta_bytes: c.bytes,
                })
                .collect(),
        );

        let usage_pct = if sample.conntrack_max > 0 {
            ((sample.conntrack_count as f64 / sample.conntrack_max as f64) * 100.0) as f32
        } else {
            0.0
        };
        let fallback_bytes: u64 = rule_hits.iter().map(|r| r.delta_bytes).sum();
        let dt = (sample.interval_ms.max(1000) as f64) / 1000.0;
        let fallback_bps = (fallback_bytes > 0).then(|| (fallback_bytes as f64 * 8.0) / dt);

        self.memory.update_target_meta(
            target_id,
            TargetMetaUpdate {
                conntrack_accounting: Some(sample.conntrack_accounting),
                active_conns: Some(u32::try_from(sample.conntrack_count).unwrap_or(u32::MAX)),
                conntrack_usage_pct: Some(usage_pct),
                fallback_allowed_bps: fallback_bps,
                ..Default::default()
            },
        );
        self.memory.record_deltas(target_id, &deltas, &self.geoip);

        if Interests::from_context(ctx).is_watched_anywhere(interest::FIREWALL_TRAFFIC) {
            self.publish_target_sse(ctx, target_id, now);
        }

        let window_secs = u32::try_from((sample.interval_ms / 1000).max(1)).unwrap_or(2);
        if let Some(mut summary) = self.memory.build_detection_summary(
            target_id,
            now,
            window_secs,
            TrafficSourceKind::Live,
            rule_hits,
            Vec::new(),
        ) {
            merge_agent_live_packet_deltas(
                &mut summary.zone_counters,
                sample,
                f64::from(window_secs),
            );
            self.consumers.dispatch_window(&summary).await;
        }
    }

    /// Processa um rollup de 1 minuto entregue com confirmação (`Body::Delivery`)
    /// por um agente Debian (24/7 mesmo sem abas abertas).
    pub async fn handle_agent_rollup(
        &self,
        ctx: &AppContext,
        probe_id: i64,
        rollup: &FirewallTrafficRollupPayload,
        received_at: DateTime<Utc>,
    ) -> AppResult<()> {
        let Some(target_id) = self.memory.target_for_probe(probe_id) else {
            return Ok(());
        };

        let zone_summary = ZoneCounterSummary {
            zone_id: "_all".to_string(),
            direction: crate::model::RuleDirection::Forward,
            allowed_bytes: rollup.allowed_bytes,
            allowed_packets: rollup.allowed_packets,
            allowed_pps: rollup.allowed_packets as f64 / 60.0,
            dropped_packets: rollup.blocked_packets,
            dropped_pps: rollup.blocked_packets as f64 / 60.0,
            rejected_packets: rollup.rejected_packets,
            rejected_pps: rollup.rejected_packets as f64 / 60.0,
            syn_packets: rollup.syn_packets,
            syn_pps: rollup.syn_packets as f64 / 60.0,
            udp_packets: rollup.udp_packets,
            udp_pps: rollup.udp_packets as f64 / 60.0,
            icmp_packets: rollup.icmp_packets,
            icmp_pps: rollup.icmp_packets as f64 / 60.0,
            invalid_packets: rollup.invalid_packets,
            invalid_pps: rollup.invalid_packets as f64 / 60.0,
            new_conns: rollup.new_conns,
            new_conns_per_sec: f64::from(rollup.new_conns) / 60.0,
            active_conns: rollup.active_conns_max,
            conntrack_usage_pct: rollup.conntrack_usage_pct,
        };

        let rule_hits: Vec<RuleHitDelta> = self.memory.resolve_rule_hits(
            target_id,
            rollup
                .rule_counters
                .iter()
                .map(|c| RuleHitDelta {
                    rule_id: c.rule_id.clone(),
                    delta_packets: c.packets,
                    delta_bytes: c.bytes,
                })
                .collect(),
        );

        store::save_traffic_1m(
            &ctx.db,
            target_id,
            rollup.bucket_at,
            &[zone_summary],
            received_at,
        )
        .await?;
        store::save_rule_hits_1m(
            &ctx.db,
            target_id,
            rollup.bucket_at,
            &rule_hits,
            received_at,
        )
        .await?;

        // Alimenta top_flows no agregador + detectores 24/7.
        let deltas: Vec<NormalizedFlowDelta> = rollup
            .top_flows
            .iter()
            .filter_map(|f| {
                let src_ip: IpAddr = f.src_ip.parse().ok()?;
                let dst_ip: IpAddr = f.dst_ip.parse().ok()?;
                Some(NormalizedFlowDelta {
                    target_id,
                    observed_at: received_at,
                    src_ip,
                    dst_ip,
                    src_port: (f.src_port > 0).then_some(f.src_port),
                    dst_port: (f.dst_port > 0).then_some(f.dst_port),
                    proto: f.proto.to_ascii_lowercase(),
                    in_iface: None,
                    out_iface: None,
                    verdict: if f.nat_target.is_some() {
                        TrafficVerdict::Nat
                    } else {
                        TrafficVerdict::Allow
                    },
                    nat_target: f.nat_target.clone(),
                    rule_id: None,
                    delta_bytes_out: f.bytes_out,
                    delta_bytes_in: f.bytes_in,
                    delta_packets_out: f.packets_out,
                    delta_packets_in: f.packets_in,
                    conns: f.conns.max(1),
                    is_new: true,
                    is_short: false,
                    blocked_hits: 0,
                    tcp_state: f.tcp_state.clone(),
                })
            })
            .collect();
        self.memory.record_deltas(target_id, &deltas, &self.geoip);

        if let Some(summary) = self.memory.build_detection_summary(
            target_id,
            received_at,
            60,
            TrafficSourceKind::Rollup1m,
            rule_hits,
            Vec::new(),
        ) {
            self.consumers.dispatch_window(&summary).await;
        }
        Ok(())
    }

    /// Inicia o laço coordenador de interesse SSE (`Interests::FIREWALL_TRAFFIC`)
    /// para ligar/desligar `Command::SetFirewallLive` nos agentes Debian conectados
    /// a este processo e anunciar `Notice::InterestActive` via `LISTEN`/`NOTIFY`.
    pub fn spawn_live_coordinator(&self, ctx: AppContext, shutdown: CancellationToken) {
        let service = self.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(LIVE_CHECK_INTERVAL);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let mut last_local_announce = Instant::now() - INTEREST_ANNOUNCE_INTERVAL;
            let mut local_was_active = false;
            let mut empty_since: Option<Instant> = None;

            loop {
                tokio::select! {
                    () = shutdown.cancelled() => break,
                    _ = ticker.tick() => {}
                }
                let interests = Interests::from_context(&ctx);
                let local_watching = interests.is_watched(interest::FIREWALL_TRAFFIC);

                // Anuncia/desanuncia interesse local no canal PG NOTIFY (ADR 025).
                if let Ok(bus) = EventBus::from_context(&ctx) {
                    if local_watching
                        && (!local_was_active
                            || last_local_announce.elapsed() >= INTEREST_ANNOUNCE_INTERVAL)
                    {
                        bus.announce(Notice::InterestActive {
                            origin: bus.origin().to_string(),
                            interest: interest::FIREWALL_TRAFFIC.to_string(),
                            active: true,
                            ttl_secs: INTEREST_TTL_SECS,
                        });
                        last_local_announce = Instant::now();
                    } else if !local_watching && local_was_active {
                        bus.announce(Notice::InterestActive {
                            origin: bus.origin().to_string(),
                            interest: interest::FIREWALL_TRAFFIC.to_string(),
                            active: false,
                            ttl_secs: 0,
                        });
                    }
                }
                local_was_active = local_watching;

                let anywhere = interests.is_watched_anywhere(interest::FIREWALL_TRAFFIC);
                let currently_on = service.live_active.load(Ordering::Acquire);

                if anywhere {
                    empty_since = None;
                    service.live_active.store(true, Ordering::Release);
                    service.sync_live_sessions(&ctx);
                } else if currently_on {
                    let since = *empty_since.get_or_insert_with(Instant::now);
                    if since.elapsed() >= Duration::from_secs(LIVE_GRACE_SECS) {
                        service.live_active.store(false, Ordering::Release);
                        empty_since = None;
                        if let Ok(mut notified) = service.live_notified_sessions.lock() {
                            notified.clear();
                        }
                        broadcast_set_firewall_live(&ctx, desired_firewall_live_interval(false));
                    }
                }
            }
        });
    }

    /// Sobe o laço live OpenWrt/MikroTik **somente no líder** (`LeaderRole::Scheduler`),
    /// acionado por `Interests::is_watched_anywhere(FIREWALL_TRAFFIC)` (ADR 025).
    pub fn spawn_leader_remote_live(&self, ctx: AppContext, shutdown: CancellationToken) {
        let service = self.clone();
        tokio::spawn(async move {
            loop {
                if shutdown.is_cancelled() {
                    break;
                }
                let watching =
                    Interests::from_context(&ctx).is_watched_anywhere(interest::FIREWALL_TRAFFIC);
                if !watching {
                    tokio::select! {
                        () = shutdown.cancelled() => break,
                        () = tokio::time::sleep(LIVE_CHECK_INTERVAL) => continue,
                    }
                }
                let started = Instant::now();
                let now = Utc::now();
                if let Ok(outcomes) = poll_all_remote_targets(
                    &ctx,
                    &service.memory,
                    &service.geoip,
                    &service.consumers,
                    &service.in_flight,
                    true,
                    now,
                )
                .await
                {
                    for outcome in outcomes {
                        service.publish_target_sse(&ctx, outcome.target_id, now);
                    }
                }
                let wait = REMOTE_LIVE_INTERVAL
                    .saturating_sub(started.elapsed())
                    .max(Duration::from_secs(1));
                tokio::select! {
                    () = shutdown.cancelled() => break,
                    () = tokio::time::sleep(wait) => {}
                }
            }
        });
    }

    /// Sobe o receptor UDP NetFlow v5/v9 + IPFIX na central (se `FLOW_COLLECTOR_ENABLED=true`,
    /// porta > 1024, `CapEff` zerado — nunca no agente).
    ///
    /// Alimenta o pipeline 24/7 (detectores a cada 10 s e persistência 1m a cada
    /// troca de minuto mesmo sem abas abertas) e publica SSE quando há assinantes.
    pub async fn spawn_flow_collector_if_enabled(
        &self,
        ctx: AppContext,
        shutdown: CancellationToken,
    ) -> std::io::Result<Option<SocketAddr>> {
        #[derive(Default)]
        struct FlowTargetCadence {
            last_sse_at: Option<DateTime<Utc>>,
            last_detect_at: Option<DateTime<Utc>>,
            last_persisted_minute: Option<i64>,
        }

        let cfg = FlowCollectorConfig::from_env();
        if !cfg.enabled {
            return Ok(None);
        }
        let bind_addr = SocketAddr::from(([0, 0, 0, 0], cfg.port));
        let mem_for_resolver = self.memory.clone();
        let service = self.clone();
        let cadence_by_target: Arc<Mutex<HashMap<i64, FlowTargetCadence>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let addr = spawn_udp_collector(
            bind_addr,
            Arc::new(move |ip| mem_for_resolver.target_for_exporter_ip(ip)),
            Arc::new(move |target_id, flows| {
                let now = Utc::now();
                service.memory.mark_traffic_flow_seen(target_id, now);
                service
                    .memory
                    .record_deltas(target_id, &flows, &service.geoip);

                let (publish_sse, run_detect, persist_1m) = {
                    let mut guard = cadence_by_target
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let entry = guard.entry(target_id).or_default();
                    let sse = entry
                        .last_sse_at
                        .is_none_or(|t| (now - t) >= chrono::Duration::seconds(2));
                    if sse {
                        entry.last_sse_at = Some(now);
                    }
                    let detect = entry
                        .last_detect_at
                        .is_none_or(|t| (now - t) >= chrono::Duration::seconds(10));
                    if detect {
                        entry.last_detect_at = Some(now);
                    }
                    let cur_minute = now.timestamp().div_euclid(60);
                    let persist = entry.last_persisted_minute.is_none_or(|m| m < cur_minute);
                    if persist {
                        entry.last_persisted_minute = Some(cur_minute);
                    }
                    (sse, detect, persist)
                };

                if publish_sse
                    && Interests::from_context(&ctx).is_watched_anywhere(interest::FIREWALL_TRAFFIC)
                {
                    service.publish_target_sse(&ctx, target_id, now);
                }

                if run_detect || persist_1m {
                    if let Some(summary) = service.memory.build_detection_summary(
                        target_id,
                        now,
                        60,
                        TrafficSourceKind::TrafficFlow,
                        Vec::new(),
                        Vec::new(),
                    ) {
                        let consumers = service.consumers.clone();
                        let db = ctx.db.clone();
                        tokio::spawn(async move {
                            if persist_1m {
                                let _ = store::save_traffic_1m(
                                    &db,
                                    target_id,
                                    now,
                                    &summary.zone_counters,
                                    now,
                                )
                                .await;
                            }
                            if run_detect {
                                consumers.dispatch_window(&summary).await;
                            }
                        });
                    }
                }
            }),
            shutdown,
        )
        .await?;
        tracing::info!(%addr, "coletor NetFlow/IPFIX do Firewall escutando em UDP");
        Ok(Some(addr))
    }

    /// Garante que uma sessão de agente conectada/reconectada receba
    /// `Command::SetFirewallLive` quando há assinante SSE ativo (BT-02).
    pub fn ensure_session_live(&self, session: &Arc<AgentSession>) {
        if !session.allows(Permission::FirewallRead) {
            return;
        }
        let probe_id = session.probe_id;
        let connected_at = session.connected_at;
        {
            let mut notified = self
                .live_notified_sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if notified.get(&probe_id) == Some(&connected_at) {
                return;
            }
            notified.insert(probe_id, connected_at);
        }
        let session = Arc::clone(session);
        let notified_map = Arc::clone(&self.live_notified_sessions);
        tokio::spawn(async move {
            let interval_ms = desired_firewall_live_interval(true);
            if session
                .request(Command::SetFirewallLive { interval_ms }, CONTROL_TIMEOUT)
                .await
                .is_err()
            {
                // Permite nova tentativa no próximo tick se o pedido falhar.
                let mut notified = notified_map
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if notified.get(&probe_id) == Some(&connected_at) {
                    notified.remove(&probe_id);
                }
            }
        });
    }

    /// Sincroniza todas as sessões atualmente conectadas no `AgentHub` enquanto
    /// há assinantes SSE ativos, reativando imediatamente agentes que reconectaram.
    fn sync_live_sessions(&self, ctx: &AppContext) {
        let Ok(hub) = AgentHub::from_context(ctx) else {
            return;
        };
        let sessions = hub.sessions();
        let active: HashMap<i64, DateTime<Utc>> = sessions
            .iter()
            .map(|s| (s.probe_id, s.connected_at))
            .collect();
        {
            let mut notified = self
                .live_notified_sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            notified.retain(|pid, conn_at| active.get(pid) == Some(conn_at));
        }
        for session in sessions {
            self.ensure_session_live(&session);
        }
    }
}

/// Incorpora os deltas de pacotes de controle/bloqueio reportados pelo agente
/// em `FirewallTrafficLiveSample` ao resumo de zona `_all` dos detectores.
fn merge_agent_live_packet_deltas(
    zone_counters: &mut Vec<ZoneCounterSummary>,
    sample: &FirewallTrafficLiveSample,
    dt_secs: f64,
) {
    let has_any = sample.dropped_packets > 0
        || sample.rejected_packets > 0
        || sample.syn_packets > 0
        || sample.udp_packets > 0
        || sample.icmp_packets > 0
        || sample.invalid_packets > 0;
    if !has_any {
        return;
    }
    let dt = dt_secs.max(1.0);
    let entry = if let Some(existing) = zone_counters
        .iter_mut()
        .find(|z| z.zone_id == "_all" && z.direction == crate::model::RuleDirection::Forward)
    {
        existing
    } else {
        zone_counters.push(ZoneCounterSummary {
            zone_id: "_all".to_string(),
            direction: crate::model::RuleDirection::Forward,
            allowed_bytes: 0,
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
            active_conns: u32::try_from(sample.conntrack_count).unwrap_or(u32::MAX),
            conntrack_usage_pct: if sample.conntrack_max > 0 {
                ((sample.conntrack_count as f64 / sample.conntrack_max as f64) * 100.0) as f32
            } else {
                0.0
            },
        });
        zone_counters.last_mut().expect("acabou de inserir")
    };
    entry.dropped_packets = entry.dropped_packets.max(sample.dropped_packets);
    entry.dropped_pps = (entry.dropped_packets as f64 / dt * 100.0).round() / 100.0;
    entry.rejected_packets = entry.rejected_packets.max(sample.rejected_packets);
    entry.rejected_pps = (entry.rejected_packets as f64 / dt * 100.0).round() / 100.0;
    entry.syn_packets = entry.syn_packets.max(sample.syn_packets);
    entry.syn_pps = (entry.syn_packets as f64 / dt * 100.0).round() / 100.0;
    entry.udp_packets = entry.udp_packets.max(sample.udp_packets);
    entry.udp_pps = (entry.udp_packets as f64 / dt * 100.0).round() / 100.0;
    entry.icmp_packets = entry.icmp_packets.max(sample.icmp_packets);
    entry.icmp_pps = (entry.icmp_packets as f64 / dt * 100.0).round() / 100.0;
    entry.invalid_packets = entry.invalid_packets.max(sample.invalid_packets);
    entry.invalid_pps = (entry.invalid_packets as f64 / dt * 100.0).round() / 100.0;
}

fn broadcast_set_firewall_live(ctx: &AppContext, interval_ms: u64) {
    let Ok(hub) = AgentHub::from_context(ctx) else {
        return;
    };
    for session in hub.sessions() {
        if !session.allows(Permission::FirewallRead) {
            continue;
        }
        tokio::spawn(async move {
            let _ = session
                .request(Command::SetFirewallLive { interval_ms }, CONTROL_TIMEOUT)
                .await;
        });
    }
}

/// Despachante de eventos de tráfego dos agentes Debian (`AgentCommandDispatcher`).
pub struct FirewallAgentTrafficDispatcher {
    service: FirewallTrafficService,
}

#[async_trait]
impl AgentCommandDispatcher for FirewallAgentTrafficDispatcher {
    async fn dispatch(&self, ctx: &AppContext, session: &Arc<AgentSession>) -> AppResult<()> {
        if self.service.live_active.load(Ordering::Acquire)
            || Interests::from_context(ctx).is_watched_anywhere(interest::FIREWALL_TRAFFIC)
        {
            self.service.ensure_session_live(session);
        }
        Ok(())
    }

    async fn receive(
        &self,
        ctx: &AppContext,
        probe_id: i64,
        event: &AgentEvent,
    ) -> AppResult<bool> {
        match event {
            AgentEvent::FirewallTrafficLive { snapshot } => {
                self.service
                    .handle_agent_live(ctx, probe_id, snapshot)
                    .await;
                Ok(true)
            }
            AgentEvent::FirewallTrafficRollup { rollup } => {
                self.service
                    .handle_agent_rollup(ctx, probe_id, rollup, Utc::now())
                    .await?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}

/// Rotina 24/7 no líder para coleta leve de 60 s dos roteadores OpenWrt/MikroTik.
pub struct FirewallRemoteBackgroundRoutine;

#[async_trait]
impl Routine for FirewallRemoteBackgroundRoutine {
    fn name(&self) -> &'static str {
        "firewall_remote_traffic_60s"
    }

    fn area(&self) -> Area {
        Area::Core
    }

    async fn run(&self, ctx: &AppContext, cycle: Cycle) -> AppResult<()> {
        if !cadence::is_due(self.name(), REMOTE_BG_CADENCE_SECS, cycle.now) {
            return Ok(());
        }
        let Some(service) = FirewallTrafficService::from_context(ctx) else {
            return Ok(());
        };
        let _ = poll_all_remote_targets(
            ctx,
            &service.memory,
            &service.geoip,
            &service.consumers,
            &service.in_flight,
            false,
            cycle.now,
        )
        .await?;
        Ok(())
    }
}

/// Verifica se o GeoIP está habilitado no banco e carrega o estado inicial.
pub async fn init_geoip_setting(ctx: &AppContext, service: &FirewallTrafficService) {
    let enabled = geoip::load_enabled_setting(&ctx.db).await;
    service.geoip.set_enabled_in_memory(enabled);
}

fn parse_driver_kind(raw: &str) -> Option<DriverKind> {
    match raw {
        "debian_nftables" => Some(DriverKind::DebianNftables),
        "openwrt_fw4" => Some(DriverKind::OpenwrtFw4),
        "mikrotik_routeros" => Some(DriverKind::MikrotikRouterOs),
        _ => None,
    }
}

/// Carrega todos os `firewall_targets` habilitados, revisões efetivas, vínculos
/// `probe_id`/`device_id`/`exporter_ip` e o inventário de `devices` para
/// [`FirewallTrafficMemory`].
pub async fn sync_targets_from_db<C: ConnectionTrait>(
    db: &C,
    memory: &FirewallTrafficMemory,
) -> AppResult<usize> {
    let all_devices = devices::Entity::find().all(db).await?;
    let mut inventory = HashMap::with_capacity(all_devices.len());
    let mut device_ip_by_id: HashMap<i64, IpAddr> = HashMap::with_capacity(all_devices.len());
    for dev in all_devices {
        if let Some(ip) = dev
            .ip_address
            .as_deref()
            .and_then(|raw| raw.trim().parse::<IpAddr>().ok())
        {
            device_ip_by_id.insert(dev.id, ip);
            inventory.insert(
                ip,
                DeviceHint {
                    device_id: dev.id,
                    name: dev.name,
                },
            );
        }
    }
    memory.replace_inventory(inventory);

    let all_probes = probes::Entity::find().all(db).await?;
    let probe_device_by_id: HashMap<i64, i64> = all_probes
        .into_iter()
        .filter_map(|p| p.device_id.map(|did| (p.id, did)))
        .collect();

    let all_targets = firewall_targets::Entity::find().all(db).await?;
    let rev_ids: Vec<i64> = all_targets
        .iter()
        .filter(|t| t.enabled)
        .filter_map(|t| t.applied_revision_id.or(t.desired_revision_id))
        .collect();

    let revisions_by_id: HashMap<i64, CanonicalRuleset> = if rev_ids.is_empty() {
        HashMap::new()
    } else {
        firewall_revisions::Entity::find()
            .filter(firewall_revisions::Column::Id.is_in(rev_ids))
            .all(db)
            .await?
            .into_iter()
            .filter_map(|rev| {
                serde_json::from_value::<CanonicalRuleset>(rev.canonical_json)
                    .ok()
                    .map(|rs| (rev.id, rs))
            })
            .collect()
    };

    let mut active_ids = HashSet::new();
    for target in all_targets {
        if !target.enabled {
            continue;
        }
        let Some(driver_kind) = parse_driver_kind(&target.driver_kind) else {
            continue;
        };
        let effective_device_id = target.device_id.or_else(|| {
            target
                .probe_id
                .and_then(|pid| probe_device_by_id.get(&pid).copied())
        });
        let mut local_ips = Vec::new();
        if let Some(did) = effective_device_id {
            if let Some(&ip) = device_ip_by_id.get(&did) {
                local_ips.push(ip);
            }
        }
        let ruleset = target
            .applied_revision_id
            .or(target.desired_revision_id)
            .and_then(|rid| revisions_by_id.get(&rid))
            .cloned()
            .unwrap_or_default();

        memory.upsert_target(
            target.id,
            target.name,
            driver_kind,
            effective_device_id,
            target.probe_id,
            local_ips,
            &ruleset,
        );
        active_ids.insert(target.id);
    }

    memory.retain_targets(&active_ids);
    Ok(active_ids.len())
}

/// Sincroniza um único alvo do banco em [`FirewallTrafficMemory`].
/// Retorna `Ok(true)` se o alvo ativo foi registrado/atualizado ou `Ok(false)`
/// se foi removido por não existir ou estar desabilitado.
pub async fn sync_target_from_db<C: ConnectionTrait>(
    db: &C,
    memory: &FirewallTrafficMemory,
    target_id: i64,
) -> AppResult<bool> {
    let Some(target) = firewall_targets::Entity::find_by_id(target_id)
        .one(db)
        .await?
    else {
        memory.remove_target(target_id);
        return Ok(false);
    };
    if !target.enabled {
        memory.remove_target(target_id);
        return Ok(false);
    }
    let Some(driver_kind) = parse_driver_kind(&target.driver_kind) else {
        memory.remove_target(target_id);
        return Ok(false);
    };

    let effective_device_id = match target.device_id {
        Some(did) => Some(did),
        None => match target.probe_id {
            Some(pid) => probes::Entity::find_by_id(pid)
                .one(db)
                .await?
                .and_then(|p| p.device_id),
            None => None,
        },
    };

    let mut local_ips = Vec::new();
    if let Some(did) = effective_device_id {
        if let Some(dev) = devices::Entity::find_by_id(did).one(db).await? {
            if let Some(ip) = dev
                .ip_address
                .as_deref()
                .and_then(|raw| raw.trim().parse::<IpAddr>().ok())
            {
                local_ips.push(ip);
            }
        }
    }

    let ruleset = match target.applied_revision_id.or(target.desired_revision_id) {
        Some(rev_id) => firewall_revisions::Entity::find_by_id(rev_id)
            .one(db)
            .await?
            .and_then(|rev| serde_json::from_value::<CanonicalRuleset>(rev.canonical_json).ok())
            .unwrap_or_default(),
        None => CanonicalRuleset::default(),
    };

    memory.upsert_target(
        target.id,
        target.name,
        driver_kind,
        effective_device_id,
        target.probe_id,
        local_ips,
        &ruleset,
    );
    Ok(true)
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;
    use netmonitor_core::events::{interest, EventBus, Interests};
    use sea_orm::{ActiveModelTrait, Database, Set};

    use super::*;
    use crate::{
        model::{CanonicalRuleset, DriverKind},
        traffic::{
            aggregator::MAX_FRAME_JSON_BYTES,
            model::RuleHitDelta,
            query::{self, ConnectionsQuery, HistoryQuery, RuleHitsQuery, TopQuery},
            retention::FirewallTrafficRetentionJob,
        },
    };

    #[test]
    fn interesse_sse_controla_intervalo_live_sem_polling() {
        let interests = Interests::default();
        assert_eq!(
            desired_firewall_live_interval(
                interests.is_watched_anywhere(interest::FIREWALL_TRAFFIC)
            ),
            0
        );
        let guard = interests.connect(interest::FIREWALL_TRAFFIC);
        assert_eq!(
            desired_firewall_live_interval(
                interests.is_watched_anywhere(interest::FIREWALL_TRAFFIC)
            ),
            DEBIAN_LIVE_INTERVAL_MS
        );
        drop(guard);
        assert_eq!(
            desired_firewall_live_interval(
                interests.is_watched_anywhere(interest::FIREWALL_TRAFFIC)
            ),
            0
        );

        // Interesse remoto via Notice::InterestActive (ADR 025) também ativa o líder.
        interests.apply_remote("instancia-b", interest::FIREWALL_TRAFFIC, true, 15);
        assert_eq!(
            desired_firewall_live_interval(
                interests.is_watched_anywhere(interest::FIREWALL_TRAFFIC)
            ),
            DEBIAN_LIVE_INTERVAL_MS
        );
        interests.apply_remote("instancia-b", interest::FIREWALL_TRAFFIC, false, 0);
        assert_eq!(
            desired_firewall_live_interval(
                interests.is_watched_anywhere(interest::FIREWALL_TRAFFIC)
            ),
            0
        );
    }

    #[tokio::test]
    async fn snapshot_e_frame_sse_respeitam_teto_e_atualizam_bus_sem_http() {
        let bus = EventBus::create();
        let mut rx = bus.subscribe();
        let service = FirewallTrafficService::new();
        service.memory.upsert_target(
            1,
            "srv-debian".into(),
            DriverKind::DebianNftables,
            None,
            Some(9),
            vec!["198.51.100.10".parse().unwrap()],
            &CanonicalRuleset::default(),
        );
        let now = Utc.with_ymd_and_hms(2026, 12, 30, 21, 0, 0).unwrap();
        let (snap, frame) = service
            .memory
            .build_sse_payloads(1, now, false)
            .expect("payloads");
        let snap = snap.expect("primeiro snapshot deve ser emitido");
        assert!(serde_json::to_vec(&frame).unwrap().len() <= MAX_FRAME_JSON_BYTES);

        bus.publish_snapshot(
            TRAFFIC_SNAPSHOT_EVENT,
            traffic_snapshot_key(1),
            serde_json::to_value(&snap).unwrap(),
        );
        bus.publish_ephemeral(TRAFFIC_FRAME_EVENT, serde_json::to_value(&frame).unwrap());

        let e1 = rx.recv().await.unwrap();
        let e2 = rx.recv().await.unwrap();
        assert_eq!(e1.event_type, TRAFFIC_SNAPSHOT_EVENT);
        assert_eq!(e2.event_type, TRAFFIC_FRAME_EVENT);
        assert_eq!(bus.current_snapshots().len(), 1);
    }

    #[tokio::test]
    async fn persistencia_rollup_horario_consultas_e_retencao_em_sqlite() {
        use sea_orm_migration::MigratorTrait;

        let db = Database::connect("sqlite::memory:").await.unwrap();
        crate::migrations::TestMigrator::up(&db, None)
            .await
            .unwrap();

        let now = Utc.with_ymd_and_hms(2026, 12, 30, 21, 15, 0).unwrap();
        let target = netmonitor_core::models::_entities::firewall_targets::ActiveModel {
            name: Set("srv-1".into()),
            target_kind: Set("linux_agent".into()),
            driver_kind: Set("debian_nftables".into()),
            enabled: Set(true),
            coexistence_mode: Set("coexist_isolated_table".into()),
            management_guard_json: Set(serde_json::json!({})),
            drift_status: Set("synced".into()),
            created_at: Set(now.fixed_offset()),
            updated_at: Set(now.fixed_offset()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();

        let zone = ZoneCounterSummary {
            zone_id: "wan".into(),
            direction: crate::model::RuleDirection::Forward,
            allowed_bytes: 600_000,
            allowed_packets: 500,
            allowed_pps: 8.33,
            dropped_packets: 30,
            dropped_pps: 0.5,
            rejected_packets: 6,
            rejected_pps: 0.1,
            syn_packets: 40,
            syn_pps: 0.67,
            udp_packets: 100,
            udp_pps: 1.67,
            icmp_packets: 5,
            icmp_pps: 0.08,
            invalid_packets: 2,
            invalid_pps: 0.03,
            new_conns: 12,
            new_conns_per_sec: 0.2,
            active_conns: 50,
            conntrack_usage_pct: 1.5,
        };

        // Upsert idempotente 2x no mesmo minuto
        assert_eq!(
            store::save_traffic_1m(&db, target.id, now, std::slice::from_ref(&zone), now)
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            store::save_traffic_1m(&db, target.id, now, &[zone], now)
                .await
                .unwrap(),
            1
        );

        let hits = vec![
            RuleHitDelta {
                rule_id: "rule-a".into(),
                delta_packets: 120,
                delta_bytes: 48_000,
            },
            RuleHitDelta {
                rule_id: "rule-zero".into(),
                delta_packets: 0,
                delta_bytes: 0,
            },
        ];
        assert_eq!(
            store::save_rule_hits_1m(&db, target.id, now, &hits, now)
                .await
                .unwrap(),
            1,
            "regra sem acertos não grava linha"
        );

        assert_eq!(store::rollup_hourly(&db, now, 2).await.unwrap(), 1);

        // Consultas sob demanda
        let hist_1m = query::history(&db, target.id, HistoryQuery::default(), now)
            .await
            .unwrap();
        assert_eq!(hist_1m.points.len(), 1);
        let hist_1h = query::history(
            &db,
            target.id,
            HistoryQuery {
                granularity: Some("1h".into()),
                ..Default::default()
            },
            now,
        )
        .await
        .unwrap();
        assert_eq!(hist_1h.points.len(), 1);

        let rh = query::rule_hits(&db, target.id, RuleHitsQuery::default(), now)
            .await
            .unwrap();
        assert_eq!(rh.len(), 1);
        assert_eq!(rh[0].rule_id, "rule-a");
        assert_eq!(rh[0].packets, 120);

        let mem = FirewallTrafficMemory::new();
        let top_rules = query::top(
            &db,
            &mem,
            target.id,
            TopQuery {
                by: Some("rules".into()),
                ..Default::default()
            },
            now,
        )
        .await
        .unwrap();
        assert_eq!(top_rules.items.len(), 1);

        let page = query::connections(&mem, target.id, &ConnectionsQuery::default());
        assert_eq!(page.meta.total, 0);

        // Retenção apaga registros vencidos (> 14d para 1m/hits e > 120d para hourly)
        let job = FirewallTrafficRetentionJob;
        let deleted = netmonitor_core::routines::RetentionJob::prune(
            &job,
            &db,
            now + chrono::Duration::days(200),
        )
        .await
        .unwrap();
        assert_eq!(deleted, 3);
    }

    #[tokio::test]
    async fn sync_targets_from_db_hidrata_indices_inventario_e_remove_desabilitados() {
        use sea_orm_migration::MigratorTrait;

        let db = Database::connect("sqlite::memory:").await.unwrap();
        crate::migrations::TestMigrator::up(&db, None)
            .await
            .unwrap();
        let now = Utc.with_ymd_and_hms(2026, 12, 30, 21, 0, 0).unwrap();

        let dev = devices::ActiveModel {
            name: Set("edge-debian".into()),
            r#type: Set("server".into()),
            ip_address: Set(Some("198.51.100.10".into())),
            is_monitored: Set(true),
            snmp_enabled: Set(false),
            snmp_poll_interval_seconds: Set(60),
            status: Set("up".into()),
            created_at: Set(now.fixed_offset()),
            updated_at: Set(now.fixed_offset()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();

        let probe = probes::ActiveModel {
            name: Set("agent-edge".into()),
            token_hash: Set("hash-edge".into()),
            status: Set("online".into()),
            device_id: Set(Some(dev.id)),
            created_at: Set(now.fixed_offset()),
            updated_at: Set(now.fixed_offset()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();

        let target = firewall_targets::ActiveModel {
            name: Set("Firewall Debian".into()),
            target_kind: Set("linux_agent".into()),
            driver_kind: Set("debian_nftables".into()),
            probe_id: Set(Some(probe.id)),
            device_id: Set(None), // deve herdar device_id pelo probe
            enabled: Set(true),
            coexistence_mode: Set("coexist_isolated_table".into()),
            management_guard_json: Set(serde_json::json!({})),
            drift_status: Set("in_sync".into()),
            created_at: Set(now.fixed_offset()),
            updated_at: Set(now.fixed_offset()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();

        let service = FirewallTrafficService::new();
        let synced = service.sync_targets_from_db(&db).await.unwrap();
        assert_eq!(synced, 1);
        assert_eq!(service.memory.target_for_probe(probe.id), Some(target.id));
        assert_eq!(service.memory.target_for_device(dev.id), Some(target.id));
        assert_eq!(
            service
                .memory
                .target_for_exporter_ip("198.51.100.10".parse().unwrap()),
            Some(target.id)
        );

        // Desabilitar o alvo e sincronizar unitariamente remove-o da memória.
        let mut active: firewall_targets::ActiveModel = target.into();
        let tid = active.id.clone().unwrap();
        active.enabled = Set(false);
        active.update(&db).await.unwrap();

        let kept = service.sync_target_from_db(&db, tid).await.unwrap();
        assert!(!kept);
        assert_eq!(service.memory.target_for_probe(probe.id), None);
        assert_eq!(service.memory.target_for_device(dev.id), None);
    }

    #[tokio::test]
    async fn ensure_session_live_reenvia_comando_em_reconexao_e_evita_duplicatas() {
        use agent_protocol::{Body, Capability, Hello, PROTOCOL_VERSION};
        use tokio::sync::mpsc;

        let service = FirewallTrafficService::new();
        let make_hello = || Hello {
            protocol: PROTOCOL_VERSION,
            agent_version: "test".into(),
            hostname: "srv-debian".into(),
            os: "linux".into(),
            arch: "x86_64".into(),
            in_container: false,
            policy: vec![Permission::FirewallRead],
            docker: Capability::default(),
            compose: Capability::default(),
        };

        // 1ª conexão: deve enviar SetFirewallLive uma única vez mesmo se chamado 2x.
        let (tx1, mut rx1) = mpsc::channel(8);
        let s1 = Arc::new(AgentSession::new(42, "srv-debian", make_hello(), tx1));
        service.ensure_session_live(&s1);
        service.ensure_session_live(&s1);
        let env1 = tokio::time::timeout(Duration::from_secs(1), rx1.recv())
            .await
            .expect("timeout env1")
            .expect("comando enviado");
        assert!(matches!(
            env1.body,
            Body::Request {
                command: Command::SetFirewallLive {
                    interval_ms: DEBIAN_LIVE_INTERVAL_MS
                },
                ..
            }
        ));
        assert!(rx1.try_recv().is_err(), "não deve duplicar na mesma sessão");

        // 2ª conexão (mesmo probe_id após reconectar com novo connected_at): deve reenviar!
        tokio::time::sleep(Duration::from_millis(5)).await;
        let (tx2, mut rx2) = mpsc::channel(8);
        let s2 = Arc::new(AgentSession::new(42, "srv-debian", make_hello(), tx2));
        service.ensure_session_live(&s2);
        let env2 = tokio::time::timeout(Duration::from_secs(1), rx2.recv())
            .await
            .expect("timeout env2")
            .expect("comando reenviado na reconexão");
        assert!(matches!(
            env2.body,
            Body::Request {
                command: Command::SetFirewallLive {
                    interval_ms: DEBIAN_LIVE_INTERVAL_MS
                },
                ..
            }
        ));
    }
}
