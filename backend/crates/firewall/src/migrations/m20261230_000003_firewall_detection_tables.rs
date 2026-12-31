//! Tabelas de detecção de ameaças e reputação do firewall (ADR 036):
//! `firewall_known_services`, `firewall_threat_suppressions`,
//! `firewall_reputation_feeds` e `firewall_reputation_entries`.

use sea_orm_migration::prelude::*;

use netmonitor_core::schema::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        if !m.has_table("firewall_known_services").await? {
            let mut stmt = table("firewall_known_services");
            stmt.col(big_pk_auto("id"))
                .col(big_integer("target_id"))
                .col(string_len("proto", 16))
                .col(integer("port"))
                .col(string_len("status", 24).default("approved"))
                .col(string_len("source", 24).default("manual"))
                .col(text_null("notes"))
                .col(big_integer_null("approved_by_user_id"))
                .col(timestamp_with_time_zone("first_seen_at"))
                .foreign_key(&mut fk(
                    "firewall_known_services",
                    "target_id",
                    "firewall_targets",
                    ForeignKeyAction::Cascade,
                ))
                .foreign_key(&mut fk(
                    "firewall_known_services",
                    "approved_by_user_id",
                    "users",
                    ForeignKeyAction::SetNull,
                ));
            m.create_table(with_timestamps(stmt.take())).await?;
            m.create_index(unique(
                "idx_fw_known_services_target_proto_port",
                "firewall_known_services",
                &["target_id", "proto", "port"],
            ))
            .await?;
        }

        if !m.has_table("firewall_threat_suppressions").await? {
            let mut stmt = table("firewall_threat_suppressions");
            stmt.col(big_pk_auto("id"))
                .col(big_integer_null("target_id"))
                .col(string_len_null("threat_kind", 48))
                .col(string_len("match_type", 32))
                .col(string_len("match_value", 255))
                .col(text("reason"))
                .col(timestamp_with_time_zone_null("expires_at"))
                .col(big_integer_null("created_by_user_id"))
                .foreign_key(&mut fk(
                    "firewall_threat_suppressions",
                    "target_id",
                    "firewall_targets",
                    ForeignKeyAction::Cascade,
                ))
                .foreign_key(&mut fk(
                    "firewall_threat_suppressions",
                    "created_by_user_id",
                    "users",
                    ForeignKeyAction::SetNull,
                ));
            m.create_table(append_only(stmt.take())).await?;
            m.create_index(index(
                "idx_fw_suppressions_target_kind",
                "firewall_threat_suppressions",
                &["target_id", "threat_kind"],
            ))
            .await?;
        }

        if !m.has_table("firewall_reputation_feeds").await? {
            let mut stmt = table("firewall_reputation_feeds");
            stmt.col(big_pk_auto("id"))
                .col(string_len("slug", 64))
                .col(string_len("name", 120))
                .col(string_len("url", 512))
                .col(string_len("kind", 32))
                .col(boolean("enabled").default(true))
                .col(boolean("is_builtin").default(false))
                .col(string_len_null("etag", 255))
                .col(string_len_null("last_modified", 128))
                .col(integer("entry_count").default(0))
                .col(timestamp_with_time_zone_null("last_synced_at"))
                .col(text_null("last_error"));
            m.create_table(with_timestamps(stmt.take())).await?;
            m.create_index(unique(
                "idx_fw_rep_feeds_slug",
                "firewall_reputation_feeds",
                &["slug"],
            ))
            .await?;
        }

        if !m.has_table("firewall_reputation_entries").await? {
            let mut stmt = table("firewall_reputation_entries");
            stmt.col(big_pk_auto("id"))
                .col(big_integer("feed_id"))
                .col(string_len("cidr", 64))
                .col(integer("ip_version"))
                .col(string_len_null("label", 120))
                .col(timestamp_with_time_zone("updated_at"))
                .foreign_key(&mut fk(
                    "firewall_reputation_entries",
                    "feed_id",
                    "firewall_reputation_feeds",
                    ForeignKeyAction::Cascade,
                ));
            m.create_table(stmt.take()).await?;
            m.create_index(index(
                "idx_fw_rep_entries_feed_ver",
                "firewall_reputation_entries",
                &["feed_id", "ip_version"],
            ))
            .await?;
        }

        Ok(())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.drop_table(drop("firewall_reputation_entries")).await?;
        m.drop_table(drop("firewall_reputation_feeds")).await?;
        m.drop_table(drop("firewall_threat_suppressions")).await?;
        m.drop_table(drop("firewall_known_services")).await?;
        Ok(())
    }
}
