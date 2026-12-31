//! `SeaORM` Entity, alinhada aos tipos PostgreSQL (`firewall_threat_suppressions`).

use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "firewall_threat_suppressions")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub target_id: Option<i64>,
    pub threat_kind: Option<String>,
    pub match_type: String,
    pub match_value: String,
    #[sea_orm(column_type = "Text")]
    pub reason: String,
    pub expires_at: Option<DateTimeWithTimeZone>,
    pub created_by_user_id: Option<i64>,
    pub created_at: DateTimeWithTimeZone,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}
