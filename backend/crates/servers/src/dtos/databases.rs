//! Entradas das rotas de bancos de dados (`/api/databases`).

use serde::Deserialize;
use ts_rs::TS;

use crate::databases::{
    backups::RestoreRequest,
    follow::ContainerLink,
    service::{ConnectionInput, ContainerLinkUpdate, ProbeInput},
    DatabaseEngine, RestoreMode, SslMode,
};
use netmonitor_core::shared::cancellation::CancelWindow;

/// Desserializa o campo `container` distinguindo ausência (preservar vínculo
/// existente) de `null` explícito (desvincular) e objeto (vincular/atualizar).
#[allow(clippy::option_option)]
fn deserialize_optional_nullable_container<'de, D>(
    deserializer: D,
) -> Result<Option<Option<ContainerLink>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<ContainerLink>::deserialize(deserializer).map(Some)
}

/// Senha vazia é "não mexer": a tela nunca recebe a gravada para reenviar.
fn filled(password: Option<String>) -> Option<String> {
    password.filter(|value| !value.is_empty())
}

/// "Usar este contêiner": qual host e qual contêiner testar.
#[derive(Debug, Clone, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct DatabaseContainerResolveInput {
    /// `agent-<id>`.
    pub host_key: String,
    pub container_id: String,
}

/// Formulário de criação e edição.
#[derive(Debug, Clone, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct DatabaseConnectionInput {
    pub name: String,
    pub engine: DatabaseEngine,
    pub host: String,
    pub port: i32,
    pub username: String,
    #[ts(optional)]
    pub password: Option<String>,
    pub ssl_mode: SslMode,
    /// Vazio é "todos os bancos".
    #[serde(default)]
    pub databases: Vec<String>,
    #[ts(type = "number | null")]
    pub storage_destination_id: Option<i64>,
    /// "Acessar a partir de": agente pelo qual a central chega ao banco;
    /// nulo é direto (ADR 013).
    #[serde(default)]
    #[ts(type = "number | null")]
    pub via_probe_id: Option<i64>,
    #[serde(default)]
    pub backup_enabled: bool,
    pub backup_interval_hours: i32,
    pub backup_retention: i32,
    /// O contêiner que o endereço acompanha:
    /// * ausente (`None`) → preserva o vínculo atual na edição;
    /// * `null` (`Some(None)`) → desvincula e fixa o endereço digitado;
    /// * objeto (`Some(Some(link))`) → vincula/atualiza.
    #[serde(default, deserialize_with = "deserialize_optional_nullable_container")]
    #[ts(optional, type = "ContainerLink | null")]
    pub container: Option<Option<ContainerLink>>,
}

impl From<DatabaseConnectionInput> for ConnectionInput {
    fn from(input: DatabaseConnectionInput) -> Self {
        let container = match input.container {
            None => ContainerLinkUpdate::Preserve,
            Some(None) => ContainerLinkUpdate::Clear,
            Some(Some(link)) => ContainerLinkUpdate::Set(link),
        };
        Self {
            name: input.name,
            engine: input.engine,
            host: input.host,
            port: input.port,
            username: input.username,
            password: filled(input.password),
            ssl_mode: input.ssl_mode,
            databases: input.databases,
            storage_destination_id: input.storage_destination_id,
            via_probe_id: input.via_probe_id,
            backup_enabled: input.backup_enabled,
            backup_interval_hours: input.backup_interval_hours,
            backup_retention: input.backup_retention,
            container,
        }
    }
}

/// "Vincular a um contêiner": qual host e qual contêiner a conexão passa a
/// acompanhar.
#[derive(Debug, Clone, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct DatabaseContainerLinkInput {
    /// `agent-<id>`.
    pub host_key: String,
    pub container_id: String,
}

/// "Testar e listar bancos" do formulário.
#[derive(Debug, Clone, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct DatabaseProbeInput {
    /// Conexão em edição: senha vazia vem dela.
    #[ts(type = "number | null", optional)]
    pub id: Option<i64>,
    pub engine: DatabaseEngine,
    pub host: String,
    pub port: i32,
    pub username: String,
    #[ts(optional)]
    pub password: Option<String>,
    pub ssl_mode: SslMode,
    /// Testar pela ponte deste agente.
    #[serde(default)]
    #[ts(type = "number | null", optional)]
    pub via_probe_id: Option<i64>,
}

impl From<DatabaseProbeInput> for ProbeInput {
    fn from(input: DatabaseProbeInput) -> Self {
        Self {
            id: input.id,
            engine: input.engine,
            host: input.host,
            port: input.port,
            username: input.username,
            password: filled(input.password),
            ssl_mode: input.ssl_mode,
            via_probe_id: input.via_probe_id,
        }
    }
}

/// Restaurar uma cópia.
#[derive(Debug, Clone, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct DatabaseRestoreInput {
    #[ts(type = "number")]
    pub target_connection_id: i64,
    pub database: String,
    pub mode: RestoreMode,
    /// No modo substituir, o nome do banco digitado de novo — a mesma
    /// confirmação que a tela pede, conferida aqui também.
    #[ts(optional)]
    pub confirm_database: Option<String>,
}

/// Cancelar um backup ou uma restauração em andamento.
#[derive(Debug, Clone, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct DatabaseJobCancelInput {
    /// O efeito que a tela mostrou na confirmação. Se ele mudou desde então, o
    /// pedido é recusado e a tela pergunta de novo.
    pub window: CancelWindow,
}

impl DatabaseRestoreInput {
    /// # Errors
    ///
    /// Modo substituir sem a confirmação igual ao nome.
    pub fn into_request(
        self,
        backup_id: i64,
    ) -> netmonitor_core::shared::errors::AppResult<RestoreRequest> {
        if self.mode == RestoreMode::Replace
            && self.confirm_database.as_deref().map(str::trim) != Some(self.database.trim())
        {
            return Err(netmonitor_core::shared::errors::AppError::validation(
                "Para substituir, digite o nome do banco exatamente como ele é",
            ));
        }
        Ok(RestoreRequest {
            backup_id,
            target_connection_id: self.target_connection_id,
            database: self.database,
            mode: self.mode,
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn base_payload() -> serde_json::Map<String, serde_json::Value> {
        json!({
            "name": "ERP",
            "engine": "postgres",
            "host": "172.19.0.2",
            "port": 5432,
            "username": "postgres",
            "sslMode": "prefer",
            "storageDestinationId": null,
            "backupEnabled": false,
            "backupIntervalHours": 24,
            "backupRetention": 7
        })
        .as_object()
        .unwrap()
        .clone()
    }

    #[test]
    fn container_ausente_preserva_nulo_limpa_e_objeto_define() {
        // Campo ausente -> Preserve (não desvincula por acidente).
        let absent: DatabaseConnectionInput =
            serde_json::from_value(serde_json::Value::Object(base_payload())).unwrap();
        assert_eq!(
            ConnectionInput::from(absent).container,
            ContainerLinkUpdate::Preserve
        );

        // Campo null explícito -> Clear.
        let mut with_null = base_payload();
        with_null.insert("container".into(), serde_json::Value::Null);
        let cleared: DatabaseConnectionInput =
            serde_json::from_value(serde_json::Value::Object(with_null)).unwrap();
        assert_eq!(
            ConnectionInput::from(cleared).container,
            ContainerLinkUpdate::Clear
        );

        // Objeto -> Set.
        let mut with_link = base_payload();
        with_link.insert(
            "container".into(),
            json!({ "hostKey": "agent-2", "name": "sgc-v4-prod-postgres" }),
        );
        let linked: DatabaseConnectionInput =
            serde_json::from_value(serde_json::Value::Object(with_link)).unwrap();
        assert!(matches!(
            ConnectionInput::from(linked).container,
            ContainerLinkUpdate::Set(link) if link.name == "sgc-v4-prod-postgres"
        ));
    }
}
