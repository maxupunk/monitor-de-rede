//! Cifra a chave privada do Web Push, gravada em claro em `system_settings` até
//! aqui. A chave é a mesma: as inscrições dos aparelhos continuam valendo.
//!
//! A regra mora em [`crate::shared::push_key`].

use sea_orm_migration::prelude::*;

use crate::shared::push_key;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        push_key::seal_stored(m.get_connection())
            .await
            .map_err(|error| DbErr::Migration(format!("cifrar a chave do Web Push: {error}")))?;
        Ok(())
    }

    /// Não volta o segredo para texto puro: a versão anterior gera um par novo,
    /// e os aparelhos refazem a inscrição.
    async fn down(&self, _m: &SchemaManager) -> Result<(), DbErr> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use sea_orm::Database;
    use sea_orm_migration::MigratorTrait;

    use super::*;
    use crate::{migrations::CoreMigrator, models::system_settings};

    #[tokio::test]
    async fn cifra_a_mesma_chave_e_repetir_nao_muda_nada() {
        let mut options = sea_orm::ConnectOptions::new("sqlite::memory:");
        options.max_connections(1);
        let db = Database::connect(options).await.unwrap();
        CoreMigrator::up(&db, None).await.unwrap();
        let manager = SchemaManager::new(&db);
        assert_eq!(push_key::load(&db).await.unwrap(), None);

        let set = |key, value: &str| system_settings::Model::set(&db, key, Some(value.to_owned()));
        // As duas juntas: uma versão antiga gravou a em claro depois.
        set(push_key::SEALED, "antiga").await.unwrap();
        set(push_key::PLAIN, "chave-privada").await.unwrap();
        Migration.up(&manager).await.unwrap();
        assert!(system_settings::Model::get(&db, push_key::PLAIN)
            .await
            .unwrap()
            .is_none());
        let sealed = || async {
            system_settings::Model::get(&db, push_key::SEALED)
                .await
                .unwrap()
                .unwrap()
                .value
                .unwrap()
        };
        let first = sealed().await;
        assert!(!first.contains("chave-privada"));
        assert_eq!(
            push_key::load(&db).await.unwrap().as_deref(),
            Some("chave-privada")
        );

        Migration.up(&manager).await.unwrap();
        assert_eq!(sealed().await, first);

        // De outra ENCRYPTION_KEY: não derruba, e quem chama gera outra.
        set(push_key::SEALED, "bm90LW91cnM=").await.unwrap();
        assert_eq!(push_key::load(&db).await.unwrap(), None);
    }
}
