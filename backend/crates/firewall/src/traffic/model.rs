//! Contratos de dados de telemetria, fluxos, SSE e consumo pelos detectores
//! (`docs/firewall/monitoramento_trafego.md`).
//!
//! Todos os DTOs expostos na API/SSE usam `#[serde(rename_all = "camelCase")]`
//! e derivam `ts_rs::TS`, alinhados 1:1 com
//! `frontend/lib/features/firewall/models/firewall_traffic_models.dart`.

use std::net::IpAddr;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::model::{DriverKind, RuleDirection, ZoneRole};

/// Nome do evento SSE de snapshot inicial de tráfego (`publish_snapshot`).
pub const TRAFFIC_SNAPSHOT_EVENT: &str = "firewall:traffic_snapshot";
/// Nome do evento SSE de frame efêmero de tráfego (`publish_ephemeral`).
pub const TRAFFIC_FRAME_EVENT: &str = "firewall:traffic_frame";

/// Chave de snapshot no `EventBus` para o tráfego de um alvo.
#[must_use]
pub fn traffic_snapshot_key(target_id: i64) -> String {
    format!("firewall-traffic-{target_id}")
}

/// Veredito normalizado de um fluxo ou pacote observado.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum TrafficVerdict {
    Allow,
    Drop,
    Reject,
    Nat,
}

impl TrafficVerdict {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Drop => "drop",
            Self::Reject => "reject",
            Self::Nat => "nat",
        }
    }

    #[must_use]
    pub const fn is_blocked(self) -> bool {
        matches!(self, Self::Drop | Self::Reject)
    }
}

/// Origem de uma janela de tráfego entregue aos detectores.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum TrafficSourceKind {
    Live,
    Rollup1m,
    TrafficFlow,
}

/// Flags TCP extraídas de logs `nf_log_packet` / RouterOS.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TcpFlags {
    pub syn: bool,
    pub ack: bool,
    pub rst: bool,
    pub fin: bool,
    pub psh: bool,
    pub urg: bool,
}

impl TcpFlags {
    /// Pacote SYN puro (início de tentativa de conexão).
    #[must_use]
    pub const fn is_syn_only(self) -> bool {
        self.syn && !self.ack && !self.rst && !self.fin
    }

    /// Combinações típicas de varredura stealth (`NULL`, `FIN-only`, `Xmas`, `SYN+FIN`).
    #[must_use]
    pub const fn is_stealth_scan(self) -> bool {
        let null_scan = !self.syn && !self.ack && !self.rst && !self.fin && !self.psh && !self.urg;
        let fin_only = self.fin && !self.syn && !self.ack && !self.rst && !self.psh && !self.urg;
        let xmas = self.fin && self.psh && self.urg && !self.syn && !self.ack;
        let syn_fin = self.syn && self.fin;
        null_scan || fin_only || xmas || syn_fin
    }

    /// Pacote de encerramento/retorno tardio (`ACK`/`RST`/`FIN` sem `SYN`).
    #[must_use]
    pub const fn is_late_return(self) -> bool {
        !self.syn && (self.ack || self.rst || self.fin)
    }
}

/// Evento normalizado de drop/reject extraído do syslog (`SyslogObserver`, 24/7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FirewallDropEvent {
    pub target_id: i64,
    pub device_id: Option<i64>,
    pub occurred_at: DateTime<Utc>,
    pub src_ip: IpAddr,
    pub dst_ip: IpAddr,
    pub src_port: Option<u16>,
    pub dst_port: Option<u16>,
    pub proto: String,
    pub in_iface: Option<String>,
    pub out_iface: Option<String>,
    pub verdict: TrafficVerdict,
    pub rule_short_id: Option<String>,
    pub tcp_flags: Option<TcpFlags>,
    pub packet_len: u32,
}

/// Delta normalizado de fluxo proveniente de conntrack, MikroTik ou NetFlow/IPFIX.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NormalizedFlowDelta {
    pub target_id: i64,
    pub observed_at: DateTime<Utc>,
    pub src_ip: IpAddr,
    pub dst_ip: IpAddr,
    pub src_port: Option<u16>,
    pub dst_port: Option<u16>,
    pub proto: String,
    pub in_iface: Option<String>,
    pub out_iface: Option<String>,
    pub verdict: TrafficVerdict,
    pub nat_target: Option<String>,
    pub rule_id: Option<String>,
    pub delta_bytes_out: u64,
    pub delta_bytes_in: u64,
    pub delta_packets_out: u64,
    pub delta_packets_in: u64,
    pub conns: u32,
    pub is_new: bool,
    pub is_short: bool,
    pub blocked_hits: u64,
    pub tcp_state: Option<String>,
}

impl NormalizedFlowDelta {
    #[must_use]
    pub const fn total_bytes(&self) -> u64 {
        self.delta_bytes_out.saturating_add(self.delta_bytes_in)
    }

    #[must_use]
    pub const fn total_packets(&self) -> u64 {
        self.delta_packets_out.saturating_add(self.delta_packets_in)
    }
}

/// Informação geográfica/ASN retornada pelo `GeoIpEnricher` offline.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct GeoInfo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asn: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asn_org: Option<String>,
}

/// Delta de contador de regra `nft` / `fw4` / RouterOS.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleHitDelta {
    pub rule_id: String,
    pub delta_packets: u64,
    pub delta_bytes: u64,
}

/// Estatísticas por `(zoneId, direction)` para detecção e persistência 1m.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZoneCounterSummary {
    pub zone_id: String,
    pub direction: RuleDirection,
    pub allowed_bytes: u64,
    pub allowed_packets: u64,
    pub allowed_pps: f64,
    pub dropped_packets: u64,
    pub dropped_pps: f64,
    pub rejected_packets: u64,
    pub rejected_pps: f64,
    pub syn_packets: u64,
    pub syn_pps: f64,
    pub udp_packets: u64,
    pub udp_pps: f64,
    pub icmp_packets: u64,
    pub icmp_pps: f64,
    pub invalid_packets: u64,
    pub invalid_pps: f64,
    pub new_conns: u32,
    pub new_conns_per_sec: f64,
    pub active_conns: u32,
    pub conntrack_usage_pct: f32,
}

/// Top origem bloqueada na janela (`port_scan`, `flood_ddos`, `unusual_destination`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TopDropSource {
    pub src_ip: IpAddr,
    pub distinct_dst_ports: u32,
    pub sample_dst_ports: Vec<u16>,
    pub drop_hits: u64,
    pub syn_only_count: u64,
    pub proto: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asn: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asn_org: Option<String>,
}

/// Rajada em porta crítica/autenticação (`brute_force`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthPortBurst {
    pub src_ip: IpAddr,
    pub dst_port: u16,
    pub proto: String,
    pub new_conns_count: u32,
    pub short_conn_count: u32,
    pub drop_hits: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asn: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asn_org: Option<String>,
}

/// Fluxo outbound aceito cruzando para `wan` (`unusual_destination`, `suspicious_egress_beacon`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EgressFlowSummary {
    pub src_ip: IpAddr,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub src_device_id: Option<i64>,
    pub dst_ip: IpAddr,
    pub dst_port: u16,
    pub proto: String,
    pub first_seen_at: DateTime<Utc>,
    pub last_seen_at: DateTime<Utc>,
    pub seen_timestamps: Vec<DateTime<Utc>>,
    pub conn_count: u32,
    pub bytes_out: u64,
    pub bytes_in: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asn: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asn_org: Option<String>,
}

/// Porta local que recebeu tráfego `accept` vindo de `wan` (`new_exposed_service`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InboundAcceptedPort {
    pub dst_ip: IpAddr,
    pub dst_port: u16,
    pub proto: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_id: Option<String>,
    pub conns_count: u32,
    pub bytes_in: u64,
}

/// Entrada dinâmica observada em `/ip/firewall/address-list` (MikroTik RouterOS).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DynamicAddressListHit {
    pub list_name: String,
    pub address: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_remaining_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    pub already_blocked_by_rule: bool,
}

/// Resumo de janela entregue ao `FirewallTrafficConsumer` (`deteccao_ameacas.md §2`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FlowWindowSummary {
    pub target_id: i64,
    pub window_start: DateTime<Utc>,
    pub window_end: DateTime<Utc>,
    pub window_secs: u32,
    pub source_kind: TrafficSourceKind,
    pub zone_counters: Vec<ZoneCounterSummary>,
    pub top_drop_sources: Vec<TopDropSource>,
    pub auth_port_bursts: Vec<AuthPortBurst>,
    pub egress_flows: Vec<EgressFlowSummary>,
    pub inbound_accepted_ports: Vec<InboundAcceptedPort>,
    #[serde(default)]
    pub dynamic_address_list_hits: Vec<DynamicAddressListHit>,
    pub rule_hits: Vec<RuleHitDelta>,
}

// ============================================================================
// DTOs de SSE e API HTTP (alinhados 1:1 com firewall_traffic_models.dart)
// ============================================================================

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct TrafficCapabilitiesDto {
    pub conntrack_accounting: bool,
    pub rule_counters: bool,
    pub syslog_drops: bool,
    pub traffic_flow: bool,
    pub nlbwmon: bool,
    pub geoip: bool,
    pub fasttrack_active: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct TrafficTotalsDto {
    pub allowed_bps: f64,
    pub allowed_pps: f64,
    pub blocked_pps: f64,
    pub active_conns: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conntrack_usage_pct: Option<f32>,
    pub estimated_bytes: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum TrafficNodeKind {
    Internet,
    Edge,
    Zone,
    Host,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct TrafficNodeDto {
    pub id: String,
    pub label: String,
    pub kind: TrafficNodeKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zone_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zone_role: Option<ZoneRole>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "number | null")]
    pub device_id: Option<i64>,
    pub in_bps: f64,
    pub out_bps: f64,
    pub blocked_pps: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct TrafficFlowDto {
    pub id: String,
    pub src_node_id: String,
    pub dst_node_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub src_zone: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dst_zone: Option<String>,
    pub src_ip: String,
    pub dst_ip: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dst_port: Option<u16>,
    pub proto: String,
    pub verdict: TrafficVerdict,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nat_target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_id: Option<String>,
    pub bps: f64,
    pub pps: f64,
    pub conns: u32,
    #[ts(type = "number")]
    pub blocked_hits: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asn: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asn_org: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct TrafficOverflowDto {
    pub other_flows_count: u32,
    pub other_allowed_bps: f64,
    pub other_blocked_pps: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct TrafficSeriesPointDto {
    pub ts: String,
    pub allowed_bps: f64,
    pub blocked_pps: f64,
    pub active_conns: u32,
}

/// Snapshot SSE `firewall:traffic_snapshot` (`publish_snapshot`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct TrafficSnapshotDto {
    #[ts(type = "number")]
    pub target_id: i64,
    pub target_name: String,
    pub driver_kind: DriverKind,
    pub collected_at: String,
    pub sample_interval_ms: u32,
    pub window_ms: u32,
    pub capabilities: TrafficCapabilitiesDto,
    pub totals: TrafficTotalsDto,
    pub nodes: Vec<TrafficNodeDto>,
    pub flows: Vec<TrafficFlowDto>,
    pub overflow: TrafficOverflowDto,
    pub series: Vec<TrafficSeriesPointDto>,
    #[ts(type = "number")]
    pub seq: u64,
}

/// Frame efêmero SSE `firewall:traffic_frame` (`publish_ephemeral`, sempre `<= 6_000` bytes).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct TrafficFrameDto {
    #[ts(type = "number")]
    pub target_id: i64,
    #[ts(type = "number")]
    pub seq: u64,
    pub sample_interval_ms: u32,
    pub window_ms: u32,
    pub totals: TrafficTotalsDto,
    pub nodes: Vec<TrafficNodeDto>,
    pub flows: Vec<TrafficFlowDto>,
    pub overflow: TrafficOverflowDto,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub point: Option<TrafficSeriesPointDto>,
}

/// Série histórica sob demanda (`GET /api/firewall/targets/{id}/traffic/history`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct TrafficHistoryResponse {
    #[ts(type = "number")]
    pub target_id: i64,
    pub granularity: String,
    pub points: Vec<TrafficSeriesPointDto>,
}

/// Entrada de ranking sob demanda (`GET /api/firewall/targets/{id}/traffic/top`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct TrafficTopEntryDto {
    pub key: String,
    pub label: String,
    #[ts(type = "number")]
    pub bytes: u64,
    pub bps: f64,
    #[ts(type = "number")]
    pub packets: u64,
    #[ts(type = "number")]
    pub blocked_hits: u64,
    pub conns: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asn: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asn_org: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct TrafficTopResponse {
    #[ts(type = "number")]
    pub target_id: i64,
    pub by: String,
    pub items: Vec<TrafficTopEntryDto>,
}

/// Acertos por regra (`GET /api/firewall/targets/{id}/traffic/rule-hits`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct RuleHitSummaryDto {
    pub rule_id: String,
    #[ts(type = "number")]
    pub packets: u64,
    #[ts(type = "number")]
    pub bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_hit_at: Option<String>,
}

/// Status do GeoIP DB-IP Lite (ligado por padrão, atribuição CC BY 4.0).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct GeoIpStatusDto {
    pub enabled: bool,
    pub available: bool,
    pub provider: String,
    pub attribution_text: String,
    pub attribution_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_synced_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

/// Portas de autenticação/alto risco monitoradas em `authPortBursts[]`.
pub const CRITICAL_AUTH_PORTS: &[u16] = &[
    22,   // SSH
    23,   // Telnet
    80,   // HTTP admin
    443,  // HTTPS admin
    445,  // SMB
    3306, // MySQL
    3389, // RDP
    5432, // PostgreSQL
    5900, // VNC
    8291, // MikroTik WinBox
    8728, // MikroTik API
    8729, // MikroTik API-SSL
];

#[must_use]
pub fn is_critical_auth_port(port: u16) -> bool {
    CRITICAL_AUTH_PORTS.contains(&port)
}
