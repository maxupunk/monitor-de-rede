use sea_orm::entity::prelude::*;

pub use super::_entities::firewall_threat_suppressions::{ActiveModel, Column, Entity, Model};

pub type FirewallThreatSuppressions = Entity;

impl ActiveModelBehavior for ActiveModel {}
