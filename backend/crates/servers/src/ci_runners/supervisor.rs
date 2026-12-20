//! Supervisor dos runners do GitHub (ADR 029): reconcilia os pools no líder.
//!
//! * Estado do processo fica em [`RunnerSupervisor`] (`Clone` + `Arc`, no
//!   `shared_store`, sem `static` de domínio — ADR 028).
//! * Roda uma vez no líder da função `Background` via `spawn_while_leader`
//!   (ADR 025). Ao perder a liderança, o token de cancelamento para os
//!   `RunnerWait` sem matar os containers no agente.
//! * Acorda em: `nudge(pool_id)`, encerramento de `RunnerWait`, evento
//!   `probe:status` (agente conectou/desconectou) e relógio de segurança de
//!   30 s no backend.
//! * A configuração JIT nunca é gravada em banco, logada nem publicada no SSE.

use std::{
    collections::{HashMap, HashSet},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use chrono::{DateTime, Utc};
use loco_rs::app::AppContext;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, QuerySelect, Set,
};
use tokio::sync::{broadcast, mpsc, Notify};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use agent_protocol::{
    docker::{
        ci_runners::{RunnerChunk, RunnerContainer, RunnerExit, RunnerLimits, RunnerStartRequest},
        DockerError,
    },
    policy::Permission,
};
use netmonitor_core::{
    agents::{hub::AgentHub, HostKey},
    events::{DomainEvent, EventBus},
    models::{ci_runner_pools, ci_runners},
    shared::{
        errors::{AppError, AppResult},
        transaction::begin_write,
    },
};

use super::{
    events, github,
    hosts::{self as runner_hosts, HostLimits},
    plan::{self, Action},
    pools, PoolStatus, RunnerStatus,
};
use crate::{
    deploys::{access, connections},
    docker::hosts,
};

/// Relógio de segurança no backend (controle interno, não alimenta a tela).
pub const SAFETY_TICK: Duration = Duration::from_secs(30);

/// Quantos runners recentes do pool são carregados para a janela de contenção
/// de falhas e limpeza de registros sem job.
const RECENT_RUNNERS_LIMIT: u64 = 50;

/// Tópico publicado quando um agente conecta ou desconecta.
const PROBE_STATUS_EVENT: &str = "probe:status";

struct ActiveWait {
    pool_id: i64,
    cancel: CancellationToken,
}

#[derive(Default)]
struct Inner {
    wake: Notify,
    pending_pools: Mutex<HashSet<i64>>,
    reconcile_all: AtomicBool,
    active_waits: Mutex<HashMap<i64, ActiveWait>>,
}

/// Estado compartilhado do supervisor neste processo (ADR 028).
///
/// Clonar compartilha o mesmo supervisor — é o que o `shared_store` devolve.
#[derive(Clone, Default)]
pub struct RunnerSupervisor {
    inner: Arc<Inner>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ReconcileScope {
    All,
    Pools(Vec<i64>),
}

impl RunnerSupervisor {
    /// Registra o supervisor no `shared_store` do processo (idempotente).
    pub fn install(ctx: &AppContext) -> Self {
        if let Some(existing) = ctx.shared_store.get::<Self>() {
            return existing;
        }
        let supervisor = Self::default();
        ctx.shared_store.insert(supervisor.clone());
        supervisor
    }

    /// O supervisor deste processo (instala sob demanda se ausente em teste).
    #[must_use]
    pub fn from_context(ctx: &AppContext) -> Self {
        ctx.shared_store
            .get::<Self>()
            .unwrap_or_else(|| Self::install(ctx))
    }

    /// Acorda o supervisor para reconciliar `pool_id` imediatamente.
    pub fn nudge(&self, pool_id: i64) {
        self.lock_pending().insert(pool_id);
        self.inner.wake.notify_one();
    }

    /// Acorda o supervisor para reconciliar todos os pools.
    pub fn nudge_all(&self) {
        self.inner.reconcile_all.store(true, Ordering::Release);
        self.inner.wake.notify_one();
    }

    fn take_work(&self) -> ReconcileScope {
        let all = self.inner.reconcile_all.swap(false, Ordering::AcqRel);
        let mut pending = self.lock_pending();
        let ids: Vec<i64> = pending.drain().collect();
        drop(pending);
        if all || ids.is_empty() {
            ReconcileScope::All
        } else {
            ReconcileScope::Pools(ids)
        }
    }

    fn try_register_wait(
        &self,
        pool_id: i64,
        runner_id: i64,
        parent: &CancellationToken,
    ) -> Option<CancellationToken> {
        let mut waits = self.lock_waits();
        if waits.contains_key(&runner_id) {
            return None;
        }
        let cancel = parent.child_token();
        waits.insert(
            runner_id,
            ActiveWait {
                pool_id,
                cancel: cancel.clone(),
            },
        );
        Some(cancel)
    }

    fn unregister_wait(&self, runner_id: i64) {
        self.lock_waits().remove(&runner_id);
    }

    fn cancel_wait(&self, runner_id: i64) {
        if let Some(wait) = self.lock_waits().remove(&runner_id) {
            wait.cancel.cancel();
        }
    }

    fn cancel_pool_waits(&self, pool_id: i64) {
        let mut waits = self.lock_waits();
        let to_cancel: Vec<CancellationToken> = waits
            .values()
            .filter(|wait| wait.pool_id == pool_id)
            .map(|wait| wait.cancel.clone())
            .collect();
        waits.retain(|_, wait| wait.pool_id != pool_id);
        drop(waits);
        for token in to_cancel {
            token.cancel();
        }
    }

    #[cfg(test)]
    fn active_wait_count(&self) -> usize {
        self.lock_waits().len()
    }

    fn lock_pending(&self) -> std::sync::MutexGuard<'_, HashSet<i64>> {
        self.inner
            .pending_pools
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn lock_waits(&self) -> std::sync::MutexGuard<'_, HashMap<i64, ActiveWait>> {
        self.inner
            .active_waits
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

struct WaitGuard {
    supervisor: RunnerSupervisor,
    runner_id: i64,
}

impl Drop for WaitGuard {
    fn drop(&mut self) {
        self.supervisor.unregister_wait(self.runner_id);
    }
}

/// O laço do supervisor no processo líder da função `Background` (ADR 025).
///
/// Ao perder a liderança o futuro é descartado e o `DropGuard` cancela todos
/// os `RunnerWait` ativos — sem matar nenhum container em execução no agente.
pub async fn run(ctx: AppContext) {
    let supervisor = RunnerSupervisor::from_context(&ctx);
    let run_cancel = CancellationToken::new();
    let _drop_guard = run_cancel.clone().drop_guard();

    if let Err(error) = recover_interrupted_starts(&ctx, Utc::now()).await {
        tracing::warn!(%error, "falha ao recuperar subidas interrompidas de runners");
    }

    let mut bus_rx = EventBus::from_context(&ctx).ok().map(|bus| bus.subscribe());
    supervisor.nudge_all();

    loop {
        let scope = supervisor.take_work();
        if let Err(error) = reconcile(&ctx, &supervisor, scope, Utc::now(), &run_cancel).await {
            tracing::warn!(%error, "ciclo do supervisor de runners do GitHub falhou");
        }
        if let Some(online_probe_id) = wait_for_trigger(&supervisor, &mut bus_rx).await {
            if let Err(error) = pools::recover_pools_for_probe(&ctx, online_probe_id).await {
                tracing::warn!(
                    probe_id = online_probe_id,
                    %error,
                    "falha ao liberar pools após reconexão do agente"
                );
            }
        }
    }
}

async fn wait_for_trigger(
    supervisor: &RunnerSupervisor,
    bus_rx: &mut Option<broadcast::Receiver<DomainEvent>>,
) -> Option<i64> {
    let sleep = tokio::time::sleep(SAFETY_TICK);
    tokio::pin!(sleep);
    loop {
        tokio::select! {
            () = supervisor.inner.wake.notified() => return None,
            () = &mut sleep => {
                supervisor.nudge_all();
                return None;
            }
            probe_wake = wait_probe_status(bus_rx) => {
                match probe_wake {
                    ProbeWake::Ignore => {}
                    ProbeWake::ReconcileAll => {
                        supervisor.nudge_all();
                        return None;
                    }
                    ProbeWake::AgentOnline(probe_id) => {
                        supervisor.nudge_all();
                        return Some(probe_id);
                    }
                }
            }
        }
    }
}

enum ProbeWake {
    Ignore,
    ReconcileAll,
    AgentOnline(i64),
}

fn classify_probe_event(event: &DomainEvent) -> ProbeWake {
    if event.event_type != PROBE_STATUS_EVENT {
        return ProbeWake::Ignore;
    }
    let online = event
        .payload
        .get("connected")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or_else(|| {
            event
                .payload
                .get("status")
                .and_then(serde_json::Value::as_str)
                == Some("online")
        });
    let probe_id = event
        .payload
        .get("id")
        .or_else(|| event.payload.get("probeId"))
        .and_then(serde_json::Value::as_i64);
    match (online, probe_id) {
        (true, Some(id)) => ProbeWake::AgentOnline(id),
        _ => ProbeWake::ReconcileAll,
    }
}

async fn wait_probe_status(bus_rx: &mut Option<broadcast::Receiver<DomainEvent>>) -> ProbeWake {
    let Some(rx) = bus_rx.as_mut() else {
        std::future::pending::<()>().await;
        return ProbeWake::Ignore;
    };
    match rx.recv().await {
        Ok(event) => classify_probe_event(&event),
        Err(broadcast::error::RecvError::Lagged(_)) => ProbeWake::ReconcileAll,
        Err(broadcast::error::RecvError::Closed) => {
            *bus_rx = None;
            ProbeWake::Ignore
        }
    }
}

/// Runners que estavam em `starting` sem `container` gravado quando a central
/// reiniciou não têm mais a tarefa de `RunnerStart`: viram `lost` para liberar
/// a vaga e limpar o registro no GitHub.
async fn recover_interrupted_starts(ctx: &AppContext, now: DateTime<Utc>) -> AppResult<()> {
    let stale = ci_runners::Entity::find()
        .filter(ci_runners::Column::Status.eq(RunnerStatus::Starting.as_str()))
        .filter(ci_runners::Column::Container.is_null())
        .all(&ctx.db)
        .await?;
    let mut touched_pools = HashSet::new();
    for runner in stale {
        let txn = begin_write(&ctx.db).await?;
        let mut active: ci_runners::ActiveModel = runner.clone().into();
        active.status = Set(RunnerStatus::Lost.as_str().to_string());
        active.error = Set(Some(
            "A central reiniciou enquanto o runner estava subindo".to_string(),
        ));
        active.finished_at = Set(Some(now.into()));
        active.update(&txn).await?;
        txn.commit().await?;
        touched_pools.insert(runner.pool_id);
    }
    for pool_id in touched_pools {
        events::publish_pool(ctx, pool_id).await;
    }
    Ok(())
}

async fn load_pools(
    ctx: &AppContext,
    scope: ReconcileScope,
) -> AppResult<Vec<ci_runner_pools::Model>> {
    let query = ci_runner_pools::Entity::find().order_by_asc(ci_runner_pools::Column::Id);
    let rows = match scope {
        ReconcileScope::All => query.all(&ctx.db).await?,
        ReconcileScope::Pools(ids) => {
            query
                .filter(ci_runner_pools::Column::Id.is_in(ids))
                .all(&ctx.db)
                .await?
        }
    };
    Ok(rows)
}

async fn load_pool_runners(ctx: &AppContext, pool_id: i64) -> AppResult<Vec<ci_runners::Model>> {
    let mut live = ci_runners::Entity::find()
        .filter(ci_runners::Column::PoolId.eq(pool_id))
        .filter(ci_runners::Column::Status.is_in(RunnerStatus::LIVE.map(RunnerStatus::as_str)))
        .order_by_asc(ci_runners::Column::Id)
        .all(&ctx.db)
        .await?;
    let live_ids: HashSet<i64> = live.iter().map(|r| r.id).collect();
    let recent = ci_runners::Entity::find()
        .filter(ci_runners::Column::PoolId.eq(pool_id))
        .order_by_desc(ci_runners::Column::Id)
        .limit(RECENT_RUNNERS_LIMIT)
        .all(&ctx.db)
        .await?;
    for runner in recent {
        if !live_ids.contains(&runner.id) {
            live.push(runner);
        }
    }
    Ok(live)
}

enum AgentProbeState {
    Offline,
    MissingPermission,
    Ready {
        listed: Option<Vec<RunnerContainer>>,
    },
}

async fn probe_agent(ctx: &AppContext, probe_id: i64) -> AgentProbeState {
    let Ok(hub) = AgentHub::from_context(ctx) else {
        return AgentProbeState::Offline;
    };
    let Some(session) = hub.get(probe_id) else {
        return AgentProbeState::Offline;
    };
    if !session.allows(Permission::Runner) {
        return AgentProbeState::MissingPermission;
    }
    let Ok(host) = hosts::resolve(ctx, HostKey::agent(probe_id)) else {
        return AgentProbeState::Offline;
    };
    match host.runners.list_runners().await {
        Ok(containers) => AgentProbeState::Ready {
            listed: Some(containers),
        },
        Err(error) => {
            tracing::warn!(probe_id, %error, "falha ao listar containers de runner no agente");
            AgentProbeState::Ready { listed: None }
        }
    }
}

/// Conta quantos runners vivos existem em **todos** os pools de cada probe.
async fn live_counts_for_probes(
    ctx: &AppContext,
    probe_ids: &[i64],
) -> AppResult<HashMap<i64, usize>> {
    if probe_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let all_pools = ci_runner_pools::Entity::find()
        .filter(ci_runner_pools::Column::ProbeId.is_in(probe_ids.iter().copied()))
        .all(&ctx.db)
        .await?;
    if all_pools.is_empty() {
        return Ok(HashMap::new());
    }
    let pool_probe: HashMap<i64, i64> = all_pools.iter().map(|p| (p.id, p.probe_id)).collect();
    let pool_ids: Vec<i64> = pool_probe.keys().copied().collect();
    let runners = ci_runners::Entity::find()
        .filter(ci_runners::Column::PoolId.is_in(pool_ids))
        .filter(ci_runners::Column::Status.is_in(RunnerStatus::LIVE.map(RunnerStatus::as_str)))
        .all(&ctx.db)
        .await?;
    let mut counts: HashMap<i64, usize> = HashMap::new();
    for runner in runners {
        if let Some(&probe_id) = pool_probe.get(&runner.pool_id) {
            *counts.entry(probe_id).or_default() += 1;
        }
    }
    Ok(counts)
}

/// Executa uma rodada de reconciliação para o escopo pedido.
async fn reconcile(
    ctx: &AppContext,
    supervisor: &RunnerSupervisor,
    scope: ReconcileScope,
    now: DateTime<Utc>,
    run_cancel: &CancellationToken,
) -> AppResult<()> {
    let pools = load_pools(ctx, scope).await?;
    if pools.is_empty() {
        return Ok(());
    }

    // Consulta cada agente uma vez por ciclo (mesmo com vários pools no mesmo host).
    let mut probe_states: HashMap<i64, AgentProbeState> = HashMap::new();
    for pool in &pools {
        if let std::collections::hash_map::Entry::Vacant(entry) = probe_states.entry(pool.probe_id)
        {
            let state = probe_agent(ctx, pool.probe_id).await;
            entry.insert(state);
        }
    }

    let probe_ids: Vec<i64> = probe_states.keys().copied().collect();
    let host_limits_map = runner_hosts::all(&ctx.db).await?;
    let live_by_probe = live_counts_for_probes(ctx, &probe_ids).await?;
    let mut budgets: HashMap<i64, usize> = probe_ids
        .iter()
        .map(|&probe_id| {
            let max = host_limits_map
                .get(&probe_id)
                .map_or(HostLimits::default().max_runners, |l| l.max_runners);
            let live = live_by_probe.get(&probe_id).copied().unwrap_or(0);
            (probe_id, runner_hosts::budget(max, live))
        })
        .collect();

    // Pools são percorridos por id crescente (`load_pools`): em disputa de
    // vagas no mesmo servidor, o pool mais antigo tem prioridade.
    let default_host_limits = HostLimits::default();
    for pool in pools {
        let probe_id = pool.probe_id;
        let state = probe_states
            .get(&probe_id)
            .unwrap_or(&AgentProbeState::Offline);
        let host_limit = host_limits_map
            .get(&probe_id)
            .unwrap_or(&default_host_limits);
        let host_budget = budgets.entry(probe_id).or_default();
        if let Err(error) = reconcile_pool(
            ctx,
            supervisor,
            pool,
            state,
            host_limit,
            host_budget,
            now,
            run_cancel,
        )
        .await
        {
            tracing::warn!(%error, "falha ao reconciliar pool de runners");
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn reconcile_pool(
    ctx: &AppContext,
    supervisor: &RunnerSupervisor,
    mut pool: ci_runner_pools::Model,
    agent_state: &AgentProbeState,
    host_limit: &HostLimits,
    host_budget: &mut usize,
    now: DateTime<Utc>,
    run_cancel: &CancellationToken,
) -> AppResult<()> {
    let pool_id = pool.id;
    let (agent_online, listed, permission_missing) = match agent_state {
        AgentProbeState::Offline => (false, None, false),
        AgentProbeState::MissingPermission => (true, None, true),
        AgentProbeState::Ready { listed } => (true, listed.as_deref(), false),
    };

    let mut changed = false;

    if permission_missing
        && pool.enabled
        && pool.status != PoolStatus::Removing.as_str()
        && pool.desired_runners > 0
    {
        let message =
            "A política do agente não libera runners: acrescente `runner` ao AGENT_ALLOW \
                       do servidor"
                .to_string();
        if pool.last_error.as_deref() != Some(message.as_str())
            || pool.status != PoolStatus::Error.as_str()
        {
            pool = update_pool_state(
                ctx,
                &pool,
                PoolStatus::Error,
                Some(Some(message)),
                None,
                None,
            )
            .await?;
            changed = true;
        }
    }

    // Re-conferência de política de PR de fork em repositório público (ADR 029 §2.8).
    let mut fork_verified = !pool.public_repository;
    if pool.public_repository && pool.enabled && pool.status != PoolStatus::Removing.as_str() {
        match recheck_public_fork_policy(ctx, &pool).await {
            ForkCheck::Allowed => {
                fork_verified = true;
            }
            ForkCheck::Refused(reason) => {
                if pool.status != PoolStatus::Error.as_str()
                    || pool.last_error.as_deref() != Some(reason.as_str())
                {
                    pool = update_pool_state(
                        ctx,
                        &pool,
                        PoolStatus::Error,
                        Some(Some(reason)),
                        None,
                        None,
                    )
                    .await?;
                    changed = true;
                }
            }
            ForkCheck::Indeterminate => {
                // Falha transitória ao consultar o GitHub: não abre runner novo neste ciclo.
                fork_verified = false;
            }
        }
    }

    // Recupera automaticamente pools em `error` por falta de permissão ou
    // política de fork (nunca por laço de quebra) assim que o agente volta
    // pronto e a política é confirmada.
    if can_auto_recover_error(&pool, agent_online, permission_missing, fork_verified) {
        pool = update_pool_state(ctx, &pool, PoolStatus::Starting, Some(None), None, None).await?;
        changed = true;
    }

    let runners = load_pool_runners(ctx, pool_id).await?;
    let actions = plan::plan(
        &pool,
        &runners,
        listed,
        agent_online && !permission_missing,
        now,
    );

    let runners_by_id: HashMap<i64, &ci_runners::Model> =
        runners.iter().map(|runner| (runner.id, runner)).collect();
    let listed_by_name: HashMap<&str, &RunnerContainer> = listed
        .unwrap_or(&[])
        .iter()
        .filter(|container| container.pool_id == pool_id)
        .map(|container| (container.name.as_str(), container))
        .collect();

    for action in actions {
        match action {
            Action::MarkLost { runner_id } => {
                supervisor.cancel_wait(runner_id);
                mark_runner_lost(ctx, runner_id, now).await?;
                changed = true;
            }
            Action::Deregister { github_runner_id } => {
                if deregister_github_runner(ctx, &pool, github_runner_id).await {
                    clear_github_runner_id(ctx, pool_id, github_runner_id).await?;
                    changed = true;
                }
            }
            Action::Adopt { name } => {
                let container_id = listed_by_name
                    .get(name.as_str())
                    .map(|container| container.container.clone());
                let adopted = adopt_runner(ctx, pool_id, &name, container_id, now).await?;
                ensure_wait(
                    ctx,
                    supervisor,
                    pool_id,
                    pool.probe_id,
                    adopted.id,
                    adopted.name,
                    run_cancel,
                );
                changed = true;
            }
            Action::Stop { runner_id } => {
                if let Some(runner) = runners_by_id.get(&runner_id) {
                    if stop_runner_container(ctx, supervisor, &pool, runner, now).await {
                        changed = true;
                    }
                }
            }
            Action::Backoff { until } => {
                pool = update_pool_state(
                    ctx,
                    &pool,
                    PoolStatus::parse(&pool.status).unwrap_or(PoolStatus::Degraded),
                    None,
                    None,
                    Some(Some(until)),
                )
                .await?;
                changed = true;
            }
            Action::Start => {
                if !fork_verified {
                    continue;
                }
                if *host_budget == 0 {
                    tracing::debug!(
                        pool_id,
                        probe_id = pool.probe_id,
                        "limite de runners do servidor atingido; aguardando vaga"
                    );
                    continue;
                }
                *host_budget -= 1;
                let created = insert_starting_runner(ctx, &pool).await?;
                spawn_start_runner(
                    ctx.clone(),
                    supervisor.clone(),
                    pool.clone(),
                    created,
                    host_limit.limits.clone(),
                    run_cancel.clone(),
                );
                changed = true;
            }
            Action::DeletePool => {
                supervisor.cancel_pool_waits(pool_id);
                delete_pool_row(ctx, pool_id).await?;
                events::publish_deleted(ctx, pool_id);
                events::publish_host(ctx, pool.probe_id).await;
                return Ok(());
            }
        }
    }

    // Garante um `RunnerWait` por runner vivo presente no agente (cobre
    // reconexão do agente e troca de líder).
    let fresh_runners = load_pool_runners(ctx, pool_id).await?;
    if agent_online && !permission_missing {
        for runner in &fresh_runners {
            let is_live = RunnerStatus::parse(&runner.status).is_ok_and(RunnerStatus::is_live);
            if !is_live {
                continue;
            }
            let present_on_agent = listed.is_some_and(|containers| {
                containers.iter().any(|container| {
                    container.pool_id == pool_id
                        && container.name == runner.name
                        && plan::is_container_alive(&container.state)
                })
            });
            if present_on_agent || runner.container.is_some() {
                ensure_wait(
                    ctx,
                    supervisor,
                    pool_id,
                    pool.probe_id,
                    runner.id,
                    runner.name.clone(),
                    run_cancel,
                );
            }
        }
    }

    // Atualiza o status calculado do pool e publica no SSE se houve mudança.
    let Some(current_pool) = ci_runner_pools::Entity::find_by_id(pool_id)
        .one(&ctx.db)
        .await?
    else {
        events::publish_deleted(ctx, pool_id);
        return Ok(());
    };
    // Se o pool já atingiu toda a capacidade desejada com runners saudáveis
    // (ex.: o operador reduziu a quantidade ou os runners subiram) e nenhuma
    // política bloqueia, sai de `error` e limpa o erro antigo automaticamente.
    let desired = usize::try_from(current_pool.desired_runners.max(0)).unwrap_or(0);
    let ready_count = fresh_runners
        .iter()
        .filter(|runner| runner.pool_id == pool_id)
        .filter(|runner| {
            matches!(
                RunnerStatus::parse(&runner.status),
                Ok(RunnerStatus::Idle | RunnerStatus::Busy)
            )
        })
        .count();
    let mut effective_pool = current_pool.clone();
    if agent_online
        && !permission_missing
        && fork_verified
        && current_pool.enabled
        && current_pool.status == PoolStatus::Error.as_str()
        && ready_count >= desired
    {
        effective_pool.status = PoolStatus::Healthy.as_str().to_string();
        effective_pool.failures = 0;
        effective_pool.backoff_until = None;
    }

    let next_status = plan::pool_status(&effective_pool, &fresh_runners, agent_online, now);
    let (next_error, next_failures, next_backoff) = if next_status == PoolStatus::Healthy {
        let clear_err = current_pool.last_error.is_some().then_some(None);
        let clear_fail = (current_pool.failures != 0).then_some(0);
        let clear_backoff = current_pool.backoff_until.is_some().then_some(None);
        (clear_err, clear_fail, clear_backoff)
    } else if next_status == PoolStatus::Error
        && current_pool.last_error.is_none()
        && plan::is_crash_looping(&current_pool, &fresh_runners, now)
    {
        (
            Some(Some(
                "Pool em contenção após 5 falhas em 10 minutos. Uma nova tentativa automática \
                 acontecerá ao fim do intervalo."
                    .to_string(),
            )),
            None,
            current_pool
                .backoff_until
                .is_none()
                .then(|| Some(plan::next_error_retry_at(now))),
        )
    } else if next_status == PoolStatus::Error
        && current_pool.backoff_until.is_none()
        && plan::is_crash_looping(&current_pool, &fresh_runners, now)
    {
        (None, None, Some(Some(plan::next_error_retry_at(now))))
    } else {
        (None, None, None)
    };

    if current_pool.status != next_status.as_str()
        || next_error.is_some()
        || next_failures.is_some()
        || next_backoff.is_some()
    {
        update_pool_state(
            ctx,
            &current_pool,
            next_status,
            next_error,
            next_failures,
            next_backoff,
        )
        .await?;
        changed = true;
    }

    if changed {
        events::publish_pool(ctx, pool_id).await;
    }
    Ok(())
}

fn can_auto_recover_error(
    pool: &ci_runner_pools::Model,
    agent_online: bool,
    permission_missing: bool,
    fork_verified: bool,
) -> bool {
    let limit_i32 = i32::try_from(plan::CRASH_LOOP_LIMIT).unwrap_or(i32::MAX);
    agent_online
        && !permission_missing
        && fork_verified
        && pool.enabled
        && pool.status == PoolStatus::Error.as_str()
        && pool.failures < limit_i32
}

enum ForkCheck {
    Allowed,
    Refused(String),
    Indeterminate,
}

async fn recheck_public_fork_policy(ctx: &AppContext, pool: &ci_runner_pools::Model) -> ForkCheck {
    let Some(repository) = pool.repository.as_deref() else {
        return ForkCheck::Refused("Pool de repositório público sem repositório definido".into());
    };
    let connection = match connections::find(&ctx.db, pool.github_connection_id).await {
        Ok(connection) => connection,
        Err(error) => {
            tracing::warn!(pool_id = pool.id, %error, "conexão GitHub indisponível na conferência de fork");
            return ForkCheck::Indeterminate;
        }
    };
    if !connection.can_manage_runners {
        return ForkCheck::Refused(
            "O GitHub App perdeu a permissão Administration (Read & write): conceda novamente \
             para retomar os runners."
                .into(),
        );
    }
    let client = match access::runners_client(&connection, repository).await {
        Ok(client) => client,
        Err(error) => {
            tracing::warn!(pool_id = pool.id, %error, "falha ao autenticar no GitHub para conferir política de fork");
            return ForkCheck::Indeterminate;
        }
    };
    match github::fork_approval(&client, repository).await {
        Ok(approval) => match plan::evaluate_fork_policy(true, Some(&approval.approval_policy)) {
            Ok(()) => ForkCheck::Allowed,
            Err(reason) => ForkCheck::Refused(reason),
        },
        Err(error) => {
            tracing::warn!(pool_id = pool.id, %error, "falha ao ler política de fork do repositório público");
            ForkCheck::Indeterminate
        }
    }
}

async fn update_pool_state(
    ctx: &AppContext,
    pool: &ci_runner_pools::Model,
    status: PoolStatus,
    last_error: Option<Option<String>>,
    failures: Option<i32>,
    backoff_until: Option<Option<DateTime<Utc>>>,
) -> AppResult<ci_runner_pools::Model> {
    let txn = begin_write(&ctx.db).await?;
    let mut active: ci_runner_pools::ActiveModel = pool.clone().into();
    active.status = Set(status.as_str().to_string());
    if let Some(error) = last_error {
        active.last_error = Set(error);
    }
    if let Some(count) = failures {
        active.failures = Set(count);
    }
    if let Some(until) = backoff_until {
        active.backoff_until = Set(until.map(Into::into));
    }
    let updated = active.update(&txn).await?;
    txn.commit().await?;
    Ok(updated)
}

async fn delete_pool_row(ctx: &AppContext, pool_id: i64) -> AppResult<()> {
    let txn = begin_write(&ctx.db).await?;
    ci_runner_pools::Entity::delete_by_id(pool_id)
        .exec(&txn)
        .await?;
    txn.commit().await?;
    Ok(())
}

async fn mark_runner_lost(ctx: &AppContext, runner_id: i64, now: DateTime<Utc>) -> AppResult<()> {
    let txn = begin_write(&ctx.db).await?;
    if let Some(runner) = ci_runners::Entity::find_by_id(runner_id).one(&txn).await? {
        if RunnerStatus::parse(&runner.status).is_ok_and(RunnerStatus::is_live) {
            let mut active: ci_runners::ActiveModel = runner.into();
            active.status = Set(RunnerStatus::Lost.as_str().to_string());
            active.finished_at = Set(Some(now.into()));
            active.update(&txn).await?;
        }
    }
    txn.commit().await?;
    Ok(())
}

async fn adopt_runner(
    ctx: &AppContext,
    pool_id: i64,
    name: &str,
    container: Option<String>,
    now: DateTime<Utc>,
) -> AppResult<ci_runners::Model> {
    let txn = begin_write(&ctx.db).await?;
    let existing = ci_runners::Entity::find()
        .filter(ci_runners::Column::PoolId.eq(pool_id))
        .filter(ci_runners::Column::Name.eq(name))
        .order_by_desc(ci_runners::Column::Id)
        .one(&txn)
        .await?;
    let row = if let Some(runner) = existing {
        let mut active: ci_runners::ActiveModel = runner.into();
        active.status = Set(RunnerStatus::Starting.as_str().to_string());
        if container.is_some() {
            active.container = Set(container);
        }
        active.finished_at = Set(None);
        active.update(&txn).await?
    } else {
        ci_runners::ActiveModel {
            pool_id: Set(pool_id),
            github_runner_id: Set(None),
            name: Set(name.to_string()),
            container: Set(container),
            status: Set(RunnerStatus::Starting.as_str().to_string()),
            stop_requested: Set(false),
            job_name: Set(None),
            job_result: Set(None),
            error: Set(None),
            started_at: Set(Some(now.into())),
            job_started_at: Set(None),
            finished_at: Set(None),
            ..Default::default()
        }
        .insert(&txn)
        .await?
    };
    txn.commit().await?;
    Ok(row)
}

async fn insert_starting_runner(
    ctx: &AppContext,
    pool: &ci_runner_pools::Model,
) -> AppResult<ci_runners::Model> {
    let suffix = &Uuid::new_v4().simple().to_string()[..6];
    let name = plan::runner_name(&pool.name, pool.id, suffix);
    let txn = begin_write(&ctx.db).await?;
    let row = ci_runners::ActiveModel {
        pool_id: Set(pool.id),
        github_runner_id: Set(None),
        name: Set(name),
        container: Set(None),
        status: Set(RunnerStatus::Starting.as_str().to_string()),
        stop_requested: Set(false),
        job_name: Set(None),
        job_result: Set(None),
        error: Set(None),
        started_at: Set(None),
        job_started_at: Set(None),
        finished_at: Set(None),
        ..Default::default()
    }
    .insert(&txn)
    .await?;
    txn.commit().await?;
    Ok(row)
}

async fn deregister_github_runner(
    ctx: &AppContext,
    pool: &ci_runner_pools::Model,
    github_runner_id: i64,
) -> bool {
    let Some(repository) = pool.repository.as_deref() else {
        return true;
    };
    let connection = match connections::find(&ctx.db, pool.github_connection_id).await {
        Ok(connection) => connection,
        Err(error) => {
            tracing::warn!(
                pool_id = pool.id,
                github_runner_id,
                %error,
                "conexão GitHub ausente ao remover runner"
            );
            return false;
        }
    };
    let client = match access::runners_client(&connection, repository).await {
        Ok(client) => client,
        Err(error) => {
            tracing::warn!(
                pool_id = pool.id,
                github_runner_id,
                %error,
                "falha ao autenticar no GitHub para remover runner"
            );
            return false;
        }
    };
    match github::delete_runner(&client, repository, github_runner_id).await {
        Ok(()) => true,
        Err(error) => {
            tracing::warn!(
                pool_id = pool.id,
                github_runner_id,
                %error,
                "falha ao remover runner no GitHub"
            );
            false
        }
    }
}

async fn clear_github_runner_id(
    ctx: &AppContext,
    pool_id: i64,
    github_runner_id: i64,
) -> AppResult<()> {
    let txn = begin_write(&ctx.db).await?;
    let rows = ci_runners::Entity::find()
        .filter(ci_runners::Column::PoolId.eq(pool_id))
        .filter(ci_runners::Column::GithubRunnerId.eq(github_runner_id))
        .all(&txn)
        .await?;
    for row in rows {
        let mut active: ci_runners::ActiveModel = row.into();
        active.github_runner_id = Set(None);
        active.update(&txn).await?;
    }
    txn.commit().await?;
    Ok(())
}

async fn stop_runner_container(
    ctx: &AppContext,
    supervisor: &RunnerSupervisor,
    pool: &ci_runner_pools::Model,
    runner: &ci_runners::Model,
    now: DateTime<Utc>,
) -> bool {
    let Ok(host) = hosts::resolve(ctx, HostKey::agent(pool.probe_id)) else {
        return false;
    };
    if let Err(error) = host.runners.stop_runner(&runner.name).await {
        tracing::warn!(
            pool_id = pool.id,
            runner = %runner.name,
            %error,
            "falha ao parar container de runner no agente"
        );
        return false;
    }
    supervisor.cancel_wait(runner.id);
    if let Ok(txn) = begin_write(&ctx.db).await {
        if let Ok(Some(current)) = ci_runners::Entity::find_by_id(runner.id).one(&txn).await {
            if RunnerStatus::parse(&current.status).is_ok_and(RunnerStatus::is_live) {
                let mut active: ci_runners::ActiveModel = current.into();
                active.status = Set(RunnerStatus::Stopped.as_str().to_string());
                active.finished_at = Set(Some(now.into()));
                let _ = active.update(&txn).await;
            }
        }
        let _ = txn.commit().await;
    }
    if let Some(gh_id) =
        plan::should_deregister_on_exit(runner.github_runner_id, runner.job_name.as_deref(), None)
    {
        if deregister_github_runner(ctx, pool, gh_id).await {
            let _ = clear_github_runner_id(ctx, pool.id, gh_id).await;
        }
    }
    true
}

fn spawn_start_runner(
    ctx: AppContext,
    supervisor: RunnerSupervisor,
    pool: ci_runner_pools::Model,
    runner: ci_runners::Model,
    host_limits: RunnerLimits,
    run_cancel: CancellationToken,
) {
    tokio::spawn(async move {
        if let Err(error) =
            start_runner_once(&ctx, &supervisor, &pool, &runner, &host_limits, &run_cancel).await
        {
            let message = error.to_string();
            tracing::warn!(
                pool_id = pool.id,
                runner = %runner.name,
                %error,
                "não foi possível subir o runner"
            );
            fail_starting_runner(&ctx, &pool, runner.id, &message, Utc::now()).await;
            supervisor.nudge(pool.id);
        }
    });
}

async fn start_runner_once(
    ctx: &AppContext,
    supervisor: &RunnerSupervisor,
    pool: &ci_runner_pools::Model,
    runner: &ci_runners::Model,
    host_limits: &RunnerLimits,
    run_cancel: &CancellationToken,
) -> AppResult<()> {
    let repository = pool
        .repository
        .as_deref()
        .ok_or_else(|| AppError::validation("Pool sem repositório configurado"))?;
    let connection = connections::find(&ctx.db, pool.github_connection_id).await?;
    if !connection.can_manage_runners {
        return Err(AppError::validation(
            "O GitHub App não tem a permissão Administration (Read & write)",
        ));
    }
    let client = access::runners_client(&connection, repository).await?;

    // Última defesa antes de pedir o JIT em repositório público.
    if pool.public_repository {
        let approval = github::fork_approval(&client, repository).await?;
        if let Err(reason) = plan::evaluate_fork_policy(true, Some(&approval.approval_policy)) {
            let _ = update_pool_state(
                ctx,
                pool,
                PoolStatus::Error,
                Some(Some(reason.clone())),
                None,
                None,
            )
            .await;
            return Err(AppError::validation(reason));
        }
    }

    let labels = pools::full_labels(&pools::stored_labels(pool));
    let jit = github::generate_jit(&client, repository, &runner.name, &labels).await?;

    // Salva o `github_runner_id` antes do `RunnerStart` (nunca grava `jit.config`).
    let txn = begin_write(&ctx.db).await?;
    if let Some(row) = ci_runners::Entity::find_by_id(runner.id).one(&txn).await? {
        let mut active: ci_runners::ActiveModel = row.into();
        active.github_runner_id = Set(Some(jit.runner_id));
        active.update(&txn).await?;
    }
    txn.commit().await?;

    let request = RunnerStartRequest {
        pool_id: pool.id,
        name: runner.name.clone(),
        image: pool.image.clone(),
        jit_config: jit.config,
        limits: pools::stored_limits(pool).capped_by(host_limits),
        // Defesa em profundidade: cache de ferramentas sempre desligado em repo público.
        tool_cache: pool.tool_cache && !pool.public_repository,
    };

    let host = hosts::resolve(ctx, HostKey::agent(pool.probe_id))?;
    let (pull_tx, mut pull_rx) = mpsc::unbounded_channel::<RunnerChunk>();
    let drain = tokio::spawn(async move { while pull_rx.recv().await.is_some() {} });
    let started = host.runners.start_runner(&request, pull_tx).await;
    let _ = drain.await;
    let started = started?;

    let txn = begin_write(&ctx.db).await?;
    if let Some(row) = ci_runners::Entity::find_by_id(runner.id).one(&txn).await? {
        let mut active: ci_runners::ActiveModel = row.into();
        active.container = Set(Some(started.container));
        active.started_at = Set(Some(Utc::now().into()));
        active.update(&txn).await?;
    }
    txn.commit().await?;

    events::publish_pool(ctx, pool.id).await;
    ensure_wait(
        ctx,
        supervisor,
        pool.id,
        pool.probe_id,
        runner.id,
        runner.name.clone(),
        run_cancel,
    );
    Ok(())
}

async fn fail_starting_runner(
    ctx: &AppContext,
    pool: &ci_runner_pools::Model,
    runner_id: i64,
    message: &str,
    now: DateTime<Utc>,
) {
    let mut github_runner_id = None;
    if let Ok(txn) = begin_write(&ctx.db).await {
        if let Ok(Some(row)) = ci_runners::Entity::find_by_id(runner_id).one(&txn).await {
            github_runner_id = row.github_runner_id;
            if RunnerStatus::parse(&row.status).is_ok_and(RunnerStatus::is_live) {
                let mut active: ci_runners::ActiveModel = row.into();
                active.status = Set(RunnerStatus::Failed.as_str().to_string());
                active.error = Set(Some(message.to_string()));
                active.finished_at = Set(Some(now.into()));
                let _ = active.update(&txn).await;
            }
        }
        let _ = txn.commit().await;
    }
    if let Some(gh_id) = github_runner_id {
        if deregister_github_runner(ctx, pool, gh_id).await {
            let _ = clear_github_runner_id(ctx, pool.id, gh_id).await;
        }
    }
    record_pool_failure(ctx, pool.id, message, now).await;
    events::publish_pool(ctx, pool.id).await;
}

async fn record_pool_failure(ctx: &AppContext, pool_id: i64, message: &str, now: DateTime<Utc>) {
    let Ok(Some(pool)) = ci_runner_pools::Entity::find_by_id(pool_id)
        .one(&ctx.db)
        .await
    else {
        return;
    };
    if pool.status == PoolStatus::Removing.as_str() {
        return;
    }
    let next_failures = pool.failures.saturating_add(1);
    let runners = load_pool_runners(ctx, pool_id).await.unwrap_or_default();
    let mut preview = pool.clone();
    preview.failures = next_failures;
    let agent_online = AgentHub::from_context(ctx)
        .ok()
        .is_some_and(|hub| hub.get(pool.probe_id).is_some());
    let next_status = plan::pool_status(&preview, &runners, agent_online, now);
    let backoff = if next_status == PoolStatus::Error {
        Some(plan::next_error_retry_at(now))
    } else {
        Some(plan::next_backoff_until(next_failures, now))
    };
    let _ = update_pool_state(
        ctx,
        &pool,
        next_status,
        Some(Some(message.to_string())),
        Some(next_failures),
        Some(backoff),
    )
    .await;
}

async fn reset_pool_health(ctx: &AppContext, pool_id: i64, now: DateTime<Utc>) {
    let Ok(Some(pool)) = ci_runner_pools::Entity::find_by_id(pool_id)
        .one(&ctx.db)
        .await
    else {
        return;
    };
    if matches!(
        PoolStatus::parse(&pool.status).ok(),
        Some(PoolStatus::Removing | PoolStatus::Disabled)
    ) || !pool.enabled
    {
        return;
    }
    let runners = load_pool_runners(ctx, pool_id).await.unwrap_or_default();
    let mut preview = pool.clone();
    if preview.status == PoolStatus::Error.as_str() {
        preview.status = PoolStatus::Starting.as_str().to_string();
    }
    preview.failures = 0;
    preview.backoff_until = None;
    let agent_online = AgentHub::from_context(ctx)
        .ok()
        .is_some_and(|hub| hub.get(pool.probe_id).is_some());
    let next_status = plan::pool_status(&preview, &runners, agent_online, now);
    if pool.failures != 0
        || pool.backoff_until.is_some()
        || pool.last_error.is_some()
        || pool.status != next_status.as_str()
    {
        let _ = update_pool_state(ctx, &pool, next_status, Some(None), Some(0), Some(None)).await;
    }
}

fn ensure_wait(
    ctx: &AppContext,
    supervisor: &RunnerSupervisor,
    pool_id: i64,
    probe_id: i64,
    runner_id: i64,
    runner_name: String,
    run_cancel: &CancellationToken,
) {
    let Some(cancel) = supervisor.try_register_wait(pool_id, runner_id, run_cancel) else {
        return;
    };
    let ctx = ctx.clone();
    let supervisor = supervisor.clone();
    tokio::spawn(async move {
        let _guard = WaitGuard {
            supervisor: supervisor.clone(),
            runner_id,
        };
        wait_runner_loop(
            ctx,
            supervisor,
            pool_id,
            probe_id,
            runner_id,
            runner_name,
            cancel,
        )
        .await;
    });
}

async fn wait_runner_loop(
    ctx: AppContext,
    supervisor: RunnerSupervisor,
    pool_id: i64,
    probe_id: i64,
    runner_id: i64,
    runner_name: String,
    cancel: CancellationToken,
) {
    let Ok(host) = hosts::resolve(&ctx, HostKey::agent(probe_id)) else {
        return;
    };
    let (chunk_tx, mut chunk_rx) = mpsc::unbounded_channel::<RunnerChunk>();
    let chunk_ctx = ctx.clone();
    let consumer = tokio::spawn(async move {
        while let Some(chunk) = chunk_rx.recv().await {
            apply_runner_chunk(&chunk_ctx, pool_id, runner_id, chunk, Utc::now()).await;
        }
    });

    let wait_result = host
        .runners
        .wait_runner(&runner_name, chunk_tx, cancel.clone())
        .await;
    let _ = consumer.await;

    if cancel.is_cancelled() {
        return;
    }

    match wait_result {
        Ok(exit) => {
            handle_runner_exit(&ctx, pool_id, runner_id, &exit, Utc::now()).await;
            supervisor.nudge(pool_id);
        }
        Err(DockerError::NotFound) => {
            handle_runner_missing(&ctx, pool_id, runner_id, Utc::now()).await;
            supervisor.nudge(pool_id);
        }
        Err(error) => {
            // Queda de canal / reconexão do agente: não marca o runner como
            // perdido — ao reconectar, `RunnerList` re-adota o container.
            tracing::debug!(
                pool_id,
                runner = %runner_name,
                %error,
                "acompanhamento de runner interrompido"
            );
            supervisor.nudge(pool_id);
        }
    }
}

async fn apply_runner_chunk(
    ctx: &AppContext,
    pool_id: i64,
    runner_id: i64,
    chunk: RunnerChunk,
    now: DateTime<Utc>,
) {
    let mut publish = false;
    let mut became_healthy = false;
    if let Ok(txn) = begin_write(&ctx.db).await {
        if let Ok(Some(row)) = ci_runners::Entity::find_by_id(runner_id).one(&txn).await {
            let current = RunnerStatus::parse(&row.status).ok();
            match chunk {
                RunnerChunk::Pulling { .. } => {}
                RunnerChunk::Listening => {
                    // Ao reconectar o log repete desde o início (`all`): nunca
                    // rebaixa um runner que já está `busy` para `idle`.
                    if current == Some(RunnerStatus::Starting) {
                        let mut active: ci_runners::ActiveModel = row.into();
                        active.status = Set(RunnerStatus::Idle.as_str().to_string());
                        if active.update(&txn).await.is_ok() {
                            publish = true;
                            became_healthy = true;
                        }
                    }
                }
                RunnerChunk::JobStarted { job } => {
                    if matches!(
                        current,
                        Some(RunnerStatus::Starting | RunnerStatus::Idle | RunnerStatus::Busy)
                    ) {
                        let changed = current != Some(RunnerStatus::Busy)
                            || row.job_name.as_deref() != Some(job.as_str());
                        if changed {
                            let started_at = row.job_started_at.unwrap_or_else(|| now.into());
                            let mut active: ci_runners::ActiveModel = row.into();
                            active.status = Set(RunnerStatus::Busy.as_str().to_string());
                            active.job_name = Set(Some(job));
                            active.job_started_at = Set(Some(started_at));
                            if active.update(&txn).await.is_ok() {
                                publish = true;
                                became_healthy = true;
                            }
                        }
                    }
                }
                RunnerChunk::JobCompleted { job, result } => {
                    if row.job_name.as_deref() != Some(job.as_str())
                        || row.job_result.as_deref() != Some(result.as_str())
                    {
                        let mut active: ci_runners::ActiveModel = row.into();
                        active.job_name = Set(Some(job));
                        active.job_result = Set(Some(result));
                        if active.update(&txn).await.is_ok() {
                            publish = true;
                        }
                    }
                }
            }
        }
        let _ = txn.commit().await;
    }

    if became_healthy {
        reset_pool_health(ctx, pool_id, now).await;
    }
    if publish {
        events::publish_pool(ctx, pool_id).await;
    }
}

async fn handle_runner_exit(
    ctx: &AppContext,
    pool_id: i64,
    runner_id: i64,
    exit: &RunnerExit,
    now: DateTime<Utc>,
) {
    let Ok(Some(row)) = ci_runners::Entity::find_by_id(runner_id).one(&ctx.db).await else {
        return;
    };
    if !RunnerStatus::parse(&row.status).is_ok_and(RunnerStatus::is_live) {
        return;
    }

    let (final_status, error_msg) =
        plan::exit_outcome(row.stop_requested, row.job_name.is_some(), exit);
    let deregister_id = plan::should_deregister_on_exit(
        row.github_runner_id,
        row.job_name.as_deref(),
        exit.job.as_deref(),
    );

    if let Ok(txn) = begin_write(&ctx.db).await {
        if let Ok(Some(current)) = ci_runners::Entity::find_by_id(runner_id).one(&txn).await {
            if RunnerStatus::parse(&current.status).is_ok_and(RunnerStatus::is_live) {
                let job_name = current.job_name.clone().or_else(|| exit.job.clone());
                let job_result = current.job_result.clone().or_else(|| exit.result.clone());
                let mut active: ci_runners::ActiveModel = current.into();
                active.status = Set(final_status.as_str().to_string());
                active.job_name = Set(job_name);
                active.job_result = Set(job_result);
                active.error = Set(error_msg.clone());
                active.finished_at = Set(Some(now.into()));
                let _ = active.update(&txn).await;
            }
        }
        let _ = txn.commit().await;
    }

    if let Some(gh_id) = deregister_id {
        if let Ok(Some(pool)) = ci_runner_pools::Entity::find_by_id(pool_id)
            .one(&ctx.db)
            .await
        {
            if deregister_github_runner(ctx, &pool, gh_id).await {
                let _ = clear_github_runner_id(ctx, pool_id, gh_id).await;
            }
        }
    }

    match final_status {
        RunnerStatus::Failed => {
            let reason = error_msg
                .as_deref()
                .unwrap_or("Runner encerrou inesperadamente");
            record_pool_failure(ctx, pool_id, reason, now).await;
        }
        RunnerStatus::Finished => {
            reset_pool_health(ctx, pool_id, now).await;
        }
        _ => {}
    }

    events::publish_pool(ctx, pool_id).await;
}

async fn handle_runner_missing(ctx: &AppContext, pool_id: i64, runner_id: i64, now: DateTime<Utc>) {
    let Ok(Some(row)) = ci_runners::Entity::find_by_id(runner_id).one(&ctx.db).await else {
        return;
    };
    if !RunnerStatus::parse(&row.status).is_ok_and(RunnerStatus::is_live) {
        return;
    }
    let final_status = if row.stop_requested {
        RunnerStatus::Stopped
    } else {
        RunnerStatus::Lost
    };
    let deregister_id =
        plan::should_deregister_on_exit(row.github_runner_id, row.job_name.as_deref(), None);

    if let Ok(txn) = begin_write(&ctx.db).await {
        if let Ok(Some(current)) = ci_runners::Entity::find_by_id(runner_id).one(&txn).await {
            if RunnerStatus::parse(&current.status).is_ok_and(RunnerStatus::is_live) {
                let mut active: ci_runners::ActiveModel = current.into();
                active.status = Set(final_status.as_str().to_string());
                active.finished_at = Set(Some(now.into()));
                let _ = active.update(&txn).await;
            }
        }
        let _ = txn.commit().await;
    }

    if let Some(gh_id) = deregister_id {
        if let Ok(Some(pool)) = ci_runner_pools::Entity::find_by_id(pool_id)
            .one(&ctx.db)
            .await
        {
            if deregister_github_runner(ctx, &pool, gh_id).await {
                let _ = clear_github_runner_id(ctx, pool_id, gh_id).await;
            }
        }
    }

    events::publish_pool(ctx, pool_id).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nudge_agrupa_pools_e_nudge_all_promove_para_todos() {
        let supervisor = RunnerSupervisor::default();
        supervisor.nudge(3);
        supervisor.nudge(7);
        supervisor.nudge(3);
        let scope = supervisor.take_work();
        match scope {
            ReconcileScope::Pools(mut ids) => {
                ids.sort_unstable();
                assert_eq!(ids, vec![3, 7]);
            }
            ReconcileScope::All => panic!("esperava pools específicos"),
        }

        supervisor.nudge(5);
        supervisor.nudge_all();
        assert_eq!(supervisor.take_work(), ReconcileScope::All);
    }

    #[test]
    fn registra_apenas_um_wait_por_runner_vivo_e_cancela_por_pool() {
        let supervisor = RunnerSupervisor::default();
        let root = CancellationToken::new();
        let token1 = supervisor
            .try_register_wait(1, 10, &root)
            .expect("primeiro registro");
        assert!(supervisor.try_register_wait(1, 10, &root).is_none());
        let token2 = supervisor
            .try_register_wait(2, 20, &root)
            .expect("outro pool");
        assert_eq!(supervisor.active_wait_count(), 2);

        supervisor.cancel_pool_waits(1);
        assert!(token1.is_cancelled());
        assert!(!token2.is_cancelled());
        assert_eq!(supervisor.active_wait_count(), 1);

        root.cancel();
        assert!(token2.is_cancelled());
    }

    #[test]
    fn recuperacao_automatica_de_erro_vale_para_privado_e_exige_agente_online() {
        let now = Utc::now().into();
        let mut pool = ci_runner_pools::Model {
            id: 1,
            name: "privado".into(),
            probe_id: 10,
            github_connection_id: 2,
            scope: "repository".into(),
            repository: Some("dono/repo".into()),
            organization: None,
            runner_group_id: None,
            labels: "[]".into(),
            desired_runners: 1,
            image: "ghcr.io/actions/actions-runner:2.338.2".into(),
            cpus: None,
            memory: None,
            tool_cache: false,
            public_repository: false,
            public_ack_by: None,
            public_ack_at: None,
            enabled: true,
            status: PoolStatus::Error.as_str().into(),
            last_error: Some("sem permissão runner".into()),
            failures: 0,
            backoff_until: None,
            created_by: None,
            created_at: now,
            updated_at: now,
        };
        assert!(can_auto_recover_error(&pool, true, false, true));
        assert!(!can_auto_recover_error(&pool, false, false, true));
        assert!(!can_auto_recover_error(&pool, true, true, true));
        assert!(!can_auto_recover_error(&pool, true, false, false));
        pool.failures = 5;
        assert!(!can_auto_recover_error(&pool, true, false, true));
    }

    #[test]
    fn evento_probe_status_online_dispara_recuperacao_daquele_servidor() {
        let make = |event_type: &str, payload: serde_json::Value| DomainEvent {
            event_type: event_type.into(),
            payload,
            occurred_at: Utc::now().to_rfc3339(),
        };
        let online = make(
            PROBE_STATUS_EVENT,
            serde_json::json!({ "id": 7, "connected": true, "status": "online" }),
        );
        assert!(matches!(
            classify_probe_event(&online),
            ProbeWake::AgentOnline(7)
        ));
        let offline = make(
            PROBE_STATUS_EVENT,
            serde_json::json!({ "id": 7, "connected": false, "status": "offline" }),
        );
        assert!(matches!(
            classify_probe_event(&offline),
            ProbeWake::ReconcileAll
        ));
        let other = make("alerts:updated", serde_json::json!({}));
        assert!(matches!(classify_probe_event(&other), ProbeWake::Ignore));
    }
}
