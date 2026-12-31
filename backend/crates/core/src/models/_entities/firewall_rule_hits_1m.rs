//! `SeaORM` Entity, alinhada aos tipos PostgreSQL (`firewall_rule_hits_1m`).

use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "firewall_rule_hits_1m")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub target_id: i64,
    pub bucket_at: DateTimeWithTimeZone,
    pub rule_id: String,
    pub packets: i64,
    pub bytes: i64,
    pub created_at: DateTimeWithTimeZone,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}
