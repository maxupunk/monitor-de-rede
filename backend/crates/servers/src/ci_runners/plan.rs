//! Decisão pura do supervisor de runners (ADR 029): o que fazer com um pool.
//!
//! Nada aqui faz E/S nem chama `Utc::now()` (ADR 028): o instante `now` entra
//! como parâmetro, permitindo testar backoff exponencial, contenção de laço de
//! quebra, adoção, perda, remoção e política de fork sem `sleep`.

use std::collections::HashSet;

use chrono::{DateTime, Duration, Utc};

use agent_protocol::docker::ci_runners::{RunnerContainer, RunnerExit, RUNNER_NAME_PREFIX};
use netmonitor_core::models::{ci_runner_pools, ci_runners};

use super::{demand, github::REQUIRED_FORK_APPROVAL, PoolStatus, RunnerStatus};

/// Primeiro passo do backoff exponencial após uma falha.
pub const INITIAL_BACKOFF_SECS: i64 = 10;
/// Teto do backoff exponencial: 10 minutos.
pub const MAX_BACKOFF_SECS: i64 = 10 * 60;
/// Quantas falhas consecutivas dentro da janela colocam o pool em `error`.
pub const CRASH_LOOP_LIMIT: usize = 5;
/// Janela da contenção de laço de quebra: 10 minutos.
pub const CRASH_LOOP_WINDOW_SECS: i64 = 10 * 60;
/// Intervalo de espera antes de uma nova tentativa automática de sondagem
/// quando o pool entrou em `error` por laço de quebra (10 minutos).
pub const ERROR_COOLDOWN_SECS: i64 = 10 * 60;
/// Tolerância para um runner em `starting` ainda sem `container` gravado
/// (por exemplo durante o `docker pull` da imagem).
pub const STARTING_LOST_GRACE_SECS: i64 = 10 * 60;
/// Quanto um container sumido da lista espera o relato do `RunnerWait` dele:
/// é ele que sabe o código de saída e o resultado do job, e o Docker demora a
/// apagar um container grande.
pub const EXIT_REPORT_GRACE_SECS: i64 = 5 * 60;
/// Quanto a remoção de um pool insiste em tirar os runners do GitHub antes de
/// apagar o pool e registrar o que sobrou lá.
pub const REMOVAL_CLEANUP_SECS: i64 = 15 * 60;

/// Máximo de caracteres do nome completo do runner (coluna `ci_runners.name`
/// tem 64, e o protocolo aceita `netmonitor-` + até 55).
const MAX_RUNNER_NAME_LEN: usize = 60;

/// Uma ação decidida por [`plan`] para o supervisor executar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Gera JIT, grava o runner e inicia o container no agente.
    Start,
    /// Para e remove o container deste runner, mesmo com um job em curso
    /// (pedido do operador ou pool em remoção).
    Stop { runner_id: i64 },
    /// Dispensa um runner sem job (pool pausado ou capacidade sobrando): só
    /// para se ele continuar sem job na hora.
    Retire { runner_id: i64 },
    /// Re-adota um container listado no agente que não está vivo no banco.
    Adopt { name: String },
    /// O container sumiu do agente sem a central ver a saída.
    MarkLost { runner_id: i64 },
    /// Remove o runner no GitHub (nunca pegou job).
    Deregister { github_runner_id: i64 },
    /// Agenda a próxima tentativa de subida após backoff exponencial.
    Backoff { until: DateTime<Utc> },
    /// Pool em `removing` sem runners vivos nem containers pendentes: apagar.
    DeletePool,
}

/// Estado de container que conta como vivo na Engine Docker.
#[must_use]
pub fn is_container_alive(state: &str) -> bool {
    matches!(state, "created" | "running" | "restarting")
}

/// Atraso do backoff exponencial para `failures` falhas consecutivas, limitado
/// a [`MAX_BACKOFF_SECS`] (10 minutos).
#[must_use]
pub fn backoff_delay(failures: i32) -> Duration {
    if failures <= 0 {
        return Duration::zero();
    }
    let shift = u32::try_from(failures - 1).unwrap_or(0).min(10);
    let secs = INITIAL_BACKOFF_SECS
        .saturating_mul(1_i64 << shift)
        .min(MAX_BACKOFF_SECS);
    Duration::seconds(secs)
}

/// Próximo instante liberado para tentar subir um runner novamente.
#[must_use]
pub fn next_backoff_until(failures: i32, now: DateTime<Utc>) -> DateTime<Utc> {
    now + backoff_delay(failures)
}

/// Próximo instante liberado para tentar subir um runner novamente após entrar
/// em `error` por laço de quebra.
#[must_use]
pub fn next_error_retry_at(now: DateTime<Utc>) -> DateTime<Utc> {
    now + Duration::seconds(ERROR_COOLDOWN_SECS)
}

/// Indica se um pool em `error` por laço de quebra (`failures >= CRASH_LOOP_LIMIT`)
/// já cumpriu o intervalo de espera e pode abrir 1 runner de sondagem.
///
/// Pools em `error` por política (permissão ou fork PR, com `failures < CRASH_LOOP_LIMIT`)
/// retornam `false` — sua recuperação é decidida diretamente pela conferência da política.
#[must_use]
pub fn error_retry_due(
    pool: &ci_runner_pools::Model,
    runners: &[ci_runners::Model],
    now: DateTime<Utc>,
) -> bool {
    let limit_i32 = i32::try_from(CRASH_LOOP_LIMIT).unwrap_or(i32::MAX);
    if pool.status != PoolStatus::Error.as_str() || pool.failures < limit_i32 {
        return false;
    }
    match pool.backoff_until {
        Some(until) => until.with_timezone(&Utc) <= now,
        None => !is_crash_looping(pool, runners, now),
    }
}

/// Conta falhas consecutivas recentes do pool dentro da janela de 10 minutos.
///
/// Considera no máximo `pool.failures` falhas mais recentes para que falhas
/// anteriores a uma retomada manual (`failures = 0`) ou a um runner saudável
/// não voltem a acionar a contenção.
#[must_use]
pub fn recent_consecutive_failures(
    pool: &ci_runner_pools::Model,
    runners: &[ci_runners::Model],
    now: DateTime<Utc>,
) -> usize {
    if pool.failures <= 0 {
        return 0;
    }
    let cap = usize::try_from(pool.failures).unwrap_or(0);
    let cutoff = now - Duration::seconds(CRASH_LOOP_WINDOW_SECS);
    let mut failed_at: Vec<DateTime<Utc>> = runners
        .iter()
        .filter(|runner| runner.pool_id == pool.id)
        .filter(|runner| RunnerStatus::parse(&runner.status).ok() == Some(RunnerStatus::Failed))
        .map(|runner| {
            runner
                .finished_at
                .unwrap_or(runner.updated_at)
                .with_timezone(&Utc)
        })
        .collect();
    failed_at.sort_unstable_by(|a, b| b.cmp(a));
    failed_at
        .into_iter()
        .take(cap)
        .filter(|at| *at >= cutoff)
        .count()
}

/// O pool entrou em laço de quebra (5 falhas consecutivas nos últimos 10 min)?
#[must_use]
pub fn is_crash_looping(
    pool: &ci_runner_pools::Model,
    runners: &[ci_runners::Model],
    now: DateTime<Utc>,
) -> bool {
    let limit_i32 = i32::try_from(CRASH_LOOP_LIMIT).unwrap_or(i32::MAX);
    if pool.failures < limit_i32 {
        return false;
    }
    let has_failed_rows = runners.iter().any(|runner| {
        runner.pool_id == pool.id
            && RunnerStatus::parse(&runner.status).ok() == Some(RunnerStatus::Failed)
    });
    if !has_failed_rows {
        return true;
    }
    recent_consecutive_failures(pool, runners, now) >= CRASH_LOOP_LIMIT
}

/// Confere a política de aprovação de PR de fork em repositório público
/// (ADR 029 §2.8): qualquer valor diferente de `all_external_contributors`
/// coloca o pool em `error` e impede abrir novos runners.
///
/// # Errors
///
/// Mensagem pronta para `pool.last_error` quando a política foi afrouxada.
pub fn evaluate_fork_policy(
    public_repository: bool,
    approval_policy: Option<&str>,
) -> Result<(), String> {
    if !public_repository {
        return Ok(());
    }
    if approval_policy == Some(REQUIRED_FORK_APPROVAL) {
        return Ok(());
    }
    let current = approval_policy.unwrap_or("desconhecida");
    Err(format!(
        "A política de aprovação de PR de fork deste repositório público não exige mais todos os \
         contribuidores externos (atual: {current}). Volte para '{REQUIRED_FORK_APPROVAL}' no \
         GitHub para retomar os runners."
    ))
}

/// Retorna o `github_runner_id` que precisa ser removido no GitHub quando o
/// runner encerra sem nunca ter assumido um job.
#[must_use]
pub fn should_deregister_on_exit(
    github_runner_id: Option<i64>,
    job_name: Option<&str>,
    exit_job: Option<&str>,
) -> Option<i64> {
    if job_name.is_some() || exit_job.is_some() {
        None
    } else {
        github_runner_id
    }
}

/// Classifica o encerramento de um container de runner (`RunnerExit`).
///
/// Um job que falhou (`result = "Failed"` / `"Canceled"`) ainda é um runner
/// que executou normalmente ([`RunnerStatus::Finished`]) e não deve disparar
/// backoff do pool. Só falhas do próprio container (sair sem job, sem pedido
/// de parada) viram [`RunnerStatus::Failed`].
#[must_use]
pub fn exit_outcome(
    stop_requested: bool,
    had_job: bool,
    exit: &RunnerExit,
) -> (RunnerStatus, Option<String>) {
    if stop_requested {
        return (RunnerStatus::Stopped, None);
    }
    if had_job || exit.job.is_some() || exit.result.is_some() {
        return (RunnerStatus::Finished, None);
    }
    let message = match exit.exit_code {
        Some(code) => format!("Container do runner encerrou sem executar job (código {code})"),
        None => "Container do runner encerrou sem executar job".to_string(),
    };
    (RunnerStatus::Failed, Some(message))
}

/// Classifica um runner cujo container sumiu sem relatar a saída.
///
/// O que subiu e sumiu antes de se conectar ao GitHub é falha: o `AutoRemove`
/// pode apagar o container antes de o `RunnerWait` chegar, e sem contar a
/// falha o pool subiria outro na hora, para sempre.
#[must_use]
pub fn missing_outcome(runner: &ci_runners::Model) -> (RunnerStatus, Option<String>) {
    if runner.stop_requested {
        return (RunnerStatus::Stopped, None);
    }
    let never_connected = runner.status == RunnerStatus::Starting.as_str()
        && runner.container.is_some()
        && runner.job_name.is_none();
    if never_connected {
        return (
            RunnerStatus::Failed,
            Some(
                "O container do runner sumiu antes de se conectar ao GitHub. Confira a imagem \
                 do runner e os eventos do Docker no servidor"
                    .to_string(),
            ),
        );
    }
    (RunnerStatus::Lost, None)
}

/// O runner ainda pode ser dispensado (vivo e sem job)?
#[must_use]
pub fn may_retire(runner: &ci_runners::Model) -> bool {
    matches!(
        RunnerStatus::parse(&runner.status),
        Ok(RunnerStatus::Starting | RunnerStatus::Idle)
    ) && runner.job_name.is_none()
}

/// A subida de `runner` continua valendo? Pausar, remover o pool ou parar o
/// runner no meio do caminho a cancela.
#[must_use]
pub fn start_still_wanted(
    pool: Option<&ci_runner_pools::Model>,
    runner: Option<&ci_runners::Model>,
) -> bool {
    pool.is_some_and(|pool| pool.enabled && pool.status != PoolStatus::Removing.as_str())
        && runner.is_some_and(|runner| is_live_runner(runner) && !runner.stop_requested)
}

/// `current` ainda é o pool sobre o qual se decidiu? Quando não é, o operador
/// (ou outra tarefa) mudou o estado no meio e a decisão não pode ser gravada.
#[must_use]
pub fn same_basis(decided_on: &ci_runner_pools::Model, current: &ci_runner_pools::Model) -> bool {
    decided_on.status == current.status
        && decided_on.enabled == current.enabled
        && decided_on.failures == current.failures
        && decided_on.backoff_until == current.backoff_until
}

/// Passou o prazo de tirar do GitHub os runners de um pool em remoção?
///
/// `updated_at` é o instante do pedido: nada mais grava num pool em remoção.
#[must_use]
pub fn removal_cleanup_expired(pool: &ci_runner_pools::Model, now: DateTime<Utc>) -> bool {
    now - pool.updated_at.with_timezone(&Utc) >= Duration::seconds(REMOVAL_CLEANUP_SECS)
}

/// Monta um nome válido de runner/container (`^netmonitor-[a-z0-9-]{1,55}$`,
/// no máximo 60 caracteres para caber na coluna de 64).
#[must_use]
pub fn runner_name(pool_name: &str, pool_id: i64, suffix: &str) -> String {
    let mut slug = String::new();
    let mut last_dash = false;
    for ch in pool_name.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash && !slug.is_empty() {
            slug.push('-');
            last_dash = true;
        }
    }
    let slug = slug.trim_matches('-');
    let slug = if slug.is_empty() { "pool" } else { slug };

    let clean_suffix: String = suffix
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|ch| ch.to_ascii_lowercase())
        .take(12)
        .collect();
    let clean_suffix = if clean_suffix.is_empty() {
        "run".to_string()
    } else {
        clean_suffix
    };

    let tail = format!("-{pool_id}-{clean_suffix}");
    let max_slug = MAX_RUNNER_NAME_LEN
        .saturating_sub(RUNNER_NAME_PREFIX.len())
        .saturating_sub(tail.len());
    let trimmed_slug = slug
        .get(..slug.len().min(max_slug))
        .unwrap_or("")
        .trim_end_matches('-');
    if trimmed_slug.is_empty() {
        format!("{RUNNER_NAME_PREFIX}p{tail}")
    } else {
        format!("{RUNNER_NAME_PREFIX}{trimmed_slug}{tail}")
    }
}

fn is_live_runner(runner: &ci_runners::Model) -> bool {
    RunnerStatus::parse(&runner.status).is_ok_and(RunnerStatus::is_live)
}

fn starting_grace_expired(runner: &ci_runners::Model, now: DateTime<Utc>) -> bool {
    let age = now - runner.created_at.with_timezone(&Utc);
    age >= Duration::seconds(STARTING_LOST_GRACE_SECS)
}

/// Decide as ações de reconciliação para `pool` no instante `now`.
///
/// Compatível com pools fixos (chama [`plan_with_demand`] com `pending_demand = 0`).
#[must_use]
pub fn plan(
    pool: &ci_runner_pools::Model,
    runners: &[ci_runners::Model],
    listed: Option<&[RunnerContainer]>,
    accounted: &HashSet<i64>,
    agent_online: bool,
    now: DateTime<Utc>,
) -> Vec<Action> {
    plan_with_demand(pool, runners, listed, accounted, agent_online, 0, now)
}

/// Decide as ações de reconciliação para `pool` no instante `now`, levando em
/// conta `pending_demand` (quantidade de demandas `"queued"` ainda não
/// atendidas para pools `on_demand`, ADR 034).
///
/// `runners` traz os runners vivos e recentes do pool; `listed` traz os
/// containers devolvidos por `RunnerList` quando o agente está online (`None`
/// quando offline ou quando a listagem não pôde ser obtida). `runners` tem de
/// ser lido **antes** de `listed`: ao contrário, um runner que subiu no meio
/// pareceria perdido. `accounted` são os runners cuja ausência na lista já tem
/// explicação (subida em curso ou saída a caminho): não viram perdidos.
#[must_use]
pub fn plan_with_demand(
    pool: &ci_runner_pools::Model,
    runners: &[ci_runners::Model],
    listed: Option<&[RunnerContainer]>,
    accounted: &HashSet<i64>,
    agent_online: bool,
    pending_demand: usize,
    now: DateTime<Utc>,
) -> Vec<Action> {
    let mut actions = Vec::new();
    let status = PoolStatus::parse(&pool.status).unwrap_or(PoolStatus::Error);
    let removing = status == PoolStatus::Removing;

    let pool_runners: Vec<&ci_runners::Model> = runners
        .iter()
        .filter(|runner| runner.pool_id == pool.id)
        .collect();
    let live: Vec<&ci_runners::Model> = pool_runners
        .iter()
        .copied()
        .filter(|runner| is_live_runner(runner))
        .collect();

    // 1. Runners terminais que nunca pegaram job e ainda têm id no GitHub.
    let mut deregistered = HashSet::new();
    for runner in &pool_runners {
        if !is_live_runner(runner) {
            if let Some(gh_id) =
                should_deregister_on_exit(runner.github_runner_id, runner.job_name.as_deref(), None)
            {
                if deregistered.insert(gh_id) {
                    actions.push(Action::Deregister {
                        github_runner_id: gh_id,
                    });
                }
            }
        }
    }

    // 2. Concilia o banco com `RunnerList` (quando o agente está online).
    let mut lost_ids = HashSet::new();
    let mut adopted_count: usize = 0;
    let mut untracked_alive: usize = 0;

    if agent_online {
        if let Some(containers) = listed {
            let alive_containers: Vec<&RunnerContainer> = containers
                .iter()
                .filter(|c| c.pool_id == pool.id && is_container_alive(&c.state))
                .collect();
            let alive_names: HashSet<&str> =
                alive_containers.iter().map(|c| c.name.as_str()).collect();
            let live_names: HashSet<&str> = live.iter().map(|r| r.name.as_str()).collect();

            for runner in &live {
                if alive_names.contains(runner.name.as_str()) || accounted.contains(&runner.id) {
                    continue;
                }
                let still_pulling = runner.status == RunnerStatus::Starting.as_str()
                    && runner.container.is_none()
                    && !starting_grace_expired(runner, now);
                if still_pulling {
                    continue;
                }
                lost_ids.insert(runner.id);
                actions.push(Action::MarkLost {
                    runner_id: runner.id,
                });
                if let Some(gh_id) = should_deregister_on_exit(
                    runner.github_runner_id,
                    runner.job_name.as_deref(),
                    None,
                ) {
                    if deregistered.insert(gh_id) {
                        actions.push(Action::Deregister {
                            github_runner_id: gh_id,
                        });
                    }
                }
            }

            for container in alive_containers {
                if !live_names.contains(container.name.as_str()) {
                    untracked_alive += 1;
                    adopted_count += 1;
                    actions.push(Action::Adopt {
                        name: container.name.clone(),
                    });
                }
            }
        }
    }

    let remaining_live: Vec<&ci_runners::Model> = live
        .into_iter()
        .filter(|runner| !lost_ids.contains(&runner.id))
        .collect();

    // 3. Paradas explicitamente pedidas pelo operador.
    let mut stopping_ids = HashSet::new();
    if agent_online {
        for runner in &remaining_live {
            if runner.stop_requested && stopping_ids.insert(runner.id) {
                actions.push(Action::Stop {
                    runner_id: runner.id,
                });
            }
        }
    }

    // 4. Pool em remoção: para todos os vivos; só apaga quando não restar nenhum.
    if removing {
        if agent_online {
            for runner in &remaining_live {
                if stopping_ids.insert(runner.id) {
                    actions.push(Action::Stop {
                        runner_id: runner.id,
                    });
                }
            }
        }
        if remaining_live.is_empty() && untracked_alive == 0 {
            actions.push(Action::DeletePool);
        }
        return actions;
    }

    if !agent_online {
        return actions;
    }

    // 5. Pool pausado: não abre runners; para ociosos/iniciando (mantém busy).
    if !pool.enabled || status == PoolStatus::Disabled {
        for runner in &remaining_live {
            let parsed = RunnerStatus::parse(&runner.status).ok();
            if matches!(parsed, Some(RunnerStatus::Starting | RunnerStatus::Idle))
                && stopping_ids.insert(runner.id)
            {
                actions.push(Action::Retire {
                    runner_id: runner.id,
                });
            }
        }
        return actions;
    }

    // 6. Pool em erro ou contido por laço de quebra: aguarda cooldown antes de
    //    tentar 1 runner de sondagem (nunca trava para sempre esperando clique manual).
    let crash_loop_retry = status == PoolStatus::Error && error_retry_due(pool, runners, now);
    if (status == PoolStatus::Error && !crash_loop_retry)
        || (!crash_loop_retry && is_crash_looping(pool, runners, now))
    {
        return actions;
    }

    // 7. Compara capacidade ativa com o desejado.
    let active_unstopped: Vec<&ci_runners::Model> = remaining_live
        .iter()
        .copied()
        .filter(|runner| !stopping_ids.contains(&runner.id))
        .collect();
    let effective_live = active_unstopped.len() + adopted_count;

    let missing = if demand::is_on_demand(pool) {
        let max_cap = usize::try_from(pool.desired_runners.max(1)).unwrap_or(1);
        if effective_live > max_cap {
            let mut excess = effective_live - max_cap;
            for target_status in [RunnerStatus::Starting, RunnerStatus::Idle] {
                for runner in &active_unstopped {
                    if excess == 0 {
                        break;
                    }
                    if RunnerStatus::parse(&runner.status).ok() == Some(target_status)
                        && stopping_ids.insert(runner.id)
                    {
                        actions.push(Action::Retire {
                            runner_id: runner.id,
                        });
                        excess -= 1;
                    }
                }
            }
            return actions;
        }
        // Em `on_demand`, runners já vivos (inclusive `idle` recém-criados para
        // demanda `dispatched`) não são aposentados prematuramente — o JIT
        // efêmero encerra sozinho após o job ou timeout. Cada demanda `queued`
        // ainda não possui runner associado.
        let free_slots = max_cap.saturating_sub(effective_live);
        pending_demand.min(free_slots)
    } else {
        let desired = usize::try_from(pool.desired_runners.max(0)).unwrap_or(0);
        if effective_live > desired {
            let mut excess = effective_live - desired;
            // Para primeiro `starting`, depois `idle`; nunca interrompe `busy`.
            for target_status in [RunnerStatus::Starting, RunnerStatus::Idle] {
                for runner in &active_unstopped {
                    if excess == 0 {
                        break;
                    }
                    if RunnerStatus::parse(&runner.status).ok() == Some(target_status)
                        && stopping_ids.insert(runner.id)
                    {
                        actions.push(Action::Retire {
                            runner_id: runner.id,
                        });
                        excess -= 1;
                    }
                }
            }
            return actions;
        }
        desired.saturating_sub(effective_live)
    };

    if missing == 0 {
        return actions;
    }

    // 8. Backoff exponencial após falhas (teto de 10 min) ou sondagem após
    //    cooldown de erro. Uma sondagem por vez: a próxima espera o resultado.
    let probing = adopted_count > 0
        || active_unstopped
            .iter()
            .any(|runner| runner.status == RunnerStatus::Starting.as_str());
    if crash_loop_retry {
        if !probing {
            actions.push(Action::Start);
        }
        return actions;
    }
    if pool.failures > 0 {
        match pool.backoff_until {
            None => {
                actions.push(Action::Backoff {
                    until: next_backoff_until(pool.failures, now),
                });
                return actions;
            }
            Some(until) if until.with_timezone(&Utc) > now => {
                return actions;
            }
            Some(_) => {
                // Backoff venceu: tenta 1 runner de sondagem antes de abrir todos.
                if !probing {
                    actions.push(Action::Start);
                }
                return actions;
            }
        }
    }

    for _ in 0..missing {
        actions.push(Action::Start);
    }
    actions
}

/// Calcula o estado de apresentação do pool a partir do estado atual.
#[must_use]
pub fn pool_status(
    pool: &ci_runner_pools::Model,
    runners: &[ci_runners::Model],
    agent_online: bool,
    now: DateTime<Utc>,
) -> PoolStatus {
    pool_status_with_demand(pool, runners, agent_online, 0, now)
}

/// Calcula o estado de apresentação do pool levando em conta `pending_demand`
/// para pools `on_demand` (ADR 034).
#[must_use]
pub fn pool_status_with_demand(
    pool: &ci_runner_pools::Model,
    runners: &[ci_runners::Model],
    agent_online: bool,
    pending_demand: usize,
    now: DateTime<Utc>,
) -> PoolStatus {
    let stored = PoolStatus::parse(&pool.status).unwrap_or(PoolStatus::Error);
    if stored == PoolStatus::Removing {
        return PoolStatus::Removing;
    }
    if !pool.enabled {
        return PoolStatus::Disabled;
    }
    if stored == PoolStatus::Error || is_crash_looping(pool, runners, now) {
        return PoolStatus::Error;
    }
    if !agent_online {
        return PoolStatus::Offline;
    }
    if demand::is_on_demand(pool) {
        let ready = runners
            .iter()
            .filter(|runner| runner.pool_id == pool.id)
            .filter(|runner| {
                matches!(
                    RunnerStatus::parse(&runner.status),
                    Ok(RunnerStatus::Idle | RunnerStatus::Busy)
                )
            })
            .count();
        let starting = runners
            .iter()
            .filter(|runner| runner.pool_id == pool.id)
            .filter(|runner| {
                matches!(
                    RunnerStatus::parse(&runner.status),
                    Ok(RunnerStatus::Starting)
                )
            })
            .count();
        let max_cap = usize::try_from(pool.desired_runners.max(1)).unwrap_or(1);
        if pending_demand == 0 && starting == 0 {
            return if pool.failures > 0 {
                PoolStatus::Degraded
            } else {
                PoolStatus::Healthy
            };
        }
        if ready >= max_cap {
            return PoolStatus::Healthy;
        }
        if ready == 0 && pool.failures == 0 {
            return PoolStatus::Starting;
        }
        return if pool.failures > 0 {
            PoolStatus::Degraded
        } else {
            PoolStatus::Healthy
        };
    }
    let desired = usize::try_from(pool.desired_runners.max(0)).unwrap_or(0);
    if desired == 0 {
        return PoolStatus::Healthy;
    }
    let ready = runners
        .iter()
        .filter(|runner| runner.pool_id == pool.id)
        .filter(|runner| {
            matches!(
                RunnerStatus::parse(&runner.status),
                Ok(RunnerStatus::Idle | RunnerStatus::Busy)
            )
        })
        .count();
    if ready >= desired {
        PoolStatus::Healthy
    } else if ready == 0 && pool.failures == 0 {
        PoolStatus::Starting
    } else {
        PoolStatus::Degraded
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use agent_protocol::docker::ci_runners::validate_runner_name;

    use super::*;

    fn at(secs: i64) -> DateTime<Utc> {
        Utc.timestamp_opt(1_765_000_000 + secs, 0)
            .single()
            .expect("timestamp")
    }

    fn pool() -> ci_runner_pools::Model {
        let now = at(0).into();
        ci_runner_pools::Model {
            id: 1,
            name: "monitor-central".into(),
            probe_id: 10,
            github_connection_id: 2,
            scope: "repository".into(),
            repository: Some("maxupunk/monitor-de-rede".into()),
            organization: None,
            runner_group_id: None,
            labels: "[\"linux-x64\"]".into(),
            desired_runners: 1,
            image: "ghcr.io/actions/actions-runner:2.338.2".into(),
            cpus: Some("2".into()),
            memory: Some("4g".into()),
            tool_cache: false,
            public_repository: false,
            public_ack_by: None,
            public_ack_at: None,
            enabled: true,
            status: PoolStatus::Starting.as_str().into(),
            last_error: None,
            failures: 0,
            backoff_until: None,
            created_by: Some("Max".into()),
            created_at: now,
            updated_at: now,
            runtime: "docker".into(),
            scaling_mode: "fixed".into(),
        }
    }

    fn runner(id: i64, status: RunnerStatus, now: DateTime<Utc>) -> ci_runners::Model {
        let ts = now.into();
        ci_runners::Model {
            id,
            pool_id: 1,
            github_runner_id: Some(100 + id),
            name: format!("netmonitor-monitor-central-1-00000{id}"),
            container: Some(format!("cid-{id}")),
            status: status.as_str().into(),
            stop_requested: false,
            job_name: None,
            job_result: None,
            error: None,
            started_at: Some(ts),
            job_started_at: None,
            finished_at: (!status.is_live()).then_some(ts),
            created_at: ts,
            updated_at: ts,
        }
    }

    fn container(name: &str, state: &str) -> RunnerContainer {
        RunnerContainer {
            name: name.into(),
            pool_id: 1,
            container: "cid-x".into(),
            state: state.into(),
            created_at: None,
        }
    }

    #[test]
    fn start_abre_vagas_faltantes_e_fica_quieto_no_estado_estavel() {
        let mut p = pool();
        p.desired_runners = 2;
        let now = at(10);
        assert_eq!(
            plan(&p, &[], Some(&[]), &HashSet::new(), true, now),
            vec![Action::Start, Action::Start]
        );
        assert_eq!(pool_status(&p, &[], true, now), PoolStatus::Starting);

        let r1 = runner(1, RunnerStatus::Idle, at(5));
        let r2 = runner(2, RunnerStatus::Busy, at(6));
        let listed = [
            container(&r1.name, "running"),
            container(&r2.name, "running"),
        ];
        assert!(plan(
            &p,
            &[r1.clone(), r2.clone()],
            Some(&listed),
            &HashSet::new(),
            true,
            now
        )
        .is_empty());
        assert_eq!(pool_status(&p, &[r1, r2], true, now), PoolStatus::Healthy);
    }

    #[test]
    fn adota_container_orfao_listado_no_agente_sem_abrir_duplicado() {
        let p = pool();
        let listed = [container("netmonitor-monitor-central-1-abc123", "running")];
        assert_eq!(
            plan(&p, &[], Some(&listed), &HashSet::new(), true, at(10)),
            vec![Action::Adopt {
                name: "netmonitor-monitor-central-1-abc123".into(),
            }]
        );
    }

    #[test]
    fn marca_lost_desregistra_runner_sem_job_e_reabre_vaga() {
        let p = pool();
        let r = runner(7, RunnerStatus::Idle, at(0));
        let actions = plan(&p, &[r], Some(&[]), &HashSet::new(), true, at(30));
        assert_eq!(
            actions,
            vec![
                Action::MarkLost { runner_id: 7 },
                Action::Deregister {
                    github_runner_id: 107,
                },
                Action::Start,
            ]
        );
    }

    #[test]
    fn runner_lost_que_ja_pegou_job_nao_e_desregistrado() {
        let p = pool();
        let mut r = runner(7, RunnerStatus::Busy, at(0));
        r.job_name = Some("clippy".into());
        let actions = plan(&p, &[r], Some(&[]), &HashSet::new(), true, at(30));
        assert_eq!(
            actions,
            vec![Action::MarkLost { runner_id: 7 }, Action::Start]
        );
    }

    #[test]
    fn starting_sem_container_nao_vira_lost_durante_pull() {
        let p = pool();
        let mut r = runner(3, RunnerStatus::Starting, at(0));
        r.container = None;
        assert!(plan(&p, &[r.clone()], Some(&[]), &HashSet::new(), true, at(30)).is_empty());
        // Passada a tolerância de 10 min, vira lost e desregistra.
        let actions = plan(
            &p,
            &[r],
            Some(&[]),
            &HashSet::new(),
            true,
            at(STARTING_LOST_GRACE_SECS),
        );
        assert_eq!(
            actions,
            vec![
                Action::MarkLost { runner_id: 3 },
                Action::Deregister {
                    github_runner_id: 103,
                },
                Action::Start,
            ]
        );
    }

    #[test]
    fn backoff_exponencial_com_teto_de_dez_minutos() {
        assert_eq!(backoff_delay(0), Duration::zero());
        assert_eq!(backoff_delay(1), Duration::seconds(10));
        assert_eq!(backoff_delay(2), Duration::seconds(20));
        assert_eq!(backoff_delay(3), Duration::seconds(40));
        assert_eq!(backoff_delay(4), Duration::seconds(80));
        assert_eq!(backoff_delay(5), Duration::seconds(160));
        assert_eq!(backoff_delay(6), Duration::seconds(320));
        assert_eq!(backoff_delay(7), Duration::seconds(MAX_BACKOFF_SECS));
        assert_eq!(backoff_delay(50), Duration::seconds(MAX_BACKOFF_SECS));

        let mut p = pool();
        p.desired_runners = 2;
        p.failures = 2;
        let now = at(100);
        // Sem backoff gravado: agenda para now + 20 s.
        assert_eq!(
            plan(&p, &[], Some(&[]), &HashSet::new(), true, now),
            vec![Action::Backoff { until: at(120) }]
        );
        // Antes de vencer: não inicia.
        p.backoff_until = Some(at(120).into());
        assert!(plan(&p, &[], Some(&[]), &HashSet::new(), true, at(119)).is_empty());
        assert_eq!(pool_status(&p, &[], true, at(119)), PoolStatus::Degraded);
        // Ao vencer: abre 1 runner de sondagem.
        assert_eq!(
            plan(&p, &[], Some(&[]), &HashSet::new(), true, at(120)),
            vec![Action::Start]
        );
    }

    #[test]
    fn contencao_de_laco_de_quebra_cinco_falhas_em_dez_minutos_vira_error() {
        let mut p = pool();
        p.failures = 5;
        let now = at(500);
        let failed: Vec<_> = (1..=5)
            .map(|i| runner(i, RunnerStatus::Failed, at(500 - i * 30)))
            .collect();
        assert!(is_crash_looping(&p, &failed, now));
        assert_eq!(pool_status(&p, &failed, true, now), PoolStatus::Error);
        // Não abre novos runners nem reprograma backoff; só desregistra pendentes sem job.
        let actions = plan(&p, &failed, Some(&[]), &HashSet::new(), true, now);
        assert!(!actions.contains(&Action::Start));
        assert!(!actions
            .iter()
            .any(|action| matches!(action, Action::Backoff { .. })));

        // Falhas antigas (> 10 min atrás) não travam o pool em erro.
        let old_failed: Vec<_> = (1..=5)
            .map(|i| {
                runner(
                    i,
                    RunnerStatus::Failed,
                    at(500 - CRASH_LOOP_WINDOW_SECS - i * 10),
                )
            })
            .collect();
        assert!(!is_crash_looping(&p, &old_failed, now));
        assert_eq!(
            pool_status(&p, &old_failed, true, now),
            PoolStatus::Degraded
        );

        // Pool gravado em `error` por laço de quebra aguarda cooldown e depois
        // abre 1 runner de sondagem automaticamente (sem exigir clique manual).
        p.status = PoolStatus::Error.as_str().into();
        p.backoff_until = Some(next_error_retry_at(now).into());
        assert!(!error_retry_due(
            &p,
            &failed,
            at(500 + ERROR_COOLDOWN_SECS - 1)
        ));
        assert!(plan(
            &p,
            &[],
            Some(&[]),
            &HashSet::new(),
            true,
            at(500 + ERROR_COOLDOWN_SECS - 1)
        )
        .is_empty());
        assert!(error_retry_due(&p, &failed, at(500 + ERROR_COOLDOWN_SECS)));
        assert_eq!(
            plan(
                &p,
                &[],
                Some(&[]),
                &HashSet::new(),
                true,
                at(500 + ERROR_COOLDOWN_SECS)
            ),
            vec![Action::Start]
        );
    }

    #[test]
    fn pool_pausado_nao_inicia_para_ocioso_e_mantem_ocupado() {
        let mut p = pool();
        p.enabled = false;
        p.status = PoolStatus::Disabled.as_str().into();
        let idle = runner(1, RunnerStatus::Idle, at(0));
        let busy = runner(2, RunnerStatus::Busy, at(0));
        let listed = [
            container(&idle.name, "running"),
            container(&busy.name, "running"),
        ];
        assert_eq!(
            plan(
                &p,
                &[idle, busy.clone()],
                Some(&listed),
                &HashSet::new(),
                true,
                at(10)
            ),
            vec![Action::Retire { runner_id: 1 }]
        );
        assert_eq!(pool_status(&p, &[busy], true, at(10)), PoolStatus::Disabled);
    }

    #[test]
    fn pool_em_remocao_para_todos_os_vivos_e_so_apaga_quando_esvazia() {
        let mut p = pool();
        p.status = PoolStatus::Removing.as_str().into();
        let busy = runner(4, RunnerStatus::Busy, at(0));
        let listed = [container(&busy.name, "running")];
        assert_eq!(
            plan(&p, &[busy], Some(&listed), &HashSet::new(), true, at(10)),
            vec![Action::Stop { runner_id: 4 }]
        );
        // Sem vivos e sem containers no agente -> DeletePool.
        assert_eq!(
            plan(&p, &[], Some(&[]), &HashSet::new(), true, at(20)),
            vec![Action::DeletePool]
        );
        // Mesmo offline, se já não há vivos, pode apagar.
        assert_eq!(
            plan(&p, &[], None, &HashSet::new(), false, at(20)),
            vec![Action::DeletePool]
        );
        assert_eq!(pool_status(&p, &[], false, at(20)), PoolStatus::Removing);
    }

    #[test]
    fn politica_de_fork_em_repo_publico_bloqueia_e_pool_em_error_nao_abre() {
        assert!(evaluate_fork_policy(false, Some("first_time_contributors")).is_ok());
        assert!(evaluate_fork_policy(true, Some(REQUIRED_FORK_APPROVAL)).is_ok());
        let err = evaluate_fork_policy(true, Some("first_time_contributors"))
            .expect_err("política frouxa deve falhar");
        assert!(err.contains(REQUIRED_FORK_APPROVAL));

        let mut p = pool();
        p.public_repository = true;
        p.status = PoolStatus::Error.as_str().into();
        p.last_error = Some(err);
        assert_eq!(pool_status(&p, &[], true, at(10)), PoolStatus::Error);
        assert!(plan(&p, &[], Some(&[]), &HashSet::new(), true, at(10)).is_empty());
    }

    #[test]
    fn agente_offline_marca_offline_e_nao_age() {
        let p = pool();
        let r = runner(1, RunnerStatus::Idle, at(0));
        assert!(plan(
            &p,
            std::slice::from_ref(&r),
            None,
            &HashSet::new(),
            false,
            at(10)
        )
        .is_empty());
        assert_eq!(pool_status(&p, &[r], false, at(10)), PoolStatus::Offline);
    }

    #[test]
    fn reducao_de_capacidade_para_ociosos_antes_de_mexer_em_busy() {
        let mut p = pool();
        p.desired_runners = 1;
        let idle = runner(1, RunnerStatus::Idle, at(0));
        let busy = runner(2, RunnerStatus::Busy, at(0));
        let listed = [
            container(&idle.name, "running"),
            container(&busy.name, "running"),
        ];
        assert_eq!(
            plan(
                &p,
                &[idle, busy],
                Some(&listed),
                &HashSet::new(),
                true,
                at(10)
            ),
            vec![Action::Retire { runner_id: 1 }]
        );
    }

    #[test]
    fn classificacao_de_saida_diferencia_job_falho_de_container_quebrado() {
        let job_failed = RunnerExit {
            exit_code: Some(1),
            job: Some("clippy".into()),
            result: Some("Failed".into()),
        };
        assert_eq!(
            exit_outcome(false, true, &job_failed),
            (RunnerStatus::Finished, None)
        );
        assert_eq!(
            should_deregister_on_exit(Some(9), None, Some("clippy")),
            None
        );

        let crash = RunnerExit {
            exit_code: Some(137),
            job: None,
            result: None,
        };
        let (status, err) = exit_outcome(false, false, &crash);
        assert_eq!(status, RunnerStatus::Failed);
        assert!(err.expect("erro").contains("137"));
        assert_eq!(should_deregister_on_exit(Some(9), None, None), Some(9));

        assert_eq!(
            exit_outcome(true, false, &crash),
            (RunnerStatus::Stopped, None)
        );
    }

    #[test]
    fn runner_com_ausencia_explicada_nao_vira_perdido_nem_abre_duplicado() {
        let p = pool();
        let mut starting = runner(3, RunnerStatus::Starting, at(0));
        starting.container = None;
        let late = at(STARTING_LOST_GRACE_SECS * 3);
        let accounted = HashSet::from([3]);
        assert!(plan(&p, &[starting], Some(&[]), &accounted, true, late).is_empty());
        // O container saiu, mas o Docker ainda o está apagando.
        let leaving = runner(3, RunnerStatus::Busy, at(0));
        let listed = [container(&leaving.name, "removing")];
        assert!(plan(&p, &[leaving], Some(&listed), &accounted, true, late).is_empty());
    }

    #[test]
    fn container_que_some_antes_de_conectar_e_falha() {
        let mut r = runner(1, RunnerStatus::Starting, at(0));
        let (status, error) = missing_outcome(&r);
        assert_eq!(status, RunnerStatus::Failed);
        assert!(error.expect("motivo").contains("imagem"));

        r.stop_requested = true;
        assert_eq!(missing_outcome(&r), (RunnerStatus::Stopped, None));

        let mut pulling = runner(2, RunnerStatus::Starting, at(0));
        pulling.container = None;
        assert_eq!(missing_outcome(&pulling), (RunnerStatus::Lost, None));
        let busy = runner(3, RunnerStatus::Busy, at(0));
        assert_eq!(missing_outcome(&busy), (RunnerStatus::Lost, None));
    }

    #[test]
    fn so_dispensa_runner_vivo_e_sem_job() {
        assert!(may_retire(&runner(1, RunnerStatus::Idle, at(0))));
        assert!(may_retire(&runner(1, RunnerStatus::Starting, at(0))));
        assert!(!may_retire(&runner(1, RunnerStatus::Busy, at(0))));
        assert!(!may_retire(&runner(1, RunnerStatus::Finished, at(0))));
        let mut picked = runner(1, RunnerStatus::Idle, at(0));
        picked.job_name = Some("clippy".into());
        assert!(!may_retire(&picked));
    }

    #[test]
    fn subida_e_cancelada_ao_pausar_remover_ou_parar() {
        let p = pool();
        let r = runner(1, RunnerStatus::Starting, at(0));
        assert!(start_still_wanted(Some(&p), Some(&r)));
        assert!(!start_still_wanted(None, Some(&r)));
        assert!(!start_still_wanted(Some(&p), None));

        let mut paused = p.clone();
        paused.enabled = false;
        assert!(!start_still_wanted(Some(&paused), Some(&r)));
        let mut removing = p.clone();
        removing.status = PoolStatus::Removing.as_str().into();
        assert!(!start_still_wanted(Some(&removing), Some(&r)));
        let mut stopping = r.clone();
        stopping.stop_requested = true;
        assert!(!start_still_wanted(Some(&p), Some(&stopping)));
        let stopped = runner(1, RunnerStatus::Stopped, at(0));
        assert!(!start_still_wanted(Some(&p), Some(&stopped)));
    }

    #[test]
    fn remocao_insiste_no_github_por_prazo_finito() {
        let mut p = pool();
        p.status = PoolStatus::Removing.as_str().into();
        assert!(!removal_cleanup_expired(&p, at(REMOVAL_CLEANUP_SECS - 1)));
        assert!(removal_cleanup_expired(&p, at(REMOVAL_CLEANUP_SECS)));
    }

    #[test]
    fn sondagem_espera_o_resultado_da_anterior() {
        let mut p = pool();
        p.desired_runners = 3;
        p.failures = 2;
        p.backoff_until = Some(at(10).into());
        let probe = runner(9, RunnerStatus::Starting, at(20));
        let listed = [container(&probe.name, "running")];
        let runners = [probe];
        let none = HashSet::new();
        assert!(plan(&p, &runners, Some(&listed), &none, true, at(40)).is_empty());

        p.status = PoolStatus::Error.as_str().into();
        p.failures = 5;
        assert!(plan(&p, &runners, Some(&listed), &none, true, at(40)).is_empty());
        assert_eq!(
            plan(&p, &[], Some(&[]), &none, true, at(40)),
            vec![Action::Start]
        );
    }

    #[test]
    fn nome_gerado_sempre_valido_e_cabe_no_banco() {
        for raw in [
            "monitor-de-rede-central",
            "  Prod / São Paulo #1  ",
            "",
            &"a".repeat(80),
        ] {
            let name = runner_name(raw, 42, "3f9a1c");
            assert!(name.len() <= 64, "longo demais: {name}");
            validate_runner_name(&name).unwrap_or_else(|e| panic!("inválido {name}: {e}"));
        }
    }

    #[test]
    fn on_demand_sem_demanda_fica_healthy_e_nao_abre_nem_aposenta_runner_despachado() {
        let mut p = pool();
        p.scaling_mode = demand::SCALING_ON_DEMAND.into();
        p.desired_runners = 2;
        let now = at(10);

        // Sem demanda e sem runners: ocioso saudável, nenhuma ação.
        assert!(plan_with_demand(&p, &[], Some(&[]), &HashSet::new(), true, 0, now).is_empty());
        assert_eq!(
            pool_status_with_demand(&p, &[], true, 0, now),
            PoolStatus::Healthy
        );

        // Com 1 demanda enfileirada: abre 1 runner e status fica Starting.
        assert_eq!(
            plan_with_demand(&p, &[], Some(&[]), &HashSet::new(), true, 1, now),
            vec![Action::Start]
        );
        assert_eq!(
            pool_status_with_demand(&p, &[], true, 1, now),
            PoolStatus::Starting
        );

        // Com 5 demandas e teto 2: abre no máximo 2 runners.
        assert_eq!(
            plan_with_demand(&p, &[], Some(&[]), &HashSet::new(), true, 5, now),
            vec![Action::Start, Action::Start]
        );

        // Runner recém-criado (`Idle`, sem job ainda) após demanda ter virado
        // `dispatched` (`pending_demand = 0`): NÃO aposenta prematuramente!
        let idle = runner(1, RunnerStatus::Idle, at(5));
        let listed = [container(&idle.name, "running")];
        assert!(plan_with_demand(
            &p,
            std::slice::from_ref(&idle),
            Some(&listed),
            &HashSet::new(),
            true,
            0,
            now
        )
        .is_empty());
        assert_eq!(
            pool_status_with_demand(&p, std::slice::from_ref(&idle), true, 0, now),
            PoolStatus::Healthy
        );

        // Chegou um 2º job enfileirado enquanto o 1º runner está vivo e teto é 2: abre o 2º.
        assert_eq!(
            plan_with_demand(
                &p,
                std::slice::from_ref(&idle),
                Some(&listed),
                &HashSet::new(),
                true,
                1,
                now
            ),
            vec![Action::Start]
        );

        // Ao pausar o pool `on_demand`, o runner ocioso é aposentado normalmente.
        p.enabled = false;
        assert_eq!(
            plan_with_demand(&p, &[idle], Some(&listed), &HashSet::new(), true, 0, now),
            vec![Action::Retire { runner_id: 1 }]
        );
    }

    #[test]
    fn on_demand_aposenta_apenas_quando_vivos_excedem_desired_runners() {
        let mut p = pool();
        p.scaling_mode = demand::SCALING_ON_DEMAND.into();
        p.desired_runners = 1;
        let idle = runner(1, RunnerStatus::Idle, at(0));
        let busy = runner(2, RunnerStatus::Busy, at(0));
        let listed = [
            container(&idle.name, "running"),
            container(&busy.name, "running"),
        ];
        assert_eq!(
            plan_with_demand(
                &p,
                &[idle, busy],
                Some(&listed),
                &HashSet::new(),
                true,
                0,
                at(10)
            ),
            vec![Action::Retire { runner_id: 1 }]
        );
    }

    #[test]
    fn on_demand_preserva_degraded_quando_ha_falhas_sem_demanda_pendente() {
        let mut p = pool();
        p.scaling_mode = demand::SCALING_ON_DEMAND.into();
        p.desired_runners = 1;
        p.failures = 1;
        p.last_error = Some("runner falhou ao iniciar".into());
        let now = at(10);

        assert_eq!(
            pool_status_with_demand(&p, &[], true, 0, now),
            PoolStatus::Degraded
        );

        p.failures = 0;
        assert_eq!(
            pool_status_with_demand(&p, &[], true, 0, now),
            PoolStatus::Healthy
        );
    }
}
