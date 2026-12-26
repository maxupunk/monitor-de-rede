//! Diagnóstico 100% somente leitura dos runners do GitHub Actions (ADR 029).
//!
//! Usa exclusivamente [`Scope::Read`](crate::deploys::github::app::Scope::Read)
//! (`contents: read`, `metadata: read`, `actions: read`) — sem nenhuma permissão
//! de escrita, sem variáveis de repositório e sem PR automático:
//!
//! * [`analyze_workflow`] — analisa `.github/workflows/*.yml`/`.yaml` e
//!   classifica cada job em `uses_runner`, `ready_to_migrate` ou
//!   `github_hosted_only`;
//! * [`inspect_recent_runs`] — inspeciona as execuções mais recentes do Actions
//!   e seus jobs para mostrar onde realmente rodaram e quais rótulos não
//!   casaram com o pool;
//! * [`summarize_diagnosis`] — consolida o diagnóstico em português claro
//!   (`ok` | `warning` | `info`), explicando por que o runner está ocioso ou
//!   confirmando que já está em uso.

use std::collections::HashSet;

use sea_orm::ConnectionTrait;
use serde::Deserialize;
use serde_yaml_ng::Value as YamlValue;

use agent_protocol::docker::ci_runners::RunnerRuntime;
use netmonitor_core::{
    models::ci_runner_pools,
    shared::errors::{AppError, AppResult},
};

use super::pools;
use crate::{
    deploys::{
        access, connections,
        github::{encode, Client, GitHubError},
    },
    views::ci_runners::{
        recommended_runs_on, RunnerPoolDiagnosticsView, RunnerRecentRunView,
        RunnerWorkflowFileView, RunnerWorkflowJobView,
    },
};

const MAX_RECENT_RUNS_FETCH: usize = 5;
const MAX_INSPECTED_RUNS: usize = 2;
const MAX_RUN_JOBS_PER_PAGE: usize = 30;

#[derive(Debug, Deserialize)]
struct RepoInfo {
    default_branch: String,
}

#[derive(Debug, Deserialize)]
struct ContentEntry {
    name: String,
    path: String,
    #[serde(rename = "type")]
    kind: String,
}

#[derive(Debug, Deserialize)]
struct WorkflowRunsResponse {
    #[serde(default)]
    workflow_runs: Vec<GitHubWorkflowRun>,
}

#[derive(Debug, Deserialize)]
struct GitHubWorkflowRun {
    id: u64,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    event: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    conclusion: Option<String>,
    #[serde(default)]
    head_sha: String,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    html_url: String,
}

#[derive(Debug, Deserialize)]
struct WorkflowJobsResponse {
    #[serde(default)]
    jobs: Vec<GitHubRunJob>,
}

/// Um job retornado por `GET /repos/{owner}/{repo}/actions/runs/{run_id}/jobs`.
#[derive(Debug, Clone, Deserialize)]
pub struct GitHubRunJob {
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default)]
    pub runner_name: Option<String>,
}

/// Resumo puro dos jobs de uma execução do Actions em relação a um pool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunJobsSummary {
    pub jobs_total: usize,
    pub jobs_on_self_hosted: usize,
    pub jobs_on_github_hosted: usize,
    pub unmatched_labels: Vec<String>,
    /// Rótulos pedidos por jobs `self-hosted` que não existem no pool.
    pub self_hosted_unmatched_labels: Vec<String>,
}

/// Diagnóstico consolidado (`ok` | `warning` | `info`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagnosisSummary {
    pub severity: String,
    pub title: String,
    pub detail: String,
}

// ── Análise pura de workflows ────────────────────────────────────────────────

fn format_runs_on(value: &YamlValue) -> Option<String> {
    match value {
        YamlValue::String(text) => Some(text.trim().to_string()),
        YamlValue::Sequence(items) => {
            let parts: Vec<String> = items
                .iter()
                .filter_map(|item| match item {
                    YamlValue::String(s) => Some(s.trim().to_string()),
                    YamlValue::Number(n) => Some(n.to_string()),
                    YamlValue::Bool(b) => Some(b.to_string()),
                    _ => None,
                })
                .collect();
            (!parts.is_empty()).then(|| format!("[{}]", parts.join(", ")))
        }
        YamlValue::Mapping(map) => {
            let group = map.get("group").and_then(YamlValue::as_str);
            let labels = map.get("labels").and_then(format_runs_on);
            match (group, labels) {
                (Some(g), Some(l)) => Some(format!("group={g}, labels={l}")),
                (Some(g), None) => Some(format!("group={g}")),
                (None, Some(l)) => Some(l),
                (None, None) => Some("{...}".to_string()),
            }
        }
        _ => None,
    }
}

fn static_runs_on_labels(value: &YamlValue) -> Option<Vec<String>> {
    match value {
        YamlValue::String(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() || trimmed.contains("${{") {
                None
            } else {
                Some(vec![trimmed.to_string()])
            }
        }
        YamlValue::Sequence(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                let s = item.as_str()?.trim();
                if s.is_empty() || s.contains("${{") {
                    return None;
                }
                out.push(s.to_string());
            }
            (!out.is_empty()).then_some(out)
        }
        YamlValue::Mapping(map) => map.get("labels").and_then(static_runs_on_labels),
        _ => None,
    }
}

fn command_line_uses_docker(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    [
        "docker build",
        "docker buildx",
        "docker run",
        "docker compose",
        "docker-compose",
        "docker push",
        "docker pull",
        "docker load",
        "docker save",
        "docker exec",
        "docker login",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn job_uses_docker_in_steps(job: &serde_yaml_ng::Mapping) -> bool {
    let Some(steps) = job.get("steps").and_then(YamlValue::as_sequence) else {
        return false;
    };
    for step in steps {
        let Some(map) = step.as_mapping() else {
            continue;
        };
        if let Some(uses) = map.get("uses").and_then(YamlValue::as_str) {
            let lower = uses.to_ascii_lowercase();
            if lower.contains("docker/build-push-action")
                || lower.contains("docker/setup-buildx-action")
                || lower.contains("docker/setup-qemu-action")
            {
                return true;
            }
        }
        if let Some(run) = map.get("run").and_then(YamlValue::as_str) {
            if run.lines().any(command_line_uses_docker) {
                return true;
            }
        }
    }
    false
}

fn detect_job_hint(job: &serde_yaml_ng::Mapping) -> Option<String> {
    let steps = job.get("steps").and_then(YamlValue::as_sequence)?;
    let mut uses_flutter = false;
    let mut uses_android = false;
    let mut uses_rust = false;
    let mut uses_gh = false;

    for step in steps {
        let Some(map) = step.as_mapping() else {
            continue;
        };
        if let Some(uses) = map.get("uses").and_then(YamlValue::as_str) {
            let lower = uses.to_ascii_lowercase();
            if lower.contains("flutter-action") || lower.contains("setup-flutter") {
                uses_flutter = true;
            }
            if lower.contains("setup-android") || lower.contains("android") {
                uses_android = true;
            }
            if lower.contains("rust-toolchain") || lower.contains("cargo") {
                uses_rust = true;
            }
        }
        if let Some(run) = map.get("run").and_then(YamlValue::as_str) {
            let lower = run.to_ascii_lowercase();
            if lower.contains("flutter ") {
                uses_flutter = true;
            }
            if lower.contains("gradlew")
                || lower.contains("android_home")
                || lower.contains("build apk")
                || lower.contains("build appbundle")
            {
                uses_android = true;
            }
            if lower.contains("cargo ") || lower.contains("rustup") {
                uses_rust = true;
            }
            if run.lines().any(|line| {
                let t = line.trim();
                !t.starts_with('#')
                    && (t.starts_with("gh ")
                        || t.contains(" gh ")
                        || t.contains("| gh ")
                        || t.contains("&& gh "))
            }) {
                uses_gh = true;
            }
        }
    }

    let mut hints = Vec::new();
    if uses_flutter || uses_android {
        hints.push(
            "Usa Flutter/Android: na imagem enxuta do runner, garanta xz-utils, setup-android \
             condicional (runner.environment == 'self-hosted') e heap Gradle compatível com a \
             memória do pool.",
        );
    }
    if uses_rust {
        hints.push(
            "Usa Rust: garanta build-essential/pkg-config se compilar dependências nativas na \
             imagem enxuta.",
        );
    }
    if uses_gh {
        hints.push(
            "Usa gh CLI: confirme que gh está disponível quando runner.environment == 'self-hosted'.",
        );
    }
    (!hints.is_empty()).then(|| hints.join(" "))
}

fn detect_windows_job_hint(job: &serde_yaml_ng::Mapping) -> Option<String> {
    let steps = job.get("steps").and_then(YamlValue::as_sequence)?;
    let mut uses_flutter = false;
    let mut uses_msix = false;
    let mut uses_msvc_cmake = false;
    let mut uses_rust = false;
    let mut uses_dotnet = false;
    let mut uses_gh = false;

    for step in steps {
        let Some(map) = step.as_mapping() else {
            continue;
        };
        if let Some(uses) = map.get("uses").and_then(YamlValue::as_str) {
            let lower = uses.to_ascii_lowercase();
            if lower.contains("flutter-action") || lower.contains("setup-flutter") {
                uses_flutter = true;
            }
            if lower.contains("setup-msbuild") || lower.contains("ilammy/msvc-dev-cmd") {
                uses_msvc_cmake = true;
            }
            if lower.contains("rust-toolchain") || lower.contains("cargo") {
                uses_rust = true;
            }
            if lower.contains("setup-dotnet") {
                uses_dotnet = true;
            }
        }
        if let Some(run) = map.get("run").and_then(YamlValue::as_str) {
            let lower = run.to_ascii_lowercase();
            if lower.contains("flutter ") {
                uses_flutter = true;
            }
            if lower.contains("msix") {
                uses_msix = true;
            }
            if lower.contains("cmake")
                || lower.contains("msbuild")
                || lower.contains("vsdevcmd")
                || lower.contains("vcvars")
            {
                uses_msvc_cmake = true;
            }
            if lower.contains("cargo ") || lower.contains("rustup") {
                uses_rust = true;
            }
            if lower.contains("dotnet ") {
                uses_dotnet = true;
            }
            if run.lines().any(|line| {
                let t = line.trim();
                !t.starts_with('#')
                    && (t.starts_with("gh ")
                        || t.contains(" gh ")
                        || t.contains("| gh ")
                        || t.contains("&& gh "))
            }) {
                uses_gh = true;
            }
        }
    }

    let mut hints = Vec::new();
    if uses_flutter || uses_msix {
        hints.push(
            "Usa Flutter Windows/MSIX: garanta Visual Studio Build Tools (Desenvolvimento para \
             desktop com C++), CMake e cache de ferramentas (PUB_CACHE) habilitado no pool para \
             acelerar builds.",
        );
    } else if uses_msvc_cmake {
        hints.push(
            "Usa Visual Studio/CMake: confirme VS Build Tools e CMake detectados na prontidão do \
             servidor Windows.",
        );
    }
    if uses_rust {
        hints.push(
            "Usa Rust no Windows: confirme Visual Studio Build Tools (MSVC) e rustup instalados \
             no servidor.",
        );
    }
    if uses_dotnet {
        hints.push(
            "Usa .NET: confirme que o .NET SDK requerido está instalado no servidor Windows.",
        );
    }
    if uses_gh {
        hints.push("Usa gh CLI: confirme que gh.exe está no PATH do serviço Windows.");
    }
    (!hints.is_empty()).then(|| hints.join(" "))
}

fn label_matches_pool(
    label: &str,
    pool_labels: &[String],
    is_self_hosted: bool,
    runtime: RunnerRuntime,
) -> bool {
    if pool_labels
        .iter()
        .any(|pool_label| pool_label.eq_ignore_ascii_case(label))
    {
        return true;
    }
    if is_self_hosted {
        match runtime {
            RunnerRuntime::Docker => {
                if label.eq_ignore_ascii_case("linux") {
                    return true;
                }
                if label.eq_ignore_ascii_case("x64")
                    && pool_labels
                        .iter()
                        .any(|item| item.eq_ignore_ascii_case("linux-x64"))
                {
                    return true;
                }
                if label.eq_ignore_ascii_case("arm64")
                    && pool_labels
                        .iter()
                        .any(|item| item.eq_ignore_ascii_case("linux-arm64"))
                {
                    return true;
                }
            }
            RunnerRuntime::Native => {
                if label.eq_ignore_ascii_case("windows") || label.eq_ignore_ascii_case("x64") {
                    return true;
                }
            }
        }
    }
    false
}

fn classify_job(
    job_id: &str,
    job: &serde_yaml_ng::Mapping,
    pool_labels: &[String],
    recommended: &str,
    runtime: RunnerRuntime,
) -> RunnerWorkflowJobView {
    let name = job
        .get("name")
        .and_then(YamlValue::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(job_id)
        .to_string();
    let runs_on_value = job.get("runs-on");
    let current_runs_on = runs_on_value.and_then(format_runs_on);

    let Some(runs_on) = current_runs_on.as_deref() else {
        let reason = if job.contains_key("uses") {
            "Job chama workflow reutilizável (uses) sem runs-on próprio."
        } else {
            "Job não define runs-on."
        };
        return RunnerWorkflowJobView {
            job_id: job_id.to_string(),
            name,
            current_runs_on,
            classification: "github_hosted_only".to_string(),
            reason: reason.to_string(),
            hint: None,
        };
    };

    let lower = runs_on.to_ascii_lowercase();
    if lower.contains("self-hosted")
        || lower.contains("netmonitor_runner_labels")
        || lower.contains("netmonitor")
    {
        let missing: Vec<String> = runs_on_value
            .and_then(static_runs_on_labels)
            .map(|labels| {
                labels
                    .into_iter()
                    .filter(|label| !label_matches_pool(label, pool_labels, true, runtime))
                    .collect()
            })
            .unwrap_or_default();

        let (reason, hint) = if !missing.is_empty() {
            (
                format!(
                    "Pede runner self-hosted, mas inclui rótulo(s) fora deste pool: {}.",
                    missing.join(", ")
                ),
                Some(format!(
                    "Ajuste para `{recommended}` ou adicione os rótulos faltantes ao pool."
                )),
            )
        } else if lower.contains("netmonitor_runner_labels") {
            (
                "Usa expressão condicional com NETMONITOR_RUNNER_LABELS.".to_string(),
                None,
            )
        } else {
            (
                "Já pede runner self-hosted compatível com este pool.".to_string(),
                None,
            )
        };

        return RunnerWorkflowJobView {
            job_id: job_id.to_string(),
            name,
            current_runs_on,
            classification: "uses_runner".to_string(),
            reason,
            hint,
        };
    }

    if lower.contains("${{") {
        return RunnerWorkflowJobView {
            job_id: job_id.to_string(),
            name,
            current_runs_on,
            classification: "github_hosted_only".to_string(),
            reason:
                "Usa expressão dinâmica em runs-on (${{ ... }}): conferência manual recomendada."
                    .to_string(),
            hint: None,
        };
    }

    if runtime == RunnerRuntime::Native {
        if lower.contains("ubuntu") || lower.contains("linux") {
            return RunnerWorkflowJobView {
                job_id: job_id.to_string(),
                name,
                current_runs_on,
                classification: "github_hosted_only".to_string(),
                reason: "Job Linux — este pool é Windows.".to_string(),
                hint: None,
            };
        }
        if lower.contains("macos") {
            return RunnerWorkflowJobView {
                job_id: job_id.to_string(),
                name,
                current_runs_on,
                classification: "github_hosted_only".to_string(),
                reason: "Job macOS — este pool é Windows.".to_string(),
                hint: None,
            };
        }
        if job.contains_key("services") {
            return RunnerWorkflowJobView {
                job_id: job_id.to_string(),
                name,
                current_runs_on,
                classification: "github_hosted_only".to_string(),
                reason: "Usa services: (containers Docker auxiliares) — indisponível no runner \
                         nativo Windows."
                    .to_string(),
                hint: None,
            };
        }
        if job.contains_key("container") {
            return RunnerWorkflowJobView {
                job_id: job_id.to_string(),
                name,
                current_runs_on,
                classification: "github_hosted_only".to_string(),
                reason: "Usa container: — indisponível no runner nativo Windows.".to_string(),
                hint: None,
            };
        }
        if job_uses_docker_in_steps(job) {
            return RunnerWorkflowJobView {
                job_id: job_id.to_string(),
                name,
                current_runs_on,
                classification: "github_hosted_only".to_string(),
                reason: "Usa Docker (build/run/compose/buildx) — mantido fora do runner nativo \
                         Windows."
                    .to_string(),
                hint: None,
            };
        }
        if lower.contains("windows") {
            return RunnerWorkflowJobView {
                job_id: job_id.to_string(),
                name,
                current_runs_on,
                classification: "ready_to_migrate".to_string(),
                reason: format!("Job Windows compatível: pronto para `{recommended}`."),
                hint: detect_windows_job_hint(job),
            };
        }
        return RunnerWorkflowJobView {
            job_id: job_id.to_string(),
            name,
            current_runs_on,
            classification: "github_hosted_only".to_string(),
            reason: "Job Linux/macOS ou runner personalizado — este pool é Windows.".to_string(),
            hint: None,
        };
    }

    if lower.contains("windows") {
        return RunnerWorkflowJobView {
            job_id: job_id.to_string(),
            name,
            current_runs_on,
            classification: "github_hosted_only".to_string(),
            reason: "Exige runner Windows (os runners do NetMonitor são Linux).".to_string(),
            hint: None,
        };
    }

    if lower.contains("macos") {
        return RunnerWorkflowJobView {
            job_id: job_id.to_string(),
            name,
            current_runs_on,
            classification: "github_hosted_only".to_string(),
            reason: "Exige runner macOS (os runners do NetMonitor são Linux).".to_string(),
            hint: None,
        };
    }

    if job.contains_key("services") {
        return RunnerWorkflowJobView {
            job_id: job_id.to_string(),
            name,
            current_runs_on,
            classification: "github_hosted_only".to_string(),
            reason: "Usa services: (containers Docker auxiliares) — mantido no GitHub-hosted."
                .to_string(),
            hint: None,
        };
    }

    if job.contains_key("container") {
        return RunnerWorkflowJobView {
            job_id: job_id.to_string(),
            name,
            current_runs_on,
            classification: "github_hosted_only".to_string(),
            reason: "Usa container: (Docker no runner) — mantido no GitHub-hosted.".to_string(),
            hint: None,
        };
    }

    if job_uses_docker_in_steps(job) {
        return RunnerWorkflowJobView {
            job_id: job_id.to_string(),
            name,
            current_runs_on,
            classification: "github_hosted_only".to_string(),
            reason: "Usa Docker (build/run/compose/buildx), indisponível nos containers efêmeros \
                     sem docker.sock."
                .to_string(),
            hint: None,
        };
    }

    RunnerWorkflowJobView {
        job_id: job_id.to_string(),
        name,
        current_runs_on,
        classification: "ready_to_migrate".to_string(),
        reason: format!("Job Linux sem Docker nem services: pronto para `{recommended}`."),
        hint: detect_job_hint(job),
    }
}

/// Analisa um arquivo `.github/workflows/*.yml`/`.yaml` para um pool Docker
/// (Linux) e classifica cada job como `uses_runner`, `ready_to_migrate` ou
/// `github_hosted_only`.
#[must_use]
pub fn analyze_workflow(
    path: &str,
    content: &str,
    pool_labels: &[String],
) -> RunnerWorkflowFileView {
    analyze_workflow_for_runtime(path, content, pool_labels, RunnerRuntime::Docker)
}

/// Analisa um arquivo `.github/workflows/*.yml`/`.yaml` considerando o runtime
/// do pool (`Docker` = Linux, `Native` = Windows).
#[must_use]
pub fn analyze_workflow_for_runtime(
    path: &str,
    content: &str,
    pool_labels: &[String],
    runtime: RunnerRuntime,
) -> RunnerWorkflowFileView {
    let Ok(root) = serde_yaml_ng::from_str::<YamlValue>(content) else {
        return RunnerWorkflowFileView {
            path: path.to_string(),
            jobs: Vec::new(),
        };
    };
    let Some(jobs_map) = root.get("jobs").and_then(YamlValue::as_mapping) else {
        return RunnerWorkflowFileView {
            path: path.to_string(),
            jobs: Vec::new(),
        };
    };

    let recommended = recommended_runs_on(pool_labels, runtime);
    let mut jobs = Vec::with_capacity(jobs_map.len());
    for (key, value) in jobs_map {
        let Some(job_id) = key.as_str() else {
            continue;
        };
        let Some(job_map) = value.as_mapping() else {
            continue;
        };
        jobs.push(classify_job(
            job_id,
            job_map,
            pool_labels,
            &recommended,
            runtime,
        ));
    }

    RunnerWorkflowFileView {
        path: path.to_string(),
        jobs,
    }
}

// ── Análise pura das execuções recentes ──────────────────────────────────────

fn is_self_hosted_job(job: &GitHubRunJob) -> bool {
    if job
        .labels
        .iter()
        .any(|label| label.eq_ignore_ascii_case("self-hosted"))
    {
        return true;
    }
    if let Some(runner_name) = job.runner_name.as_deref() {
        let lower = runner_name.trim().to_ascii_lowercase();
        if !lower.is_empty()
            && !lower.starts_with("github actions")
            && !lower.starts_with("hosted agent")
        {
            return true;
        }
    }
    false
}

/// Resume quantos jobs de uma execução rodaram em runner self-hosted vs
/// GitHub-hosted e quais rótulos pedidos não casam com o pool.
#[must_use]
pub fn summarize_run_jobs(jobs: &[GitHubRunJob], pool_labels: &[String]) -> RunJobsSummary {
    summarize_run_jobs_for_runtime(jobs, pool_labels, RunnerRuntime::Docker)
}

/// Como [`summarize_run_jobs`], ciente da plataforma do pool.
#[must_use]
pub fn summarize_run_jobs_for_runtime(
    jobs: &[GitHubRunJob],
    pool_labels: &[String],
    runtime: RunnerRuntime,
) -> RunJobsSummary {
    let mut jobs_on_self_hosted = 0;
    let mut jobs_on_github_hosted = 0;
    let mut unmatched_labels = Vec::new();
    let mut seen_unmatched = HashSet::new();
    let mut self_hosted_unmatched_labels = Vec::new();
    let mut seen_sh_unmatched = HashSet::new();

    for job in jobs {
        let self_hosted = is_self_hosted_job(job);
        if self_hosted {
            jobs_on_self_hosted += 1;
        } else {
            jobs_on_github_hosted += 1;
        }
        for label in &job.labels {
            let trimmed = label.trim();
            if trimmed.is_empty() || label_matches_pool(trimmed, pool_labels, self_hosted, runtime)
            {
                continue;
            }
            let key = trimmed.to_ascii_lowercase();
            if seen_unmatched.insert(key.clone()) {
                unmatched_labels.push(trimmed.to_string());
            }
            if self_hosted && seen_sh_unmatched.insert(key) {
                self_hosted_unmatched_labels.push(trimmed.to_string());
            }
        }
    }

    RunJobsSummary {
        jobs_total: jobs.len(),
        jobs_on_self_hosted,
        jobs_on_github_hosted,
        unmatched_labels,
        self_hosted_unmatched_labels,
    }
}

fn short_sha(sha: &str) -> String {
    sha.chars().take(7).collect()
}

fn workflow_self_hosted_missing_labels(
    workflows: &[RunnerWorkflowFileView],
    pool_labels: &[String],
    runtime: RunnerRuntime,
) -> Vec<String> {
    let mut missing = Vec::new();
    let mut seen = HashSet::new();
    for file in workflows {
        for job in &file.jobs {
            if job.classification != "uses_runner" {
                continue;
            }
            let Some(raw) = job.current_runs_on.as_deref() else {
                continue;
            };
            if raw.contains("${{") {
                continue;
            }
            let stripped = raw.trim().trim_start_matches('[').trim_end_matches(']');
            for part in stripped.split(',') {
                let label = part.trim();
                if label.is_empty()
                    || label.contains('=')
                    || label_matches_pool(label, pool_labels, true, runtime)
                {
                    continue;
                }
                if seen.insert(label.to_ascii_lowercase()) {
                    missing.push(label.to_string());
                }
            }
        }
    }
    missing
}

/// Consolida a análise de workflows e execuções recentes num diagnóstico único
/// (`ok` | `warning` | `info`) em português claro.
#[must_use]
pub fn summarize_diagnosis(
    pool_labels: &[String],
    recommended: &str,
    workflows: &[RunnerWorkflowFileView],
    recent_runs: &[RunnerRecentRunView],
    workflows_error: Option<&str>,
    runs_error: Option<&str>,
) -> DiagnosisSummary {
    summarize_diagnosis_for_runtime(
        pool_labels,
        recommended,
        workflows,
        recent_runs,
        workflows_error,
        runs_error,
        RunnerRuntime::Docker,
    )
}

/// Como [`summarize_diagnosis`], adaptando a plataforma do pool (`Linux` vs
/// `Windows`).
#[must_use]
pub fn summarize_diagnosis_for_runtime(
    pool_labels: &[String],
    recommended: &str,
    workflows: &[RunnerWorkflowFileView],
    recent_runs: &[RunnerRecentRunView],
    workflows_error: Option<&str>,
    runs_error: Option<&str>,
    runtime: RunnerRuntime,
) -> DiagnosisSummary {
    let platform = match runtime {
        RunnerRuntime::Native => "Windows",
        RunnerRuntime::Docker => "Linux",
    };
    if workflows_error.is_some() && runs_error.is_some() {
        return DiagnosisSummary {
            severity: "warning".to_string(),
            title: "Não foi possível inspecionar o repositório no GitHub".to_string(),
            detail: "Falha ao ler os workflows e as execuções recentes pelo GitHub App. Confira \
                     se o repositório está incluído na instalação com permissão de leitura em \
                     Contents e Actions."
                .to_string(),
        };
    }

    let mut uses_runner_jobs = 0usize;
    let mut ready_to_migrate_jobs = 0usize;
    let mut github_hosted_only_jobs = 0usize;

    for file in workflows {
        for job in &file.jobs {
            match job.classification.as_str() {
                "uses_runner" => uses_runner_jobs += 1,
                "ready_to_migrate" => ready_to_migrate_jobs += 1,
                _ => github_hosted_only_jobs += 1,
            }
        }
    }

    let missing_workflow_labels =
        workflow_self_hosted_missing_labels(workflows, pool_labels, runtime);
    let latest_run = recent_runs.first();

    // 1. Execução recente já usou runner self-hosted.
    if let Some(run) = latest_run {
        if run.jobs_on_self_hosted > 0 {
            if !missing_workflow_labels.is_empty()
                && run.status != "completed"
                && run.unmatched_labels.iter().any(|label| {
                    missing_workflow_labels
                        .iter()
                        .any(|missing| missing.eq_ignore_ascii_case(label))
                })
            {
                return DiagnosisSummary {
                    severity: "warning".to_string(),
                    title: "Rótulos incompatíveis com este pool".to_string(),
                    detail: format!(
                        "A execução mais recente ({}, {}) pediu rótulo(s) ausentes neste pool ({}). \
                         Este pool anuncia [{}]; ajuste o workflow para `{recommended}` ou \
                         adicione o rótulo ao pool.",
                        run.workflow_name,
                        run.head_sha,
                        missing_workflow_labels.join(", "),
                        pool_labels.join(", "),
                    ),
                };
            }

            let extra = if ready_to_migrate_jobs > 0 {
                format!(
                    " Ainda há {ready_to_migrate_jobs} job(s) {platform} nos workflows que podem \
                     migrar para `{recommended}`."
                )
            } else {
                String::new()
            };
            return DiagnosisSummary {
                severity: "ok".to_string(),
                title: "Runner em uso nas execuções recentes".to_string(),
                detail: format!(
                    "A execução mais recente ({}, {}) rodou {} de {} job(s) em runner \
                     self-hosted.{extra}",
                    run.workflow_name, run.head_sha, run.jobs_on_self_hosted, run.jobs_total
                ),
            };
        }
    }

    // 2. Workflows usam self-hosted, mas pedem rótulo que este pool não anuncia.
    if uses_runner_jobs > 0 && !missing_workflow_labels.is_empty() {
        return DiagnosisSummary {
            severity: "warning".to_string(),
            title: "Rótulos incompatíveis com este pool".to_string(),
            detail: format!(
                "Os workflows pedem runner self-hosted com rótulo(s) que este pool não possui \
                 ({}). Este pool anuncia [{}]; ajuste o workflow para `{recommended}` ou \
                 adicione o rótulo ao pool.",
                missing_workflow_labels.join(", "),
                pool_labels.join(", "),
            ),
        };
    }

    // 3. Workflows não usam self-hosted e existem jobs elegíveis prontos para migrar.
    if uses_runner_jobs == 0 && ready_to_migrate_jobs > 0 {
        let run_context = latest_run
            .filter(|run| run.jobs_on_github_hosted > 0)
            .map(|run| {
                let labels_hint = if run.unmatched_labels.is_empty() {
                    String::new()
                } else {
                    format!(" (pediu {})", run.unmatched_labels.join(", "))
                };
                format!(
                    "A última execução ({}, {}) rodou todos os {} job(s) no \
                     GitHub-hosted{labels_hint}. ",
                    run.workflow_name, run.head_sha, run.jobs_total
                )
            })
            .unwrap_or_default();
        return DiagnosisSummary {
            severity: "warning".to_string(),
            title: "Nenhum workflow usa este runner ainda".to_string(),
            detail: format!(
                "{run_context}Há {ready_to_migrate_jobs} job(s) {platform} prontos para migrar: \
                 troque `runs-on` para `{recommended}`."
            ),
        };
    }

    // 4. Workflows já usam self-hosted na branch padrão, mas última execução rodou só no GitHub-hosted.
    if uses_runner_jobs > 0 {
        if let Some(run) = latest_run.filter(|run| run.jobs_on_github_hosted > 0) {
            let labels_hint = if run.unmatched_labels.is_empty() {
                String::new()
            } else {
                format!(" (rótulos: {})", run.unmatched_labels.join(", "))
            };
            return DiagnosisSummary {
                severity: "warning".to_string(),
                title: "Última execução rodou apenas no GitHub-hosted".to_string(),
                detail: format!(
                    "A execução mais recente ({}, {}) executou {} job(s) no \
                     GitHub-hosted{labels_hint}, embora {uses_runner_jobs} job(s) na branch \
                     padrão já peçam self-hosted. Confira se a branch/workflow disparado já usa \
                     `{recommended}`.",
                    run.workflow_name, run.head_sha, run.jobs_on_github_hosted
                ),
            };
        }
        return DiagnosisSummary {
            severity: "ok".to_string(),
            title: "Workflows configurados para este runner".to_string(),
            detail: format!(
                "{uses_runner_jobs} job(s) nos workflows já pedem self-hosted compatível com \
                 este pool; aguardando a próxima execução do Actions."
            ),
        };
    }

    // 5. Não foi possível ler workflows, mas lemos execuções recentes.
    if workflows_error.is_some() {
        if let Some(run) = latest_run.filter(|run| run.jobs_on_github_hosted > 0) {
            let labels_hint = if run.unmatched_labels.is_empty() {
                String::new()
            } else {
                format!(" (pediu {})", run.unmatched_labels.join(", "))
            };
            return DiagnosisSummary {
                severity: "warning".to_string(),
                title: "Última execução rodou apenas no GitHub-hosted".to_string(),
                detail: format!(
                    "A última execução ({}, {}) rodou {} job(s) no GitHub-hosted{labels_hint}. \
                     Ajuste `runs-on` para `{recommended}` nos jobs {platform}.",
                    run.workflow_name, run.head_sha, run.jobs_on_github_hosted
                ),
            };
        }
        return DiagnosisSummary {
            severity: "info".to_string(),
            title: "Sem execuções recentes para diagnosticar".to_string(),
            detail: format!(
                "Não foi possível ler os workflows e ainda não há execuções recentes no Actions. \
                 Use `{recommended}` nos jobs {platform}."
            ),
        };
    }

    // 6. Nenhum workflow em `.github/workflows`.
    if workflows.is_empty() {
        return DiagnosisSummary {
            severity: "info".to_string(),
            title: "Nenhum workflow encontrado em .github/workflows".to_string(),
            detail: format!(
                "Não foram encontrados arquivos `.yml`/`.yaml` em `.github/workflows` na branch \
                 padrão. Crie um workflow com `{recommended}` para direcionar jobs a este pool."
            ),
        };
    }

    // 7. Só jobs que exigem outra plataforma ou GitHub-hosted.
    if github_hosted_only_jobs > 0 {
        let incompatible = match runtime {
            RunnerRuntime::Native => "Linux, macOS, Docker, services: ou expressão dinâmica",
            RunnerRuntime::Docker => "Docker, services:, Windows, macOS ou expressão dinâmica",
        };
        return DiagnosisSummary {
            severity: "info".to_string(),
            title: "Todos os jobs atuais exigem GitHub-hosted".to_string(),
            detail: format!(
                "Os {github_hosted_only_jobs} job(s) encontrados dependem de {incompatible} — \
                 por isso este runner permanece ocioso."
            ),
        };
    }

    DiagnosisSummary {
        severity: "info".to_string(),
        title: "Nenhum job encontrado nos workflows".to_string(),
        detail: format!(
            "Os arquivos em `.github/workflows` não definem jobs elegíveis. Adicione \
             `{recommended}` aos jobs {platform} que devem rodar neste pool."
        ),
    }
}

// ── Leitura na API do GitHub (100% Scope::Read) ──────────────────────────────

fn is_workflow_filename(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".yml") || lower.ends_with(".yaml")
}

/// Lista e analisa todos os arquivos `.github/workflows/*.yml`/`.yaml` da
/// branch padrão do repositório (somente leitura).
///
/// # Errors
///
/// [`GitHubError`] ao ler o repositório ou os arquivos de workflow.
pub async fn inspect_workflows(
    client: &Client,
    repository: &str,
    pool_labels: &[String],
    runtime: RunnerRuntime,
) -> Result<Vec<RunnerWorkflowFileView>, GitHubError> {
    let repo: RepoInfo = client.get(&format!("/repos/{repository}")).await?;
    let ref_query = encode(&repo.default_branch);
    let entries: Option<Vec<ContentEntry>> = client
        .find(&format!(
            "/repos/{repository}/contents/.github/workflows?ref={ref_query}"
        ))
        .await?;
    let Some(mut entries) = entries else {
        return Ok(Vec::new());
    };
    entries.retain(|entry| entry.kind == "file" && is_workflow_filename(&entry.name));
    entries.sort_by(|a, b| a.path.cmp(&b.path));

    let mut out = Vec::with_capacity(entries.len());
    for entry in entries {
        if let Some(content) = client
            .raw(&format!(
                "/repos/{repository}/contents/{}?ref={ref_query}",
                encode(&entry.path)
            ))
            .await?
        {
            out.push(analyze_workflow_for_runtime(
                &entry.path,
                &content,
                pool_labels,
                runtime,
            ));
        }
    }
    Ok(out)
}

/// Lê as execuções recentes (`GET /repos/{owner}/{repo}/actions/runs?per_page=5`)
/// e inspeciona os jobs das até 2 execuções mais recentes.
///
/// # Errors
///
/// [`GitHubError`] se o GitHub recusar (403/404) ou falhar ao consultar o Actions.
pub async fn inspect_recent_runs(
    client: &Client,
    repository: &str,
    pool_labels: &[String],
    runtime: RunnerRuntime,
) -> Result<Vec<RunnerRecentRunView>, GitHubError> {
    let response: WorkflowRunsResponse = client
        .get(&format!(
            "/repos/{repository}/actions/runs?per_page={MAX_RECENT_RUNS_FETCH}"
        ))
        .await?;

    let mut out = Vec::new();
    for run in response.workflow_runs.into_iter().take(MAX_INSPECTED_RUNS) {
        let jobs_response: WorkflowJobsResponse = client
            .get(&format!(
                "/repos/{repository}/actions/runs/{}/jobs?per_page={MAX_RUN_JOBS_PER_PAGE}",
                run.id
            ))
            .await?;
        let summary = summarize_run_jobs_for_runtime(&jobs_response.jobs, pool_labels, runtime);
        out.push(RunnerRecentRunView {
            id: run.id,
            workflow_name: run
                .name
                .filter(|name| !name.trim().is_empty())
                .unwrap_or_else(|| "Workflow".to_string()),
            event: run.event,
            status: run.status,
            conclusion: run.conclusion,
            head_sha: short_sha(&run.head_sha),
            created_at: run.created_at,
            html_url: run.html_url,
            jobs_total: summary.jobs_total,
            jobs_on_self_hosted: summary.jobs_on_self_hosted,
            jobs_on_github_hosted: summary.jobs_on_github_hosted,
            unmatched_labels: summary.unmatched_labels,
        });
    }
    Ok(out)
}

/// Executa o diagnóstico completo (workflows + execuções recentes) usando um
/// [`Client`] já autenticado com `Scope::Read`. Erros em execuções recentes não
/// quebram a análise de workflows e vice-versa.
#[must_use]
pub async fn diagnose_with_client(
    client: &Client,
    repository: &str,
    pool_name: &str,
    pool_labels: &[String],
) -> RunnerPoolDiagnosticsView {
    diagnose_with_client_for_runtime(
        client,
        repository,
        pool_name,
        pool_labels,
        RunnerRuntime::Docker,
    )
    .await
}

/// Como [`diagnose_with_client`], ciente da plataforma do pool (`Docker` vs
/// `Native`).
#[must_use]
pub async fn diagnose_with_client_for_runtime(
    client: &Client,
    repository: &str,
    pool_name: &str,
    pool_labels: &[String],
    runtime: RunnerRuntime,
) -> RunnerPoolDiagnosticsView {
    let recommended = recommended_runs_on(pool_labels, runtime);
    let (workflows, workflows_error) =
        match inspect_workflows(client, repository, pool_labels, runtime).await {
            Ok(list) => (list, None),
            Err(error) => (Vec::new(), Some(error.to_string())),
        };
    let (recent_runs, runs_error) =
        match inspect_recent_runs(client, repository, pool_labels, runtime).await {
            Ok(list) => (list, None),
            Err(error) => (Vec::new(), Some(error.to_string())),
        };

    let summary = summarize_diagnosis_for_runtime(
        pool_labels,
        &recommended,
        &workflows,
        &recent_runs,
        workflows_error.as_deref(),
        runs_error.as_deref(),
        runtime,
    );

    RunnerPoolDiagnosticsView {
        repository: repository.to_string(),
        pool_name: pool_name.to_string(),
        pool_labels: pool_labels.to_vec(),
        recommended_runs_on: recommended,
        diagnosis_severity: summary.severity,
        diagnosis_title: summary.title,
        diagnosis_detail: summary.detail,
        workflows_error,
        runs_error,
        recent_runs,
        workflows,
    }
}

fn pool_repository(pool: &ci_runner_pools::Model) -> AppResult<String> {
    pool.repository
        .clone()
        .filter(|repo| !repo.trim().is_empty())
        .ok_or_else(|| {
            AppError::business_rule("Este pool não está associado a um repositório GitHub")
        })
}

/// Diagnóstico somente leitura de um pool (`GET /api/deploys/runners/pools/{id}/diagnostics`).
///
/// # Errors
///
/// `404` se o pool ou a conexão não existir; `BusinessRule` se o pool não tiver
/// repositório; erro de banco.
pub async fn diagnose_pool<C: ConnectionTrait>(
    db: &C,
    pool_id: i64,
) -> AppResult<RunnerPoolDiagnosticsView> {
    let pool = pools::find(db, pool_id).await?;
    let repository = pool_repository(&pool)?;
    let connection = connections::find(db, pool.github_connection_id).await?;
    let runtime = RunnerRuntime::parse(&pool.runtime).unwrap_or(RunnerRuntime::Docker);
    let pool_labels = pools::full_labels_for(runtime, &pools::stored_labels(&pool));
    let recommended = recommended_runs_on(&pool_labels, runtime);

    let client = match access::runner_read_client(&connection, &repository).await {
        Ok(client) => client,
        Err(error) => {
            let message = error.to_string();
            let summary = summarize_diagnosis_for_runtime(
                &pool_labels,
                &recommended,
                &[],
                &[],
                Some(&message),
                Some(&message),
                runtime,
            );
            return Ok(RunnerPoolDiagnosticsView {
                repository,
                pool_name: pool.name,
                pool_labels,
                recommended_runs_on: recommended,
                diagnosis_severity: summary.severity,
                diagnosis_title: summary.title,
                diagnosis_detail: summary.detail,
                workflows_error: Some(message.clone()),
                runs_error: Some(message),
                recent_runs: Vec::new(),
                workflows: Vec::new(),
            });
        }
    };

    Ok(
        diagnose_with_client_for_runtime(&client, &repository, &pool.name, &pool_labels, runtime)
            .await,
    )
}

#[cfg(test)]
mod tests {
    use axum::{http::StatusCode, routing::get, Json, Router};
    use serde_json::json;
    use tokio::net::TcpListener;

    use super::*;

    fn default_labels() -> Vec<String> {
        vec![
            "self-hosted".to_string(),
            "netmonitor".to_string(),
            "linux-x64".to_string(),
        ]
    }

    #[test]
    fn classifica_jobs_do_workflow_com_dicas() {
        let yaml = r#"
name: CI
on: [push]
jobs:
  flutter:
    name: Flutter Web
    runs-on: ubuntu-latest
    steps:
      - uses: subosito/flutter-action@v2
      - run: flutter test
  rust_check:
    runs-on: ubuntu-24.04
    steps:
      - run: cargo clippy
  already_self_hosted:
    runs-on: [self-hosted, netmonitor]
    steps:
      - run: echo ok
  wrong_label:
    runs-on: [self-hosted, gpu]
    steps:
      - run: echo gpu
  postgres:
    runs-on: ubuntu-latest
    services:
      db:
        image: postgres:18
    steps:
      - run: cargo test
  docker_job:
    runs-on: ubuntu-latest
    steps:
      - uses: docker/build-push-action@v6
  win_job:
    runs-on: windows-latest
    steps:
      - run: echo hi
  mac_job:
    runs-on: macos-14
    steps:
      - run: echo hi
"#;
        let result = analyze_workflow(".github/workflows/ci.yml", yaml, &default_labels());
        assert_eq!(result.path, ".github/workflows/ci.yml");

        let by_id = |id: &str| {
            result
                .jobs
                .iter()
                .find(|job| job.job_id == id)
                .expect("job")
        };

        let flutter = by_id("flutter");
        assert_eq!(flutter.name, "Flutter Web");
        assert_eq!(flutter.current_runs_on.as_deref(), Some("ubuntu-latest"));
        assert_eq!(flutter.classification, "ready_to_migrate");
        assert!(flutter.hint.as_deref().unwrap_or("").contains("Flutter"));

        let rust = by_id("rust_check");
        assert_eq!(rust.classification, "ready_to_migrate");
        assert!(rust.hint.as_deref().unwrap_or("").contains("Rust"));

        let sh = by_id("already_self_hosted");
        assert_eq!(sh.classification, "uses_runner");
        assert!(sh.hint.is_none());

        let wrong = by_id("wrong_label");
        assert_eq!(wrong.classification, "uses_runner");
        assert!(wrong.reason.contains("gpu"));

        assert_eq!(by_id("postgres").classification, "github_hosted_only");
        assert_eq!(by_id("docker_job").classification, "github_hosted_only");
        assert_eq!(by_id("win_job").classification, "github_hosted_only");
        assert_eq!(by_id("mac_job").classification, "github_hosted_only");
    }

    #[test]
    fn resume_jobs_de_execucao_recente() {
        let labels = default_labels();
        let jobs = vec![
            GitHubRunJob {
                labels: vec!["ubuntu-latest".into()],
                runner_name: Some("GitHub Actions 4".into()),
            },
            GitHubRunJob {
                labels: vec!["self-hosted".into(), "netmonitor".into()],
                runner_name: Some("netmonitor-central-1-abc".into()),
            },
            GitHubRunJob {
                labels: vec!["self-hosted".into(), "gpu".into()],
                runner_name: None,
            },
        ];

        let summary = summarize_run_jobs(&jobs, &labels);
        assert_eq!(summary.jobs_total, 3);
        assert_eq!(summary.jobs_on_self_hosted, 2);
        assert_eq!(summary.jobs_on_github_hosted, 1);
        assert_eq!(summary.unmatched_labels, vec!["ubuntu-latest", "gpu"]);
        assert_eq!(summary.self_hosted_unmatched_labels, vec!["gpu"]);
    }

    #[test]
    fn diagnostico_consolidado_cobre_cenarios_principais() {
        let labels = default_labels();
        let recommended = recommended_runs_on(&labels, RunnerRuntime::Docker);

        // 1. Ocioso porque último run pediu ubuntu-latest e há jobs prontos para migrar.
        let workflows_ready = vec![RunnerWorkflowFileView {
            path: ".github/workflows/ci.yml".into(),
            jobs: vec![RunnerWorkflowJobView {
                job_id: "flutter".into(),
                name: "Flutter".into(),
                current_runs_on: Some("ubuntu-latest".into()),
                classification: "ready_to_migrate".into(),
                reason: "ok".into(),
                hint: None,
            }],
        }];
        let runs_github = vec![RunnerRecentRunView {
            id: 10,
            workflow_name: "CI".into(),
            event: "push".into(),
            status: "completed".into(),
            conclusion: Some("success".into()),
            head_sha: "49d1c4a".into(),
            created_at: "2026-12-19T10:00:00Z".into(),
            html_url: "https://github.com/o/r/actions/runs/10".into(),
            jobs_total: 5,
            jobs_on_self_hosted: 0,
            jobs_on_github_hosted: 5,
            unmatched_labels: vec!["ubuntu-latest".into()],
        }];
        let idle = summarize_diagnosis(
            &labels,
            &recommended,
            &workflows_ready,
            &runs_github,
            None,
            None,
        );
        assert_eq!(idle.severity, "warning");
        assert!(idle.detail.contains("ubuntu-latest"));
        assert!(idle.detail.contains(&recommended));

        // 2. Saudável: última execução já rodou em self-hosted.
        let runs_ok = vec![RunnerRecentRunView {
            jobs_on_self_hosted: 3,
            jobs_on_github_hosted: 2,
            ..runs_github[0].clone()
        }];
        let ok = summarize_diagnosis(&labels, &recommended, &[], &runs_ok, None, None);
        assert_eq!(ok.severity, "ok");

        // 3. Rótulos incompatíveis no workflow self-hosted.
        let workflows_mismatch = vec![RunnerWorkflowFileView {
            path: ".github/workflows/ci.yml".into(),
            jobs: vec![RunnerWorkflowJobView {
                job_id: "gpu".into(),
                name: "GPU".into(),
                current_runs_on: Some("[self-hosted, gpu]".into()),
                classification: "uses_runner".into(),
                reason: "faltam rótulos".into(),
                hint: None,
            }],
        }];
        let mismatch =
            summarize_diagnosis(&labels, &recommended, &workflows_mismatch, &[], None, None);
        assert_eq!(mismatch.severity, "warning");
        assert!(mismatch.title.contains("incompatíveis"));
        assert!(mismatch.detail.contains("gpu"));

        // 4. Sem workflows.
        let empty = summarize_diagnosis(&labels, &recommended, &[], &[], None, None);
        assert_eq!(empty.severity, "info");
        assert!(empty.title.contains("Nenhum workflow"));
    }

    async fn spawn_mock_github(router: Router) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn inspecao_http_completa_e_erro_de_runs_nao_quebra_workflows() {
        let workflow_yaml = "name: CI\njobs:\n  lint:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo ok\n";

        let app_ok = Router::new()
            .route(
                "/repos/owner/repo",
                get(|| async { Json(json!({ "default_branch": "main" })) }),
            )
            .route(
                "/repos/owner/repo/contents/.github/workflows",
                get(|| async {
                    Json(json!([
                        { "name": "ci.yml", "path": ".github/workflows/ci.yml", "type": "file" }
                    ]))
                }),
            )
            .route(
                "/repos/owner/repo/contents/.github/workflows/ci.yml",
                get(move || async move { workflow_yaml }),
            )
            .route(
                "/repos/owner/repo/actions/runs",
                get(|| async {
                    Json(json!({
                        "workflow_runs": [
                            {
                                "id": 123,
                                "name": "CI",
                                "event": "push",
                                "status": "completed",
                                "conclusion": "success",
                                "head_sha": "49d1c4a99999",
                                "created_at": "2026-12-19T12:00:00Z",
                                "html_url": "https://github.com/owner/repo/actions/runs/123"
                            }
                        ]
                    }))
                }),
            )
            .route(
                "/repos/owner/repo/actions/runs/123/jobs",
                get(|| async {
                    Json(json!({
                        "jobs": [
                            {
                                "labels": ["ubuntu-latest"],
                                "runner_name": "GitHub Actions 1"
                            }
                        ]
                    }))
                }),
            );

        let base = spawn_mock_github(app_ok).await;
        let client = Client::with_base(&base, Some("tok".into())).expect("client");
        let view = diagnose_with_client(&client, "owner/repo", "pool-ci", &default_labels()).await;
        assert_eq!(view.repository, "owner/repo");
        assert_eq!(view.pool_name, "pool-ci");
        assert_eq!(
            view.recommended_runs_on,
            "runs-on: [self-hosted, netmonitor]"
        );
        assert_eq!(view.diagnosis_severity, "warning");
        assert!(view.workflows_error.is_none());
        assert!(view.runs_error.is_none());
        assert_eq!(view.recent_runs.len(), 1);
        assert_eq!(view.recent_runs[0].head_sha, "49d1c4a");
        assert_eq!(view.recent_runs[0].jobs_on_github_hosted, 1);
        assert_eq!(view.recent_runs[0].unmatched_labels, vec!["ubuntu-latest"]);
        assert_eq!(view.workflows.len(), 1);
        assert_eq!(view.workflows[0].jobs[0].classification, "ready_to_migrate");

        // Se /actions/runs responder 403, workflows continuam preenchidos e runs_error é populado.
        let app_403 = Router::new()
            .route(
                "/repos/owner/repo",
                get(|| async { Json(json!({ "default_branch": "main" })) }),
            )
            .route(
                "/repos/owner/repo/contents/.github/workflows",
                get(|| async {
                    Json(json!([
                        { "name": "ci.yml", "path": ".github/workflows/ci.yml", "type": "file" }
                    ]))
                }),
            )
            .route(
                "/repos/owner/repo/contents/.github/workflows/ci.yml",
                get(move || async move { workflow_yaml }),
            )
            .route(
                "/repos/owner/repo/actions/runs",
                get(|| async {
                    (
                        StatusCode::FORBIDDEN,
                        Json(json!({ "message": "Forbidden" })),
                    )
                }),
            );
        let base_403 = spawn_mock_github(app_403).await;
        let client_403 = Client::with_base(&base_403, Some("tok".into())).expect("client");
        let partial =
            diagnose_with_client(&client_403, "owner/repo", "pool-ci", &default_labels()).await;
        assert!(partial.workflows_error.is_none());
        assert!(partial.runs_error.is_some());
        assert_eq!(partial.workflows.len(), 1);
        assert!(partial.recent_runs.is_empty());
        assert_eq!(partial.diagnosis_severity, "warning");
    }

    #[test]
    fn workflow_flutter_windows_em_pool_windows_nativo_e_pronto_para_migrar() {
        let yaml = r#"
name: Windows Desktop
on: [push]
jobs:
  flutter_win:
    name: Flutter Windows MSIX
    runs-on: windows-latest
    steps:
      - uses: subosito/flutter-action@v2
      - run: flutter build windows --release
      - run: dart run msix:create
  win_already:
    runs-on: [self-hosted, windows, netmonitor]
    steps:
      - run: cmake --version
  linux_job:
    runs-on: ubuntu-latest
    steps:
      - run: cargo test
  mac_job:
    runs-on: macos-14
    steps:
      - run: echo mac
"#;
        let win_labels = vec![
            "self-hosted".to_string(),
            "netmonitor".to_string(),
            "windows".to_string(),
        ];
        let result = analyze_workflow_for_runtime(
            ".github/workflows/windows.yml",
            yaml,
            &win_labels,
            RunnerRuntime::Native,
        );
        let by_id = |id: &str| {
            result
                .jobs
                .iter()
                .find(|job| job.job_id == id)
                .expect("job")
        };

        let flutter = by_id("flutter_win");
        assert_eq!(flutter.classification, "ready_to_migrate");
        assert!(
            flutter
                .reason
                .contains("runs-on: [self-hosted, windows, netmonitor]"),
            "{}",
            flutter.reason
        );
        let hint = flutter.hint.as_deref().unwrap_or("");
        assert!(hint.contains("Flutter Windows"), "{hint}");
        assert!(hint.contains("Visual Studio"), "{hint}");

        let already = by_id("win_already");
        assert_eq!(already.classification, "uses_runner");
        assert!(already.hint.is_none());

        let linux = by_id("linux_job");
        assert_eq!(linux.classification, "github_hosted_only");
        assert!(linux.reason.contains("Windows"), "{}", linux.reason);

        let mac = by_id("mac_job");
        assert_eq!(mac.classification, "github_hosted_only");
        assert!(mac.reason.contains("Windows"), "{}", mac.reason);
    }
}
