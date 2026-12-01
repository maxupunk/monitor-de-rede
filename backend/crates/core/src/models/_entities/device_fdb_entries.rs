//! `SeaORM` Entity, aligned with PostgreSQL `INT8`/`INT4` types for `device_fdb_entries`.

use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "device_fdb_entries")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub device_id: i64,
    pub interface_id: Option<i64>,
    pub mac_address: String,
    pub interface_name: Option<String>,
    pub if_index: Option<i32>,
    pub bridge_port: Option<i32>,
    pub vlan_id: Option<i32>,
    pub source_kind: String,
    pub observed_at: DateTimeWithTimeZone,
    pub created_at: DateTimeWithTimeZone,
    pub updated_at: DateTimeWithTimeZone,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(
        belongs_to = "super::devices::Entity",
        from = "Column::DeviceId",
        to = "super::devices::Column::Id",
        on_update = "Cascade",
        on_delete = "Cascade"
    )]
    Devices,
    #[sea_orm(
        belongs_to = "super::device_interfaces::Entity",
        from = "Column::InterfaceId",
        to = "super::device_interfaces::Column::Id",
        on_update = "Cascade",
        on_delete = "SetNull"
    )]
    DeviceInterfaces,
}

impl Related<super::devices::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Devices.def()
    }
}

impl Related<super::device_interfaces::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::DeviceInterfaces.def()
    }
}
