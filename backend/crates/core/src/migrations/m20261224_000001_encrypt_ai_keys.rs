//! Cifra as chaves de API da IA, gravadas em claro em `system_settings`
//! (`ai.settings`) até aqui.
//!
//! A regra mora em [`crate::ai::sealed_keys`]: um `UPDATE` só, que troca o
//! campo em claro pelo cifrado. Repetida, não encontra nada em claro; se
//! falhar, o valor fica como estava e o boot diz o motivo, sem a chave.

use sea_orm_migration::prelude::*;

use crate::ai::sealed_keys;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        sealed_keys::seal_stored(m.get_connection())
            .await
            .map_err(|error| DbErr::Migration(format!("cifrar as chaves de API da IA: {error}")))?;
        Ok(())
    }

    /// Não volta o segredo para texto puro: quem retornar à versão anterior
    /// digita a chave de novo.
    async fn down(&self, _m: &SchemaManager) -> Result<(), DbErr> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use sea_orm::{Database, DatabaseConnection};

    use super::*;
    use crate::{migrations::CoreMigrator, models::system_settings};
    use sea_orm_migration::MigratorTrait;

    async fn migrated() -> DatabaseConnection {
        let mut options = sea_orm::ConnectOptions::new("sqlite::memory:");
        options.max_connections(1);
        let db = Database::connect(options).await.unwrap();
        CoreMigrator::up(&db, None).await.unwrap();
        db
    }

    async fn stored(db: &DatabaseConnection) -> String {
        system_settings::Model::get(db, sealed_keys::STORAGE_KEY)
            .await
            .unwrap()
            .unwrap()
            .value
            .unwrap()
    }

    async fn store(db: &DatabaseConnection, text: &str) {
        system_settings::Model::set(db, sealed_keys::STORAGE_KEY, Some(text.to_owned()))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn cifra_o_que_estava_em_claro_e_repetir_nao_muda_nada() {
        let db = migrated().await;
        let manager = SchemaManager::new(&db);
        // Instalação sem IA configurada.
        Migration.up(&manager).await.unwrap();

        store(
            &db,
            r#"{"enabled":true,"openrouterApiKey":"sk-or","decider":{"apiKey":"sk-dec"}}"#,
        )
        .await;
        Migration.up(&manager).await.unwrap();
        let first = stored(&db).await;
        assert!(!first.contains("sk-or") && !first.contains("sk-dec"));
        let opened = sealed_keys::open(&first).unwrap();
        assert_eq!(opened["enabled"], true);
        assert_eq!(opened["openrouterApiKey"], "sk-or");
        assert_eq!(opened["decider"]["apiKey"], "sk-dec");

        Migration.up(&manager).await.unwrap();
        assert_eq!(stored(&db).await, first);
        assert_eq!(sealed_keys::count_unreadable(&db).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn configuracao_ilegivel_fica_como_esta() {
        let db = migrated().await;
        store(&db, "{nada").await;
        Migration.up(&SchemaManager::new(&db)).await.unwrap();
        assert_eq!(stored(&db).await, "{nada");
    }
}
