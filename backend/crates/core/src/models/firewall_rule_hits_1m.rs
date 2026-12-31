use sea_orm::entity::prelude::*;

pub use super::_entities::firewall_rule_hits_1m::{ActiveModel, Column, Entity, Model};

pub type FirewallRuleHits1m = Entity;

impl ActiveModelBehavior for ActiveModel {}
