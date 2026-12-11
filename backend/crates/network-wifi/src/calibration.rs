//! A calibração da distância por aparelho: o operador diz "este aparelho
//! está a X m deste AP agora", e o desvio dele em relação ao modelo (antena,
//! potência, capa, corpo) passa a corrigir as leituras seguintes
//! ([`super::distance`]).
//!
//! Um desvio por MAC e banda (a antena de 2,4 GHz não é a de 5 GHz). Guardado
//! como um JSON só em `system_settings` (`wifi.calibrations`), como as
//! Configurações de Wi-Fi: são poucos aparelhos e nada consulta por coluna.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use loco_rs::app::AppContext;
use netmonitor_core::{
    models::system_settings,
    network_tools::neighbor_cache::normalize_mac,
    shared::{
        errors::{AppError, AppResult},
        transaction::begin_write,
    },
};
use sea_orm::{ConnectionTrait, DatabaseConnection};

use super::{collector, distance, settings, station};
use crate::dtos::{WifiBand, WifiCalibration, WifiCalibrationInput, WifiEnvironment, WifiStation};

const STORAGE_KEY: &str = "wifi.calibrations";

/// A distância informada precisa ser plausível para um cômodo ou um galpão.
pub const METERS: (f64, f64) = (0.5, 100.0);

/// As calibrações por `(mac, banda)`, prontas para a leitura.
#[derive(Debug, Clone, Default)]
pub struct Calibrations(HashMap<(String, WifiBand), WifiCalibration>);

impl Calibrations {
    /// O desvio do aparelho naquela banda.
    #[must_use]
    pub fn offset(&self, mac: &str, band: Option<WifiBand>) -> Option<f64> {
        let band = band?;
        self.0
            .get(&(mac.to_owned(), band))
            .map(|calibration| calibration.offset_db)
    }

    fn from_list(list: Vec<WifiCalibration>) -> Self {
        Self(
            list.into_iter()
                .map(|item| ((item.mac.clone(), item.band), item))
                .collect(),
        )
    }

    fn into_list(self) -> Vec<WifiCalibration> {
        let mut list: Vec<_> = self.0.into_values().collect();
        list.sort_by(|a, b| {
            a.mac
                .cmp(&b.mac)
                .then_with(|| band_order(a.band).cmp(&band_order(b.band)))
        });
        list
    }
}

const fn band_order(band: WifiBand) -> u8 {
    match band {
        WifiBand::Band2g => 0,
        WifiBand::Band5g => 1,
        WifiBand::Band6g => 2,
    }
}

/// As calibrações gravadas; gravação corrompida vale "nenhuma".
///
/// # Errors
///
/// Erro do banco.
pub async fn load<C: ConnectionTrait>(db: &C) -> AppResult<Calibrations> {
    let list = system_settings::Model::get(db, STORAGE_KEY)
        .await?
        .and_then(|row| row.value)
        .and_then(|value| serde_json::from_str::<Vec<WifiCalibration>>(&value).ok())
        .unwrap_or_default();
    Ok(Calibrations::from_list(list))
}

/// A lista, para a tela.
///
/// # Errors
///
/// Erro do banco.
pub async fn list<C: ConnectionTrait>(db: &C) -> AppResult<Vec<WifiCalibration>> {
    Ok(load(db).await?.into_list())
}

async fn store(db: &DatabaseConnection, calibrations: Calibrations) -> AppResult<()> {
    let value = serde_json::to_string(&calibrations.into_list())
        .map_err(|error| AppError::Internal(anyhow::Error::new(error)))?;
    let txn = begin_write(db).await?;
    system_settings::Model::set(&txn, STORAGE_KEY, Some(value)).await?;
    txn.commit().await?;
    Ok(())
}

/// A calibração de uma estação, sabendo que ela está a `meters` do AP.
/// Decisão pura: a estação já lida, o ambiente do AP e o instante.
///
/// # Errors
///
/// `422` com distância fora do limite, sem banda para fazer a conta, ou com
/// desvio que não é de antena (medida incoerente).
pub fn compute(
    station: &WifiStation,
    device_id: i64,
    environment: WifiEnvironment,
    meters: f64,
    now: DateTime<Utc>,
) -> AppResult<WifiCalibration> {
    let (min, max) = METERS;
    if !meters.is_finite() || !(min..=max).contains(&meters) {
        return Err(AppError::validation(format!(
            "Informe a distância entre {min} e {max:.0} metros."
        )));
    }
    let band = station.band.ok_or_else(|| {
        AppError::business_rule("O AP não informou a banda deste aparelho: não dá para calibrar.")
    })?;
    let signal = station::radio_signal(station, None);
    let offset_db =
        distance::calibration_offset(&signal, environment, meters).ok_or_else(|| {
            AppError::business_rule(
                "O AP não informou a frequência deste aparelho: não dá para calibrar.",
            )
        })?;
    if offset_db.abs() > distance::MAX_CALIBRATION_OFFSET_DB {
        return Err(AppError::business_rule(format!(
            "Com {} dBm, {meters} m fica {offset_db:+.0} dB fora do esperado — não parece \
             antena nem potência. Confira a distância, o ambiente do AP nas Configurações de \
             Wi-Fi ou se o aparelho está mesmo neste AP.",
            station.signal_avg_dbm.unwrap_or(station.signal_dbm)
        )));
    }
    Ok(WifiCalibration {
        mac: station.mac.clone(),
        band,
        offset_db,
        device_id,
        meters,
        signal_dbm: station.signal_avg_dbm.unwrap_or(station.signal_dbm),
        calibrated_at: now.to_rfc3339(),
    })
}

/// Calibra pelo estado atual do aparelho no AP e relê o AP, para a tela ver
/// a distância nova pelo SSE.
///
/// # Errors
///
/// MAC inválido; aparelho que não está no AP; o que [`compute`] recusar;
/// erro do banco.
pub async fn calibrate(
    ctx: &AppContext,
    input: &WifiCalibrationInput,
    user_id: Option<i64>,
) -> AppResult<WifiCalibration> {
    let mac = normalize_mac(&input.mac).ok_or_else(|| AppError::validation("MAC inválido."))?;
    let station = collector::current_station(ctx, input.device_id, &mac)?;
    let environment = settings::load(&ctx.db)
        .await?
        .environment_for(input.device_id);
    let calibration = compute(
        &station,
        input.device_id,
        environment,
        input.meters,
        Utc::now(),
    )?;
    let mut calibrations = load(&ctx.db).await?;
    calibrations.0.insert(
        (calibration.mac.clone(), calibration.band),
        calibration.clone(),
    );
    store(&ctx.db, calibrations).await?;
    refresh_quietly(ctx, input.device_id, user_id).await;
    Ok(calibration)
}

/// Esquece a calibração de um aparelho (todas as bandas).
///
/// # Errors
///
/// MAC inválido; erro do banco.
pub async fn remove(ctx: &AppContext, mac: &str, user_id: Option<i64>) -> AppResult<()> {
    let mac = normalize_mac(mac).ok_or_else(|| AppError::validation("MAC inválido."))?;
    let mut calibrations = load(&ctx.db).await?;
    let devices: Vec<i64> = calibrations
        .0
        .values()
        .filter(|item| item.mac == mac)
        .map(|item| item.device_id)
        .collect();
    calibrations.0.retain(|(item_mac, _), _| *item_mac != mac);
    store(&ctx.db, calibrations).await?;
    for device_id in devices {
        refresh_quietly(ctx, device_id, user_id).await;
    }
    Ok(())
}

/// A releitura é conveniência: sem ela, a próxima rodada mostra o mesmo.
async fn refresh_quietly(ctx: &AppContext, device_id: i64, user_id: Option<i64>) {
    if let Err(error) = collector::refresh(ctx, Some(device_id), user_id).await {
        tracing::debug!(%error, device_id, "releitura depois da calibração não começou");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{contract::StationReading, dtos::WifiConfidence};

    fn estacao(signal: i32) -> WifiStation {
        station::build(
            StationReading {
                mac: "aa:bb:cc:dd:ee:01".into(),
                band: Some("5g".into()),
                channel: Some(36),
                frequency_mhz: Some(5180),
                tx_power_dbm: Some(23),
                signal_dbm: Some(signal),
                ..StationReading::default()
            },
            WifiEnvironment::Office,
            &Calibrations::default(),
        )
        .unwrap()
    }

    fn agora() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-12-10T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn calibra_e_a_leitura_seguinte_usa_o_desvio() {
        let calibracao = compute(&estacao(-75), 3, WifiEnvironment::Office, 3.0, agora()).unwrap();
        assert_eq!(calibracao.band, WifiBand::Band5g);
        assert_eq!(calibracao.device_id, 3);
        assert_eq!(calibracao.signal_dbm, -75);
        let calibracoes = Calibrations::from_list(vec![calibracao]);
        assert!(
            calibracoes
                .offset("aa:bb:cc:dd:ee:01", Some(WifiBand::Band2g))
                .is_none(),
            "outra banda, outra antena"
        );

        let releitura = station::build(
            StationReading {
                mac: "aa:bb:cc:dd:ee:01".into(),
                band: Some("5g".into()),
                channel: Some(36),
                frequency_mhz: Some(5180),
                tx_power_dbm: Some(23),
                signal_dbm: Some(-75),
                ..StationReading::default()
            },
            WifiEnvironment::Office,
            &calibracoes,
        )
        .unwrap();
        let distancia = releitura.distance.unwrap();
        assert!(distancia.operator_calibrated);
        assert_eq!(distancia.confidence, WifiConfidence::High);
        assert!((distancia.meters - 3.0).abs() < 0.2, "{distancia:?}");
    }

    #[test]
    fn recusa_distancia_fora_do_limite_e_medida_incoerente() {
        assert!(compute(&estacao(-60), 1, WifiEnvironment::Office, 0.0, agora()).is_err());
        assert!(compute(&estacao(-60), 1, WifiEnvironment::Office, 500.0, agora()).is_err());
        assert!(compute(&estacao(-60), 1, WifiEnvironment::Office, f64::NAN, agora()).is_err());
        // −30 dBm "a 90 m" não é antena: é engano de aparelho ou de AP.
        assert!(compute(&estacao(-30), 1, WifiEnvironment::Office, 90.0, agora()).is_err());
    }

    #[test]
    fn sem_banda_nao_calibra() {
        let mut sem_banda = estacao(-60);
        sem_banda.band = None;
        assert!(compute(&sem_banda, 1, WifiEnvironment::Office, 3.0, agora()).is_err());
    }

    #[test]
    fn gravacao_corrompida_ou_vazia_e_nenhuma() {
        let lista = Calibrations::from_list(Vec::new()).into_list();
        assert!(lista.is_empty());
        assert!(serde_json::from_str::<Vec<WifiCalibration>>("lixo").is_err());
    }
}
