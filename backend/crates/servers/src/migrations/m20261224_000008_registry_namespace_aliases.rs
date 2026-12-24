//! Os nomes antigos do registry: trocar o identificador de uma aplicação muda
//! `loja/api` para `mercado/api`, e quem ainda pede `loja/api` continua
//! baixando a mesma imagem.
//!
//! Mora na base da área, e não no crate do registry: quem dá nome ao namespace
//! é o identificador da aplicação de deploy.

use sea_orm_migration::prelude::*;

use netmonitor_core::schema::*;

const TABLE: &str = "registry_namespace_aliases";

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        if m.has_table(TABLE).await? {
            return Ok(());
        }
        let mut stmt = table(TABLE);
        stmt.col(big_pk_auto("id"))
            // O nome antigo (`loja`), só de leitura.
            .col(string_len("namespace", 255))
            // O nome atual (`mercado`), nunca outro apelido.
            .col(string_len("target", 255));
        m.create_table(append_only(stmt.take())).await?;
        m.create_index(unique(
            "registry_namespace_aliases_namespace_unique",
            TABLE,
            &["namespace"],
        ))
        .await?;
        m.create_index(index(
            "registry_namespace_aliases_target_index",
            TABLE,
            &["target"],
        ))
        .await
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.drop_table(drop(TABLE)).await
    }
}

#[cfg(test)]
mod tests {
    use sea_orm::Database;
    use sea_orm_migration::prelude::*;

    use crate::migrations::{MigratorTrait, TestMigrator};

    #[tokio::test]
    async fn migration_sobe_reaplica_e_desce_no_sqlite() {
        let db = Database::connect("sqlite::memory:").await.expect("sqlite");
        TestMigrator::up(&db, None).await.expect("up");
        let manager = SchemaManager::new(&db);
        super::Migration.up(&manager).await.expect("idempotente");
        super::Migration.down(&manager).await.expect("down");
        assert!(!manager.has_table(super::TABLE).await.expect("tabela"));
        super::Migration.up(&manager).await.expect("up de novo");
        assert!(manager.has_table(super::TABLE).await.expect("tabela"));
    }
}
