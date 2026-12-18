//! Limites de runners do GitHub por servidor (ADR 029).
//!
//! * `ci_runner_hosts` — uma linha por agente (`probe_id`) com o teto geral de
//!   runners simultâneos (`max_runners`) e os tetos opcionais por runner
//!   (`runner_cpus` / `runner_memory`).
//! * Servidores que já tinham pools cadastrados recebem um seed com
//!   `max(2, soma de desired_runners)` limitado a 32 para não regredir
//!   instalações em produção.

use sea_orm_migration::prelude::*;

use netmonitor_core::schema::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

const HOSTS: &str = "ci_runner_hosts";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        if !m.has_table(HOSTS).await? {
            let mut stmt = table(HOSTS);
            stmt.col(big_pk_auto("id"))
                .col(big_integer("probe_id"))
                .col(integer("max_runners").default(2))
                .col(string_len_null("runner_cpus", 16))
                .col(string_len_null("runner_memory", 16))
                .col(string_len_null("updated_by", 120))
                .foreign_key(&mut fk(
                    HOSTS,
                    "probe_id",
                    "probes",
                    ForeignKeyAction::Cascade,
                ));
            m.create_table(with_timestamps(stmt.take())).await?;
            m.create_index(unique(
                "ci_runner_hosts_probe_id_unique",
                HOSTS,
                &["probe_id"],
            ))
            .await?;

            if m.has_table("ci_runner_pools").await? {
                m.get_connection()
                    .execute_unprepared(
                        "INSERT INTO ci_runner_hosts \
                         (probe_id, max_runners, created_at, updated_at) \
                         SELECT probe_id, \
                         CASE \
                             WHEN SUM(desired_runners) > 32 THEN 32 \
                             WHEN SUM(desired_runners) < 2 THEN 2 \
                             ELSE SUM(desired_runners) \
                         END, \
                         CURRENT_TIMESTAMP, CURRENT_TIMESTAMP \
                         FROM ci_runner_pools \
                         GROUP BY probe_id",
                    )
                    .await?;
            }
        }
        Ok(())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.drop_table(drop(HOSTS)).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use sea_orm::{ConnectionTrait, Database, Statement};
    use sea_orm_migration::prelude::*;

    use crate::migrations::{MigratorTrait, TestMigrator};

    #[tokio::test]
    async fn migration_sobe_reaplica_desce_e_faz_seed_no_sqlite() {
        let db = Database::connect("sqlite::memory:").await.expect("sqlite");
        TestMigrator::up(&db, None).await.expect("up");
        let manager = SchemaManager::new(&db);
        assert!(manager.has_table("ci_runner_hosts").await.expect("hosts"));

        // Idempotência num banco já instalado: chamar `up` de novo não falha.
        super::Migration.up(&manager).await.expect("idempotente");

        // Derruba a tabela, cria pools pré-existentes e reexecuta `up` para conferir o seed.
        super::Migration.down(&manager).await.expect("down");
        assert!(!manager.has_table("ci_runner_hosts").await.expect("hosts"));

        db.execute_unprepared(
            "INSERT INTO probes (id, name, token_hash, status, created_at, updated_at) VALUES \
             (1, 'srv-a', 'h1', 'online', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP), \
             (2, 'srv-b', 'h2', 'online', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP), \
             (3, 'srv-c', 'h3', 'online', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
        )
        .await
        .expect("probes");
        db.execute_unprepared(
            "INSERT INTO deploy_github_connections \
             (id, account_login, account_type, app_id, app_slug, client_id, \
              private_key_encrypted, installation_id, can_write, can_manage_runners, \
              created_at, updated_at) VALUES \
             (1, 'acme', 'User', 1, 'netmonitor-app', 'Iv1.test', 'pem', 77, 0, 1, \
              CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
        )
        .await
        .expect("conn");
        db.execute_unprepared(
            "INSERT INTO ci_runner_pools \
             (name, probe_id, github_connection_id, scope, labels, desired_runners, image, \
              tool_cache, public_repository, enabled, status, failures, created_at, updated_at) \
             VALUES \
             ('p1', 1, 1, 'repository', '[]', 1, 'img', 0, 0, 1, 'starting', 0, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP), \
             ('p2', 2, 1, 'repository', '[]', 3, 'img', 0, 0, 1, 'starting', 0, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP), \
             ('p3', 2, 1, 'repository', '[]', 4, 'img', 0, 0, 1, 'starting', 0, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP), \
             ('p4', 3, 1, 'repository', '[]', 50, 'img', 0, 0, 1, 'starting', 0, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
        )
        .await
        .expect("pools");

        super::Migration.up(&manager).await.expect("up com seed");
        assert!(manager.has_table("ci_runner_hosts").await.expect("hosts"));

        let rows = db
            .query_all_raw(Statement::from_string(
                db.get_database_backend(),
                "SELECT probe_id, max_runners FROM ci_runner_hosts ORDER BY probe_id",
            ))
            .await
            .expect("select seed");
        let got: Vec<(i64, i32)> = rows
            .into_iter()
            .map(|r| {
                (
                    r.try_get("", "probe_id").expect("probe_id"),
                    r.try_get("", "max_runners").expect("max_runners"),
                )
            })
            .collect();
        assert_eq!(got, vec![(1, 2), (2, 7), (3, 32)]);
    }
}
