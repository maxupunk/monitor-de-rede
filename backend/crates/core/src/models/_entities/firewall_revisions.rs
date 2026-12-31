//! `SeaORM` Entity, alinhada aos tipos PostgreSQL (`firewall_revisions`).

use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "firewall_revisions")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub target_id: i64,
    pub version: i32,
    pub status: String,
    #[sea_orm(column_type = "JsonBinary")]
    pub canonical_json: Json,
    pub canonical_hash: String,
    #[sea_orm(column_type = "JsonBinary", nullable)]
    pub rendered_artifacts_json: Option<Json>,
    #[sea_orm(column_type = "JsonBinary", nullable)]
    pub diff_summary_json: Option<Json>,
    #[sea_orm(column_type = "Text", nullable)]
    pub change_note: Option<String>,
    pub created_by: Option<i64>,
    pub applied_by: Option<i64>,
    pub applied_at: Option<DateTimeWithTimeZone>,
    pub confirmed_at: Option<DateTimeWithTimeZone>,
    pub rolled_back_at: Option<DateTimeWithTimeZone>,
    pub created_at: DateTimeWithTimeZone,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}
