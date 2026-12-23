//! O vigia dos aparelhos que deveriam estar sempre conectados.
//!
//! A cada rodada da frota ([`rounds`]: a do mapa aberto ou a da rotina em
//! segundo plano — a mesma leitura da tela, que também sai pelo SSE) procura
//! cada vigiado em todos os roteadores: trocar de AP (roaming) é estar
//! conectado. O que se viu vira fato para o motor de alertas; quanto tempo fora
//! é grave, quem decide é a regra.
//!
//! **Só a leitura completa prova ausência.** Roteador que não respondeu pode
//! estar com o aparelho: nesse ciclo ele fica sem fato, e a queda do roteador
//! já é alerta do monitor dele.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use loco_rs::app::AppContext;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use serde_json::{json, Map};

use super::{
    collector::{FleetReading, UnmeasuredStation},
    roaming, rounds, watchlist,
};
use crate::{
    dtos::{WifiDeviceSnapshot, WifiReadStatus, WifiStation},
    wifi_client::{WifiClientFacts, WifiClientPresence},
};
use netmonitor_core::{
    alerts::contracts::{AlertEvaluationContext, AlertEvaluationScope, AlertScopeKey, AlertTarget},
    models::{devices, wifi_watched_clients},
    shared::{errors::AppResult, transaction::begin_write},
};
use netmonitor_network::{central::Central, plugins::wifi_source::Requester};

/// O que a leitura disse de um vigiado.
#[derive(Debug, Clone, PartialEq)]
struct Observation {
    /// O roteador onde está (conectado) ou onde esteve por último (fora).
    device_id: Option<i64>,
    presence: WifiClientPresence,
}

/// Um ciclo só do vigia (sem vigiado, não lê nada); devolve quantos
/// vigiados tiveram fato. É uma rodada da frota ([`rounds::run`]): não se
/// sobrepõe a outra rodada — quem chega depois desiste.
///
/// # Errors
///
/// Erro do banco.
pub async fn run(ctx: &AppContext) -> AppResult<usize> {
    if wifi_watched_clients::Entity::find()
        .one(&ctx.db)
        .await?
        .is_none()
    {
        return Ok(0);
    }
    Ok(rounds::run(ctx, Requester::watch())
        .await?
        .map_or(0, |round| round.watched_observed))
}

/// Procura cada vigiado na leitura da frota e entrega o que se viu ao motor
/// de alertas; devolve quantos tiveram fato.
///
/// # Errors
///
/// Erro do banco.
pub async fn observe_fleet(ctx: &AppContext, reading: &FleetReading) -> AppResult<usize> {
    let watched = wifi_watched_clients::Entity::find().all(&ctx.db).await?;
    if watched.is_empty() {
        return Ok(0);
    }
    let now = Utc::now();
    // Usa o mesmo desempate de `roaming::detect::locate` (atividade recente
    // antes de sinal) indexado uma única vez por MAC em O(A*S) + O(1).
    let stations_by_mac = index_stations(&reading.snapshots);
    let unmeasured = index_unmeasured(reading);
    let observations: Vec<(&wifi_watched_clients::Model, Observation)> = watched
        .iter()
        .filter_map(|client| {
            observe_indexed(client, &stations_by_mac, &unmeasured, reading.complete, now)
                .map(|observation| (client, observation))
        })
        .collect();
    if observations.is_empty() {
        return Ok(0);
    }

    let device_ids: Vec<i64> = observations
        .iter()
        .filter_map(|(_, obs)| obs.device_id)
        .collect();
    let device_sites: HashMap<i64, Option<i64>> = if device_ids.is_empty() {
        HashMap::new()
    } else {
        devices::Entity::find()
            .filter(devices::Column::Id.is_in(device_ids))
            .all(&ctx.db)
            .await?
            .into_iter()
            .map(|device| (device.id, device.site_id))
            .collect()
    };

    let txn = begin_write(&ctx.db).await?;
    for (client, observation) in &observations {
        let connected_on = matches!(observation.presence, WifiClientPresence::Connected { .. })
            .then_some(observation.device_id)
            .flatten();
        watchlist::record(&txn, client, connected_on, now).await?;
    }
    txn.commit().await?;

    let central = Central::from_context(ctx)?;
    for (client, observation) in &observations {
        let site_id = observation
            .device_id
            .and_then(|id| device_sites.get(&id))
            .copied()
            .flatten();
        evaluate(ctx, &central, client, observation, site_id).await?;
    }
    watchlist::publish(ctx).await;
    Ok(observations.len())
}

/// Mapa MAC -> `(snapshot, station)` pelo mesmo critério de localização do
/// roaming (`inactive_ms` recente vence sobra antiga; empate vai pelo sinal).
fn index_stations(
    snapshots: &[WifiDeviceSnapshot],
) -> HashMap<&str, (&WifiDeviceSnapshot, &WifiStation)> {
    let located = roaming::detect::locate(snapshots);
    let mut out = HashMap::with_capacity(located.len());
    for snapshot in snapshots
        .iter()
        .filter(|snapshot| snapshot.status == WifiReadStatus::Ok)
    {
        for station in &snapshot.stations {
            if let Some(winner) = located.get(&station.mac) {
                if winner.device_id == snapshot.device_id && winner.signal_dbm == station.signal_dbm
                {
                    out.entry(station.mac.as_str())
                        .or_insert((snapshot, station));
                }
            }
        }
    }
    out
}

fn index_unmeasured(reading: &FleetReading) -> HashMap<&str, &UnmeasuredStation> {
    reading
        .unmeasured
        .iter()
        .map(|station| (station.mac.as_str(), station))
        .collect()
}

fn observe_indexed(
    client: &wifi_watched_clients::Model,
    stations_by_mac: &HashMap<&str, (&WifiDeviceSnapshot, &WifiStation)>,
    unmeasured: &HashMap<&str, &UnmeasuredStation>,
    complete: bool,
    now: DateTime<Utc>,
) -> Option<Observation> {
    if let Some((snapshot, station)) = stations_by_mac.get(client.mac.as_str()) {
        return Some(Observation {
            device_id: Some(snapshot.device_id),
            presence: WifiClientPresence::Connected {
                device_name: snapshot.device_name.clone(),
                signal_dbm: Some(station.signal_dbm),
                health: Some(station.health),
                health_reason: station.health_reason.clone(),
            },
        });
    }
    if let Some(station) = unmeasured.get(client.mac.as_str()) {
        return Some(Observation {
            device_id: Some(station.device_id),
            presence: WifiClientPresence::Connected {
                device_name: station.device_name.clone(),
                signal_dbm: None,
                health: None,
                health_reason: None,
            },
        });
    }
    if !complete {
        return None;
    }
    let since = client.last_seen_at.unwrap_or(client.created_at);
    Some(Observation {
        device_id: client.last_device_id,
        presence: WifiClientPresence::Offline {
            seconds: (now - since.with_timezone(&Utc)).num_seconds().max(0),
        },
    })
}

/// Onde o aparelho está; `None` quando a leitura não basta para dizer.
#[cfg(test)]
fn observe(
    client: &wifi_watched_clients::Model,
    reading: &FleetReading,
    now: DateTime<Utc>,
) -> Option<Observation> {
    let indexed = index_stations(&reading.snapshots);
    observe_indexed(
        client,
        &indexed,
        &index_unmeasured(reading),
        reading.complete,
        now,
    )
}

/// A estação com o MAC nas leituras bem-sucedidas. Visto por dois APs no
/// meio de um roaming, usa o mesmo critério de localização do roaming
/// (atividade mais recente e depois sinal melhor).
pub(super) fn find_station<'a>(
    snapshots: &'a [WifiDeviceSnapshot],
    mac: &str,
) -> Option<(&'a WifiDeviceSnapshot, &'a WifiStation)> {
    index_stations(snapshots).remove(mac)
}

async fn evaluate(
    ctx: &AppContext,
    central: &Central,
    client: &wifi_watched_clients::Model,
    observation: &Observation,
    site_id: Option<i64>,
) -> AppResult<()> {
    let facts = WifiClientFacts {
        name: &client.name,
        presence: &observation.presence,
    };
    let mut data = Map::new();
    data.insert("wifiWatchedId".into(), json!(client.id));
    data.insert("mac".into(), json!(client.mac));
    let target = AlertTarget {
        scope: AlertEvaluationScope {
            site_id,
            device_id: observation.device_id,
            monitor_id: None,
        },
        scope_key: AlertScopeKey::wifi_client(client.id),
        label: client.name.clone(),
        data,
    };

    central
        .evaluate_alert(ctx, &AlertEvaluationContext::of(&facts, target))
        .await
}

#[cfg(test)]
mod tests {
    use chrono::Duration;

    use super::*;
    use crate::dtos::{WifiGrade, WifiHealth};

    const MAC: &str = "3c:84:6a:00:00:01";

    fn estacao(signal_dbm: i32) -> WifiStation {
        WifiStation {
            mac: MAC.into(),
            randomized_mac: false,
            vendor: None,
            ip: None,
            hostname: None,
            ssid: None,
            bssid: None,
            radio: None,
            band: None,
            channel: None,
            channel_width_mhz: None,
            frequency_mhz: None,
            tx_power_dbm: None,
            signal_dbm,
            signal_avg_dbm: None,
            noise_dbm: None,
            snr_db: None,
            rx_rate_bps: None,
            tx_rate_bps: None,
            mcs: None,
            tx_phy: None,
            tx_retries_pct: None,
            inactive_ms: None,
            connected_s: None,
            signal_grade: WifiGrade::Good,
            snr_grade: None,
            retries_grade: None,
            health: WifiHealth::Healthy,
            health_reason: None,
            link_score: 1.0,
            distance: None,
        }
    }

    fn ap(
        device_id: i64,
        status: WifiReadStatus,
        stations: Vec<WifiStation>,
    ) -> WifiDeviceSnapshot {
        WifiDeviceSnapshot {
            device_id,
            device_name: format!("AP {device_id}"),
            status,
            read_at: None,
            error: None,
            stations,
            can_ping: false,
            networks: Vec::new(),
            can_steer: false,
            can_disconnect: false,
        }
    }

    fn vigiado(
        last_seen_minutes_ago: Option<i64>,
        now: DateTime<Utc>,
    ) -> wifi_watched_clients::Model {
        wifi_watched_clients::Model {
            id: 1,
            mac: MAC.into(),
            name: "Câmera".into(),
            last_state: None,
            last_seen_at: last_seen_minutes_ago
                .map(|minutes| (now - Duration::minutes(minutes)).into()),
            last_device_id: Some(7),
            created_by: None,
            created_at: (now - Duration::hours(2)).into(),
            updated_at: now.into(),
        }
    }

    #[test]
    fn no_roaming_vale_o_ap_de_sinal_melhor() {
        let now = Utc::now();
        let leitura = FleetReading {
            snapshots: vec![
                ap(1, WifiReadStatus::Ok, vec![estacao(-80)]),
                ap(2, WifiReadStatus::Ok, vec![estacao(-55)]),
            ],
            complete: true,
            unmeasured: Vec::new(),
        };
        let visto = observe(&vigiado(Some(5), now), &leitura, now).expect("conectado");
        assert_eq!(visto.device_id, Some(2));
        assert!(matches!(
            visto.presence,
            WifiClientPresence::Connected {
                signal_dbm: Some(-55),
                ..
            }
        ));
    }

    #[test]
    fn leitura_incompleta_nao_prova_ausencia() {
        let now = Utc::now();
        let leitura = FleetReading {
            snapshots: vec![ap(1, WifiReadStatus::Failed, Vec::new())],
            complete: false,
            unmeasured: Vec::new(),
        };
        assert_eq!(observe(&vigiado(Some(5), now), &leitura, now), None);
    }

    #[test]
    fn ausente_conta_desde_a_ultima_vez_visto_ou_desde_o_cadastro() {
        let now = Utc::now();
        let leitura = FleetReading {
            snapshots: vec![ap(1, WifiReadStatus::Ok, Vec::new())],
            complete: true,
            unmeasured: Vec::new(),
        };
        let fora = observe(&vigiado(Some(12), now), &leitura, now).expect("fora");
        assert_eq!(fora.device_id, Some(7), "o último AP onde esteve");
        assert_eq!(fora.presence, WifiClientPresence::Offline { seconds: 720 });

        let nunca_visto = observe(&vigiado(None, now), &leitura, now).expect("fora");
        assert_eq!(
            nunca_visto.presence,
            WifiClientPresence::Offline { seconds: 7_200 }
        );
    }

    #[test]
    fn estacoes_de_leitura_em_andamento_nao_contam() {
        let snapshots = vec![ap(1, WifiReadStatus::Reading, vec![estacao(-50)])];
        assert!(find_station(&snapshots, MAC).is_none());
    }
}
