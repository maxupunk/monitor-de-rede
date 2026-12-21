//! Último instante em que o endereço de uma conexão de banco foi verificado
//! como alcançável (`address_verified_at`).
//!
//! Quando o último backup falha por rede e o operador clica em "Reencontrar
//! endereço" (ou vincula o contêiner), a central testa TCP/ponte e grava este
//! instante mesmo que host e porta não tenham mudado. A partir dele, o servidor
//! calcula `address_advice` (`verified` quando `address_verified_at >
//! last_backup_at`) sem depender de heurísticas no cliente.

use sea_orm_migration::prelude::*;

use netmonitor_core::schema::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

const TABLE: &str = "database_connections";
const COLUMN: &str = "address_verified_at";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        if !m.has_column(TABLE, COLUMN).await? {
            m.alter_table(
                Table::alter()
                    .table(Alias::new(TABLE))
                    .add_column(timestamp_with_time_zone_null(COLUMN))
                    .to_owned(),
            )
            .await?;
        }
        Ok(())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        if m.has_column(TABLE, COLUMN).await? {
            m.alter_table(
                Table::alter()
                    .table(Alias::new(TABLE))
                    .drop_column(Alias::new(COLUMN))
                    .to_owned(),
            )
            .await?;
        }
        Ok(())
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
        assert!(manager
            .has_column(super::TABLE, super::COLUMN)
            .await
            .expect("has_column"));

        // Idempotência num banco já instalado: chamar `up` de novo não falha.
        super::Migration.up(&manager).await.expect("idempotente");
        assert!(manager
            .has_column(super::TABLE, super::COLUMN)
            .await
            .expect("has_column após reaplicar"));

        // `down` remove a coluna e `up` volta a criá-la sem erro.
        super::Migration.down(&manager).await.expect("down");
        assert!(!manager
            .has_column(super::TABLE, super::COLUMN)
            .await
            .expect("has_column após down"));

        super::Migration.up(&manager).await.expect("re-up");
        assert!(manager
            .has_column(super::TABLE, super::COLUMN)
            .await
            .expect("has_column após re-up"));
    }
}
