use sea_orm::entity::prelude::*;

pub use super::_entities::firewall_traffic_hourly::{ActiveModel, Column, Entity, Model};

pub type FirewallTrafficHourly = Entity;

impl ActiveModelBehavior for ActiveModel {}
