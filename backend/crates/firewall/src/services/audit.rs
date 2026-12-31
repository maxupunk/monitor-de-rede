//! Helpers DRY de auditoria para mutações do módulo Firewall (ADR 036 §6).
//!
//! Toda mutação (alvo, rascunho, aplicação, confirmação, reversão, bloqueio
//! rápido e desligamento do `ManagementGuard`) grava linha em `audit_logs`
//! isolando falhas de gravação da operação principal.

use axum::http::HeaderMap;
use netmonitor_core::audit::{
    record_as, AuditAction, AuditActor, AuditChanges, AuditEntryInput, ResourceType,
};
use sea_orm::ConnectionTrait;
use serde_json::Value;

/// Registra uma ação auditada a partir dos cabeçalhos HTTP.
#[allow(clippy::too_many_arguments)]
pub async fn record_action<C: ConnectionTrait>(
    db: &C,
    headers: &HeaderMap,
    action: AuditAction,
    resource_type: ResourceType,
    resource_id: Option<i64>,
    resource_label: impl Into<String>,
    description: impl Into<String>,
    changes: Option<(Option<Value>, Option<Value>)>,
) {
    let actor = AuditActor::from_headers(headers, db)
        .await
        .unwrap_or_default();
    record_as(
        db,
        actor,
        AuditEntryInput {
            action,
            resource_type,
            resource_id,
            resource_label: Some(resource_label.into()),
            description: Some(description.into()),
            changes: changes.map(|(old, new)| AuditChanges { old, new }),
        },
    )
    .await;
}

/// Registra uma ação auditada disparada por ator já resolvido (ex.: ferramenta IA ou rotina).
#[allow(clippy::too_many_arguments)]
pub async fn record_actor_action<C: ConnectionTrait>(
    db: &C,
    actor: AuditActor,
    action: AuditAction,
    resource_type: ResourceType,
    resource_id: Option<i64>,
    resource_label: impl Into<String>,
    description: impl Into<String>,
    changes: Option<(Option<Value>, Option<Value>)>,
) {
    record_as(
        db,
        actor,
        AuditEntryInput {
            action,
            resource_type,
            resource_id,
            resource_label: Some(resource_label.into()),
            description: Some(description.into()),
            changes: changes.map(|(old, new)| AuditChanges { old, new }),
        },
    )
    .await;
}
