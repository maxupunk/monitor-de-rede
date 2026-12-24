//! O que a VPN contribui ao ciclo do scheduler (ADR 017, registro de
//! rotinas): a telemetria dos túneis. Alimenta os alertas dos peers, então
//! não pausa com a área desligada — sem servidor ativo ela não faz nada.

use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use loco_rs::app::AppContext;
use netmonitor_core::{
    areas::Area,
    routines::{cadence::is_due, Cycle, Routine},
    shared::errors::AppResult,
};

use crate::{config_writer::FileConfigSink, peer_access, server_service, traffic_recorder};

/// Cadência da leitura de status dos túneis VPN.
pub const VPN_STATUS_INTERVAL_SECONDS: i64 = 10;

/// Cadência da gravação de histórico de tráfego VPN.
pub const VPN_TRAFFIC_INTERVAL_SECONDS: i64 = 30;

/// Cadência da conferência do `<iface>.conf` contra o banco.
pub const VPN_CONFIG_INTERVAL_SECONDS: i64 = 10;

/// Confere o arquivo do WireGuard e o acesso dos peers com o banco: é o que
/// faz a validade vencer sozinha. O arquivo vem primeiro, porque é ele que
/// corta o acesso. Uma falha (volume cheio, chave de cifra trocada) não pode
/// parar a telemetria.
async fn reconcile(ctx: &AppContext, now: DateTime<Utc>) {
    reconcile_configuration(ctx, now).await;
    match peer_access::settle_all(ctx, now).await {
        Ok(0) => {}
        Ok(peers) => {
            tracing::info!(peers, "acesso de peers da VPN atualizado");
            traffic_recorder::notify_peers_changed(ctx);
        }
        Err(error) => tracing::warn!(%error, "falha ao conferir o acesso dos peers da VPN"),
    }
}

async fn reconcile_configuration(ctx: &AppContext, now: DateTime<Utc>) {
    match server_service::reconcile_configuration(&ctx.db, &FileConfigSink::default(), now).await {
        Ok(true) => {
            tracing::info!("configuração do WireGuard realinhada com o banco");
            traffic_recorder::notify_peers_changed(ctx);
        }
        Ok(false) => {}
        Err(error) => {
            tracing::warn!(%error, "falha ao conferir a configuração do WireGuard");
        }
    }
}

/// Sincroniza o status (10s) e o histórico (30s) do tráfego dos túneis.
pub struct TunnelTelemetry;

#[async_trait]
impl Routine for TunnelTelemetry {
    fn name(&self) -> &'static str {
        "telemetria_dos_tuneis"
    }

    fn area(&self) -> Area {
        Area::Vpn
    }

    /// Antes das medições do ciclo: um monitor ligado enquanto o peer está
    /// cortado mediria um túnel que não existe e abriria um alerta falso.
    async fn prepare(&self, ctx: &AppContext, cycle: Cycle) {
        if let Err(error) = peer_access::hold_monitors(ctx, cycle.now).await {
            tracing::warn!(%error, "falha ao pausar monitores de peers cortados da VPN");
        }
    }

    async fn run(&self, ctx: &AppContext, cycle: Cycle) -> AppResult<()> {
        let now = cycle.now;
        if is_due("vpn_config", VPN_CONFIG_INTERVAL_SECONDS, now) {
            reconcile(ctx, now).await;
        }
        if is_due("vpn_traffic", VPN_TRAFFIC_INTERVAL_SECONDS, now) {
            traffic_recorder::record_all(ctx).await?;
            is_due("vpn_status", VPN_STATUS_INTERVAL_SECONDS, now);
            return Ok(());
        }
        if is_due("vpn_status", VPN_STATUS_INTERVAL_SECONDS, now) {
            traffic_recorder::sync_all(ctx).await?;
        }
        Ok(())
    }
}

/// As rotinas do ciclo desta área.
#[must_use]
pub fn routines() -> Vec<Arc<dyn Routine>> {
    vec![Arc::new(TunnelTelemetry)]
}
