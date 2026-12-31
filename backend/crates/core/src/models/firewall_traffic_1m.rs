use sea_orm::entity::prelude::*;

pub use super::_entities::firewall_traffic_1m::{ActiveModel, Column, Entity, Model};

pub type FirewallTraffic1m = Entity;

impl ActiveModelBehavior for ActiveModel {}
