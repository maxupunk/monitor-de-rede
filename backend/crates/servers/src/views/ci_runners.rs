//! Serialização dos runners do GitHub para a tela (ADR 029).
//!
//! O [`RunnerPoolView`] é também o payload do SSE `deploys:runner-pool`. Os
//! rótulos completos, o `runs-on` e os trechos de workflow são montados só
//! aqui. A configuração JIT nunca passa por esta camada.

use serde::Serialize;
use ts_rs::TS;

use netmonitor_core::models::{ci_runner_hosts, ci_runner_pools, ci_runners};

use crate::ci_runners::{hosts::HostLimits, pools, RunnerStatus};

/// O `runs-on` que cai no GitHub-hosted quando a variável do repositório
/// não existe (o pool fora do ar não trava a fila).
pub const FALLBACK_SNIPPET: &str = "runs-on: ${{ vars.NETMONITOR_RUNNER_LABELS && \
                                    fromJSON(vars.NETMONITOR_RUNNER_LABELS) || 'ubuntu-latest' }}";

fn timestamp(value: &sea_orm::prelude::DateTimeWithTimeZone) -> String {
    value.to_rfc3339()
}

fn optional_timestamp(value: Option<&sea_orm::prelude::DateTimeWithTimeZone>) -> Option<String> {
    value.map(timestamp)
}

/// Um runner efêmero (vivo ou do histórico).
#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct RunnerView {
    #[ts(type = "number")]
    pub id: i64,
    pub name: String,
    pub status: String,
    pub job_name: Option<String>,
    pub job_result: Option<String>,
    pub started_at: Option<String>,
    pub job_started_at: Option<String>,
    pub finished_at: Option<String>,
    pub error: Option<String>,
}

impl From<&ci_runners::Model> for RunnerView {
    fn from(row: &ci_runners::Model) -> Self {
        Self {
            id: row.id,
            name: row.name.clone(),
            status: row.status.clone(),
            job_name: row.job_name.clone(),
            job_result: row.job_result.clone(),
            started_at: optional_timestamp(row.started_at.as_ref()),
            job_started_at: optional_timestamp(row.job_started_at.as_ref()),
            finished_at: optional_timestamp(row.finished_at.as_ref()),
            error: row.error.clone(),
        }
    }
}

/// Quantos runners vivos em cada estado.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(
    export,
    export_to = "../../frontend/src/bindings/",
    rename = "RunnerCounts"
)]
pub struct RunnerCounts {
    pub starting: u32,
    pub idle: u32,
    pub busy: u32,
}

impl RunnerCounts {
    fn of(runners: &[ci_runners::Model]) -> Self {
        let mut counts = Self::default();
        for runner in runners {
            match RunnerStatus::parse(&runner.status) {
                Ok(RunnerStatus::Starting) => counts.starting += 1,
                Ok(RunnerStatus::Idle) => counts.idle += 1,
                Ok(RunnerStatus::Busy) => counts.busy += 1,
                _ => {}
            }
        }
        counts
    }
}

/// O agente do pool, como a hidratação o encontrou.
#[derive(Debug, Clone, Default)]
pub struct PoolAgent {
    pub name: String,
    pub online: bool,
}

/// Rótulos de arquitetura padrão que não precisam aparecer no `runs-on`
/// mínimo quando o pool não possui rótulos personalizados extras.
const DEFAULT_ARCH_LABELS: [&str; 2] = ["linux-x64", "linux-arm64"];

/// `[self-hosted, netmonitor, linux-x64]`.
#[must_use]
pub fn runs_on(labels: &[String]) -> String {
    format!("[{}]", labels.join(", "))
}

/// Trecho `runs-on` recomendado para colar no workflow: usa o mínimo
/// `runs-on: [self-hosted, netmonitor]` quando o pool só possui os rótulos
/// padrão (`self-hosted`, `netmonitor`, `linux-x64`/`linux-arm64`), incluindo
/// rótulos personalizados extras quando existirem.
#[must_use]
pub fn recommended_runs_on(labels: &[String]) -> String {
    let custom: Vec<&str> = labels
        .iter()
        .map(String::as_str)
        .filter(|label| {
            !pools::BASE_LABELS
                .iter()
                .chain(DEFAULT_ARCH_LABELS.iter())
                .any(|default| default.eq_ignore_ascii_case(label))
        })
        .collect();
    if custom.is_empty() {
        "runs-on: [self-hosted, netmonitor]".to_string()
    } else {
        let mut minimal = vec!["self-hosted", "netmonitor"];
        minimal.extend(custom);
        format!("runs-on: [{}]", minimal.join(", "))
    }
}

/// Um pool com os runners vivos.
#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct RunnerPoolView {
    #[ts(type = "number")]
    pub id: i64,
    pub name: String,
    #[ts(type = "number")]
    pub agent_id: i64,
    pub agent_name: String,
    pub agent_online: bool,
    #[ts(type = "number")]
    pub connection_id: i64,
    pub scope: String,
    pub repository: Option<String>,
    /// Completos: `self-hosted`, `netmonitor` e os do pool.
    pub labels: Vec<String>,
    pub runs_on: String,
    pub workflow_snippet: String,
    pub fallback_snippet: String,
    pub desired_runners: i32,
    pub enabled: bool,
    pub cpus: Option<f64>,
    pub memory: Option<String>,
    pub tool_cache: bool,
    pub public_repository: bool,
    pub public_acknowledged_by: Option<String>,
    pub public_acknowledged_at: Option<String>,
    pub status: String,
    pub last_error: Option<String>,
    pub backoff_until: Option<String>,
    pub counts: RunnerCounts,
    /// Só os vivos (`starting`, `idle`, `busy`); o resto é histórico.
    pub runners: Vec<RunnerView>,
    pub created_at: String,
    pub updated_at: String,
}

impl RunnerPoolView {
    /// `runners` pode trazer o histórico: só os vivos entram na view.
    #[must_use]
    pub fn new(
        pool: &ci_runner_pools::Model,
        runners: &[ci_runners::Model],
        agent: &PoolAgent,
    ) -> Self {
        let live: Vec<ci_runners::Model> = runners
            .iter()
            .filter(|runner| runner.pool_id == pool.id)
            .filter(|runner| RunnerStatus::parse(&runner.status).is_ok_and(RunnerStatus::is_live))
            .cloned()
            .collect();
        let labels = pools::full_labels(&pools::stored_labels(pool));
        let workflow_snippet = recommended_runs_on(&labels);
        let runs_on = runs_on(&labels);
        Self {
            id: pool.id,
            name: pool.name.clone(),
            agent_id: pool.probe_id,
            agent_name: agent.name.clone(),
            agent_online: agent.online,
            connection_id: pool.github_connection_id,
            scope: pool.scope.clone(),
            repository: pool.repository.clone(),
            workflow_snippet,
            fallback_snippet: FALLBACK_SNIPPET.to_string(),
            runs_on,
            labels,
            desired_runners: pool.desired_runners,
            enabled: pool.enabled,
            cpus: pools::stored_cpus(pool),
            memory: pool.memory.clone(),
            tool_cache: pool.tool_cache,
            public_repository: pool.public_repository,
            public_acknowledged_by: pool.public_ack_by.clone(),
            public_acknowledged_at: optional_timestamp(pool.public_ack_at.as_ref()),
            status: pool.status.clone(),
            last_error: pool.last_error.clone(),
            backoff_until: optional_timestamp(pool.backoff_until.as_ref()),
            counts: RunnerCounts::of(&live),
            runners: live.iter().map(RunnerView::from).collect(),
            created_at: timestamp(&pool.created_at),
            updated_at: timestamp(&pool.updated_at),
        }
    }
}

/// Limites e ocupação de runners de um servidor (agente).
///
/// Também é o payload do SSE `deploys:runner-host`.
#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct RunnerHostView {
    #[ts(type = "number")]
    pub agent_id: i64,
    pub agent_name: String,
    pub agent_online: bool,
    pub max_runners: i32,
    pub cpus: Option<f64>,
    pub memory: Option<String>,
    pub live_runners: u32,
    pub desired_runners: u32,
    pub updated_by: Option<String>,
    pub updated_at: Option<String>,
}

impl RunnerHostView {
    #[must_use]
    pub fn new(
        agent_id: i64,
        agent: &PoolAgent,
        limits: &HostLimits,
        row: Option<&ci_runner_hosts::Model>,
        live_runners: u32,
        desired_runners: u32,
    ) -> Self {
        Self {
            agent_id,
            agent_name: agent.name.clone(),
            agent_online: agent.online,
            max_runners: i32::try_from(limits.max_runners).unwrap_or(i32::MAX),
            cpus: limits.limits.cpus,
            memory: limits.limits.memory.clone(),
            live_runners,
            desired_runners,
            updated_by: row.and_then(|item| item.updated_by.clone()),
            updated_at: row.map(|item| timestamp(&item.updated_at)),
        }
    }
}

/// `GET /api/deploys/runners`.
#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct RunnerPoolsView {
    pub pools: Vec<RunnerPoolView>,
    pub hosts: Vec<RunnerHostView>,
}

/// `GET /api/deploys/runners/{id}/history`.
#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct RunnerHistoryView {
    pub items: Vec<RunnerView>,
    #[ts(type = "number")]
    pub total: u64,
}

/// O resultado de uma conferência.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum RunnerCheckStatus {
    Ok,
    Warning,
    Error,
}

/// O que o botão da conferência faz.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum RunnerCheckActionKind {
    /// Copiar `value` (a linha do `AGENT_ALLOW`).
    Copy,
    /// Abrir `value` (a tela de permissões do app).
    OpenUrl,
    /// `POST /api/deploys/runners/github/fork-approval`.
    ForkApproval,
    /// `POST /api/deploys/github/connections/{value}/refresh`.
    RefreshConnection,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct RunnerCheckAction {
    pub kind: RunnerCheckActionKind,
    pub label: String,
    pub value: Option<String>,
}

/// Uma conferência da prontidão.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct RunnerReadinessCheck {
    pub key: String,
    pub status: RunnerCheckStatus,
    pub title: String,
    pub detail: String,
    pub action: Option<RunnerCheckAction>,
}

/// `POST /api/deploys/runners/github/readiness`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct RunnerReadinessView {
    pub can_create: bool,
    pub repository_public: bool,
    pub checks: Vec<RunnerReadinessCheck>,
}

/// Análise somente leitura de um job dentro de `.github/workflows/*.yml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct RunnerWorkflowJobView {
    pub job_id: String,
    pub name: String,
    pub current_runs_on: Option<String>,
    /// `uses_runner` | `ready_to_migrate` | `github_hosted_only`
    pub classification: String,
    pub reason: String,
    pub hint: Option<String>,
}

/// Análise somente leitura de um arquivo `.github/workflows/*.yml`/`.yaml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct RunnerWorkflowFileView {
    pub path: String,
    pub jobs: Vec<RunnerWorkflowJobView>,
}

/// Resumo de uma execução recente do GitHub Actions e onde seus jobs rodaram.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct RunnerRecentRunView {
    #[ts(type = "number")]
    pub id: u64,
    pub workflow_name: String,
    pub event: String,
    pub status: String,
    pub conclusion: Option<String>,
    pub head_sha: String,
    pub created_at: String,
    pub html_url: String,
    pub jobs_total: usize,
    pub jobs_on_self_hosted: usize,
    pub jobs_on_github_hosted: usize,
    pub unmatched_labels: Vec<String>,
}

/// `GET /api/deploys/runners/pools/{id}/diagnostics`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct RunnerPoolDiagnosticsView {
    pub repository: String,
    pub pool_name: String,
    pub pool_labels: Vec<String>,
    pub recommended_runs_on: String,
    /// `ok` | `warning` | `info`
    pub diagnosis_severity: String,
    pub diagnosis_title: String,
    pub diagnosis_detail: String,
    pub workflows_error: Option<String>,
    pub runs_error: Option<String>,
    pub recent_runs: Vec<RunnerRecentRunView>,
    pub workflows: Vec<RunnerWorkflowFileView>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_on_e_a_lista_do_yaml() {
        let labels = vec![
            "self-hosted".to_string(),
            "netmonitor".to_string(),
            "linux-x64".to_string(),
        ];
        assert_eq!(runs_on(&labels), "[self-hosted, netmonitor, linux-x64]");
    }

    #[test]
    fn recommended_runs_on_usa_rotulos_minimos_para_padrao() {
        let default_labels = vec![
            "self-hosted".to_string(),
            "netmonitor".to_string(),
            "linux-x64".to_string(),
        ];
        assert_eq!(
            recommended_runs_on(&default_labels),
            "runs-on: [self-hosted, netmonitor]"
        );

        let custom_labels = vec![
            "self-hosted".to_string(),
            "netmonitor".to_string(),
            "linux-x64".to_string(),
            "rust".to_string(),
        ];
        assert_eq!(
            recommended_runs_on(&custom_labels),
            "runs-on: [self-hosted, netmonitor, rust]"
        );
    }

    #[test]
    fn trecho_de_fallback_cai_no_github_hosted() {
        assert_eq!(
            FALLBACK_SNIPPET,
            "runs-on: ${{ vars.NETMONITOR_RUNNER_LABELS && fromJSON(vars.NETMONITOR_RUNNER_LABELS) \
             || 'ubuntu-latest' }}"
        );
    }
}
