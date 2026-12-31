//! O que a central faz com o que um agente manda por conta própria.
//!
//! Snapshots Docker viram eventos SSE com a chave do host (e ficam guardados
//! para quem assinar depois). Rollups vão para o histórico. Resultados que
//! ficaram presos no buffer do agente entram pelo mesmo `receiver` do protocolo
//! HTTP — com a mesma checagem de que o monitor é deste probe. A confirmação e
//! a nova tentativa ficam em [`super::delivery`].

use chrono::{DateTime, Duration, Utc};
use loco_rs::app::AppContext;

use netmonitor_core::agents::{
    command::AgentCommandDispatchers, HostKey, DOCKER_INVENTORY_EVENT as INVENTORY_EVENT,
    DOCKER_LIVE_EVENT as LIVE_EVENT,
};

use crate::services::{
    events::EventBus,
    probes::receiver::{self, ProbeResultPayload},
    shared::errors::AppResult,
    telemetry::{rollup::bucket_of, store},
};

use super::protocol::AgentEvent;

/// Relógio do agente adiantado além disto é descartado a favor do relógio da
/// central: um minuto "no futuro" ficaria no topo do gráfico para sempre.
const MAX_CLOCK_SKEW_MINUTES: i64 = 5;

/// Balde confiável: o do agente, salvo quando está no futuro.
#[must_use]
pub fn sanitize_bucket(bucket: DateTime<Utc>, now: DateTime<Utc>) -> DateTime<Utc> {
    if bucket > now + Duration::minutes(MAX_CLOCK_SKEW_MINUTES) {
        bucket_of(now)
    } else {
        bucket
    }
}

/// Publica um snapshot ao vivo do agente. Só memória (SSE): não grava nada e
/// não tem confirmação.
pub fn publish_live(ctx: &AppContext, probe_id: i64, event: AgentEvent) {
    let host_key = HostKey::agent(probe_id).to_string();
    match event {
        AgentEvent::DockerLive { mut snapshot } => {
            snapshot.host_key.clone_from(&host_key);
            publish(ctx, LIVE_EVENT, &host_key, serde_json::to_value(snapshot));
        }
        AgentEvent::DockerInventory { mut snapshot } => {
            snapshot.host_key.clone_from(&host_key);
            publish(
                ctx,
                INVENTORY_EVENT,
                &host_key,
                serde_json::to_value(snapshot),
            );
        }
        AgentEvent::FirewallTrafficLive { .. } => {
            let ctx = ctx.clone();
            tokio::spawn(async move {
                if let Err(error) = AgentCommandDispatchers::from_context(&ctx)
                    .receive(&ctx, probe_id, &event)
                    .await
                {
                    tracing::warn!(%error, probe_id, "falha ao entregar amostra ao vivo de firewall");
                }
            });
        }
        AgentEvent::MetricsRollup { .. }
        | AgentEvent::MonitorResult { .. }
        | AgentEvent::DiscoveryResult { .. }
        | AgentEvent::FirewallTrafficRollup { .. } => {
            tracing::warn!(
                probe_id,
                "evento do agente fora da entrega confirmada; ignorado"
            );
        }
    }
}

/// Grava um evento entregue pelo agente. Idempotente pela chave natural de cada
/// tipo — `(host, minuto)`, `(monitor, início, fim)`, a execução da varredura —,
/// que é o que segura a repetição depois de a central reiniciar.
///
/// `received_at` é o instante da chegada e precisa ser o mesmo em toda
/// tentativa: o acerto de relógio, e com ele a chave, depende dele.
///
/// # Errors
///
/// Recusa definitiva (alvo apagado ou de outro agente) ou erro do banco; ver
/// [`super::delivery`].
pub async fn store(
    ctx: &AppContext,
    probe_id: i64,
    event: &AgentEvent,
    received_at: DateTime<Utc>,
) -> AppResult<()> {
    match event {
        AgentEvent::MetricsRollup { rollup } => {
            let mut rollup = rollup.as_ref().clone();
            rollup.bucket_at = sanitize_bucket(rollup.bucket_at, received_at);
            store::save(&ctx.db, &HostKey::agent(probe_id).to_string(), &rollup).await
        }
        AgentEvent::MonitorResult {
            monitor_id,
            task_id,
            result,
        } => {
            let payload = ProbeResultPayload {
                monitor_id: *monitor_id,
                task_id: task_id.clone(),
                result: result.as_ref().clone(),
            };
            receiver::receive_result(ctx, probe_id, &payload, received_at).await
        }
        AgentEvent::DiscoveryResult { .. } | AgentEvent::FirewallTrafficRollup { .. } => {
            // A varredura (Rede) e os rollups de firewall (Firewall) vão ao
            // despachante da área que os trata.
            AgentCommandDispatchers::from_context(ctx)
                .receive(ctx, probe_id, event)
                .await?;
            Ok(())
        }
        AgentEvent::DockerLive { .. }
        | AgentEvent::DockerInventory { .. }
        | AgentEvent::FirewallTrafficLive { .. } => {
            publish_live(ctx, probe_id, event.clone());
            Ok(())
        }
    }
}

fn publish(
    ctx: &AppContext,
    event_type: &str,
    host_key: &str,
    payload: Result<serde_json::Value, serde_json::Error>,
) {
    let (Ok(bus), Ok(payload)) = (EventBus::from_context(ctx), payload) else {
        return;
    };
    bus.publish_snapshot(event_type, host_key, payload);
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    #[test]
    fn relogio_adiantado_cai_no_minuto_da_central() {
        let now = Utc
            .with_ymd_and_hms(2026, 9, 22, 12, 0, 30)
            .single()
            .expect("agora");
        let past = now - Duration::hours(3);
        assert_eq!(
            sanitize_bucket(past, now),
            past,
            "buffer atrasado é legítimo"
        );
        assert_eq!(
            sanitize_bucket(now + Duration::minutes(2), now),
            now + Duration::minutes(2)
        );
        assert_eq!(
            sanitize_bucket(now + Duration::hours(1), now),
            bucket_of(now)
        );
    }
}
