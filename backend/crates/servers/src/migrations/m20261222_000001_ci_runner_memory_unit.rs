//! Devolve a unidade ao limite de memória dos runners gravado sem ela.
//!
//! A validação aceitava um número puro (`16`), que o Docker lê como **bytes**:
//! o servidor passava a recusar todo pool com memória definida. Nenhum
//! container sobe com menos de 6 MiB, então um valor assim só pode ser a
//! unidade esquecida: até 1024 vira gigabytes; acima disso, megabytes.

use sea_orm::ConnectionTrait;
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

const TARGETS: [(&str, &str); 2] = [
    ("ci_runner_hosts", "runner_memory"),
    ("ci_runner_pools", "memory"),
];
const DOCKER_MIN_BYTES: u64 = 6 * 1024 * 1024;

/// O valor com a unidade, ou `None` quando já estava utilizável.
fn with_unit(raw: &str) -> Option<String> {
    let amount: u64 = raw.trim().parse().ok()?;
    match amount {
        1..=1024 => Some(format!("{amount}g")),
        1025..DOCKER_MIN_BYTES => Some(format!("{amount}m")),
        _ => None,
    }
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let db = m.get_connection();
        for (table, column) in TARGETS {
            let select = Query::select()
                .distinct()
                .column(Alias::new(column))
                .from(Alias::new(table))
                .and_where(Expr::col(Alias::new(column)).is_not_null())
                .to_owned();
            for row in db.query_all(&select).await? {
                let current: String = row.try_get("", column)?;
                let Some(fixed) = with_unit(&current) else {
                    continue;
                };
                let update = Query::update()
                    .table(Alias::new(table))
                    .value(Alias::new(column), fixed)
                    .and_where(Expr::col(Alias::new(column)).eq(current))
                    .to_owned();
                db.execute(&update).await?;
            }
        }
        Ok(())
    }

    /// O valor sem unidade não servia para nada: não há o que desfazer.
    async fn down(&self, _m: &SchemaManager) -> Result<(), DbErr> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use sea_orm::{ConnectionTrait, Database, Statement};
    use sea_orm_migration::prelude::*;

    use crate::migrations::{MigratorTrait, TestMigrator};

    #[test]
    fn so_o_valor_sem_unidade_muda() {
        for (raw, fixed) in [
            ("16", Some("16g")),
            ("1024", Some("1024g")),
            ("2048", Some("2048m")),
            ("4g", None),
            ("512m", None),
            ("0", None),
            ("8589934592", None),
        ] {
            assert_eq!(super::with_unit(raw).as_deref(), fixed, "{raw}");
        }
    }

    #[tokio::test]
    async fn corrige_o_limite_ja_gravado_e_pode_repetir() {
        let db = Database::connect("sqlite::memory:").await.expect("sqlite");
        TestMigrator::up(&db, None).await.expect("up");
        db.execute_unprepared("PRAGMA foreign_keys = OFF")
            .await
            .expect("fk");
        db.execute_unprepared(
            "INSERT INTO ci_runner_hosts (probe_id, max_runners, runner_memory, created_at, updated_at) \
             VALUES (1, 5, '16', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP), \
                    (2, 5, '8g', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP), \
                    (3, 5, NULL, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
        )
        .await
        .expect("seed");
        let manager = SchemaManager::new(&db);
        for _ in 0..2 {
            super::Migration.up(&manager).await.expect("up");
            let rows = db
                .query_all_raw(Statement::from_string(
                    db.get_database_backend(),
                    "SELECT runner_memory FROM ci_runner_hosts ORDER BY probe_id",
                ))
                .await
                .expect("linhas");
            let values: Vec<Option<String>> = rows
                .iter()
                .map(|row| row.try_get("", "runner_memory").expect("valor"))
                .collect();
            assert_eq!(values, [Some("16g".into()), Some("8g".into()), None]);
        }
    }
}
