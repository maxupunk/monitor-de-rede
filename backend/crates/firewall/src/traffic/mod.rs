//! Coleta, normalização, enriquecimento, agregação, GeoIP, NetFlow/IPFIX,
//! retenção e entrega SSE de tráfego do módulo Firewall
//! (`docs/firewall/monitoramento_trafego.md`).

pub mod aggregator;
pub mod conntrack_parser;
pub mod coordinator;
pub mod enrich;
pub mod flow_collector;
pub mod geoip;
pub mod memory;
pub mod mikrotik_parser;
pub mod model;
pub mod nft_counters;
pub mod pipeline;
pub mod query;
pub mod remote_poller;
pub mod retention;
pub mod store;
pub mod syslog_observer;
pub mod syslog_parser;

pub use coordinator::{
    desired_firewall_live_interval, init_geoip_setting, sync_target_from_db, sync_targets_from_db,
    FirewallAgentTrafficDispatcher, FirewallRemoteBackgroundRoutine, FirewallTrafficService,
};
pub use geoip::GeoIpEnricher;
pub use memory::FirewallTrafficMemory;
pub use model::{
    traffic_snapshot_key, FirewallDropEvent, FlowWindowSummary, GeoInfo, GeoIpStatusDto,
    NormalizedFlowDelta, RuleHitDelta, RuleHitSummaryDto, TrafficCapabilitiesDto, TrafficFlowDto,
    TrafficFrameDto, TrafficHistoryResponse, TrafficNodeDto, TrafficOverflowDto,
    TrafficSeriesPointDto, TrafficSnapshotDto, TrafficSourceKind, TrafficTopEntryDto,
    TrafficTopResponse, TrafficTotalsDto, TrafficVerdict, TRAFFIC_FRAME_EVENT,
    TRAFFIC_SNAPSHOT_EVENT,
};
pub use pipeline::{FirewallTrafficConsumer, FirewallTrafficConsumers};
pub use retention::{FirewallTrafficMaintenanceRoutine, FirewallTrafficRetentionJob};
pub use syslog_observer::FirewallTrafficSyslogObserver;
