//! Modelo canônico de firewall multi-servidor (ADR 036).
//!
//! Todos os DTOs usam `#[serde(rename_all = "camelCase")]` (ou `snake_case` em
//! enums unitários de API) e derivam `ts_rs::TS` para manter contrato único
//! entre backend Rust e frontend Flutter/TS.

use std::net::IpAddr;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use ts_rs::TS;
use uuid::Uuid;

pub const CANONICAL_SCHEMA_VERSION: u16 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum TargetKind {
    LinuxAgent,
    OpenwrtDevice,
    MikrotikDevice,
}

impl TargetKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LinuxAgent => "linux_agent",
            Self::OpenwrtDevice => "openwrt_device",
            Self::MikrotikDevice => "mikrotik_device",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum DriverKind {
    DebianNftables,
    OpenwrtFw4,
    MikrotikRouterOs,
}

impl DriverKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DebianNftables => "debian_nftables",
            Self::OpenwrtFw4 => "openwrt_fw4",
            Self::MikrotikRouterOs => "mikrotik_routeros",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum CoexistenceMode {
    #[default]
    CoexistIsolatedTable,
    ObserveOnly,
    TakeoverAfterImport,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum FirewallTargetStatus {
    Synced,
    Drift,
    PendingConfirm,
    Applying,
    Error,
    Offline,
    NoPermission,
    Unmanaged,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum AgentFirewallPermission {
    None,
    Read,
    Write,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum QuickBlockDirection {
    Ingress,
    Egress,
}

impl QuickBlockDirection {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ingress => "ingress",
            Self::Egress => "egress",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum QuickBlockStatus {
    Applying,
    Active,
    Revoked,
    Expired,
    Failed,
}

impl QuickBlockStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Applying => "applying",
            Self::Active => "active",
            Self::Revoked => "revoked",
            Self::Expired => "expired",
            Self::Failed => "failed",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum RevisionStatus {
    Draft,
    PendingConfirm,
    Applied,
    RolledBack,
    Superseded,
    Failed,
}

impl RevisionStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::PendingConfirm => "pending_confirm",
            Self::Applied => "applied",
            Self::RolledBack => "rolled_back",
            Self::Superseded => "superseded",
            Self::Failed => "failed",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum PolicyAction {
    Accept,
    #[default]
    Drop,
    Reject,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum IpFamily {
    #[default]
    Any,
    Ipv4,
    Ipv6,
}

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, TS,
)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum ZoneRole {
    Wan,
    Lan,
    Vpn,
    Dmz,
    Management,
    Container,
    #[default]
    Custom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum Protocol {
    Tcp,
    Udp,
    TcpUdp,
    Icmp,
    Icmpv6,
    Any,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum PortSpec {
    Single { port: u16 },
    Range { start: u16, end: u16 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum RuleDirection {
    Input,
    Output,
    Forward,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum RejectWith {
    IcmpPortUnreachable,
    IcmpHostUnreachable,
    IcmpAdminProhibited,
    TcpReset,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum RuleAction {
    Accept,
    Drop,
    Reject {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        with: Option<RejectWith>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum TimeUnit {
    Second,
    Minute,
    Hour,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct RateLimit {
    pub count: u32,
    pub per: TimeUnit,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub burst: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct LogOptions {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit_per_min: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum Weekday {
    Mon,
    Tue,
    Wed,
    Thu,
    Fri,
    Sat,
    Sun,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct RuleSchedule {
    /// Horário inicial no formato `HH:MM`.
    pub start_time: String,
    /// Horário final no formato `HH:MM`.
    pub stop_time: String,
    #[serde(default)]
    pub weekdays: Vec<Weekday>,
    #[serde(default)]
    pub utc: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum RuleOrigin {
    #[default]
    Manual,
    Wizard {
        template: String,
    },
    ThreatResponse {
        #[ts(type = "number")]
        alert_id: i64,
    },
    Imported,
    SystemGuard,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct DefaultPolicies {
    #[serde(default = "default_drop")]
    pub input: PolicyAction,
    #[serde(default = "default_accept")]
    pub output: PolicyAction,
    #[serde(default = "default_drop")]
    pub forward: PolicyAction,
    #[serde(default = "default_true")]
    pub syn_flood_protection: bool,
    #[serde(default = "default_true")]
    pub drop_invalid: bool,
    #[serde(default = "default_true")]
    pub allow_established_related: bool,
    #[serde(default = "default_true")]
    pub allow_loopback: bool,
    #[serde(default = "default_true")]
    pub ipv6_enabled: bool,
}

impl Default for DefaultPolicies {
    fn default() -> Self {
        Self {
            input: PolicyAction::Drop,
            output: PolicyAction::Accept,
            forward: PolicyAction::Drop,
            syn_flood_protection: true,
            drop_invalid: true,
            allow_established_related: true,
            allow_loopback: true,
            ipv6_enabled: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct FirewallZone {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub interfaces: Vec<String>,
    #[serde(default)]
    pub logical_networks: Vec<String>,
    #[serde(default)]
    pub subnets: Vec<String>,
    #[serde(default = "default_drop")]
    pub input: PolicyAction,
    #[serde(default = "default_accept")]
    pub output: PolicyAction,
    #[serde(default = "default_drop")]
    pub forward: PolicyAction,
    #[serde(default)]
    pub masquerade: bool,
    #[serde(default)]
    pub mss_clamping: bool,
    #[serde(default)]
    pub role: ZoneRole,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct ZoneForwarding {
    pub id: String,
    pub src_zone: String,
    pub dest_zone: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub family: IpFamily,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum AddressEntry {
    Ip {
        #[ts(type = "string")]
        ip: IpAddr,
    },
    Cidr {
        cidr: String,
    },
    Range {
        #[ts(type = "string")]
        start: IpAddr,
        #[ts(type = "string")]
        end: IpAddr,
    },
    Mac {
        mac: String,
    },
    Country {
        /// Código ISO-3166 alpha-2 em maiúsculas (ex.: `"BR"`).
        code: String,
    },
    Fqdn {
        hostname: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct AddressGroup {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub entries: Vec<AddressEntry>,
    #[serde(default)]
    pub is_dynamic_blocklist: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum AddressMatchKind {
    #[default]
    Any,
    Inline {
        entries: Vec<AddressEntry>,
    },
    GroupRef {
        group_id: String,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct AddressMatch {
    #[serde(flatten)]
    pub match_kind: AddressMatchKind,
    #[serde(default)]
    pub negate: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct ServiceEntry {
    pub protocol: Protocol,
    #[serde(default)]
    pub ports: Vec<PortSpec>,
    #[serde(default)]
    pub icmp_types: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct ServiceGroup {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub entries: Vec<ServiceEntry>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum ServiceMatchKind {
    #[default]
    Any,
    Inline {
        entries: Vec<ServiceEntry>,
    },
    GroupRef {
        group_id: String,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct ServiceMatch {
    #[serde(flatten)]
    pub match_kind: ServiceMatchKind,
    #[serde(default)]
    pub negate: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct FirewallRule {
    #[ts(type = "string")]
    pub id: Uuid,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub priority: i32,
    pub direction: RuleDirection,
    #[serde(default)]
    pub family: IpFamily,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub src_zone: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dest_zone: Option<String>,
    #[serde(default)]
    pub src: AddressMatch,
    #[serde(default)]
    pub dest: AddressMatch,
    #[serde(default)]
    pub service: ServiceMatch,
    pub action: RuleAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit: Option<RateLimit>,
    #[serde(default)]
    pub log: LogOptions,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<RuleSchedule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub origin: RuleOrigin,
    #[serde(default = "default_true")]
    pub counter_enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum NatKind {
    PortForward {
        #[serde(rename = "srcZone")]
        src_zone: String,
        proto: Protocol,
        #[serde(rename = "externalPort")]
        external_port: PortSpec,
        #[serde(rename = "internalIp")]
        #[ts(type = "string")]
        internal_ip: IpAddr,
        #[serde(
            default,
            rename = "internalPort",
            skip_serializing_if = "Option::is_none"
        )]
        internal_port: Option<PortSpec>,
        #[serde(default, rename = "destZone", skip_serializing_if = "Option::is_none")]
        dest_zone: Option<String>,
        #[serde(default, rename = "srcDip", skip_serializing_if = "Option::is_none")]
        src_dip: Option<String>,
        #[serde(default)]
        reflection: bool,
        #[serde(default, rename = "allowedSrc")]
        allowed_src: AddressMatch,
    },
    Masquerade {
        #[serde(rename = "outZone")]
        out_zone: String,
        #[serde(default)]
        src: AddressMatch,
    },
    Snat {
        #[serde(rename = "outZone")]
        out_zone: String,
        #[serde(default)]
        src: AddressMatch,
        #[serde(rename = "toIp")]
        #[ts(type = "string")]
        to_ip: IpAddr,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct NatRule {
    #[ts(type = "string")]
    pub id: Uuid,
    pub name: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub priority: i32,
    pub nat: NatKind,
    #[serde(default)]
    pub log: bool,
    #[serde(default = "default_true")]
    pub counter_enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct ManagementGuard {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_ssh_ports")]
    pub preserve_ssh_ports: Vec<u16>,
    #[serde(default)]
    pub preserve_management_cidrs: Vec<String>,
    #[serde(default = "default_true")]
    pub preserve_agent_egress: bool,
    #[serde(default = "default_true")]
    pub preserve_established: bool,
}

impl Default for ManagementGuard {
    fn default() -> Self {
        Self {
            enabled: true,
            preserve_ssh_ports: default_ssh_ports(),
            preserve_management_cidrs: Vec::new(),
            preserve_agent_egress: true,
            preserve_established: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct CanonicalRuleset {
    #[serde(default = "default_schema_version")]
    pub schema_version: u16,
    #[serde(default)]
    pub defaults: DefaultPolicies,
    #[serde(default)]
    pub zones: Vec<FirewallZone>,
    #[serde(default)]
    pub zone_forwardings: Vec<ZoneForwarding>,
    #[serde(default)]
    pub address_groups: Vec<AddressGroup>,
    #[serde(default)]
    pub service_groups: Vec<ServiceGroup>,
    #[serde(default)]
    pub rules: Vec<FirewallRule>,
    #[serde(default)]
    pub nat_rules: Vec<NatRule>,
    #[serde(default)]
    pub management_guard: ManagementGuard,
}

impl Default for CanonicalRuleset {
    fn default() -> Self {
        Self {
            schema_version: CANONICAL_SCHEMA_VERSION,
            defaults: DefaultPolicies::default(),
            zones: Vec::new(),
            zone_forwardings: Vec::new(),
            address_groups: Vec::new(),
            service_groups: Vec::new(),
            rules: Vec::new(),
            nat_rules: Vec::new(),
            management_guard: ManagementGuard::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct PendingTxSummary {
    #[ts(type = "string")]
    pub transaction_id: Uuid,
    #[ts(type = "number")]
    pub revision_id: i64,
    pub applied_at: DateTime<Utc>,
    pub confirm_deadline: DateTime<Utc>,
    pub remaining_secs: u32,
    pub server_now: DateTime<Utc>,
}

const fn default_true() -> bool {
    true
}

const fn default_drop() -> PolicyAction {
    PolicyAction::Drop
}

const fn default_accept() -> PolicyAction {
    PolicyAction::Accept
}

const fn default_schema_version() -> u16 {
    CANONICAL_SCHEMA_VERSION
}

fn default_ssh_ports() -> Vec<u16> {
    vec![22]
}
