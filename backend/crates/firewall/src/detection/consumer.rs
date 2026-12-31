//! Ponte entre `traffic/` (`FirewallTrafficConsumer`) + `SyslogObserver` e o
//! [`DetectionEngine`].
//!
//! - `DetectionTrafficConsumer`: implementa [`FirewallTrafficConsumer`] para
//!   receber drops em tempo real (`on_drop_event`) e janelas agregadas 24/7 ou
//!   live (`on_flow_window`), carregando o contexto do alvo e entregando
//!   [`crate::detection::FirewallThreatDataset`] ao motor de alertas.
//! - `DetectionSyslogObserver`: implementa [`SyslogObserver`] (O(1), sem I/O
//!   bloqueante na ingestão) para capturar falhas/sucessos de login
//!   (OpenSSH/Dropbear/MikroTik WinBox/SSH/API) e alterações de configuração
//!   para correlação de drift.

use std::{
    collections::HashMap,
    net::IpAddr,
    sync::{Arc, RwLock, Weak},
    time::{Duration, Instant},
};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use loco_rs::app::{AppContext, SharedStore};
use netmonitor_core::syslog::{SyslogObservation, SyslogObserver};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};

use crate::{
    detection::{
        detectors::{brute_force, port_scan},
        known_services, suppressions_service,
        syslog_parser::{parse_auth_log, parse_config_change_log, AuthLogEvent},
        types::{
            AuthPortBurst, DetectionWindowInput, DropEventSignal, DynamicAddressListHit,
            EgressFlowSample, InboundAcceptedPort, TcpFlags, TopDropSource, ZoneCounterWindow,
        },
        DetectionEngine, NativeAllowlist, SuppressionRule,
    },
    entities::firewall_targets,
    model::Protocol,
    traffic::{FirewallDropEvent, FirewallTrafficConsumer, FlowWindowSummary},
};

/// TTL do cache leve de metadados + supressões por alvo no worker de drops em tempo real.
const DROP_META_CACHE_TTL: Duration = Duration::from_secs(30);

struct CachedDropTargetContext {
    target_name: String,
    site_id: Option<i64>,
    device_id: Option<i64>,
    enabled: bool,
    total_targets_in_fleet: usize,
    suppressions: Vec<SuppressionRule>,
    fetched_at: Instant,
}

/// Referência fraca a [`AppContext`]: guarda `Weak<SharedStore>` em vez de
/// `Arc<SharedStore>`, evitando ciclo de referência quando o consumidor ou o
/// observador de syslog mora dentro do próprio `ctx.shared_store` (ADR 007).
#[derive(Clone)]
struct WeakAppContext {
    environment: loco_rs::environment::Environment,
    db: sea_orm::DatabaseConnection,
    queue_provider: Option<Arc<loco_rs::bgworker::Queue>>,
    config: loco_rs::config::Config,
    mailer: Option<loco_rs::mailer::EmailSender>,
    storage: Arc<loco_rs::storage::Storage>,
    cache: Arc<loco_rs::cache::Cache>,
    shared_store: Weak<SharedStore>,
}

impl WeakAppContext {
    fn from_context(ctx: &AppContext) -> Self {
        Self {
            environment: ctx.environment.clone(),
            db: ctx.db.clone(),
            queue_provider: ctx.queue_provider.clone(),
            config: ctx.config.clone(),
            mailer: ctx.mailer.clone(),
            storage: Arc::clone(&ctx.storage),
            cache: Arc::clone(&ctx.cache),
            shared_store: Arc::downgrade(&ctx.shared_store),
        }
    }

    fn upgrade(&self) -> Option<AppContext> {
        let shared_store = self.shared_store.upgrade()?;
        let mut builder = AppContext::builder(
            self.environment.clone(),
            self.db.clone(),
            self.config.clone(),
        )
        .storage(Arc::clone(&self.storage))
        .cache(Arc::clone(&self.cache))
        .shared_store(shared_store);
        if let Some(qp) = &self.queue_provider {
            builder = builder.queue_provider(Arc::clone(qp));
        }
        if let Some(mailer) = &self.mailer {
            builder = builder.mailer(mailer.clone());
        }
        Some(builder.build())
    }
}

/// Consumidor de tráfego que alimenta os detectores de ameaça 24/7 e live.
pub struct DetectionTrafficConsumer {
    ctx: WeakAppContext,
    engine: DetectionEngine,
    allowlist: Arc<RwLock<NativeAllowlist>>,
    drop_tx: tokio::sync::mpsc::Sender<FirewallDropEvent>,
}

impl DetectionTrafficConsumer {
    #[must_use]
    pub fn new(ctx: AppContext, engine: DetectionEngine) -> Self {
        let weak_ctx = WeakAppContext::from_context(&ctx);
        let allowlist = Arc::new(RwLock::new(NativeAllowlist::default()));
        let (drop_tx, mut drop_rx) = tokio::sync::mpsc::channel::<FirewallDropEvent>(1024);
        let worker_ctx = weak_ctx.clone();
        let worker_engine = engine.clone();
        let worker_allowlist = Arc::clone(&allowlist);

        // Worker dedicado para drops em tempo real: O(1) no produtor (`try_send`),
        // consulta metadados reais do alvo, total da frota e supressões ativas
        // com cache de 30 s por alvo (sem martelar o banco sob flood).
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let mut cache: HashMap<i64, CachedDropTargetContext> = HashMap::new();
                while let Some(event) = drop_rx.recv().await {
                    let Some(live_ctx) = worker_ctx.upgrade() else {
                        break;
                    };
                    let now_mono = Instant::now();
                    let need_refresh = cache
                        .get(&event.target_id)
                        .is_none_or(|c| now_mono.saturating_duration_since(c.fetched_at) >= DROP_META_CACHE_TTL);
                    if need_refresh {
                        if let Some(loaded) =
                            load_drop_target_context(&live_ctx, event.target_id, event.occurred_at)
                                .await
                        {
                            if cache.len() >= 256 && !cache.contains_key(&event.target_id) {
                                cache.retain(|_, v| {
                                    now_mono.saturating_duration_since(v.fetched_at)
                                        < DROP_META_CACHE_TTL
                                });
                            }
                            cache.insert(event.target_id, loaded);
                        } else {
                            cache.remove(&event.target_id);
                            continue;
                        }
                    }

                    let Some(meta) = cache.get(&event.target_id) else {
                        continue;
                    };
                    if !meta.enabled {
                        continue;
                    }

                    let mut signal = convert_drop_event(&event);
                    signal.target_name.clone_from(&meta.target_name);
                    signal.site_id = meta.site_id;
                    if signal.device_id.is_none() {
                        signal.device_id = meta.device_id;
                    }

                    let current_allowlist = worker_allowlist
                        .read()
                        .map(|g| g.clone())
                        .unwrap_or_default();
                    let finding = port_scan::evaluate_drop_event(
                        &signal,
                        meta.total_targets_in_fleet,
                        worker_engine.memory(),
                        worker_engine.reputation(),
                        &current_allowlist,
                        &meta.suppressions,
                        event.occurred_at,
                    );
                    if let Some(finding) = finding {
                        let collapsed = worker_engine
                            .apply_distributed_collapse(vec![finding], event.occurred_at);
                        if let Err(error) =
                            worker_engine.deliver_findings(&live_ctx, &collapsed).await
                        {
                            tracing::warn!(%error, "falha ao entregar alerta de drop em tempo real");
                        }
                    }
                }
            });
        }

        Self {
            ctx: weak_ctx,
            engine,
            allowlist,
            drop_tx,
        }
    }

    pub fn update_allowlist(&self, next: NativeAllowlist) {
        if let Ok(mut guard) = self.allowlist.write() {
            *guard = next;
        }
    }

    fn current_allowlist(&self) -> NativeAllowlist {
        self.allowlist.read().map(|g| g.clone()).unwrap_or_default()
    }
}

async fn load_drop_target_context(
    ctx: &AppContext,
    target_id: i64,
    now: DateTime<Utc>,
) -> Option<CachedDropTargetContext> {
    let target = firewall_targets::Entity::find_by_id(target_id)
        .one(&ctx.db)
        .await
        .ok()??;
    let total_targets_in_fleet = firewall_targets::Entity::find()
        .filter(firewall_targets::Column::Enabled.eq(true))
        .all(&ctx.db)
        .await
        .map_or(1, |rows| rows.len().max(1));
    let suppressions = suppressions_service::load_active_rules(&ctx.db, target.id, now)
        .await
        .unwrap_or_default();
    Some(CachedDropTargetContext {
        target_name: target.name,
        site_id: target.site_id,
        device_id: target.device_id,
        enabled: target.enabled,
        total_targets_in_fleet,
        suppressions,
        fetched_at: Instant::now(),
    })
}

#[async_trait]
impl FirewallTrafficConsumer for DetectionTrafficConsumer {
    fn on_drop_event(&self, event: &FirewallDropEvent) {
        // O(1) sem bloquear o fluxo de ingestão; descarta excesso sob DDoS extremo.
        let _ = self.drop_tx.try_send(event.clone());
    }

    async fn on_flow_window(&self, summary: &FlowWindowSummary) {
        let Some(ctx) = self.ctx.upgrade() else {
            return;
        };
        let Ok(Some(target)) = firewall_targets::Entity::find_by_id(summary.target_id)
            .one(&ctx.db)
            .await
        else {
            return;
        };
        if !target.enabled {
            return;
        }

        let total_targets = firewall_targets::Entity::find()
            .filter(firewall_targets::Column::Enabled.eq(true))
            .all(&ctx.db)
            .await
            .map_or(1, |rows| rows.len());

        let now = summary.window_end;
        let suppressions = suppressions_service::load_active_rules(&ctx.db, target.id, now)
            .await
            .unwrap_or_default();
        let known_svcs = known_services::load_approved_keys(&ctx.db, target.id)
            .await
            .unwrap_or_default();

        let history_days = u32::try_from(
            (now - target.created_at.with_timezone(&Utc))
                .num_days()
                .max(0),
        )
        .unwrap_or(0);

        let geo_entry = self
            .engine
            .memory()
            .get_known_geo_asn(target.id, Instant::now());
        let known_countries = geo_entry
            .as_ref()
            .map(|e| e.countries.clone())
            .unwrap_or_default();
        let known_asns = geo_entry
            .as_ref()
            .map(|e| e.asns.clone())
            .unwrap_or_default();

        let input = convert_flow_window(summary, &target, total_targets, history_days);
        let allowlist = self.current_allowlist();
        let findings = self.engine.evaluate_window_pure(
            &input,
            &known_countries,
            &known_asns,
            &known_svcs,
            &[],
            &allowlist,
            &suppressions,
            now,
        );

        // Atualiza perfil histórico conhecido em memória com países/ASNs vistos.
        if !summary.egress_flows.is_empty() {
            let mut countries = known_countries;
            let mut asns = known_asns;
            for flow in &summary.egress_flows {
                if let Some(cc) = &flow.country {
                    countries.insert(cc.to_ascii_uppercase());
                }
                if let Some(asn) = flow.asn {
                    asns.insert(asn);
                }
            }
            self.engine
                .memory()
                .put_known_geo_asn(target.id, countries, asns, Instant::now());
        }

        if !findings.is_empty() {
            if let Err(error) = self.engine.deliver_findings(&ctx, &findings).await {
                tracing::warn!(
                    target_id = target.id,
                    %error,
                    "falha ao entregar alertas da janela de tráfego"
                );
            }
        }
    }
}

/// Conversão pura de [`FirewallDropEvent`] (`traffic/`) para [`DropEventSignal`].
#[must_use]
pub fn convert_drop_event(event: &FirewallDropEvent) -> DropEventSignal {
    DropEventSignal {
        target_id: event.target_id,
        target_name: format!("Alvo #{}", event.target_id),
        site_id: None,
        device_id: event.device_id,
        occurred_at: event.occurred_at,
        src_ip: event.src_ip,
        dst_ip: event.dst_ip,
        src_port: event.src_port,
        dst_port: event.dst_port,
        proto: parse_protocol(&event.proto),
        tcp_flags: event.tcp_flags.map(|f| TcpFlags {
            syn: f.syn,
            ack: f.ack,
            fin: f.fin,
            rst: f.rst,
            psh: f.psh,
            urg: f.urg,
        }),
        from_management_zone: false,
    }
}

/// Conversão pura de [`FlowWindowSummary`] (`traffic/`) para [`DetectionWindowInput`].
#[must_use]
pub fn convert_flow_window(
    summary: &FlowWindowSummary,
    target: &firewall_targets::Model,
    total_targets_in_fleet: usize,
    target_history_days: u32,
) -> DetectionWindowInput {
    let geoip_available = summary
        .egress_flows
        .iter()
        .any(|f| f.country.is_some() || f.asn.is_some())
        || summary
            .top_drop_sources
            .iter()
            .any(|s| s.country.is_some() || s.asn.is_some());

    DetectionWindowInput {
        target_id: target.id,
        target_name: target.name.clone(),
        site_id: target.site_id,
        device_id: target.device_id,
        window_start: summary.window_start,
        window_end: summary.window_end,
        window_secs: u64::from(summary.window_secs),
        total_targets_in_fleet,
        geoip_available,
        target_history_days,
        active_link_test: false,
        zone_counters: summary
            .zone_counters
            .iter()
            .map(|z| ZoneCounterWindow {
                zone_id: z.zone_id.clone(),
                direction: format!("{:?}", z.direction).to_ascii_lowercase(),
                allowed_bytes: z.allowed_bytes,
                allowed_pps: z.allowed_pps,
                dropped_pps: z.dropped_pps,
                rejected_pps: z.rejected_pps,
                syn_pps: z.syn_pps,
                udp_pps: z.udp_pps,
                icmp_pps: z.icmp_pps,
                invalid_pps: z.invalid_pps,
                new_conns_per_sec: z.new_conns_per_sec,
                active_conns: z.active_conns,
                conntrack_usage_pct: f64::from(z.conntrack_usage_pct),
            })
            .collect(),
        top_drop_sources: summary
            .top_drop_sources
            .iter()
            .map(|s| TopDropSource {
                src_ip: s.src_ip,
                distinct_dst_ports: s.distinct_dst_ports,
                sample_dst_ports: s.sample_dst_ports.clone(),
                drop_hits: s.drop_hits,
                syn_only_count: s.syn_only_count,
                proto: parse_protocol(&s.proto),
                country: s.country.clone(),
                asn: s.asn,
                asn_org: s.asn_org.clone(),
                from_management_zone: false,
            })
            .collect(),
        auth_port_bursts: summary
            .auth_port_bursts
            .iter()
            .map(|b| AuthPortBurst {
                src_ip: b.src_ip,
                dst_port: b.dst_port,
                proto: parse_protocol(&b.proto),
                new_conns_count: u64::from(b.new_conns_count),
                short_conn_count: u64::from(b.short_conn_count),
                drop_hits: b.drop_hits,
                country: b.country.clone(),
                asn: b.asn,
                from_management_or_vpn: false,
            })
            .collect(),
        egress_flows: summary
            .egress_flows
            .iter()
            .map(|f| EgressFlowSample {
                src_ip: f.src_ip,
                src_device_id: f.src_device_id,
                dst_ip: f.dst_ip,
                dst_port: f.dst_port,
                proto: parse_protocol(&f.proto),
                first_seen_at: f.first_seen_at,
                last_seen_at: f.last_seen_at,
                seen_timestamps: f.seen_timestamps.clone(),
                conn_count: u64::from(f.conn_count),
                bytes_out: f.bytes_out,
                bytes_in: f.bytes_in,
                country: f.country.clone(),
                asn: f.asn,
                asn_org: f.asn_org.clone(),
            })
            .collect(),
        inbound_accepted_ports: summary
            .inbound_accepted_ports
            .iter()
            .map(|p| InboundAcceptedPort {
                dst_ip: p.dst_ip,
                dst_port: p.dst_port,
                proto: parse_protocol(&p.proto),
                rule_id: p.rule_id.clone(),
                conns_count: u64::from(p.conns_count),
                bytes_in: p.bytes_in,
            })
            .collect(),
        dynamic_address_list_hits: summary
            .dynamic_address_list_hits
            .iter()
            .filter_map(|h| {
                let ip: IpAddr = h.address.trim().parse().ok()?;
                Some(DynamicAddressListHit {
                    list_name: h.list_name.clone(),
                    address: ip,
                    timeout_remaining_secs: h.timeout_remaining_secs,
                    comment: h.comment.clone(),
                    already_blocked_by_rule: h.already_blocked_by_rule,
                })
            })
            .collect(),
    }
}

fn parse_protocol(raw: &str) -> Protocol {
    match raw.trim().to_ascii_lowercase().as_str() {
        "tcp" => Protocol::Tcp,
        "udp" => Protocol::Udp,
        "tcpudp" | "tcp_udp" => Protocol::TcpUdp,
        "icmp" => Protocol::Icmp,
        "icmpv6" => Protocol::Icmpv6,
        _ => Protocol::Any,
    }
}

/// Mensagem enviada do hook síncrono de syslog para o processador assíncrono de
/// força bruta (canal limitado, `try_send`, zero bloqueio na ingestão).
struct PendingAuthLog {
    device_id: i64,
    event: AuthLogEvent,
    received_at: DateTime<Utc>,
}

/// Observador de syslog da frente de detecção (`SyslogObserver`, ADR 017/036).
///
/// Captura em O(1):
/// 1. Alterações de configuração (`config_drift` correlation) direto na memória.
/// 2. Falhas/sucessos de login (OpenSSH, Dropbear, MikroTik WinBox/SSH/API)
///    encaminhados por `try_send` para avaliação assíncrona contra `firewall_targets`.
pub struct DetectionSyslogObserver {
    engine: DetectionEngine,
    tx: tokio::sync::mpsc::Sender<PendingAuthLog>,
}

impl DetectionSyslogObserver {
    /// Cria o observador e inicia o worker assíncrono de consumo de eventos de
    /// autenticação no runtime Tokio.
    #[must_use]
    pub fn spawn(ctx: AppContext, engine: DetectionEngine) -> Self {
        let weak_ctx = WeakAppContext::from_context(&ctx);
        let (tx, mut rx) = tokio::sync::mpsc::channel::<PendingAuthLog>(512);
        let worker_engine = engine.clone();
        tokio::spawn(async move {
            let allowlist = NativeAllowlist::default();
            while let Some(item) = rx.recv().await {
                let Some(live_ctx) = weak_ctx.upgrade() else {
                    break;
                };
                let Ok(Some(target)) = firewall_targets::Entity::find()
                    .filter(firewall_targets::Column::DeviceId.eq(item.device_id))
                    .filter(firewall_targets::Column::Enabled.eq(true))
                    .one(&live_ctx.db)
                    .await
                else {
                    continue;
                };
                let suppressions = suppressions_service::load_active_rules(
                    &live_ctx.db,
                    target.id,
                    item.received_at,
                )
                .await
                .unwrap_or_default();
                let finding = brute_force::evaluate_auth_log(
                    target.id,
                    &target.name,
                    target.site_id,
                    target.device_id,
                    &item.event,
                    false,
                    worker_engine.memory(),
                    worker_engine.reputation(),
                    &allowlist,
                    &suppressions,
                    item.received_at,
                );
                if let Some(finding) = finding {
                    let collapsed =
                        worker_engine.apply_distributed_collapse(vec![finding], item.received_at);
                    if let Err(error) = worker_engine.deliver_findings(&live_ctx, &collapsed).await
                    {
                        tracing::warn!(%error, "falha ao entregar alerta de força bruta via syslog");
                    }
                }
            }
        });
        Self { engine, tx }
    }
}

impl SyslogObserver for DetectionSyslogObserver {
    fn name(&self) -> &'static str {
        "firewall_detection_syslog"
    }

    fn observe(&self, observation: &SyslogObservation<'_>) {
        let Some(device_id) = observation.device_id else {
            return;
        };

        // 1. Correlação de alteração de configuração (síncrono em memória, ~O(1)).
        if let Some(cfg) = parse_config_change_log(observation.message, observation.topics) {
            self.engine.memory().record_config_log(
                device_id,
                cfg.user,
                cfg.summary,
                observation.received_at,
            );
        }

        // 2. Autenticação (falha ou sucesso pós-rajada): despacha sem bloquear.
        if let Some(auth) = parse_auth_log(observation.message, observation.topics) {
            let _ = self.tx.try_send(PendingAuthLog {
                device_id,
                event: auth,
                received_at: observation.received_at,
            });
        }
    }
}
