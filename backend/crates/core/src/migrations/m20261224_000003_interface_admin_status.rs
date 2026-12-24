//! O estado administrativo da porta no equipamento (`ifAdminStatus`).
//!
//! `admin_status` já existe, mas guarda outra coisa: a escolha do operador de
//! acompanhar ou não a porta aqui, que o poll respeita. A coluna nova guarda o
//! que o equipamento informou na última leitura — é ela que separa a porta
//! desligada de propósito da que perdeu o link.
//!
//! Anulável e sem preencher as linhas antigas: `NULL` é "desconhecido" (porta
//! criada à mão, agente que não informa, ou ainda não relida) e se comporta
//! como antes.

use sea_orm_migration::prelude::*;

use crate::schema::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

const TABLE: &str = "device_interfaces";
const COLUMN: &str = "device_admin_status";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        if !m.has_column(TABLE, COLUMN).await? {
            m.alter_table(
                Table::alter()
                    .table(Alias::new(TABLE))
                    .add_column(string_null(COLUMN))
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
