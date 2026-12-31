//! `SeaORM` Entity, alinhada aos tipos PostgreSQL (`firewall_targets`).

use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "firewall_targets")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub name: String,
    pub target_kind: String,
    pub driver_kind: String,
    pub probe_id: Option<i64>,
    pub device_id: Option<i64>,
    pub site_id: Option<i64>,
    pub enabled: bool,
    pub coexistence_mode: String,
    #[sea_orm(column_type = "JsonBinary")]
    pub management_guard_json: Json,
    pub desired_revision_id: Option<i64>,
    pub applied_revision_id: Option<i64>,
    pub pending_revision_id: Option<i64>,
    pub observed_state_hash: Option<String>,
    pub drift_status: String,
    pub last_inspected_at: Option<DateTimeWithTimeZone>,
    pub pending_tx_id: Option<String>,
    pub pending_confirm_deadline: Option<DateTimeWithTimeZone>,
    #[sea_orm(column_type = "JsonBinary", nullable)]
    pub capabilities_json: Option<Json>,
    #[sea_orm(column_type = "JsonBinary", nullable)]
    pub unmanaged_warning_json: Option<Json>,
    pub created_at: DateTimeWithTimeZone,
    pub updated_at: DateTimeWithTimeZone,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}
