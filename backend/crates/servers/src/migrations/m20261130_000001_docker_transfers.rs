//! Migrações de container e de projeto entre servidores (ADR 026).
//!
//! * `docker_transfers` — cada migração, da conferência à decisão sobre a
//!   origem, com o log inteiro. O compose e o `.env` do destino vão cifrados
//!   (levam o ambiente dos serviços, senhas incluídas); o que copiar
//!   (`spec`) vai em claro, sem segredo.
//!
//! Tabela nova: nada muda nas instaladas além de ela passar a existir.

use sea_orm_migration::prelude::*;

use netmonitor_core::schema::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

const TABLE: &str = "docker_transfers";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        if !m.has_table(TABLE).await? {
            let mut stmt = table(TABLE);
            stmt.col(big_pk_auto("id"))
                // `project` ou `container`.
                .col(string_len("kind", 16))
                // `move` ou `clone`.
                .col(string_len("mode", 16))
                // `direct` (tar com SHA-256) ou `rsync` (duas passadas).
                .col(string_len("copy_method", 16).default("direct"))
                .col(string_len("status", 24))
                .col(string_len_null("stage", 24))
                .col(string_len("source_host_key", 64))
                .col(string_len("source_host_name", 120))
                // O projeto compose ou o container da origem.
                .col(string_len("source_ref", 255))
                .col(string_len("target_host_key", 64))
                .col(string_len("target_host_name", 120))
                .col(string_len("target_project", 64))
                // `TransferSpec` em JSON: volumes, imagens, containers e a
                // política de reinício de cada um (para desfazer).
                .col(text("spec"))
                .col(text("compose_encrypted"))
                .col(text_null("env_encrypted"))
                // Dias de "origem guardada"; nulo é "até o operador limpar".
                .col(integer_null("retain_days"))
                .col(timestamp_with_time_zone_null("retain_until"))
                // Quando o aviso do prazo vencido saiu (uma vez só).
                .col(timestamp_with_time_zone_null("reminded_at"))
                .col(text_null("error"))
                .col(text_null("log"))
                .col(string_len_null("created_by", 120))
                .col(string_len_null("decided_by", 120))
                // Agendada: quando a rotina do líder começa.
                .col(timestamp_with_time_zone_null("scheduled_for"))
                .col(timestamp_with_time_zone_null("started_at"))
                .col(timestamp_with_time_zone_null("finished_at"));
            m.create_table(with_timestamps(stmt.take())).await?;
            m.create_index(index("docker_transfers_status_idx", TABLE, &["status"]))
                .await?;
            m.create_index(index(
                "docker_transfers_created_at_idx",
                TABLE,
                &["created_at"],
            ))
            .await?;
        }
        Ok(())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.drop_table(drop(TABLE)).await
    }
}
