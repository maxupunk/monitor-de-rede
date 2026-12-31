//! Migrations das 10 tabelas do módulo Firewall (PG 18 + SQLite, ADR 036).

pub use netmonitor_core::migrations::{MigrationTrait, MigratorTrait};

mod m20261230_000001_firewall_core_tables;
mod m20261230_000002_firewall_traffic_tables;
mod m20261230_000003_firewall_detection_tables;

/// As migrations deste crate, na ordem de criação (pais antes de filhos).
#[must_use]
pub fn migrations() -> Vec<Box<dyn MigrationTrait>> {
    vec![
        Box::new(m20261230_000001_firewall_core_tables::Migration),
        Box::new(m20261230_000002_firewall_traffic_tables::Migration),
        Box::new(m20261230_000003_firewall_detection_tables::Migration),
    ]
}

#[cfg(test)]
netmonitor_core::area_test_migrator!(TestMigrator, migrations);

#[cfg(test)]
mod tests {
    use super::*;
    use sea_orm::{ConnectionTrait, Database, DatabaseBackend, Statement};

    #[tokio::test]
    async fn migrations_up_e_down_criam_e_removem_as_10_tabelas_com_fks() {
        let db = Database::connect("sqlite::memory:")
            .await
            .expect("sqlite memory");
        db.execute_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            "PRAGMA foreign_keys = ON;",
        ))
        .await
        .expect("foreign_keys");

        TestMigrator::up(&db, None).await.expect("up");
        TestMigrator::down(&db, Some(3)).await.expect("down 3");
        TestMigrator::up(&db, None).await.expect("up again");
    }
}
