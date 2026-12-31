use sea_orm::entity::prelude::*;

pub use super::_entities::firewall_reputation_entries::{ActiveModel, Column, Entity, Model};

pub type FirewallReputationEntries = Entity;

impl ActiveModelBehavior for ActiveModel {}
