//! Runners do GitHub (ADR 029): `/api/deploys/runners`.
//!
//! Ver os pools e o histórico é de quem tem a área Servidores; tudo o que
//! fala com o GitHub ou muda estado fica sob `/github/` e, por isso, é só do
//! administrador (`users::request_is_allowed`). O controller grava a
//! intenção e o supervisor aplica; o andamento chega pelo SSE
//! (`deploys:runner-pool`).

use axum::{
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
};
use loco_rs::prelude::*;

use netmonitor_core::{
    audit::{authenticated_user, AuditAction},
    shared::errors::{AppError, AppResult},
};

use crate::{
    ci_runners::{diagnostics, events, hosts, pools, readiness},
    controllers::deploys::audit,
    dtos::ci_runners::{
        RunnerForkApprovalInput, RunnerHistoryQuery, RunnerHostInput, RunnerPoolInput,
        RunnerPoolPatch,
    },
    views::ci_runners::{RunnerHistoryView, RunnerPoolView, RunnerPoolsView},
};

async fn author(ctx: &AppContext, headers: &HeaderMap) -> AppResult<String> {
    Ok(authenticated_user(ctx, headers).await?.name)
}

async fn pool_view(ctx: &AppContext, id: i64) -> AppResult<RunnerPoolView> {
    pools::view(ctx, id)
        .await?
        .ok_or_else(|| AppError::not_found("Pool de runners não encontrado"))
}

async fn list(State(ctx): State<AppContext>) -> AppResult<Response> {
    Ok(format::json(RunnerPoolsView {
        pools: pools::views(&ctx).await?,
        hosts: hosts::views(&ctx).await?,
    })?)
}

async fn history(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
    Query(query): Query<RunnerHistoryQuery>,
) -> AppResult<Response> {
    let (items, total) = pools::history(&ctx.db, id, query.page, query.per_page).await?;
    Ok(format::json(RunnerHistoryView { items, total })?)
}

async fn pool_diagnostics(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
) -> AppResult<Response> {
    Ok(format::json(
        diagnostics::diagnose_pool(&ctx.db, id).await?,
    )?)
}

async fn check(
    State(ctx): State<AppContext>,
    Json(input): Json<RunnerPoolInput>,
) -> AppResult<Response> {
    Ok(format::json(
        readiness::evaluate_input(&ctx, &input).await?,
    )?)
}

async fn create(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Json(input): Json<RunnerPoolInput>,
) -> AppResult<Response> {
    let by = author(&ctx, &headers).await?;
    let row = pools::create_checked(&ctx, &input, &by).await?;
    let public = if row.public_repository {
        " (repositório público, termo aceito)"
    } else {
        ""
    };
    audit(
        &ctx,
        &headers,
        AuditAction::Create,
        (row.id, &row.name),
        format!(
            "Pool de runners do GitHub '{}' criado para {} (runtime {}, escala {}, até {} runner(s)){public}",
            row.name,
            row.repository.as_deref().unwrap_or_default(),
            row.runtime,
            row.scaling_mode,
            row.desired_runners
        ),
    )
    .await;
    events::notify_pool_change(&ctx, row.id).await;
    let view = pool_view(&ctx, row.id).await?;
    Ok((StatusCode::CREATED, Json(view)).into_response())
}

async fn update(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(patch): Json<RunnerPoolPatch>,
) -> AppResult<Response> {
    let row = pools::update(&ctx.db, id, &patch).await?;
    audit(
        &ctx,
        &headers,
        AuditAction::Update,
        (row.id, &row.name),
        format!(
            "Pool de runners do GitHub '{}' atualizado: {} runner(s), escala {}, {}",
            row.name,
            row.desired_runners,
            row.scaling_mode,
            if row.enabled { "ativo" } else { "pausado" }
        ),
    )
    .await;
    events::notify_pool_change(&ctx, row.id).await;
    Ok(format::json(pool_view(&ctx, row.id).await?)?)
}

async fn remove(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> AppResult<Response> {
    let row = pools::request_removal(&ctx.db, id).await?;
    audit(
        &ctx,
        &headers,
        AuditAction::Delete,
        (row.id, &row.name),
        format!("Remoção do pool de runners do GitHub '{}' pedida", row.name),
    )
    .await;
    events::notify_pool_change(&ctx, row.id).await;
    Ok(StatusCode::ACCEPTED.into_response())
}

async fn stop_runner(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path((pool_id, runner_id)): Path<(i64, i64)>,
) -> AppResult<Response> {
    let runner = pools::request_stop(&ctx.db, pool_id, runner_id).await?;
    audit(
        &ctx,
        &headers,
        AuditAction::Update,
        (pool_id, &runner.name),
        format!("Parada do runner do GitHub '{}' pedida", runner.name),
    )
    .await;
    events::notify_pool_change(&ctx, pool_id).await;
    Ok(StatusCode::ACCEPTED.into_response())
}

async fn fork_approval(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Json(input): Json<RunnerForkApprovalInput>,
) -> AppResult<Response> {
    let repository =
        pools::require_fork_approval(&ctx.db, input.connection_id, &input.repository).await?;
    audit(
        &ctx,
        &headers,
        AuditAction::Update,
        (input.connection_id, &repository),
        format!(
            "{repository} passou a exigir aprovação de todo PR de fork antes de rodar workflow"
        ),
    )
    .await;
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn update_host(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(agent_id): Path<i64>,
    Json(input): Json<RunnerHostInput>,
) -> AppResult<Response> {
    let by = author(&ctx, &headers).await?;
    let limits = hosts::validate(&input)?;
    let view = hosts::apply(&ctx, agent_id, &limits, &by).await?;
    let cpus_label = view
        .cpus
        .map_or_else(|| "sem teto de CPU".to_string(), |c| format!("{c} vCPU"));
    let mem_label = view
        .memory
        .as_deref()
        .map_or_else(|| "sem teto de memória".to_string(), ToString::to_string);
    audit(
        &ctx,
        &headers,
        AuditAction::Update,
        (agent_id, &view.agent_name),
        format!(
            "Limites de runners do servidor {}: até {}, {}, {}",
            view.agent_name, view.max_runners, cpus_label, mem_label
        ),
    )
    .await;
    Ok(format::json(view)?)
}

pub fn routes() -> Routes {
    Routes::new()
        .prefix("/deploys/runners")
        .add("/", get(list))
        .add("/{id}/history", get(history))
        .add("/pools/{id}/diagnostics", get(pool_diagnostics))
        .add("/github/readiness", post(check))
        .add("/github/hosts/{agent_id}", put(update_host))
        .add("/github/pools", post(create))
        .add("/github/pools/{id}", patch(update).delete(remove))
        .add(
            "/github/pools/{id}/runners/{runner_id}/stop",
            post(stop_runner),
        )
        .add("/github/fork-approval", post(fork_approval))
}
