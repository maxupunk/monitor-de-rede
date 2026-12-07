//! Por que a central recusou o agente (ADR 031).
//!
//! O handshake é estrito: um agente que fala outro protocolo é recusado a
//! cada tentativa, e até aqui isso só ia para o log — na tela ele aparecia
//! apenas "offline", com a VPN de pé e nenhuma pista do motivo.
//!
//! * `refused_protocol` — a versão de protocolo que o agente apresentou na
//!   última recusa; `NULL` quando a última conexão foi aceita.
//! * `refused_at` — quando foi essa recusa.
//!
//! As duas anuláveis: um agente instalado antes desta migration segue sem
//! recusa registrada até a próxima tentativa.

use sea_orm_migration::prelude::*;

use crate::schema::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

const TABLE: &str = "probes";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        // Uma coluna por `ALTER`: o SQLite não aceita várias no mesmo comando.
        if !m.has_column(TABLE, "refused_protocol").await? {
            m.alter_table(
                Table::alter()
                    .table(Alias::new(TABLE))
                    .add_column(integer_null("refused_protocol"))
                    .to_owned(),
            )
            .await?;
        }
        if !m.has_column(TABLE, "refused_at").await? {
            m.alter_table(
                Table::alter()
                    .table(Alias::new(TABLE))
                    .add_column(timestamp_with_time_zone_null("refused_at"))
                    .to_owned(),
            )
            .await?;
        }
        Ok(())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        for column in ["refused_at", "refused_protocol"] {
            if m.has_column(TABLE, column).await? {
                m.alter_table(
                    Table::alter()
                        .table(Alias::new(TABLE))
                        .drop_column(Alias::new(column))
                        .to_owned(),
                )
                .await?;
            }
        }
        Ok(())
    }
}
