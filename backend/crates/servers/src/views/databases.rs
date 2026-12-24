//! Serialização das conexões de banco e do histórico de backups.
//!
//! A senha não sai nunca: só `passwordSet`.

use chrono::Utc;
use serde::Serialize;
use ts_rs::TS;

use netmonitor_core::models::{database_backups, database_connections};

use crate::databases::{
    follow::{address_advice, AddressAdvice, ContainerLink},
    import::Imported,
    schedule,
    service::databases_of,
    DatabaseEngine, Probe, SslMode,
};

#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct DatabaseConnectionResponse {
    #[ts(type = "number")]
    pub id: i64,
    pub name: String,
    pub engine: DatabaseEngine,
    pub host: String,
    pub port: i32,
    pub username: String,
    pub password_set: bool,
    pub ssl_mode: SslMode,
    /// Vazio é "todos os bancos".
    pub databases: Vec<String>,
    #[ts(type = "number | null")]
    pub storage_destination_id: Option<i64>,
    pub storage_destination_name: Option<String>,
    /// Agente pelo qual a central chega ao banco; nulo é direto.
    #[ts(type = "number | null")]
    pub via_probe_id: Option<i64>,
    pub via_probe_name: Option<String>,
    pub backup_enabled: bool,
    pub backup_interval_hours: i32,
    pub backup_retention: i32,
    pub last_backup_at: Option<String>,
    /// `success` | `failed` | `cancelled` (só o automático).
    pub last_backup_status: Option<String>,
    pub last_backup_error: Option<String>,
    /// Último instante em que a conectividade do endereço foi verificada.
    pub address_verified_at: Option<String>,
    /// Orientação calculada no servidor para falhas de rede:
    /// `none` | `link_container` | `follow_container` | `verified`.
    pub address_advice: AddressAdvice,
    pub next_backup_at: Option<String>,
    /// O contêiner que o endereço acompanha; nulo é endereço fixo.
    pub container: Option<ContainerLink>,
    /// Nome do host Docker do contêiner (o agente).
    pub container_host_name: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

impl DatabaseConnectionResponse {
    /// `storage_name`, `agent_name` e `container_host_name`: os nomes do
    /// armazenamento, do agente da rota e do host do contêiner, quando há.
    #[must_use]
    pub fn new(
        row: &database_connections::Model,
        storage_name: Option<String>,
        agent_name: Option<String>,
        container_host_name: Option<String>,
    ) -> Self {
        Self {
            id: row.id,
            name: row.name.clone(),
            engine: DatabaseEngine::parse(&row.engine).unwrap_or(DatabaseEngine::Postgres),
            host: row.host.clone(),
            port: row.port,
            username: row.username.clone(),
            password_set: !row.password_encrypted.is_empty(),
            ssl_mode: SslMode::parse(&row.ssl_mode).unwrap_or(SslMode::Prefer),
            databases: databases_of(row),
            storage_destination_id: row.storage_destination_id,
            storage_destination_name: storage_name,
            via_probe_id: row.via_probe_id,
            via_probe_name: agent_name,
            backup_enabled: row.backup_enabled,
            backup_interval_hours: row.backup_interval_hours,
            backup_retention: row.backup_retention,
            last_backup_at: row.last_backup_at.map(|at| at.to_rfc3339()),
            last_backup_status: row.last_backup_status.clone(),
            last_backup_error: row.last_backup_error.clone(),
            address_verified_at: row.address_verified_at.map(|at| at.to_rfc3339()),
            address_advice: address_advice(row),
            next_backup_at: schedule::policy(row)
                .next_run(Utc::now())
                .map(|at| at.to_rfc3339()),
            container: ContainerLink::of(row),
            container_host_name,
            created_at: row.created_at.to_rfc3339(),
            updated_at: row.updated_at.to_rfc3339(),
        }
    }
}

#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct DatabaseProbeResponse {
    #[ts(type = "number")]
    pub latency_ms: i64,
    pub version: String,
    pub databases: Vec<String>,
}

impl From<Probe> for DatabaseProbeResponse {
    fn from(probe: Probe) -> Self {
        Self {
            latency_ms: probe.latency_ms,
            version: probe.version,
            databases: probe.databases,
        }
    }
}

/// Uma linha do histórico.
#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct DatabaseBackupResponse {
    #[ts(type = "number")]
    pub id: i64,
    #[ts(type = "number")]
    pub connection_id: i64,
    pub database_name: String,
    #[ts(type = "number | null")]
    pub storage_destination_id: Option<i64>,
    pub object_key: Option<String>,
    #[ts(type = "number | null")]
    pub size_bytes: Option<i64>,
    pub checksum: Option<String>,
    pub tables: i32,
    #[ts(type = "number")]
    pub rows: i64,
    #[ts(type = "number")]
    pub duration_ms: i64,
    /// `running` | `success` | `failed` | `cancelled`.
    pub status: String,
    pub error: Option<String>,
    pub warnings: Vec<String>,
    /// `manual` | `scheduled` | `pre_deploy` | `pre_restore` | `imported`.
    pub trigger: String,
    pub started_at: String,
    pub finished_at: Option<String>,
}

/// Resultado de "Importar cópia": a linha nova do histórico e o que o
/// cabeçalho do arquivo diz sobre a origem dele.
#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct DatabaseBackupImportResponse {
    pub backup: DatabaseBackupResponse,
    /// SGBD do arquivo (`PostgreSQL`, `MySQL`, `MariaDB`).
    pub engine_label: String,
    pub server_version: Option<String>,
    /// Quando o dump foi gerado na origem.
    pub generated_at: Option<String>,
}

impl From<Imported> for DatabaseBackupImportResponse {
    fn from(imported: Imported) -> Self {
        Self {
            backup: imported.row.into(),
            engine_label: imported.header.engine.label().to_string(),
            server_version: imported.header.server_version,
            generated_at: imported.header.generated_at.map(|at| at.to_rfc3339()),
        }
    }
}

impl From<database_backups::Model> for DatabaseBackupResponse {
    fn from(row: database_backups::Model) -> Self {
        Self {
            id: row.id,
            connection_id: row.connection_id,
            database_name: row.database_name,
            storage_destination_id: row.storage_destination_id,
            object_key: row.object_key,
            size_bytes: row.size_bytes,
            checksum: row.checksum,
            tables: row.tables,
            rows: row.rows,
            duration_ms: row.duration_ms,
            status: row.status,
            error: row.error,
            warnings: serde_json::from_value(row.warnings).unwrap_or_default(),
            trigger: row.trigger,
            started_at: row.started_at.to_rfc3339(),
            finished_at: row.finished_at.map(|at| at.to_rfc3339()),
        }
    }
}

#[cfg(test)]
mod tests {
    use chrono::{Duration, Utc};
    use serde_json::json;

    use super::*;

    fn sample_row() -> database_connections::Model {
        let now = Utc::now().into();
        database_connections::Model {
            id: 42,
            name: "ERP".into(),
            engine: "postgres".into(),
            host: "172.18.0.7".into(),
            port: 5432,
            username: "postgres".into(),
            password_encrypted: "secret".into(),
            ssl_mode: "prefer".into(),
            databases: json!(["erp"]),
            storage_destination_id: Some(1),
            via_probe_id: None,
            backup_enabled: true,
            backup_interval_hours: 24,
            backup_retention: 7,
            last_backup_at: None,
            last_backup_status: None,
            last_backup_error: None,
            created_at: now,
            updated_at: now,
            container_host_key: Some("agent-1".into()),
            container_name: Some("erp-db-1".into()),
            container_project: Some("erp".into()),
            container_service: Some("db".into()),
            address_verified_at: None,
        }
    }

    #[test]
    fn serializa_address_verified_at_e_address_advice_no_contrato_json() {
        let failed_at = Utc::now() - Duration::minutes(5);
        let verified_at = failed_at + Duration::minutes(1);

        let mut row = sample_row();
        let ok_json = serde_json::to_value(DatabaseConnectionResponse::new(&row, None, None, None))
            .expect("json");
        assert_eq!(ok_json["addressVerifiedAt"], json!(null));
        assert_eq!(ok_json["addressAdvice"], json!("none"));

        row.last_backup_at = Some(failed_at.into());
        row.last_backup_status = Some("failed".into());
        row.last_backup_error = Some("Servidor inalcançável — connection refused".into());
        let follow_json =
            serde_json::to_value(DatabaseConnectionResponse::new(&row, None, None, None))
                .expect("json");
        assert_eq!(follow_json["addressVerifiedAt"], json!(null));
        assert_eq!(follow_json["addressAdvice"], json!("follow_container"));

        row.address_verified_at = Some(verified_at.into());
        let verified_json =
            serde_json::to_value(DatabaseConnectionResponse::new(&row, None, None, None))
                .expect("json");
        assert_eq!(
            verified_json["addressVerifiedAt"],
            json!(verified_at.to_rfc3339())
        );
        assert_eq!(verified_json["addressAdvice"], json!("verified"));

        row.container_host_key = None;
        row.container_name = None;
        let link_json =
            serde_json::to_value(DatabaseConnectionResponse::new(&row, None, None, None))
                .expect("json");
        assert_eq!(link_json["addressAdvice"], json!("link_container"));
    }
}
