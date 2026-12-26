//! Escala sob demanda via webhook `workflow_job` e fila justa FIFO (ADR 034).
//!
//! * Reutiliza a verificação HMAC `X-Hub-Signature-256` de
//!   [`crate::deploys::builds::push`] (checada antes de ler o corpo).
//! * Nunca grava demanda de repositório público para pool `native` (3ª camada
//!   de defesa em profundidade do ADR 034 §4).
//! * Todas as gravações usam [`begin_write`] (SQLite e PostgreSQL 18).
//! * Funções puras de rótulos, casamento e alocação FIFO aceitam `now`
//!   explicitamente (ADR 028).

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Duration, Utc};
use loco_rs::app::AppContext;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, QueryOrder,
    QuerySelect, Set, SqlErr, TransactionSession, TransactionTrait,
};
use serde::Deserialize;

use agent_protocol::docker::ci_runners::RunnerRuntime;
use netmonitor_core::{
    agents::{hub::AgentHub, identity},
    models::{ci_runner_demand, ci_runner_pools, deploy_github_connections, probes},
    shared::{
        errors::{AppError, AppResult},
        transaction::begin_write,
    },
};

use super::{events, pools, supervisor::RunnerSupervisor, PoolStatus};
use crate::deploys::builds::push::PushResponse;

/// Tempo de vida máximo de uma demanda enfileirada (60 minutos).
pub const DEMAND_TTL_SECS: i64 = 60 * 60;

/// Modo de escalonamento fixo (padrão do ADR 029).
pub const SCALING_FIXED: &str = "fixed";
/// Modo de escalonamento sob demanda via webhook `workflow_job` (ADR 034).
pub const SCALING_ON_DEMAND: &str = "on_demand";

/// Demanda recebida aguardando um runner ser iniciado.
pub const DEMAND_QUEUED: &str = "queued";
/// Demanda já assumida por um runner iniciado ou em execução.
pub const DEMAND_DISPATCHED: &str = "dispatched";
/// Job encerrado no GitHub Actions.
pub const DEMAND_COMPLETED: &str = "completed";
/// Demanda expirada por atingir o TTL sem ser atendida.
pub const DEMAND_EXPIRED: &str = "expired";

/// Comprimento máximo da coluna `ci_runner_demand.job_name`.
const MAX_JOB_NAME_LEN: usize = 255;

/// Interpreta o runtime gravado no pool (padrão: `Docker`).
#[must_use]
pub fn pool_runtime(pool: &ci_runner_pools::Model) -> RunnerRuntime {
    RunnerRuntime::parse(&pool.runtime).unwrap_or(RunnerRuntime::Docker)
}

/// O pool executa no runtime nativo Windows?
#[must_use]
pub fn is_native_runtime(pool: &ci_runner_pools::Model) -> bool {
    pool_runtime(pool) == RunnerRuntime::Native
}

/// O pool opera sob demanda via webhook `workflow_job`?
#[must_use]
pub fn is_on_demand(pool: &ci_runner_pools::Model) -> bool {
    pool.scaling_mode.eq_ignore_ascii_case(SCALING_ON_DEMAND)
}

/// Rótulos efetivos registrados no GitHub e usados para casar `runs-on`.
///
/// * `"native"`: garante `["self-hosted", "netmonitor", "windows", ...extra]`,
///   sem duplicar rótulos (case-insensitive).
/// * `"docker"` (ou padrão): garante `["self-hosted", "netmonitor", ...extra]`,
///   sem duplicar rótulos (case-insensitive).
#[must_use]
pub fn effective_labels(runtime: &str, extra: &[String]) -> Vec<String> {
    let parsed = RunnerRuntime::parse(runtime).unwrap_or(RunnerRuntime::Docker);
    pools::full_labels_for(parsed, extra)
}

fn push_label_unique(labels: &mut Vec<String>, candidate: &str) {
    if !labels
        .iter()
        .any(|existing| existing.eq_ignore_ascii_case(candidate))
    {
        labels.push(candidate.to_string());
    }
}

/// Rótulos aceitos no casamento de `runs-on`, combinando [`effective_labels`]
/// com os rótulos implícitos que o próprio GitHub Actions atribui a um runner
/// self-hosted de acordo com o SO e a arquitetura do servidor.
///
/// * `RunnerRuntime::Native`: garante `"windows"` e a arquitetura (`"arm64"`
///   para `"aarch64"`/`"arm64"`, caso contrário `"x64"`).
/// * `RunnerRuntime::Docker`: garante `"linux"` e a arquitetura quando
///   conhecida (`"x64"` para `"x86_64"`/`"amd64"`, `"arm64"` para
///   `"aarch64"`/`"arm64"`).
///
/// Jamais inclui rótulos de runners hospedados pelo GitHub (`ubuntu-latest`,
/// `windows-latest`).
#[must_use]
pub fn matchable_labels(runtime: &str, host_arch: Option<&str>, extra: &[String]) -> Vec<String> {
    let parsed = RunnerRuntime::parse(runtime).unwrap_or(RunnerRuntime::Docker);
    let mut labels = effective_labels(runtime, extra);
    let arch = host_arch
        .map(|value| value.trim().to_ascii_lowercase())
        .filter(|value| !value.is_empty());

    match parsed {
        RunnerRuntime::Native => {
            push_label_unique(&mut labels, pools::WINDOWS_LABEL);
            let arch_label = match arch.as_deref() {
                Some("aarch64" | "arm64") => "arm64",
                _ => "x64",
            };
            push_label_unique(&mut labels, arch_label);
        }
        RunnerRuntime::Docker => {
            push_label_unique(&mut labels, "linux");
            match arch.as_deref() {
                Some("x86_64" | "amd64") => push_label_unique(&mut labels, "x64"),
                Some("aarch64" | "arm64") => push_label_unique(&mut labels, "arm64"),
                _ => {}
            }
        }
    }
    labels
}

/// Semântica exata de casamento de `runs-on` do GitHub Actions:
/// retorna `true` somente se `job_labels` não for vazio e **todo** rótulo
/// pedido em `job_labels` existir em `pool_labels` (case-insensitive).
#[must_use]
pub fn labels_match(job_labels: &[String], pool_labels: &[String]) -> bool {
    if job_labels.is_empty() {
        return false;
    }
    job_labels.iter().all(|wanted| {
        let wanted = wanted.trim();
        !wanted.is_empty()
            && pool_labels
                .iter()
                .any(|offered| offered.trim().eq_ignore_ascii_case(wanted))
    })
}

/// Entrada leve de demanda enfileirada para distribuição FIFO justa por servidor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueuedDemandSlot {
    pub demand_id: i64,
    pub pool_id: i64,
    pub received_at: DateTime<Utc>,
}

/// Distribui o orçamento restante de um servidor (`host_budget`) entre pools
/// `on_demand` em ordem estrita FIFO por `(received_at, demand_id)`,
/// respeitando o teto disponível de cada pool (`pool_caps`).
#[must_use]
pub fn allocate_fifo_slots(
    demands: &[QueuedDemandSlot],
    pool_caps: &HashMap<i64, usize>,
    host_budget: usize,
) -> HashMap<i64, usize> {
    if host_budget == 0 || demands.is_empty() || pool_caps.is_empty() {
        return HashMap::new();
    }
    let mut ordered: Vec<&QueuedDemandSlot> = demands.iter().collect();
    ordered.sort_by_key(|slot| (slot.received_at, slot.demand_id));

    let mut allocated: HashMap<i64, usize> = HashMap::new();
    let mut remaining = host_budget;
    for slot in ordered {
        if remaining == 0 {
            break;
        }
        let cap = pool_caps.get(&slot.pool_id).copied().unwrap_or(0);
        let used = allocated.get(&slot.pool_id).copied().unwrap_or(0);
        if used < cap {
            *allocated.entry(slot.pool_id).or_default() += 1;
            remaining -= 1;
        }
    }
    allocated
}

#[derive(Debug, Deserialize)]
struct WorkflowJobPayload {
    action: String,
    workflow_job: WorkflowJobInfo,
    repository: WorkflowJobRepository,
}

#[derive(Debug, Deserialize)]
struct WorkflowJobInfo {
    id: i64,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    labels: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct WorkflowJobRepository {
    full_name: String,
    /// Fail-closed: ausência de `private` é tratada como público.
    #[serde(default)]
    private: bool,
}

fn response(message: impl Into<String>) -> PushResponse {
    PushResponse {
        message: message.into(),
        builds: Vec::new(),
    }
}

fn truncate_job_name(raw: &str) -> String {
    raw.chars().take(MAX_JOB_NAME_LEN).collect()
}

/// Trata um webhook `workflow_job` do GitHub App (assinatura HMAC já validada
/// pelo chamador antes da leitura do corpo).
///
/// # Errors
///
/// `Validation` com JSON malformado; banco.
pub async fn handle_webhook(
    ctx: &AppContext,
    connection: &deploy_github_connections::Model,
    delivery: Option<&str>,
    body: &[u8],
) -> AppResult<PushResponse> {
    handle_webhook_at(ctx, connection, delivery, body, Utc::now()).await
}

async fn handle_webhook_at(
    ctx: &AppContext,
    connection: &deploy_github_connections::Model,
    delivery: Option<&str>,
    body: &[u8],
    now: DateTime<Utc>,
) -> AppResult<PushResponse> {
    let payload: WorkflowJobPayload = serde_json::from_slice(body).map_err(|error| {
        AppError::validation(format!("Aviso de workflow_job inválido: {error}"))
    })?;

    touch_last_workflow_job_at(&ctx.db, connection.id, now).await?;

    match payload.action.as_str() {
        "queued" => handle_queued(ctx, connection.id, delivery, &payload, now).await,
        "in_progress" => handle_in_progress(ctx, &payload).await,
        "completed" => handle_completed(ctx, &payload).await,
        other => Ok(response(format!("Ação workflow_job '{other}' ignorada"))),
    }
}

async fn touch_last_workflow_job_at<C: ConnectionTrait + TransactionTrait>(
    db: &C,
    connection_id: i64,
    now: DateTime<Utc>,
) -> AppResult<()> {
    let txn = begin_write(db).await?;
    if let Some(row) = deploy_github_connections::Entity::find_by_id(connection_id)
        .lock_exclusive()
        .one(&txn)
        .await?
    {
        let mut active: deploy_github_connections::ActiveModel = row.into();
        active.last_workflow_job_at = Set(Some(now.into()));
        active.update(&txn).await?;
    }
    txn.commit().await?;
    Ok(())
}

enum EnqueueOutcome {
    Inserted,
    Duplicate,
}

async fn handle_queued(
    ctx: &AppContext,
    connection_id: i64,
    delivery: Option<&str>,
    payload: &WorkflowJobPayload,
    now: DateTime<Utc>,
) -> AppResult<PushResponse> {
    let candidates = ci_runner_pools::Entity::find()
        .filter(ci_runner_pools::Column::GithubConnectionId.eq(connection_id))
        .filter(ci_runner_pools::Column::Enabled.eq(true))
        .filter(ci_runner_pools::Column::Status.ne(PoolStatus::Removing.as_str()))
        .filter(ci_runner_pools::Column::ScalingMode.eq(SCALING_ON_DEMAND))
        .order_by_asc(ci_runner_pools::Column::Id)
        .all(&ctx.db)
        .await?;

    let probe_ids: Vec<i64> = candidates
        .iter()
        .map(|pool| pool.probe_id)
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let probes_by_id: HashMap<i64, probes::Model> = if probe_ids.is_empty() {
        HashMap::new()
    } else {
        probes::Entity::find()
            .filter(probes::Column::Id.is_in(probe_ids))
            .all(&ctx.db)
            .await?
            .into_iter()
            .map(|probe| (probe.id, probe))
            .collect()
    };
    let hub = AgentHub::from_context(ctx).ok();

    let mut best_match: Option<((bool, bool, i64), ci_runner_pools::Model)> = None;
    let mut refused_public_native = false;

    for pool in candidates {
        let repo_matches = pool
            .repository
            .as_deref()
            .is_some_and(|repo| repo.eq_ignore_ascii_case(&payload.repository.full_name));
        if !repo_matches {
            continue;
        }
        let session = hub.as_ref().and_then(|hub| hub.get(pool.probe_id));
        let host_arch = probes_by_id
            .get(&pool.probe_id)
            .and_then(|probe| identity::host_info(probe).arch)
            .filter(|arch| !arch.trim().is_empty())
            .or_else(|| {
                session
                    .as_ref()
                    .map(|active| active.hello.arch.trim().to_string())
                    .filter(|arch| !arch.is_empty())
            });
        let offered = matchable_labels(
            &pool.runtime,
            host_arch.as_deref(),
            &pools::stored_labels(&pool),
        );
        if !labels_match(&payload.workflow_job.labels, &offered) {
            continue;
        }
        // 3ª camada de defesa (ADR 034 §4): jamais enfileirar demanda de
        // repositório público em host Windows nativo.
        if is_native_runtime(&pool) && !payload.repository.private {
            tracing::warn!(
                pool_id = pool.id,
                pool_name = %pool.name,
                repository = %payload.repository.full_name,
                github_job_id = payload.workflow_job.id,
                delivery = ?delivery,
                "demanda workflow_job de repositório público recusada para pool nativo"
            );
            refused_public_native = true;
            continue;
        }
        let priority = (
            session.is_none(),
            pool.status == PoolStatus::Error.as_str(),
            pool.id,
        );
        if best_match
            .as_ref()
            .is_none_or(|(best_priority, _)| priority < *best_priority)
        {
            best_match = Some((priority, pool));
        }
    }

    let Some((_, pool)) = best_match else {
        return Ok(response(if refused_public_native {
            "Demanda recusada: repositórios públicos não podem usar runners nativos"
        } else {
            "Nenhum pool sob demanda corresponde a este job"
        }));
    };

    let outcome = insert_demand_idempotent(&ctx.db, pool.id, &payload.workflow_job, now).await?;
    RunnerSupervisor::from_context(ctx).nudge(pool.id);
    events::publish_demand_wake(ctx, Some(pool.id), Some(pool.probe_id));
    events::publish_pool(ctx, pool.id).await;

    let message = match outcome {
        EnqueueOutcome::Inserted => format!(
            "Demanda do job {} enfileirada para o pool '{}'",
            payload.workflow_job.id, pool.name
        ),
        EnqueueOutcome::Duplicate => format!(
            "Demanda do job {} já estava registrada para o pool '{}'",
            payload.workflow_job.id, pool.name
        ),
    };
    Ok(response(message))
}

async fn insert_demand_idempotent<C: ConnectionTrait + TransactionTrait>(
    db: &C,
    pool_id: i64,
    job: &WorkflowJobInfo,
    now: DateTime<Utc>,
) -> AppResult<EnqueueOutcome> {
    let labels_json = serde_json::to_string(&job.labels)
        .map_err(|error| AppError::Internal(anyhow::anyhow!("rótulos da demanda: {error}")))?;
    let job_name = job.name.as_deref().map(truncate_job_name);
    let expires_at = now + Duration::seconds(DEMAND_TTL_SECS);

    let txn = begin_write(db).await?;
    let existing = ci_runner_demand::Entity::find()
        .filter(ci_runner_demand::Column::GithubJobId.eq(job.id))
        .one(&txn)
        .await?;
    if existing.is_some() {
        return Ok(EnqueueOutcome::Duplicate);
    }

    let inserted = ci_runner_demand::ActiveModel {
        pool_id: Set(pool_id),
        github_job_id: Set(job.id),
        job_name: Set(job_name),
        labels: Set(labels_json),
        status: Set(DEMAND_QUEUED.to_string()),
        received_at: Set(now.into()),
        expires_at: Set(expires_at.into()),
        created_at: Set(now.into()),
        updated_at: Set(now.into()),
        ..Default::default()
    }
    .insert(&txn)
    .await;

    match inserted {
        Ok(_) => {
            txn.commit().await?;
            Ok(EnqueueOutcome::Inserted)
        }
        Err(error) if matches!(error.sql_err(), Some(SqlErr::UniqueConstraintViolation(_))) => {
            Ok(EnqueueOutcome::Duplicate)
        }
        Err(error) => Err(error.into()),
    }
}

async fn handle_in_progress(
    ctx: &AppContext,
    payload: &WorkflowJobPayload,
) -> AppResult<PushResponse> {
    let job_id = payload.workflow_job.id;
    let txn = begin_write(&ctx.db).await?;
    let existing = ci_runner_demand::Entity::find()
        .filter(ci_runner_demand::Column::GithubJobId.eq(job_id))
        .lock_exclusive()
        .one(&txn)
        .await?;
    let mut updated_pool = None;
    if let Some(row) = existing {
        if row.status == DEMAND_QUEUED {
            let pool_id = row.pool_id;
            let mut active: ci_runner_demand::ActiveModel = row.into();
            active.status = Set(DEMAND_DISPATCHED.to_string());
            active.update(&txn).await?;
            updated_pool = Some(pool_id);
        }
    }
    txn.commit().await?;

    if let Some(pool_id) = updated_pool {
        events::publish_pool(ctx, pool_id).await;
        return Ok(response(format!(
            "Demanda do job {job_id} marcada como em andamento"
        )));
    }
    Ok(response(format!(
        "Job {job_id} em andamento (sem demanda pendente para atualizar)"
    )))
}

async fn handle_completed(
    ctx: &AppContext,
    payload: &WorkflowJobPayload,
) -> AppResult<PushResponse> {
    let job_id = payload.workflow_job.id;
    let txn = begin_write(&ctx.db).await?;
    let existing = ci_runner_demand::Entity::find()
        .filter(ci_runner_demand::Column::GithubJobId.eq(job_id))
        .lock_exclusive()
        .one(&txn)
        .await?;
    let mut completed_pool = None;
    if let Some(row) = existing {
        let pool_id = row.pool_id;
        if row.status != DEMAND_COMPLETED {
            let mut active: ci_runner_demand::ActiveModel = row.into();
            active.status = Set(DEMAND_COMPLETED.to_string());
            active.update(&txn).await?;
        }
        completed_pool = Some(pool_id);
    }
    txn.commit().await?;

    let Some(pool_id) = completed_pool else {
        return Ok(response(format!(
            "Job {job_id} concluído (sem demanda registrada)"
        )));
    };

    let supervisor = RunnerSupervisor::from_context(ctx);
    let probe_id = ci_runner_pools::Entity::find_by_id(pool_id)
        .one(&ctx.db)
        .await?
        .map(|pool| pool.probe_id);
    if let Some(probe_id) = probe_id {
        let sibling_ids: Vec<i64> = ci_runner_pools::Entity::find()
            .filter(ci_runner_pools::Column::ProbeId.eq(probe_id))
            .all(&ctx.db)
            .await?
            .into_iter()
            .map(|pool| pool.id)
            .collect();
        if sibling_ids.is_empty() {
            supervisor.nudge_all();
        } else {
            for sibling_id in sibling_ids {
                supervisor.nudge(sibling_id);
            }
        }
        events::publish_demand_wake(ctx, Some(pool_id), Some(probe_id));
    } else {
        supervisor.nudge_all();
        events::publish_demand_wake(ctx, None, None);
    }
    events::publish_pool(ctx, pool_id).await;

    Ok(response(format!(
        "Demanda do job {job_id} concluída e fila do servidor notificada"
    )))
}

/// Marca como `"expired"` todas as demandas ainda em `"queued"` cujo
/// `expires_at <= now`. Retorna os `pool_id`s afetados (sem repetição).
///
/// # Errors
///
/// Banco.
pub async fn expire_stale<C: ConnectionTrait + TransactionTrait>(
    db: &C,
    now: DateTime<Utc>,
) -> AppResult<Vec<i64>> {
    let txn = begin_write(db).await?;
    let stale = ci_runner_demand::Entity::find()
        .filter(ci_runner_demand::Column::Status.eq(DEMAND_QUEUED))
        .filter(ci_runner_demand::Column::ExpiresAt.lte(now))
        .all(&txn)
        .await?;
    if stale.is_empty() {
        return Ok(Vec::new());
    }
    let mut touched = HashSet::new();
    for row in stale {
        touched.insert(row.pool_id);
        let mut active: ci_runner_demand::ActiveModel = row.into();
        active.status = Set(DEMAND_EXPIRED.to_string());
        active.update(&txn).await?;
    }
    txn.commit().await?;
    let mut pool_ids: Vec<i64> = touched.into_iter().collect();
    pool_ids.sort_unstable();
    Ok(pool_ids)
}

/// Conta demandas ativas (`status = "queued"` e `expires_at > now`) por pool.
///
/// # Errors
///
/// Banco.
pub async fn queued_counts_by_pool<C: ConnectionTrait>(
    db: &C,
    pool_ids: &[i64],
    now: DateTime<Utc>,
) -> AppResult<HashMap<i64, usize>> {
    let slots = list_queued_slots(db, pool_ids, now).await?;
    let mut counts: HashMap<i64, usize> = HashMap::new();
    for slot in slots {
        *counts.entry(slot.pool_id).or_default() += 1;
    }
    Ok(counts)
}

/// Lista demandas ativas (`status = "queued"` e `expires_at > now`) dos pools
/// pedidos, em ordem estrita FIFO `(received_at ASC, id ASC)`.
///
/// # Errors
///
/// Banco.
pub async fn list_queued_slots<C: ConnectionTrait>(
    db: &C,
    pool_ids: &[i64],
    now: DateTime<Utc>,
) -> AppResult<Vec<QueuedDemandSlot>> {
    if pool_ids.is_empty() {
        return Ok(Vec::new());
    }
    let rows = ci_runner_demand::Entity::find()
        .filter(ci_runner_demand::Column::PoolId.is_in(pool_ids.iter().copied()))
        .filter(ci_runner_demand::Column::Status.eq(DEMAND_QUEUED))
        .filter(ci_runner_demand::Column::ExpiresAt.gt(now))
        .order_by_asc(ci_runner_demand::Column::ReceivedAt)
        .order_by_asc(ci_runner_demand::Column::Id)
        .all(db)
        .await?;
    Ok(rows
        .into_iter()
        .map(|row| QueuedDemandSlot {
            demand_id: row.id,
            pool_id: row.pool_id,
            received_at: row.received_at.with_timezone(&Utc),
        })
        .collect())
}

/// Consome a demanda `"queued"` mais antiga (ainda não expirada) de `pool_id`,
/// marcando-a como `"dispatched"`.
///
/// # Errors
///
/// Banco.
pub async fn claim_oldest_queued<C: ConnectionTrait + TransactionTrait>(
    db: &C,
    pool_id: i64,
    now: DateTime<Utc>,
) -> AppResult<Option<ci_runner_demand::Model>> {
    let txn = begin_write(db).await?;
    let oldest = ci_runner_demand::Entity::find()
        .filter(ci_runner_demand::Column::PoolId.eq(pool_id))
        .filter(ci_runner_demand::Column::Status.eq(DEMAND_QUEUED))
        .filter(ci_runner_demand::Column::ExpiresAt.gt(now))
        .order_by_asc(ci_runner_demand::Column::ReceivedAt)
        .order_by_asc(ci_runner_demand::Column::Id)
        .lock_exclusive()
        .one(&txn)
        .await?;
    let Some(row) = oldest else {
        return Ok(None);
    };
    let mut active: ci_runner_demand::ActiveModel = row.into();
    active.status = Set(DEMAND_DISPATCHED.to_string());
    let updated = active.update(&txn).await?;
    txn.commit().await?;
    Ok(Some(updated))
}

/// Devolve uma demanda `"dispatched"` para `"queued"` caso a subida do runner
/// tenha falhado antes de iniciar e o TTL ainda não tenha vencido.
///
/// # Errors
///
/// Banco.
pub async fn release_dispatched_demand<C: ConnectionTrait + TransactionTrait>(
    db: &C,
    demand_id: i64,
    now: DateTime<Utc>,
) -> AppResult<bool> {
    let txn = begin_write(db).await?;
    let Some(row) = ci_runner_demand::Entity::find_by_id(demand_id)
        .lock_exclusive()
        .one(&txn)
        .await?
    else {
        return Ok(false);
    };
    if row.status != DEMAND_DISPATCHED || row.expires_at.with_timezone(&Utc) <= now {
        return Ok(false);
    }
    let mut active: ci_runner_demand::ActiveModel = row.into();
    active.status = Set(DEMAND_QUEUED.to_string());
    active.update(&txn).await?;
    txn.commit().await?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use agent_protocol::policy::Permission;
    use chrono::TimeZone;
    use sea_orm::{ConnectOptions, Database};
    use serde_json::json;
    use tokio::sync::mpsc;

    use netmonitor_core::{
        agents::{
            hub::AgentHub,
            session::{testing::hello, AgentSession},
        },
        events::EventBus,
        models::probes,
    };

    use super::*;
    use crate::migrations::{MigratorTrait, TestMigrator};

    fn at(secs: i64) -> DateTime<Utc> {
        Utc.timestamp_opt(1_765_000_000 + secs, 0)
            .single()
            .expect("timestamp")
    }

    async fn test_ctx() -> AppContext {
        let options = ConnectOptions::new("sqlite::memory:")
            .max_connections(1)
            .min_connections(1)
            .to_owned();
        let db = Database::connect(options).await.expect("sqlite");
        TestMigrator::up(&db, None).await.expect("migrations");
        let mut ctx = loco_rs::tests_cfg::app::get_app_context().await;
        ctx.db = db;
        ctx.shared_store.insert(EventBus::create());
        AgentHub::install(&ctx);
        ctx
    }

    async fn insert_env(
        ctx: &AppContext,
        runtime: &str,
        scaling_mode: &str,
        labels: &str,
    ) -> (deploy_github_connections::Model, ci_runner_pools::Model) {
        let agent = probes::ActiveModel {
            name: Set("win-vm".into()),
            token_hash: Set("hash".into()),
            status: Set("online".into()),
            configuration: Set(Some(json!({ "role": "agent" }))),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .expect("agente");
        let connection = deploy_github_connections::ActiveModel {
            account_login: Set("dono".into()),
            account_type: Set("User".into()),
            app_id: Set(10),
            app_slug: Set("netmonitor-ci".into()),
            client_id: Set("Iv1.abc".into()),
            private_key_encrypted: Set("ilegivel".into()),
            installation_id: Set(Some(7)),
            can_write: Set(false),
            can_manage_runners: Set(true),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .expect("conexão");
        let pool = ci_runner_pools::ActiveModel {
            name: Set("win-pool".into()),
            probe_id: Set(agent.id),
            github_connection_id: Set(connection.id),
            scope: Set("repository".into()),
            repository: Set(Some("dono/app-desktop".into())),
            labels: Set(labels.into()),
            desired_runners: Set(1),
            image: Set("ghcr.io/actions/actions-runner:2.338.2".into()),
            tool_cache: Set(false),
            public_repository: Set(false),
            enabled: Set(true),
            status: Set(PoolStatus::Healthy.as_str().into()),
            failures: Set(0),
            runtime: Set(runtime.into()),
            scaling_mode: Set(scaling_mode.into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .expect("pool");
        (connection, pool)
    }

    #[test]
    fn effective_labels_garante_base_sem_duplicar() {
        assert_eq!(
            effective_labels(
                "native",
                &[
                    "WINDOWS".into(),
                    "flutter".into(),
                    "Self-Hosted".into(),
                    "netmonitor".into(),
                    "Flutter".into(),
                    "  ".into(),
                ]
            ),
            vec!["self-hosted", "netmonitor", "windows", "flutter"]
        );
        assert_eq!(
            effective_labels("docker", &["linux-x64".into(), "netmonitor".into()]),
            vec!["self-hosted", "netmonitor", "linux-x64"]
        );
    }

    #[test]
    fn labels_match_segue_semantica_do_github_actions() {
        let pool_win = effective_labels("native", &["flutter".into()]);
        assert!(!labels_match(&[], &pool_win));
        assert!(labels_match(
            &["self-hosted".into(), "WINDOWS".into()],
            &pool_win
        ));
        assert!(labels_match(
            &["self-hosted".into(), "netmonitor".into(), "flutter".into()],
            &pool_win
        ));
        assert!(!labels_match(&["windows-latest".into()], &pool_win));
        assert!(!labels_match(
            &["self-hosted".into(), "windows".into(), "gpu".into()],
            &pool_win
        ));
    }

    #[test]
    fn matchable_labels_inclui_rotulos_implicitos_sem_hospedados_github() {
        let native_x64 = matchable_labels("native", Some("x86_64"), &[]);
        assert_eq!(
            native_x64,
            vec!["self-hosted", "netmonitor", "windows", "x64"]
        );
        assert!(labels_match(
            &["self-hosted".into(), "windows".into(), "x64".into()],
            &native_x64
        ));
        assert!(!labels_match(&["windows-latest".into()], &native_x64));
        assert!(!labels_match(&["ubuntu-latest".into()], &native_x64));

        // Sem host_arch conhecido, native assume x64 e não duplica rótulos extras.
        let native_default = matchable_labels("native", None, &["X64".into(), "flutter".into()]);
        assert_eq!(
            native_default,
            vec!["self-hosted", "netmonitor", "windows", "X64", "flutter"]
        );

        let native_arm64 = matchable_labels("native", Some("aarch64"), &[]);
        assert_eq!(
            native_arm64,
            vec!["self-hosted", "netmonitor", "windows", "arm64"]
        );

        let docker_x64 = matchable_labels("docker", Some("x86_64"), &[]);
        assert_eq!(
            docker_x64,
            vec!["self-hosted", "netmonitor", "linux", "x64"]
        );
        assert!(labels_match(
            &[
                "self-hosted".into(),
                "linux".into(),
                "x64".into(),
                "netmonitor".into(),
            ],
            &docker_x64
        ));
        assert!(!labels_match(&["ubuntu-latest".into()], &docker_x64));
        assert!(!labels_match(&["windows-latest".into()], &docker_x64));

        let docker_arm64 = matchable_labels("docker", Some("arm64"), &[]);
        assert_eq!(
            docker_arm64,
            vec!["self-hosted", "netmonitor", "linux", "arm64"]
        );

        let docker_unknown = matchable_labels("docker", None, &[]);
        assert_eq!(docker_unknown, vec!["self-hosted", "netmonitor", "linux"]);
    }

    #[tokio::test]
    async fn webhook_casa_rotulos_implicitos_e_prioriza_pool_online_e_saudavel() {
        let ctx = test_ctx().await;
        let conn = deploy_github_connections::ActiveModel {
            account_login: Set("dono".into()),
            account_type: Set("User".into()),
            app_id: Set(42),
            app_slug: Set("netmonitor-ci".into()),
            client_id: Set("Iv1.xyz".into()),
            private_key_encrypted: Set("ilegivel".into()),
            installation_id: Set(Some(9)),
            can_write: Set(false),
            can_manage_runners: Set(true),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .expect("conexão");

        let insert_agent = |name: &'static str, os: &'static str, arch: &'static str| {
            let db = ctx.db.clone();
            async move {
                probes::ActiveModel {
                    name: Set(name.into()),
                    token_hash: Set("hash".into()),
                    status: Set("online".into()),
                    configuration: Set(Some(json!({
                        "role": "agent",
                        "host": { "os": os, "arch": arch }
                    }))),
                    ..Default::default()
                }
                .insert(&db)
                .await
                .expect("agente")
            }
        };

        let offline_agent = insert_agent("win-offline", "windows", "x86_64").await;
        let error_agent = insert_agent("win-error", "windows", "x86_64").await;
        let healthy_agent = insert_agent("win-healthy", "windows", "x86_64").await;
        let docker_agent = insert_agent("linux-docker", "linux", "x86_64").await;

        let insert_pool =
            |name: &'static str, probe_id: i64, runtime: &'static str, status: PoolStatus| {
                let db = ctx.db.clone();
                let conn_id = conn.id;
                async move {
                    ci_runner_pools::ActiveModel {
                        name: Set(name.into()),
                        probe_id: Set(probe_id),
                        github_connection_id: Set(conn_id),
                        scope: Set("repository".into()),
                        repository: Set(Some("dono/app-desktop".into())),
                        labels: Set("[]".into()),
                        desired_runners: Set(1),
                        image: Set("native-windows".into()),
                        tool_cache: Set(false),
                        public_repository: Set(false),
                        enabled: Set(true),
                        status: Set(status.as_str().into()),
                        failures: Set(0),
                        runtime: Set(runtime.into()),
                        scaling_mode: Set(SCALING_ON_DEMAND.into()),
                        ..Default::default()
                    }
                    .insert(&db)
                    .await
                    .expect("pool")
                }
            };

        // Ordem de ID propositalmente inversa à prioridade:
        // pool_offline (menor ID) < pool_online_error < pool_online_healthy (maior ID).
        let _pool_offline = insert_pool(
            "win-offline-pool",
            offline_agent.id,
            "native",
            PoolStatus::Healthy,
        )
        .await;
        let pool_online_error = insert_pool(
            "win-error-pool",
            error_agent.id,
            "native",
            PoolStatus::Error,
        )
        .await;
        let pool_online_healthy = insert_pool(
            "win-healthy-pool",
            healthy_agent.id,
            "native",
            PoolStatus::Healthy,
        )
        .await;
        let pool_docker = insert_pool(
            "linux-docker-pool",
            docker_agent.id,
            "docker",
            PoolStatus::Healthy,
        )
        .await;

        let hub = AgentHub::from_context(&ctx).expect("hub");
        let mut _receivers = Vec::new();
        for (probe_id, name, perms) in [
            (
                error_agent.id,
                "win-error",
                vec![Permission::Read, Permission::RunnerNative],
            ),
            (
                healthy_agent.id,
                "win-healthy",
                vec![Permission::Read, Permission::RunnerNative],
            ),
            (
                docker_agent.id,
                "linux-docker",
                vec![Permission::Read, Permission::Runner],
            ),
        ] {
            let (tx, rx) = mpsc::channel(4);
            _receivers.push(rx);
            hub.register(Arc::new(AgentSession::new(
                probe_id,
                name,
                hello(perms),
                tx,
            )));
        }

        // Job pedindo rótulos implícitos `[self-hosted, windows, x64]` escolhe o
        // pool com agente online e saudável em vez dos pools de menor ID.
        let win_job = serde_json::to_vec(&json!({
            "action": "queued",
            "workflow_job": {
                "id": 5001,
                "name": "build-win-x64",
                "labels": ["self-hosted", "windows", "x64"]
            },
            "repository": { "full_name": "dono/app-desktop", "private": true }
        }))
        .expect("json");
        let resp = handle_webhook_at(&ctx, &conn, None, &win_job, at(10))
            .await
            .expect("queued win");
        assert!(
            resp.message.contains("win-healthy-pool"),
            "{}",
            resp.message
        );
        let row = ci_runner_demand::Entity::find()
            .filter(ci_runner_demand::Column::GithubJobId.eq(5001))
            .one(&ctx.db)
            .await
            .expect("row")
            .expect("existe");
        assert_eq!(row.pool_id, pool_online_healthy.id);

        // Se o pool saudável ficar offline, online em erro ainda vence o offline saudável.
        let healthy_session = hub.get(healthy_agent.id).expect("sessão saudável");
        hub.unregister(&healthy_session);
        let win_job_2 = serde_json::to_vec(&json!({
            "action": "queued",
            "workflow_job": {
                "id": 5002,
                "name": "build-win-x64-fallback",
                "labels": ["self-hosted", "windows", "x64"]
            },
            "repository": { "full_name": "dono/app-desktop", "private": true }
        }))
        .expect("json");
        let resp_2 = handle_webhook_at(&ctx, &conn, None, &win_job_2, at(20))
            .await
            .expect("queued win 2");
        assert!(
            resp_2.message.contains("win-error-pool"),
            "{}",
            resp_2.message
        );
        let row_2 = ci_runner_demand::Entity::find()
            .filter(ci_runner_demand::Column::GithubJobId.eq(5002))
            .one(&ctx.db)
            .await
            .expect("row")
            .expect("existe");
        assert_eq!(row_2.pool_id, pool_online_error.id);

        // Docker casa com rótulos implícitos `[self-hosted, linux, x64, netmonitor]`.
        let linux_job = serde_json::to_vec(&json!({
            "action": "queued",
            "workflow_job": {
                "id": 5003,
                "name": "build-linux-x64",
                "labels": ["self-hosted", "linux", "x64", "netmonitor"]
            },
            "repository": { "full_name": "dono/app-desktop", "private": true }
        }))
        .expect("json");
        let resp_linux = handle_webhook_at(&ctx, &conn, None, &linux_job, at(30))
            .await
            .expect("queued linux");
        assert!(
            resp_linux.message.contains("linux-docker-pool"),
            "{}",
            resp_linux.message
        );
        let row_linux = ci_runner_demand::Entity::find()
            .filter(ci_runner_demand::Column::GithubJobId.eq(5003))
            .one(&ctx.db)
            .await
            .expect("row")
            .expect("existe");
        assert_eq!(row_linux.pool_id, pool_docker.id);

        // Runners hospedados pelo GitHub continuam recusados.
        for (job_id, hosted_label) in [(5004, "windows-latest"), (5005, "ubuntu-latest")] {
            let hosted_job = serde_json::to_vec(&json!({
                "action": "queued",
                "workflow_job": {
                    "id": job_id,
                    "name": hosted_label,
                    "labels": [hosted_label]
                },
                "repository": { "full_name": "dono/app-desktop", "private": true }
            }))
            .expect("json");
            let resp_hosted = handle_webhook_at(&ctx, &conn, None, &hosted_job, at(40))
                .await
                .expect("hosted");
            assert!(
                resp_hosted.message.contains("Nenhum pool"),
                "{}",
                resp_hosted.message
            );
        }
    }

    #[test]
    fn allocate_fifo_slots_respeita_ordem_de_chegada_e_tetos() {
        let demands = vec![
            QueuedDemandSlot {
                demand_id: 3,
                pool_id: 1,
                received_at: at(30),
            },
            QueuedDemandSlot {
                demand_id: 1,
                pool_id: 4,
                received_at: at(10),
            },
            QueuedDemandSlot {
                demand_id: 2,
                pool_id: 2,
                received_at: at(20),
            },
            QueuedDemandSlot {
                demand_id: 4,
                pool_id: 4,
                received_at: at(25),
            },
        ];
        let caps = HashMap::from([(1, 1), (2, 1), (4, 2)]);

        // 1 vaga: vai estritamente para o mais antigo (pool 4, t=10).
        assert_eq!(
            allocate_fifo_slots(&demands, &caps, 1),
            HashMap::from([(4, 1)])
        );
        // 2 vagas: pool 4 (t=10) e pool 2 (t=20), sem dar 2 para o pool 4 antes do pool 2.
        assert_eq!(
            allocate_fifo_slots(&demands, &caps, 2),
            HashMap::from([(4, 1), (2, 1)])
        );
        // 3 vagas: pool 4 (t=10, t=25) e pool 2 (t=20).
        assert_eq!(
            allocate_fifo_slots(&demands, &caps, 3),
            HashMap::from([(4, 2), (2, 1)])
        );
    }

    #[tokio::test]
    async fn webhook_enfileira_idempotente_transita_e_registra_ultimo_evento() {
        let ctx = test_ctx().await;
        let (conn, pool) = insert_env(&ctx, "native", SCALING_ON_DEMAND, "[\"flutter\"]").await;
        let now = at(100);

        let queued_body = serde_json::to_vec(&json!({
            "action": "queued",
            "workflow_job": {
                "id": 9001,
                "name": "build-windows",
                "labels": ["self-hosted", "netmonitor", "windows", "flutter"]
            },
            "repository": {
                "full_name": "DONO/APP-DESKTOP",
                "private": true
            }
        }))
        .expect("json");

        let first = handle_webhook_at(&ctx, &conn, Some("del-1"), &queued_body, now)
            .await
            .expect("queued");
        assert!(first.builds.is_empty());
        assert!(first.message.contains("enfileirada"));

        // Reentrega do mesmo github_job_id é idempotente.
        let dup = handle_webhook_at(&ctx, &conn, Some("del-1-retry"), &queued_body, at(105))
            .await
            .expect("idempotente");
        assert!(dup.message.contains("já estava"));

        let rows = ci_runner_demand::Entity::find()
            .all(&ctx.db)
            .await
            .expect("rows");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].pool_id, pool.id);
        assert_eq!(rows[0].status, DEMAND_QUEUED);

        // `last_workflow_job_at` gravado na conexão.
        let reloaded_conn = deploy_github_connections::Entity::find_by_id(conn.id)
            .one(&ctx.db)
            .await
            .expect("conn")
            .expect("existe");
        assert_eq!(
            reloaded_conn
                .last_workflow_job_at
                .map(|t| t.with_timezone(&Utc)),
            Some(at(105))
        );

        // `in_progress` marca `dispatched`.
        let progress_body = serde_json::to_vec(&json!({
            "action": "in_progress",
            "workflow_job": { "id": 9001, "name": "build-windows", "labels": [] },
            "repository": { "full_name": "dono/app-desktop", "private": true }
        }))
        .expect("json");
        handle_webhook_at(&ctx, &conn, Some("del-2"), &progress_body, at(120))
            .await
            .expect("in_progress");
        let row = ci_runner_demand::Entity::find_by_id(rows[0].id)
            .one(&ctx.db)
            .await
            .expect("row")
            .expect("existe");
        assert_eq!(row.status, DEMAND_DISPATCHED);

        // `completed` marca `completed`.
        let done_body = serde_json::to_vec(&json!({
            "action": "completed",
            "workflow_job": { "id": 9001, "name": "build-windows", "labels": [] },
            "repository": { "full_name": "dono/app-desktop", "private": true }
        }))
        .expect("json");
        handle_webhook_at(&ctx, &conn, Some("del-3"), &done_body, at(200))
            .await
            .expect("completed");
        let row = ci_runner_demand::Entity::find_by_id(rows[0].id)
            .one(&ctx.db)
            .await
            .expect("row")
            .expect("existe");
        assert_eq!(row.status, DEMAND_COMPLETED);
    }

    #[tokio::test]
    async fn webhook_recusa_repositorio_publico_em_pool_nativo() {
        let ctx = test_ctx().await;
        let (conn, _pool) = insert_env(&ctx, "native", SCALING_ON_DEMAND, "[]").await;

        let body = serde_json::to_vec(&json!({
            "action": "queued",
            "workflow_job": {
                "id": 7777,
                "name": "untrusted-pr",
                "labels": ["self-hosted", "netmonitor", "windows"]
            },
            "repository": {
                "full_name": "dono/app-desktop",
                "private": false
            }
        }))
        .expect("json");

        let resp = handle_webhook_at(&ctx, &conn, Some("del-pub"), &body, at(10))
            .await
            .expect("recusado sem 500");
        assert!(resp.message.contains("recusada"));
        let rows = ci_runner_demand::Entity::find()
            .all(&ctx.db)
            .await
            .expect("rows");
        assert!(
            rows.is_empty(),
            "demanda de repo público jamais pode entrar em pool nativo"
        );
    }

    #[tokio::test]
    async fn expiracao_contagem_claim_e_devolucao_de_demandas() {
        let ctx = test_ctx().await;
        let (conn, pool) = insert_env(&ctx, "docker", SCALING_ON_DEMAND, "[\"linux\"]").await;

        for (id, t) in [(101, 0), (102, 100)] {
            let body = serde_json::to_vec(&json!({
                "action": "queued",
                "workflow_job": {
                    "id": id,
                    "name": format!("job-{id}"),
                    "labels": ["self-hosted", "netmonitor", "linux"]
                },
                "repository": { "full_name": "dono/app-desktop", "private": true }
            }))
            .expect("json");
            handle_webhook_at(&ctx, &conn, None, &body, at(t))
                .await
                .expect("queued");
        }

        let counts = queued_counts_by_pool(&ctx.db, &[pool.id], at(200))
            .await
            .expect("counts");
        assert_eq!(counts.get(&pool.id), Some(&2));

        // Consome o mais antigo (job 101).
        let claimed = claim_oldest_queued(&ctx.db, pool.id, at(200))
            .await
            .expect("claim")
            .expect("existe");
        assert_eq!(claimed.github_job_id, 101);
        assert_eq!(claimed.status, DEMAND_DISPATCHED);

        // Devolve se ainda dentro do TTL.
        assert!(release_dispatched_demand(&ctx.db, claimed.id, at(250))
            .await
            .expect("release"));
        let counts = queued_counts_by_pool(&ctx.db, &[pool.id], at(250))
            .await
            .expect("counts");
        assert_eq!(counts.get(&pool.id), Some(&2));

        // Ao vencer o TTL do primeiro (t=0 + 3600), expira só ele.
        let expired_pools = expire_stale(&ctx.db, at(DEMAND_TTL_SECS))
            .await
            .expect("expire");
        assert_eq!(expired_pools, vec![pool.id]);
        let counts = queued_counts_by_pool(&ctx.db, &[pool.id], at(DEMAND_TTL_SECS))
            .await
            .expect("counts");
        assert_eq!(counts.get(&pool.id), Some(&1));

        // Próximo claim pega o 102.
        let next = claim_oldest_queued(&ctx.db, pool.id, at(DEMAND_TTL_SECS))
            .await
            .expect("claim")
            .expect("existe");
        assert_eq!(next.github_job_id, 102);
    }
}
