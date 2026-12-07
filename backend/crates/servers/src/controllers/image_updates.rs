//! Atualização de imagens nos servidores Docker (ADR 030): `/api/docker/updates`
//! e `/api/docker/{host}/updates/*`.
//!
//! Leitura é de quem tem a área Servidores; mutação (verificar, aplicar,
//! aprovar/rejeitar/cancelar/reverter, políticas e configurações) é só do
//! administrador da área (`users::request_is_allowed` para `/api/docker/*`).
//! O andamento em tempo real chega pelo SSE `docker:updates` e `docker:operation`.

use axum::{
    extract::{FromRequestParts, RawPathParams},
    http::{request::Parts, HeaderMap, StatusCode},
    response::IntoResponse,
};
use chrono::Utc;
use loco_rs::prelude::*;

use netmonitor_core::{
    agents::HostKey,
    audit::{authenticated_user, AuditAction, ResourceType},
    shared::errors::{AppError, AppResult},
};

use crate::{
    docker::hosts,
    dtos::image_updates::{
        ApplyImageUpdatesInput, ImageUpdatePolicyInput, ImageUpdateRunsQuery,
        ImageUpdateWorkflowQuery,
    },
    image_updates::{
        checker, dispatcher, events,
        governor::RegistryGovernor,
        policies, runs,
        settings::{self, ImageUpdateSettings},
    },
    views::image_updates::{
        hydrate_host, hydrate_overview, workflow_snippet, ApplyImageUpdatesResult,
        ImageUpdateHistoryView, ImageUpdatePolicyView, ImageUpdateRunView, ImageUpdateWorkflowView,
    },
};

/// Extrai e valida `{host}` (`agent-<id>`) da rota.
struct HostParam(HostKey);

impl FromRequestParts<AppContext> for HostParam {
    type Rejection = AppError;

    async fn from_request_parts(
        parts: &mut Parts,
        ctx: &AppContext,
    ) -> Result<Self, Self::Rejection> {
        let params = RawPathParams::from_request_parts(parts, ctx)
            .await
            .map_err(|_| AppError::validation("Host Docker inválido"))?;
        let key = params
            .iter()
            .find(|(name, _)| *name == "host")
            .ok_or_else(|| AppError::validation("Host Docker inválido"))?
            .1
            .parse::<HostKey>()?;
        Ok(Self(key))
    }
}

async fn author(ctx: &AppContext, headers: &HeaderMap) -> AppResult<String> {
    Ok(authenticated_user(ctx, headers).await?.name)
}

async fn audit_container(
    ctx: &AppContext,
    headers: &HeaderMap,
    action: AuditAction,
    resource: (i64, &str),
    description: String,
) {
    netmonitor_core::audit::record(
        &ctx.db,
        headers,
        action,
        ResourceType::DockerContainer,
        resource,
        description,
    )
    .await;
}

// ── Estado e histórico ───────────────────────────────────────────────────

async fn overview(State(ctx): State<AppContext>) -> AppResult<Response> {
    Ok(format::json(hydrate_overview(&ctx).await?)?)
}

async fn host_updates(
    State(ctx): State<AppContext>,
    HostParam(host): HostParam,
) -> AppResult<Response> {
    let checking = RegistryGovernor::from_context(&ctx).is_checking(host.probe_id());
    Ok(format::json(
        hydrate_host(&ctx, host.probe_id(), checking).await?,
    )?)
}

async fn check_host(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    HostParam(host): HostParam,
) -> AppResult<Response> {
    let _ = hosts::resolve(&ctx, host)?;
    audit_container(
        &ctx,
        &headers,
        AuditAction::Execute,
        (host.probe_id(), &host.to_string()),
        format!("Verificação de atualizações de imagens disparada em {host}"),
    )
    .await;
    let bg = ctx.clone();
    tokio::spawn(async move {
        if let Err(error) = checker::check_host(&bg, &host, Utc::now(), true).await {
            tracing::warn!(%host, %error, "verificação manual de imagens falhou");
        }
    });
    Ok(StatusCode::ACCEPTED.into_response())
}

async fn apply_updates(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    HostParam(host): HostParam,
    Json(input): Json<ApplyImageUpdatesInput>,
) -> AppResult<Response> {
    let selection = input.validate()?;
    let _ = hosts::resolve(&ctx, host)?;
    let by = author(&ctx, &headers).await?;
    let (batch_id, created) =
        runs::enqueue_manual(&ctx.db, host.probe_id(), &selection, &by).await?;
    let names: Vec<&str> = created.iter().map(|r| r.container_name.as_str()).collect();
    audit_container(
        &ctx,
        &headers,
        AuditAction::Update,
        (host.probe_id(), &host.to_string()),
        format!(
            "Atualização de imagem pedida em {host} para {} container(s): {}",
            names.len(),
            names.join(", ")
        ),
    )
    .await;
    let run_ids: Vec<i64> = created.iter().map(|r| r.id).collect();
    events::publish_host(&ctx, &host).await;
    dispatcher::spawn_runs(&ctx, run_ids);
    let view = ApplyImageUpdatesResult {
        batch_id,
        runs: created.iter().map(ImageUpdateRunView::from).collect(),
    };
    Ok((StatusCode::ACCEPTED, Json(view)).into_response())
}

async fn approve_run(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    HostParam(host): HostParam,
    Path((_host, id)): Path<(String, i64)>,
) -> AppResult<Response> {
    let by = author(&ctx, &headers).await?;
    let row = runs::approve(&ctx.db, host.probe_id(), id, &by).await?;
    audit_container(
        &ctx,
        &headers,
        AuditAction::Update,
        (row.id, &row.container_name),
        format!(
            "Atualização #{id} do container '{}' em {host} aprovada",
            row.container_name
        ),
    )
    .await;
    events::publish_host(&ctx, &host).await;
    dispatcher::nudge(&ctx);
    Ok(format::json(ImageUpdateRunView::from(&row))?)
}

async fn reject_run(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    HostParam(host): HostParam,
    Path((_host, id)): Path<(String, i64)>,
) -> AppResult<Response> {
    let by = author(&ctx, &headers).await?;
    let row = runs::reject(&ctx.db, host.probe_id(), id, &by, Utc::now()).await?;
    audit_container(
        &ctx,
        &headers,
        AuditAction::Update,
        (row.id, &row.container_name),
        format!(
            "Atualização #{id} do container '{}' em {host} rejeitada",
            row.container_name
        ),
    )
    .await;
    events::publish_host(&ctx, &host).await;
    Ok(format::json(ImageUpdateRunView::from(&row))?)
}

async fn cancel_run(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    HostParam(host): HostParam,
    Path((_host, id)): Path<(String, i64)>,
) -> AppResult<Response> {
    let by = author(&ctx, &headers).await?;
    let row = runs::cancel(
        &ctx.db,
        host.probe_id(),
        id,
        Some(&format!("Cancelada por {by}")),
        Utc::now(),
    )
    .await?;
    audit_container(
        &ctx,
        &headers,
        AuditAction::Update,
        (row.id, &row.container_name),
        format!(
            "Atualização #{id} do container '{}' em {host} cancelada",
            row.container_name
        ),
    )
    .await;
    events::publish_host(&ctx, &host).await;
    Ok(format::json(ImageUpdateRunView::from(&row))?)
}

async fn revert_run(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    HostParam(host): HostParam,
    Path((_host, id)): Path<(String, i64)>,
) -> AppResult<Response> {
    let _ = hosts::resolve(&ctx, host)?;
    let by = author(&ctx, &headers).await?;
    let row = runs::create_revert(&ctx.db, host.probe_id(), id, &by).await?;
    audit_container(
        &ctx,
        &headers,
        AuditAction::Update,
        (row.id, &row.container_name),
        format!(
            "Reversão do container '{}' em {host} pedida a partir da execução #{id}",
            row.container_name
        ),
    )
    .await;
    events::publish_host(&ctx, &host).await;
    dispatcher::spawn_runs(&ctx, vec![row.id]);
    Ok((StatusCode::ACCEPTED, Json(ImageUpdateRunView::from(&row))).into_response())
}

async fn list_runs(
    State(ctx): State<AppContext>,
    Query(query): Query<ImageUpdateRunsQuery>,
) -> AppResult<Response> {
    let probe_id = match query
        .host
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(raw) => Some(raw.parse::<HostKey>()?.probe_id()),
        None => None,
    };
    let (rows, total) = runs::history(
        &ctx.db,
        probe_id,
        query.container.as_deref(),
        query.page,
        query.per_page,
    )
    .await?;
    Ok(format::json(ImageUpdateHistoryView {
        items: rows.iter().map(ImageUpdateRunView::from).collect(),
        total,
    })?)
}

// ── Políticas, configurações e snippet ───────────────────────────────────

async fn list_policies(State(ctx): State<AppContext>) -> AppResult<Response> {
    let rows = policies::list(&ctx.db).await?;
    let views: Vec<ImageUpdatePolicyView> = rows.iter().map(ImageUpdatePolicyView::from).collect();
    Ok(format::json(views)?)
}

async fn create_policy(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Json(input): Json<ImageUpdatePolicyInput>,
) -> AppResult<Response> {
    let by = author(&ctx, &headers).await?;
    let row = policies::create(&ctx.db, &input, Some(&by)).await?;
    let target = if row.target.is_empty() {
        format!("agent-{}", row.probe_id)
    } else {
        row.target.clone()
    };
    audit_container(
        &ctx,
        &headers,
        AuditAction::Create,
        (row.id, &target),
        format!(
            "Política de atualização de imagens ({}: {}) criada com modo {}",
            row.scope, target, row.mode
        ),
    )
    .await;
    events::publish_host(&ctx, &HostKey::agent(row.probe_id)).await;
    Ok((StatusCode::CREATED, Json(ImageUpdatePolicyView::from(&row))).into_response())
}

async fn update_policy(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(input): Json<ImageUpdatePolicyInput>,
) -> AppResult<Response> {
    let row = policies::update(&ctx.db, id, &input).await?;
    let target = if row.target.is_empty() {
        format!("agent-{}", row.probe_id)
    } else {
        row.target.clone()
    };
    audit_container(
        &ctx,
        &headers,
        AuditAction::Update,
        (row.id, &target),
        format!(
            "Política de atualização de imagens #{id} ({}: {}) atualizada para modo {}",
            row.scope, target, row.mode
        ),
    )
    .await;
    events::publish_host(&ctx, &HostKey::agent(row.probe_id)).await;
    Ok(format::json(ImageUpdatePolicyView::from(&row))?)
}

async fn delete_policy(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> AppResult<Response> {
    let row = policies::delete(&ctx.db, id).await?;
    let target = if row.target.is_empty() {
        format!("agent-{}", row.probe_id)
    } else {
        row.target.clone()
    };
    audit_container(
        &ctx,
        &headers,
        AuditAction::Delete,
        (row.id, &target),
        format!(
            "Política de atualização de imagens #{id} ({}: {}) removida",
            row.scope, target
        ),
    )
    .await;
    events::publish_host(&ctx, &HostKey::agent(row.probe_id)).await;
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn get_settings(State(ctx): State<AppContext>) -> AppResult<Response> {
    Ok(format::json(settings::load(&ctx.db).await?)?)
}

async fn put_settings(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Json(input): Json<ImageUpdateSettings>,
) -> AppResult<Response> {
    let saved = settings::save(&ctx.db, &input).await?;
    audit_container(
        &ctx,
        &headers,
        AuditAction::Update,
        (0, "image_updates"),
        format!(
            "Configurações de atualização de imagens salvas (ativo={}, intervalo={}h, modo={})",
            saved.enabled,
            saved.interval_hours,
            saved.default_mode.as_str()
        ),
    )
    .await;
    Ok(format::json(saved)?)
}

async fn workflow(Query(query): Query<ImageUpdateWorkflowQuery>) -> AppResult<Response> {
    Ok(format::json(ImageUpdateWorkflowView {
        snippet: workflow_snippet(query.origin.as_deref(), query.image.as_deref()),
    })?)
}

pub fn routes() -> Routes {
    Routes::new()
        .prefix("/docker")
        .add("/updates", get(overview))
        .add("/updates/runs", get(list_runs))
        .add("/updates/policies", get(list_policies).post(create_policy))
        .add(
            "/updates/policies/{id}",
            put(update_policy).delete(delete_policy),
        )
        .add("/updates/settings", get(get_settings).put(put_settings))
        .add("/updates/workflow", get(workflow))
        .add("/{host}/updates", get(host_updates))
        .add("/{host}/updates/check", post(check_host))
        .add("/{host}/updates/apply", post(apply_updates))
        .add("/{host}/updates/runs/{id}/approve", post(approve_run))
        .add("/{host}/updates/runs/{id}/reject", post(reject_run))
        .add("/{host}/updates/runs/{id}/cancel", post(cancel_run))
        .add("/{host}/updates/runs/{id}/revert", post(revert_run))
}
