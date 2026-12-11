//! Da medida crua do plugin à estação que a tela mostra: MAC normalizado,
//! fabricante, SNR, retransmissão, a classificação de [`super::quality`] e a
//! distância aproximada de [`super::distance`].

use super::{
    calibration::Calibrations,
    contract::{NetworkReading, StationReading},
    distance::{self, Downlink, Phy, RadioSignal},
    quality::{self, Reading},
};
use crate::dtos::{WifiBand, WifiEnvironment, WifiHealth, WifiNetwork, WifiStation};
use netmonitor_core::network_tools::neighbor_cache::normalize_mac;
use netmonitor_network::vendors;

/// A estação pronta, ou `None` quando falta o que a identifica (MAC válido)
/// ou o que a classifica (sinal). O ambiente é o do AP onde ela está; a
/// calibração do aparelho, se houver, corrige a distância.
#[must_use]
pub fn build(
    reading: StationReading,
    environment: WifiEnvironment,
    calibrations: &Calibrations,
) -> Option<WifiStation> {
    let mac = normalize_mac(&reading.mac)?;
    let signal_dbm = reading.signal_dbm?;
    let vendor = vendors::lookup(&mac);
    let snr_db = reading.noise_dbm.map(|noise| signal_dbm - noise);
    let tx_retries_pct = retries_pct(reading.tx_packets, reading.tx_retries);
    let measures = Reading {
        signal_dbm,
        snr_db,
        retries_pct: tx_retries_pct,
        inactive_ms: reading.inactive_ms,
    };
    let (health, health_reason) = quality::assess(measures);
    let band = reading.band.as_deref().and_then(band);
    let channel = reading.channel.filter(|channel| *channel > 0);
    let frequency_mhz = reading.frequency_mhz.filter(|mhz| *mhz > 0);
    let mut station = WifiStation {
        mac,
        randomized_mac: vendor.locally_administered,
        vendor: vendor.vendor,
        ip: non_empty(reading.ip),
        hostname: non_empty(reading.hostname),
        ssid: non_empty(reading.ssid),
        bssid: non_empty(reading.bssid).and_then(|bssid| normalize_mac(&bssid)),
        radio: non_empty(reading.radio),
        band,
        channel,
        channel_width_mhz: reading.channel_width_mhz.filter(|width| *width > 0),
        frequency_mhz,
        tx_power_dbm: reading.tx_power_dbm,
        signal_dbm,
        signal_avg_dbm: reading.signal_avg_dbm,
        noise_dbm: reading.noise_dbm,
        snr_db,
        rx_rate_bps: reading.rx_rate_bps,
        tx_rate_bps: reading.tx_rate_bps,
        mcs: reading.mcs,
        tx_phy: reading
            .tx_phy
            .as_deref()
            .and_then(Phy::parse)
            .map(|phy| phy.as_str().to_owned()),
        tx_retries_pct,
        inactive_ms: reading.inactive_ms,
        connected_s: reading.connected_s,
        signal_grade: quality::signal(signal_dbm),
        snr_grade: snr_db.map(quality::snr),
        retries_grade: tx_retries_pct.map(quality::retries),
        health,
        health_reason,
        link_score: quality::link_score(measures),
        distance: None,
    };
    let offset = calibrations.offset(&station.mac, station.band);
    station.distance = distance::estimate(&radio_signal(&station, offset), environment);
    Some(station)
}

/// O que a estimativa de distância usa da estação: o sinal (a média, que
/// oscila menos), o rádio, a taxa do AP para ela e o desvio calibrado.
#[must_use]
pub fn radio_signal(station: &WifiStation, calibration_offset_db: Option<f64>) -> RadioSignal {
    RadioSignal {
        signal_dbm: station.signal_avg_dbm.unwrap_or(station.signal_dbm),
        band: station.band,
        channel: station.channel,
        frequency_mhz: station.frequency_mhz,
        tx_power_dbm: station.tx_power_dbm,
        downlink: station.mcs.map(|mcs| Downlink {
            mcs,
            phy: station.tx_phy.as_deref().and_then(Phy::parse),
            width_mhz: station.channel_width_mhz,
        }),
        calibration_offset_db,
    }
}

/// As redes que o equipamento transmite: as do plugin, ou — plugin antigo,
/// que não as lista — as deduzidas das estações. Uma por BSSID (ou por SSID e
/// banda, sem BSSID), em ordem de SSID e banda.
#[must_use]
pub fn networks(readings: Vec<NetworkReading>, stations: &[WifiStation]) -> Vec<WifiNetwork> {
    let candidates: Vec<WifiNetwork> = if readings.is_empty() {
        stations
            .iter()
            .filter_map(|station| {
                Some(WifiNetwork {
                    ssid: station.ssid.clone()?,
                    bssid: station.bssid.clone(),
                    band: station.band,
                    channel: station.channel,
                })
            })
            .collect()
    } else {
        readings
            .into_iter()
            .filter_map(|reading| {
                Some(WifiNetwork {
                    ssid: non_empty(Some(reading.ssid))?,
                    bssid: non_empty(reading.bssid).and_then(|bssid| normalize_mac(&bssid)),
                    band: reading.band.as_deref().and_then(band),
                    channel: reading.channel.filter(|channel| *channel > 0),
                })
            })
            .collect()
    };
    let mut unique: Vec<WifiNetwork> = Vec::new();
    for network in candidates {
        let same = |kept: &WifiNetwork| match (&kept.bssid, &network.bssid) {
            (Some(a), Some(b)) => a == b,
            _ => kept.ssid == network.ssid && kept.band == network.band,
        };
        if !unique.iter().any(same) {
            unique.push(network);
        }
    }
    unique.sort_by(|a, b| a.ssid.cmp(&b.ssid).then_with(|| a.channel.cmp(&b.channel)));
    unique
}

/// Como chamar a estação num texto (alerta, histórico): o nome do DHCP, o
/// fabricante ou o MAC — o mesmo critério do `stationName` da tela.
#[must_use]
pub fn label(station: &WifiStation) -> String {
    if let Some(hostname) = &station.hostname {
        return hostname.clone();
    }
    match &station.vendor {
        Some(vendor) => format!("Aparelho {vendor} ({})", station.mac),
        None => format!("Aparelho {}", station.mac),
    }
}

/// Da pior para a melhor: saúde mais grave primeiro, depois o sinal mais fraco.
pub fn sort_worst_first(stations: &mut [WifiStation]) {
    stations.sort_by(|a, b| {
        severity(a.health)
            .cmp(&severity(b.health))
            .then_with(|| a.signal_dbm.cmp(&b.signal_dbm))
            .then_with(|| a.mac.cmp(&b.mac))
    });
}

const fn severity(health: WifiHealth) -> u8 {
    match health {
        WifiHealth::Critical => 0,
        WifiHealth::HighRetries => 1,
        WifiHealth::Fair => 2,
        WifiHealth::Healthy => 3,
        WifiHealth::PowerSave => 4,
    }
}

/// Retransmissões sobre tudo o que foi transmitido (entregues + repetidas),
/// em %. Sem envio, não há taxa.
#[allow(clippy::cast_precision_loss)]
fn retries_pct(packets: Option<u64>, retries: Option<u64>) -> Option<f64> {
    let (packets, retries) = (packets?, retries?);
    let total = packets.checked_add(retries).filter(|total| *total > 0)?;
    let pct = retries as f64 / total as f64 * 100.0;
    Some((pct * 10.0).round() / 10.0)
}

pub(crate) fn band(value: &str) -> Option<WifiBand> {
    match value {
        "2g" => Some(WifiBand::Band2g),
        "5g" => Some(WifiBand::Band5g),
        "6g" => Some(WifiBand::Band6g),
        _ => None,
    }
}

fn non_empty(value: Option<String>) -> Option<String> {
    value
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty() && text != "*")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dtos::WifiGrade;

    fn leitura() -> StationReading {
        StationReading {
            mac: "AA-BB-CC-DD-EE-01".into(),
            ip: Some("192.168.1.150".into()),
            hostname: Some("*".into()),
            band: Some("5g".into()),
            channel: Some(36),
            signal_dbm: Some(-58),
            noise_dbm: Some(-92),
            tx_packets: Some(900),
            tx_retries: Some(100),
            inactive_ms: Some(40),
            ..StationReading::default()
        }
    }

    #[test]
    fn calcula_snr_retransmissao_e_classifica() {
        let estacao = build(leitura(), WifiEnvironment::Office, &Calibrations::default()).unwrap();
        assert_eq!(estacao.mac, "aa:bb:cc:dd:ee:01");
        assert_eq!(estacao.hostname, None, "`*` do lease é sem nome");
        assert_eq!(estacao.band, Some(WifiBand::Band5g));
        assert_eq!(estacao.snr_db, Some(34));
        assert_eq!(estacao.tx_retries_pct, Some(10.0));
        assert_eq!(estacao.signal_grade, WifiGrade::Excellent);
        assert_eq!(estacao.retries_grade, Some(WifiGrade::Good));
        assert_eq!(estacao.health, WifiHealth::Healthy);
    }

    #[test]
    fn traz_nota_do_enlace_e_distancia_no_ambiente_do_ap() {
        let escritorio =
            build(leitura(), WifiEnvironment::Office, &Calibrations::default()).unwrap();
        assert_eq!(escritorio.link_score, 1.0);
        let distancia = escritorio.distance.expect("5 GHz canal 36");
        assert!(!distancia.calibrated, "o plugin não informou a potência");
        let calibrada = build(
            StationReading {
                frequency_mhz: Some(5180),
                tx_power_dbm: Some(23),
                ..leitura()
            },
            WifiEnvironment::Walls,
            &Calibrations::default(),
        )
        .unwrap();
        let paredes = calibrada.distance.unwrap();
        assert!(paredes.calibrated);
        assert_eq!(paredes.environment, WifiEnvironment::Walls);
        assert!(
            paredes.meters < distancia.meters,
            "paredes encurtam o alcance"
        );
        assert_eq!(calibrada.tx_power_dbm, Some(23));
    }

    #[test]
    fn sem_mac_valido_ou_sinal_nao_vira_estacao() {
        assert!(build(
            StationReading {
                mac: "lixo".into(),
                ..leitura()
            },
            WifiEnvironment::Office,
            &Calibrations::default()
        )
        .is_none());
        assert!(build(
            StationReading {
                signal_dbm: None,
                ..leitura()
            },
            WifiEnvironment::Office,
            &Calibrations::default()
        )
        .is_none());
    }

    #[test]
    fn sem_contadores_nao_inventa_taxa() {
        assert_eq!(retries_pct(None, Some(3)), None);
        assert_eq!(retries_pct(Some(0), Some(0)), None);
        let sem_ruido = build(
            StationReading {
                noise_dbm: None,
                tx_packets: None,
                ..leitura()
            },
            WifiEnvironment::Office,
            &Calibrations::default(),
        )
        .unwrap();
        assert_eq!(sem_ruido.snr_db, None);
        assert_eq!(sem_ruido.snr_grade, None);
        assert_eq!(sem_ruido.tx_retries_pct, None);
    }

    #[test]
    fn redes_vem_do_plugin_ou_das_estacoes() {
        let estacao = build(leitura(), WifiEnvironment::Office, &Calibrations::default()).unwrap();
        let com_ssid = WifiStation {
            ssid: Some("Casa".into()),
            bssid: Some("70:fe:ed:55:00:01".into()),
            ..estacao
        };
        let deduzidas = networks(Vec::new(), &[com_ssid.clone(), com_ssid]);
        assert_eq!(deduzidas.len(), 1, "uma por BSSID");
        assert_eq!(deduzidas[0].band, Some(WifiBand::Band5g));

        let do_plugin = networks(
            vec![
                NetworkReading {
                    ssid: "Casa-5G".into(),
                    bssid: Some("70:FE:ED:55:00:02".into()),
                    band: Some("5g".into()),
                    channel: Some(36),
                },
                NetworkReading {
                    ssid: " ".into(),
                    ..NetworkReading::default()
                },
                NetworkReading {
                    ssid: "Casa".into(),
                    bssid: None,
                    band: Some("2g".into()),
                    channel: Some(6),
                },
            ],
            &[],
        );
        let nomes: Vec<_> = do_plugin.iter().map(|n| n.ssid.as_str()).collect();
        assert_eq!(nomes, ["Casa", "Casa-5G"], "sem SSID fica de fora");
        assert_eq!(do_plugin[1].bssid.as_deref(), Some("70:fe:ed:55:00:02"));
    }

    #[test]
    fn ordena_da_pior_para_a_melhor() {
        let mut estacoes: Vec<_> = [-50, -88, -74]
            .into_iter()
            .enumerate()
            .map(|(i, signal)| {
                build(
                    StationReading {
                        mac: format!("aa:bb:cc:dd:ee:0{i}"),
                        signal_dbm: Some(signal),
                        ..leitura()
                    },
                    WifiEnvironment::Office,
                    &Calibrations::default(),
                )
                .unwrap()
            })
            .collect();
        sort_worst_first(&mut estacoes);
        let sinais: Vec<_> = estacoes.iter().map(|s| s.signal_dbm).collect();
        assert_eq!(sinais, [-88, -74, -50]);
    }
}
