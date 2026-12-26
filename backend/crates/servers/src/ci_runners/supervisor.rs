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

use agent_protocol::{
    docker::{
        ci_runners::{
            validate_runner_name, NativeRunnerCall, NativeRunnerStartRequest, RunnerChunk,
            RunnerContainer, RunnerExit, RunnerLimits, RunnerRuntime, RunnerStartRequest,
            RunnerStarted,
        },
        stacks::Secret,
        DockerError,
    },
    policy::Permission,
    Command,
};
use netmonitor_core::{
    agents::{hub::AgentHub, session::AgentSession, HostKey, PROBE_DELETED_EVENT},
    audit::{AuditAction, AuditActor, AuditEntryInput, AuditService, ResourceType},
    events::{DomainEvent, EventBus},
    models::{ci_runner_pools, ci_runners},
    shared::{
        errors::{AppError, AppResult},
        transaction::begin_write,
    },
};

use super::{
    demand, events,
    github::{self, Removal},
    hosts::{self as runner_hosts, HostLimits},
    plan::{self, Action},
    pools,
    store::{self, load_pool_runners, update_pool_state, PoolChange},
    PoolStatus, RunnerStatus,
};
use crate::{
    deploys::{access, connections},
    docker::hosts,
};

/// Relógio de segurança no backend (controle interno, não alimenta a tela).
pub const SAFETY_TICK: Duration = Duration::from_secs(30);

/// Tópico publicado quando um agente conecta ou desconecta.
const PROBE_STATUS_EVENT: &str = "probe:status";

/// Timeouts do transporte de runners nativos (espelham `docker/remote_engine.rs`).
const NATIVE_QUERY_TIMEOUT: Duration = Duration::from_secs(25);
const NATIVE_LIFECYCLE_TIMEOUT: Duration =
    Duration::from_secs(crate::docker::LIFECYCLE_TIMEOUT.as_secs() + 30);
const NATIVE_START_TIMEOUT: Duration = Duration::from_secs(35 * 60);
const NATIVE_WAIT_TIMEOUT: Duration = Duration::from_secs(24 * 60 * 60);

const NATIVE_PUBLIC_FORBIDDEN: &str =
    "Runners nativos não são permitidos em repositórios públicos por segurança (sem isolamento \
     de container). Torne o repositório privado ou use um pool Docker.";

/// Adaptador interno (SOLID/OCP) que despacha operações de runner pelo
/// runtime do pool: `Docker` → [`hosts::DockerHost`] (`RunnerHost`) e
/// `Native` → [`AgentSession`] (`Command::NativeRunner`, ADR 034).
#[derive(Clone)]
enum RunnerTransport {
    Docker(hosts::DockerHost),
    Native(Arc<AgentSession>),
}

impl RunnerTransport {
    fn resolve(ctx: &AppContext, probe_id: i64, runtime: RunnerRuntime) -> AppResult<Self> {
        match runtime {
            RunnerRuntime::Docker => {
                Ok(Self::Docker(hosts::resolve(ctx, HostKey::agent(probe_id))?))
            }
            RunnerRuntime::Native => {
                let session = AgentHub::from_context(ctx)?.get(probe_id).ok_or_else(|| {
                    AppError::service_unavailable(
                        "O agente deste servidor não está conectado à central",
                    )
                })?;
                Ok(Self::Native(session))
            }
        }
    }

    async fn list(&self) -> Result<Vec<RunnerContainer>, DockerError> {
        match self {
            Self::Docker(host) => host.runners.list_runners().await,
            Self::Native(session) => {
                let value = session
                    .request(
                        Command::NativeRunner {
                            call: NativeRunnerCall::List,
                        },
                        NATIVE_QUERY_TIMEOUT,
                    )
                    .await
                    .map_err(DockerError::from)?;
                decode_native(value)
            }
        }
    }

    async fn start(
        &self,
        pool: &ci_runner_pools::Model,
        name: String,
        jit_config: Secret,
        limits: RunnerLimits,
        events: mpsc::UnboundedSender<RunnerChunk>,
    ) -> Result<RunnerStarted, DockerError> {
        // Defesa em profundidade: cache de ferramentas sempre desligado em repo público.
        let tool_cache = pool.tool_cache && !pool.public_repository;
        match self {
            Self::Docker(host) => {
                let request = RunnerStartRequest {
                    pool_id: pool.id,
                    name,
                    image: pool.image.clone(),
                    jit_config,
                    limits,
                    tool_cache,
                };
                host.runners.start_runner(&request, events).await
            }
            Self::Native(session) => {
                let request = NativeRunnerStartRequest {
                    pool_id: pool.id,
                    name,
                    jit_config,
                    limits,
                    tool_cache,
                };
                request.validate()?;
                let cancel = CancellationToken::new();
                let value = session
                    .stream(
                        Command::NativeRunner {
                            call: NativeRunnerCall::Start { request },
                        },
                        NATIVE_START_TIMEOUT,
                        &cancel,
                        |chunk| {
                            if let Ok(chunk) = serde_json::from_value::<RunnerChunk>(chunk) {
                                let _ = events.send(chunk);
                            }
                        },
                    )
                    .await
                    .map_err(DockerError::from)?;
                decode_native(value)
            }
        }
    }

    async fn wait(
        &self,
        name: &str,
        events: mpsc::UnboundedSender<RunnerChunk>,
        cancel: CancellationToken,
    ) -> Result<RunnerExit, DockerError> {
        match self {
            Self::Docker(host) => host.runners.wait_runner(name, events, cancel).await,
            Self::Native(session) => {
                validate_runner_name(name)?;
                match session
                    .stream(
                        Command::NativeRunner {
                            call: NativeRunnerCall::Wait {
                                name: name.to_string(),
                            },
                        },
                        NATIVE_WAIT_TIMEOUT,
                        &cancel,
                        |chunk| {
                            if let Ok(chunk) = serde_json::from_value::<RunnerChunk>(chunk) {
                                let _ = events.send(chunk);
                            }
                        },
                    )
                    .await
                {
                    Ok(value) => decode_native(value),
                    Err(_) if cancel.is_cancelled() => Err(DockerError::Validation(
                        "Acompanhamento do runner cancelado".into(),
                    )),
                    Err(error) => Err(DockerError::from(error)),
                }
            }
        }
    }

    async fn stop(&self, name: &str) -> Result<(), DockerError> {
        match self {
            Self::Docker(host) => host.runners.stop_runner(name).await,
            Self::Native(session) => {
                validate_runner_name(name)?;
                session
                    .request(
                        Command::NativeRunner {
                            call: NativeRunnerCall::Stop {
                                name: name.to_string(),
                            },
                        },
                        NATIVE_LIFECYCLE_TIMEOUT,
                    )
                    .await
                    .map_err(DockerError::from)?;
                Ok(())
            }
        }
    }
}

fn decode_native<T: serde::de::DeserializeOwned>(
    value: serde_json::Value,
) -> Result<T, DockerError> {
    serde_json::from_value(value).map_err(|error| {
        tracing::debug!(%error, "falha ao decodificar resposta de runner nativo do agente");
        DockerError::Engine
    })
}

struct ActiveWait {
    pool_id: i64,
    cancel: CancellationToken,
    /// Desde quando o container não aparece mais de pé no agente.
    missing_since: Option<DateTime<Utc>>,
}

#[derive(Default)]
struct Inner {
    wake: Notify,
    pending_pools: Mutex<HashSet<i64>>,
    reconcile_all: AtomicBool,
    active_waits: Mutex<HashMap<i64, ActiveWait>>,
    active_starts: Mutex<HashSet<i64>>,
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
                missing_since: None,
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

    /// Marca a subida de `runner_id` como em curso até a guarda cair.
    fn track_start(&self, runner_id: i64) -> StartGuard {
        self.lock_starts().insert(runner_id);
        StartGuard {
            supervisor: self.clone(),
            runner_id,
        }
    }

    fn active_starts(&self) -> HashSet<i64> {
        self.lock_starts().clone()
    }

    /// Dos runners vivos, os que não estão de pé em `listed` mas têm
    /// explicação: a subida corre neste processo (`starting`), ou há um
    /// `RunnerWait` prestes a relatar a saída.
    fn accounted_absences(
        &self,
        runners: &[ci_runners::Model],
        listed: &[RunnerContainer],
        starting: &HashSet<i64>,
        now: DateTime<Utc>,
    ) -> HashSet<i64> {
        let alive: HashSet<&str> = listed
            .iter()
            .filter(|container| plan::is_container_alive(&container.state))
            .map(|container| container.name.as_str())
            .collect();
        let grace = chrono::Duration::seconds(plan::EXIT_REPORT_GRACE_SECS);
        let mut waits = self.lock_waits();
        let mut accounted = HashSet::new();
        for runner in runners {
            let wait = waits.get_mut(&runner.id);
            if alive.contains(runner.name.as_str()) {
                if let Some(wait) = wait {
                    wait.missing_since = None;
                }
                continue;
            }
            let exiting =
                wait.is_some_and(|wait| now - *wait.missing_since.get_or_insert(now) < grace);
            if exiting || starting.contains(&runner.id) {
                accounted.insert(runner.id);
            }
        }
        accounted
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

    fn lock_starts(&self) -> std::sync::MutexGuard<'_, HashSet<i64>> {
        self.inner
            .active_starts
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

struct StartGuard {
    supervisor: RunnerSupervisor,
    runner_id: i64,
}

impl Drop for StartGuard {
    fn drop(&mut self) {
        self.supervisor.lock_starts().remove(&self.runner_id);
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

    if let Err(error) = recover_interrupted_starts(&ctx, &supervisor, Utc::now()).await {
        tracing::warn!(%error, "falha ao recuperar subidas interrompidas de runners");
    }

    let mut bus_rx = EventBus::from_context(&ctx).ok().map(|bus| bus.subscribe());
    supervisor.nudge_all();

    loop {
        let scope = supervisor.take_work();
        if let Err(error) = reconcile(&ctx, &supervisor, scope, Utc::now(), &run_cancel).await {
            tracing::warn!(%error, "ciclo do supervisor de runners do GitHub falhou");
        }
        if let Some(change) = wait_for_trigger(&supervisor, &mut bus_rx).await {
            if change.online {
                if let Err(error) = pools::recover_pools_for_probe(&ctx, change.probe_id).await {
                    tracing::warn!(
                        probe_id = change.probe_id,
                        %error,
                        "falha ao liberar pools após reconexão do agente"
                    );
                }
            }
            events::publish_agent(&ctx, change.probe_id).await;
        }
    }
}

async fn wait_for_trigger(
    supervisor: &RunnerSupervisor,
    bus_rx: &mut Option<broadcast::Receiver<DomainEvent>>,
) -> Option<AgentChange> {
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
                    ProbeWake::NudgePool(pool_id) => {
                        supervisor.nudge(pool_id);
                        return None;
                    }
                    ProbeWake::Agent(change) => {
                        supervisor.nudge_all();
                        return Some(change);
                    }
                }
            }
        }
    }
}

/// Um agente conectou ou caiu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct AgentChange {
    probe_id: i64,
    online: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProbeWake {
    Ignore,
    ReconcileAll,
    NudgePool(i64),
    Agent(AgentChange),
}

fn classify_probe_event(event: &DomainEvent) -> ProbeWake {
    if event.event_type == PROBE_DELETED_EVENT {
        return ProbeWake::ReconcileAll;
    }
    if event.event_type == events::DEMAND_EVENT {
        return event
            .payload
            .get("poolId")
            .and_then(serde_json::Value::as_i64)
            .map_or(ProbeWake::ReconcileAll, ProbeWake::NudgePool);
    }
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
    probe_id.map_or(ProbeWake::ReconcileAll, |probe_id| {
        ProbeWake::Agent(AgentChange { probe_id, online })
    })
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
/// a vaga e limpar o registro no GitHub. Num processo que só voltou a liderar,
/// a tarefa pode seguir viva: essas ficam.
async fn recover_interrupted_starts(
    ctx: &AppContext,
    supervisor: &RunnerSupervisor,
    now: DateTime<Utc>,
) -> AppResult<()> {
    let stale = ci_runners::Entity::find()
        .filter(ci_runners::Column::Status.eq(RunnerStatus::Starting.as_str()))
        .filter(ci_runners::Column::Container.is_null())
        .all(&ctx.db)
        .await?;
    let starting = supervisor.active_starts();
    let mut touched_pools = HashSet::new();
    for runner in stale {
        if starting.contains(&runner.id) {
            continue;
        }
        store::close_runner(ctx, runner.id, now, |_, _| {
            (
                RunnerStatus::Lost,
                Some("A central reiniciou enquanto o runner estava subindo".to_string()),
            )
        })
        .await?;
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
            // Expande para todos os pools dos mesmos servidores (`probe_id`)
            // para garantir justiça FIFO entre repositórios da mesma máquina.
            let target = ci_runner_pools::Entity::find()
                .filter(ci_runner_pools::Column::Id.is_in(ids))
                .all(&ctx.db)
                .await?;
            let probe_ids: Vec<i64> = target
                .iter()
                .map(|pool| pool.probe_id)
                .collect::<HashSet<_>>()
                .into_iter()
                .collect();
            if probe_ids.is_empty() {
                Vec::new()
            } else {
                query
                    .filter(ci_runner_pools::Column::ProbeId.is_in(probe_ids))
                    .all(&ctx.db)
                    .await?
            }
        }
    };
    Ok(rows)
}

enum AgentProbeState {
    Offline,
    MissingPermission,
    Ready {
        listed: Option<Vec<RunnerContainer>>,
    },
}

async fn probe_agent(ctx: &AppContext, probe_id: i64, runtime: RunnerRuntime) -> AgentProbeState {
    let Ok(hub) = AgentHub::from_context(ctx) else {
        return AgentProbeState::Offline;
    };
    let Some(session) = hub.get(probe_id) else {
        return AgentProbeState::Offline;
    };
    let required = match runtime {
        RunnerRuntime::Docker => Permission::Runner,
        RunnerRuntime::Native => Permission::RunnerNative,
    };
    if !session.allows(required) {
        return AgentProbeState::MissingPermission;
    }
    let Ok(transport) = RunnerTransport::resolve(ctx, probe_id, runtime) else {
        return AgentProbeState::Offline;
    };
    match transport.list().await {
        Ok(containers) => AgentProbeState::Ready {
            listed: Some(containers),
        },
        Err(error) => {
            tracing::warn!(probe_id, %runtime, %error, "falha ao listar runners no agente");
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

/// Quantas vagas adicionais um pool `on_demand` pode consumir neste ciclo
/// antes da alocação FIFO (evita que um pool pausado, em erro ou em backoff
/// roube vaga de outro repositório no mesmo servidor).
fn eligible_on_demand_cap(
    pool: &ci_runner_pools::Model,
    runners: &[ci_runners::Model],
    agent_ready: bool,
    now: DateTime<Utc>,
) -> usize {
    if !agent_ready || !pool.enabled {
        return 0;
    }
    let status = PoolStatus::parse(&pool.status).unwrap_or(PoolStatus::Error);
    if matches!(status, PoolStatus::Removing | PoolStatus::Disabled) {
        return 0;
    }
    if demand::is_native_runtime(pool) && pool.public_repository {
        return 0;
    }
    if pool.public_repository && pool.public_ack_by.is_none() {
        return 0;
    }
    let crash_loop_retry = status == PoolStatus::Error && plan::error_retry_due(pool, runners, now);
    if (status == PoolStatus::Error && !crash_loop_retry)
        || (!crash_loop_retry && plan::is_crash_looping(pool, runners, now))
    {
        return 0;
    }

    let live: Vec<&ci_runners::Model> = runners
        .iter()
        .filter(|runner| runner.pool_id == pool.id)
        .filter(|runner| {
            RunnerStatus::parse(&runner.status).is_ok_and(RunnerStatus::is_live)
                && !runner.stop_requested
        })
        .collect();
    let max_cap = usize::try_from(pool.desired_runners.max(1)).unwrap_or(1);
    let free_slots = max_cap.saturating_sub(live.len());
    if free_slots == 0 {
        return 0;
    }
    let probing = live
        .iter()
        .any(|runner| runner.status == RunnerStatus::Starting.as_str());
    if crash_loop_retry {
        return usize::from(!probing);
    }
    if pool.failures > 0 {
        return match pool.backoff_until {
            Some(until) if until.with_timezone(&Utc) <= now => usize::from(!probing),
            _ => 0,
        };
    }
    free_slots
}

/// Executa uma rodada de reconciliação para o escopo pedido.
async fn reconcile(
    ctx: &AppContext,
    supervisor: &RunnerSupervisor,
    scope: ReconcileScope,
    now: DateTime<Utc>,
    run_cancel: &CancellationToken,
) -> AppResult<()> {
    // Expira demandas vencidas (TTL de 60 min) antes de planejar.
    match demand::expire_stale(&ctx.db, now).await {
        Ok(expired_pools) => {
            for pool_id in expired_pools {
                events::publish_pool(ctx, pool_id).await;
            }
        }
        Err(error) => {
            tracing::warn!(%error, "falha ao expirar demandas antigas de runners");
        }
    }

    if scope == ReconcileScope::All {
        if let Err(error) = events::forget_missing(ctx).await {
            tracing::warn!(%error, "falha ao descartar snapshots de pools excluídos");
        }
    }
    let pools = load_pools(ctx, scope).await?;
    if pools.is_empty() {
        return Ok(());
    }

    // O banco antes do agente: um runner que sobe entre as duas leituras tem de
    // aparecer na lista, não faltar nela.
    let starting = supervisor.active_starts();
    let mut runners_by_pool: HashMap<i64, Vec<ci_runners::Model>> = HashMap::new();
    for pool in &pools {
        runners_by_pool.insert(pool.id, load_pool_runners(ctx, pool.id).await?);
    }

    // Consulta cada par (agente, runtime) uma vez por ciclo.
    let mut probe_states: HashMap<(i64, RunnerRuntime), AgentProbeState> = HashMap::new();
    for pool in &pools {
        let key = (pool.probe_id, demand::pool_runtime(pool));
        if let std::collections::hash_map::Entry::Vacant(entry) = probe_states.entry(key) {
            let state = probe_agent(ctx, key.0, key.1).await;
            entry.insert(state);
        }
    }

    let probe_ids: Vec<i64> = pools
        .iter()
        .map(|pool| pool.probe_id)
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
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

    let (fixed_pools, mut on_demand_pools): (Vec<_>, Vec<_>) = pools
        .into_iter()
        .partition(|pool| !demand::is_on_demand(pool));

    // 1. Pools `fixed` mantêm o comportamento atual (id crescente).
    let default_host_limits = HostLimits::default();
    for pool in fixed_pools {
        let probe_id = pool.probe_id;
        let runtime = demand::pool_runtime(&pool);
        let state = probe_states
            .get(&(probe_id, runtime))
            .unwrap_or(&AgentProbeState::Offline);
        let host_limit = host_limits_map
            .get(&probe_id)
            .unwrap_or(&default_host_limits);
        let host_budget = budgets.entry(probe_id).or_default();
        let runners = runners_by_pool.remove(&pool.id).unwrap_or_default();
        if let Err(error) = reconcile_pool(
            ctx,
            supervisor,
            pool,
            runners,
            &starting,
            state,
            host_limit,
            host_budget,
            0,
            now,
            run_cancel,
        )
        .await
        {
            tracing::warn!(%error, "falha ao reconciliar pool de runners");
        }
    }

    // 2. Pools `on_demand`: distribuem o orçamento restante de cada `probe_id`
    //    em ordem estrita FIFO pelo `received_at` mais antigo.
    if on_demand_pools.is_empty() {
        return Ok(());
    }
    let on_demand_ids: Vec<i64> = on_demand_pools.iter().map(|pool| pool.id).collect();
    let queued_slots = demand::list_queued_slots(&ctx.db, &on_demand_ids, now).await?;
    let mut queued_counts: HashMap<i64, usize> = HashMap::new();
    let mut oldest_queued: HashMap<i64, DateTime<Utc>> = HashMap::new();
    for slot in &queued_slots {
        *queued_counts.entry(slot.pool_id).or_default() += 1;
        oldest_queued
            .entry(slot.pool_id)
            .and_modify(|ts| {
                if slot.received_at < *ts {
                    *ts = slot.received_at;
                }
            })
            .or_insert(slot.received_at);
    }

    // Calcula a alocação FIFO por `probe_id`.
    let mut pool_probe_map: HashMap<i64, i64> = HashMap::new();
    let mut caps_by_probe: HashMap<i64, HashMap<i64, usize>> = HashMap::new();
    for pool in &on_demand_pools {
        pool_probe_map.insert(pool.id, pool.probe_id);
        let runtime = demand::pool_runtime(pool);
        let agent_ready = matches!(
            probe_states.get(&(pool.probe_id, runtime)),
            Some(AgentProbeState::Ready { .. })
        );
        let runners = runners_by_pool
            .get(&pool.id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let cap = eligible_on_demand_cap(pool, runners, agent_ready, now);
        caps_by_probe
            .entry(pool.probe_id)
            .or_default()
            .insert(pool.id, cap);
    }

    let mut fifo_budgets: HashMap<i64, usize> = HashMap::new();
    for (probe_id, pool_caps) in &caps_by_probe {
        let probe_budget = budgets.get(probe_id).copied().unwrap_or(0);
        let probe_slots: Vec<demand::QueuedDemandSlot> = queued_slots
            .iter()
            .copied()
            .filter(|slot| pool_probe_map.get(&slot.pool_id) == Some(probe_id))
            .collect();
        for (pool_id, grant) in demand::allocate_fifo_slots(&probe_slots, pool_caps, probe_budget) {
            fifo_budgets.insert(pool_id, grant);
        }
    }

    // Ordena os pools `on_demand` pela demanda mais antiga (desempate por id).
    on_demand_pools.sort_by_key(|pool| {
        (
            oldest_queued
                .get(&pool.id)
                .copied()
                .unwrap_or(DateTime::<Utc>::MAX_UTC),
            pool.id,
        )
    });

    for pool in on_demand_pools {
        let probe_id = pool.probe_id;
        let runtime = demand::pool_runtime(&pool);
        let state = probe_states
            .get(&(probe_id, runtime))
            .unwrap_or(&AgentProbeState::Offline);
        let host_limit = host_limits_map
            .get(&probe_id)
            .unwrap_or(&default_host_limits);
        let pending_demand = queued_counts.get(&pool.id).copied().unwrap_or(0);
        let probe_remaining = budgets.get(&probe_id).copied().unwrap_or(0);
        let grant = fifo_budgets
            .get(&pool.id)
            .copied()
            .unwrap_or(0)
            .min(probe_remaining);
        let mut pool_budget = grant;
        let runners = runners_by_pool.remove(&pool.id).unwrap_or_default();
        if let Err(error) = reconcile_pool(
            ctx,
            supervisor,
            pool,
            runners,
            &starting,
            state,
            host_limit,
            &mut pool_budget,
            pending_demand,
            now,
            run_cancel,
        )
        .await
        {
            tracing::warn!(%error, "falha ao reconciliar pool sob demanda de runners");
        }
        let consumed = grant.saturating_sub(pool_budget);
        if let Some(total) = budgets.get_mut(&probe_id) {
            *total = total.saturating_sub(consumed);
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn reconcile_pool(
    ctx: &AppContext,
    supervisor: &RunnerSupervisor,
    mut pool: ci_runner_pools::Model,
    runners: Vec<ci_runners::Model>,
    starting: &HashSet<i64>,
    agent_state: &AgentProbeState,
    host_limit: &HostLimits,
    host_budget: &mut usize,
    pending_demand: usize,
    now: DateTime<Utc>,
    run_cancel: &CancellationToken,
) -> AppResult<()> {
    let pool_id = pool.id;
    let runtime = demand::pool_runtime(&pool);
    let (agent_online, listed, permission_missing) = match agent_state {
        AgentProbeState::Offline => (false, None, false),
        AgentProbeState::MissingPermission => (true, None, true),
        AgentProbeState::Ready { listed } => (true, listed.as_deref(), false),
    };

    let mut changed = false;

    if permission_missing
        && pool.enabled
        && pool.status != PoolStatus::Removing.as_str()
        && (pool.desired_runners > 0 || demand::is_on_demand(&pool))
    {
        let message = match runtime {
            RunnerRuntime::Docker => {
                "A política do agente não libera runners: acrescente `runner` ao AGENT_ALLOW \
                 do servidor"
            }
            RunnerRuntime::Native => {
                "A política do agente não libera runners nativos: acrescente `runner_native` \
                 ao AGENT_ALLOW do servidor"
            }
        }
        .to_string();
        if pool.last_error.as_deref() != Some(message.as_str())
            || pool.status != PoolStatus::Error.as_str()
        {
            pool = update_pool_state(ctx, &pool, PoolStatus::Error, PoolChange::error(message))
                .await?;
            changed = true;
        }
    }

    // Re-conferência de política de PR de fork em repositório público (ADR 029 §2.8).
    let mut fork_verified = !pool.public_repository;
    let mut unverified_reason = None;
    if pool.public_repository && pool.enabled && pool.status != PoolStatus::Removing.as_str() {
        match recheck_public_fork_policy(ctx, &pool).await {
            ForkCheck::Allowed => {
                fork_verified = true;
                // Sem falha contada, a mensagem só pode ser a da conferência
                // que não respondeu — e agora respondeu.
                if pool.status != PoolStatus::Error.as_str()
                    && pool.failures == 0
                    && pool.last_error.is_some()
                {
                    let status = PoolStatus::parse(&pool.status)?;
                    let change = PoolChange {
                        last_error: Some(None),
                        ..PoolChange::default()
                    };
                    pool = update_pool_state(ctx, &pool, status, change).await?;
                    changed = true;
                }
            }
            ForkCheck::Refused(reason) => {
                if pool.status != PoolStatus::Error.as_str()
                    || pool.last_error.as_deref() != Some(reason.as_str())
                {
                    pool =
                        update_pool_state(ctx, &pool, PoolStatus::Error, PoolChange::error(reason))
                            .await?;
                    changed = true;
                }
            }
            ForkCheck::Indeterminate(reason) => {
                // Falha transitória ao consultar o GitHub: não abre runner novo neste ciclo.
                unverified_reason = Some(reason);
            }
        }
    }

    // Recupera automaticamente pools em `error` por falta de permissão ou
    // política de fork (nunca por laço de quebra) assim que o agente volta
    // pronto e a política é confirmada.
    if can_auto_recover_error(&pool, agent_online, permission_missing, fork_verified) {
        let change = PoolChange {
            last_error: Some(None),
            ..PoolChange::default()
        };
        update_pool_state(ctx, &pool, PoolStatus::Starting, change).await?;
        changed = true;
    }

    // As conferências acima falam com o agente e o GitHub: o operador pode ter
    // pausado ou removido o pool nesse meio.
    let Some(current) = ci_runner_pools::Entity::find_by_id(pool_id)
        .one(&ctx.db)
        .await?
    else {
        events::publish_deleted(ctx, pool_id);
        return Ok(());
    };
    pool = current;
    let accounted = listed
        .map(|listed| supervisor.accounted_absences(&runners, listed, starting, now))
        .unwrap_or_default();
    let actions = plan::plan_with_demand(
        &pool,
        &runners,
        listed,
        &accounted,
        agent_online && !permission_missing,
        pending_demand,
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

    let mut failed_now = false;
    let mut github_failed = false;
    let mut claimed_count: usize = 0;
    for action in actions {
        match action {
            Action::MarkLost { runner_id } => {
                supervisor.cancel_wait(runner_id);
                let closed = close_missing_runner(ctx, pool_id, runner_id, now).await?;
                failed_now |= closed.is_some_and(|row| row.status == RunnerStatus::Failed.as_str());
                changed = true;
            }
            Action::Deregister { github_runner_id } => {
                // Um pedido que falhou basta por ciclo: insistir com os outros
                // seguraria os demais pools e gastaria o limite da API.
                if github_failed {
                    continue;
                }
                match release_from_github(ctx, &pool, github_runner_id).await {
                    Release::Done => changed = true,
                    Release::Busy => {}
                    Release::Failed(_) => github_failed = true,
                }
            }
            Action::Adopt { name } => {
                let container_id = listed_by_name
                    .get(name.as_str())
                    .map(|container| container.container.clone());
                let adopted = store::adopt_runner(ctx, pool_id, &name, container_id, now).await?;
                ensure_wait(
                    ctx,
                    supervisor,
                    pool_id,
                    pool.probe_id,
                    runtime,
                    adopted.id,
                    adopted.name,
                    run_cancel,
                );
                changed = true;
            }
            Action::Stop { runner_id } => {
                if let Some(runner) = runners_by_id.get(&runner_id) {
                    if stop_runner_container(ctx, supervisor, &pool, runner, false, now).await {
                        changed = true;
                    }
                }
            }
            Action::Retire { runner_id } => {
                if retire_runner(ctx, supervisor, &pool, runner_id, now).await? {
                    changed = true;
                }
            }
            Action::Backoff { until } => {
                pool = update_pool_state(
                    ctx,
                    &pool,
                    PoolStatus::parse(&pool.status).unwrap_or(PoolStatus::Degraded),
                    PoolChange {
                        backoff_until: Some(Some(until)),
                        ..PoolChange::default()
                    },
                )
                .await?;
                changed = true;
            }
            Action::Start => {
                // A falha apurada neste ciclo ainda vai agendar o backoff.
                if failed_now {
                    continue;
                }
                if !fork_verified {
                    if let Some(reason) = unverified_reason.take() {
                        if pool.last_error.as_deref() != Some(reason.as_str()) {
                            let status = PoolStatus::parse(&pool.status)?;
                            let change = PoolChange::error(reason);
                            update_pool_state(ctx, &pool, status, change).await?;
                            changed = true;
                        }
                    }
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
                let claimed_demand_id = if demand::is_on_demand(&pool) {
                    let Some(claimed) = demand::claim_oldest_queued(&ctx.db, pool_id, now).await?
                    else {
                        continue;
                    };
                    claimed_count += 1;
                    Some(claimed.id)
                } else {
                    None
                };
                *host_budget -= 1;
                let created = store::insert_starting_runner(ctx, &pool).await?;
                spawn_start_runner(
                    ctx.clone(),
                    supervisor.clone(),
                    pool.clone(),
                    created,
                    host_limit.limits.clone(),
                    claimed_demand_id,
                    run_cancel.clone(),
                );
                changed = true;
            }
            Action::DeletePool => {
                let left = store::left_on_github(ctx, pool_id).await?;
                if !left.is_empty() {
                    if !plan::removal_cleanup_expired(&pool, now) {
                        tracing::warn!(
                            pool_id,
                            left = left.len(),
                            "runners ainda no GitHub: a remoção do pool tenta de novo"
                        );
                        continue;
                    }
                    audit_left_on_github(ctx, &pool, &left).await;
                }
                supervisor.cancel_pool_waits(pool_id);
                store::delete_pool(ctx, pool_id).await?;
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
                    runtime,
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
    let remaining_demand = pending_demand.saturating_sub(claimed_count);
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
    let recovered_by_capacity = if demand::is_on_demand(&current_pool) {
        ready_count > 0
    } else {
        ready_count >= desired
    };
    let mut effective_pool = current_pool.clone();
    if agent_online
        && !permission_missing
        && fork_verified
        && current_pool.enabled
        && current_pool.status == PoolStatus::Error.as_str()
        && recovered_by_capacity
    {
        effective_pool.status = PoolStatus::Healthy.as_str().to_string();
        effective_pool.failures = 0;
        effective_pool.backoff_until = None;
    }

    let next_status = plan::pool_status_with_demand(
        &effective_pool,
        &fresh_runners,
        agent_online,
        remaining_demand,
        now,
    );
    let crash_looping = next_status == PoolStatus::Error
        && plan::is_crash_looping(&current_pool, &fresh_runners, now);
    let change = if next_status == PoolStatus::Healthy {
        PoolChange {
            last_error: current_pool.last_error.is_some().then_some(None),
            failures: (current_pool.failures != 0).then_some(0),
            backoff_until: current_pool.backoff_until.is_some().then_some(None),
        }
    } else if crash_looping {
        PoolChange {
            last_error: current_pool.last_error.is_none().then(|| {
                Some(
                    "Pool em contenção após 5 falhas em 10 minutos. Uma nova tentativa automática \
                     acontecerá ao fim do intervalo."
                        .to_string(),
                )
            }),
            failures: None,
            backoff_until: current_pool
                .backoff_until
                .is_none()
                .then(|| Some(plan::next_error_retry_at(now))),
        }
    } else {
        PoolChange::default()
    };

    if current_pool.status != next_status.as_str() || !change.is_empty() {
        update_pool_state(ctx, &current_pool, next_status, change).await?;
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
    /// O GitHub não respondeu: o motivo, para a tela.
    Indeterminate(String),
}

impl ForkCheck {
    /// Uma recusa do GitHub precisa do operador; indisponibilidade, só de tempo.
    fn from_error(error: &AppError) -> Self {
        if error.status().is_server_error() {
            Self::Indeterminate(format!(
                "Não deu para conferir o repositório público no GitHub ({error}). A central tenta \
                 de novo sozinha."
            ))
        } else {
            Self::Refused(format!(
                "O GitHub recusou a conferência do repositório público: {error}. Confira em \
                 Deploys → Conexões se o GitHub App segue instalado e com acesso ao repositório."
            ))
        }
    }
}

const PUBLIC_WITHOUT_TERMS: &str =
    "O repositório ficou público no GitHub, e este pool foi criado com ele privado. Para usar \
     runners nele, remova o pool e crie outro: a criação confere a aprovação de PR de fork e pede \
     o termo de repositório público.";

async fn recheck_public_fork_policy(ctx: &AppContext, pool: &ci_runner_pools::Model) -> ForkCheck {
    if demand::is_native_runtime(pool) {
        return ForkCheck::Refused(NATIVE_PUBLIC_FORBIDDEN.into());
    }
    if pool.public_ack_by.is_none() {
        return ForkCheck::Refused(PUBLIC_WITHOUT_TERMS.into());
    }
    let Some(repository) = pool.repository.as_deref() else {
        return ForkCheck::Refused("Pool de repositório público sem repositório definido".into());
    };
    match fork_policy(ctx, pool, repository).await {
        Ok(Ok(())) => ForkCheck::Allowed,
        Ok(Err(reason)) => ForkCheck::Refused(reason),
        Err(error) => {
            tracing::warn!(pool_id = pool.id, %error, "falha ao conferir a política de fork do repositório público");
            ForkCheck::from_error(&error)
        }
    }
}

async fn fork_policy(
    ctx: &AppContext,
    pool: &ci_runner_pools::Model,
    repository: &str,
) -> AppResult<Result<(), String>> {
    let connection = connections::find(&ctx.db, pool.github_connection_id).await?;
    if !connection.can_manage_runners {
        return Ok(Err(
            "O GitHub App perdeu a permissão Administration (Read & write): conceda novamente \
             para retomar os runners."
                .into(),
        ));
    }
    let client = access::runners_client(&connection, repository).await?;
    let approval = github::fork_approval(&client, repository).await?;
    Ok(plan::evaluate_fork_policy(
        true,
        Some(&approval.approval_policy),
    ))
}

/// Registra os runners que ficaram no GitHub de um pool já apagado aqui.
async fn audit_left_on_github(
    ctx: &AppContext,
    pool: &ci_runner_pools::Model,
    left: &[ci_runners::Model],
) {
    let names: Vec<&str> = left.iter().map(|runner| runner.name.as_str()).collect();
    let description = format!(
        "Pool de runners '{}' removido, mas o GitHub não confirmou a remoção de: {}. Remova-os em \
         {} → Settings → Actions → Runners",
        pool.name,
        names.join(", "),
        pool.repository.as_deref().unwrap_or("repositório")
    );
    tracing::warn!(pool_id = pool.id, "{description}");
    let logged = AuditService::new(&ctx.db)
        .log(
            AuditActor::default(),
            AuditEntryInput {
                action: AuditAction::Delete,
                resource_type: ResourceType::Deploy,
                resource_id: Some(pool.id),
                resource_label: Some(pool.name.clone()),
                description: Some(description),
                changes: None,
            },
        )
        .await;
    if let Err(error) = logged {
        tracing::warn!(pool_id = pool.id, %error, "falha ao auditar runners que ficaram no GitHub");
    }
}

/// O resultado de tirar um runner do GitHub.
enum Release {
    Done,
    /// O GitHub recusou: há um job rodando nele.
    Busy,
    Failed(AppError),
}

impl Release {
    const fn is_done(&self) -> bool {
        matches!(self, Self::Done)
    }
}

async fn remove_on_github(
    ctx: &AppContext,
    pool: &ci_runner_pools::Model,
    github_runner_id: i64,
) -> AppResult<Removal> {
    let Some(repository) = pool.repository.as_deref() else {
        return Ok(Removal::Removed);
    };
    let connection = connections::find(&ctx.db, pool.github_connection_id).await?;
    let client = access::runners_client(&connection, repository).await?;
    github::delete_runner(&client, repository, github_runner_id).await
}

/// Tira o runner do GitHub e esquece o id dele.
async fn release_from_github(
    ctx: &AppContext,
    pool: &ci_runner_pools::Model,
    github_runner_id: i64,
) -> Release {
    let removed = match remove_on_github(ctx, pool, github_runner_id).await {
        Ok(Removal::Removed) => store::clear_github_runner_id(ctx, pool.id, github_runner_id).await,
        Ok(Removal::Busy) => {
            tracing::debug!(
                pool_id = pool.id,
                github_runner_id,
                "o GitHub recusou remover o runner"
            );
            return Release::Busy;
        }
        Err(error) => Err(error),
    };
    match removed {
        Ok(()) => Release::Done,
        Err(error) => {
            tracing::warn!(
                pool_id = pool.id,
                github_runner_id,
                %error,
                "falha ao remover runner no GitHub"
            );
            Release::Failed(error)
        }
    }
}

/// Tira do GitHub um runner encerrado que nunca pegou job.
async fn release_if_unused(ctx: &AppContext, runner: &ci_runners::Model) {
    let Some(github_id) =
        plan::should_deregister_on_exit(runner.github_runner_id, runner.job_name.as_deref(), None)
    else {
        return;
    };
    match pools::find(&ctx.db, runner.pool_id).await {
        Ok(pool) => {
            release_from_github(ctx, &pool, github_id).await;
        }
        Err(error) => {
            tracing::warn!(runner = %runner.name, %error, "runner encerrado sem pool para o GitHub");
        }
    }
}

/// Dispensa um runner sem job. O GitHub decide primeiro: ele recusa remover
/// quem está com um job, e quem saiu de lá não recebe mais nenhum.
async fn retire_runner(
    ctx: &AppContext,
    supervisor: &RunnerSupervisor,
    pool: &ci_runner_pools::Model,
    runner_id: i64,
    now: DateTime<Utc>,
) -> AppResult<bool> {
    let Some(mut runner) = ci_runners::Entity::find_by_id(runner_id)
        .one(&ctx.db)
        .await?
        .filter(plan::may_retire)
    else {
        return Ok(false);
    };
    let mut released = false;
    if let Some(github_id) = runner.github_runner_id {
        match release_from_github(ctx, pool, github_id).await {
            Release::Done => {
                released = true;
                runner.github_runner_id = None;
            }
            Release::Busy => return Ok(false),
            // Fora do ar: o próximo ciclo tenta de novo.
            Release::Failed(error) if error.status().is_server_error() => return Ok(false),
            // Sem acesso ao GitHub, esperar por ele deixaria o pool pausado com
            // runners de pé para sempre: vale o que o log do runner diz.
            Release::Failed(_) => {}
        }
    }
    Ok(stop_runner_container(ctx, supervisor, pool, &runner, !released, now).await)
}

async fn stop_runner_container(
    ctx: &AppContext,
    supervisor: &RunnerSupervisor,
    pool: &ci_runner_pools::Model,
    runner: &ci_runners::Model,
    only_without_job: bool,
    now: DateTime<Utc>,
) -> bool {
    let Ok(transport) = RunnerTransport::resolve(ctx, pool.probe_id, demand::pool_runtime(pool))
    else {
        return false;
    };
    match store::mark_stopping(ctx, runner.id, only_without_job).await {
        Ok(true) => {}
        Ok(false) => return false,
        Err(error) => {
            tracing::warn!(pool_id = pool.id, runner = %runner.name, %error, "falha ao marcar a parada do runner");
            return false;
        }
    }
    if let Err(error) = transport.stop(&runner.name).await {
        tracing::warn!(
            pool_id = pool.id,
            runner = %runner.name,
            %error,
            "falha ao parar runner no agente"
        );
        return false;
    }
    supervisor.cancel_wait(runner.id);
    match store::close_runner(ctx, runner.id, now, |_, _| (RunnerStatus::Stopped, None)).await {
        Ok(Some(closed)) => release_if_unused(ctx, &closed).await,
        Ok(None) => {}
        Err(error) => {
            tracing::warn!(pool_id = pool.id, runner = %runner.name, %error, "falha ao gravar a parada do runner");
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
    claimed_demand_id: Option<i64>,
    run_cancel: CancellationToken,
) {
    let guard = supervisor.track_start(runner.id);
    tokio::spawn(async move {
        let _guard = guard;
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
            let now = Utc::now();
            if let Some(demand_id) = claimed_demand_id {
                let pool_blocked = ci_runner_pools::Entity::find_by_id(pool.id)
                    .one(&ctx.db)
                    .await
                    .ok()
                    .flatten()
                    .is_none_or(|row| !row.enabled || row.status == PoolStatus::Error.as_str());
                if !pool_blocked {
                    if let Err(requeue_err) =
                        demand::release_dispatched_demand(&ctx.db, demand_id, now).await
                    {
                        tracing::warn!(
                            pool_id = pool.id,
                            demand_id,
                            %requeue_err,
                            "falha ao devolver demanda para a fila após erro de subida"
                        );
                    }
                }
            }
            fail_starting_runner(&ctx, runner.id, &message, now).await;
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

    // Última defesa antes de pedir o JIT (ADR 029 §2.8 / ADR 034 §4):
    // a visibilidade e a política valem como estão agora no GitHub.
    if demand::is_native_runtime(pool) {
        if pool.public_repository || !github::visibility(&client, repository).await?.private {
            store::block_pool(ctx, pool.id, NATIVE_PUBLIC_FORBIDDEN, true).await?;
            return Err(AppError::validation(NATIVE_PUBLIC_FORBIDDEN));
        }
    } else {
        if !pool.public_repository && !github::visibility(&client, repository).await?.private {
            store::block_pool(ctx, pool.id, PUBLIC_WITHOUT_TERMS, true).await?;
            return Err(AppError::validation(PUBLIC_WITHOUT_TERMS));
        }
        if pool.public_repository {
            let approval = github::fork_approval(&client, repository).await?;
            if let Err(reason) = plan::evaluate_fork_policy(true, Some(&approval.approval_policy)) {
                store::block_pool(ctx, pool.id, &reason, false).await?;
                return Err(AppError::validation(reason));
            }
        }
    }

    if !store::advance_start(ctx, pool.id, runner.id, |_| {}).await? {
        abandon_start(ctx, pool, runner, None, None).await;
        return Ok(());
    }
    let labels = demand::effective_labels(&pool.runtime, &pools::stored_labels(pool));
    let jit = github::generate_jit(&client, repository, &runner.name, &labels).await?;

    // Salva o `github_runner_id` antes do `RunnerStart` (nunca grava `jit.config`).
    let github_id = jit.runner_id;
    let saved = store::advance_start(ctx, pool.id, runner.id, |active| {
        active.github_runner_id = Set(Some(github_id));
    })
    .await?;
    if !saved {
        abandon_start(ctx, pool, runner, Some(github_id), None).await;
        return Ok(());
    }

    let runtime = demand::pool_runtime(pool);
    let transport = RunnerTransport::resolve(ctx, pool.probe_id, runtime)?;
    let limits = pools::stored_limits(pool).capped_by(host_limits);
    let (pull_tx, mut pull_rx) = mpsc::unbounded_channel::<RunnerChunk>();
    let drain = tokio::spawn(async move { while pull_rx.recv().await.is_some() {} });
    let started = transport
        .start(pool, runner.name.clone(), jit.config, limits, pull_tx)
        .await;
    let _ = drain.await;
    let started = started?;

    let started_at = Utc::now();
    let saved = store::advance_start(ctx, pool.id, runner.id, |active| {
        active.container = Set(Some(started.container));
        active.started_at = Set(Some(started_at.into()));
    })
    .await?;
    if !saved {
        abandon_start(ctx, pool, runner, Some(github_id), Some(&transport)).await;
        return Ok(());
    }

    events::publish_pool(ctx, pool.id).await;
    ensure_wait(
        ctx,
        supervisor,
        pool.id,
        pool.probe_id,
        runtime,
        runner.id,
        runner.name.clone(),
        run_cancel,
    );
    Ok(())
}

/// Desfaz uma subida que deixou de valer no meio (pool pausado ou removido,
/// parada pedida). `started_on` é o transporte onde o runner já subiu.
async fn abandon_start(
    ctx: &AppContext,
    pool: &ci_runner_pools::Model,
    runner: &ci_runners::Model,
    github_id: Option<i64>,
    started_on: Option<&RunnerTransport>,
) {
    if let Some(transport) = started_on {
        if let Err(error) = transport.stop(&runner.name).await {
            tracing::warn!(
                pool_id = pool.id,
                runner = %runner.name,
                %error,
                "falha ao parar o runner de uma subida cancelada"
            );
        }
    }
    if let Some(github_id) = github_id {
        if !release_from_github(ctx, pool, github_id).await.is_done() {
            // O id volta à linha, se ela existir, para o ciclo insistir.
            let kept = store::modify_runner(ctx, runner.id, |_, active| {
                active.github_runner_id = Set(Some(github_id));
                true
            })
            .await;
            if !matches!(kept, Ok(Some(_))) {
                tracing::warn!(
                    pool_id = pool.id,
                    runner = %runner.name,
                    github_id,
                    "runner de um pool removido ficou registrado no GitHub"
                );
            }
        }
    }
    let closed = store::close_runner(ctx, runner.id, Utc::now(), |_, _| {
        (RunnerStatus::Stopped, None)
    })
    .await;
    if let Err(error) = closed {
        tracing::warn!(pool_id = pool.id, runner = %runner.name, %error, "falha ao gravar a subida cancelada");
    }
    events::publish_pool(ctx, pool.id).await;
}

async fn fail_starting_runner(ctx: &AppContext, runner_id: i64, message: &str, now: DateTime<Utc>) {
    let closed = store::close_runner(ctx, runner_id, now, |_, _| {
        (RunnerStatus::Failed, Some(message.to_string()))
    })
    .await;
    match closed {
        Ok(Some(runner)) => {
            release_if_unused(ctx, &runner).await;
            record_pool_failure(ctx, runner.pool_id, message, now).await;
            events::publish_pool(ctx, runner.pool_id).await;
        }
        // Parado enquanto subia: a falha não é do pool.
        Ok(None) => {}
        Err(error) => tracing::warn!(runner_id, %error, "falha ao gravar o erro da subida"),
    }
}

fn agent_connected(ctx: &AppContext, probe_id: i64) -> bool {
    AgentHub::from_context(ctx)
        .ok()
        .is_some_and(|hub| hub.get(probe_id).is_some())
}

async fn record_pool_failure(ctx: &AppContext, pool_id: i64, message: &str, now: DateTime<Utc>) {
    let runners = load_pool_runners(ctx, pool_id).await.unwrap_or_default();
    let pending = demand::queued_counts_by_pool(&ctx.db, &[pool_id], now)
        .await
        .ok()
        .and_then(|counts| counts.get(&pool_id).copied())
        .unwrap_or(0);
    let recorded = store::modify_pool(ctx, pool_id, |current, active| {
        let mut preview = current.clone();
        preview.failures = current.failures.saturating_add(1);
        let online = agent_connected(ctx, current.probe_id);
        let status = plan::pool_status_with_demand(&preview, &runners, online, pending, now);
        let retry_at = if status == PoolStatus::Error {
            plan::next_error_retry_at(now)
        } else {
            plan::next_backoff_until(preview.failures, now)
        };
        active.status = Set(status.as_str().to_string());
        PoolChange {
            last_error: Some(Some(message.to_string())),
            failures: Some(preview.failures),
            backoff_until: Some(Some(retry_at)),
        }
        .apply(active);
        true
    })
    .await;
    if let Err(error) = recorded {
        tracing::warn!(pool_id, %error, "falha ao contar a falha do pool de runners");
    }
}

async fn reset_pool_health(ctx: &AppContext, pool_id: i64, now: DateTime<Utc>) {
    let runners = load_pool_runners(ctx, pool_id).await.unwrap_or_default();
    let pending = demand::queued_counts_by_pool(&ctx.db, &[pool_id], now)
        .await
        .ok()
        .and_then(|counts| counts.get(&pool_id).copied())
        .unwrap_or(0);
    let reset = store::modify_pool(ctx, pool_id, |current, active| {
        if !current.enabled || current.status == PoolStatus::Disabled.as_str() {
            return false;
        }
        let mut preview = current.clone();
        if preview.status == PoolStatus::Error.as_str() {
            preview.status = PoolStatus::Starting.as_str().to_string();
        }
        preview.failures = 0;
        preview.backoff_until = None;
        let online = agent_connected(ctx, current.probe_id);
        let status = plan::pool_status_with_demand(&preview, &runners, online, pending, now);
        if current.failures == 0
            && current.backoff_until.is_none()
            && current.last_error.is_none()
            && current.status == status.as_str()
        {
            return false;
        }
        active.status = Set(status.as_str().to_string());
        PoolChange {
            last_error: Some(None),
            failures: Some(0),
            backoff_until: Some(None),
        }
        .apply(active);
        true
    })
    .await;
    if let Err(error) = reset {
        tracing::warn!(pool_id, %error, "falha ao limpar as falhas do pool de runners");
    }
}

#[allow(clippy::too_many_arguments)]
fn ensure_wait(
    ctx: &AppContext,
    supervisor: &RunnerSupervisor,
    pool_id: i64,
    probe_id: i64,
    runtime: RunnerRuntime,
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
            runtime,
            runner_id,
            runner_name,
            cancel,
        )
        .await;
    });
}

#[allow(clippy::too_many_arguments)]
async fn wait_runner_loop(
    ctx: AppContext,
    supervisor: RunnerSupervisor,
    pool_id: i64,
    probe_id: i64,
    runtime: RunnerRuntime,
    runner_id: i64,
    runner_name: String,
    cancel: CancellationToken,
) {
    let Ok(transport) = RunnerTransport::resolve(&ctx, probe_id, runtime) else {
        return;
    };
    let (chunk_tx, mut chunk_rx) = mpsc::unbounded_channel::<RunnerChunk>();
    let chunk_ctx = ctx.clone();
    let consumer = tokio::spawn(async move {
        while let Some(chunk) = chunk_rx.recv().await {
            apply_runner_chunk(&chunk_ctx, pool_id, runner_id, chunk, Utc::now()).await;
        }
    });

    let wait_result = transport.wait(&runner_name, chunk_tx, cancel.clone()).await;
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
            match close_missing_runner(&ctx, pool_id, runner_id, Utc::now()).await {
                Ok(Some(runner)) => {
                    release_if_unused(&ctx, &runner).await;
                    events::publish_pool(&ctx, pool_id).await;
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(pool_id, runner = %runner_name, %error, "falha ao encerrar runner que sumiu");
                }
            }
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
        let row = ci_runners::Entity::find_by_id(runner_id)
            .lock_exclusive()
            .one(&txn)
            .await;
        if let Ok(Some(row)) = row {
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
    let closed = store::close_runner(ctx, runner_id, now, |current, active| {
        active.job_name = Set(current.job_name.clone().or_else(|| exit.job.clone()));
        active.job_result = Set(current.job_result.clone().or_else(|| exit.result.clone()));
        plan::exit_outcome(current.stop_requested, current.job_name.is_some(), exit)
    })
    .await;
    let runner = match closed {
        Ok(Some(runner)) => runner,
        Ok(None) => return,
        Err(error) => {
            tracing::warn!(pool_id, runner_id, %error, "falha ao gravar a saída do runner");
            return;
        }
    };
    release_if_unused(ctx, &runner).await;
    match RunnerStatus::parse(&runner.status) {
        Ok(RunnerStatus::Failed) => {
            let reason = runner
                .error
                .as_deref()
                .unwrap_or("Runner encerrou inesperadamente");
            record_pool_failure(ctx, pool_id, reason, now).await;
        }
        Ok(RunnerStatus::Finished) => reset_pool_health(ctx, pool_id, now).await,
        _ => {}
    }
    events::publish_pool(ctx, pool_id).await;
}

/// Encerra um runner cujo container sumiu sem relatar a saída, contando a
/// falha no pool quando for o caso ([`plan::missing_outcome`]).
async fn close_missing_runner(
    ctx: &AppContext,
    pool_id: i64,
    runner_id: i64,
    now: DateTime<Utc>,
) -> AppResult<Option<ci_runners::Model>> {
    let closed = store::close_runner(ctx, runner_id, now, |current, _| {
        plan::missing_outcome(current)
    })
    .await?;
    if let Some(runner) = &closed {
        if let (true, Some(reason)) = (
            runner.status == RunnerStatus::Failed.as_str(),
            runner.error.as_deref(),
        ) {
            record_pool_failure(ctx, pool_id, reason, now).await;
        }
    }
    Ok(closed)
}

#[cfg(test)]
mod tests {
    use agent_protocol::{Body, Command, DockerCall, Envelope, Outcome};
    use netmonitor_core::{
        agents::session::{testing::hello, AgentSession},
        models::{audit_logs, deploy_github_connections, probes},
    };
    use sea_orm::{ConnectOptions, Database};
    use serde_json::json;

    use super::*;
    use crate::migrations::{MigratorTrait, TestMigrator};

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

    /// Pool privado num agente, com uma conexão cuja chave não abre: nenhum
    /// teste chega à rede do GitHub.
    async fn insert_pool(ctx: &AppContext) -> ci_runner_pools::Model {
        let agent = probes::ActiveModel {
            name: Set("srv".into()),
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
            app_id: Set(1),
            app_slug: Set("app".into()),
            client_id: Set("Iv1".into()),
            private_key_encrypted: Set("ilegível".into()),
            installation_id: Set(Some(7)),
            can_write: Set(false),
            can_manage_runners: Set(true),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .expect("conexão");
        ci_runner_pools::ActiveModel {
            name: Set("ci".into()),
            probe_id: Set(agent.id),
            github_connection_id: Set(connection.id),
            scope: Set("repository".into()),
            repository: Set(Some("dono/repo".into())),
            labels: Set("[]".into()),
            desired_runners: Set(1),
            image: Set("ghcr.io/actions/actions-runner:2.338.2".into()),
            tool_cache: Set(false),
            public_repository: Set(false),
            enabled: Set(true),
            status: Set(PoolStatus::Starting.as_str().into()),
            failures: Set(0),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .expect("pool")
    }

    async fn insert_runner(
        ctx: &AppContext,
        pool_id: i64,
        name: &str,
        status: RunnerStatus,
        github_id: Option<i64>,
    ) -> ci_runners::Model {
        ci_runners::ActiveModel {
            pool_id: Set(pool_id),
            github_runner_id: Set(github_id),
            name: Set(format!("netmonitor-{name}")),
            container: Set(Some(format!("cid-{name}"))),
            status: Set(status.as_str().into()),
            stop_requested: Set(false),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .expect("runner")
    }

    async fn stored_pool(ctx: &AppContext, id: i64) -> Option<ci_runner_pools::Model> {
        ci_runner_pools::Entity::find_by_id(id)
            .one(&ctx.db)
            .await
            .expect("pool")
    }

    async fn stored_runner(ctx: &AppContext, id: i64) -> ci_runners::Model {
        ci_runners::Entity::find_by_id(id)
            .one(&ctx.db)
            .await
            .expect("runner")
            .expect("existe")
    }

    /// Um agente conectado que responde `RunnerList` com `listed` e anota os
    /// containers que mandaram parar.
    fn connect_agent(
        ctx: &AppContext,
        probe_id: i64,
        listed: Vec<RunnerContainer>,
    ) -> Arc<Mutex<Vec<String>>> {
        let (tx, mut requests) = mpsc::channel::<Envelope>(32);
        let session = Arc::new(AgentSession::new(
            probe_id,
            "srv",
            hello(vec![Permission::Read, Permission::Runner]),
            tx,
        ));
        AgentHub::from_context(ctx)
            .expect("hub")
            .register(session.clone());
        let stopped: Arc<Mutex<Vec<String>>> = Arc::default();
        let log = stopped.clone();
        tokio::spawn(async move {
            while let Some(request) = requests.recv().await {
                let Body::Request {
                    command: Command::Docker { call },
                    ..
                } = request.body
                else {
                    continue;
                };
                let value = match call {
                    DockerCall::RunnerList => json!(listed),
                    DockerCall::RunnerStop { name } => {
                        log.lock().expect("lista").push(name);
                        json!(null)
                    }
                    // `RunnerWait` fica em aberto, como num runner de pé.
                    _ => continue,
                };
                session.handle(Envelope::reply(
                    request.id,
                    Body::Response {
                        outcome: Outcome::Ok { value },
                    },
                ));
            }
        });
        stopped
    }

    fn running(runner: &ci_runners::Model) -> RunnerContainer {
        RunnerContainer {
            name: runner.name.clone(),
            pool_id: runner.pool_id,
            container: runner.container.clone().unwrap_or_default(),
            state: "running".into(),
            created_at: None,
        }
    }

    #[tokio::test]
    async fn decisao_com_foto_antiga_nao_desfaz_a_remocao_nem_a_pausa() {
        let ctx = test_ctx().await;
        let decided_on = insert_pool(&ctx).await;
        pools::update(
            &ctx.db,
            decided_on.id,
            &crate::dtos::ci_runners::RunnerPoolPatch {
                enabled: Some(false),
                ..Default::default()
            },
        )
        .await
        .expect("pausa");
        let change = PoolChange::error("antigo");
        let kept = update_pool_state(&ctx, &decided_on, PoolStatus::Error, change)
            .await
            .expect("pausado");
        assert_eq!(kept.status, PoolStatus::Disabled.as_str());
        assert!(kept.last_error.is_none());

        pools::request_removal(&ctx.db, decided_on.id)
            .await
            .expect("remoção");
        record_pool_failure(&ctx, decided_on.id, "falhou", Utc::now()).await;
        reset_pool_health(&ctx, decided_on.id, Utc::now()).await;
        let stored = stored_pool(&ctx, decided_on.id).await.expect("existe");
        assert_eq!(stored.status, PoolStatus::Removing.as_str());
        assert_eq!(stored.failures, 0);
    }

    #[tokio::test]
    async fn subida_e_barrada_depois_de_pausar_ou_apagar_o_pool() {
        let ctx = test_ctx().await;
        let pool = insert_pool(&ctx).await;
        let runner = insert_runner(&ctx, pool.id, "a", RunnerStatus::Starting, None).await;
        let save = |active: &mut ci_runners::ActiveModel| active.github_runner_id = Set(Some(9));
        assert!(store::advance_start(&ctx, pool.id, runner.id, save)
            .await
            .expect("vale"));

        store::mark_stopping(&ctx, runner.id, false)
            .await
            .expect("parada");
        assert!(!store::advance_start(&ctx, pool.id, runner.id, save)
            .await
            .expect("parado"));
        store::delete_pool(&ctx, pool.id).await.expect("apaga");
        assert!(!store::advance_start(&ctx, pool.id, runner.id, save)
            .await
            .expect("apagado"));
    }

    #[tokio::test]
    async fn subida_cancelada_para_o_container_que_ja_subiu() {
        let ctx = test_ctx().await;
        let pool = insert_pool(&ctx).await;
        let runner = insert_runner(&ctx, pool.id, "a", RunnerStatus::Starting, None).await;
        let stopped = connect_agent(&ctx, pool.probe_id, Vec::new());
        let host = hosts::resolve(&ctx, HostKey::agent(pool.probe_id)).expect("host");
        let transport = RunnerTransport::Docker(host);

        abandon_start(&ctx, &pool, &runner, Some(9), Some(&transport)).await;

        assert_eq!(*stopped.lock().expect("lista"), vec![runner.name.clone()]);
        let stored = stored_runner(&ctx, runner.id).await;
        assert_eq!(stored.status, RunnerStatus::Stopped.as_str());
        assert_eq!(
            stored.github_runner_id,
            Some(9),
            "o GitHub não confirmou: o id fica para o ciclo insistir"
        );
    }

    #[tokio::test]
    async fn container_que_some_ao_subir_conta_falha_e_agenda_backoff() {
        let ctx = test_ctx().await;
        let pool = insert_pool(&ctx).await;
        let runner = insert_runner(&ctx, pool.id, "a", RunnerStatus::Starting, None).await;
        let now = Utc::now();
        close_missing_runner(&ctx, pool.id, runner.id, now)
            .await
            .expect("encerra");
        let stored = stored_pool(&ctx, pool.id).await.expect("existe");
        assert_eq!(stored.failures, 1);
        assert!(stored.last_error.expect("motivo").contains("sumiu"));
        assert!(stored.backoff_until.expect("backoff") > now);
        // O segundo aviso do mesmo sumiço não conta de novo.
        close_missing_runner(&ctx, pool.id, runner.id, now)
            .await
            .expect("já encerrado");
        assert_eq!(
            stored_pool(&ctx, pool.id).await.expect("existe").failures,
            1
        );
    }

    #[tokio::test]
    async fn pool_pausado_dispensa_o_ocioso_e_poupa_quem_pegou_job() {
        let ctx = test_ctx().await;
        let pool = insert_pool(&ctx).await;
        let idle = insert_runner(&ctx, pool.id, "idle", RunnerStatus::Idle, Some(1)).await;
        let late = insert_runner(&ctx, pool.id, "late", RunnerStatus::Busy, Some(2)).await;
        let stopped = connect_agent(&ctx, pool.probe_id, vec![running(&idle), running(&late)]);
        let supervisor = RunnerSupervisor::default();

        for runner in [&idle, &late] {
            retire_runner(&ctx, &supervisor, &pool, runner.id, Utc::now())
                .await
                .expect("dispensa");
        }

        assert_eq!(*stopped.lock().expect("lista"), vec![idle.name.clone()]);
        let stored = stored_runner(&ctx, idle.id).await;
        assert_eq!(stored.status, RunnerStatus::Stopped.as_str());
        let stored = stored_runner(&ctx, late.id).await;
        assert_eq!(stored.status, RunnerStatus::Busy.as_str());
        assert!(!stored.stop_requested);
    }

    #[tokio::test]
    async fn remocao_espera_o_github_por_prazo_e_audita_o_que_sobrou() {
        let ctx = test_ctx().await;
        let pool = insert_pool(&ctx).await;
        insert_runner(&ctx, pool.id, "a", RunnerStatus::Stopped, Some(5)).await;
        pools::request_removal(&ctx.db, pool.id)
            .await
            .expect("remoção");
        let supervisor = RunnerSupervisor::default();
        let cancel = CancellationToken::new();
        let now = Utc::now();

        reconcile(&ctx, &supervisor, ReconcileScope::All, now, &cancel)
            .await
            .expect("ciclo");
        assert!(stored_pool(&ctx, pool.id).await.is_some());

        let late = now + chrono::Duration::seconds(plan::REMOVAL_CLEANUP_SECS + 1);
        reconcile(&ctx, &supervisor, ReconcileScope::All, late, &cancel)
            .await
            .expect("ciclo");
        assert!(stored_pool(&ctx, pool.id).await.is_none());
        let audited = audit_logs::Entity::find()
            .all(&ctx.db)
            .await
            .expect("auditoria");
        assert!(audited
            .iter()
            .filter_map(|row| row.description.as_deref())
            .any(|text| text.contains("netmonitor-a")));
    }

    #[tokio::test]
    async fn runner_fora_da_lista_so_e_perdido_sem_explicacao() {
        let ctx = test_ctx().await;
        let pool = insert_pool(&ctx).await;
        let runner = insert_runner(&ctx, pool.id, "a", RunnerStatus::Busy, None).await;
        let runners = [runner.clone()];
        let supervisor = RunnerSupervisor::default();
        let now = Utc::now();
        let none = HashSet::new();
        assert!(supervisor
            .accounted_absences(&runners, &[], &none, now)
            .is_empty());

        let guard = supervisor.track_start(runner.id);
        let starting = supervisor.active_starts();
        assert!(supervisor
            .accounted_absences(&runners, &[], &starting, now)
            .contains(&runner.id));
        drop(guard);
        assert!(supervisor.active_starts().is_empty());

        // Com o acompanhamento aberto, espera o relato dele, mas não para sempre.
        let root = CancellationToken::new();
        supervisor.try_register_wait(pool.id, runner.id, &root);
        let grace = chrono::Duration::seconds(plan::EXIT_REPORT_GRACE_SECS);
        let absent = |at| {
            !supervisor
                .accounted_absences(&runners, &[], &none, at)
                .is_empty()
        };
        assert!(absent(now));
        assert!(!absent(now + grace));
        // Visto de pé, o prazo recomeça.
        supervisor.accounted_absences(&runners, &[running(&runner)], &none, now + grace);
        assert!(absent(now + grace));
    }

    #[tokio::test]
    async fn repositorio_que_ficou_publico_sem_termo_bloqueia_o_pool() {
        let ctx = test_ctx().await;
        let pool = insert_pool(&ctx).await;
        store::block_pool(&ctx, pool.id, PUBLIC_WITHOUT_TERMS, true)
            .await
            .expect("bloqueia");
        let blocked = stored_pool(&ctx, pool.id).await.expect("existe");
        assert!(blocked.public_repository);
        assert_eq!(blocked.status, PoolStatus::Error.as_str());
        assert!(matches!(
            recheck_public_fork_policy(&ctx, &blocked).await,
            ForkCheck::Refused(reason) if reason == PUBLIC_WITHOUT_TERMS
        ));
    }

    #[test]
    fn recusa_do_github_pede_acao_e_queda_so_espera() {
        assert!(matches!(
            ForkCheck::from_error(&AppError::not_found("sem acesso")),
            ForkCheck::Refused(reason) if reason.contains("Conexões")
        ));
        assert!(matches!(
            ForkCheck::from_error(&AppError::service_unavailable("fora")),
            ForkCheck::Indeterminate(reason) if reason.contains("fora")
        ));
    }

    #[tokio::test]
    async fn excluir_o_agente_descarta_os_snapshots_dele() {
        let ctx = test_ctx().await;
        let pool = insert_pool(&ctx).await;
        events::publish_agent(&ctx, pool.probe_id).await;
        let bus = EventBus::from_context(&ctx).expect("bus");
        assert_eq!(bus.current_snapshots().len(), 2);
        events::forget_missing(&ctx)
            .await
            .expect("nada a descartar");
        assert_eq!(bus.current_snapshots().len(), 2);

        store::delete_pool(&ctx, pool.id).await.expect("pool");
        probes::Entity::delete_by_id(pool.probe_id)
            .exec(&ctx.db)
            .await
            .expect("agente");
        let mut rx = bus.subscribe();
        events::forget_missing(&ctx).await.expect("descarta");
        assert!(bus.current_snapshots().is_empty());
        let notice = rx.try_recv().expect("aviso às abas");
        assert_eq!(notice.payload, json!({ "id": pool.id, "deleted": true }));
    }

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
            runtime: "docker".into(),
            scaling_mode: "fixed".into(),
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
            ProbeWake::Agent(AgentChange {
                probe_id: 7,
                online: true
            })
        ));
        let offline = make(
            PROBE_STATUS_EVENT,
            serde_json::json!({ "id": 7, "connected": false, "status": "offline" }),
        );
        assert!(matches!(
            classify_probe_event(&offline),
            ProbeWake::Agent(AgentChange {
                probe_id: 7,
                online: false
            })
        ));
        let deleted = make(PROBE_DELETED_EVENT, serde_json::json!({ "id": 7 }));
        assert_eq!(classify_probe_event(&deleted), ProbeWake::ReconcileAll);
        let other = make("alerts:updated", serde_json::json!({}));
        assert!(matches!(classify_probe_event(&other), ProbeWake::Ignore));

        let demand_pool = make(events::DEMAND_EVENT, serde_json::json!({ "poolId": 12 }));
        assert_eq!(classify_probe_event(&demand_pool), ProbeWake::NudgePool(12));
        let demand_all = make(events::DEMAND_EVENT, serde_json::json!({ "probeId": 7 }));
        assert_eq!(classify_probe_event(&demand_all), ProbeWake::ReconcileAll);
    }

    fn connect_native_agent(
        ctx: &AppContext,
        probe_id: i64,
        policy: Vec<Permission>,
        listed: Vec<RunnerContainer>,
    ) -> Arc<Mutex<Vec<String>>> {
        let (tx, mut requests) = mpsc::channel::<Envelope>(32);
        let session = Arc::new(AgentSession::new(probe_id, "win-srv", hello(policy), tx));
        AgentHub::from_context(ctx)
            .expect("hub")
            .register(session.clone());
        let stopped: Arc<Mutex<Vec<String>>> = Arc::default();
        let log = stopped.clone();
        tokio::spawn(async move {
            while let Some(request) = requests.recv().await {
                let Body::Request {
                    command: Command::NativeRunner { call },
                    ..
                } = request.body
                else {
                    continue;
                };
                match call {
                    NativeRunnerCall::List => {
                        session.handle(Envelope::reply(
                            request.id,
                            Body::Response {
                                outcome: Outcome::Ok {
                                    value: json!(listed),
                                },
                            },
                        ));
                    }
                    NativeRunnerCall::Start { request: req } => {
                        session.handle(Envelope::reply(
                            request.id,
                            Body::Response {
                                outcome: Outcome::Ok {
                                    value: json!(RunnerStarted {
                                        name: req.name,
                                        container: "pid-4242".into(),
                                        image_digest: None,
                                    }),
                                },
                            },
                        ));
                    }
                    NativeRunnerCall::Wait { name: _ } => {
                        session.handle(Envelope::reply(
                            request.id,
                            Body::Chunk {
                                data: json!(RunnerChunk::Listening),
                            },
                        ));
                        session.handle(Envelope::reply(
                            request.id,
                            Body::Response {
                                outcome: Outcome::Ok {
                                    value: json!(RunnerExit {
                                        exit_code: Some(0),
                                        job: Some("build-win".into()),
                                        result: Some("Succeeded".into()),
                                    }),
                                },
                            },
                        ));
                    }
                    NativeRunnerCall::Stop { name } => {
                        log.lock().expect("lista").push(name);
                        session.handle(Envelope::reply(
                            request.id,
                            Body::Response {
                                outcome: Outcome::Ok { value: json!(null) },
                            },
                        ));
                    }
                    NativeRunnerCall::Readiness => {}
                }
            }
        });
        stopped
    }

    #[tokio::test]
    async fn transporte_nativo_usa_permissao_runner_native_e_comandos_nativos() {
        let ctx = test_ctx().await;
        let mut pool = insert_pool(&ctx).await;
        let mut active: ci_runner_pools::ActiveModel = pool.clone().into();
        active.runtime = Set("native".into());
        active.scaling_mode = Set(demand::SCALING_ON_DEMAND.into());
        pool = active.update(&ctx.db).await.expect("update");

        // Agente só com `runner` (sem `runner_native`): pool nativo entra em erro.
        connect_native_agent(&ctx, pool.probe_id, vec![Permission::Runner], Vec::new());
        let supervisor = RunnerSupervisor::default();
        let cancel = CancellationToken::new();
        reconcile(&ctx, &supervisor, ReconcileScope::All, Utc::now(), &cancel)
            .await
            .expect("reconcile");
        let errored = stored_pool(&ctx, pool.id).await.expect("pool");
        assert_eq!(errored.status, PoolStatus::Error.as_str());
        assert!(errored
            .last_error
            .as_deref()
            .is_some_and(|msg| msg.contains("runner_native")));

        // Agente com `runner_native` (e sem `runner` nem Docker): pool recupera para Healthy.
        let stopped = connect_native_agent(
            &ctx,
            pool.probe_id,
            vec![Permission::RunnerNative],
            Vec::new(),
        );
        reconcile(&ctx, &supervisor, ReconcileScope::All, Utc::now(), &cancel)
            .await
            .expect("reconcile");
        let healthy = stored_pool(&ctx, pool.id).await.expect("pool");
        assert_eq!(healthy.status, PoolStatus::Healthy.as_str());

        // Testa transporte nativo: start, wait (chunk + exit) e stop.
        let transport = RunnerTransport::resolve(&ctx, pool.probe_id, RunnerRuntime::Native)
            .expect("transport");
        let (tx, _rx) = mpsc::unbounded_channel();
        let started = transport
            .start(
                &healthy,
                "netmonitor-win-1-abc123".into(),
                Secret::new("jit-token-seguro"),
                RunnerLimits::default(),
                tx,
            )
            .await
            .expect("start");
        assert_eq!(started.container, "pid-4242");

        let (wait_tx, mut wait_rx) = mpsc::unbounded_channel();
        let exit = transport
            .wait("netmonitor-win-1-abc123", wait_tx, CancellationToken::new())
            .await
            .expect("wait");
        assert_eq!(wait_rx.try_recv().ok(), Some(RunnerChunk::Listening));
        assert_eq!(exit.result.as_deref(), Some("Succeeded"));

        transport
            .stop("netmonitor-win-1-abc123")
            .await
            .expect("stop");
        assert_eq!(
            *stopped.lock().expect("lista"),
            vec!["netmonitor-win-1-abc123".to_string()]
        );
    }

    #[tokio::test]
    async fn pool_nativo_recusa_repositorio_publico_mesmo_com_termo() {
        let ctx = test_ctx().await;
        let pool = insert_pool(&ctx).await;
        let mut active: ci_runner_pools::ActiveModel = pool.into();
        active.runtime = Set("native".into());
        active.public_repository = Set(true);
        active.public_ack_by = Set(Some("admin".into()));
        let pool = active.update(&ctx.db).await.expect("update");

        assert!(matches!(
            recheck_public_fork_policy(&ctx, &pool).await,
            ForkCheck::Refused(reason) if reason == NATIVE_PUBLIC_FORBIDDEN
        ));
    }

    #[tokio::test]
    async fn fila_fifo_atende_repositorios_na_ordem_de_chegada_sob_max_runners_1() {
        use netmonitor_core::models::{ci_runner_demand, ci_runner_hosts};

        let ctx = test_ctx().await;
        let base_pool = insert_pool(&ctx).await;
        let probe_id = base_pool.probe_id;
        let conn_id = base_pool.github_connection_id;

        // Configura o host para no máximo 1 runner simultâneo.
        ci_runner_hosts::ActiveModel {
            probe_id: Set(probe_id),
            max_runners: Set(1),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .expect("host limits");

        // Converte pool A (id mais baixo) para on_demand nativo e cria pools B e C no mesmo host.
        let mut a_active: ci_runner_pools::ActiveModel = base_pool.into();
        a_active.name = Set("repo-a".into());
        a_active.repository = Set(Some("dono/repo-a".into()));
        a_active.runtime = Set("native".into());
        a_active.scaling_mode = Set(demand::SCALING_ON_DEMAND.into());
        a_active.status = Set(PoolStatus::Healthy.as_str().into());
        let pool_a = a_active.update(&ctx.db).await.expect("pool_a");

        let make_pool = |name: &str, repo: &str| ci_runner_pools::ActiveModel {
            name: Set(name.into()),
            probe_id: Set(probe_id),
            github_connection_id: Set(conn_id),
            scope: Set("repository".into()),
            repository: Set(Some(repo.into())),
            labels: Set("[]".into()),
            desired_runners: Set(1),
            image: Set("ghcr.io/actions/actions-runner:2.338.2".into()),
            tool_cache: Set(false),
            public_repository: Set(false),
            enabled: Set(true),
            status: Set(PoolStatus::Healthy.as_str().into()),
            failures: Set(0),
            runtime: Set("native".into()),
            scaling_mode: Set(demand::SCALING_ON_DEMAND.into()),
            ..Default::default()
        };
        let pool_b = make_pool("repo-b", "dono/repo-b")
            .insert(&ctx.db)
            .await
            .expect("pool_b");
        let pool_c = make_pool("repo-c", "dono/repo-c")
            .insert(&ctx.db)
            .await
            .expect("pool_c");

        connect_native_agent(&ctx, probe_id, vec![Permission::RunnerNative], Vec::new());

        // Chegam demandas na ordem: C (t=10), B (t=20), A (t=30).
        let now = Utc::now();
        let insert_demand = |pool_id: i64, job_id: i64, offset_secs: i64| {
            let received = now - chrono::Duration::seconds(100 - offset_secs);
            ci_runner_demand::ActiveModel {
                pool_id: Set(pool_id),
                github_job_id: Set(job_id),
                job_name: Set(Some(format!("job-{job_id}"))),
                labels: Set("[\"self-hosted\",\"netmonitor\",\"windows\"]".into()),
                status: Set(demand::DEMAND_QUEUED.into()),
                received_at: Set(received.into()),
                expires_at: Set((now + chrono::Duration::seconds(3600)).into()),
                created_at: Set(received.into()),
                updated_at: Set(received.into()),
                ..Default::default()
            }
        };
        let d_c = insert_demand(pool_c.id, 3001, 10)
            .insert(&ctx.db)
            .await
            .expect("d_c");
        let d_b = insert_demand(pool_b.id, 2001, 20)
            .insert(&ctx.db)
            .await
            .expect("d_b");
        let d_a = insert_demand(pool_a.id, 1001, 30)
            .insert(&ctx.db)
            .await
            .expect("d_a");

        // Mesmo acordando só o pool A (menor id!), a fila FIFO da máquina dá a
        // única vaga ao pool C (chegou primeiro em t=10).
        let supervisor = RunnerSupervisor::default();
        let cancel = CancellationToken::new();
        reconcile(
            &ctx,
            &supervisor,
            ReconcileScope::Pools(vec![pool_a.id]),
            now,
            &cancel,
        )
        .await
        .expect("reconcile");

        let c_runners = ci_runners::Entity::find()
            .filter(ci_runners::Column::PoolId.eq(pool_c.id))
            .all(&ctx.db)
            .await
            .expect("runners c");
        let b_runners = ci_runners::Entity::find()
            .filter(ci_runners::Column::PoolId.eq(pool_b.id))
            .all(&ctx.db)
            .await
            .expect("runners b");
        let a_runners = ci_runners::Entity::find()
            .filter(ci_runners::Column::PoolId.eq(pool_a.id))
            .all(&ctx.db)
            .await
            .expect("runners a");

        assert_eq!(c_runners.len(), 1, "pool C chegou primeiro e ganha a vaga");
        assert!(b_runners.is_empty(), "pool B aguarda sua vez na fila FIFO");
        assert!(a_runners.is_empty(), "pool A aguarda sua vez na fila FIFO");

        // A demanda de B e A seguem `queued` (a de C foi consumida para `dispatched`).
        let d_b_row = ci_runner_demand::Entity::find_by_id(d_b.id)
            .one(&ctx.db)
            .await
            .expect("d_b")
            .expect("existe");
        let d_a_row = ci_runner_demand::Entity::find_by_id(d_a.id)
            .one(&ctx.db)
            .await
            .expect("d_a")
            .expect("existe");
        let d_c_row = ci_runner_demand::Entity::find_by_id(d_c.id)
            .one(&ctx.db)
            .await
            .expect("d_c")
            .expect("existe");
        assert_eq!(d_b_row.status, demand::DEMAND_QUEUED);
        assert_eq!(d_a_row.status, demand::DEMAND_QUEUED);
        // A tarefa assíncrona de start de C pode ainda estar rodando ou ter
        // falhado na chave ilegível; de qualquer forma C foi o único escolhido.
        assert!(
            d_c_row.status == demand::DEMAND_DISPATCHED || d_c_row.status == demand::DEMAND_QUEUED
        );
    }
}
