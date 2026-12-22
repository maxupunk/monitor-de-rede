//! As gravações do supervisor (ADR 029).
//!
//! Entre decidir e gravar passam chamadas ao agente e ao GitHub, e nesse meio
//! o operador pausa, retoma ou remove. Por isso toda gravação relê a linha,
//! travada, na mesma transação, e só aplica se a decisão ainda valer.

use std::collections::HashSet;

use chrono::{DateTime, Utc};
use loco_rs::app::AppContext;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, EntityTrait, QueryFilter, QueryOrder, QuerySelect,
    Set,
};
use uuid::Uuid;

use netmonitor_core::{
    models::{ci_runner_pools, ci_runners},
    shared::{
        errors::{AppError, AppResult},
        transaction::begin_write,
    },
};

use super::{plan, PoolStatus, RunnerStatus};

/// Quantos runners recentes do pool são carregados para a janela de contenção
/// de falhas.
const RECENT_RUNNERS_LIMIT: u64 = 50;
/// Quantos runners encerrados que ainda constam no GitHub entram por ciclo.
const PENDING_CLEANUP_LIMIT: u64 = 50;

// ── Pool ─────────────────────────────────────────────────────────────────

/// Relê o pool e aplica `change`, que devolve `false` para desistir. Pool em
/// remoção nunca é alterado: `removing` só existe na coluna de estado.
///
/// Devolve o pool como ficou; `None` quando já foi apagado.
///
/// # Errors
///
/// Banco.
pub async fn modify_pool<F>(
    ctx: &AppContext,
    pool_id: i64,
    change: F,
) -> AppResult<Option<ci_runner_pools::Model>>
where
    F: FnOnce(&ci_runner_pools::Model, &mut ci_runner_pools::ActiveModel) -> bool + Send,
{
    let txn = begin_write(&ctx.db).await?;
    let Some(current) = ci_runner_pools::Entity::find_by_id(pool_id)
        .lock_exclusive()
        .one(&txn)
        .await?
    else {
        return Ok(None);
    };
    let mut active: ci_runner_pools::ActiveModel = current.clone().into();
    if current.status == PoolStatus::Removing.as_str() || !change(&current, &mut active) {
        return Ok(Some(current));
    }
    let updated = active.update(&txn).await?;
    txn.commit().await?;
    Ok(Some(updated))
}

/// O que uma decisão muda no pool; `None` mantém o campo.
#[derive(Debug, Default)]
pub struct PoolChange {
    pub last_error: Option<Option<String>>,
    pub failures: Option<i32>,
    pub backoff_until: Option<Option<DateTime<Utc>>>,
}

impl PoolChange {
    /// Só a mensagem de erro.
    pub fn error(message: impl Into<String>) -> Self {
        Self {
            last_error: Some(Some(message.into())),
            ..Self::default()
        }
    }

    pub fn is_empty(&self) -> bool {
        self.last_error.is_none() && self.failures.is_none() && self.backoff_until.is_none()
    }

    pub fn apply(self, active: &mut ci_runner_pools::ActiveModel) {
        if let Some(error) = self.last_error {
            active.last_error = Set(error);
        }
        if let Some(failures) = self.failures {
            active.failures = Set(failures);
        }
        if let Some(until) = self.backoff_until {
            active.backoff_until = Set(until.map(Into::into));
        }
    }
}

/// Grava o estado decidido sobre `pool`. Se o pool mudou desde então, não
/// grava e devolve o atual, para o ciclo decidir de novo.
///
/// # Errors
///
/// `404` quando o pool já foi apagado; banco.
pub async fn update_pool_state(
    ctx: &AppContext,
    pool: &ci_runner_pools::Model,
    status: PoolStatus,
    change: PoolChange,
) -> AppResult<ci_runner_pools::Model> {
    modify_pool(ctx, pool.id, |current, active| {
        if !plan::same_basis(pool, current) {
            return false;
        }
        active.status = Set(status.as_str().to_string());
        change.apply(active);
        true
    })
    .await?
    .ok_or_else(|| AppError::not_found("Pool de runners não encontrado"))
}

/// Põe o pool em `error` por uma regra que impede runners, salvo se estiver
/// pausado. `became_public` registra que o repositório deixou de ser privado.
///
/// # Errors
///
/// Banco.
pub async fn block_pool(
    ctx: &AppContext,
    pool_id: i64,
    reason: &str,
    became_public: bool,
) -> AppResult<()> {
    modify_pool(ctx, pool_id, |current, active| {
        if became_public {
            active.public_repository = Set(true);
        }
        if current.enabled {
            active.status = Set(PoolStatus::Error.as_str().to_string());
        }
        active.last_error = Set(Some(reason.to_string()));
        true
    })
    .await?;
    Ok(())
}

/// # Errors
///
/// Banco.
pub async fn delete_pool(ctx: &AppContext, pool_id: i64) -> AppResult<()> {
    let txn = begin_write(&ctx.db).await?;
    ci_runner_pools::Entity::delete_by_id(pool_id)
        .exec(&txn)
        .await?;
    txn.commit().await?;
    Ok(())
}

// ── Runners ──────────────────────────────────────────────────────────────

fn live_filter() -> sea_orm::sea_query::SimpleExpr {
    ci_runners::Column::Status.is_in(RunnerStatus::LIVE.map(RunnerStatus::as_str))
}

/// Encerrados sem job que ainda constam no GitHub.
fn pending_cleanup(pool_id: i64) -> Condition {
    Condition::all()
        .add(ci_runners::Column::PoolId.eq(pool_id))
        .add(ci_runners::Column::Status.is_not_in(RunnerStatus::LIVE.map(RunnerStatus::as_str)))
        .add(ci_runners::Column::GithubRunnerId.is_not_null())
        .add(ci_runners::Column::JobName.is_null())
}

/// Os runners vivos, os recentes e os que ainda faltam tirar do GitHub.
///
/// # Errors
///
/// Banco.
pub async fn load_pool_runners(
    ctx: &AppContext,
    pool_id: i64,
) -> AppResult<Vec<ci_runners::Model>> {
    let mut runners = ci_runners::Entity::find()
        .filter(ci_runners::Column::PoolId.eq(pool_id))
        .filter(live_filter())
        .order_by_asc(ci_runners::Column::Id)
        .all(&ctx.db)
        .await?;
    let recent = ci_runners::Entity::find()
        .filter(ci_runners::Column::PoolId.eq(pool_id))
        .order_by_desc(ci_runners::Column::Id)
        .limit(RECENT_RUNNERS_LIMIT)
        .all(&ctx.db)
        .await?;
    let pending = ci_runners::Entity::find()
        .filter(pending_cleanup(pool_id))
        .order_by_desc(ci_runners::Column::Id)
        .limit(PENDING_CLEANUP_LIMIT)
        .all(&ctx.db)
        .await?;
    let mut seen: HashSet<i64> = runners.iter().map(|runner| runner.id).collect();
    for runner in recent.into_iter().chain(pending) {
        if seen.insert(runner.id) {
            runners.push(runner);
        }
    }
    Ok(runners)
}

/// Os runners do pool que ainda constam no GitHub.
///
/// # Errors
///
/// Banco.
pub async fn left_on_github(ctx: &AppContext, pool_id: i64) -> AppResult<Vec<ci_runners::Model>> {
    Ok(ci_runners::Entity::find()
        .filter(pending_cleanup(pool_id))
        .order_by_asc(ci_runners::Column::Id)
        .all(&ctx.db)
        .await?)
}

/// Relê o runner e aplica `change`, que devolve `false` para desistir.
/// Devolve o runner gravado; `None` quando nada foi gravado.
///
/// # Errors
///
/// Banco.
pub async fn modify_runner<F>(
    ctx: &AppContext,
    runner_id: i64,
    change: F,
) -> AppResult<Option<ci_runners::Model>>
where
    F: FnOnce(&ci_runners::Model, &mut ci_runners::ActiveModel) -> bool + Send,
{
    let txn = begin_write(&ctx.db).await?;
    let Some(current) = ci_runners::Entity::find_by_id(runner_id)
        .lock_exclusive()
        .one(&txn)
        .await?
    else {
        return Ok(None);
    };
    let mut active: ci_runners::ActiveModel = current.clone().into();
    if !change(&current, &mut active) {
        return Ok(None);
    }
    let updated = active.update(&txn).await?;
    txn.commit().await?;
    Ok(Some(updated))
}

fn is_live(runner: &ci_runners::Model) -> bool {
    RunnerStatus::parse(&runner.status).is_ok_and(RunnerStatus::is_live)
}

/// Encerra um runner vivo com o estado e o erro de `outcome`. `None` quando
/// ele já tinha encerrado: quem chegou primeiro sabia mais.
///
/// # Errors
///
/// Banco.
pub async fn close_runner<F>(
    ctx: &AppContext,
    runner_id: i64,
    now: DateTime<Utc>,
    outcome: F,
) -> AppResult<Option<ci_runners::Model>>
where
    F: FnOnce(&ci_runners::Model, &mut ci_runners::ActiveModel) -> (RunnerStatus, Option<String>)
        + Send,
{
    modify_runner(ctx, runner_id, |current, active| {
        if !is_live(current) {
            return false;
        }
        let (status, error) = outcome(current, active);
        active.status = Set(status.as_str().to_string());
        active.error = Set(error);
        active.finished_at = Set(Some(now.into()));
        true
    })
    .await
}

/// Anota que a parada é nossa, para a saída do container não contar como
/// falha. Com `only_without_job`, desiste se o runner pegou um job.
///
/// # Errors
///
/// Banco.
pub async fn mark_stopping(
    ctx: &AppContext,
    runner_id: i64,
    only_without_job: bool,
) -> AppResult<bool> {
    let marked = modify_runner(ctx, runner_id, |current, active| {
        if !is_live(current) || (only_without_job && !plan::may_retire(current)) {
            return false;
        }
        active.stop_requested = Set(true);
        true
    })
    .await?;
    Ok(marked.is_some())
}

/// Avança a subida de um runner aplicando `change`, se ela ainda valer
/// ([`plan::start_still_wanted`]). `false` = cancelada, nada foi gravado.
///
/// # Errors
///
/// Banco.
pub async fn advance_start<F>(
    ctx: &AppContext,
    pool_id: i64,
    runner_id: i64,
    change: F,
) -> AppResult<bool>
where
    F: FnOnce(&mut ci_runners::ActiveModel) + Send,
{
    let txn = begin_write(&ctx.db).await?;
    // O pool primeiro: a mesma ordem de trava da remoção em cascata.
    let pool = ci_runner_pools::Entity::find_by_id(pool_id)
        .lock_exclusive()
        .one(&txn)
        .await?;
    let runner = ci_runners::Entity::find_by_id(runner_id)
        .lock_exclusive()
        .one(&txn)
        .await?;
    if !plan::start_still_wanted(pool.as_ref(), runner.as_ref()) {
        return Ok(false);
    }
    if let Some(runner) = runner {
        let mut active: ci_runners::ActiveModel = runner.into();
        change(&mut active);
        active.update(&txn).await?;
    }
    txn.commit().await?;
    Ok(true)
}

/// Adota um container que o agente roda e o banco não dá por vivo.
///
/// # Errors
///
/// Banco.
pub async fn adopt_runner(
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
        .lock_exclusive()
        .one(&txn)
        .await?;
    let row = match existing {
        Some(runner) if is_live(&runner) => runner,
        Some(runner) => {
            let mut active: ci_runners::ActiveModel = runner.into();
            active.status = Set(RunnerStatus::Starting.as_str().to_string());
            if container.is_some() {
                active.container = Set(container);
            }
            active.finished_at = Set(None);
            active.update(&txn).await?
        }
        None => {
            starting_row(pool_id, name.to_string(), container, Some(now))
                .insert(&txn)
                .await?
        }
    };
    txn.commit().await?;
    Ok(row)
}

fn starting_row(
    pool_id: i64,
    name: String,
    container: Option<String>,
    started_at: Option<DateTime<Utc>>,
) -> ci_runners::ActiveModel {
    ci_runners::ActiveModel {
        pool_id: Set(pool_id),
        name: Set(name),
        container: Set(container),
        status: Set(RunnerStatus::Starting.as_str().to_string()),
        stop_requested: Set(false),
        started_at: Set(started_at.map(Into::into)),
        ..Default::default()
    }
}

/// A linha de um runner novo, com nome próprio.
///
/// # Errors
///
/// Banco.
pub async fn insert_starting_runner(
    ctx: &AppContext,
    pool: &ci_runner_pools::Model,
) -> AppResult<ci_runners::Model> {
    let suffix = &Uuid::new_v4().simple().to_string()[..6];
    let name = plan::runner_name(&pool.name, pool.id, suffix);
    let txn = begin_write(&ctx.db).await?;
    let row = starting_row(pool.id, name, None, None).insert(&txn).await?;
    txn.commit().await?;
    Ok(row)
}

/// O runner já não consta no GitHub.
///
/// # Errors
///
/// Banco.
pub async fn clear_github_runner_id(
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
