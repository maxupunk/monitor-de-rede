pub use super::_entities::device_interfaces::{ActiveModel, Entity, Model};
use sea_orm::entity::prelude::*;
pub type DeviceInterfaces = Entity;

#[async_trait::async_trait]
impl ActiveModelBehavior for ActiveModel {
    async fn before_save<C>(self, _db: &C, insert: bool) -> std::result::Result<Self, DbErr>
    where
        C: ConnectionTrait,
    {
        if !insert && self.updated_at.is_unchanged() {
            let mut this = self;
            this.updated_at = sea_orm::ActiveValue::Set(chrono::Utc::now().into());
            Ok(this)
        } else {
            Ok(self)
        }
    }
}

impl Model {
    /// O equipamento informou a porta como desligada de propósito
    /// (`ifAdminStatus = down`). Desconhecido não é desligada.
    ///
    /// Não confundir com `admin_status`, que é a escolha de acompanhar ou não
    /// a porta nesta central.
    #[must_use]
    pub fn is_disabled_on_device(&self) -> bool {
        self.device_admin_status.as_deref() == Some("down")
    }
}

// implement your write-oriented logic here
impl ActiveModel {}

// implement your custom finders, selectors oriented logic here
impl Entity {}
