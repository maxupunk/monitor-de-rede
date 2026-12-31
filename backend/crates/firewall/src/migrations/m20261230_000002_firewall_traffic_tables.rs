//! Tabelas de telemetria de tráfego do firewall (ADR 036):
//! `firewall_traffic_1m`, `firewall_rule_hits_1m` e `firewall_traffic_hourly`.

use sea_orm_migration::prelude::*;

use netmonitor_core::schema::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        if !m.has_table("firewall_traffic_1m").await? {
            let mut stmt = table("firewall_traffic_1m");
            stmt.col(big_pk_auto("id"))
                .col(big_integer("target_id"))
                .col(timestamp_with_time_zone("bucket_at"))
                .col(string_len("zone_id", 64))
                .col(string_len("direction", 16))
                .col(big_integer("allowed_bytes").default(0))
                .col(big_integer("allowed_packets").default(0))
                .col(big_integer("blocked_packets").default(0))
                .col(big_integer("rejected_packets").default(0))
                .col(integer("new_conns").default(0))
                .col(integer("active_conns_max").default(0))
                .col(big_integer("syn_packets").default(0))
                .col(big_integer("udp_packets").default(0))
                .col(big_integer("icmp_packets").default(0))
                .col(big_integer("invalid_packets").default(0))
                .col(float("conntrack_usage_pct").default(0.0_f32))
                .foreign_key(&mut fk(
                    "firewall_traffic_1m",
                    "target_id",
                    "firewall_targets",
                    ForeignKeyAction::Cascade,
                ));
            m.create_table(append_only(stmt.take())).await?;
            m.create_index(unique(
                "ux_fw_traffic_1m_bucket",
                "firewall_traffic_1m",
                &["target_id", "bucket_at", "zone_id", "direction"],
            ))
            .await?;
            m.create_index(index(
                "ix_fw_traffic_1m_bucket_at",
                "firewall_traffic_1m",
                &["bucket_at"],
            ))
            .await?;
        }

        if !m.has_table("firewall_rule_hits_1m").await? {
            let mut stmt = table("firewall_rule_hits_1m");
            stmt.col(big_pk_auto("id"))
                .col(big_integer("target_id"))
                .col(timestamp_with_time_zone("bucket_at"))
                .col(string_len("rule_id", 64))
                .col(big_integer("packets").default(0))
                .col(big_integer("bytes").default(0))
                .foreign_key(&mut fk(
                    "firewall_rule_hits_1m",
                    "target_id",
                    "firewall_targets",
                    ForeignKeyAction::Cascade,
                ));
            m.create_table(append_only(stmt.take())).await?;
            m.create_index(unique(
                "ux_fw_rule_hits_1m_bucket",
                "firewall_rule_hits_1m",
                &["target_id", "bucket_at", "rule_id"],
            ))
            .await?;
            m.create_index(index(
                "ix_fw_rule_hits_1m_bucket_at",
                "firewall_rule_hits_1m",
                &["bucket_at"],
            ))
            .await?;
        }

        if !m.has_table("firewall_traffic_hourly").await? {
            let mut stmt = table("firewall_traffic_hourly");
            stmt.col(big_pk_auto("id"))
                .col(big_integer("target_id"))
                .col(timestamp_with_time_zone("hour_bucket"))
                .col(string_len("zone_id", 64))
                .col(string_len("direction", 16))
                .col(big_integer("allowed_bytes").default(0))
                .col(big_integer("allowed_packets").default(0))
                .col(big_integer("blocked_packets").default(0))
                .col(big_integer("rejected_packets").default(0))
                .col(big_integer("new_conns").default(0))
                .col(integer("active_conns_max").default(0))
                .col(big_integer("syn_packets").default(0))
                .col(float("conntrack_usage_pct_max").default(0.0_f32))
                .col(integer("sample_minutes").default(0))
                .foreign_key(&mut fk(
                    "firewall_traffic_hourly",
                    "target_id",
                    "firewall_targets",
                    ForeignKeyAction::Cascade,
                ));
            m.create_table(append_only(stmt.take())).await?;
            m.create_index(unique(
                "ux_fw_traffic_hourly_bucket",
                "firewall_traffic_hourly",
                &["target_id", "hour_bucket", "zone_id", "direction"],
            ))
            .await?;
            m.create_index(index(
                "ix_fw_traffic_hourly_bucket",
                "firewall_traffic_hourly",
                &["hour_bucket"],
            ))
            .await?;
        }

        Ok(())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.drop_table(drop("firewall_traffic_hourly")).await?;
        m.drop_table(drop("firewall_rule_hits_1m")).await?;
        m.drop_table(drop("firewall_traffic_1m")).await?;
        Ok(())
    }
}
