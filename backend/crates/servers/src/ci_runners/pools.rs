//! Os pools de runners: validação, cadastro e a hidratação da tela.
//!
//! O controller só grava a **intenção** por aqui (`desired_runners`,
//! `enabled`, `stop_requested`, `status = removing`); quem sobe, para e
//! remove runner é o supervisor ([`super::supervisor`]).

use std::collections::{HashMap, HashSet};

use loco_rs::app::AppContext;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, EntityTrait, PaginatorTrait, QueryFilter,
    QueryOrder, QuerySelect, Set, TransactionSession, TransactionTrait,
};

use agent_protocol::{
    docker::ci_runners::{default_runner_image, RunnerLimits, RunnerRuntime, MAX_RUNNERS_PER_HOST},
    policy::Permission,
};
use netmonitor_core::{
    agents::{hub::AgentHub, identity},
    models::{ci_runner_demand, ci_runner_pools, ci_runners, deploy_github_connections, probes},
    shared::{
        errors::{AppError, AppResult},
        pagination::{normalize_limit, normalize_page},
        transaction::begin_write,
    },
};

use super::{github, hosts, readiness, store, PoolStatus, RunnerStatus, SCOPE_REPOSITORY};
use crate::{
    deploys::{access, connections, github::split_repository},
    dtos::ci_runners::{RunnerPoolInput, RunnerPoolPatch},
    views::ci_runners::{
        PoolAgent, RunnerCheckStatus, RunnerPoolView, RunnerReadinessView, RunnerView,
    },
};

/// Rótulos que todo runner do NetMonitor tem; a tela não os edita.
pub const BASE_LABELS: [&str; 2] = ["self-hosted", "netmonitor"];
/// Rótulo de plataforma aplicado automaticamente em pools nativos Windows.
pub const WINDOWS_LABEL: &str = "windows";
/// Valor gravado na coluna `image` para pools nativos Windows (sem container).
pub const NATIVE_WINDOWS_IMAGE: &str = "native-windows";
/// Modo de escala com N runners sempre conectados.
pub const SCALING_FIXED: &str = "fixed";
/// Modo de escala sob demanda disparado por webhook `workflow_job`.
pub const SCALING_ON_DEMAND: &str = "on_demand";
/// Status de demanda na fila aguardando execução.
pub const DEMAND_STATUS_QUEUED: &str = "queued";
/// Mensagem de recusa absoluta para repositório público no modo nativo.
pub const NATIVE_PUBLIC_REPO_ERROR: &str =
    "Runners nativos no Windows aceitam apenas repositórios privados: sem isolamento de \
     container, repositórios públicos são sempre recusados.";
/// Teto de rótulos extras por pool.
pub const MAX_LABELS: usize = 10;
const MAX_NAME: usize = 80;
const MAX_LABEL: usize = 50;

// ── Validação (pura) ─────────────────────────────────────────────────────

/// O nome do pool, aparado.
///
/// # Errors
///
/// `Validation`.
pub fn validate_name(name: &str) -> AppResult<String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > MAX_NAME || name.chars().any(char::is_control) {
        return Err(AppError::validation(
            "Nome do pool inválido: de 1 a 80 caracteres",
        ));
    }
    Ok(name.to_string())
}

fn valid_label(label: &str) -> bool {
    (1..=MAX_LABEL).contains(&label.len())
        && label
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// Os rótulos extras: aparados, sem os de base, sem repetição (o GitHub não
/// diferencia maiúsculas), até [`MAX_LABELS`].
///
/// # Errors
///
/// `Validation` com o primeiro rótulo inválido ou repetido.
pub fn validate_labels(labels: &[String]) -> AppResult<Vec<String>> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for raw in labels {
        let label = raw.trim();
        if BASE_LABELS
            .iter()
            .any(|base| base.eq_ignore_ascii_case(label))
        {
            continue;
        }
        if !valid_label(label) {
            return Err(AppError::validation(format!(
                "Rótulo inválido: '{label}' (até 50 de letras, números, '.', '_' e '-')"
            )));
        }
        if !seen.insert(label.to_ascii_lowercase()) {
            return Err(AppError::validation(format!("Rótulo repetido: '{label}'")));
        }
        out.push(label.to_string());
    }
    if out.len() > MAX_LABELS {
        return Err(AppError::validation(format!(
            "No máximo {MAX_LABELS} rótulos por pool"
        )));
    }
    Ok(out)
}

/// Indica se o sistema operacional anunciado corresponde ao Windows.
#[must_use]
pub fn is_windows_os(os: Option<&str>) -> bool {
    os.is_some_and(|value| value.trim().eq_ignore_ascii_case("windows"))
}

/// Resolve o runtime do pool (`"docker"` | `"native"`). Quando omitido,
/// infere `"native"` para agentes Windows e `"docker"` para os demais.
///
/// # Errors
///
/// `Validation` com runtime desconhecido.
pub fn resolve_runtime(raw: Option<&str>, host_os: Option<&str>) -> AppResult<RunnerRuntime> {
    match raw.map(str::trim).filter(|value| !value.is_empty()) {
        Some(value) => RunnerRuntime::parse(value).ok_or_else(|| {
            AppError::validation(format!(
                "Runtime de runner inválido: '{value}' (use 'docker' ou 'native')"
            ))
        }),
        None if is_windows_os(host_os) => Ok(RunnerRuntime::Native),
        None => Ok(RunnerRuntime::Docker),
    }
}

/// Valida o modo de escala (`"fixed"` | `"on_demand"`).
///
/// # Errors
///
/// `Validation` com modo desconhecido.
pub fn validate_scaling_mode(raw: &str) -> AppResult<String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        SCALING_FIXED => Ok(SCALING_FIXED.to_string()),
        SCALING_ON_DEMAND => Ok(SCALING_ON_DEMAND.to_string()),
        other => Err(AppError::validation(format!(
            "Modo de escala inválido: '{other}' (use 'fixed' ou 'on_demand')"
        ))),
    }
}

/// Resolve o modo de escala do pool: quando omitido, `"on_demand"` para
/// `"native"` e `"fixed"` para `"docker"`.
///
/// # Errors
///
/// `Validation` com modo desconhecido.
pub fn resolve_scaling_mode(raw: Option<&str>, runtime: RunnerRuntime) -> AppResult<String> {
    match raw.map(str::trim).filter(|value| !value.is_empty()) {
        Some(value) => validate_scaling_mode(value),
        None => Ok(match runtime {
            RunnerRuntime::Native => SCALING_ON_DEMAND.to_string(),
            RunnerRuntime::Docker => SCALING_FIXED.to_string(),
        }),
    }
}

/// # Errors
///
/// `Validation` fora de `0..=32` (teto absoluto por servidor).
pub fn validate_desired(desired: i32) -> AppResult<i32> {
    let cap = i32::try_from(MAX_RUNNERS_PER_HOST).unwrap_or(32);
    if (0..=cap).contains(&desired) {
        Ok(desired)
    } else {
        Err(AppError::validation(format!(
            "Quantidade de runners inválida: de 0 a {cap}"
        )))
    }
}

/// Valida a quantidade desejada considerando o modo de escala: em `on_demand`,
/// representa o teto simultâneo do pool (`1..=32`); em `fixed`, `0..=32`.
///
/// # Errors
///
/// `Validation`.
pub fn validate_desired_for_mode(desired: i32, scaling_mode: &str) -> AppResult<i32> {
    let cap = i32::try_from(MAX_RUNNERS_PER_HOST).unwrap_or(32);
    if scaling_mode == SCALING_ON_DEMAND {
        if (1..=cap).contains(&desired) {
            Ok(desired)
        } else {
            Err(AppError::validation(format!(
                "No modo sob demanda, o máximo de builds simultâneos deve ser de 1 a {cap}"
            )))
        }
    } else {
        validate_desired(desired)
    }
}

/// O teto de CPU e memória pedido.
///
/// # Errors
///
/// `Validation` com CPU ou memória inválidas.
pub fn validate_limits(cpus: Option<f64>, memory: Option<&str>) -> AppResult<RunnerLimits> {
    let limits = RunnerLimits {
        cpus,
        memory: memory
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_ascii_lowercase),
    };
    limits.validate()?;
    Ok(limits)
}

/// O repositório `dono/repo`, aparado.
///
/// # Errors
///
/// `Validation`.
pub fn validate_repository(repository: Option<&str>) -> AppResult<String> {
    let repository = repository
        .map(|value| value.trim().trim_end_matches(".git"))
        .unwrap_or_default();
    if repository.len() > 140 || split_repository(repository).is_none() {
        return Err(AppError::validation("Repositório inválido: use dono/repo"));
    }
    Ok(repository.to_string())
}

/// Um pool novo já validado (sem falar com o GitHub nem com o agente).
#[derive(Debug, Clone, PartialEq)]
pub struct Draft {
    pub name: String,
    pub agent_id: i64,
    pub connection_id: i64,
    pub repository: String,
    pub labels: Vec<String>,
    pub desired_runners: i32,
    pub limits: RunnerLimits,
    pub tool_cache: bool,
    pub runtime: RunnerRuntime,
    pub scaling_mode: String,
}

impl Draft {
    /// # Errors
    ///
    /// `Validation` com o primeiro campo inválido.
    pub fn validate(input: &RunnerPoolInput) -> AppResult<Self> {
        Self::validate_for_os(input, None)
    }

    /// Valida o rascunho inferindo `runtime` e `scaling_mode` a partir do SO do
    /// agente quando não vierem preenchidos na entrada.
    ///
    /// # Errors
    ///
    /// `Validation` com o primeiro campo inválido.
    pub fn validate_for_os(input: &RunnerPoolInput, host_os: Option<&str>) -> AppResult<Self> {
        if input.scope != SCOPE_REPOSITORY {
            return Err(AppError::validation(
                "Por enquanto só runners de repositório",
            ));
        }
        let runtime = resolve_runtime(input.runtime.as_deref(), host_os)?;
        let scaling_mode = resolve_scaling_mode(input.scaling_mode.as_deref(), runtime)?;
        Ok(Self {
            name: validate_name(&input.name)?,
            agent_id: input.agent_id,
            connection_id: input.connection_id,
            repository: validate_repository(input.repository.as_deref())?,
            labels: validate_labels(&input.labels)?,
            desired_runners: validate_desired_for_mode(input.desired_runners, &scaling_mode)?,
            limits: validate_limits(input.cpus, input.memory.as_deref())?,
            tool_cache: input.tool_cache,
            runtime,
            scaling_mode,
        })
    }
}

/// O termo de repositório público aceito, gravado no pool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicAck {
    pub by: String,
    pub at: chrono::DateTime<chrono::Utc>,
}

// ── Leitura dos campos gravados ─────────────────────────────────────────

/// Os rótulos extras gravados (array JSON).
#[must_use]
pub fn stored_labels(pool: &ci_runner_pools::Model) -> Vec<String> {
    serde_json::from_str(&pool.labels).unwrap_or_default()
}

/// Rótulos efetivos do pool conforme o runtime:
/// - `Docker`: `["self-hosted", "netmonitor", ...extra]`
/// - `Native`: `["self-hosted", "netmonitor", "windows", ...extra]` (sem
///   duplicar `"windows"` case-insensitive).
#[must_use]
pub fn full_labels_for(runtime: RunnerRuntime, extra: &[String]) -> Vec<String> {
    let mut out: Vec<String> = BASE_LABELS.iter().map(ToString::to_string).collect();
    if runtime == RunnerRuntime::Native {
        out.push(WINDOWS_LABEL.to_string());
    }
    for label in extra {
        let trimmed = label.trim();
        if trimmed.is_empty()
            || out
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(trimmed))
        {
            continue;
        }
        out.push(trimmed.to_string());
    }
    out
}

/// `self-hosted`, `netmonitor` e os do pool, nessa ordem — o que vai ao
/// GitHub na configuração JIT e ao `runs-on` no modo Docker.
#[must_use]
pub fn full_labels(extra: &[String]) -> Vec<String> {
    full_labels_for(RunnerRuntime::Docker, extra)
}

/// Converte o texto gravado de vCPUs em `f64`.
#[must_use]
pub(crate) fn parse_cpus(raw: Option<&str>) -> Option<f64> {
    raw.and_then(|value| value.parse().ok())
}

/// A CPU gravada (texto, para não depender de ponto flutuante no banco).
#[must_use]
pub fn stored_cpus(pool: &ci_runner_pools::Model) -> Option<f64> {
    parse_cpus(pool.cpus.as_deref())
}

/// O teto gravado no pool, pronto para o `RunnerStartRequest`.
#[must_use]
pub fn stored_limits(pool: &ci_runner_pools::Model) -> RunnerLimits {
    RunnerLimits {
        cpus: stored_cpus(pool),
        memory: pool.memory.clone(),
    }
}

pub(crate) fn cpus_text(cpus: Option<f64>) -> Option<String> {
    cpus.map(|value| value.to_string())
}

fn labels_json(labels: &[String]) -> AppResult<String> {
    serde_json::to_string(labels)
        .map_err(|error| AppError::Internal(anyhow::anyhow!("rótulos do pool: {error}")))
}

// ── Banco ────────────────────────────────────────────────────────────────

/// # Errors
///
/// `404` quando não existe.
pub async fn find<C: ConnectionTrait>(db: &C, id: i64) -> AppResult<ci_runner_pools::Model> {
    ci_runner_pools::Entity::find_by_id(id)
        .one(db)
        .await?
        .ok_or_else(|| AppError::not_found("Pool de runners não encontrado"))
}

/// Como [`find`], travando a linha até o fim da transação: a remoção pedida só
/// existe na coluna de estado, e uma edição simultânea a apagaria.
async fn lock<C: ConnectionTrait>(db: &C, id: i64) -> AppResult<ci_runner_pools::Model> {
    ci_runner_pools::Entity::find_by_id(id)
        .lock_exclusive()
        .one(db)
        .await?
        .ok_or_else(|| AppError::not_found("Pool de runners não encontrado"))
}

async fn ensure_unique_name<C: ConnectionTrait>(
    db: &C,
    name: &str,
    except: Option<i64>,
) -> AppResult<()> {
    let mut query = ci_runner_pools::Entity::find().filter(ci_runner_pools::Column::Name.eq(name));
    if let Some(id) = except {
        query = query.filter(ci_runner_pools::Column::Id.ne(id));
    }
    if query.count(db).await? > 0 {
        return Err(AppError::conflict(format!(
            "Já existe um pool de runners chamado '{name}'"
        )));
    }
    Ok(())
}

/// O agente do pool: precisa existir, ser agente e não estar revogado.
///
/// # Errors
///
/// `404`.
pub async fn find_agent<C: ConnectionTrait>(db: &C, id: i64) -> AppResult<probes::Model> {
    identity::list(db)
        .await?
        .into_iter()
        .find(|probe| probe.id == id && probe.status != probes::STATUS_REVOKED)
        .ok_or_else(|| AppError::not_found("Servidor (agente) não encontrado"))
}

/// Grava o pool conferido.
///
/// # Errors
///
/// `409` com nome repetido; banco.
pub async fn create<C: ConnectionTrait + TransactionTrait>(
    db: &C,
    draft: &Draft,
    public_repository: bool,
    ack: Option<&PublicAck>,
    author: Option<&str>,
) -> AppResult<ci_runner_pools::Model> {
    if draft.runtime == RunnerRuntime::Native && public_repository {
        return Err(AppError::validation(NATIVE_PUBLIC_REPO_ERROR));
    }
    let txn = begin_write(db).await?;
    ensure_unique_name(&txn, &draft.name, None).await?;
    let host = hosts::find(&txn, draft.agent_id).await?;
    hosts::check_pool(&host, draft.desired_runners, &draft.limits)?;
    let image = match draft.runtime {
        RunnerRuntime::Native => NATIVE_WINDOWS_IMAGE.to_string(),
        RunnerRuntime::Docker => default_runner_image(),
    };
    let row = ci_runner_pools::ActiveModel {
        name: Set(draft.name.clone()),
        probe_id: Set(draft.agent_id),
        github_connection_id: Set(draft.connection_id),
        scope: Set(SCOPE_REPOSITORY.to_string()),
        repository: Set(Some(draft.repository.clone())),
        organization: Set(None),
        runner_group_id: Set(None),
        labels: Set(labels_json(&draft.labels)?),
        desired_runners: Set(draft.desired_runners),
        image: Set(image),
        cpus: Set(cpus_text(draft.limits.cpus)),
        memory: Set(draft.limits.memory.clone()),
        tool_cache: Set(draft.tool_cache),
        public_repository: Set(public_repository),
        public_ack_by: Set(ack.map(|ack| ack.by.clone())),
        public_ack_at: Set(ack.map(|ack| ack.at.into())),
        enabled: Set(true),
        status: Set(PoolStatus::Starting.as_str().to_string()),
        last_error: Set(None),
        failures: Set(0),
        backoff_until: Set(None),
        created_by: Set(author.map(ToString::to_string)),
        runtime: Set(draft.runtime.as_str().to_string()),
        scaling_mode: Set(draft.scaling_mode.clone()),
        ..Default::default()
    }
    .insert(&txn)
    .await?;
    txn.commit().await?;
    Ok(row)
}

/// Limpa estado de erro/backoff de um pool para disparar nova tentativa imediata.
pub fn reset_recovery_fields(active: &mut ci_runner_pools::ActiveModel) {
    active.status = Set(PoolStatus::Starting.as_str().to_string());
    active.failures = Set(0);
    active.backoff_until = Set(None);
    active.last_error = Set(None);
}

/// Zera contenção de erro e backoff de todos os pools ativos de um servidor
/// (por exemplo quando o operador aumenta os limites do servidor ou quando o
/// agente reconecta após atualização), publicando cada alteração via SSE.
///
/// # Errors
///
/// Banco.
pub async fn recover_pools_for_probe(
    ctx: &loco_rs::app::AppContext,
    probe_id: i64,
) -> AppResult<usize> {
    let candidates = ci_runner_pools::Entity::find()
        .filter(ci_runner_pools::Column::ProbeId.eq(probe_id))
        .filter(ci_runner_pools::Column::Enabled.eq(true))
        .all(&ctx.db)
        .await?;
    let mut recovered_ids = Vec::new();
    for pool in candidates {
        if pool.status == PoolStatus::Removing.as_str() {
            continue;
        }
        let needs_recovery = pool.status == PoolStatus::Error.as_str()
            || pool.failures > 0
            || pool.backoff_until.is_some();
        if !needs_recovery {
            continue;
        }
        let mut recovered = false;
        store::modify_pool(ctx, pool.id, |current, active| {
            recovered = current.enabled;
            if recovered {
                reset_recovery_fields(active);
            }
            recovered
        })
        .await?;
        if recovered {
            recovered_ids.push(pool.id);
        }
    }
    for pool_id in &recovered_ids {
        super::events::publish_pool(ctx, *pool_id).await;
    }
    Ok(recovered_ids.len())
}

/// Aplica a edição. Pausar põe o pool em `disabled`; retomar ou ajustar
/// capacidade/limites/rótulos limpa erro e backoff para tentar na hora.
///
/// # Errors
///
/// `404`; `409` com nome repetido ou pool sendo removido; `Validation`.
pub async fn update<C: ConnectionTrait + TransactionTrait>(
    db: &C,
    id: i64,
    patch: &RunnerPoolPatch,
) -> AppResult<ci_runner_pools::Model> {
    let txn = begin_write(db).await?;
    let row = lock(&txn, id).await?;
    if row.status == PoolStatus::Removing.as_str() {
        return Err(AppError::conflict("O pool está sendo removido"));
    }
    let mut active: ci_runner_pools::ActiveModel = row.clone().into();
    if let Some(name) = patch.name.as_deref() {
        let name = validate_name(name)?;
        ensure_unique_name(&txn, &name, Some(id)).await?;
        active.name = Set(name);
    }
    if let Some(labels) = patch.labels.as_deref() {
        active.labels = Set(labels_json(&validate_labels(labels)?)?);
    }
    let mut next_scaling_mode = if row.scaling_mode.trim().is_empty() {
        SCALING_FIXED.to_string()
    } else {
        row.scaling_mode.clone()
    };
    if let Some(scaling_mode) = patch.scaling_mode.as_deref() {
        next_scaling_mode = validate_scaling_mode(scaling_mode)?;
        active.scaling_mode = Set(next_scaling_mode.clone());
    }
    let mut next_desired = row.desired_runners;
    if let Some(desired) = patch.desired_runners {
        next_desired = validate_desired_for_mode(desired, &next_scaling_mode)?;
        active.desired_runners = Set(next_desired);
    } else if patch.scaling_mode.is_some() {
        validate_desired_for_mode(next_desired, &next_scaling_mode)?;
    }
    let mut next_limits = stored_limits(&row);
    if patch.cpus.is_some() || patch.memory.is_some() {
        let cpus = patch.cpus.or(next_limits.cpus);
        let memory = patch.memory.as_deref().or(row.memory.as_deref());
        next_limits = validate_limits(cpus, memory)?;
        active.cpus = Set(cpus_text(next_limits.cpus));
        active.memory = Set(next_limits.memory.clone());
    }
    if patch.desired_runners.is_some() || patch.cpus.is_some() || patch.memory.is_some() {
        let host = hosts::find(&txn, row.probe_id).await?;
        hosts::check_pool(&host, next_desired, &next_limits)?;
    }
    let mut next_enabled = row.enabled;
    let config_adjusted = patch.desired_runners.is_some()
        || patch.cpus.is_some()
        || patch.memory.is_some()
        || patch.labels.is_some()
        || patch.scaling_mode.is_some();
    let mut recovery_reset = false;
    if let Some(enabled) = patch.enabled {
        next_enabled = enabled;
        let retrying = enabled
            && (row.status == PoolStatus::Error.as_str()
                || row.failures > 0
                || row.backoff_until.is_some()
                || row.last_error.is_some());
        if enabled != row.enabled || retrying {
            active.enabled = Set(enabled);
            if enabled {
                reset_recovery_fields(&mut active);
                recovery_reset = true;
            } else {
                active.status = Set(PoolStatus::Disabled.as_str().to_string());
                active.backoff_until = Set(None);
            }
        }
    }
    if next_enabled
        && config_adjusted
        && !recovery_reset
        && (row.status == PoolStatus::Error.as_str()
            || row.failures > 0
            || row.backoff_until.is_some())
    {
        reset_recovery_fields(&mut active);
    }
    let row = active.update(&txn).await?;
    txn.commit().await?;
    Ok(row)
}

/// Marca o pool para remoção: o supervisor para os runners, tira-os do
/// GitHub e apaga o pool.
///
/// # Errors
///
/// `404`; banco.
pub async fn request_removal<C: ConnectionTrait + TransactionTrait>(
    db: &C,
    id: i64,
) -> AppResult<ci_runner_pools::Model> {
    let txn = begin_write(db).await?;
    let row = lock(&txn, id).await?;
    let row = if row.status == PoolStatus::Removing.as_str() {
        row
    } else {
        let mut active: ci_runner_pools::ActiveModel = row.into();
        active.status = Set(PoolStatus::Removing.as_str().to_string());
        active.update(&txn).await?
    };
    txn.commit().await?;
    Ok(row)
}

/// Pede a parada de um runner vivo do pool.
///
/// # Errors
///
/// `404` quando o runner não é do pool; `409` quando já terminou.
pub async fn request_stop<C: ConnectionTrait + TransactionTrait>(
    db: &C,
    pool_id: i64,
    runner_id: i64,
) -> AppResult<ci_runners::Model> {
    let txn = begin_write(db).await?;
    let runner = ci_runners::Entity::find_by_id(runner_id)
        .filter(ci_runners::Column::PoolId.eq(pool_id))
        .lock_exclusive()
        .one(&txn)
        .await?
        .ok_or_else(|| AppError::not_found("Runner não encontrado neste pool"))?;
    if !RunnerStatus::parse(&runner.status).is_ok_and(RunnerStatus::is_live) {
        return Err(AppError::conflict("Este runner já terminou"));
    }
    let runner = if runner.stop_requested {
        runner
    } else {
        let mut active: ci_runners::ActiveModel = runner.into();
        active.stop_requested = Set(true);
        active.update(&txn).await?
    };
    txn.commit().await?;
    Ok(runner)
}

/// Os runners de um pool, do mais novo ao mais antigo (página a partir de 1).
///
/// # Errors
///
/// `404`; banco.
pub async fn history<C: ConnectionTrait>(
    db: &C,
    pool_id: i64,
    page: Option<u64>,
    per_page: Option<u64>,
) -> AppResult<(Vec<RunnerView>, u64)> {
    find(db, pool_id).await?;
    let paginator = ci_runners::Entity::find()
        .filter(ci_runners::Column::PoolId.eq(pool_id))
        .order_by_desc(ci_runners::Column::Id)
        .paginate(db, normalize_limit(per_page));
    let total = paginator.num_items().await?;
    let rows = paginator.fetch_page(normalize_page(page) - 1).await?;
    Ok((rows.iter().map(RunnerView::from).collect(), total))
}

// ── Hidratação ───────────────────────────────────────────────────────────

// ── Criação conferida e política de fork ────────────────────────────────────

async fn runners_connection<C: ConnectionTrait>(
    db: &C,
    connection_id: i64,
) -> AppResult<deploy_github_connections::Model> {
    let connection = connections::find(db, connection_id).await?;
    if !connection.can_manage_runners {
        return Err(AppError::validation(format!(
            "O GitHub App de {} não tem a permissão Administration: marque Read & write nas \
             permissões do app, aceite na instalação e clique em conferir",
            connection.account_login
        )));
    }
    Ok(connection)
}

/// Recusa a criação que a conferência não liberou.
///
/// # Errors
///
/// `Validation` em repositório público no modo nativo (sem exceção), sem o
/// termo em repositório público no modo Docker ou com a primeira conferência
/// em erro.
pub fn refuse_unless_ready(report: &RunnerReadinessView, acknowledged: bool) -> AppResult<()> {
    if report.runtime == RunnerRuntime::Native.as_str() && report.repository_public {
        return Err(AppError::validation(NATIVE_PUBLIC_REPO_ERROR));
    }
    if report.repository_public && !acknowledged {
        return Err(AppError::validation(
            "Repositório público: aceite o termo de que os workflows dele vão rodar neste \
             servidor",
        ));
    }
    if let Some(item) = report
        .checks
        .iter()
        .find(|item| item.status == RunnerCheckStatus::Error)
    {
        return Err(AppError::validation(format!(
            "{}: {}",
            item.title, item.detail
        )));
    }
    if !report.can_create {
        return Err(AppError::validation(
            "A conferência do pool não terminou: confira de novo",
        ));
    }
    Ok(())
}

/// Descobre o sistema operacional de um agente (sessão viva ou cadastro).
pub(crate) async fn agent_os(ctx: &AppContext, agent_id: i64) -> Option<String> {
    let hub = AgentHub::from_context(ctx).ok();
    if let Some(os) = hub
        .as_ref()
        .and_then(|hub| hub.get(agent_id))
        .map(|session| session.hello.os.trim().to_ascii_lowercase())
        .filter(|os| !os.is_empty())
    {
        return Some(os);
    }
    find_agent(&ctx.db, agent_id)
        .await
        .ok()
        .and_then(|probe| identity::host_info(&probe).os)
        .map(|os| os.trim().to_ascii_lowercase())
        .filter(|os| !os.is_empty())
}

/// Cria o pool depois de repetir a conferência da tela (agente, GitHub,
/// repositório público). O termo aceito fica gravado com quem aceitou.
///
/// # Errors
///
/// `Validation` (campo, permissão do app, conferência, termo); `404` da
/// conexão ou do agente; `409` com nome repetido.
pub async fn create_checked(
    ctx: &AppContext,
    input: &RunnerPoolInput,
    author: &str,
) -> AppResult<ci_runner_pools::Model> {
    let host_os = if input.runtime.is_none() {
        agent_os(ctx, input.agent_id).await
    } else {
        None
    };
    let draft = Draft::validate_for_os(input, host_os.as_deref())?;
    runners_connection(&ctx.db, draft.connection_id).await?;
    find_agent(&ctx.db, draft.agent_id).await?;
    let report = readiness::evaluate(ctx, &draft, input.acknowledge_public).await;
    if draft.runtime == RunnerRuntime::Native && report.repository_public {
        return Err(AppError::validation(NATIVE_PUBLIC_REPO_ERROR));
    }
    refuse_unless_ready(&report, input.acknowledge_public)?;
    let ack = report.repository_public.then(|| PublicAck {
        by: author.to_string(),
        at: chrono::Utc::now(),
    });
    create(
        &ctx.db,
        &draft,
        report.repository_public,
        ack.as_ref(),
        Some(author),
    )
    .await
}

/// Passa o repositório a exigir aprovação de todo PR de fork (o botão da
/// conferência).
///
/// # Errors
///
/// `Validation` (repositório, permissão do app); `404`; GitHub.
pub async fn require_fork_approval<C: ConnectionTrait>(
    db: &C,
    connection_id: i64,
    repository: &str,
) -> AppResult<String> {
    let repository = validate_repository(Some(repository))?;
    let connection = runners_connection(db, connection_id).await?;
    let client = access::runners_client(&connection, &repository).await?;
    github::require_fork_approval(&client, &repository).await?;
    Ok(repository)
}

pub(crate) async fn agents(ctx: &AppContext) -> AppResult<HashMap<i64, PoolAgent>> {
    let hub = AgentHub::from_context(ctx).ok();
    Ok(identity::list(&ctx.db)
        .await?
        .into_iter()
        .map(|probe| {
            let info = identity::host_info(&probe);
            let session = hub.as_ref().and_then(|hub| hub.get(probe.id));
            let online = session.is_some();
            let os = session
                .as_ref()
                .map(|s| s.hello.os.trim().to_ascii_lowercase())
                .filter(|value| !value.is_empty())
                .or_else(|| {
                    info.os
                        .map(|value| value.trim().to_ascii_lowercase())
                        .filter(|value| !value.is_empty())
                });
            let docker_available = session
                .as_ref()
                .map_or(info.docker.available, |s| s.hello.docker.available);
            let allows_runner = session.as_ref().map_or_else(
                || info.policy.contains(&Permission::Runner),
                |s| s.allows(Permission::Runner),
            );
            let allows_runner_native = session.as_ref().map_or_else(
                || info.policy.contains(&Permission::RunnerNative),
                |s| s.allows(Permission::RunnerNative),
            );
            let is_windows = is_windows_os(os.as_deref());
            let supports_native = is_windows || allows_runner_native;
            let supports_docker = if is_windows {
                docker_available && allows_runner
            } else {
                docker_available || allows_runner
            };
            (
                probe.id,
                PoolAgent {
                    name: probe.name,
                    online,
                    os,
                    supports_docker,
                    supports_native,
                    tools: Vec::new(),
                },
            )
        })
        .collect())
}

async fn queued_counts_by_pool<C: ConnectionTrait>(
    db: &C,
    pool_ids: &[i64],
    now: chrono::DateTime<chrono::Utc>,
) -> AppResult<HashMap<i64, u64>> {
    if pool_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let now_tz: sea_orm::prelude::DateTimeWithTimeZone = now.into();
    let rows = ci_runner_demand::Entity::find()
        .filter(ci_runner_demand::Column::PoolId.is_in(pool_ids.iter().copied()))
        .filter(ci_runner_demand::Column::Status.eq(DEMAND_STATUS_QUEUED))
        .filter(ci_runner_demand::Column::ExpiresAt.gt(now_tz))
        .all(db)
        .await?;
    let mut counts: HashMap<i64, u64> = HashMap::new();
    for row in rows {
        *counts.entry(row.pool_id).or_default() += 1;
    }
    Ok(counts)
}

async fn live_runners<C: ConnectionTrait>(
    db: &C,
    pool_ids: &[i64],
) -> AppResult<Vec<ci_runners::Model>> {
    Ok(ci_runners::Entity::find()
        .filter(ci_runners::Column::PoolId.is_in(pool_ids.iter().copied()))
        .filter(ci_runners::Column::Status.is_in(RunnerStatus::LIVE.map(RunnerStatus::as_str)))
        .order_by_asc(ci_runners::Column::Id)
        .all(db)
        .await?)
}

fn hydrate(
    pools: &[ci_runner_pools::Model],
    runners: &[ci_runners::Model],
    agents: &HashMap<i64, PoolAgent>,
    queued: &HashMap<i64, u64>,
) -> Vec<RunnerPoolView> {
    pools
        .iter()
        .map(|pool| {
            let agent = agents.get(&pool.probe_id).cloned().unwrap_or_default();
            let queued_jobs = queued.get(&pool.id).copied().unwrap_or(0);
            RunnerPoolView::new(pool, runners, &agent, queued_jobs)
        })
        .collect()
}

/// Todos os pools, pelo nome, com os runners vivos.
///
/// # Errors
///
/// Banco.
pub async fn views(ctx: &AppContext) -> AppResult<Vec<RunnerPoolView>> {
    let pools = ci_runner_pools::Entity::find()
        .order_by_asc(ci_runner_pools::Column::Name)
        .all(&ctx.db)
        .await?;
    let ids: Vec<i64> = pools.iter().map(|pool| pool.id).collect();
    let runners = live_runners(&ctx.db, &ids).await?;
    let queued = queued_counts_by_pool(&ctx.db, &ids, chrono::Utc::now()).await?;
    Ok(hydrate(&pools, &runners, &agents(ctx).await?, &queued))
}

/// Um pool (o payload do SSE); `None` quando já foi apagado.
///
/// # Errors
///
/// Banco.
pub async fn view(ctx: &AppContext, id: i64) -> AppResult<Option<RunnerPoolView>> {
    let Some(pool) = ci_runner_pools::Entity::find_by_id(id).one(&ctx.db).await? else {
        return Ok(None);
    };
    let runners = live_runners(&ctx.db, &[id]).await?;
    let queued = queued_counts_by_pool(&ctx.db, &[id], chrono::Utc::now()).await?;
    Ok(hydrate(&[pool], &runners, &agents(ctx).await?, &queued).pop())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input() -> RunnerPoolInput {
        RunnerPoolInput {
            name: " monitor-de-rede-central ".into(),
            agent_id: 12,
            connection_id: 3,
            scope: SCOPE_REPOSITORY.into(),
            repository: Some("maxupunk/monitor-de-rede".into()),
            labels: vec!["linux-x64".into(), "self-hosted".into()],
            desired_runners: 1,
            cpus: Some(2.0),
            memory: Some("4G".into()),
            tool_cache: false,
            acknowledge_public: true,
            runtime: None,
            scaling_mode: None,
        }
    }

    #[test]
    fn rascunho_valido_tira_os_rotulos_de_base() {
        let draft = Draft::validate(&input()).expect("válido");
        assert_eq!(draft.name, "monitor-de-rede-central");
        assert_eq!(draft.labels, vec!["linux-x64".to_string()]);
        assert_eq!(draft.limits.memory.as_deref(), Some("4g"));
        assert_eq!(
            full_labels(&draft.labels),
            vec!["self-hosted", "netmonitor", "linux-x64"]
        );
    }

    #[test]
    fn rotulos_invalidos_repetidos_ou_demais() {
        assert!(validate_labels(&["com espaço".into()]).is_err());
        assert!(validate_labels(&["a".repeat(51)]).is_err());
        assert!(validate_labels(&["Linux".into(), "linux".into()]).is_err());
        let many: Vec<String> = (0..11).map(|i| format!("l{i}")).collect();
        assert!(validate_labels(&many).is_err());
        let ten: Vec<String> = (0..10).map(|i| format!("l{i}")).collect();
        assert_eq!(validate_labels(&ten).expect("dez").len(), 10);
    }

    #[test]
    fn quantidade_nome_escopo_e_repositorio() {
        assert!(validate_desired(-1).is_err());
        assert!(validate_desired(33).is_err());
        assert_eq!(validate_desired(32).expect("teto"), 32);
        assert_eq!(validate_desired(0).expect("zero"), 0);
        assert!(validate_name("   ").is_err());
        assert!(validate_name(&"x".repeat(81)).is_err());
        let mut org = input();
        org.scope = "organization".into();
        assert!(Draft::validate(&org).is_err());
        assert!(validate_repository(Some("../x")).is_err());
        assert!(validate_repository(None).is_err());
        assert_eq!(
            validate_repository(Some(" maxupunk/monitor-de-rede.git ")).expect("ok"),
            "maxupunk/monitor-de-rede"
        );
    }

    #[test]
    fn limites_invalidos() {
        assert!(validate_limits(Some(0.0), None).is_err());
        assert!(validate_limits(None, Some("quatro")).is_err());
        let limits = validate_limits(None, Some("  ")).expect("vazio é sem teto");
        assert!(limits.memory.is_none());
    }

    #[test]
    fn criacao_recusa_publico_sem_termo_e_conferencia_com_erro() {
        let ready = RunnerReadinessView {
            can_create: true,
            repository_public: true,
            runtime: "docker".into(),
            host_os: Some("linux".into()),
            tools: Vec::new(),
            is_elevated: None,
            webhook_active: false,
            webhook_settings_url: None,
            checks: Vec::new(),
        };
        let refused = refuse_unless_ready(&ready, false).expect_err("sem termo");
        assert_eq!(
            refused.status(),
            axum::http::StatusCode::UNPROCESSABLE_ENTITY
        );
        assert!(refused.to_string().contains("termo"));
        assert!(refuse_unless_ready(&ready, true).is_ok());

        let failing = RunnerReadinessView {
            can_create: false,
            repository_public: false,
            runtime: "docker".into(),
            host_os: Some("linux".into()),
            tools: Vec::new(),
            is_elevated: None,
            webhook_active: false,
            webhook_settings_url: None,
            checks: vec![crate::views::ci_runners::RunnerReadinessCheck {
                key: "fork_approval".into(),
                status: RunnerCheckStatus::Error,
                title: "PR de fork roda sem aprovação de todos".into(),
                detail: "detalhe".into(),
                action: None,
            }],
        };
        let refused = refuse_unless_ready(&failing, true).expect_err("erro");
        assert!(refused.to_string().contains("PR de fork"));
    }

    #[test]
    fn nativo_windows_recusa_publico_sempre_e_monta_rotulos_e_defaults() {
        let native_public = RunnerReadinessView {
            can_create: true,
            repository_public: true,
            runtime: "native".into(),
            host_os: Some("windows".into()),
            tools: Vec::new(),
            is_elevated: Some(false),
            webhook_active: true,
            webhook_settings_url: None,
            checks: Vec::new(),
        };
        let refused = refuse_unless_ready(&native_public, true).expect_err("nativo público");
        assert_eq!(
            refused.status(),
            axum::http::StatusCode::UNPROCESSABLE_ENTITY
        );
        assert!(refused.to_string().contains("repositórios privados"));

        assert_eq!(
            full_labels_for(
                RunnerRuntime::Native,
                &["Windows".into(), "flutter".into(), "self-hosted".into()]
            ),
            vec!["self-hosted", "netmonitor", "windows", "flutter"]
        );

        let draft = Draft::validate_for_os(&input(), Some("windows")).expect("inferido windows");
        assert_eq!(draft.runtime, RunnerRuntime::Native);
        assert_eq!(draft.scaling_mode, SCALING_ON_DEMAND);

        let mut bad_zero = input();
        bad_zero.desired_runners = 0;
        bad_zero.scaling_mode = Some("on_demand".into());
        assert!(Draft::validate(&bad_zero).is_err());

        let mut bad_runtime = input();
        bad_runtime.runtime = Some("podman".into());
        assert!(Draft::validate(&bad_runtime).is_err());

        let mut bad_mode = input();
        bad_mode.scaling_mode = Some("elastic".into());
        assert!(Draft::validate(&bad_mode).is_err());
    }

    #[tokio::test]
    async fn banco_persiste_nativo_alterna_scaling_mode_e_conta_queued_jobs() {
        use sea_orm::{ConnectOptions, Database};
        use serde_json::json;

        use crate::migrations::{MigratorTrait, TestMigrator};

        let db = Database::connect(
            ConnectOptions::new("sqlite::memory:")
                .max_connections(1)
                .min_connections(1)
                .to_owned(),
        )
        .await
        .expect("sqlite");
        TestMigrator::up(&db, None).await.expect("migrations");
        let mut ctx = loco_rs::tests_cfg::app::get_app_context().await;
        ctx.db = db;

        let win_probe = probes::ActiveModel {
            name: Set("win-build-01".into()),
            token_hash: Set("hash-win".into()),
            status: Set("online".into()),
            configuration: Set(Some(json!({
                "role": "agent",
                "host": {
                    "os": "windows",
                    "arch": "x86_64",
                    "policy": ["read", "runner_native"],
                    "docker": { "available": true },
                    "compose": { "available": false }
                }
            }))),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .expect("probe");

        let conn = deploy_github_connections::ActiveModel {
            account_login: Set("maxupunk".into()),
            account_type: Set("User".into()),
            app_id: Set(9090),
            app_slug: Set("netmonitor-win".into()),
            client_id: Set("Iv1.win".into()),
            private_key_encrypted: Set("pem".into()),
            installation_id: Set(Some(88)),
            can_write: Set(false),
            can_manage_runners: Set(true),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .expect("conn");

        let mut win_input = input();
        win_input.name = "win-flutter".into();
        win_input.agent_id = win_probe.id;
        win_input.connection_id = conn.id;
        win_input.labels = vec!["flutter".into(), "Windows".into()];
        let draft = Draft::validate_for_os(&win_input, Some("windows")).expect("draft");
        assert_eq!(draft.runtime, RunnerRuntime::Native);
        assert_eq!(draft.scaling_mode, SCALING_ON_DEMAND);

        // Recusa criar pool nativo público mesmo diretamente em `create`.
        assert!(create(&ctx.db, &draft, true, None, Some("Max"))
            .await
            .is_err());

        let pool = create(&ctx.db, &draft, false, None, Some("Max"))
            .await
            .expect("pool nativo");
        assert_eq!(pool.runtime, "native");
        assert_eq!(pool.scaling_mode, "on_demand");
        assert_eq!(pool.image, NATIVE_WINDOWS_IMAGE);

        // Demanda queued válida (conta), expirada (não conta) e dispatched (não conta).
        let now = chrono::Utc::now();
        for (job_id, status, expires_at) in [
            (101_i64, "queued", now + chrono::Duration::minutes(30)),
            (102_i64, "queued", now + chrono::Duration::minutes(45)),
            (103_i64, "queued", now - chrono::Duration::minutes(5)),
            (104_i64, "dispatched", now + chrono::Duration::minutes(30)),
        ] {
            ci_runner_demand::ActiveModel {
                pool_id: Set(pool.id),
                github_job_id: Set(job_id),
                job_name: Set(Some(format!("job-{job_id}"))),
                labels: Set("[\"self-hosted\",\"windows\"]".into()),
                status: Set(status.into()),
                received_at: Set(now.into()),
                expires_at: Set(expires_at.into()),
                ..Default::default()
            }
            .insert(&ctx.db)
            .await
            .expect("demand");
        }

        let pool_view = view(&ctx, pool.id).await.expect("view").expect("exists");
        assert_eq!(pool_view.runtime, "native");
        assert_eq!(pool_view.scaling_mode, "on_demand");
        assert_eq!(pool_view.queued_jobs, 2);
        assert_eq!(pool_view.host_os.as_deref(), Some("windows"));
        assert_eq!(
            pool_view.full_labels,
            vec!["self-hosted", "netmonitor", "windows", "flutter"]
        );
        assert_eq!(
            pool_view.workflow_snippet,
            "runs-on: [self-hosted, windows, netmonitor, flutter]"
        );

        let host_view = hosts::view(&ctx, win_probe.id)
            .await
            .expect("host")
            .expect("exists");
        assert_eq!(host_view.os.as_deref(), Some("windows"));
        assert!(host_view.supports_native);
        assert!(
            !host_view.supports_docker,
            "Windows sem permissão runner não anuncia Docker"
        );

        // Alterna para fixed e depois de volta para on_demand.
        let fixed = update(
            &ctx.db,
            pool.id,
            &RunnerPoolPatch {
                scaling_mode: Some("fixed".into()),
                desired_runners: Some(0),
                ..Default::default()
            },
        )
        .await
        .expect("fixed");
        assert_eq!(fixed.scaling_mode, "fixed");
        assert_eq!(fixed.desired_runners, 0);

        // Voltar para on_demand com desired=0 é recusado; com desired=1 funciona.
        assert!(update(
            &ctx.db,
            pool.id,
            &RunnerPoolPatch {
                scaling_mode: Some("on_demand".into()),
                ..Default::default()
            },
        )
        .await
        .is_err());

        let back = update(
            &ctx.db,
            pool.id,
            &RunnerPoolPatch {
                scaling_mode: Some("on_demand".into()),
                desired_runners: Some(2),
                ..Default::default()
            },
        )
        .await
        .expect("on_demand");
        assert_eq!(back.scaling_mode, "on_demand");
        assert_eq!(back.desired_runners, 2);
    }
}
