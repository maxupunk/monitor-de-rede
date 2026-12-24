//! Desativação e validade do peer da VPN.
//!
//! * `expires_at` — até quando o acesso vale; `NULL` é sem prazo.
//! * `suspended_at` — quando o acesso foi cortado (desativado ou vencido) e os
//!   efeitos do corte aplicados; `NULL` com o acesso valendo.
//! * `paused_monitor_ids` — os monitores que o corte pausou, para a volta
//!   religar só eles e não os que o operador já tinha desligado.
//! * `resumed_at` — quando o acesso voltou: sinal de vida anterior a isso é do
//!   túnel de antes do corte.
//!
//! Todas anuláveis: todo peer já instalado segue ativo e sem prazo.

use sea_orm_migration::prelude::*;

use netmonitor_core::schema::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

const TABLE: &str = "vpn_peers";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        // Uma coluna por `ALTER`: o SQLite não aceita várias no mesmo comando.
        for (name, column) in [
            ("expires_at", timestamp_with_time_zone_null("expires_at")),
            (
                "suspended_at",
                timestamp_with_time_zone_null("suspended_at"),
            ),
            ("paused_monitor_ids", json_binary_null("paused_monitor_ids")),
            ("resumed_at", timestamp_with_time_zone_null("resumed_at")),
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
        for name in [
            "resumed_at",
            "paused_monitor_ids",
            "suspended_at",
            "expires_at",
        ] {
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
