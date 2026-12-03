//! Informações sobre o banco de dados em uso e manutenção de histórico.
//!
//! Expõe o tipo do dialeto (SQLite/PostgreSQL), o tamanho ocupado no
//! disco, os limites temporais do histórico armazenado e a rotina de
//! limpeza para recuperação de espaço em disco.

use sea_orm::{
    prelude::DateTimeWithTimeZone, ConnectionTrait, DatabaseBackend, DatabaseConnection,
    EntityTrait, QueryOrder, QuerySelect, Statement, TransactionSession, TransactionTrait,
};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::services::shared::transaction::begin_write;
use crate::{
    models::{
        _entities::{
            alert_events, alert_rules, device_interfaces, device_links, devices, discovery_results,
            discovery_runs, dns_servers, event_outbox, link_test_legs, link_test_schedules,
            link_tests, maintenance_windows, metrics, monitor_results, monitor_results_hourly,
            monitors, networks, notification_outbox, probe_tasks, probes, scheduled_task_runs,
            scheduled_tasks, sites, vpn_peers, vpn_servers,
        },
        logs::device_logs,
    },
    services::{
        alerts::catalog::service as alert_catalog,
        devices::system_device::{self, SystemDeviceService},
        monitoring::managed::ensure_system_health_monitor,
        network_tools::dns::registry::DnsServerRegistry,
        probes::vpn_registrar as vpn_probe_registrar,
        shared::errors::{AppError, AppResult},
    },
};
use netmonitor_core::memory::IdKeyedMemories;
use netmonitor_core::vpn_probe::probe_is_external;

/// Tipo do banco de dados detectado.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum DbType {
    Sqlite,
    Postgres,
}

/// Dados retornados por `GET /api/settings/database-size`.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct DatabaseInfo {
    pub db_type: DbType,
    pub size_bytes: i64,
    pub earliest_record: Option<String>,
    pub latest_record: Option<String>,
}

/// Estatísticas retornadas por `POST /api/settings/clear-history`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct ClearHistoryStats {
    pub metrics_deleted: u64,
    pub results_deleted: u64,
    pub logs_deleted: u64,
    pub alerts_deleted: u64,
    pub total_deleted: u64,
}

/// Estatísticas retornadas por `POST /api/settings/clear-all-items`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct ClearAllItemsStats {
    pub devices_deleted: u64,
    pub monitors_deleted: u64,
    pub networks_deleted: u64,
    pub total_deleted: u64,
}

/// Coleta o tipo, o tamanho e os limites temporais do banco de dados.
///
/// # Errors
///
/// Retorna erro se a consulta ao banco falhar ou devolver um valor inesperado.
pub async fn database_info<C: ConnectionTrait>(
    db: &C,
    database_url: &str,
    logs_db: Option<&DatabaseConnection>,
) -> AppResult<DatabaseInfo> {
    let db_type = infer_db_type(db, database_url);

    let mut size_bytes = match db_type {
        DbType::Sqlite => sqlite_size_bytes(db).await?,
        DbType::Postgres => postgres_size_bytes(db).await?,
    };

    if let Some(logs) = logs_db {
        let logs_size = match db_type {
            DbType::Sqlite => sqlite_size_bytes(logs).await.ok(),
            DbType::Postgres if crate::services::syslog::db::is_separate(database_url) => {
                postgres_size_bytes(logs).await.ok()
            }
            DbType::Postgres => None,
        };
        if let Some(logs_size) = logs_size {
            size_bytes = size_bytes.saturating_add(logs_size);
        }
    }

    let (earliest_record, latest_record) = query_history_bounds(db, logs_db).await;

    Ok(DatabaseInfo {
        db_type,
        size_bytes,
        earliest_record,
        latest_record,
    })
}

/// Verifica se uma tabela opcional de área existe no banco antes de apagá-la
/// dentro de uma transação (evita abortar a transação no PostgreSQL ou falhar
/// em bancos mínimos de teste que rodam apenas as migrations do núcleo).
async fn table_exists<C: ConnectionTrait>(db: &C, table_name: &str) -> AppResult<bool> {
    let backend = db.get_database_backend();
    let sql = match backend {
        DatabaseBackend::Sqlite => "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?",
        DatabaseBackend::Postgres => {
            "SELECT 1 FROM information_schema.tables WHERE table_schema = current_schema() AND table_name = $1"
        }
        _ => return Ok(true),
    };
    let row = db
        .query_one_raw(Statement::from_sql_and_values(
            backend,
            sql,
            [table_name.into()],
        ))
        .await?;
    Ok(row.is_some())
}

/// Apaga todo o histórico técnico (métricas, resultados de monitoramento,
/// execuções de discovery, alertas resolvidos/antigos, outbox e logs de dispositivos),
/// mantendo intactos dispositivos, interfaces, links, monitores, regras de alerta e configurações.
///
/// Em SQLite, executa `incremental_vacuum`, `VACUUM` e `wal_checkpoint(TRUNCATE)`
/// para devolver fisicamente o espaço em disco ao sistema de arquivos.
pub async fn clear_history<C: ConnectionTrait + TransactionTrait>(
    db: &C,
    logs_db: Option<&DatabaseConnection>,
) -> AppResult<ClearHistoryStats> {
    let txn = begin_write(db).await?;
    let metrics_deleted = metrics::Entity::delete_many()
        .exec(&txn)
        .await?
        .rows_affected;

    let results_deleted = monitor_results::Entity::delete_many()
        .exec(&txn)
        .await?
        .rows_affected;

    let hourly_deleted = monitor_results_hourly::Entity::delete_many()
        .exec(&txn)
        .await?
        .rows_affected;

    if table_exists(&txn, "discovery_results").await? {
        discovery_results::Entity::delete_many().exec(&txn).await?;
    }
    if table_exists(&txn, "discovery_runs").await? {
        discovery_runs::Entity::delete_many().exec(&txn).await?;
    }

    let alerts_deleted = alert_events::Entity::delete_many()
        .exec(&txn)
        .await?
        .rows_affected;

    event_outbox::Entity::delete_many().exec(&txn).await?;
    notification_outbox::Entity::delete_many()
        .exec(&txn)
        .await?;
    txn.commit().await?;

    let logs_deleted = if let Some(logs) = logs_db {
        device_logs::Entity::delete_many()
            .exec(logs)
            .await?
            .rows_affected
    } else {
        0
    };

    devolver_disco_sqlite(db).await;
    if let Some(logs) = logs_db {
        devolver_disco_sqlite(logs).await;
    }

    let total_deleted =
        metrics_deleted + results_deleted + hourly_deleted + alerts_deleted + logs_deleted;

    Ok(ClearHistoryStats {
        metrics_deleted,
        results_deleted: results_deleted + hourly_deleted,
        logs_deleted,
        alerts_deleted,
        total_deleted,
    })
}

/// Apaga todos os cadastros (dispositivos, monitores, redes, sites, VPN, alertas) e histórico,
/// preservando contas de usuários, configurações do sistema, inscrições push e auditoria.
///
/// Re-semeia o dispositivo do sistema local, coleta de saúde, regras básicas de alerta e DNS padrão.
pub async fn clear_all_items(
    db: &DatabaseConnection,
    logs_db: Option<&DatabaseConnection>,
    memories: &IdKeyedMemories,
) -> AppResult<ClearAllItemsStats> {
    let txn = begin_write(db).await?;

    let mut total_deleted = 0u64;

    // 1. Histórico e telemetria dependente (filhos antes de pais). Os testes
    // de enlace citam equipamentos e enlaces que somem logo abaixo.
    total_deleted += link_test_legs::Entity::delete_many()
        .exec(&txn)
        .await?
        .rows_affected;
    total_deleted += link_tests::Entity::delete_many()
        .exec(&txn)
        .await?
        .rows_affected;
    total_deleted += link_test_schedules::Entity::delete_many()
        .exec(&txn)
        .await?
        .rows_affected;
    // Tarefas agendadas citam equipamentos, monitores e alertas que somem.
    total_deleted += scheduled_task_runs::Entity::delete_many()
        .exec(&txn)
        .await?
        .rows_affected;
    total_deleted += scheduled_tasks::Entity::delete_many()
        .exec(&txn)
        .await?
        .rows_affected;
    total_deleted += probe_tasks::Entity::delete_many()
        .exec(&txn)
        .await?
        .rows_affected;
    total_deleted += event_outbox::Entity::delete_many()
        .exec(&txn)
        .await?
        .rows_affected;
    total_deleted += notification_outbox::Entity::delete_many()
        .exec(&txn)
        .await?
        .rows_affected;
    total_deleted += alert_events::Entity::delete_many()
        .exec(&txn)
        .await?
        .rows_affected;
    total_deleted += discovery_results::Entity::delete_many()
        .exec(&txn)
        .await?
        .rows_affected;
    total_deleted += discovery_runs::Entity::delete_many()
        .exec(&txn)
        .await?
        .rows_affected;
    total_deleted += metrics::Entity::delete_many()
        .exec(&txn)
        .await?
        .rows_affected;
    total_deleted += monitor_results_hourly::Entity::delete_many()
        .exec(&txn)
        .await?
        .rows_affected;
    total_deleted += monitor_results::Entity::delete_many()
        .exec(&txn)
        .await?
        .rows_affected;

    // 2. Cadastros dependentes em ordem inversa de criação
    total_deleted += maintenance_windows::Entity::delete_many()
        .exec(&txn)
        .await?
        .rows_affected;
    total_deleted += device_links::Entity::delete_many()
        .exec(&txn)
        .await?
        .rows_affected;
    total_deleted += device_interfaces::Entity::delete_many()
        .exec(&txn)
        .await?
        .rows_affected;
    let monitors_deleted = monitors::Entity::delete_many()
        .exec(&txn)
        .await?
        .rows_affected;
    total_deleted += monitors_deleted;
    let devices_deleted = devices::Entity::delete_many()
        .exec(&txn)
        .await?
        .rows_affected;
    total_deleted += devices_deleted;
    total_deleted += alert_rules::Entity::delete_many()
        .exec(&txn)
        .await?
        .rows_affected;
    total_deleted += vpn_peers::Entity::delete_many()
        .exec(&txn)
        .await?
        .rows_affected;
    total_deleted += vpn_servers::Entity::delete_many()
        .exec(&txn)
        .await?
        .rows_affected;
    let networks_deleted = networks::Entity::delete_many()
        .exec(&txn)
        .await?
        .rows_affected;
    total_deleted += networks_deleted;
    total_deleted += probes::Entity::delete_many()
        .exec(&txn)
        .await?
        .rows_affected;
    total_deleted += sites::Entity::delete_many().exec(&txn).await?.rows_affected;
    total_deleted += dns_servers::Entity::delete_many()
        .exec(&txn)
        .await?
        .rows_affected;

    realign_sequences_after_clear(&txn).await?;
    txn.commit().await?;

    let logs_deleted = if let Some(logs) = logs_db {
        device_logs::Entity::delete_many()
            .exec(logs)
            .await?
            .rows_affected
    } else {
        0
    };
    total_deleted += logs_deleted;
    // Os ids recomeçam: o que a central lembra por id não pode valer para o
    // monitor, a regra ou o dispositivo 1 que vier depois — aqui e nos outros
    // processos (ADR 028).
    memories.invalidate();

    devolver_disco_sqlite(db).await;
    if let Some(logs) = logs_db {
        devolver_disco_sqlite(logs).await;
    }

    // Re-semeia as entidades essenciais do sistema
    system_device::resolver::invalidate();
    match SystemDeviceService::new(db).ensure().await {
        Ok(device) => {
            if let Err(error) = ensure_system_health_monitor(db, device.id).await {
                tracing::warn!(%error, "não foi possível reprovisionar monitor de saúde após limpeza de todos os itens");
            }
        }
        Err(error) => {
            tracing::warn!(%error, "não foi possível reprovisionar dispositivo do sistema após limpeza de todos os itens");
        }
    }

    if let Err(error) = alert_catalog::ensure_defaults(db).await {
        tracing::warn!(%error, "não foi possível reprovisionar regras básicas de alerta após limpeza de todos os itens");
    }

    if let Err(error) = DnsServerRegistry::ensure_defaults(db).await {
        tracing::warn!(%error, "não foi possível reprovisionar resolvedores DNS após limpeza de todos os itens");
    }

    if probe_is_external() {
        if let Err(error) = vpn_probe_registrar::register(db, None).await {
            tracing::warn!(%error, "não foi possível registrar probe de VPN após limpeza de todos os itens");
        }
    }

    Ok(ClearAllItemsStats {
        devices_deleted,
        monitors_deleted,
        networks_deleted,
        total_deleted,
    })
}

async fn realign_sequences_after_clear(txn: &sea_orm::DatabaseTransaction) -> AppResult<()> {
    if txn.get_database_backend() != DatabaseBackend::Postgres {
        return Ok(());
    }
    const RESET_TABLES: [&str; 26] = [
        "link_test_legs",
        "link_tests",
        "link_test_schedules",
        "scheduled_task_runs",
        "scheduled_tasks",
        "probe_tasks",
        "event_outbox",
        "notification_outbox",
        "alert_events",
        "discovery_results",
        "discovery_runs",
        "metrics",
        "monitor_results_hourly",
        "monitor_results",
        "maintenance_windows",
        "sites",
        "probes",
        "networks",
        "devices",
        "device_interfaces",
        "device_links",
        "monitors",
        "alert_rules",
        "vpn_servers",
        "vpn_peers",
        "dns_servers",
    ];
    for table in RESET_TABLES {
        let sql = format!(
            "SELECT setval(pg_get_serial_sequence('{table}', 'id'), \
             COALESCE((SELECT MAX(id) FROM \"{table}\"), 0) + 1, false)"
        );
        txn.execute_raw(Statement::from_string(DatabaseBackend::Postgres, sql))
            .await?;
    }
    Ok(())
}

async fn devolver_disco_sqlite<C: ConnectionTrait>(db: &C) {
    if db.get_database_backend() != DatabaseBackend::Sqlite {
        return;
    }
    for pragma in [
        "PRAGMA incremental_vacuum;",
        "VACUUM;",
        "PRAGMA wal_checkpoint(TRUNCATE);",
    ] {
        if let Err(error) = db.execute_unprepared(pragma).await {
            tracing::debug!(%error, pragma, "aviso de compactação do SQLite");
        }
    }
}

async fn query_history_bounds<C: ConnectionTrait>(
    db: &C,
    logs_db: Option<&DatabaseConnection>,
) -> (Option<String>, Option<String>) {
    let min_metrics: Option<DateTimeWithTimeZone> = metrics::Entity::find()
        .select_only()
        .column(metrics::Column::RecordedAt)
        .order_by_asc(metrics::Column::RecordedAt)
        .limit(1)
        .into_tuple()
        .one(db)
        .await
        .ok()
        .flatten();

    let max_metrics: Option<DateTimeWithTimeZone> = metrics::Entity::find()
        .select_only()
        .column(metrics::Column::RecordedAt)
        .order_by_desc(metrics::Column::RecordedAt)
        .limit(1)
        .into_tuple()
        .one(db)
        .await
        .ok()
        .flatten();

    let min_results: Option<DateTimeWithTimeZone> = monitor_results::Entity::find()
        .select_only()
        .column(monitor_results::Column::CreatedAt)
        .order_by_asc(monitor_results::Column::CreatedAt)
        .limit(1)
        .into_tuple()
        .one(db)
        .await
        .ok()
        .flatten();

    let max_results: Option<DateTimeWithTimeZone> = monitor_results::Entity::find()
        .select_only()
        .column(monitor_results::Column::CreatedAt)
        .order_by_desc(monitor_results::Column::CreatedAt)
        .limit(1)
        .into_tuple()
        .one(db)
        .await
        .ok()
        .flatten();

    let min_alerts: Option<DateTimeWithTimeZone> = alert_events::Entity::find()
        .select_only()
        .column(alert_events::Column::StartedAt)
        .order_by_asc(alert_events::Column::StartedAt)
        .limit(1)
        .into_tuple()
        .one(db)
        .await
        .ok()
        .flatten();

    let max_alerts: Option<DateTimeWithTimeZone> = alert_events::Entity::find()
        .select_only()
        .column(alert_events::Column::StartedAt)
        .order_by_desc(alert_events::Column::StartedAt)
        .limit(1)
        .into_tuple()
        .one(db)
        .await
        .ok()
        .flatten();

    let (min_logs, max_logs) = if let Some(logs) = logs_db {
        let min_l: Option<DateTimeWithTimeZone> = device_logs::Entity::find()
            .select_only()
            .column(device_logs::Column::ReceivedAt)
            .order_by_asc(device_logs::Column::ReceivedAt)
            .limit(1)
            .into_tuple()
            .one(logs)
            .await
            .ok()
            .flatten();

        let max_l: Option<DateTimeWithTimeZone> = device_logs::Entity::find()
            .select_only()
            .column(device_logs::Column::ReceivedAt)
            .order_by_desc(device_logs::Column::ReceivedAt)
            .limit(1)
            .into_tuple()
            .one(logs)
            .await
            .ok()
            .flatten();

        (min_l, max_l)
    } else {
        (None, None)
    };

    let earliest = [min_metrics, min_results, min_alerts, min_logs]
        .into_iter()
        .flatten()
        .min();

    let latest = [max_metrics, max_results, max_alerts, max_logs]
        .into_iter()
        .flatten()
        .max();

    (
        earliest.map(|dt| dt.to_rfc3339()),
        latest.map(|dt| dt.to_rfc3339()),
    )
}

fn infer_db_type<C: ConnectionTrait>(db: &C, database_url: &str) -> DbType {
    match db.get_database_backend() {
        DatabaseBackend::Sqlite => DbType::Sqlite,
        DatabaseBackend::Postgres => DbType::Postgres,
        // Fallback conservador para quando `sea-orm` não consegue distinguir.
        _ => {
            let url = database_url.to_lowercase();
            if url.starts_with("postgres://") || url.starts_with("postgresql://") {
                DbType::Postgres
            } else {
                DbType::Sqlite
            }
        }
    }
}

async fn sqlite_size_bytes<C: ConnectionTrait>(db: &C) -> AppResult<i64> {
    let page_count = query_single_i64(
        db,
        DatabaseBackend::Sqlite,
        "PRAGMA page_count;",
        "page_count",
    )
    .await?;
    let page_size = query_single_i64(
        db,
        DatabaseBackend::Sqlite,
        "PRAGMA page_size;",
        "page_size",
    )
    .await?;

    page_count
        .checked_mul(page_size)
        .ok_or_else(|| AppError::Internal(anyhow::anyhow!("tamanho do SQLite excede i64")))
}

async fn postgres_size_bytes<C: ConnectionTrait>(db: &C) -> AppResult<i64> {
    query_single_i64(
        db,
        DatabaseBackend::Postgres,
        "SELECT pg_database_size(current_database()) AS size;",
        "size",
    )
    .await
}

async fn query_single_i64<C: ConnectionTrait>(
    db: &C,
    backend: DatabaseBackend,
    sql: &str,
    column: &str,
) -> AppResult<i64> {
    let statement = Statement::from_string(backend, sql.to_owned());
    let row = db
        .query_one_raw(statement)
        .await
        .map_err(|e| AppError::Internal(anyhow::Error::new(e)))?
        .ok_or_else(|| {
            AppError::Internal(anyhow::anyhow!("consulta de tamanho não retornou linha"))
        })?;

    row.try_get("", column)
        .map_err(|e| AppError::Internal(anyhow::Error::new(e)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use netmonitor_core::migrations::{CoreMigrator as Migrator, MigratorTrait};
    use sea_orm::{ActiveModelTrait, ActiveValue::Set, DatabaseConnection};

    async fn sqlite_memory() -> DatabaseConnection {
        let db = sea_orm::Database::connect(
            sea_orm::ConnectOptions::new("sqlite::memory:".to_owned())
                .max_connections(1)
                .min_connections(1)
                .to_owned(),
        )
        .await
        .expect("banco");
        Migrator::up(&db, None).await.expect("migrations");
        db
    }

    #[tokio::test]
    async fn sqlite_retorna_tamanho_positivo() {
        let db = sqlite_memory().await;
        let info = database_info(&db, "sqlite::memory:", None)
            .await
            .expect("tamanho");
        assert_eq!(info.db_type, DbType::Sqlite);
        assert!(info.size_bytes > 0);
        assert_eq!(info.earliest_record, None);
        assert_eq!(info.latest_record, None);
    }

    #[tokio::test]
    async fn sqlite_detecta_datas_e_limpa_historico() {
        let db = sqlite_memory().await;
        let now = Utc::now();

        use crate::models::_entities::devices;

        let device = devices::ActiveModel {
            id: Set(1),
            name: Set("Device 1".into()),
            r#type: Set("router".into()),
            is_monitored: Set(true),
            snmp_enabled: Set(false),
            snmp_poll_interval_seconds: Set(60),
            created_at: Set(now.into()),
            updated_at: Set(now.into()),
            ..Default::default()
        };
        device.insert(&db).await.expect("insert device");

        let metric = metrics::ActiveModel {
            id: Set(1),
            device_id: Set(1),
            interface_id: Set(None),
            monitor_id: Set(None),
            name: Set("cpu.utilization".into()),
            value: Set(42.0),
            unit: Set("%".into()),
            recorded_at: Set(now.into()),
            created_at: Set(now.into()),
        };
        metric.insert(&db).await.expect("insert metric");

        let info_before = database_info(&db, "sqlite::memory:", None)
            .await
            .expect("database_info");
        assert!(info_before.earliest_record.is_some());
        assert!(info_before.latest_record.is_some());

        let stats = clear_history(&db, None).await.expect("clear_history");
        assert_eq!(stats.metrics_deleted, 1);
        assert_eq!(stats.total_deleted, 1);

        let info_after = database_info(&db, "sqlite::memory:", None)
            .await
            .expect("database_info");
        assert_eq!(info_after.earliest_record, None);
        assert_eq!(info_after.latest_record, None);
    }
}
