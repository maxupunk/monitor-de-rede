//! Tempo real dos runners do GitHub (ADR 029): os snapshots
//! `deploys:runner-pool` e `deploys:runner-host`.
//!
//! * Cada pool ativo fica guardado no barramento como snapshot com chave
//!   `runner-pool:{id}` e payload [`RunnerPoolView`]: quem abre a tela recebe o
//!   estado atual logo ao conectar, sem polling (AGENTS §9).
//! * Os limites e a ocupação de cada servidor ficam em `runner-host:{agent_id}`
//!   no tópico `deploys:runner-host` ([`RunnerHostView`]).
//! * Quando um pool é removido, o snapshot é esquecido e vai um evento efêmero
//!   `{ "id": id, "deleted": true }` no mesmo tópico.
//! * A configuração JIT nunca passa por aqui.

use loco_rs::app::AppContext;
use serde_json::json;

use netmonitor_core::events::EventBus;

use super::{hosts, pools};

/// Tópico SSE dos pools de runners do GitHub (coberto por `deploys:` no
/// `ServersPolicy`).
pub const POOL_EVENT: &str = "deploys:runner-pool";

/// Tópico SSE dos limites e ocupação de runners por servidor.
pub const HOST_EVENT: &str = "deploys:runner-host";

/// Chave do snapshot no barramento para um pool.
#[must_use]
pub fn snapshot_key(pool_id: i64) -> String {
    format!("runner-pool:{pool_id}")
}

/// Chave do snapshot no barramento para os limites de um servidor.
#[must_use]
pub fn host_snapshot_key(agent_id: i64) -> String {
    format!("runner-host:{agent_id}")
}

/// Publica o estado atual dos limites/ocupação de um servidor como snapshot no SSE.
pub async fn publish_host(ctx: &AppContext, agent_id: i64) {
    let Ok(bus) = EventBus::from_context(ctx) else {
        return;
    };
    match hosts::view(ctx, agent_id).await {
        Ok(Some(view)) => {
            bus.publish_snapshot(HOST_EVENT, host_snapshot_key(agent_id), json!(view));
        }
        Ok(None) => {
            bus.forget_snapshots(&host_snapshot_key(agent_id));
        }
        Err(error) => {
            tracing::warn!(
                agent_id,
                %error,
                "não foi possível montar os limites de runners do servidor para o SSE"
            );
        }
    }
}

/// Publica o estado atual de um pool como snapshot no SSE (e atualiza o
/// snapshot de ocupação do servidor dono do pool).
///
/// Se o pool já foi apagado, esquece o snapshot e envia o aviso de remoção.
/// Falhas de leitura viram apenas log: o SSE não derruba a reconciliação.
pub async fn publish_pool(ctx: &AppContext, pool_id: i64) {
    let Ok(bus) = EventBus::from_context(ctx) else {
        return;
    };
    match pools::view(ctx, pool_id).await {
        Ok(Some(view)) => {
            let agent_id = view.agent_id;
            bus.publish_snapshot(POOL_EVENT, snapshot_key(pool_id), json!(view));
            publish_host(ctx, agent_id).await;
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

/// Publica o pool no SSE (mais ocupação do host) e acorda o supervisor para
/// aplicar a mudança sem esperar o próximo ciclo.
pub async fn notify_pool_change(ctx: &AppContext, pool_id: i64) {
    publish_pool(ctx, pool_id).await;
    super::supervisor::RunnerSupervisor::from_context(ctx).nudge(pool_id);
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
        assert_eq!(host_snapshot_key(7), "runner-host:7");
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
