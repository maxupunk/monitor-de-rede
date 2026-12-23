//! A detecção de roaming, pura: onde cada aparelho está numa rodada de
//! leitura e quem mudou de AP desde a anterior.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use chrono::{DateTime, Duration, Utc};

use crate::{
    dtos::{WifiDeviceSnapshot, WifiReadStatus, WifiStation},
    station,
};

/// Sumiu por mais que isto e voltou noutro AP: é uma reconexão, não roaming
/// (o celular que saiu de manhã e voltou à tarde). É o piso: ver [`roam_gap`].
pub const ROAM_GAP: Duration = Duration::minutes(10);

/// O prazo de [`ROAM_GAP`] para a cadência configurada: sempre cabem duas
/// rodadas em segundo plano. Com leitura a cada 15 min, um prazo fixo de 10
/// esqueceria todo mundo entre uma rodada e a outra.
#[must_use]
pub fn roam_gap(background_interval_s: u32) -> Duration {
    ROAM_GAP.max(Duration::seconds(2 * i64::from(background_interval_s)))
}

/// Dois APs listam o mesmo aparelho e um deles o vê parado há este tanto a
/// mais: aquele é a sobra da associação antiga, não onde ele está.
const STALE_MARGIN_MS: u64 = 10_000;

/// Onde um aparelho está numa rodada.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Location {
    pub device_id: i64,
    pub device_name: String,
    pub signal_dbm: i32,
    pub inactive_ms: Option<u64>,
    /// Como chamar o aparelho no alerta (nome do DHCP, fabricante ou MAC).
    pub label: String,
}

impl Location {
    fn of(snapshot: &WifiDeviceSnapshot, station: &WifiStation) -> Self {
        Self {
            device_id: snapshot.device_id,
            device_name: snapshot.device_name.clone(),
            signal_dbm: station.signal_dbm,
            inactive_ms: station.inactive_ms,
            label: station::label(station),
        }
    }

    /// Esta leitura do aparelho é mais confiável que `other`? Quando os dois
    /// APs informam inatividade, vence o mais ativo (com folga); empatados ou
    /// quando um dos plugins não informa `inactive_ms`, vence o sinal melhor.
    fn beats(&self, other: &Self) -> bool {
        if let (Some(mine), Some(theirs)) = (self.inactive_ms, other.inactive_ms) {
            if mine.saturating_add(STALE_MARGIN_MS) < theirs {
                return true;
            }
            if theirs.saturating_add(STALE_MARGIN_MS) < mine {
                return false;
            }
        }
        self.signal_dbm > other.signal_dbm
    }

    /// Parado há tempo bastante para ser a sobra de uma associação antiga.
    fn is_idle(&self) -> bool {
        self.inactive_ms.is_some_and(|ms| ms > STALE_MARGIN_MS)
    }
}

/// Os APs que a rodada leu com sucesso.
#[must_use]
pub fn read_devices(round: &[WifiDeviceSnapshot]) -> BTreeSet<i64> {
    round
        .iter()
        .filter(|snapshot| snapshot.status == WifiReadStatus::Ok)
        .map(|snapshot| snapshot.device_id)
        .collect()
}

/// Onde cada aparelho está, pelas leituras bem-sucedidas da rodada.
#[must_use]
pub fn locate(round: &[WifiDeviceSnapshot]) -> BTreeMap<String, Location> {
    let mut found: BTreeMap<String, Location> = BTreeMap::new();
    for snapshot in round
        .iter()
        .filter(|snapshot| snapshot.status == WifiReadStatus::Ok)
    {
        for station in &snapshot.stations {
            let candidate = Location::of(snapshot, station);
            let replace = found
                .get(&station.mac)
                .is_none_or(|current| candidate.beats(current));
            if replace {
                found.insert(station.mac.clone(), candidate);
            }
        }
    }
    found
}

/// Onde o aparelho foi visto por último, e quando.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen {
    pub location: Location,
    pub at: DateTime<Utc>,
}

/// Um aparelho que trocou de AP.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Roam {
    pub mac: String,
    pub from: Location,
    pub to: Location,
    /// Quando foi visto por último em `from`.
    pub seen_at: DateTime<Utc>,
}

/// Teto defensivo de MACs lembrados em memória (redes de visitantes com MAC
/// aleatório não podem fazer o mapa crescer sem limite).
const MAX_KNOWN_MACS: usize = 10_000;

/// Compara a rodada com o que se sabia e devolve as trocas; atualiza `known`.
/// Aparelho que não aparece na rodada continua onde estava até passar `gap`
/// sem ser visto.
///
/// `read` são os APs lidos na rodada. Se o AP onde o aparelho estava não
/// respondeu e o outro o vê parado, não dá para saber se ele trocou ou se é a
/// sobra da associação antiga: nada muda até a próxima leitura.
pub fn detect(
    known: &mut HashMap<String, Seen>,
    current: &BTreeMap<String, Location>,
    read: &BTreeSet<i64>,
    gap: Duration,
    now: DateTime<Utc>,
) -> Vec<Roam> {
    let mut roams = Vec::new();
    for (mac, location) in current {
        if let Some(previous) = known.get(mac) {
            let moved = previous.location.device_id != location.device_id;
            if moved && location.is_idle() && !read.contains(&previous.location.device_id) {
                continue;
            }
            if moved && now - previous.at <= gap {
                roams.push(Roam {
                    mac: mac.clone(),
                    from: previous.location.clone(),
                    to: location.clone(),
                    seen_at: previous.at,
                });
            }
        }
        known.insert(
            mac.clone(),
            Seen {
                location: location.clone(),
                at: now,
            },
        );
    }
    known.retain(|_, seen| now - seen.at <= gap);
    if known.len() > MAX_KNOWN_MACS {
        let mut by_age: Vec<(DateTime<Utc>, String)> = known
            .iter()
            .map(|(mac, seen)| (seen.at, mac.clone()))
            .collect();
        by_age.sort_unstable_by_key(|(at, _)| *at);
        let overflow = known.len() - MAX_KNOWN_MACS;
        for (_, mac) in by_age.into_iter().take(overflow) {
            known.remove(&mac);
        }
    }
    roams
}

/// Trocas demais na janela?
#[must_use]
pub const fn is_ping_pong(count: u64, threshold: u32) -> bool {
    count >= threshold as u64
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::dtos::{WifiGrade, WifiHealth};

    pub(crate) fn estacao(mac: &str, signal_dbm: i32, inactive_ms: u64) -> WifiStation {
        WifiStation {
            mac: mac.into(),
            randomized_mac: false,
            vendor: None,
            ip: None,
            hostname: Some(format!("host-{}", &mac[mac.len() - 2..])),
            ssid: Some("Casa".into()),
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
            inactive_ms: Some(inactive_ms),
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

    pub(crate) fn ap(device_id: i64, stations: Vec<WifiStation>) -> WifiDeviceSnapshot {
        WifiDeviceSnapshot {
            device_id,
            device_name: format!("AP {device_id}"),
            status: WifiReadStatus::Ok,
            read_at: None,
            error: None,
            stations,
            can_ping: false,
            networks: Vec::new(),
            can_steer: false,
            can_disconnect: false,
        }
    }

    const CELULAR: &str = "aa:bb:cc:dd:ee:01";

    /// Uma rodada em que estes APs foram lidos, com o prazo padrão.
    fn rodada(
        known: &mut HashMap<String, Seen>,
        aps: &[WifiDeviceSnapshot],
        now: DateTime<Utc>,
    ) -> Vec<Roam> {
        detect(known, &locate(aps), &read_devices(aps), ROAM_GAP, now)
    }

    #[test]
    fn localiza_pela_atividade_mais_recente_e_depois_pelo_sinal() {
        // A sobra da associação antiga (parada há 40 s) perde para o AP novo,
        // mesmo com sinal melhor.
        let rodada = vec![
            ap(1, vec![estacao(CELULAR, -50, 40_000)]),
            ap(2, vec![estacao(CELULAR, -70, 100)]),
        ];
        assert_eq!(locate(&rodada)[CELULAR].device_id, 2);
        // Ativos nos dois: o sinal melhor decide.
        let rodada = vec![
            ap(1, vec![estacao(CELULAR, -50, 200)]),
            ap(2, vec![estacao(CELULAR, -70, 100)]),
        ];
        assert_eq!(locate(&rodada)[CELULAR].device_id, 1);
        // Leitura que falhou não localiza ninguém.
        let mut falhou = ap(3, vec![estacao(CELULAR, -40, 0)]);
        falhou.status = WifiReadStatus::Failed;
        assert!(locate(&[falhou]).is_empty());
    }

    #[test]
    fn troca_de_ap_vira_roaming_com_o_sinal_dos_dois_lados() {
        let mut known = HashMap::new();
        let t0 = Utc::now();
        let primeira = [ap(1, vec![estacao(CELULAR, -78, 100)])];
        assert!(rodada(&mut known, &primeira, t0).is_empty(), "primeira vez");

        let mesma = [ap(1, vec![estacao(CELULAR, -80, 100)])];
        assert!(rodada(&mut known, &mesma, t0 + Duration::seconds(15)).is_empty());

        let outra = [ap(2, vec![estacao(CELULAR, -55, 100)])];
        let trocas = rodada(&mut known, &outra, t0 + Duration::seconds(30));
        assert_eq!(trocas.len(), 1);
        assert_eq!(trocas[0].mac, CELULAR);
        assert_eq!(trocas[0].from.device_id, 1);
        assert_eq!(
            trocas[0].from.signal_dbm, -80,
            "o último sinal no AP antigo"
        );
        assert_eq!(trocas[0].to.device_id, 2);
        assert_eq!(trocas[0].to.signal_dbm, -55);
        assert_eq!(trocas[0].to.label, "host-01");
    }

    #[test]
    fn rodada_sem_o_aparelho_nao_apaga_onde_ele_estava() {
        let mut known = HashMap::new();
        let t0 = Utc::now();
        rodada(&mut known, &[ap(1, vec![estacao(CELULAR, -60, 100)])], t0);
        // Leitura de outro AP só (o "Ler agora" de um equipamento).
        rodada(&mut known, &[ap(3, Vec::new())], t0 + Duration::seconds(20));
        let trocas = rodada(
            &mut known,
            &[ap(2, vec![estacao(CELULAR, -60, 100)])],
            t0 + Duration::seconds(40),
        );
        assert_eq!(trocas.len(), 1, "continuava no AP 1");
    }

    #[test]
    fn voltar_muito_depois_noutro_ap_e_reconexao() {
        let mut known = HashMap::new();
        let t0 = Utc::now();
        rodada(&mut known, &[ap(1, vec![estacao(CELULAR, -60, 100)])], t0);
        let tarde = t0 + ROAM_GAP + Duration::seconds(1);
        rodada(&mut known, &[], tarde);
        assert!(known.is_empty(), "esquece quem sumiu");
        let trocas = rodada(
            &mut known,
            &[ap(2, vec![estacao(CELULAR, -60, 100)])],
            tarde,
        );
        assert!(trocas.is_empty());
    }

    #[test]
    fn leitura_espacada_nao_perde_o_roaming() {
        assert_eq!(roam_gap(120), ROAM_GAP);
        let gap = roam_gap(900);
        let mut known = HashMap::new();
        let t0 = Utc::now();
        let sala = [ap(1, vec![estacao(CELULAR, -60, 100)]), ap(2, Vec::new())];
        let cozinha = [ap(1, Vec::new()), ap(2, vec![estacao(CELULAR, -60, 100)])];
        let lidos = read_devices(&sala);
        detect(&mut known, &locate(&sala), &lidos, gap, t0);
        let depois = t0 + Duration::minutes(15);
        let trocas = detect(&mut known, &locate(&cozinha), &lidos, gap, depois);
        assert_eq!(trocas.len(), 1);
        assert_eq!(trocas[0].seen_at, t0);
    }

    #[test]
    fn sobra_noutro_ap_com_o_atual_fora_do_ar_nao_e_roaming() {
        let mut known = HashMap::new();
        let t0 = Utc::now();
        let sobra = || ap(2, vec![estacao(CELULAR, -70, 90_000)]);
        rodada(
            &mut known,
            &[ap(1, vec![estacao(CELULAR, -60, 100)]), sobra()],
            t0,
        );
        // O AP 1 não respondeu; o 2 ainda lista a associação antiga.
        let mut falhou = ap(1, Vec::new());
        falhou.status = WifiReadStatus::Failed;
        let t1 = t0 + Duration::seconds(120);
        assert!(rodada(&mut known, &[falhou.clone(), sobra()], t1).is_empty());
        assert_eq!(known[CELULAR].location.device_id, 1, "continua no AP 1");
        // Ativo no AP 2, a troca vale mesmo sem ler o 1.
        let ativo = ap(2, vec![estacao(CELULAR, -70, 50)]);
        let t2 = t1 + Duration::seconds(120);
        assert_eq!(rodada(&mut known, &[falhou, ativo], t2).len(), 1);
    }

    #[test]
    fn ping_pong_e_atingir_o_limite() {
        assert!(!is_ping_pong(3, 4));
        assert!(is_ping_pong(4, 4));
        assert!(is_ping_pong(9, 4));
    }

    #[test]
    fn sem_inatividade_em_um_dos_aps_desempata_pelo_sinal() {
        let mut sem_inatividade = estacao(CELULAR, -90, 0);
        sem_inatividade.inactive_ms = None;
        let com_inatividade = estacao(CELULAR, -55, 15_000);
        let rodada = vec![ap(1, vec![sem_inatividade]), ap(2, vec![com_inatividade])];
        assert_eq!(
            locate(&rodada)[CELULAR].device_id,
            2,
            "plugin sem inactive_ms não deve vencer sinal muito melhor"
        );
    }
}
