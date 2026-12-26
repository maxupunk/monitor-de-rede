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

use std::collections::HashSet;

use loco_rs::app::AppContext;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder};
use serde_json::{json, Value};

use netmonitor_core::{events::EventBus, models::ci_runner_pools, shared::errors::AppResult};

use super::{hosts, pools};

/// Tópico SSE dos pools de runners do GitHub (coberto por `deploys:` no
/// `ServersPolicy`).
pub const POOL_EVENT: &str = "deploys:runner-pool";

/// Tópico SSE dos limites e ocupação de runners por servidor.
pub const HOST_EVENT: &str = "deploys:runner-host";

/// Aviso efêmero de demanda (`workflow_job`) para acordar o supervisor líder
/// mesmo quando o webhook chega em outro processo (ADR 024/034).
pub const DEMAND_EVENT: &str = "deploys:runner-demand";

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

/// Republica o servidor e os pools dele quando o agente conecta ou cai: a
/// ficha "online" muda mesmo sem o estado do pool mudar (pausado, em erro).
pub async fn publish_agent(ctx: &AppContext, agent_id: i64) {
    let pools = ci_runner_pools::Entity::find()
        .filter(ci_runner_pools::Column::ProbeId.eq(agent_id))
        .order_by_asc(ci_runner_pools::Column::Id)
        .all(&ctx.db)
        .await;
    match pools {
        Ok(pools) if !pools.is_empty() => {
            for pool in pools {
                publish_pool(ctx, pool.id).await;
            }
        }
        Ok(_) => publish_host(ctx, agent_id).await,
        Err(error) => {
            tracing::warn!(agent_id, %error, "não foi possível republicar os pools do servidor");
        }
    }
}

fn snapshot_ids(bus: &EventBus, topic: &str, field: &str) -> HashSet<i64> {
    bus.current_snapshots()
        .iter()
        .filter(|event| event.event_type == topic)
        .filter_map(|event| event.payload.get(field).and_then(Value::as_i64))
        .collect()
}

/// Descarta os snapshots de pools e servidores que já não existem no banco (o
/// agente foi excluído e levou os pools em cascata), avisando as abas.
///
/// # Errors
///
/// Banco.
pub async fn forget_missing(ctx: &AppContext) -> AppResult<()> {
    let Ok(bus) = EventBus::from_context(ctx) else {
        return Ok(());
    };
    // Os snapshots antes do banco: um pool criado no meio não parece excluído.
    let known_pools = snapshot_ids(&bus, POOL_EVENT, "id");
    let known_hosts = snapshot_ids(&bus, HOST_EVENT, "agentId");
    if !known_pools.is_empty() {
        let stored: HashSet<i64> = ci_runner_pools::Entity::find()
            .all(&ctx.db)
            .await?
            .into_iter()
            .map(|pool| pool.id)
            .collect();
        for id in known_pools.difference(&stored) {
            forget_and_notify_deleted(&bus, *id);
        }
    }
    if !known_hosts.is_empty() {
        let agents = pools::agents(ctx).await?;
        for id in known_hosts.iter().filter(|id| !agents.contains_key(id)) {
            bus.forget_snapshots(&host_snapshot_key(*id));
        }
    }
    Ok(())
}

/// Publica o pool no SSE (mais ocupação do host) e acorda o supervisor para
/// aplicar a mudança sem esperar o próximo ciclo.
pub async fn notify_pool_change(ctx: &AppContext, pool_id: i64) {
    publish_pool(ctx, pool_id).await;
    super::supervisor::RunnerSupervisor::from_context(ctx).nudge(pool_id);
}

/// Publica um aviso efêmero de demanda no barramento (atravessa processos via
/// `LISTEN`/`NOTIFY`) para acordar o supervisor líder imediatamente.
pub fn publish_demand_wake(ctx: &AppContext, pool_id: Option<i64>, probe_id: Option<i64>) {
    let Ok(bus) = EventBus::from_context(ctx) else {
        return;
    };
    bus.publish_ephemeral(
        DEMAND_EVENT,
        json!({ "poolId": pool_id, "probeId": probe_id }),
    );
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
