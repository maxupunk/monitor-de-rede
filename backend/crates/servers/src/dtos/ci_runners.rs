//! Entradas das rotas dos runners do GitHub (`/api/deploys/runners`,
//! ADR 029).

use serde::Deserialize;
use ts_rs::TS;

fn default_scope() -> String {
    "repository".to_string()
}

const fn default_desired() -> i32 {
    1
}

/// Um pool novo — também o que a conferência (`readiness`) recebe, com o
/// que já foi preenchido no assistente.
#[derive(Debug, Clone, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct RunnerPoolInput {
    #[serde(default)]
    pub name: String,
    /// O agente (servidor) onde os runners sobem.
    #[ts(type = "number")]
    pub agent_id: i64,
    /// A conexão com o GitHub (o app que gera a configuração JIT).
    #[ts(type = "number")]
    pub connection_id: i64,
    /// `repository` (v1).
    #[serde(default = "default_scope")]
    pub scope: String,
    /// `dono/repo`.
    #[serde(default)]
    #[ts(optional)]
    pub repository: Option<String>,
    /// Rótulos extras; `self-hosted` e `netmonitor` entram sozinhos.
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default = "default_desired")]
    pub desired_runners: i32,
    #[serde(default)]
    #[ts(optional)]
    pub cpus: Option<f64>,
    /// No formato do Docker (`4g`, `512m`).
    #[serde(default)]
    #[ts(optional)]
    pub memory: Option<String>,
    #[serde(default)]
    pub tool_cache: bool,
    /// O termo de repositório público aceito por quem cria.
    #[serde(default)]
    pub acknowledge_public: bool,
    /// Runtime do pool (`"docker"` | `"native"`). Se omitido, inferido do SO
    /// do agente (`"windows"` → `"native"`, senão `"docker"`).
    #[serde(default)]
    #[ts(optional)]
    pub runtime: Option<String>,
    /// Modo de escala (`"fixed"` | `"on_demand"`). Se omitido, `"on_demand"`
    /// quando `"native"` e `"fixed"` quando `"docker"`.
    #[serde(default)]
    #[ts(optional)]
    pub scaling_mode: Option<String>,
}

/// A edição de um pool: só o que vier muda.
#[derive(Debug, Clone, Default, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct RunnerPoolPatch {
    #[serde(default)]
    #[ts(optional)]
    pub name: Option<String>,
    #[serde(default)]
    #[ts(optional)]
    pub labels: Option<Vec<String>>,
    #[serde(default)]
    #[ts(optional)]
    pub desired_runners: Option<i32>,
    #[serde(default)]
    #[ts(optional)]
    pub enabled: Option<bool>,
    #[serde(default)]
    #[ts(optional)]
    pub cpus: Option<f64>,
    #[serde(default)]
    #[ts(optional)]
    pub memory: Option<String>,
    /// Modo de escala (`"fixed"` | `"on_demand"`).
    #[serde(default)]
    #[ts(optional)]
    pub scaling_mode: Option<String>,
}

/// Passar a exigir aprovação de todo PR de fork no repositório.
#[derive(Debug, Clone, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct RunnerForkApprovalInput {
    #[ts(type = "number")]
    pub connection_id: i64,
    pub repository: String,
}

/// A página do histórico de runners de um pool.
#[derive(Debug, Clone, Default, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct RunnerHistoryQuery {
    #[ts(type = "number | null")]
    pub page: Option<u64>,
    #[ts(type = "number | null")]
    pub per_page: Option<u64>,
}

/// Limites de runners de um servidor (`PUT /api/deploys/runners/github/hosts/{agent_id}`).
#[derive(Debug, Clone, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct RunnerHostInput {
    pub max_runners: i32,
    #[serde(default)]
    #[ts(optional)]
    pub cpus: Option<f64>,
    /// No formato do Docker (`4g`, `512m`). Vazio ou ausente remove o teto.
    #[serde(default)]
    #[ts(optional)]
    pub memory: Option<String>,
}
