//! Motor de detecção de ameaças e anomalias de firewall (F4 — ADR 036 /
//! `docs/firewall/deteccao_ameacas.md`).
//!
//! Todos os 8 detectores são funções puras com `now: DateTime<Utc>` injetado
//! (ADR 028). A persistência de alertas é 100% delegada ao motor existente via
//! [`FirewallThreatDataset`] (`AlertDataset`) e `CentralServices::evaluate_alert`.

pub mod ai_tools;
pub mod anti_lockout;
pub mod consumer;
pub mod dataset;
pub mod detectors;
pub mod known_services;
pub mod memory;
pub mod routines;
pub mod suppressions;
pub mod suppressions_service;
pub mod syslog_parser;
pub mod types;

#[cfg(test)]
mod integration_tests;

use std::{
    collections::HashSet,
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex, RwLock},
    time::{Duration, Instant},
};

use chrono::{DateTime, Utc};
use loco_rs::app::AppContext;
use netmonitor_core::{
    events::EventBus,
    models::_entities::{devices, monitors, probes, vpn_peers, vpn_servers},
    shared::errors::AppResult,
};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use serde_json::{json, Map, Value};

use crate::{
    central::Central, driver::ExposedPort, memory::FirewallMemory, reputation::ReputationStore,
};

pub use ai_tools::detection_ai_tools;
pub use anti_lockout::{validate_quick_block_safety, QuickBlockSafetyContext};
pub use consumer::{
    convert_drop_event, convert_flow_window, DetectionSyslogObserver, DetectionTrafficConsumer,
};
pub use dataset::{FirewallThreatDataset, EVENT_TYPE as FIREWALL_THREAT_EVENT_TYPE};
pub use detectors::{
    config_drift::DriftCheckInput,
    exposed_service::KnownServiceKey,
    hourly_baseline::{
        DayKind, HourlyBaselineEvaluationInput, HourlyBucketSample, HourlyMetric, HourlySlotStats,
    },
};
pub use known_services::{ApproveKnownServiceInput, KnownServiceDto};
pub use memory::{ThreatDetectionMemory, MAX_PER_IP_OPEN_ALERTS_PER_TARGET};
pub use routines::detection_routines;
pub use suppressions::{
    is_suppressed, NativeAllowlist, SuppressionMatchType, SuppressionRule, SuppressionSubject,
};
pub use suppressions_service::{CreateSuppressionInput, SuppressionDto};
pub use syslog_parser::{
    parse_auth_log, parse_config_change_log, AuthLogEvent, ConfigChangeLogEvent,
};
pub use types::{
    AuthPortBurst, DetectionWindowInput, DropEventSignal, DynamicAddressListHit, EgressFlowSample,
    InboundAcceptedPort, SuggestedAction, TcpFlags, ThreatDetectedEventDto, ThreatFinding,
    ThreatKind, ThreatSeverity, TopDropSource, ZoneCounterWindow,
};

/// Evento SSE efêmero publicado no barramento global (`/api/events/stream`)
/// para feedback visual imediato na tela e mapa animado (nunca grava no outbox).
pub const SSE_THREAT_DETECTED: &str = "firewall:threat_detected";

/// TTL de hidratação da allowlist nativa do NetMonitor a partir do banco (60 s).
const ALLOWLIST_REFRESH_TTL: Duration = Duration::from_secs(60);

/// Orquestrador da detecção de ameaças do módulo Firewall.
///
/// Sem `static` de domínio: carrega [`ThreatDetectionMemory`] (acoplada na
/// [`FirewallMemory`]), [`ReputationStore`] e a [`NativeAllowlist`] compartilhada
/// entre o consumidor de tráfego e o observador de syslog (BDet-03).
#[derive(Clone)]
pub struct DetectionEngine {
    memory: ThreatDetectionMemory,
    reputation: ReputationStore,
    allowlist: Arc<RwLock<NativeAllowlist>>,
    allowlist_hydrated_at: Arc<Mutex<Option<Instant>>>,
}

impl DetectionEngine {
    #[must_use]
    pub fn new(firewall_memory: &FirewallMemory, reputation: ReputationStore) -> Self {
        let memory = ThreatDetectionMemory::new();
        firewall_memory.attach(Arc::new(memory.clone()));
        Self {
            memory,
            reputation,
            allowlist: Arc::new(RwLock::new(NativeAllowlist::default())),
            allowlist_hydrated_at: Arc::new(Mutex::new(None)),
        }
    }

    #[must_use]
    pub fn from_parts(memory: ThreatDetectionMemory, reputation: ReputationStore) -> Self {
        Self {
            memory,
            reputation,
            allowlist: Arc::new(RwLock::new(NativeAllowlist::default())),
            allowlist_hydrated_at: Arc::new(Mutex::new(None)),
        }
    }

    /// Retorna snapshot atual da allowlist nativa compartilhada.
    #[must_use]
    pub fn current_allowlist(&self) -> NativeAllowlist {
        self.allowlist.read().map(|g| g.clone()).unwrap_or_default()
    }

    /// Atualiza manualmente a allowlist nativa (e marca o timestamp de hidratação).
    pub fn update_allowlist(&self, next: NativeAllowlist) {
        if let Ok(mut guard) = self.allowlist.write() {
            *guard = next;
        }
        if let Ok(mut ts) = self.allowlist_hydrated_at.lock() {
            *ts = Some(Instant::now());
        }
    }

    /// Hidrata a [`NativeAllowlist`] compartilhada a partir do banco (`probes`,
    /// `devices`, `monitors`, `vpn_servers`, `vpn_peers`) no máximo a cada 60 s.
    ///
    /// Resiliente à ausência de tabelas opcionais (ex.: testes isolados sem área VPN).
    pub async fn refresh_allowlist_if_stale(&self, db: &sea_orm::DatabaseConnection) {
        let now = Instant::now();
        let stale = self
            .allowlist_hydrated_at
            .lock()
            .ok()
            .and_then(|g| *g)
            .is_none_or(|prev| now.saturating_duration_since(prev) >= ALLOWLIST_REFRESH_TTL);
        if !stale {
            return;
        }

        let hydrated = load_native_allowlist_from_db(db).await;
        if let Ok(mut guard) = self.allowlist.write() {
            // Preserva eventuais `watched_countries` configurados manualmente.
            let watched = guard.watched_countries.clone();
            let mut merged = hydrated;
            merged.watched_countries.extend(watched);
            *guard = merged;
        }
        if let Ok(mut ts) = self.allowlist_hydrated_at.lock() {
            *ts = Some(now);
        }
    }

    /// Instala [`DetectionEngine`] e [`ReputationStore`] no `shared_store` e
    /// acopla [`ThreatDetectionMemory`] na [`FirewallMemory`].
    pub fn install(ctx: &AppContext) -> Self {
        let fw_mem = FirewallMemory::from_context(ctx);
        let rep_store = ReputationStore::from_context(ctx);
        ReputationStore::install(ctx, rep_store.clone());
        let engine = Self::new(&fw_mem, rep_store);
        ctx.shared_store.insert(engine.clone());
        engine
    }

    #[must_use]
    pub fn from_context(ctx: &AppContext) -> Self {
        ctx.shared_store
            .get::<Self>()
            .unwrap_or_else(|| Self::install(ctx))
    }

    #[must_use]
    pub const fn memory(&self) -> &ThreatDetectionMemory {
        &self.memory
    }

    #[must_use]
    pub const fn reputation(&self) -> &ReputationStore {
        &self.reputation
    }

    /// Executa a bateria de detectores sobre um resumo de janela (`FlowWindowSummary`),
    /// aplicando a guarda de colapso distribuído (`<= 10` alertas individuais por
    /// `(target_id, threat_kind)`).
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub fn evaluate_window_pure(
        &self,
        input: &DetectionWindowInput,
        known_countries: &HashSet<String>,
        known_asns: &HashSet<u32>,
        known_services: &HashSet<KnownServiceKey>,
        observed_wan_ports: &[ExposedPort],
        allowlist: &NativeAllowlist,
        suppressions: &[SuppressionRule],
        now: DateTime<Utc>,
    ) -> Vec<ThreatFinding> {
        let mut raw = Vec::new();
        raw.extend(detectors::port_scan::evaluate_window(
            input,
            &self.memory,
            &self.reputation,
            allowlist,
            suppressions,
            now,
        ));
        raw.extend(detectors::brute_force::evaluate_window(
            input,
            &self.reputation,
            allowlist,
            suppressions,
            now,
        ));
        raw.extend(detectors::flood_ddos::evaluate_window(
            input,
            &self.memory,
            now,
        ));
        raw.extend(detectors::unusual_dest::evaluate_window(
            input,
            known_countries,
            known_asns,
            &self.reputation,
            allowlist,
            suppressions,
            now,
        ));
        raw.extend(detectors::exposed_service::evaluate_exposed_services(
            input.target_id,
            &input.target_name,
            input.site_id,
            input.device_id,
            observed_wan_ports,
            &input.inbound_accepted_ports,
            known_services,
            allowlist,
            suppressions,
            now,
        ));
        raw.extend(detectors::beaconing::evaluate_window(
            input,
            &self.memory,
            &self.reputation,
            allowlist,
            suppressions,
            now,
        ));

        self.apply_distributed_collapse(raw, now)
    }

    /// Aplica a guarda de colapso distribuído: quando um alvo atinge 10 alertas
    /// individuais abertos nos últimos 10 min de `port_scan` ou `brute_force`,
    /// os demais IPs são colapsados em um único alerta `distributed` (`refresh_open = true`).
    #[must_use]
    pub fn apply_distributed_collapse(
        &self,
        findings: Vec<ThreatFinding>,
        now: DateTime<Utc>,
    ) -> Vec<ThreatFinding> {
        let mut out = Vec::with_capacity(findings.len());
        for mut finding in findings {
            let collapsible = matches!(finding.kind, ThreatKind::PortScan | ThreatKind::BruteForce)
                && !finding.recovered
                && !finding.is_fleet_scope
                && !finding.scope_suffix.starts_with("distributed");

            if collapsible
                && self.memory.should_collapse_distributed(
                    finding.target_id,
                    finding.kind,
                    &finding.scope_suffix,
                    now,
                )
            {
                let original_ip = finding.source_ip.clone();
                finding.scope_suffix = match finding.dest_port {
                    Some(port) if finding.kind == ThreatKind::BruteForce => {
                        format!("distributed:{port}")
                    }
                    _ => "distributed".to_owned(),
                };
                finding.refresh_open = true;
                finding.severity = ThreatSeverity::Critical;
                finding
                    .evidence
                    .insert("collapsedDistributed".into(), json!(true));
                if let Some(ip) = original_ip {
                    finding.evidence.insert("latestSourceIp".into(), json!(ip));
                }
                finding.message = format!(
                    "Ataque distribuído de {} em {} (> {} origens simultâneas).",
                    finding.kind.label_pt().to_ascii_lowercase(),
                    finding.target_name,
                    MAX_PER_IP_OPEN_ALERTS_PER_TARGET
                );
            }
            out.push(finding);
        }
        out
    }

    /// Entrega uma lista de achados ao motor de alertas do núcleo (`AlertDataset`)
    /// e publica o evento efêmero `firewall:threat_detected` no SSE.
    ///
    /// # Errors
    ///
    /// Propaga falhas do `CentralServices::evaluate_alert` (best-effort no SSE).
    pub async fn deliver_findings(
        &self,
        ctx: &AppContext,
        findings: &[ThreatFinding],
    ) -> AppResult<()> {
        let Some(central) = Central::from_context(ctx) else {
            return Ok(());
        };
        let bus = EventBus::from_context(ctx).ok();

        for finding in findings {
            if !finding.recovered {
                if let Err(error) = central
                    .services()
                    .ensure_firewall_alert_defaults(&ctx.db)
                    .await
                {
                    tracing::warn!(%error, "falha ao garantir regras padrão de firewall");
                }
            }

            let eval_ctx = FirewallThreatDataset::new(finding).into_evaluation_context();
            central.services().evaluate_alert(ctx, &eval_ctx).await?;

            if finding.recovered {
                self.memory.release_distributed_slot(
                    finding.target_id,
                    finding.kind,
                    &finding.scope_suffix,
                );
            } else if let Some(bus) = &bus {
                let dto = finding.to_ephemeral_event(None);
                let payload = serde_json::to_value(&dto).unwrap_or_else(|_| json!(Map::new()));
                bus.publish_ephemeral(SSE_THREAT_DETECTED, payload);
            }
        }
        if !findings.is_empty() && bus.is_some() {
            if let Ok(all) =
                crate::services::targets::list_targets(ctx, true, chrono::Utc::now()).await
            {
                crate::services::sse::publish_snapshot(ctx, all);
            }
        }
        Ok(())
    }
}

/// Constrói a [`NativeAllowlist`] a partir do inventário vivo no banco
/// (`devices`, `probes`, `monitors`, `vpn_servers`, `vpn_peers`).
pub async fn load_native_allowlist_from_db(db: &sea_orm::DatabaseConnection) -> NativeAllowlist {
    let mut allow = NativeAllowlist::default();

    // 1. Dispositivo próprio do sistema (`system_key = "netmonitor"`) e
    // endereços de servidor syslog configurados nos equipamentos.
    let mut device_ip_by_id: std::collections::HashMap<i64, IpAddr> =
        std::collections::HashMap::new();
    if let Ok(all_devices) = devices::Entity::find().all(db).await {
        for dev in all_devices {
            let parsed_ip = dev.ip_address.as_deref().and_then(parse_ip_or_socket_host);
            if let Some(ip) = parsed_ip {
                device_ip_by_id.insert(dev.id, ip);
                if dev.system_key.as_deref() == Some("netmonitor") {
                    allow.netmonitor_ips.insert(ip);
                }
            }
            if let Some(syslog_ip) = dev
                .syslog_server_address
                .as_deref()
                .and_then(parse_ip_or_socket_host)
            {
                allow.netmonitor_ips.insert(syslog_ip);
            }
        }
    }

    // 2. Probes / agentes ativos (não revogados).
    if let Ok(active_probes) = probes::Entity::find()
        .filter(probes::Column::RevokedAt.is_null())
        .all(db)
        .await
    {
        for probe in active_probes {
            if let Some(dev_id) = probe.device_id {
                if let Some(&ip) = device_ip_by_id.get(&dev_id) {
                    allow.netmonitor_ips.insert(ip);
                }
            }
            if let Some(cfg) = probe.configuration.as_ref() {
                for key in ["ip", "host", "address", "bindAddress", "publicIp"] {
                    if let Some(ip) = cfg
                        .get(key)
                        .and_then(Value::as_str)
                        .and_then(parse_ip_or_socket_host)
                    {
                        allow.netmonitor_ips.insert(ip);
                    }
                }
            }
        }
    }

    // 3. Monitores ativos: destinos externos consultados periodicamente pelo NetMonitor.
    if let Ok(active_monitors) = monitors::Entity::find()
        .filter(monitors::Column::Enabled.eq(true))
        .all(db)
        .await
    {
        for mon in active_monitors {
            if let Some(dev_id) = mon.device_id {
                if let Some(&ip) = device_ip_by_id.get(&dev_id) {
                    allow.known_monitor_dests.insert(ip);
                }
            }
            for key in ["host", "ip", "target", "address", "url"] {
                if let Some(ip) = mon
                    .configuration
                    .get(key)
                    .and_then(Value::as_str)
                    .and_then(parse_ip_or_socket_host)
                {
                    allow.known_monitor_dests.insert(ip);
                }
            }
        }
    }

    // 4. Servidores VPN (tabela opcional): portas WireGuard, endpoint público e DNS.
    if let Ok(servers) = vpn_servers::Entity::find()
        .filter(vpn_servers::Column::Active.eq(true))
        .all(db)
        .await
    {
        for srv in servers {
            if let Ok(port) = u16::try_from(srv.listen_port) {
                if port > 0 {
                    allow.wireguard_ports.insert(port);
                }
            }
            if let Some(ip) = srv
                .public_endpoint
                .as_deref()
                .and_then(parse_ip_or_socket_host)
            {
                allow.netmonitor_ips.insert(ip);
            }
            if let Some(dns_list) = srv.dns_servers.as_deref() {
                for raw in dns_list.split([',', ';', ' ']) {
                    if let Some(ip) = parse_ip_or_socket_host(raw) {
                        allow.known_monitor_dests.insert(ip);
                    }
                }
            }
        }
    }

    // 5. Peers VPN ativos (tabela opcional): IPs dos equipamentos na malha WireGuard.
    if let Ok(peers) = vpn_peers::Entity::find()
        .filter(vpn_peers::Column::Enabled.eq(true))
        .all(db)
        .await
    {
        for peer in peers {
            if let Some(&ip) = device_ip_by_id.get(&peer.device_id) {
                allow.netmonitor_ips.insert(ip);
            }
        }
    }

    allow
}

/// Extrai um `IpAddr` de literal IP, `ip:porta`, `[ipv6]:porta`, CIDR `/32` ou URL.
pub(crate) fn parse_ip_or_socket_host(raw: &str) -> Option<IpAddr> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        return Some(ip);
    }
    if let Ok(sock) = trimmed.parse::<SocketAddr>() {
        return Some(sock.ip());
    }
    if let Ok(net) = trimmed.parse::<ipnet::IpNet>() {
        return Some(net.addr());
    }
    if let Ok(url) = reqwest::Url::parse(trimmed) {
        if let Some(host) = url.host_str() {
            let clean = host.trim_start_matches('[').trim_end_matches(']');
            if let Ok(ip) = clean.parse::<IpAddr>() {
                return Some(ip);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{detection::types::TopDropSource, model::Protocol};

    #[test]
    fn colapso_distribuido_limita_alertas_individuais_a_dez_por_alvo() {
        let fw_mem = FirewallMemory::new();
        let engine = DetectionEngine::new(&fw_mem, ReputationStore::new(true));
        let now = Utc::now();

        let top_sources: Vec<TopDropSource> = (1..=25)
            .map(|i| TopDropSource {
                src_ip: format!("45.33.1.{i}").parse().unwrap(),
                distinct_dst_ports: 20,
                sample_dst_ports: vec![22, 80, 443],
                drop_hits: 40,
                syn_only_count: 40,
                proto: Protocol::Tcp,
                country: None,
                asn: None,
                asn_org: None,
                from_management_zone: false,
            })
            .collect();

        let input = DetectionWindowInput {
            target_id: 7,
            target_name: "edge-07".into(),
            site_id: Some(1),
            device_id: Some(7),
            window_start: now - chrono::Duration::seconds(60),
            window_end: now,
            window_secs: 60,
            total_targets_in_fleet: 1,
            geoip_available: false,
            target_history_days: 10,
            active_link_test: false,
            zone_counters: vec![],
            top_drop_sources: top_sources,
            auth_port_bursts: vec![],
            egress_flows: vec![],
            inbound_accepted_ports: vec![],
            dynamic_address_list_hits: vec![],
        };

        let findings = engine.evaluate_window_pure(
            &input,
            &HashSet::new(),
            &HashSet::new(),
            &HashSet::new(),
            &[],
            &NativeAllowlist::default(),
            &[],
            now,
        );

        let individual = findings
            .iter()
            .filter(|f| f.scope_suffix != "distributed")
            .count();
        let collapsed = findings
            .iter()
            .filter(|f| f.scope_suffix == "distributed")
            .count();
        assert_eq!(individual, MAX_PER_IP_OPEN_ALERTS_PER_TARGET);
        assert_eq!(collapsed, 15);
    }
}
