//! A leitura das estações: um equipamento ou todos, em segundo plano.
//!
//! O pedido responde na hora com quem vai ser lido; cada equipamento sai
//! pelo SSE (`wifi:snapshot`) primeiro como "lendo" — com as estações da
//! leitura anterior — e de novo quando a leitura termina. O snapshot fica no
//! barramento: quem abre a tela depois recebe o último estado ao conectar,
//! sem consulta HTTP (AGENTS §9).
//!
//! Um equipamento é lido por um pedido de cada vez: dois cliques (ou duas
//! abas, ou o vigia dos clientes vigiados) não abrem duas sessões SSH no
//! mesmo AP.

use std::{
    collections::{HashMap, HashSet},
    sync::{Mutex, OnceLock, PoisonError},
};

use chrono::Utc;
use futures::StreamExt;
use loco_rs::app::AppContext;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use serde_json::json;

use super::{
    calibration::{self, Calibrations},
    contract, roaming, settings, station,
};
use crate::dtos::{
    WifiDeviceSnapshot, WifiEnvironment, WifiNetwork, WifiReadStatus, WifiRefreshStarted,
    WifiStation,
};
use netmonitor_core::{
    events::EventBus,
    models::devices,
    shared::errors::{AppError, AppResult},
};
use netmonitor_network::plugins::wifi_source::{self as source, Requester, WifiSource};
use netmonitor_network::{
    plugins::{actions, fleet},
    vendors,
};

pub const SNAPSHOT_EVENT: &str = "wifi:snapshot";

/// A frota lida de ponta a ponta (o vigia espera o resultado).
pub struct FleetReading {
    pub snapshots: Vec<WifiDeviceSnapshot>,
    /// Todos os equipamentos com plugin Wi-Fi foram lidos com sucesso. Só
    /// assim a ausência de um aparelho prova que ele saiu do Wi-Fi.
    pub complete: bool,
}

/// Um equipamento a ler.
struct Target {
    device: devices::Model,
    source: WifiSource,
}

/// Começa a leitura de um equipamento (`Some`) ou de todos (`None`).
///
/// # Errors
///
/// Equipamento inexistente ou sem plugin Wi-Fi ativo; erro do banco.
pub async fn refresh(
    ctx: &AppContext,
    device_id: Option<i64>,
    user_id: Option<i64>,
) -> AppResult<WifiRefreshStarted> {
    let targets = match device_id {
        Some(id) => vec![target(ctx, id).await?],
        None => every_target(ctx).await?,
    };
    let device_ids: Vec<i64> = targets.iter().map(|target| target.device.id).collect();
    if device_id.is_none() {
        forget_others(ctx, &device_ids);
    }

    let full_fleet = device_id.is_none();
    let claimed = claim(ctx, targets);
    if !claimed.is_empty() {
        let ctx = ctx.clone();
        tokio::spawn(
            async move { read_all(&ctx, claimed, Requester::user(user_id), full_fleet).await },
        );
    }
    Ok(WifiRefreshStarted { device_ids })
}

/// Lê todos os equipamentos com plugin Wi-Fi e espera o fim. Cada um também
/// sai pelo SSE, como na leitura pela tela.
///
/// # Errors
///
/// Erro do banco ao listar os equipamentos.
pub async fn read_fleet(ctx: &AppContext, requester: Requester) -> AppResult<FleetReading> {
    let targets = every_target(ctx).await?;
    let device_ids: Vec<i64> = targets.iter().map(|target| target.device.id).collect();
    forget_others(ctx, &device_ids);

    let snapshots = read_all(ctx, claim(ctx, targets), requester, true).await;
    let complete = !device_ids.is_empty()
        && snapshots.len() == device_ids.len()
        && snapshots
            .iter()
            .all(|snapshot| snapshot.status == WifiReadStatus::Ok);
    Ok(FleetReading {
        snapshots,
        complete,
    })
}

/// Reserva a vez de cada equipamento (quem já está sendo lido fica de fora) e
/// avisa a tela de que a leitura começou.
fn claim(ctx: &AppContext, targets: Vec<Target>) -> Vec<(Target, ReadingGuard)> {
    let claimed: Vec<(Target, ReadingGuard)> = targets
        .into_iter()
        .filter_map(|target| ReadingGuard::claim(target.device.id).map(|guard| (target, guard)))
        .collect();
    if claimed.is_empty() {
        return claimed;
    }
    let previous_by_device: HashMap<i64, WifiDeviceSnapshot> = EventBus::from_context(ctx)
        .ok()
        .map(|bus| {
            stored(&bus)
                .map(|snapshot| (snapshot.device_id, snapshot))
                .collect()
        })
        .unwrap_or_default();
    for (target, _) in &claimed {
        publish(
            ctx,
            &reading_from(previous_by_device.get(&target.device.id), target),
        );
    }
    claimed
}

async fn target(ctx: &AppContext, device_id: i64) -> AppResult<Target> {
    let device = actions::device(ctx, device_id).await?;
    let source = source::for_device(&ctx.db, device_id)
        .await?
        .ok_or_else(|| {
            AppError::business_rule(format!(
                "{} não tem um plugin de Wi-Fi ativo. Instale um na aba Plugins do equipamento.",
                device.name
            ))
        })?;
    Ok(Target { device, source })
}

async fn every_target(ctx: &AppContext) -> AppResult<Vec<Target>> {
    let mut sources = source::all(&ctx.db).await?;
    if sources.is_empty() {
        return Ok(Vec::new());
    }
    let devices = devices::Entity::find()
        .filter(devices::Column::Id.is_in(sources.keys().copied().collect::<Vec<_>>()))
        .all(&ctx.db)
        .await?;
    Ok(devices
        .into_iter()
        .filter_map(|device| {
            sources
                .remove(&device.id)
                .map(|source| Target { device, source })
        })
        .collect())
}

async fn read_all(
    ctx: &AppContext,
    targets: Vec<(Target, ReadingGuard)>,
    requester: Requester,
    full_fleet: bool,
) -> Vec<WifiDeviceSnapshot> {
    // O fabricante de cada MAC sai da memória do processo.
    vendors::service::ensure_loaded(&ctx.db).await;
    let settings = settings::load(&ctx.db).await.unwrap_or_default();
    let settings_ref = &settings;
    let calibrations = calibration::load(&ctx.db).await.unwrap_or_default();
    let calibrations_ref = &calibrations;
    let snapshots = futures::stream::iter(targets)
        .map(|(target, guard)| async move {
            let environment = settings_ref.environment_for(target.device.id);
            let snapshot = read(ctx, &target, requester, environment, calibrations_ref).await;
            publish(ctx, &snapshot);
            drop(guard);
            snapshot
        })
        .buffer_unordered(fleet::CONCURRENCY)
        .collect::<Vec<_>>()
        .await;
    // Quem trocou de AP desde a rodada anterior: histórico, mapa e ping-pong.
    // Numa leitura de um único AP, combina com os snapshots atuais dos demais
    // APs para que uma sobra de associação antiga não dispare falso roaming.
    let roaming_view = if full_fleet {
        snapshots.clone()
    } else {
        let mut by_device: HashMap<i64, WifiDeviceSnapshot> = current_snapshots(ctx)
            .into_iter()
            .map(|snapshot| (snapshot.device_id, snapshot))
            .collect();
        for snapshot in &snapshots {
            by_device.insert(snapshot.device_id, snapshot.clone());
        }
        by_device.into_values().collect()
    };
    if let Err(error) = roaming::track_with_settings(ctx, &roaming_view, settings_ref).await {
        tracing::warn!(%error, "falha ao registrar o roaming Wi-Fi");
    }
    snapshots
}

async fn read(
    ctx: &AppContext,
    target: &Target,
    requester: Requester,
    environment: WifiEnvironment,
    calibrations: &Calibrations,
) -> WifiDeviceSnapshot {
    let (status, error, (stations, networks)) = match stations(
        ctx,
        target,
        requester,
        environment,
        calibrations,
    )
    .await
    {
        Ok(read) => (WifiReadStatus::Ok, None, read),
        Err(error) => {
            tracing::warn!(%error, device_id = target.device.id, "falha ao ler os clientes Wi-Fi");
            (
                WifiReadStatus::Failed,
                Some(error.to_string()),
                (Vec::new(), Vec::new()),
            )
        }
    };
    snapshot(
        target,
        status,
        Some(Utc::now().to_rfc3339()),
        error,
        stations,
        networks,
    )
}

async fn stations(
    ctx: &AppContext,
    target: &Target,
    requester: Requester,
    environment: WifiEnvironment,
    calibrations: &Calibrations,
) -> AppResult<(Vec<WifiStation>, Vec<WifiNetwork>)> {
    let Target { device, source } = target;
    let output = source
        .run(
            ctx,
            device.id,
            &source.roles.clients,
            json!({}),
            requester,
            "Leitura dos clientes Wi-Fi".into(),
        )
        .await?;
    let report = contract::parse_clients(output).map_err(|error| {
        AppError::service_unavailable(format!("O plugin `{}`: {error}.", source.slug))
    })?;
    let mut stations: Vec<_> = report
        .stations
        .into_iter()
        .filter_map(|reading| station::build(reading, environment, calibrations))
        .collect();
    station::sort_worst_first(&mut stations);
    let networks = station::networks(report.networks, &stations);
    Ok((stations, networks))
}

/// O estado "lendo", com o que a leitura anterior trouxe.
fn reading_from(previous: Option<&WifiDeviceSnapshot>, target: &Target) -> WifiDeviceSnapshot {
    let (read_at, stations, networks) = previous
        .map(|snapshot| {
            (
                snapshot.read_at.clone(),
                snapshot.stations.clone(),
                snapshot.networks.clone(),
            )
        })
        .unwrap_or_default();
    snapshot(
        target,
        WifiReadStatus::Reading,
        read_at,
        None,
        stations,
        networks,
    )
}

fn snapshot(
    target: &Target,
    status: WifiReadStatus,
    read_at: Option<String>,
    error: Option<String>,
    stations: Vec<WifiStation>,
    networks: Vec<WifiNetwork>,
) -> WifiDeviceSnapshot {
    WifiDeviceSnapshot {
        device_id: target.device.id,
        device_name: target.device.name.clone(),
        status,
        read_at,
        error,
        stations,
        can_ping: target.source.roles.ping.is_some(),
        networks,
        can_steer: target.source.roles.steer.is_some(),
        can_disconnect: target.source.roles.disconnect.is_some(),
    }
}

fn snapshot_key(device_id: i64) -> String {
    format!("wifi:{device_id}")
}

/// Os snapshots Wi-Fi guardados no barramento.
fn stored(bus: &EventBus) -> impl Iterator<Item = WifiDeviceSnapshot> {
    bus.current_snapshots()
        .into_iter()
        .filter(|event| event.event_type == SNAPSHOT_EVENT)
        .filter_map(|event| serde_json::from_value(event.payload).ok())
}

/// O último estado de cada equipamento, como a tela o vê.
pub(super) fn current_snapshots(ctx: &AppContext) -> Vec<WifiDeviceSnapshot> {
    EventBus::from_context(ctx)
        .map(|bus| stored(&bus).collect())
        .unwrap_or_default()
}

/// O último estado de um equipamento.
pub(crate) fn current_snapshot(ctx: &AppContext, device_id: i64) -> Option<WifiDeviceSnapshot> {
    current_snapshots(ctx)
        .into_iter()
        .find(|snapshot| snapshot.device_id == device_id)
}

/// A estação `mac` como o equipamento a viu na última leitura — a base das
/// ações sobre um aparelho (calibrar, trocar de AP, desconectar).
///
/// # Errors
///
/// `422` quando o aparelho não está mais no equipamento.
pub(crate) fn current_station(
    ctx: &AppContext,
    device_id: i64,
    mac: &str,
) -> AppResult<WifiStation> {
    current_snapshot(ctx, device_id)
        .and_then(|snapshot| {
            snapshot
                .stations
                .into_iter()
                .find(|station| station.mac == mac)
        })
        .ok_or_else(|| {
            AppError::business_rule(
                "O aparelho não está mais conectado a este AP. Atualize os APs e tente de novo.",
            )
        })
}

/// Equipamento que perdeu o plugin Wi-Fi não volta a quem conectar depois.
fn forget_others(ctx: &AppContext, keep: &[i64]) {
    let Ok(bus) = EventBus::from_context(ctx) else {
        return;
    };
    let gone: Vec<i64> = stored(&bus)
        .map(|snapshot| snapshot.device_id)
        .filter(|device_id| !keep.contains(device_id))
        .collect();
    for device_id in gone {
        bus.forget_snapshots(&snapshot_key(device_id));
    }
}

fn publish(ctx: &AppContext, snapshot: &WifiDeviceSnapshot) {
    let Ok(bus) = EventBus::from_context(ctx) else {
        return;
    };
    match serde_json::to_value(snapshot) {
        Ok(payload) => {
            bus.publish_snapshot(SNAPSHOT_EVENT, snapshot_key(snapshot.device_id), payload);
        }
        Err(error) => tracing::warn!(%error, "snapshot Wi-Fi não serializou"),
    }
}

fn in_flight() -> &'static Mutex<HashSet<i64>> {
    static IN_FLIGHT: OnceLock<Mutex<HashSet<i64>>> = OnceLock::new();
    IN_FLIGHT.get_or_init(Mutex::default)
}

/// A vez de ler um equipamento; ao sair de escopo (fim ou pânico), libera.
struct ReadingGuard(i64);

impl ReadingGuard {
    /// `None` quando outro pedido já está lendo o equipamento.
    fn claim(device_id: i64) -> Option<Self> {
        // O guarda só nasce depois de soltar o mutex: criado e descartado com
        // ele travado, o `Drop` travaria de novo (e liberaria a vez de outro).
        let claimed = in_flight()
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(device_id);
        claimed.then(|| Self(device_id))
    }
}

impl Drop for ReadingGuard {
    fn drop(&mut self) {
        in_flight()
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn um_equipamento_e_lido_por_um_pedido_de_cada_vez() {
        let primeiro = ReadingGuard::claim(-41).expect("livre");
        assert!(ReadingGuard::claim(-41).is_none(), "já está sendo lido");
        drop(primeiro);
        assert!(ReadingGuard::claim(-41).is_some(), "liberado ao terminar");
    }
}
