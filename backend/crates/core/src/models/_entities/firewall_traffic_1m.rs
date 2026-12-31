//! `SeaORM` Entity, alinhada aos tipos PostgreSQL (`firewall_traffic_1m`).

use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "firewall_traffic_1m")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub target_id: i64,
    pub bucket_at: DateTimeWithTimeZone,
    pub zone_id: String,
    pub direction: String,
    pub allowed_bytes: i64,
    pub allowed_packets: i64,
    pub blocked_packets: i64,
    pub rejected_packets: i64,
    pub new_conns: i32,
    pub active_conns_max: i32,
    pub syn_packets: i64,
    pub udp_packets: i64,
    pub icmp_packets: i64,
    pub invalid_packets: i64,
    pub conntrack_usage_pct: f32,
    pub created_at: DateTimeWithTimeZone,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}
