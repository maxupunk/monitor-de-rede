//! Limites de runners por servidor (ADR 029).
//!
//! Cada servidor (agente) tem uma linha opcional em `ci_runner_hosts` com o
//! limite geral de runners simultâneos (`max_runners`, padrão 2, de 0 a 32) e
//! tetos opcionais por runner (`runner_cpus` / `runner_memory`). Sem linha,
//! vale [`HostLimits::default`].
//!
//! Reduzir o limite não interrompe runners em execução: eles são efêmeros e o
//! supervisor apenas deixa de abrir novos até a contagem caber no teto.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use loco_rs::app::AppContext;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, Set,
    TransactionSession, TransactionTrait,
};

use agent_protocol::{
    docker::ci_runners::{parse_memory, RunnerLimits, RunnerToolStatus, MAX_RUNNERS_PER_HOST},
    policy::Permission,
};
use netmonitor_core::{
    agents::{hub::AgentHub, HostKey},
    build::compare_release,
    models::{ci_runner_hosts, ci_runner_pools, ci_runners},
    shared::{
        errors::{AppError, AppResult},
        transaction::begin_write,
    },
};

use super::{events, pools, supervisor::RunnerSupervisor, PoolStatus, RunnerStatus};
use crate::{
    docker::hosts as docker_hosts,
    dtos::ci_runners::RunnerHostInput,
    views::ci_runners::{PoolAgent, RunnerHostView},
};

/// TTL do cache em memória de ferramentas detectadas em agentes Windows nativos.
const NATIVE_TOOLS_TTL: Duration = Duration::from_secs(60);
/// Timeout por agente ao hidratar `RunnerHostView.tools` (maior que `TOOL_TIMEOUT = 5 s`
/// da detecção paralela no agente + folga de rede, sem travar `GET /api/deploys/runners`).
const NATIVE_TOOLS_TIMEOUT: Duration = Duration::from_secs(7);

#[derive(Clone)]
struct CachedNativeTools {
    tools: Vec<RunnerToolStatus>,
    fetched_at: Instant,
}

/// Cache leve por `AppContext` (`shared_store`, sem `static` de domínio — ADR 028)
/// das ferramentas detectadas em agentes Windows conectados com `runner_native`.
#[derive(Clone, Default)]
struct NativeToolsCache {
    entries: Arc<Mutex<HashMap<i64, CachedNativeTools>>>,
}

impl NativeToolsCache {
    fn from_context(ctx: &AppContext) -> Self {
        if let Some(existing) = ctx.shared_store.get::<Self>() {
            return existing;
        }
        let fresh = Self::default();
        ctx.shared_store.insert(fresh.clone());
        fresh
    }

    fn get_fresh(&self, probe_id: i64, now: Instant) -> Option<Vec<RunnerToolStatus>> {
        let guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .get(&probe_id)
            .filter(|entry| now.saturating_duration_since(entry.fetched_at) < NATIVE_TOOLS_TTL)
            .map(|entry| entry.tools.clone())
    }

    fn get_stale(&self, probe_id: i64) -> Option<Vec<RunnerToolStatus>> {
        let guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.get(&probe_id).map(|entry| entry.tools.clone())
    }

    fn insert(&self, probe_id: i64, tools: Vec<RunnerToolStatus>, now: Instant) {
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert(
            probe_id,
            CachedNativeTools {
                tools,
                fetched_at: now,
            },
        );
    }
}

/// Atualiza o cache de ferramentas nativas (usado por `readiness.rs` ao obter
/// um `RunnerReadiness` fresco do agente Windows).
pub(crate) fn cache_native_tools(ctx: &AppContext, probe_id: i64, tools: &[RunnerToolStatus]) {
    NativeToolsCache::from_context(ctx).insert(probe_id, tools.to_vec(), Instant::now());
}

/// Hidrata `PoolAgent.tools` para agentes Windows online com `runner_native`,
/// usando cache com TTL curto (`60 s`) e consultas paralelas com timeout curto
/// (`3 s`) para nunca bloquear `GET /api/deploys/runners` nem agentes offline.
async fn hydrate_native_tools(
    ctx: &AppContext,
    agents: &mut HashMap<i64, PoolAgent>,
    only_probe: Option<i64>,
) {
    let Ok(hub) = AgentHub::from_context(ctx) else {
        return;
    };
    let cache = NativeToolsCache::from_context(ctx);
    let now = Instant::now();
    let mut to_fetch = Vec::new();

    for (&probe_id, agent) in agents.iter_mut() {
        if only_probe.is_some_and(|target| target != probe_id) {
            continue;
        }
        if !agent.online || !agent.supports_native {
            continue;
        }
        let allows_native = hub
            .get(probe_id)
            .is_some_and(|session| session.allows(Permission::RunnerNative));
        if !allows_native {
            continue;
        }
        if let Some(fresh) = cache.get_fresh(probe_id, now) {
            agent.tools = fresh;
        } else {
            to_fetch.push(probe_id);
        }
    }

    if to_fetch.is_empty() {
        return;
    }

    let results = futures::future::join_all(to_fetch.into_iter().map(|probe_id| {
        let ctx = ctx.clone();
        async move {
            let Ok(host) = docker_hosts::resolve(&ctx, HostKey::agent(probe_id)) else {
                return (probe_id, None);
            };
            let outcome = tokio::time::timeout(
                NATIVE_TOOLS_TIMEOUT,
                host.native_runners.native_runner_readiness(),
            )
            .await;
            match outcome {
                Ok(Ok(readiness)) => (probe_id, Some(readiness.tools)),
                _ => (probe_id, None),
            }
        }
    }))
    .await;

    let fetched_at = Instant::now();
    for (probe_id, fetched) in results {
        let Some(agent) = agents.get_mut(&probe_id) else {
            continue;
        };
        if let Some(tools) = fetched {
            cache.insert(probe_id, tools.clone(), fetched_at);
            agent.tools = tools;
        } else if let Some(stale) = cache.get_stale(probe_id) {
            agent.tools = stale;
        }
    }
}

/// Padrão de runners simultâneos de um servidor sem configuração explícita.
pub const DEFAULT_MAX_RUNNERS: i32 = 2;

/// Até esta versão, cada runner vivo ocupava uma das vagas de operação longa
/// do agente (deploy, build, logs, pull).
const LAST_AGENT_SHARING_SLOTS: &str = "v1.0.23";
/// Quantas vagas de operação longa esses agentes têm.
const SHARED_SLOTS: u32 = 8;

/// O aviso para um servidor cujo limite de runners esgota as vagas de operação
/// longa de um agente antigo. Versão que não dá para comparar não avisa.
#[must_use]
pub fn shared_slots_warning(agent_version: Option<&str>, max_runners: u32) -> Option<String> {
    let version = agent_version?;
    let shares = compare_release(version, LAST_AGENT_SHARING_SLOTS)?.is_le();
    (shares && max_runners >= SHARED_SLOTS).then(|| {
        format!(
            "Com {SHARED_SLOTS} runners vivos, o agente {version} fica sem vaga para deploy, \
             build, logs e para subir outro runner. Atualize o agente deste servidor ou reduza \
             o limite para menos de {SHARED_SLOTS}."
        )
    })
}

/// Os limites configurados na central para um servidor.
#[derive(Debug, Clone, PartialEq)]
pub struct HostLimits {
    pub max_runners: u32,
    pub limits: RunnerLimits,
}

impl Default for HostLimits {
    fn default() -> Self {
        Self {
            max_runners: u32::try_from(DEFAULT_MAX_RUNNERS).unwrap_or(2),
            limits: RunnerLimits::default(),
        }
    }
}

impl HostLimits {
    #[must_use]
    pub fn from_model(row: &ci_runner_hosts::Model) -> Self {
        let max_runners = u32::try_from(row.max_runners.max(0))
            .unwrap_or(0)
            .min(MAX_RUNNERS_PER_HOST);
        Self {
            max_runners,
            limits: RunnerLimits {
                cpus: pools::parse_cpus(row.runner_cpus.as_deref()),
                memory: row.runner_memory.clone(),
            },
        }
    }
}

/// Valida os limites vindos da tela.
///
/// # Errors
///
/// `Validation` quando `max_runners` sai de `0..=32` ou CPU/memória são inválidas.
pub fn validate(input: &RunnerHostInput) -> AppResult<HostLimits> {
    let cap = i32::try_from(MAX_RUNNERS_PER_HOST).unwrap_or(32);
    if !(0..=cap).contains(&input.max_runners) {
        return Err(AppError::validation(format!(
            "Limite de runners inválido: de 0 a {cap}"
        )));
    }
    let limits = pools::validate_limits(input.cpus, input.memory.as_deref())?;
    Ok(HostLimits {
        max_runners: u32::try_from(input.max_runners).unwrap_or(0),
        limits,
    })
}

/// Confere se um pool cabe nos limites configurados para o servidor.
///
/// # Errors
///
/// `Validation` quando `desired`, CPU ou memória passam do teto do servidor.
pub fn check_pool(host: &HostLimits, desired: i32, limits: &RunnerLimits) -> AppResult<()> {
    let wanted = u32::try_from(desired.max(0)).unwrap_or(0);
    if desired < 0 || wanted > host.max_runners {
        return Err(AppError::validation(format!(
            "Este servidor aceita até {} runner(s). Aumente o limite em Runners do GitHub → Limites por servidor.",
            host.max_runners
        )));
    }
    if let (Some(asked), Some(cap)) = (limits.cpus, host.limits.cpus) {
        if asked > cap {
            return Err(AppError::validation(format!(
                "CPU pedida ({asked}) passa do teto deste servidor ({cap} vCPU). Ajuste em Runners do GitHub → Limites por servidor."
            )));
        }
    }
    if let (Some(asked), Some(cap)) = (&limits.memory, &host.limits.memory) {
        if let (Some(asked_bytes), Some(cap_bytes)) = (parse_memory(asked), parse_memory(cap)) {
            if asked_bytes > cap_bytes {
                return Err(AppError::validation(format!(
                    "Memória pedida ({asked}) passa do teto deste servidor ({cap}). Ajuste em Runners do GitHub → Limites por servidor."
                )));
            }
        }
    }
    Ok(())
}

/// Quantos runners novos ainda podem ser abertos neste servidor.
#[must_use]
pub fn budget(max: u32, live: usize) -> usize {
    usize::try_from(max)
        .unwrap_or(usize::MAX)
        .saturating_sub(live)
}

/// Limites de um servidor; devolve o padrão quando ainda não há registro.
///
/// # Errors
///
/// Banco.
pub async fn find<C: ConnectionTrait>(db: &C, probe_id: i64) -> AppResult<HostLimits> {
    let row = ci_runner_hosts::Entity::find()
        .filter(ci_runner_hosts::Column::ProbeId.eq(probe_id))
        .one(db)
        .await?;
    Ok(row
        .as_ref()
        .map_or_else(HostLimits::default, HostLimits::from_model))
}

/// Mapa `probe_id -> HostLimits` de todos os servidores com limite gravado.
///
/// # Errors
///
/// Banco.
pub async fn all<C: ConnectionTrait>(db: &C) -> AppResult<HashMap<i64, HostLimits>> {
    let rows = ci_runner_hosts::Entity::find().all(db).await?;
    Ok(rows
        .into_iter()
        .map(|row| (row.probe_id, HostLimits::from_model(&row)))
        .collect())
}

/// Grava (upsert) os limites de um servidor. O agente precisa existir e não
/// estar revogado.
///
/// # Errors
///
/// `404` se o agente não existir; banco.
pub async fn save<C: ConnectionTrait + TransactionTrait>(
    db: &C,
    probe_id: i64,
    limits: &HostLimits,
    by: &str,
) -> AppResult<ci_runner_hosts::Model> {
    let txn = begin_write(db).await?;
    pools::find_agent(&txn, probe_id).await?;
    let max_runners = i32::try_from(limits.max_runners).unwrap_or(DEFAULT_MAX_RUNNERS);
    let runner_cpus = pools::cpus_text(limits.limits.cpus);
    let runner_memory = limits.limits.memory.clone();
    let existing = ci_runner_hosts::Entity::find()
        .filter(ci_runner_hosts::Column::ProbeId.eq(probe_id))
        .one(&txn)
        .await?;
    let saved = if let Some(row) = existing {
        let mut active: ci_runner_hosts::ActiveModel = row.into();
        active.max_runners = Set(max_runners);
        active.runner_cpus = Set(runner_cpus);
        active.runner_memory = Set(runner_memory);
        active.updated_by = Set(Some(by.to_string()));
        active.update(&txn).await?
    } else {
        ci_runner_hosts::ActiveModel {
            probe_id: Set(probe_id),
            max_runners: Set(max_runners),
            runner_cpus: Set(runner_cpus),
            runner_memory: Set(runner_memory),
            updated_by: Set(Some(by.to_string())),
            ..Default::default()
        }
        .insert(&txn)
        .await?
    };
    txn.commit().await?;
    Ok(saved)
}

/// Grava os limites de um servidor, publica o snapshot SSE `deploys:runner-host`,
/// acorda o supervisor e devolve a view atualizada.
///
/// # Errors
///
/// `404` se o agente não existir; banco.
pub async fn apply(
    ctx: &AppContext,
    agent_id: i64,
    limits: &HostLimits,
    by: &str,
) -> AppResult<RunnerHostView> {
    save(&ctx.db, agent_id, limits, by).await?;
    if let Err(error) = pools::recover_pools_for_probe(ctx, agent_id).await {
        tracing::warn!(agent_id, %error, "falha ao liberar pools em erro após ajuste de limites");
    }
    let view = view(ctx, agent_id)
        .await?
        .ok_or_else(|| AppError::not_found("Servidor (agente) não encontrado"))?;
    events::publish_host(ctx, agent_id).await;
    RunnerSupervisor::from_context(ctx).nudge_all();
    Ok(view)
}

fn desired_for_pools(pools: &[ci_runner_pools::Model]) -> HashMap<i64, u32> {
    let mut totals: HashMap<i64, u32> = HashMap::new();
    for pool in pools {
        if pool.enabled && pool.status != PoolStatus::Removing.as_str() {
            let desired = u32::try_from(pool.desired_runners.max(0)).unwrap_or(0);
            *totals.entry(pool.probe_id).or_default() += desired;
        }
    }
    totals
}

async fn live_counts_by_probe<C: ConnectionTrait>(
    db: &C,
    pools: &[ci_runner_pools::Model],
) -> AppResult<HashMap<i64, u32>> {
    if pools.is_empty() {
        return Ok(HashMap::new());
    }
    let pool_probe: HashMap<i64, i64> = pools.iter().map(|pool| (pool.id, pool.probe_id)).collect();
    let pool_ids: Vec<i64> = pool_probe.keys().copied().collect();
    let runners = ci_runners::Entity::find()
        .filter(ci_runners::Column::PoolId.is_in(pool_ids))
        .filter(ci_runners::Column::Status.is_in(RunnerStatus::LIVE.map(RunnerStatus::as_str)))
        .all(db)
        .await?;
    let mut counts: HashMap<i64, u32> = HashMap::new();
    for runner in runners {
        if let Some(&probe_id) = pool_probe.get(&runner.pool_id) {
            *counts.entry(probe_id).or_default() += 1;
        }
    }
    Ok(counts)
}

/// Todos os servidores (agentes), ordenados pelo nome, com seus limites e
/// ocupação atual de runners.
///
/// # Errors
///
/// Banco.
pub async fn views(ctx: &AppContext) -> AppResult<Vec<RunnerHostView>> {
    let mut agents = pools::agents(ctx).await?;
    hydrate_native_tools(ctx, &mut agents, None).await;
    let rows: HashMap<i64, ci_runner_hosts::Model> = ci_runner_hosts::Entity::find()
        .all(&ctx.db)
        .await?
        .into_iter()
        .map(|row| (row.probe_id, row))
        .collect();
    let all_pools = ci_runner_pools::Entity::find().all(&ctx.db).await?;
    let desired = desired_for_pools(&all_pools);
    let live = live_counts_by_probe(&ctx.db, &all_pools).await?;

    let mut out: Vec<RunnerHostView> = agents
        .into_iter()
        .map(|(agent_id, agent)| {
            let row = rows.get(&agent_id);
            let limits = row.map_or_else(HostLimits::default, HostLimits::from_model);
            RunnerHostView::new(
                agent_id,
                &agent,
                &limits,
                row,
                live.get(&agent_id).copied().unwrap_or(0),
                desired.get(&agent_id).copied().unwrap_or(0),
            )
        })
        .collect();
    out.sort_by(|a, b| {
        a.agent_name
            .to_lowercase()
            .cmp(&b.agent_name.to_lowercase())
            .then_with(|| a.agent_id.cmp(&b.agent_id))
    });
    Ok(out)
}

/// Um servidor específico (payload do SSE `deploys:runner-host`); `None` se o
/// agente não existir.
///
/// # Errors
///
/// Banco.
pub async fn view(ctx: &AppContext, probe_id: i64) -> AppResult<Option<RunnerHostView>> {
    let mut agents = pools::agents(ctx).await?;
    if !agents.contains_key(&probe_id) {
        return Ok(None);
    }
    hydrate_native_tools(ctx, &mut agents, Some(probe_id)).await;
    let Some(agent) = agents.get(&probe_id) else {
        return Ok(None);
    };
    let row = ci_runner_hosts::Entity::find()
        .filter(ci_runner_hosts::Column::ProbeId.eq(probe_id))
        .one(&ctx.db)
        .await?;
    let host_pools = ci_runner_pools::Entity::find()
        .filter(ci_runner_pools::Column::ProbeId.eq(probe_id))
        .all(&ctx.db)
        .await?;
    let desired = desired_for_pools(&host_pools)
        .get(&probe_id)
        .copied()
        .unwrap_or(0);
    let live = live_counts_by_probe(&ctx.db, &host_pools)
        .await?
        .get(&probe_id)
        .copied()
        .unwrap_or(0);
    let limits = row
        .as_ref()
        .map_or_else(HostLimits::default, HostLimits::from_model);
    Ok(Some(RunnerHostView::new(
        probe_id,
        agent,
        &limits,
        row.as_ref(),
        live,
        desired,
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valida_limites_do_servidor() {
        let ok = validate(&RunnerHostInput {
            max_runners: 6,
            cpus: Some(2.5),
            memory: Some("8G".into()),
        })
        .expect("válido");
        assert_eq!(ok.max_runners, 6);
        assert_eq!(ok.limits.cpus, Some(2.5));
        assert_eq!(ok.limits.memory.as_deref(), Some("8g"));

        let zero = validate(&RunnerHostInput {
            max_runners: 0,
            cpus: None,
            memory: Some("  ".into()),
        })
        .expect("zero desliga");
        assert_eq!(zero.max_runners, 0);
        assert!(zero.limits.memory.is_none());

        assert!(validate(&RunnerHostInput {
            max_runners: -1,
            cpus: None,
            memory: None,
        })
        .is_err());
        assert!(validate(&RunnerHostInput {
            max_runners: 33,
            cpus: None,
            memory: None,
        })
        .is_err());
        assert!(validate(&RunnerHostInput {
            max_runners: 2,
            cpus: Some(0.0),
            memory: None,
        })
        .is_err());
        assert!(validate(&RunnerHostInput {
            max_runners: 2,
            cpus: None,
            memory: Some("quatro".into()),
        })
        .is_err());
    }

    #[test]
    fn check_pool_recusa_excesso_de_quantidade_cpu_ou_memoria() {
        let host = HostLimits {
            max_runners: 3,
            limits: RunnerLimits {
                cpus: Some(2.0),
                memory: Some("4g".into()),
            },
        };
        assert!(check_pool(
            &host,
            3,
            &RunnerLimits {
                cpus: Some(2.0),
                memory: Some("4096m".into()),
            }
        )
        .is_ok());
        assert!(check_pool(&host, 0, &RunnerLimits::default()).is_ok());

        let too_many = check_pool(&host, 4, &RunnerLimits::default()).expect_err("excesso");
        assert!(too_many.to_string().contains("Limites por servidor"));

        let too_cpu = check_pool(
            &host,
            1,
            &RunnerLimits {
                cpus: Some(4.0),
                memory: None,
            },
        )
        .expect_err("cpu");
        assert!(too_cpu.to_string().contains("CPU"));

        let too_mem = check_pool(
            &host,
            1,
            &RunnerLimits {
                cpus: None,
                memory: Some("8g".into()),
            },
        )
        .expect_err("memória");
        assert!(too_mem.to_string().contains("Memória"));
    }

    #[test]
    fn agente_antigo_com_limite_alto_avisa_da_falta_de_vagas() {
        assert!(shared_slots_warning(Some("v1.0.23 (abc1234)"), 8).is_some());
        assert!(shared_slots_warning(Some("v1.0.9"), 32).is_some());
        assert!(shared_slots_warning(Some("v1.0.23"), 7).is_none());
        assert!(shared_slots_warning(Some("v1.0.24"), 32).is_none());
        assert!(shared_slots_warning(Some("dev"), 32).is_none());
        assert!(shared_slots_warning(None, 32).is_none());
    }

    #[test]
    fn budget_nunca_fica_negativo() {
        assert_eq!(budget(4, 1), 3);
        assert_eq!(budget(2, 2), 0);
        assert_eq!(budget(2, 5), 0);
        assert_eq!(budget(0, 0), 0);
    }

    #[test]
    fn host_view_expoe_os_e_capacidades_docker_e_nativa() {
        let win_agent = crate::views::ci_runners::PoolAgent {
            name: "win-build".into(),
            online: true,
            os: Some("windows".into()),
            supports_docker: false,
            supports_native: true,
            tools: Vec::new(),
        };
        let view = RunnerHostView::new(7, &win_agent, &HostLimits::default(), None, 0, 1);
        assert_eq!(view.os.as_deref(), Some("windows"));
        assert!(!view.supports_docker);
        assert!(view.supports_native);
        assert!(view.tools.is_empty());
    }

    #[test]
    fn cache_de_ferramentas_nativas_respeita_ttl_e_preserva_fallback_stale() {
        let cache = NativeToolsCache::default();
        let t0 = Instant::now();
        let tools = vec![RunnerToolStatus {
            name: "git".into(),
            available: true,
            version: Some("2.55.0".into()),
            path: Some(r"C:\Program Files\Git\cmd\git.exe".into()),
        }];
        cache.insert(42, tools.clone(), t0);

        assert_eq!(
            cache.get_fresh(42, t0 + Duration::from_secs(30)),
            Some(tools.clone())
        );
        assert_eq!(
            cache.get_fresh(42, t0 + NATIVE_TOOLS_TTL + Duration::from_secs(1)),
            None
        );
        assert_eq!(cache.get_stale(42), Some(tools));
    }
}
