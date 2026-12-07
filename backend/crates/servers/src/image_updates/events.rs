//! Tempo real das atualizações de imagem pelo SSE `docker:updates` (ADR 030 §5).
//!
//! * Snapshot por servidor Docker sob a chave `docker-updates:{hostKey}`, com
//!   payload [`ImageUpdatesHostView`] (inclui os `activeRuns`).
//! * Agente removido: esquece o snapshot e envia `{ "hostKey": ..., "deleted": true }`.
//! * O prefixo `docker:` já pertence a `ServersPolicy::event_prefixes`.

use loco_rs::app::AppContext;
use serde_json::json;

use netmonitor_core::{agents::HostKey, events::EventBus, shared::errors::AppError};

use crate::views::image_updates::hydrate_host;

use super::governor::RegistryGovernor;

/// Tópico SSE das atualizações de imagem.
pub const UPDATES_EVENT: &str = "docker:updates";

/// Chave do snapshot por servidor no barramento SSE.
#[must_use]
pub fn snapshot_key(host_key: &HostKey) -> String {
    format!("docker-updates:{host_key}")
}

/// Publica o snapshot atualizado do servidor `host_key` em `docker:updates`.
///
/// Se o agente foi removido, esquece o snapshot e publica `deleted: true`.
pub async fn publish_host(ctx: &AppContext, host_key: &HostKey) {
    let Ok(bus) = EventBus::from_context(ctx) else {
        return;
    };
    let checking = RegistryGovernor::from_context(ctx).is_checking(host_key.probe_id());
    match hydrate_host(ctx, host_key.probe_id(), checking).await {
        Ok(view) => {
            bus.publish_snapshot(UPDATES_EVENT, snapshot_key(host_key), json!(view));
        }
        Err(AppError::NotFound(_)) => {
            forget_and_notify_deleted(&bus, host_key);
        }
        Err(error) => {
            tracing::warn!(
                %host_key,
                %error,
                "não foi possível montar o estado de atualizações de imagem para o SSE"
            );
        }
    }
}

/// Esquece o snapshot de `host_key` e avisa a tela da remoção.
pub fn publish_deleted(ctx: &AppContext, host_key: &HostKey) {
    let Ok(bus) = EventBus::from_context(ctx) else {
        return;
    };
    forget_and_notify_deleted(&bus, host_key);
}

fn forget_and_notify_deleted(bus: &EventBus, host_key: &HostKey) {
    bus.forget_snapshots(&snapshot_key(host_key));
    bus.publish_ephemeral(
        UPDATES_EVENT,
        json!({ "hostKey": host_key.to_string(), "deleted": true }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chave_do_snapshot_segue_o_contrato() {
        let host = HostKey::agent(12);
        assert_eq!(snapshot_key(&host), "docker-updates:agent-12");
    }

    #[tokio::test]
    async fn remocao_esquece_snapshot_e_avisa_deleted() {
        let bus = EventBus::create();
        let mut rx = bus.subscribe();
        let host = HostKey::agent(12);
        bus.publish_snapshot(
            UPDATES_EVENT,
            snapshot_key(&host),
            json!({ "hostKey": "agent-12", "online": true }),
        );
        assert_eq!(bus.current_snapshots().len(), 1);
        let first = rx.recv().await.expect("snapshot");
        assert_eq!(first.event_type, UPDATES_EVENT);

        forget_and_notify_deleted(&bus, &host);

        assert!(bus.current_snapshots().is_empty());
        let deleted = rx.recv().await.expect("deleted");
        assert_eq!(deleted.event_type, UPDATES_EVENT);
        assert_eq!(
            deleted.payload,
            json!({ "hostKey": "agent-12", "deleted": true })
        );
    }
}
