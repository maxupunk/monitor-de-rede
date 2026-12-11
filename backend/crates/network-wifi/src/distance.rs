//! Distância aproximada entre o AP e o aparelho, juntando tudo o que a
//! leitura traz (`docs/monitoramento_wifi_sinais.md` §4.3).
//!
//! **1. O sinal que o aparelho manda ao AP** (RSSI), no modelo de perda de
//! percurso log-distância:
//!
//! ```text
//! perda medida  = potência do rádio (dBm) − sinal (dBm) − desvio calibrado
//! PL(d)         = PL(1 m) + 10 · n · log10(d / 1 m)
//! PL(1 m)       = FSPL(1 m, f) + perda extra de referência do ambiente
//! FSPL(1 m, f)  = 20 · log10(f em MHz) − 27,55
//! d             = 10 ^ ((perda medida − PL(1 m)) / (10 · n))
//! ```
//!
//! A faixa sai do sombreamento (σ, em dB) do ambiente: a mesma conta com a
//! perda medida −σ e +σ.
//!
//! **2. A taxa que o AP usa para mandar ao aparelho** (o MCS do `tx bitrate`).
//! O controle de taxa só sobe o MCS se o aparelho decodifica — então o sinal
//! que chega nele é, no mínimo, a sensibilidade daquele MCS. Isso dá um
//! **teto** para a distância que não depende da antena nem da potência do
//! aparelho: é o que separa "longe" de "perto, mas com antena ruim".
//!
//! **3. A calibração do operador** ("este aparelho está a 3 m"): o desvio do
//! aparelho em relação ao modelo (antena, potência, capa, corpo) fica
//! guardado por MAC e banda e corrige as leituras seguintes, com faixa mais
//! estreita.
//!
//! A resposta é sempre uma faixa ("~3–6 m") com a confiança e o porquê.
//! Função pura: o ambiente vem das Configurações de Wi-Fi (`settings`) e o
//! desvio de [`super::calibration`].

use crate::dtos::{WifiBand, WifiConfidence, WifiDistance, WifiEnvironment};

/// Nem o desenho nem a faixa passam disto: além, o sinal não diz mais nada.
const MIN_METERS: f64 = 0.5;
const MAX_METERS: f64 = 300.0;

/// Com o aparelho calibrado, sobra só a variação do lugar: a faixa encolhe.
const CALIBRATED_SPREAD: f64 = 0.6;

/// Um desvio maior que isto não é antena nem potência: é medida errada.
pub const MAX_CALIBRATION_OFFSET_DB: f64 = 35.0;

/// Quanto um receptor comum é melhor que a sensibilidade mínima do padrão.
const RECEIVER_MARGIN_DB: f64 = 8.0;

/// Sensibilidade mínima do padrão 802.11 a 20 MHz, por modulação (índice 0
/// a 13: BPSK 1/2 … 4096-QAM 5/6).
const MIN_SENSITIVITY_20MHZ: [f64; 14] = [
    -82.0, -79.0, -77.0, -74.0, -70.0, -66.0, -65.0, -64.0, -59.0, -57.0, -54.0, -52.0, -49.0,
    -46.0,
];

/// Quanto o sinal cai com a distância num ambiente.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PathLoss {
    /// Expoente de perda `n` (2 = espaço livre).
    pub exponent: f64,
    /// Somado à perda do espaço livre a 1 m.
    pub reference_extra_db: f64,
    /// Sombreamento: o quanto o sinal varia no mesmo lugar (a largura da faixa).
    pub spread_db: f64,
}

/// Os parâmetros de cada ambiente (ITU-R P.1238 e medições típicas de
/// escritório; documentados no §4.3).
#[must_use]
pub const fn path_loss(environment: WifiEnvironment) -> PathLoss {
    match environment {
        WifiEnvironment::Open => PathLoss {
            exponent: 2.2,
            reference_extra_db: 4.0,
            spread_db: 4.0,
        },
        WifiEnvironment::Office => PathLoss {
            exponent: 3.0,
            reference_extra_db: 7.0,
            spread_db: 6.0,
        },
        WifiEnvironment::Walls => PathLoss {
            exponent: 3.8,
            reference_extra_db: 10.0,
            spread_db: 8.0,
        },
    }
}

/// Geração da modulação, que diz como ler o índice MCS.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phy {
    /// Wi-Fi 4: o índice inclui os fluxos (MCS 15 = 2 fluxos em MCS 7).
    Ht,
    Vht,
    He,
    Eht,
}

impl Phy {
    /// `ht`, `vht`, `he` ou `eht`, como o plugin entrega.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "ht" => Some(Self::Ht),
            "vht" => Some(Self::Vht),
            "he" => Some(Self::He),
            "eht" => Some(Self::Eht),
            _ => None,
        }
    }

    /// Como a estação guarda a geração.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ht => "ht",
            Self::Vht => "vht",
            Self::He => "he",
            Self::Eht => "eht",
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Ht => "Wi-Fi 4",
            Self::Vht => "Wi-Fi 5",
            Self::He => "Wi-Fi 6",
            Self::Eht => "Wi-Fi 7",
        }
    }
}

/// Como o AP está mandando para o aparelho.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Downlink {
    pub mcs: u8,
    pub phy: Option<Phy>,
    pub width_mhz: Option<u16>,
}

impl Downlink {
    /// A modulação (0 a 13) do índice, ou `None` quando o índice é ambíguo
    /// sem a geração (8 a 11 é 2 fluxos no Wi-Fi 4 e 256/1024-QAM depois).
    fn modulation(self) -> Option<u8> {
        match (self.phy, self.mcs) {
            (Some(Phy::Ht), mcs) => Some(mcs % 8),
            (Some(_), mcs) => Some(mcs).filter(|mcs| *mcs <= 13),
            (None, mcs @ 0..=7) => Some(mcs),
            (None, mcs @ 12..=31) => Some(mcs % 8),
            (None, _) => None,
        }
    }

    /// O sinal mínimo que o aparelho precisa receber para decodificar.
    fn required_signal_dbm(self) -> Option<f64> {
        let modulation = usize::from(self.modulation()?);
        let doublings = f64::from(self.width_mhz.unwrap_or(20).max(20) / 20).log2();
        Some(MIN_SENSITIVITY_20MHZ[modulation] - RECEIVER_MARGIN_DB + 3.0 * doublings)
    }
}

/// O que a leitura diz do rádio e da estação.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RadioSignal {
    /// O sinal recebido (de preferência a média).
    pub signal_dbm: i32,
    pub band: Option<WifiBand>,
    pub channel: Option<u16>,
    pub frequency_mhz: Option<u32>,
    pub tx_power_dbm: Option<i32>,
    /// A taxa do AP para o aparelho, quando o plugin informa o MCS.
    pub downlink: Option<Downlink>,
    /// O desvio calibrado deste aparelho nesta banda (dB).
    pub calibration_offset_db: Option<f64>,
}

/// Potência típica quando o rádio não informa: o teto comum de cada banda.
const fn default_tx_power(band: WifiBand) -> i32 {
    match band {
        WifiBand::Band2g => 20,
        WifiBand::Band5g | WifiBand::Band6g => 23,
    }
}

/// A frequência do canal, ou o meio da banda.
fn frequency(signal: &RadioSignal) -> Option<(f64, bool)> {
    if let Some(mhz) = signal.frequency_mhz.filter(|mhz| *mhz > 0) {
        return Some((f64::from(mhz), true));
    }
    let band = signal.band?;
    let by_channel = signal.channel.map(|channel| {
        let channel = f64::from(channel);
        match band {
            WifiBand::Band2g if channel >= 14.0 => 2484.0,
            WifiBand::Band2g => 2407.0 + 5.0 * channel,
            WifiBand::Band5g => 5000.0 + 5.0 * channel,
            WifiBand::Band6g => 5950.0 + 5.0 * channel,
        }
    });
    match by_channel {
        Some(mhz) => Some((mhz, true)),
        None => Some((
            match band {
                WifiBand::Band2g => 2437.0,
                WifiBand::Band5g => 5500.0,
                WifiBand::Band6g => 6175.0,
            },
            false,
        )),
    }
}

/// A perda de referência a 1 m, no ambiente.
fn reference_loss(frequency_mhz: f64, model: PathLoss) -> f64 {
    20.0 * frequency_mhz.log10() - 27.55 + model.reference_extra_db
}

/// A distância (em metros) que explica uma perda, no ambiente.
fn meters_for(loss_db: f64, frequency_mhz: f64, model: PathLoss) -> f64 {
    let reference = reference_loss(frequency_mhz, model);
    let meters = 10f64.powf((loss_db - reference) / (10.0 * model.exponent));
    meters.clamp(MIN_METERS, MAX_METERS)
}

/// A perda que o modelo prevê a uma distância.
fn loss_at(meters: f64, frequency_mhz: f64, model: PathLoss) -> f64 {
    reference_loss(frequency_mhz, model) + 10.0 * model.exponent * meters.max(MIN_METERS).log10()
}

/// O passo da faixa: 1 m de perto, 5 m a média distância, 10 m longe.
fn step(meters: f64) -> f64 {
    if meters < 10.0 {
        1.0
    } else if meters < 50.0 {
        5.0
    } else {
        10.0
    }
}

/// A faixa "~3–6 m": arredondada para fora, sem número com vírgula.
fn rounded(min: f64, max: f64) -> (f64, f64) {
    let low = ((min / step(min)).floor() * step(min)).max(1.0);
    let high = ((max / step(max)).ceil() * step(max)).max(low + 1.0);
    (low, high)
}

/// O rádio como a conta o usa: frequência, banda e potência (lida ou o
/// padrão da banda).
struct Radio {
    frequency_mhz: f64,
    tx_power_dbm: i32,
    /// Potência e frequência vieram do equipamento.
    measured: bool,
}

fn radio(signal: &RadioSignal) -> Option<Radio> {
    let (frequency_mhz, frequency_known) = frequency(signal)?;
    let band = signal.band.unwrap_or(if frequency_mhz < 3000.0 {
        WifiBand::Band2g
    } else {
        WifiBand::Band5g
    });
    Some(Radio {
        frequency_mhz,
        tx_power_dbm: signal
            .tx_power_dbm
            .unwrap_or_else(|| default_tx_power(band)),
        measured: signal.tx_power_dbm.is_some() && frequency_known,
    })
}

/// O teto que a taxa do AP impõe: o aparelho decodifica aquele MCS, então a
/// perda não passa de `potência − sinal mínimo` (+σ, para não apertar demais).
fn downlink_cap(signal: &RadioSignal, radio: &Radio, model: PathLoss) -> Option<f64> {
    let required = signal.downlink?.required_signal_dbm()?;
    let max_loss = f64::from(radio.tx_power_dbm) - required + model.spread_db;
    Some(meters_for(max_loss, radio.frequency_mhz, model))
}

const fn environment_label(environment: WifiEnvironment) -> &'static str {
    match environment {
        WifiEnvironment::Open => "ambiente aberto",
        WifiEnvironment::Office => "escritório ou casa",
        WifiEnvironment::Walls => "ambiente com muitas paredes",
    }
}

/// O desvio deste aparelho em relação ao modelo, sabendo que ele está a
/// `meters` do AP: positivo quando ele chega mais fraco que o esperado.
/// `None` sem banda nem frequência para fazer a conta.
#[must_use]
pub fn calibration_offset(
    signal: &RadioSignal,
    environment: WifiEnvironment,
    meters: f64,
) -> Option<f64> {
    let radio = radio(signal)?;
    let model = path_loss(environment);
    let measured = f64::from(radio.tx_power_dbm - signal.signal_dbm);
    let offset = measured - loss_at(meters, radio.frequency_mhz, model);
    Some((offset * 10.0).round() / 10.0)
}

/// A distância aproximada, ou `None` sem banda nem frequência.
#[must_use]
pub fn estimate(signal: &RadioSignal, environment: WifiEnvironment) -> Option<WifiDistance> {
    let radio = radio(signal)?;
    let model = path_loss(environment);
    let offset = signal.calibration_offset_db;
    let spread = model.spread_db
        * if offset.is_some() {
            CALIBRATED_SPREAD
        } else {
            1.0
        };
    let loss = f64::from(radio.tx_power_dbm - signal.signal_dbm) - offset.unwrap_or(0.0);

    let uplink = meters_for(loss, radio.frequency_mhz, model);
    let mut meters = uplink;
    let mut low = meters_for(loss - spread, radio.frequency_mhz, model);
    let mut high = meters_for(loss + spread, radio.frequency_mhz, model);

    let mut basis = vec![format!(
        "Sinal de {} dBm que o aparelho manda ao AP, em {}.",
        signal.signal_dbm,
        environment_label(environment)
    )];
    if radio.measured {
        basis.push(format!(
            "Potência ({} dBm) e frequência ({:.0} MHz) lidas do rádio do AP.",
            radio.tx_power_dbm, radio.frequency_mhz
        ));
    } else {
        basis.push(format!(
            "O AP não informou a potência ou a frequência: usado o padrão da banda ({} dBm).",
            radio.tx_power_dbm
        ));
    }
    if let Some(offset) = offset {
        let direction = if offset >= 0.0 {
            "mais fraco"
        } else {
            "mais forte"
        };
        basis.push(format!(
            "Calibrado pelo operador: este aparelho chega {:.0} dB {direction} que o modelo.",
            offset.abs()
        ));
    }

    let cap = downlink_cap(signal, &radio, model);
    if let (Some(cap), Some(downlink)) = (cap, signal.downlink) {
        let rate = downlink.phy.map_or_else(
            || format!("MCS {}", downlink.mcs),
            |phy| format!("MCS {} ({})", downlink.mcs, phy.label()),
        );
        let (_, cap_rounded) = rounded(cap, cap);
        if uplink > cap {
            meters = cap;
            high = high.min(cap);
            low = low.min(meters);
            basis.push(format!(
                "O AP manda para ele em {rate}, o que só funciona até ~{cap_rounded:.0} m: \
                 o sinal fraco vem do próprio aparelho (antena ou potência baixa), não da distância."
            ));
        } else if cap < high {
            high = cap;
            basis.push(format!(
                "A taxa do AP para ele ({rate}) limita a faixa a ~{cap_rounded:.0} m."
            ));
        } else {
            basis.push(format!("A taxa do AP para ele ({rate}) confirma a faixa."));
        }
    }

    let (min_m, max_m) = rounded(low.min(meters), high.max(meters));
    let confidence = if offset.is_some() {
        WifiConfidence::High
    } else if radio.measured {
        WifiConfidence::Medium
    } else {
        WifiConfidence::Low
    };
    Some(WifiDistance {
        meters: (meters * 10.0).round() / 10.0,
        min_m,
        max_m,
        calibrated: radio.measured,
        environment,
        confidence,
        operator_calibrated: offset.is_some(),
        downlink_cap_m: cap.map(|cap| (cap * 10.0).round() / 10.0),
        basis,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sinal(signal_dbm: i32) -> RadioSignal {
        RadioSignal {
            signal_dbm,
            band: Some(WifiBand::Band5g),
            channel: Some(36),
            frequency_mhz: Some(5180),
            tx_power_dbm: Some(23),
            downlink: None,
            calibration_offset_db: None,
        }
    }

    #[test]
    fn segue_o_modelo_log_distancia() {
        // Perda 81 dB; PL(1 m) = 20·log10(5180) − 27,55 + 7 = 53,7 dB;
        // d = 10^((81 − 53,7) / 30) ≈ 8,1 m.
        let perto = estimate(&sinal(-58), WifiEnvironment::Office).unwrap();
        assert!((perto.meters - 8.1).abs() < 0.2, "{perto:?}");
        assert!(perto.calibrated);
        assert_eq!(perto.environment, WifiEnvironment::Office);
        // ±6 dB de sombreamento: ~5,2 m a ~12,6 m, arredondado para fora.
        assert_eq!((perto.min_m, perto.max_m), (5.0, 15.0));
    }

    #[test]
    fn sinal_mais_fraco_fica_mais_longe_e_paredes_encurtam() {
        let forte = estimate(&sinal(-50), WifiEnvironment::Office).unwrap();
        let fraco = estimate(&sinal(-75), WifiEnvironment::Office).unwrap();
        assert!(fraco.meters > forte.meters * 3.0);
        let aberto = estimate(&sinal(-75), WifiEnvironment::Open).unwrap();
        let paredes = estimate(&sinal(-75), WifiEnvironment::Walls).unwrap();
        assert!(aberto.meters > fraco.meters && fraco.meters > paredes.meters);
        assert!(fraco.min_m < fraco.meters && fraco.meters < fraco.max_m);
    }

    #[test]
    fn potencia_menor_no_ap_aproxima_o_aparelho() {
        let cheia = estimate(&sinal(-65), WifiEnvironment::Office).unwrap();
        let reduzida = estimate(
            &RadioSignal {
                tx_power_dbm: Some(10),
                ..sinal(-65)
            },
            WifiEnvironment::Office,
        )
        .unwrap();
        assert!(reduzida.meters < cheia.meters);
    }

    #[test]
    fn sem_potencia_usa_o_padrao_da_banda_e_avisa() {
        let sem_potencia = estimate(
            &RadioSignal {
                tx_power_dbm: None,
                ..sinal(-58)
            },
            WifiEnvironment::Office,
        )
        .unwrap();
        assert!(!sem_potencia.calibrated, "menos confiável");
        assert_eq!(
            sem_potencia.meters,
            estimate(&sinal(-58), WifiEnvironment::Office)
                .unwrap()
                .meters,
            "o padrão de 5 GHz é 23 dBm"
        );

        // Plugin antigo: só banda e canal; a frequência sai do canal.
        let pelo_canal = RadioSignal {
            frequency_mhz: None,
            ..sinal(-58)
        };
        assert_eq!(frequency(&pelo_canal), Some((5180.0, true)));
        let canal_2g = RadioSignal {
            band: Some(WifiBand::Band2g),
            channel: Some(6),
            frequency_mhz: None,
            ..sinal(-58)
        };
        assert_eq!(frequency(&canal_2g), Some((2437.0, true)));
        let so_banda = RadioSignal {
            channel: None,
            frequency_mhz: None,
            tx_power_dbm: Some(23),
            ..sinal(-58)
        };
        let estimada = estimate(&so_banda, WifiEnvironment::Office).unwrap();
        assert!(
            !estimada.calibrated,
            "o meio da banda não é a frequência real"
        );
    }

    #[test]
    fn sem_banda_nem_frequencia_nao_estima() {
        let nada = RadioSignal {
            band: None,
            channel: None,
            frequency_mhz: None,
            ..sinal(-58)
        };
        assert_eq!(estimate(&nada, WifiEnvironment::Office), None);
    }

    #[test]
    fn extremos_ficam_dentro_dos_limites() {
        let colado = estimate(&sinal(-10), WifiEnvironment::Office).unwrap();
        assert_eq!(colado.meters, MIN_METERS);
        assert_eq!((colado.min_m, colado.max_m), (1.0, 2.0));
        let sumindo = estimate(&sinal(-100), WifiEnvironment::Open).unwrap();
        assert_eq!(sumindo.meters, MAX_METERS);
    }

    #[test]
    fn taxa_alta_do_ap_poe_teto_no_aparelho_de_antena_fraca() {
        // Pelo sinal (−84 dBm) ele estaria a dezenas de metros; mas o AP manda
        // em VHT MCS 9 a 80 MHz, que exige ~−59 dBm no aparelho.
        let fraco = RadioSignal {
            downlink: Some(Downlink {
                mcs: 9,
                phy: Some(Phy::Vht),
                width_mhz: Some(80),
            }),
            ..sinal(-84)
        };
        let so_sinal = estimate(&sinal(-84), WifiEnvironment::Office).unwrap();
        let com_taxa = estimate(&fraco, WifiEnvironment::Office).unwrap();
        let teto = com_taxa.downlink_cap_m.unwrap();
        assert!(so_sinal.meters > 30.0, "{so_sinal:?}");
        assert!(teto < 20.0, "{com_taxa:?}");
        assert_eq!(com_taxa.meters, teto);
        assert!(com_taxa.max_m <= 20.0 && com_taxa.min_m <= com_taxa.meters);
        assert!(com_taxa.basis.iter().any(|b| b.contains("antena")));
    }

    #[test]
    fn taxa_baixa_nao_aperta_quem_ja_esta_perto() {
        let perto = RadioSignal {
            downlink: Some(Downlink {
                mcs: 0,
                phy: None,
                width_mhz: Some(20),
            }),
            ..sinal(-50)
        };
        let estimada = estimate(&perto, WifiEnvironment::Office).unwrap();
        assert_eq!(
            estimada.meters,
            estimate(&sinal(-50), WifiEnvironment::Office)
                .unwrap()
                .meters
        );
        assert!(estimada.basis.iter().any(|b| b.contains("confirma")));
    }

    #[test]
    fn mcs_ambiguo_sem_geracao_nao_vira_evidencia() {
        let ambiguo = Downlink {
            mcs: 9,
            phy: None,
            width_mhz: None,
        };
        assert_eq!(ambiguo.modulation(), None);
        let ht = Downlink {
            mcs: 15,
            phy: Some(Phy::Ht),
            width_mhz: None,
        };
        assert_eq!(ht.modulation(), Some(7), "2 fluxos em MCS 7");
        assert_eq!(
            Downlink {
                mcs: 15,
                phy: None,
                width_mhz: None
            }
            .modulation(),
            Some(7)
        );
        assert_eq!(Phy::parse("VHT"), Some(Phy::Vht));
        assert_eq!(Phy::parse("legacy"), None);
    }

    #[test]
    fn calibracao_acerta_o_aparelho_e_estreita_a_faixa() {
        // O operador diz: está a 3 m. O sinal (−75) sugeria bem mais longe.
        let leitura = sinal(-75);
        let desvio = calibration_offset(&leitura, WifiEnvironment::Office, 3.0).unwrap();
        assert!(desvio > 10.0, "chega bem mais fraco que o modelo: {desvio}");
        let calibrada = estimate(
            &RadioSignal {
                calibration_offset_db: Some(desvio),
                ..leitura
            },
            WifiEnvironment::Office,
        )
        .unwrap();
        assert!((calibrada.meters - 3.0).abs() < 0.2, "{calibrada:?}");
        assert!(calibrada.operator_calibrated);
        assert_eq!(calibrada.confidence, WifiConfidence::High);
        let sem = estimate(&leitura, WifiEnvironment::Office).unwrap();
        assert!(calibrada.max_m - calibrada.min_m < sem.max_m - sem.min_m);
        assert_eq!(sem.confidence, WifiConfidence::Medium);
    }

    #[test]
    fn sem_potencia_a_confianca_e_baixa() {
        let estimada = estimate(
            &RadioSignal {
                tx_power_dbm: None,
                ..sinal(-60)
            },
            WifiEnvironment::Office,
        )
        .unwrap();
        assert_eq!(estimada.confidence, WifiConfidence::Low);
        assert!(estimada.basis.iter().any(|b| b.contains("padrão da banda")));
    }

    #[test]
    fn faixa_arredonda_para_fora_com_passo_pela_distancia() {
        assert_eq!(rounded(3.4, 6.2), (3.0, 7.0));
        assert_eq!(rounded(12.0, 27.0), (10.0, 30.0));
        assert_eq!(rounded(0.6, 0.9), (1.0, 2.0));
        assert_eq!(rounded(48.0, 91.0), (45.0, 100.0));
    }
}
