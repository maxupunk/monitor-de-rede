//! Tipos canônicos do motor de detecção de ameaças (`docs/firewall/deteccao_ameacas.md`).
//!
//! Todos os DTOs de contrato usam `camelCase` (`tests/conventions/camel_case.rs`)
//! e derivam `ts_rs::TS`. Os sinais de entrada espelham exatamente
//! `FlowWindowSummary` e `FirewallDropEvent` definidos em `monitoramento_trafego.md`.

use std::net::IpAddr;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use ts_rs::TS;

use crate::model::{Protocol, QuickBlockDirection};

/// As 8 classes de ameaça e anomalia de firewall.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum ThreatKind {
    PortScan,
    BruteForce,
    FloodDdos,
    UnusualDestination,
    HourlyBaselineDeviation,
    NewExposedService,
    ConfigDrift,
    SuspiciousEgressBeacon,
}

impl ThreatKind {
    pub const ALL: [Self; 8] = [
        Self::PortScan,
        Self::BruteForce,
        Self::FloodDdos,
        Self::UnusualDestination,
        Self::HourlyBaselineDeviation,
        Self::NewExposedService,
        Self::ConfigDrift,
        Self::SuspiciousEgressBeacon,
    ];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PortScan => "port_scan",
            Self::BruteForce => "brute_force",
            Self::FloodDdos => "flood_ddos",
            Self::UnusualDestination => "unusual_destination",
            Self::HourlyBaselineDeviation => "hourly_baseline_deviation",
            Self::NewExposedService => "new_exposed_service",
            Self::ConfigDrift => "config_drift",
            Self::SuspiciousEgressBeacon => "suspicious_egress_beacon",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "port_scan" => Some(Self::PortScan),
            "brute_force" => Some(Self::BruteForce),
            "flood_ddos" => Some(Self::FloodDdos),
            "unusual_destination" => Some(Self::UnusualDestination),
            "hourly_baseline_deviation" => Some(Self::HourlyBaselineDeviation),
            "new_exposed_service" => Some(Self::NewExposedService),
            "config_drift" => Some(Self::ConfigDrift),
            "suspicious_egress_beacon" => Some(Self::SuspiciousEgressBeacon),
            _ => None,
        }
    }

    #[must_use]
    pub const fn label_pt(self) -> &'static str {
        match self {
            Self::PortScan => "Varredura de portas",
            Self::BruteForce => "Força bruta",
            Self::FloodDdos => "Flood / DDoS",
            Self::UnusualDestination => "Destino incomum ou suspeito",
            Self::HourlyBaselineDeviation => "Desvio de baseline horária",
            Self::NewExposedService => "Novo serviço exposto",
            Self::ConfigDrift => "Regra alterada fora do sistema (drift)",
            Self::SuspiciousEgressBeacon => "Saída suspeita (beaconing)",
        }
    }

    #[must_use]
    pub const fn closes_when_pt(self) -> &'static str {
        match self {
            Self::PortScan => {
                "Fecha sozinho após 5 min sem novas varreduras desta origem ou ao bloquear o IP."
            }
            Self::BruteForce => {
                "Fecha sozinho após 10 min sem novas tentativas de login desta origem ou ao bloquear o IP."
            }
            Self::FloodDdos => {
                "Fecha sozinho após 2 janelas consecutivas abaixo de 70% do limiar de flood."
            }
            Self::UnusualDestination => {
                "Fecha sozinho após 24 h sem novo tráfego para este destino, ao bloquear ou ao marcar como confiável."
            }
            Self::HourlyBaselineDeviation => {
                "Fecha sozinho após 2 ciclos consecutivos dentro da banda normal (Z-Score < 2.5) para este horário."
            }
            Self::NewExposedService => {
                "Fecha sozinho ao aprovar o serviço como esperado ou ao fechar a porta na zona WAN."
            }
            Self::ConfigDrift => {
                "Fecha sozinho assim que o estado observado voltar a coincidir com a revisão ativa ou após importar a alteração."
            }
            Self::SuspiciousEgressBeacon => {
                "Fecha sozinho após 2 h sem novos pulsos periódicos, ao bloquear o destino ou ao marcar como comunicação legítima."
            }
        }
    }
}

/// Severidade sugerida pelo detector (o motor de `alert_rules` continua soberano).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum ThreatSeverity {
    Info,
    Warning,
    Critical,
}

impl ThreatSeverity {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Warning => "warning",
            Self::Critical => "critical",
        }
    }
}

/// Ações de 1 clique sugeridas no cartão de alerta (`AlertActionContribution`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum SuggestedAction {
    #[serde(rename_all = "camelCase")]
    QuickBlockIp {
        label: String,
        requires_admin: bool,
        ip: String,
        direction: QuickBlockDirection,
        #[ts(type = "number | null")]
        default_ttl_secs: Option<u64>,
        #[ts(type = "Array<number | null>")]
        ttl_options_secs: Vec<Option<u64>>,
        allow_fleet_apply: bool,
    },
    #[serde(rename_all = "camelCase")]
    ReviewDrift {
        label: String,
        requires_admin: bool,
        #[ts(type = "number")]
        target_id: i64,
        route: String,
    },
    #[serde(rename_all = "camelCase")]
    ApproveExposedService {
        label: String,
        requires_admin: bool,
        #[ts(type = "number")]
        target_id: i64,
        proto: String,
        port: u16,
    },
    #[serde(rename_all = "camelCase")]
    BlockExposedPort {
        label: String,
        requires_admin: bool,
        #[ts(type = "number")]
        target_id: i64,
        proto: String,
        port: u16,
        route: String,
    },
    #[serde(rename_all = "camelCase")]
    ApplyRateLimit {
        label: String,
        requires_admin: bool,
        #[ts(type = "number")]
        target_id: i64,
        route: String,
    },
    #[serde(rename_all = "camelCase")]
    RestrictPortToVpn {
        label: String,
        requires_admin: bool,
        #[ts(type = "number")]
        target_id: i64,
        port: u16,
        route: String,
    },
    #[serde(rename_all = "camelCase")]
    AddSuppression {
        label: String,
        requires_admin: bool,
        match_type: String,
        match_value: String,
    },
    #[serde(rename_all = "camelCase")]
    FilterTraffic {
        label: String,
        requires_admin: bool,
        #[ts(type = "number")]
        target_id: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        filter_ip: Option<String>,
        route: String,
    },
}

impl SuggestedAction {
    #[must_use]
    pub fn quick_block_ip(
        ip: impl Into<String>,
        direction: QuickBlockDirection,
        default_ttl_secs: Option<u64>,
        allow_fleet_apply: bool,
    ) -> Self {
        let label = match (direction, default_ttl_secs) {
            (QuickBlockDirection::Ingress, Some(3_600)) => "Bloquear origem (1h)".to_owned(),
            (QuickBlockDirection::Ingress, Some(86_400)) => "Bloquear origem (24h)".to_owned(),
            (QuickBlockDirection::Egress, Some(3_600)) => "Bloquear saída (1h)".to_owned(),
            (QuickBlockDirection::Egress, Some(86_400)) => "Bloquear saída (24h)".to_owned(),
            (QuickBlockDirection::Ingress, _) => "Bloquear IP".to_owned(),
            (QuickBlockDirection::Egress, _) => "Bloquear destino".to_owned(),
        };
        Self::QuickBlockIp {
            label,
            requires_admin: true,
            ip: ip.into(),
            direction,
            default_ttl_secs,
            ttl_options_secs: vec![Some(3_600), Some(86_400), Some(604_800), None],
            allow_fleet_apply,
        }
    }

    #[must_use]
    pub fn filter_traffic(target_id: i64, filter_ip: Option<&str>) -> Self {
        let route = match filter_ip {
            Some(ip) => format!("/firewall/traffic?target={target_id}&filterIp={ip}"),
            None => format!("/firewall/traffic?target={target_id}"),
        };
        Self::FilterTraffic {
            label: "Ver no mapa de tráfego".to_owned(),
            requires_admin: false,
            target_id,
            filter_ip: filter_ip.map(ToOwned::to_owned),
            route,
        }
    }
}

/// Achado normalizado produzido por qualquer um dos 8 detectores puros.
#[derive(Debug, Clone)]
pub struct ThreatFinding {
    pub kind: ThreatKind,
    pub target_id: i64,
    pub target_name: String,
    pub site_id: Option<i64>,
    pub device_id: Option<i64>,
    /// Sufixo determinístico da `scope_key` (ex.: IP, `syn`, `tcp:22`).
    pub scope_suffix: String,
    /// `true` para sweep horizontal multi-alvo (`firewall:port_scan:fleet:{ip}`).
    pub is_fleet_scope: bool,
    pub severity: ThreatSeverity,
    /// Pontuação `0.0..=1.0`.
    pub score: f64,
    pub message: String,
    pub source_ip: Option<String>,
    pub dest_ip: Option<String>,
    pub dest_port: Option<u16>,
    pub proto: Option<String>,
    pub country: Option<String>,
    pub asn: Option<u32>,
    pub asn_org: Option<String>,
    pub reputation_feed: Option<String>,
    /// Fatos numéricos/categóricos no vocabulário `fields::FIREWALL_*`.
    pub metric_facts: Map<String, Value>,
    /// Evidência estruturada exibida no cartão de alerta e entregue à IA.
    pub evidence: Map<String, Value>,
    pub suggested_actions: Vec<SuggestedAction>,
    pub recovered: bool,
    pub refresh_open: bool,
    pub detected_at: DateTime<Utc>,
}

/// Payload efêmero de `firewall:threat_detected` no SSE (`< 2 KiB`, sem outbox).
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct ThreatDetectedEventDto {
    #[ts(type = "number")]
    pub target_id: i64,
    pub threat_kind: ThreatKind,
    pub severity: ThreatSeverity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_ip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dest_ip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dest_port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "number | null")]
    pub alert_event_id: Option<i64>,
    pub detected_at: DateTime<Utc>,
}

impl ThreatFinding {
    #[must_use]
    pub fn to_ephemeral_event(&self, alert_event_id: Option<i64>) -> ThreatDetectedEventDto {
        ThreatDetectedEventDto {
            target_id: self.target_id,
            threat_kind: self.kind,
            severity: self.severity,
            source_ip: self.source_ip.clone(),
            dest_ip: self.dest_ip.clone(),
            dest_port: self.dest_port,
            alert_event_id,
            detected_at: self.detected_at,
        }
    }
}

// --- Estruturas de entrada dos sinais de tráfego (alinhadas 1:1 a monitoramento_trafego.md §5.4) ---

/// Flags TCP extraídas de logs de firewall / conntrack.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TcpFlags {
    pub syn: bool,
    pub ack: bool,
    pub fin: bool,
    pub rst: bool,
    pub psh: bool,
    pub urg: bool,
}

impl TcpFlags {
    /// `true` para pacotes stealth clássicos (NULL, FIN-only, Xmas, SYN+FIN).
    #[must_use]
    pub const fn is_stealth_scan(self) -> bool {
        let null_scan = !self.syn && !self.ack && !self.fin && !self.rst && !self.psh && !self.urg;
        let fin_only = self.fin && !self.syn && !self.ack && !self.rst && !self.psh && !self.urg;
        let xmas_scan = self.fin && self.psh && self.urg && !self.ack;
        let syn_fin = self.syn && self.fin;
        null_scan || fin_only || xmas_scan || syn_fin
    }

    /// `true` para pacotes de retorno tardio (ACK ou RST sem SYN).
    #[must_use]
    pub const fn is_late_return(self) -> bool {
        !self.syn && (self.ack || self.rst || self.fin)
    }
}

/// Evento individual de drop/reject em tempo real (hook `SyslogObserver`).
#[derive(Debug, Clone)]
pub struct DropEventSignal {
    pub target_id: i64,
    pub target_name: String,
    pub site_id: Option<i64>,
    pub device_id: Option<i64>,
    pub occurred_at: DateTime<Utc>,
    pub src_ip: IpAddr,
    pub dst_ip: IpAddr,
    pub src_port: Option<u16>,
    pub dst_port: Option<u16>,
    pub proto: Protocol,
    pub tcp_flags: Option<TcpFlags>,
    pub from_management_zone: bool,
}

/// Contadores agregados por zona/direção na janela (`FlowWindowSummary.zoneCounters[]`).
#[derive(Debug, Clone, Default)]
pub struct ZoneCounterWindow {
    pub zone_id: String,
    pub direction: String,
    pub allowed_bytes: u64,
    pub allowed_pps: f64,
    pub dropped_pps: f64,
    pub rejected_pps: f64,
    pub syn_pps: f64,
    pub udp_pps: f64,
    pub icmp_pps: f64,
    pub invalid_pps: f64,
    pub new_conns_per_sec: f64,
    pub active_conns: u32,
    pub conntrack_usage_pct: f64,
}

/// Resumo de origem bloqueada (`FlowWindowSummary.topDropSources[]`).
#[derive(Debug, Clone)]
pub struct TopDropSource {
    pub src_ip: IpAddr,
    pub distinct_dst_ports: u32,
    pub sample_dst_ports: Vec<u16>,
    pub drop_hits: u64,
    pub syn_only_count: u64,
    pub proto: Protocol,
    pub country: Option<String>,
    pub asn: Option<u32>,
    pub asn_org: Option<String>,
    pub from_management_zone: bool,
}

/// Rajada em porta de autenticação (`FlowWindowSummary.authPortBursts[]`).
#[derive(Debug, Clone)]
pub struct AuthPortBurst {
    pub src_ip: IpAddr,
    pub dst_port: u16,
    pub proto: Protocol,
    pub new_conns_count: u64,
    pub short_conn_count: u64,
    pub drop_hits: u64,
    pub country: Option<String>,
    pub asn: Option<u32>,
    pub from_management_or_vpn: bool,
}

/// Fluxo outbound aceito cruzando para zona `wan` (`FlowWindowSummary.egressFlows[]`).
#[derive(Debug, Clone)]
pub struct EgressFlowSample {
    pub src_ip: IpAddr,
    pub src_device_id: Option<i64>,
    pub dst_ip: IpAddr,
    pub dst_port: u16,
    pub proto: Protocol,
    pub first_seen_at: DateTime<Utc>,
    pub last_seen_at: DateTime<Utc>,
    pub seen_timestamps: Vec<DateTime<Utc>>,
    pub conn_count: u64,
    pub bytes_out: u64,
    pub bytes_in: u64,
    pub country: Option<String>,
    pub asn: Option<u32>,
    pub asn_org: Option<String>,
}

/// Porta local que recebeu tráfego `accept` vindo da zona `wan` (`inboundAcceptedPorts[]`).
#[derive(Debug, Clone)]
pub struct InboundAcceptedPort {
    pub dst_ip: IpAddr,
    pub dst_port: u16,
    pub proto: Protocol,
    pub rule_id: Option<String>,
    pub conns_count: u64,
    pub bytes_in: u64,
}

/// Entrada dinâmica observada em `/ip/firewall/address-list` do MikroTik RouterOS.
#[derive(Debug, Clone)]
pub struct DynamicAddressListHit {
    pub list_name: String,
    pub address: IpAddr,
    pub timeout_remaining_secs: Option<u64>,
    pub comment: Option<String>,
    pub already_blocked_by_rule: bool,
}

/// Resumo de janela consumido pelo `DetectionEngine` (`FlowWindowSummary`).
#[derive(Debug, Clone)]
pub struct DetectionWindowInput {
    pub target_id: i64,
    pub target_name: String,
    pub site_id: Option<i64>,
    pub device_id: Option<i64>,
    pub window_start: DateTime<Utc>,
    pub window_end: DateTime<Utc>,
    pub window_secs: u64,
    pub total_targets_in_fleet: usize,
    pub geoip_available: bool,
    pub target_history_days: u32,
    pub active_link_test: bool,
    pub zone_counters: Vec<ZoneCounterWindow>,
    pub top_drop_sources: Vec<TopDropSource>,
    pub auth_port_bursts: Vec<AuthPortBurst>,
    pub egress_flows: Vec<EgressFlowSample>,
    pub inbound_accepted_ports: Vec<InboundAcceptedPort>,
    pub dynamic_address_list_hits: Vec<DynamicAddressListHit>,
}
