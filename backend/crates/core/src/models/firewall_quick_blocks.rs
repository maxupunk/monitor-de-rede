use sea_orm::entity::prelude::*;

pub use super::_entities::firewall_quick_blocks::{ActiveModel, Column, Entity, Model};

pub type FirewallQuickBlocks = Entity;

impl ActiveModelBehavior for ActiveModel {}
