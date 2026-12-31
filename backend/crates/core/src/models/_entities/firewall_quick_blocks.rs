//! `SeaORM` Entity, alinhada aos tipos PostgreSQL (`firewall_quick_blocks`).

use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "firewall_quick_blocks")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub target_id: i64,
    pub cidr: String,
    pub family: String,
    pub direction: String,
    #[sea_orm(column_type = "Text", nullable)]
    pub reason: Option<String>,
    pub source_alert_id: Option<i64>,
    pub expires_at: Option<DateTimeWithTimeZone>,
    pub status: String,
    pub created_by: Option<i64>,
    pub revoked_at: Option<DateTimeWithTimeZone>,
    pub revoked_by: Option<i64>,
    pub created_at: DateTimeWithTimeZone,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}
