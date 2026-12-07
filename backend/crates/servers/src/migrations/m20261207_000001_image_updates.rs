//! Atualização de imagens nos servidores Docker (ADR 030).
//!
//! * `image_update_policies` — o modo de atualização (`off`, `notify`,
//!   `auto_ci`, `auto`) por servidor, projeto compose ou container, com
//!   repositório/ref do CI, janela e credencial opcional.
//! * `image_update_checks` — o resultado da última verificação de cada
//!   container nomeado no servidor (digest local vs. remoto e status).
//! * `image_update_runs` — histórico e fila das atualizações (manuais, do CI,
//!   agendadas, do registry próprio e reversões).
//!
//! Só cria tabelas novas: nada muda nas tabelas já instaladas.

use sea_orm_migration::prelude::*;

use netmonitor_core::schema::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

const POLICIES: &str = "image_update_policies";
const CHECKS: &str = "image_update_checks";
const RUNS: &str = "image_update_runs";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        if !m.has_table(POLICIES).await? {
            let mut stmt = table(POLICIES);
            stmt.col(big_pk_auto("id"))
                .col(big_integer("probe_id"))
                // `host`, `project` ou `container`.
                .col(string_len("scope", 16))
                // Vazio quando `scope = host`.
                .col(string_len("target", 255).default(""))
                // `off`, `notify`, `auto_ci` ou `auto`.
                .col(string_len("mode", 16))
                .col(string_len_null("github_repository", 140))
                .col(string_len_null("github_ref", 255))
                .col(big_integer_null("credential_id"))
                .col(string_len_null("window_start", 5))
                .col(string_len_null("window_end", 5))
                .col(boolean("requires_approval").default(false))
                .col(string_len_null("created_by", 120))
                .foreign_key(&mut fk(
                    POLICIES,
                    "probe_id",
                    "probes",
                    ForeignKeyAction::Cascade,
                ))
                .foreign_key(&mut fk(
                    POLICIES,
                    "credential_id",
                    "deploy_credentials",
                    ForeignKeyAction::SetNull,
                ));
            m.create_table(with_timestamps(stmt.take())).await?;
            m.create_index(unique(
                "image_update_policies_probe_scope_target_unique",
                POLICIES,
                &["probe_id", "scope", "target"],
            ))
            .await?;
        }

        if !m.has_table(CHECKS).await? {
            let mut stmt = table(CHECKS);
            stmt.col(big_pk_auto("id"))
                .col(big_integer("probe_id"))
                .col(string_len("container_name", 255))
                .col(string_len("container_id", 128))
                .col(string_len_null("project", 255))
                .col(string_len_null("service", 255))
                .col(string_len("image", 512))
                .col(string_len("image_canonical", 512))
                .col(string_len("registry", 255))
                .col(string_len("local_image_id", 80))
                .col(string_len_null("local_digest", 80))
                .col(string_len_null("remote_digest", 80))
                .col(string_len("status", 24))
                .col(text_null("error"))
                .col(timestamp_with_time_zone_null("remote_changed_at"))
                .col(string_len_null("notified_digest", 80))
                .col(timestamp_with_time_zone_null("checked_at"))
                .foreign_key(&mut fk(
                    CHECKS,
                    "probe_id",
                    "probes",
                    ForeignKeyAction::Cascade,
                ));
            m.create_table(with_timestamps(stmt.take())).await?;
            m.create_index(unique(
                "image_update_checks_probe_container_unique",
                CHECKS,
                &["probe_id", "container_name"],
            ))
            .await?;
            m.create_index(index("image_update_checks_status_idx", CHECKS, &["status"]))
                .await?;
            m.create_index(index(
                "image_update_checks_image_canonical_idx",
                CHECKS,
                &["image_canonical"],
            ))
            .await?;
        }

        if !m.has_table(RUNS).await? {
            let mut stmt = table(RUNS);
            stmt.col(big_pk_auto("id"))
                .col(big_integer("probe_id"))
                .col(string_len("container_name", 255))
                .col(string_len_null("project", 255))
                .col(string_len("image", 512))
                // `manual`, `ci`, `schedule`, `registry` ou `revert`.
                .col(string_len("trigger", 16))
                .col(string_len("status", 24))
                .col(string_len_null("batch_id", 36))
                .col(integer("position").default(0))
                .col(string_len_null("from_image_id", 80))
                .col(string_len_null("to_image_id", 80))
                .col(string_len_null("from_digest", 80))
                .col(string_len_null("to_digest", 80))
                .col(string_len_null("expected_digest", 80))
                .col(string_len_null("revert_to", 80))
                .col(string_len_null("requested_by", 120))
                .col(string_len_null("github_repository", 140))
                .col(string_len_null("github_ref", 255))
                .col(string_len_null("commit_sha", 64))
                .col(string_len_null("operation_id", 36))
                .col(timestamp_with_time_zone_null("not_before"))
                .col(string_len_null("approved_by", 120))
                .col(text_null("error"))
                .col(text_null("log"))
                .col(timestamp_with_time_zone_null("started_at"))
                .col(timestamp_with_time_zone_null("finished_at"))
                .foreign_key(&mut fk(
                    RUNS,
                    "probe_id",
                    "probes",
                    ForeignKeyAction::Cascade,
                ));
            m.create_table(with_timestamps(stmt.take())).await?;
            m.create_index(index(
                "image_update_runs_probe_status_idx",
                RUNS,
                &["probe_id", "status"],
            ))
            .await?;
            m.create_index(index(
                "image_update_runs_batch_position_idx",
                RUNS,
                &["batch_id", "position"],
            ))
            .await?;
            m.create_index(index(
                "image_update_runs_created_at_idx",
                RUNS,
                &["created_at"],
            ))
            .await?;
        }
        Ok(())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.drop_table(drop(RUNS)).await?;
        m.drop_table(drop(CHECKS)).await?;
        m.drop_table(drop(POLICIES)).await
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
        for table in [
            "image_update_policies",
            "image_update_checks",
            "image_update_runs",
        ] {
            assert!(manager.has_table(table).await.expect("table"), "{table}");
        }

        // Idempotência num banco já instalado.
        super::Migration.up(&manager).await.expect("idempotente");

        super::Migration.down(&manager).await.expect("down");
        for table in [
            "image_update_policies",
            "image_update_checks",
            "image_update_runs",
        ] {
            assert!(!manager.has_table(table).await.expect("table"), "{table}");
        }

        super::Migration.up(&manager).await.expect("up de novo");
        for table in [
            "image_update_policies",
            "image_update_checks",
            "image_update_runs",
        ] {
            assert!(manager.has_table(table).await.expect("table"), "{table}");
        }
    }
}
