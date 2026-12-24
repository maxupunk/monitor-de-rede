use sea_orm::{entity::prelude::*, QueryOrder};

pub use super::_entities::registry_repositories::{ActiveModel, Column, Entity, Model};

pub type RegistryRepositories = Entity;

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

/// O repositório com exatamente este nome.
///
/// # Errors
///
/// Banco.
pub async fn by_name<C: ConnectionTrait>(db: &C, name: &str) -> Result<Option<Model>, DbErr> {
    Entity::find().filter(Column::Name.eq(name)).one(db).await
}

/// Os repositórios de um namespace (`loja` → `loja/api`, `loja/web`), por id.
///
/// # Errors
///
/// Banco.
pub async fn in_namespace<C: ConnectionTrait>(
    db: &C,
    namespace: &str,
) -> Result<Vec<Model>, DbErr> {
    let prefix = format!("{namespace}/");
    Ok(Entity::find()
        .filter(Column::Name.starts_with(&prefix))
        .order_by_asc(Column::Id)
        .all(db)
        .await?
        .into_iter()
        // O `LIKE` do SQLite não diferencia caixa e trata `_` como curinga.
        .filter(|repository| repository.name.starts_with(&prefix))
        .collect())
}
