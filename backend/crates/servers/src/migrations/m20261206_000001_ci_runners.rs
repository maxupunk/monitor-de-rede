//! Runners do GitHub Actions providos pelo NetMonitor (ADR 029).
//!
//! * `ci_runner_pools` — um pool por repositório e servidor (agente): quantos
//!   runners efêmeros manter prontos, com que rótulos, imagem e teto de
//!   CPU/memória. O termo aceito para repositório público fica gravado
//!   (`public_ack_by`/`public_ack_at`).
//! * `ci_runners` — uma linha por runner efêmero (um job e acabou); também é
//!   o histórico do pool. A configuração JIT **nunca** vem para cá.
//! * `deploy_github_connections.can_manage_runners` — o app tem
//!   `administration: write` na instalação. Nas instaladas a coluna entra
//!   `false` e o `claim`/`refresh` da conexão a acerta.

use sea_orm_migration::prelude::*;

use netmonitor_core::schema::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

const POOLS: &str = "ci_runner_pools";
const RUNNERS: &str = "ci_runners";
const CONNECTIONS: &str = "deploy_github_connections";
const CAN_MANAGE_RUNNERS: &str = "can_manage_runners";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        if !m.has_column(CONNECTIONS, CAN_MANAGE_RUNNERS).await? {
            m.alter_table(
                Table::alter()
                    .table(Alias::new(CONNECTIONS))
                    .add_column(boolean(CAN_MANAGE_RUNNERS).default(false))
                    .to_owned(),
            )
            .await?;
        }

        if !m.has_table(POOLS).await? {
            let mut stmt = table(POOLS);
            stmt.col(big_pk_auto("id"))
                .col(string_len("name", 80))
                // O agente (host) onde os runners sobem.
                .col(big_integer("probe_id"))
                .col(big_integer("github_connection_id"))
                // `repository` (v1) ou `organization` (v2).
                .col(string_len("scope", 16))
                // `dono/repo`.
                .col(string_len_null("repository", 140))
                .col(string_len_null("organization", 39))
                .col(integer_null("runner_group_id"))
                // Array JSON, sem `self-hosted`/`netmonitor` (a view os põe).
                .col(text("labels"))
                .col(integer("desired_runners").default(1))
                .col(string_len("image", 255))
                .col(string_len_null("cpus", 16))
                .col(string_len_null("memory", 16))
                // Cache entre jobs: recusado em repositório público.
                .col(boolean("tool_cache").default(false))
                .col(boolean("public_repository").default(false))
                .col(string_len_null("public_ack_by", 120))
                .col(timestamp_with_time_zone_null("public_ack_at"))
                .col(boolean("enabled").default(true))
                .col(string_len("status", 24).default("starting"))
                .col(text_null("last_error"))
                // Contenção de laço de quebra.
                .col(integer("failures").default(0))
                .col(timestamp_with_time_zone_null("backoff_until"))
                .col(string_len_null("created_by", 120))
                .foreign_key(&mut fk(
                    POOLS,
                    "probe_id",
                    "probes",
                    ForeignKeyAction::Cascade,
                ))
                .foreign_key(&mut fk(
                    POOLS,
                    "github_connection_id",
                    CONNECTIONS,
                    ForeignKeyAction::Restrict,
                ));
            m.create_table(with_timestamps(stmt.take())).await?;
            m.create_index(unique("ci_runner_pools_name_unique", POOLS, &["name"]))
                .await?;
            m.create_index(index("ci_runner_pools_probe_id_idx", POOLS, &["probe_id"]))
                .await?;
            m.create_index(index(
                "ci_runner_pools_github_connection_id_idx",
                POOLS,
                &["github_connection_id"],
            ))
            .await?;
        }

        if !m.has_table(RUNNERS).await? {
            let mut stmt = table(RUNNERS);
            stmt.col(big_pk_auto("id"))
                .col(big_integer("pool_id"))
                // O id do runner no GitHub, para o `DELETE` dele.
                .col(big_integer_null("github_runner_id"))
                .col(string_len("name", 64))
                .col(string_len_null("container", 128))
                // `starting`, `idle`, `busy`, `finished`, `failed`, `stopped`
                // ou `lost`.
                .col(string_len("status", 16))
                .col(boolean("stop_requested").default(false))
                .col(string_len_null("job_name", 255))
                .col(string_len_null("job_result", 24))
                .col(text_null("error"))
                .col(timestamp_with_time_zone_null("started_at"))
                .col(timestamp_with_time_zone_null("job_started_at"))
                .col(timestamp_with_time_zone_null("finished_at"))
                .foreign_key(&mut fk(
                    RUNNERS,
                    "pool_id",
                    POOLS,
                    ForeignKeyAction::Cascade,
                ));
            m.create_table(with_timestamps(stmt.take())).await?;
            m.create_index(index(
                "ci_runners_pool_status_idx",
                RUNNERS,
                &["pool_id", "status"],
            ))
            .await?;
            m.create_index(index("ci_runners_created_at_idx", RUNNERS, &["created_at"]))
                .await?;
        }
        Ok(())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.drop_table(drop(RUNNERS)).await?;
        m.drop_table(drop(POOLS)).await?;
        if m.has_column(CONNECTIONS, CAN_MANAGE_RUNNERS).await? {
            m.alter_table(
                Table::alter()
                    .table(Alias::new(CONNECTIONS))
                    .drop_column(Alias::new(CAN_MANAGE_RUNNERS))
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
        assert!(manager.has_table("ci_runner_pools").await.expect("pools"));
        assert!(manager.has_table("ci_runners").await.expect("runners"));
        assert!(manager
            .has_column("deploy_github_connections", "can_manage_runners")
            .await
            .expect("coluna"));

        // Idempotência num banco já instalado: chamar `up` de novo não falha.
        super::Migration.up(&manager).await.expect("idempotente");

        // `down` remove as tabelas novas e a coluna, e `up` recria tudo.
        super::Migration.down(&manager).await.expect("down");
        assert!(!manager.has_table("ci_runner_pools").await.expect("pools"));
        assert!(!manager.has_table("ci_runners").await.expect("runners"));
        assert!(!manager
            .has_column("deploy_github_connections", "can_manage_runners")
            .await
            .expect("coluna"));
        super::Migration.up(&manager).await.expect("up de novo");
        assert!(manager.has_table("ci_runner_pools").await.expect("pools"));
        assert!(manager.has_table("ci_runners").await.expect("runners"));
        assert!(manager
            .has_column("deploy_github_connections", "can_manage_runners")
            .await
            .expect("coluna"));
    }
}
