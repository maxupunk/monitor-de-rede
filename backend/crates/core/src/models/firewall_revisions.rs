use sea_orm::entity::prelude::*;

pub use super::_entities::firewall_revisions::{ActiveModel, Column, Entity, Model};

pub type FirewallRevisions = Entity;

impl ActiveModelBehavior for ActiveModel {}
