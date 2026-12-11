//! O contrato da saída dos plugins Wi-Fi (bloco `wifi` do manifesto).
//!
//! Cada fabricante lê o equipamento do seu jeito e entrega **medidas cruas**
//! neste formato — chaves em `snake_case`, valor desconhecido como `null`.
//! Nada de classificação no plugin: SNR, retransmissão e saúde são
//! calculados uma vez só, em [`super::station`].

use serde::Deserialize;
use serde_json::Value;

/// Saída do papel `clients`.
#[derive(Debug, Deserialize)]
struct ClientsOutput {
    clients: Vec<StationReading>,
    /// Opcional: plugin antigo não lista as redes; a plataforma as deduz das
    /// estações.
    #[serde(default)]
    networks: Vec<NetworkReading>,
}

/// O que o papel `clients` trouxe: as estações e as redes no ar.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ClientsReport {
    pub stations: Vec<StationReading>,
    pub networks: Vec<NetworkReading>,
}

/// Uma rede que o equipamento transmite (interface em modo AP).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct NetworkReading {
    pub ssid: String,
    pub bssid: Option<String>,
    pub band: Option<String>,
    pub channel: Option<u16>,
}

/// Uma estação como o equipamento a vê.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct StationReading {
    pub mac: String,
    pub ip: Option<String>,
    pub hostname: Option<String>,
    pub ssid: Option<String>,
    pub bssid: Option<String>,
    pub radio: Option<String>,
    /// `2g`, `5g` ou `6g`.
    pub band: Option<String>,
    pub channel: Option<u16>,
    pub channel_width_mhz: Option<u16>,
    /// Frequência central do rádio (`5180`). Opcional: plugin antigo não
    /// informa, e a distância usa o centro da banda.
    pub frequency_mhz: Option<u32>,
    /// Potência de transmissão configurada no rádio, em dBm. Opcional: sem
    /// ela a distância usa o padrão da banda e sai marcada como menos
    /// confiável.
    pub tx_power_dbm: Option<i32>,
    pub signal_dbm: Option<i32>,
    pub signal_avg_dbm: Option<i32>,
    /// Ruído do rádio onde a estação está.
    pub noise_dbm: Option<i32>,
    pub rx_rate_bps: Option<u64>,
    pub tx_rate_bps: Option<u64>,
    pub mcs: Option<u8>,
    /// Geração da modulação do envio do AP (`ht`, `vht`, `he`, `eht`): diz
    /// como ler o `mcs` (no HT o índice inclui os fluxos). Opcional.
    pub tx_phy: Option<String>,
    /// Contadores desde a associação.
    pub tx_packets: Option<u64>,
    pub tx_retries: Option<u64>,
    pub inactive_ms: Option<u64>,
    pub connected_s: Option<u64>,
}

/// Saída do papel `ping`.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
pub struct PingReply {
    pub sent: u32,
    pub received: u32,
    #[serde(default)]
    pub avg_ms: Option<f64>,
}

/// Saída dos papéis `steer` e `disconnect`: o que o AP fez.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ClientActionReply {
    /// Frase curta para a tela.
    pub summary: String,
    /// `btm`, `btm+ban`, `ban` ou `disconnect`.
    pub method: String,
}

/// A resposta de `steer` ou `disconnect`.
///
/// # Errors
///
/// Saída fora do contrato, com o motivo.
pub fn parse_client_action(output: Value) -> Result<ClientActionReply, String> {
    serde_json::from_value(output)
        .map_err(|error| format!("a resposta da ação veio fora do contrato ({error})"))
}

/// As estações e as redes da saída de `clients`.
///
/// # Errors
///
/// Saída fora do contrato, com o motivo.
pub fn parse_clients(output: Value) -> Result<ClientsReport, String> {
    serde_json::from_value::<ClientsOutput>(output)
        .map(|output| ClientsReport {
            stations: output.clients,
            networks: output.networks,
        })
        .map_err(|error| format!("a lista de clientes veio fora do contrato ({error})"))
}

/// A resposta de `ping`.
///
/// # Errors
///
/// Saída fora do contrato, com o motivo.
pub fn parse_ping(output: Value) -> Result<PingReply, String> {
    serde_json::from_value(output)
        .map_err(|error| format!("o resultado do ping veio fora do contrato ({error})"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn le_estacoes_com_valores_ausentes() {
        let estacoes = parse_clients(json!({
            "summary": "1 cliente",
            "clients": [{ "mac": "AA:BB:CC:DD:EE:01", "signal_dbm": -45, "noise_dbm": null,
                          "tx_packets": 100, "band": "5g" }]
        }))
        .unwrap()
        .stations;
        assert_eq!(estacoes.len(), 1);
        assert_eq!(estacoes[0].signal_dbm, Some(-45));
        assert_eq!(estacoes[0].noise_dbm, None);
        assert_eq!(estacoes[0].tx_packets, Some(100));
    }

    #[test]
    fn potencia_e_frequencia_sao_opcionais_para_plugin_antigo() {
        let estacoes = parse_clients(json!({
            "clients": [
                { "mac": "aa:bb:cc:dd:ee:01", "signal_dbm": -58, "frequency_mhz": 5180,
                  "tx_power_dbm": 23 },
                { "mac": "aa:bb:cc:dd:ee:02", "signal_dbm": -70 }
            ]
        }))
        .unwrap()
        .stations;
        assert_eq!(estacoes[0].frequency_mhz, Some(5180));
        assert_eq!(estacoes[0].tx_power_dbm, Some(23));
        assert_eq!(
            estacoes[1].frequency_mhz, None,
            "plugin antigo continua valendo"
        );
        assert_eq!(estacoes[1].tx_power_dbm, None);
    }

    #[test]
    fn resposta_da_acao_no_aparelho() {
        let resposta =
            parse_client_action(json!({ "summary": "Pedido enviado", "method": "btm" })).unwrap();
        assert_eq!(resposta.method, "btm");
        assert!(parse_client_action(json!({ "summary": "ok" })).is_err());
    }

    #[test]
    fn redes_no_ar_sao_opcionais() {
        let antigo = parse_clients(json!({ "clients": [] })).unwrap();
        assert!(antigo.networks.is_empty());
        let novo = parse_clients(json!({
            "clients": [],
            "networks": [{ "ssid": "Casa", "bssid": "70:fe:ed:55:00:01", "band": "5g",
                           "channel": 36 }]
        }))
        .unwrap();
        assert_eq!(novo.networks[0].ssid, "Casa");
        assert_eq!(novo.networks[0].channel, Some(36));
    }

    #[test]
    fn saida_fora_do_contrato_e_recusada() {
        assert!(parse_clients(json!({ "stations": [] })).is_err());
        assert!(parse_clients(json!({ "clients": [{ "signal_dbm": "forte" }] })).is_err());
        assert!(parse_ping(json!({ "avg_ms": 3.2 })).is_err());
        assert_eq!(
            parse_ping(json!({ "sent": 3, "received": 0, "avg_ms": null })).unwrap(),
            PingReply {
                sent: 3,
                received: 0,
                avg_ms: None
            }
        );
    }
}
