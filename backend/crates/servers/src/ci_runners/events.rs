//! Tempo real dos runners do GitHub (ADR 029): o snapshot `deploys:runner-pool`.
//!
//! * Cada pool ativo fica guardado no barramento como snapshot com chave
//!   `runner-pool:{id}` e payload [`RunnerPoolView`]: quem abre a tela recebe o
//!   estado atual logo ao conectar, sem polling (AGENTS §9).
//! * Quando um pool é removido, o snapshot é esquecido e vai um evento efêmero
//!   `{ "id": id, "deleted": true }` no mesmo tópico.
//! * A configuração JIT nunca passa por aqui.

use loco_rs::app::AppContext;
use serde_json::json;

use netmonitor_core::events::EventBus;

use super::pools;

/// Tópico SSE dos pools de runners do GitHub (coberto por `deploys:` no
/// `ServersPolicy`).
pub const POOL_EVENT: &str = "deploys:runner-pool";

/// Chave do snapshot no barramento para um pool.
#[must_use]
pub fn snapshot_key(pool_id: i64) -> String {
    format!("runner-pool:{pool_id}")
}

/// Publica o estado atual de um pool como snapshot no SSE.
///
/// Se o pool já foi apagado, esquece o snapshot e envia o aviso de remoção.
/// Falhas de leitura viram apenas log: o SSE não derruba a reconciliação.
pub async fn publish_pool(ctx: &AppContext, pool_id: i64) {
    let Ok(bus) = EventBus::from_context(ctx) else {
        return;
    };
    match pools::view(ctx, pool_id).await {
        Ok(Some(view)) => {
            bus.publish_snapshot(POOL_EVENT, snapshot_key(pool_id), json!(view));
        }
        Ok(None) => {
            forget_and_notify_deleted(&bus, pool_id);
        }
        Err(error) => {
            tracing::warn!(
                pool_id,
                %error,
                "não foi possível montar o pool de runners para o SSE"
            );
        }
    }
}

/// Esquece o snapshot do pool e publica `{ "id": pool_id, "deleted": true }`.
pub fn publish_deleted(ctx: &AppContext, pool_id: i64) {
    let Ok(bus) = EventBus::from_context(ctx) else {
        return;
    };
    forget_and_notify_deleted(&bus, pool_id);
}

fn forget_and_notify_deleted(bus: &EventBus, pool_id: i64) {
    bus.forget_snapshots(&snapshot_key(pool_id));
    bus.publish_ephemeral(POOL_EVENT, json!({ "id": pool_id, "deleted": true }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chave_do_snapshot_segue_o_contrato() {
        assert_eq!(snapshot_key(42), "runner-pool:42");
    }

    #[tokio::test]
    async fn remocao_esquece_snapshot_e_avisa_deleted() {
        let bus = EventBus::create();
        let mut rx = bus.subscribe();
        bus.publish_snapshot(
            POOL_EVENT,
            snapshot_key(7),
            json!({ "id": 7, "status": "healthy" }),
        );
        assert_eq!(bus.current_snapshots().len(), 1);
        let first = rx.recv().await.expect("snapshot");
        assert_eq!(first.event_type, POOL_EVENT);

        forget_and_notify_deleted(&bus, 7);

        assert!(bus.current_snapshots().is_empty());
        let deleted = rx.recv().await.expect("evento deleted");
        assert_eq!(deleted.event_type, POOL_EVENT);
        assert_eq!(deleted.payload, json!({ "id": 7, "deleted": true }));
    }
}
