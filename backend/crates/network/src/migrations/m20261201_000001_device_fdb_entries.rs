//! Tabela de observações MAC/FDB (`device_fdb_entries`, ADR 027).
//!
//! Armazena o último retrato da tabela FDB/bridge coletado de cada equipamento
//! (SNMP BRIDGE-MIB/Q-BRIDGE-MIB, OpenWrt SSH, MikroTik RouterOS SSH),
//! permitindo cruzar observações colhidas em momentos diferentes para separar
//! portas de borda das portas de tronco/uplink.

use sea_orm_migration::prelude::*;

use netmonitor_core::schema::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        if !m.has_table("device_fdb_entries").await? {
            let mut stmt = table("device_fdb_entries");
            stmt.col(big_pk_auto("id"))
                .col(big_integer("device_id"))
                .col(big_integer_null("interface_id"))
                .col(string_len("mac_address", 17))
                .col(string_null("interface_name"))
                .col(integer_null("if_index"))
                .col(integer_null("bridge_port"))
                .col(integer_null("vlan_id"))
                .col(string_len("source_kind", 32))
                .col(timestamp_with_time_zone("observed_at"))
                .foreign_key(&mut fk(
                    "device_fdb_entries",
                    "device_id",
                    "devices",
                    ForeignKeyAction::Cascade,
                ))
                .foreign_key(&mut fk(
                    "device_fdb_entries",
                    "interface_id",
                    "device_interfaces",
                    ForeignKeyAction::SetNull,
                ));

            m.create_table(with_timestamps(stmt.take())).await?;

            m.create_index(index(
                "device_fdb_entries_device_id_source_index",
                "device_fdb_entries",
                &["device_id", "source_kind"],
            ))
            .await?;
            m.create_index(index(
                "device_fdb_entries_mac_address_index",
                "device_fdb_entries",
                &["mac_address"],
            ))
            .await?;
            m.create_index(index(
                "device_fdb_entries_observed_at_index",
                "device_fdb_entries",
                &["observed_at"],
            ))
            .await?;
        }
        Ok(())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.drop_table(drop("device_fdb_entries")).await
    }
}
