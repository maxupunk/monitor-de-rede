//! `SeaORM` Entity, espelhando os tipos do PostgreSQL (`ci_runner_demand`).

use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "ci_runner_demand")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub pool_id: i64,
    #[sea_orm(unique)]
    pub github_job_id: i64,
    pub job_name: Option<String>,
    #[sea_orm(column_type = "Text")]
    pub labels: String,
    pub status: String,
    pub received_at: DateTimeWithTimeZone,
    pub expires_at: DateTimeWithTimeZone,
    pub created_at: DateTimeWithTimeZone,
    pub updated_at: DateTimeWithTimeZone,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}
