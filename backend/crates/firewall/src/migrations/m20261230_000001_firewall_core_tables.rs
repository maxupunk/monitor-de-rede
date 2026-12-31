//! Tabelas centrais de firewall (ADR 036): `firewall_targets`,
//! `firewall_revisions` e `firewall_quick_blocks`.
//!
//! Sem FK circular: `desired_revision_id`, `applied_revision_id` e
//! `pending_revision_id` em `firewall_targets` são `BIGINT` anuláveis sem FK
//! de banco; a FK `ON DELETE CASCADE` existe apenas em
//! `firewall_revisions.target_id`.

use sea_orm_migration::prelude::*;

use netmonitor_core::schema::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        if !m.has_table("firewall_targets").await? {
            let mut stmt = table("firewall_targets");
            stmt.col(big_pk_auto("id"))
                .col(string_len("name", 120))
                .col(string_len("target_kind", 32))
                .col(string_len("driver_kind", 32))
                .col(big_integer_null("probe_id"))
                .col(big_integer_null("device_id"))
                .col(big_integer_null("site_id"))
                .col(boolean("enabled").default(true))
                .col(string_len("coexistence_mode", 32).default("coexist_isolated_table"))
                .col(json_binary("management_guard_json"))
                .col(big_integer_null("desired_revision_id"))
                .col(big_integer_null("applied_revision_id"))
                .col(big_integer_null("pending_revision_id"))
                .col(string_len_null("observed_state_hash", 64))
                .col(string_len("drift_status", 32).default("unmanaged"))
                .col(timestamp_with_time_zone_null("last_inspected_at"))
                .col(string_len_null("pending_tx_id", 64))
                .col(timestamp_with_time_zone_null("pending_confirm_deadline"))
                .col(json_binary_null("capabilities_json"))
                .col(json_binary_null("unmanaged_warning_json"))
                .foreign_key(&mut fk(
                    "firewall_targets",
                    "probe_id",
                    "probes",
                    ForeignKeyAction::Cascade,
                ))
                .foreign_key(&mut fk(
                    "firewall_targets",
                    "device_id",
                    "devices",
                    ForeignKeyAction::Cascade,
                ))
                .foreign_key(&mut fk(
                    "firewall_targets",
                    "site_id",
                    "sites",
                    ForeignKeyAction::SetNull,
                ));
            m.create_table(with_timestamps(stmt.take())).await?;
            m.create_index(unique(
                "ux_firewall_targets_probe_id",
                "firewall_targets",
                &["probe_id"],
            ))
            .await?;
            m.create_index(unique(
                "ux_firewall_targets_device_id",
                "firewall_targets",
                &["device_id"],
            ))
            .await?;
            m.create_index(index(
                "ix_firewall_targets_site_id",
                "firewall_targets",
                &["site_id"],
            ))
            .await?;
        }

        if !m.has_table("firewall_revisions").await? {
            let mut stmt = table("firewall_revisions");
            stmt.col(big_pk_auto("id"))
                .col(big_integer("target_id"))
                .col(integer("version"))
                .col(string_len("status", 32).default("draft"))
                .col(json_binary("canonical_json"))
                .col(string_len("canonical_hash", 64))
                .col(json_binary_null("rendered_artifacts_json"))
                .col(json_binary_null("diff_summary_json"))
                .col(text_null("change_note"))
                .col(big_integer_null("created_by"))
                .col(big_integer_null("applied_by"))
                .col(timestamp_with_time_zone_null("applied_at"))
                .col(timestamp_with_time_zone_null("confirmed_at"))
                .col(timestamp_with_time_zone_null("rolled_back_at"))
                .foreign_key(&mut fk(
                    "firewall_revisions",
                    "target_id",
                    "firewall_targets",
                    ForeignKeyAction::Cascade,
                ))
                .foreign_key(&mut fk(
                    "firewall_revisions",
                    "created_by",
                    "users",
                    ForeignKeyAction::SetNull,
                ))
                .foreign_key(&mut fk(
                    "firewall_revisions",
                    "applied_by",
                    "users",
                    ForeignKeyAction::SetNull,
                ));
            m.create_table(append_only(stmt.take())).await?;
            m.create_index(unique(
                "ux_firewall_revisions_target_version",
                "firewall_revisions",
                &["target_id", "version"],
            ))
            .await?;
            m.create_index(index(
                "ix_firewall_revisions_target_status",
                "firewall_revisions",
                &["target_id", "status"],
            ))
            .await?;
        }

        if !m.has_table("firewall_quick_blocks").await? {
            let mut stmt = table("firewall_quick_blocks");
            stmt.col(big_pk_auto("id"))
                .col(big_integer("target_id"))
                .col(string_len("cidr", 64))
                .col(string_len("family", 16))
                .col(string_len("direction", 16).default("ingress"))
                .col(text_null("reason"))
                .col(big_integer_null("source_alert_id"))
                .col(timestamp_with_time_zone_null("expires_at"))
                .col(string_len("status", 24).default("applying"))
                .col(big_integer_null("created_by"))
                .col(timestamp_with_time_zone_null("revoked_at"))
                .col(big_integer_null("revoked_by"))
                .foreign_key(&mut fk(
                    "firewall_quick_blocks",
                    "target_id",
                    "firewall_targets",
                    ForeignKeyAction::Cascade,
                ))
                .foreign_key(&mut fk(
                    "firewall_quick_blocks",
                    "source_alert_id",
                    "alert_events",
                    ForeignKeyAction::SetNull,
                ))
                .foreign_key(&mut fk(
                    "firewall_quick_blocks",
                    "created_by",
                    "users",
                    ForeignKeyAction::SetNull,
                ))
                .foreign_key(&mut fk(
                    "firewall_quick_blocks",
                    "revoked_by",
                    "users",
                    ForeignKeyAction::SetNull,
                ));
            m.create_table(append_only(stmt.take())).await?;
            m.create_index(index(
                "ix_firewall_quick_blocks_target_status",
                "firewall_quick_blocks",
                &["target_id", "status"],
            ))
            .await?;
            m.create_index(index(
                "ix_firewall_quick_blocks_expires_at",
                "firewall_quick_blocks",
                &["expires_at"],
            ))
            .await?;
        }

        Ok(())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.drop_table(drop("firewall_quick_blocks")).await?;
        m.drop_table(drop("firewall_revisions")).await?;
        m.drop_table(drop("firewall_targets")).await?;
        Ok(())
    }
}
