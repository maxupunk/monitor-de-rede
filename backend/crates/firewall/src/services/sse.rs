//! Publicação de eventos SSE de estado do Firewall (AGENTS.md §9).
//!
//! Todos os eventos trafegam no stream global `GET /api/events/stream`
//! (`EventBus`), zero polling e zero endpoint SSE paralelo:
//! - `firewall:snapshot` (`publish_snapshot`, chave `"all"`) — estado inicial dos alvos;
//! - `firewall:target_updated` (`publish`, durável) — transição de alvo/drift/revisão/bloqueio;
//! - `firewall:apply_progress` (`publish_snapshot`, chave `"firewall-apply-<targetId>"`) —
//!   etapas do `apply` + `confirmDeadline`/`remainingSecs`/`serverNow` contra clock skew.

use chrono::{DateTime, Utc};
use loco_rs::app::AppContext;
use netmonitor_core::events::EventBus;
use uuid::Uuid;

use crate::views::{
    ApplyStage, FirewallApplyProgressEvent, FirewallSnapshotEvent, FirewallTargetSummary,
    FirewallTargetUpdatedEvent,
};

pub const EVENT_SNAPSHOT: &str = "firewall:snapshot";
pub const EVENT_TARGET_UPDATED: &str = "firewall:target_updated";
pub const EVENT_APPLY_PROGRESS: &str = "firewall:apply_progress";

#[must_use]
pub fn apply_progress_snapshot_key(target_id: i64) -> String {
    format!("firewall-apply-{target_id}")
}

/// Publica o snapshot consolidado dos alvos para abas novas e existentes.
pub fn publish_snapshot(ctx: &AppContext, targets: Vec<FirewallTargetSummary>) {
    let Ok(bus) = EventBus::from_context(ctx) else {
        return;
    };
    if let Ok(payload) = serde_json::to_value(FirewallSnapshotEvent { targets }) {
        bus.publish_snapshot(EVENT_SNAPSHOT, "all", payload);
    }
}

/// Publica atualização durável de um alvo (`event_outbox` + `LISTEN`/`NOTIFY`)
/// e mantém o snapshot consolidado `firewall:snapshot` (`"all"`) sincronizado
/// no `EventBus` para que novas abas e reconexões SSE não recebam estado obsoleto.
pub async fn publish_target_updated(ctx: &AppContext, target: FirewallTargetSummary) {
    let Ok(bus) = EventBus::from_context(ctx) else {
        return;
    };
    if let Ok(payload) = serde_json::to_value(FirewallTargetUpdatedEvent {
        target: target.clone(),
    }) {
        if let Err(err) = bus.publish(&ctx.db, EVENT_TARGET_UPDATED, payload).await {
            tracing::warn!(%err, "falha ao publicar evento firewall:target_updated");
        }
    }
    if let Ok(mut all) = crate::services::targets::list_targets(ctx, true, Utc::now()).await {
        if let Some(slot) = all.iter_mut().find(|item| item.id == target.id) {
            *slot = target;
        }
        publish_snapshot(ctx, all);
    }
}

/// Publica snapshot de progresso do `apply`/`commit-confirm` com `remainingSecs` e `serverNow`.
#[allow(clippy::too_many_arguments)]
pub fn publish_apply_progress(
    ctx: &AppContext,
    target_id: i64,
    transaction_id: Uuid,
    stage: ApplyStage,
    revision_id: Option<i64>,
    confirm_deadline: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
    message: Option<String>,
) {
    let Ok(bus) = EventBus::from_context(ctx) else {
        return;
    };
    let remaining_secs = confirm_deadline.map(|deadline| {
        let diff = (deadline - now).num_seconds();
        u32::try_from(diff.max(0)).unwrap_or(u32::MAX)
    });
    let event = FirewallApplyProgressEvent {
        target_id,
        transaction_id,
        stage,
        revision_id,
        confirm_deadline,
        remaining_secs,
        server_now: now,
        message,
    };
    if let Ok(payload) = serde_json::to_value(event) {
        bus.publish_snapshot(
            EVENT_APPLY_PROGRESS,
            apply_progress_snapshot_key(target_id),
            payload,
        );
    }
}

/// Remove o snapshot efêmero de progresso quando não há mais transação ativa.
pub fn forget_apply_progress(ctx: &AppContext, target_id: i64) {
    if let Ok(bus) = EventBus::from_context(ctx) {
        bus.forget_snapshots(&apply_progress_snapshot_key(target_id));
    }
}
