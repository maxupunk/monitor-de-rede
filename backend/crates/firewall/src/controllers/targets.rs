//! Endpoints HTTP de alvos, onboarding (`probe`/`inspect`/`import`), revisões,
//! rascunhos e presets do Firewall (`/api/firewall/targets*`, `/api/firewall/presets`).

use axum::{
    extract::{Path, Query},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
};
use chrono::Utc;
use loco_rs::prelude::*;
use netmonitor_core::{
    audit::{AuditAction, ResourceType},
    devices::access::DeviceSshMode,
    shared::{body::optional_body, errors::AppResult},
};
use serde::Deserialize;

use crate::{
    controllers::auth::{caller_is_admin, require_admin},
    services::{audit, presets, revisions, targets},
    views::{CreateTargetInput, ImportTargetInput, SaveDraftInput, UpdateTargetInput},
};

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RevisionsListQuery {
    pub page: Option<u64>,
    pub limit: Option<u64>,
}

/// `GET /api/firewall/targets`
pub async fn list_targets(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
) -> AppResult<Response> {
    let is_admin = caller_is_admin(&ctx, &headers).await;
    let list = targets::list_targets(&ctx, is_admin, Utc::now()).await?;
    Ok(format::json(list)?)
}

/// `POST /api/firewall/targets` (admin-only)
pub async fn create_target(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Json(input): Json<CreateTargetInput>,
) -> AppResult<Response> {
    let _admin = require_admin(&ctx, &headers).await?;
    let summary = targets::create_target(&ctx, input, Utc::now()).await?;
    audit::record_action(
        &ctx.db,
        &headers,
        AuditAction::Create,
        ResourceType::FirewallTarget,
        Some(summary.id),
        &summary.name,
        "Alvo de firewall cadastrado",
        None,
    )
    .await;
    Ok((StatusCode::CREATED, axum::Json(summary)).into_response())
}

/// `GET /api/firewall/targets/{id}`
pub async fn get_target(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> AppResult<Response> {
    let is_admin = caller_is_admin(&ctx, &headers).await;
    let detail = targets::get_target(&ctx, id, is_admin, Utc::now()).await?;
    Ok(format::json(detail)?)
}

/// `PUT /api/firewall/targets/{id}` (admin-only)
pub async fn update_target(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(input): Json<UpdateTargetInput>,
) -> AppResult<Response> {
    let _admin = require_admin(&ctx, &headers).await?;
    let summary = targets::update_target(&ctx, id, input, Utc::now()).await?;
    audit::record_action(
        &ctx.db,
        &headers,
        AuditAction::Update,
        ResourceType::FirewallTarget,
        Some(summary.id),
        &summary.name,
        "Configurações do alvo de firewall atualizadas",
        None,
    )
    .await;
    Ok(format::json(summary)?)
}

/// `DELETE /api/firewall/targets/{id}` (admin-only)
pub async fn delete_target(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> AppResult<Response> {
    let _admin = require_admin(&ctx, &headers).await?;
    let removed = targets::find_target(&ctx.db, id).await?;
    targets::delete_target(&ctx, id, Utc::now()).await?;
    audit::record_action(
        &ctx.db,
        &headers,
        AuditAction::Delete,
        ResourceType::FirewallTarget,
        Some(removed.id),
        &removed.name,
        "Alvo de firewall removido",
        None,
    )
    .await;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// `POST /api/firewall/targets/{id}/probe` (admin-only)
pub async fn probe_target(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> AppResult<Response> {
    let _admin = require_admin(&ctx, &headers).await?;
    let report = targets::probe_target(&ctx, id, Utc::now()).await?;
    Ok(format::json(report)?)
}

/// `POST /api/firewall/targets/{id}/inspect` (admin-only)
pub async fn inspect_target(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> AppResult<Response> {
    let _admin = require_admin(&ctx, &headers).await?;
    let result =
        targets::inspect_target(&ctx, id, DeviceSshMode::Interactive, true, Utc::now()).await?;
    Ok(format::json(result)?)
}

/// `POST /api/firewall/targets/{id}/import` (admin-only)
pub async fn import_target(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    body: String,
) -> AppResult<Response> {
    let admin = require_admin(&ctx, &headers).await?;
    let input: ImportTargetInput = optional_body(&body);
    let result = targets::import_target(&ctx, id, input, Some(admin.user_id), Utc::now()).await?;
    audit::record_action(
        &ctx.db,
        &headers,
        AuditAction::Create,
        ResourceType::FirewallRevision,
        Some(result.revision_id),
        &format!("v{}", result.version),
        &format!("Ruleset importado do alvo #{id}"),
        None,
    )
    .await;
    Ok((StatusCode::CREATED, axum::Json(result)).into_response())
}

/// `GET /api/firewall/targets/{id}/revisions` (dual-mode: array sem `?page`, paginado com `?page`)
pub async fn list_revisions(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
    Query(query): Query<RevisionsListQuery>,
) -> AppResult<Response> {
    let _ = targets::find_target(&ctx.db, id).await?;
    if let Some(page) = query.page {
        let paginated = revisions::list_paginated(&ctx.db, id, Some(page), query.limit).await?;
        Ok(format::json(paginated)?)
    } else {
        let list = revisions::list_all(&ctx.db, id).await?;
        Ok(format::json(list)?)
    }
}

/// `GET /api/firewall/targets/{id}/revisions/{rev_id}`
pub async fn get_revision(
    State(ctx): State<AppContext>,
    Path((id, rev_id)): Path<(i64, i64)>,
) -> AppResult<Response> {
    let detail = revisions::get_detail(&ctx.db, id, rev_id).await?;
    Ok(format::json(detail)?)
}

/// `POST /api/firewall/targets/{id}/draft` (admin-only)
pub async fn save_draft(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(input): Json<SaveDraftInput>,
) -> AppResult<Response> {
    let admin = require_admin(&ctx, &headers).await?;
    let resp = revisions::save_draft(&ctx.db, id, input, Some(admin.user_id), Utc::now()).await?;
    audit::record_action(
        &ctx.db,
        &headers,
        AuditAction::Create,
        ResourceType::FirewallRevision,
        Some(resp.revision_id),
        &format!("v{}", resp.version),
        &format!("Rascunho de firewall salvo para o alvo #{id}"),
        None,
    )
    .await;
    Ok((StatusCode::CREATED, axum::Json(resp)).into_response())
}

/// `GET /api/firewall/presets`
pub async fn list_presets() -> AppResult<Response> {
    Ok(format::json(presets::catalog())?)
}
