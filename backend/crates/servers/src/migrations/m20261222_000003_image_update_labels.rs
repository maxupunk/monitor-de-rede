//! Labels que decidem a atualização de um container, gravadas com a última
//! verificação dele:
//!
//! * `update_label` — `com.netmonitor.update`, a restrição que o host impõe.
//!   Só em memória, ela sumia quando a central reiniciava, e um aviso do CI
//!   atualizava um container marcado como `notify`.
//! * `depends_on` — `com.docker.compose.depends_on`, a ordem de um lote.
//!
//! Vazias até a próxima verificação do servidor; até lá, a label é relida do
//! container antes de toda atualização automática.

use sea_orm_migration::prelude::*;

use netmonitor_core::schema::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

const TABLE: &str = "image_update_checks";
const UPDATE_LABEL: &str = "update_label";
const DEPENDS_ON: &str = "depends_on";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        for (name, column) in [
            (UPDATE_LABEL, string_len_null(UPDATE_LABEL, 64)),
            (DEPENDS_ON, text_null(DEPENDS_ON)),
        ] {
            if !m.has_column(TABLE, name).await? {
                m.alter_table(
                    Table::alter()
                        .table(Alias::new(TABLE))
                        .add_column(column)
                        .to_owned(),
                )
                .await?;
            }
        }
        Ok(())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        for name in [UPDATE_LABEL, DEPENDS_ON] {
            if m.has_column(TABLE, name).await? {
                m.alter_table(
                    Table::alter()
                        .table(Alias::new(TABLE))
                        .drop_column(Alias::new(name))
                        .to_owned(),
                )
                .await?;
            }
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
        super::Migration.up(&manager).await.expect("idempotente");
        super::Migration.down(&manager).await.expect("down");
        for name in [super::UPDATE_LABEL, super::DEPENDS_ON] {
            assert!(!manager
                .has_column(super::TABLE, name)
                .await
                .expect("coluna"));
        }
        super::Migration.up(&manager).await.expect("up de novo");
        for name in [super::UPDATE_LABEL, super::DEPENDS_ON] {
            assert!(manager
                .has_column(super::TABLE, name)
                .await
                .expect("coluna"));
        }
    }
}
