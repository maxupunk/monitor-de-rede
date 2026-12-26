//! Modos de execução/escalonamento de pools e fila de demanda de runners (ADR 034).
//!
//! * `ci_runner_pools.runtime` — `docker` (padrão) ou `native` (Windows nativo).
//! * `ci_runner_pools.scaling_mode` — `fixed` (padrão) ou `on_demand`.
//! * `deploy_github_connections.last_workflow_job_at` — último webhook
//!   `workflow_job` recebido na conexão (diagnóstico do modo sob demanda).
//! * `ci_runner_demand` — demanda de jobs `workflow_job` enfileirados por pool.

use sea_orm_migration::prelude::*;

use netmonitor_core::schema::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

const POOLS: &str = "ci_runner_pools";
const CONNECTIONS: &str = "deploy_github_connections";
const DEMAND: &str = "ci_runner_demand";

const RUNTIME: &str = "runtime";
const SCALING_MODE: &str = "scaling_mode";
const LAST_WORKFLOW_JOB_AT: &str = "last_workflow_job_at";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        if !m.has_column(POOLS, RUNTIME).await? {
            m.alter_table(
                Table::alter()
                    .table(Alias::new(POOLS))
                    .add_column(string_len(RUNTIME, 16).default("docker"))
                    .to_owned(),
            )
            .await?;
        }

        if !m.has_column(POOLS, SCALING_MODE).await? {
            m.alter_table(
                Table::alter()
                    .table(Alias::new(POOLS))
                    .add_column(string_len(SCALING_MODE, 16).default("fixed"))
                    .to_owned(),
            )
            .await?;
        }

        if !m.has_column(CONNECTIONS, LAST_WORKFLOW_JOB_AT).await? {
            m.alter_table(
                Table::alter()
                    .table(Alias::new(CONNECTIONS))
                    .add_column(timestamp_with_time_zone_null(LAST_WORKFLOW_JOB_AT))
                    .to_owned(),
            )
            .await?;
        }

        if !m.has_table(DEMAND).await? {
            let mut stmt = table(DEMAND);
            stmt.col(big_pk_auto("id"))
                .col(big_integer("pool_id"))
                .col(big_integer("github_job_id"))
                .col(string_len_null("job_name", 255))
                .col(text("labels"))
                .col(string_len("status", 16).default("queued"))
                .col(timestamp_with_time_zone("received_at"))
                .col(timestamp_with_time_zone("expires_at"))
                .foreign_key(&mut fk(DEMAND, "pool_id", POOLS, ForeignKeyAction::Cascade));
            m.create_table(with_timestamps(stmt.take())).await?;
            m.create_index(unique(
                "ci_runner_demand_github_job_id_unique",
                DEMAND,
                &["github_job_id"],
            ))
            .await?;
            m.create_index(index(
                "ci_runner_demand_pool_status_received_idx",
                DEMAND,
                &["pool_id", "status", "received_at"],
            ))
            .await?;
        }

        Ok(())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.drop_table(drop(DEMAND)).await?;

        if m.has_column(CONNECTIONS, LAST_WORKFLOW_JOB_AT).await? {
            m.alter_table(
                Table::alter()
                    .table(Alias::new(CONNECTIONS))
                    .drop_column(Alias::new(LAST_WORKFLOW_JOB_AT))
                    .to_owned(),
            )
            .await?;
        }

        if m.has_column(POOLS, SCALING_MODE).await? {
            m.alter_table(
                Table::alter()
                    .table(Alias::new(POOLS))
                    .drop_column(Alias::new(SCALING_MODE))
                    .to_owned(),
            )
            .await?;
        }

        if m.has_column(POOLS, RUNTIME).await? {
            m.alter_table(
                Table::alter()
                    .table(Alias::new(POOLS))
                    .drop_column(Alias::new(RUNTIME))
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
            .has_column("ci_runner_pools", "runtime")
            .await
            .expect("runtime"));
        assert!(manager
            .has_column("ci_runner_pools", "scaling_mode")
            .await
            .expect("scaling_mode"));
        assert!(manager
            .has_column("deploy_github_connections", "last_workflow_job_at")
            .await
            .expect("last_workflow_job_at"));
        assert!(manager
            .has_table("ci_runner_demand")
            .await
            .expect("ci_runner_demand"));

        // Idempotência num banco já instalado: chamar `up` de novo não falha.
        super::Migration.up(&manager).await.expect("idempotente");

        // `down` remove a tabela nova e as colunas, e `up` recria tudo.
        super::Migration.down(&manager).await.expect("down");
        assert!(!manager
            .has_table("ci_runner_demand")
            .await
            .expect("ci_runner_demand"));
        assert!(!manager
            .has_column("ci_runner_pools", "runtime")
            .await
            .expect("runtime"));
        assert!(!manager
            .has_column("ci_runner_pools", "scaling_mode")
            .await
            .expect("scaling_mode"));
        assert!(!manager
            .has_column("deploy_github_connections", "last_workflow_job_at")
            .await
            .expect("last_workflow_job_at"));

        super::Migration.up(&manager).await.expect("up de novo");
        assert!(manager
            .has_table("ci_runner_demand")
            .await
            .expect("ci_runner_demand"));
        assert!(manager
            .has_column("ci_runner_pools", "runtime")
            .await
            .expect("runtime"));
        assert!(manager
            .has_column("ci_runner_pools", "scaling_mode")
            .await
            .expect("scaling_mode"));
        assert!(manager
            .has_column("deploy_github_connections", "last_workflow_job_at")
            .await
            .expect("last_workflow_job_at"));
    }
}
