//! Endpoints HTTP de operações críticas do Firewall:
//! - `POST /api/firewall/targets/{id}/plan` (admin completo ou operator simulação)
//! - `POST /api/firewall/targets/{id}/apply` (admin-only, commit-confirm + trava otimista + 422)
//! - `POST /api/firewall/targets/{id}/confirm` (admin-only)
//! - `POST /api/firewall/targets/{id}/rollback` (admin-only)
//! - `GET|POST /api/firewall/targets/{id}/quick-blocks`, `DELETE .../quick-blocks/{block_id}` (admin-only nas mutações)

use axum::{
    extract::Path,
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
};
use chrono::Utc;
use loco_rs::prelude::*;
use netmonitor_core::{
    audit::{AuditAction, ResourceType},
    shared::{body::optional_body, client_addr, errors::AppResult},
};

use crate::{
    controllers::auth::{require_admin, require_plan_access},
    services::{apply, audit, plan, quick_blocks},
    views::{ApplyChangesInput, CreateQuickBlockInput, PlanChangesInput, TransactionActionInput},
};

/// `POST /api/firewall/targets/{id}/plan` (`admin` ou `operator` em modo simulação).
pub async fn plan_changes(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    body: String,
) -> AppResult<Response> {
    let caller = require_plan_access(&ctx, &headers).await?;
    let input: PlanChangesInput = optional_body(&body);
    let resp = plan::plan_changes(&ctx, id, input, caller.is_admin(), Utc::now()).await?;
    Ok(format::json(resp)?)
}

/// `POST /api/firewall/targets/{id}/apply` (admin-only).
pub async fn apply_changes(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(input): Json<ApplyChangesInput>,
) -> AppResult<Response> {
    let admin = require_admin(&ctx, &headers).await?;
    let resp = apply::apply_changes(&ctx, id, input, Some(admin.user_id), Utc::now()).await?;
    audit::record_action(
        &ctx.db,
        &headers,
        AuditAction::Execute,
        ResourceType::FirewallRevision,
        resp.receipt.revision_id,
        &format!("v{}", resp.version),
        &format!(
            "Alterações de firewall aplicadas no alvo '{}' (tx={}, autoRollback={})",
            resp.target.name, resp.receipt.transaction_id, resp.receipt.auto_rollback_armed
        ),
        None,
    )
    .await;
    Ok(format::json(resp)?)
}

/// `POST /api/firewall/targets/{id}/confirm` (admin-only).
pub async fn confirm_transaction(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(input): Json<TransactionActionInput>,
) -> AppResult<Response> {
    let _admin = require_admin(&ctx, &headers).await?;
    let resp = apply::confirm_transaction(&ctx, id, input.transaction_id, Utc::now()).await?;
    audit::record_action(
        &ctx.db,
        &headers,
        AuditAction::Update,
        ResourceType::FirewallTarget,
        Some(resp.target.id),
        &resp.target.name,
        &format!(
            "Transação de firewall confirmada (tx={})",
            resp.receipt.transaction_id
        ),
        None,
    )
    .await;
    Ok(format::json(resp)?)
}

/// `POST /api/firewall/targets/{id}/rollback` (admin-only).
pub async fn rollback_transaction(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(input): Json<TransactionActionInput>,
) -> AppResult<Response> {
    let _admin = require_admin(&ctx, &headers).await?;
    let resp = apply::rollback_transaction(&ctx, id, input.transaction_id, Utc::now()).await?;
    audit::record_action(
        &ctx.db,
        &headers,
        AuditAction::Update,
        ResourceType::FirewallTarget,
        Some(resp.target.id),
        &resp.target.name,
        &format!(
            "Transação de firewall revertida (tx={})",
            resp.receipt.transaction_id
        ),
        None,
    )
    .await;
    Ok(format::json(resp)?)
}

/// `GET /api/firewall/targets/{id}/quick-blocks`
pub async fn list_quick_blocks(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
) -> AppResult<Response> {
    let blocks = quick_blocks::list_quick_blocks(&ctx.db, id).await?;
    Ok(format::json(blocks)?)
}

/// `POST /api/firewall/targets/{id}/quick-blocks` (admin-only + anti-lockout 422).
pub async fn create_quick_block(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(input): Json<CreateQuickBlockInput>,
) -> AppResult<Response> {
    let admin = require_admin(&ctx, &headers).await?;
    let requester_ip = client_addr::origin(&headers).ip;
    let block = quick_blocks::create_quick_block(
        &ctx,
        id,
        input,
        requester_ip,
        Some(admin.user_id),
        Utc::now(),
    )
    .await?;
    audit::record_action(
        &ctx.db,
        &headers,
        AuditAction::Create,
        ResourceType::FirewallQuickBlock,
        Some(block.id),
        &block.cidr,
        &format!("Bloqueio rápido aplicado no alvo #{id}: {}", block.cidr),
        None,
    )
    .await;
    Ok((StatusCode::CREATED, axum::Json(block)).into_response())
}

/// `DELETE /api/firewall/targets/{id}/quick-blocks/{block_id}` (admin-only).
pub async fn revoke_quick_block(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path((id, block_id)): Path<(i64, i64)>,
) -> AppResult<Response> {
    let admin = require_admin(&ctx, &headers).await?;
    let revoked =
        quick_blocks::revoke_quick_block(&ctx, id, block_id, Some(admin.user_id), Utc::now())
            .await?;
    audit::record_action(
        &ctx.db,
        &headers,
        AuditAction::Delete,
        ResourceType::FirewallQuickBlock,
        Some(revoked.id),
        &revoked.cidr,
        &format!("Bloqueio rápido revogado no alvo #{id}: {}", revoked.cidr),
        None,
    )
    .await;
    Ok(format::json(revoked)?)
}
