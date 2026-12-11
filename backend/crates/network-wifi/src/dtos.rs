//! Telemetria Wi-Fi: o que a tela recebe (`docs/monitoramento_wifi_sinais.md`).
//!
//! Cada fabricante entrega as estações no contrato do plugin
//! (`crate::contract`); daqui para frente o formato é um só, e a
//! classificação (faixas e saúde) já vem pronta — a tela só escolhe a cor.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// Banda do rádio onde a estação está.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum WifiBand {
    #[serde(rename = "2g")]
    Band2g,
    #[serde(rename = "5g")]
    Band5g,
    #[serde(rename = "6g")]
    Band6g,
}

/// Faixa de uma medida, da tabela de classificação (§3 do documento).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum WifiGrade {
    Excellent,
    Good,
    Fair,
    Poor,
    Critical,
}

/// Como a estação está, considerando todas as medidas juntas.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum WifiHealth {
    Healthy,
    /// Sinal, SNR ou retransmissão na faixa de atenção.
    Fair,
    /// Retransmissão alta com sinal bom: interferência.
    HighRetries,
    /// Sinal ou SNR ruim.
    Critical,
    /// Parada e com sinal bom: economia de energia, não problema da rede.
    PowerSave,
}

/// Uma estação conectada a um equipamento.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct WifiStation {
    /// `aa:bb:cc:dd:ee:ff`.
    pub mac: String,
    /// MAC aleatório (privado), como celulares usam: sem fabricante.
    pub randomized_mac: bool,
    /// Fabricante pelo OUI do MAC.
    pub vendor: Option<String>,
    pub ip: Option<String>,
    pub hostname: Option<String>,
    pub ssid: Option<String>,
    pub bssid: Option<String>,
    pub radio: Option<String>,
    pub band: Option<WifiBand>,
    pub channel: Option<u16>,
    pub channel_width_mhz: Option<u16>,
    /// Frequência do rádio (MHz), quando o plugin informa.
    pub frequency_mhz: Option<u32>,
    /// Potência do rádio (dBm), quando o plugin informa.
    pub tx_power_dbm: Option<i32>,
    pub signal_dbm: i32,
    pub signal_avg_dbm: Option<i32>,
    pub noise_dbm: Option<i32>,
    /// Sinal menos ruído. Sem o ruído do rádio, não há SNR.
    pub snr_db: Option<i32>,
    #[ts(type = "number | null")]
    pub rx_rate_bps: Option<u64>,
    #[ts(type = "number | null")]
    pub tx_rate_bps: Option<u64>,
    pub mcs: Option<u8>,
    /// Geração do envio do AP (`ht`, `vht`, `he`, `eht`), quando o plugin informa.
    pub tx_phy: Option<String>,
    /// Retransmissões sobre o total enviado desde a associação (0–100).
    pub tx_retries_pct: Option<f64>,
    #[ts(type = "number | null")]
    pub inactive_ms: Option<u64>,
    #[ts(type = "number | null")]
    pub connected_s: Option<u64>,
    pub signal_grade: WifiGrade,
    pub snr_grade: Option<WifiGrade>,
    pub retries_grade: Option<WifiGrade>,
    pub health: WifiHealth,
    /// Por que a estação não está saudável, em português.
    pub health_reason: Option<String>,
    /// Qualidade combinada do enlace, de 0 (pior) a 1 (melhor) — a cor da
    /// linha no mapa (`quality::link_score`).
    pub link_score: f64,
    /// Distância aproximada até o AP, como faixa. Sem banda nem frequência,
    /// não há como estimar.
    pub distance: Option<WifiDistance>,
}

/// O ambiente onde o AP está: decide quanto o sinal cai com a distância
/// (`distance::Environment`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum WifiEnvironment {
    /// Galpão, área externa, salão sem divisória.
    Open,
    /// Escritório ou casa com divisórias leves.
    #[default]
    Office,
    /// Alvenaria, lajes, muitas paredes entre o AP e o aparelho.
    Walls,
}

/// Distância aproximada pelo sinal: uma faixa, nunca um número exato.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct WifiDistance {
    /// O ponto central da estimativa (o desenho usa; a tela mostra a faixa).
    pub meters: f64,
    pub min_m: f64,
    pub max_m: f64,
    /// Calculada com a potência e a frequência do rádio. Sem elas, com o
    /// padrão da banda — menos confiável.
    pub calibrated: bool,
    pub environment: WifiEnvironment,
    /// O quanto dá para confiar na faixa, juntando todas as evidências.
    pub confidence: WifiConfidence,
    /// O operador informou a distância real deste aparelho (calibração).
    pub operator_calibrated: bool,
    /// O teto que a taxa do AP para o aparelho impõe (MCS): acima disso o
    /// aparelho não decodificaria o que recebe.
    pub downlink_cap_m: Option<f64>,
    /// Por que a faixa é esta, em português (uma frase por evidência).
    pub basis: Vec<String>,
}

/// Confiança da distância estimada.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum WifiConfidence {
    Low,
    Medium,
    High,
}

/// A calibração de um aparelho: a distância real informada pelo operador e o
/// desvio do aparelho (antena, potência) em relação ao modelo, por banda.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct WifiCalibration {
    /// `aa:bb:cc:dd:ee:ff`.
    pub mac: String,
    pub band: WifiBand,
    /// Perda a mais (positivo: transmite mais fraco que o modelo) em dB.
    pub offset_db: f64,
    /// O AP onde a calibração foi feita.
    #[ts(type = "number")]
    pub device_id: i64,
    /// A distância informada.
    pub meters: f64,
    /// O sinal no momento da calibração.
    pub signal_dbm: i32,
    /// RFC 3339.
    pub calibrated_at: String,
}

/// Calibrar a distância de um aparelho: "ele está a X m deste AP agora".
#[derive(Debug, Clone, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct WifiCalibrationInput {
    /// O AP onde o aparelho está conectado.
    #[ts(type = "number")]
    pub device_id: i64,
    pub mac: String,
    /// A distância real até o AP, em metros.
    pub meters: f64,
}

/// Uma rede transmitida por um AP (uma interface em modo AP).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct WifiNetwork {
    pub ssid: String,
    /// `aa:bb:cc:dd:ee:ff`.
    pub bssid: Option<String>,
    pub band: Option<WifiBand>,
    pub channel: Option<u16>,
}

/// Pedir que um aparelho troque de AP (802.11v BSS Transition).
#[derive(Debug, Clone, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct WifiSteerInput {
    /// O AP onde o aparelho está agora.
    #[ts(type = "number")]
    pub device_id: i64,
    pub mac: String,
    /// O AP para onde ele deve ir.
    #[ts(type = "number")]
    pub target_device_id: i64,
    /// Se o aparelho ignorar o pedido, desconecta e bloqueia a volta a este
    /// AP por alguns segundos.
    #[serde(default)]
    pub force: bool,
}

/// Desconectar um aparelho de um AP, opcionalmente impedindo a volta.
#[derive(Debug, Clone, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct WifiDisconnectInput {
    #[ts(type = "number")]
    pub device_id: i64,
    pub mac: String,
    /// Por quantos segundos o AP recusa a volta (0 = pode voltar na hora).
    #[serde(default)]
    #[ts(optional)]
    pub ban_s: Option<u32>,
}

/// O que o AP fez com o pedido; o resultado (onde o aparelho foi parar)
/// chega pelo SSE na leitura seguinte.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct WifiClientActionResult {
    /// Frase para a tela.
    pub message: String,
    /// `btm`, `btm+ban`, `ban` ou `disconnect`.
    pub method: String,
}

/// O ambiente de um AP específico, quando difere do padrão.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct WifiApEnvironment {
    #[ts(type = "number")]
    pub device_id: i64,
    pub environment: WifiEnvironment,
}

/// As Configurações de Wi-Fi: atualização do mapa, ambiente da distância e
/// histórico de roaming.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct WifiSettings {
    /// Com o mapa aberto: de quanto em quanto tempo os APs são lidos.
    pub live_interval_s: u32,
    /// Sem ninguém olhando: a leitura leve que mantém o histórico de roaming
    /// e os alertas.
    pub background_interval_s: u32,
    /// O ambiente padrão de todos os APs.
    pub environment: WifiEnvironment,
    /// Os APs com ambiente diferente do padrão.
    pub ap_environments: Vec<WifiApEnvironment>,
    /// Por quantos dias o histórico de roaming fica guardado.
    pub roaming_retention_days: u32,
    /// Trocas de AP que caracterizam o ping-pong…
    pub ping_pong_count: u32,
    /// …dentro desta janela, em minutos.
    pub ping_pong_window_min: u32,
}

/// Um aparelho trocou de AP (roaming). Vai para o histórico e, ao vivo,
/// pelo SSE (`wifi:roamed`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct WifiRoamEvent {
    #[ts(type = "number")]
    pub id: i64,
    /// `aa:bb:cc:dd:ee:ff`.
    pub mac: String,
    #[ts(type = "number | null")]
    pub from_device_id: Option<i64>,
    pub from_device_name: String,
    #[ts(type = "number | null")]
    pub to_device_id: Option<i64>,
    pub to_device_name: String,
    /// O sinal no AP antigo, na última leitura em que estava lá.
    pub signal_before_dbm: Option<i32>,
    /// O sinal no AP novo.
    pub signal_after_dbm: Option<i32>,
    /// RFC 3339.
    pub occurred_at: String,
    /// Esta troca fechou o ping-pong (trocas demais na janela).
    pub ping_pong: bool,
}

/// O histórico de roaming de um aparelho.
#[derive(Debug, Clone, Default, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct WifiRoamingQuery {
    pub mac: String,
    #[serde(default)]
    #[ts(optional)]
    pub limit: Option<u32>,
}

/// Estado da leitura de um equipamento.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum WifiReadStatus {
    /// Lendo agora; as estações são as da leitura anterior.
    Reading,
    Ok,
    Failed,
}

/// O que um equipamento tem conectado, como na última leitura. Viaja pelo
/// SSE (`wifi:snapshot`), um por equipamento.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct WifiDeviceSnapshot {
    #[ts(type = "number")]
    pub device_id: i64,
    pub device_name: String,
    pub status: WifiReadStatus,
    /// Quando a última leitura terminou (RFC 3339).
    pub read_at: Option<String>,
    /// Por que a última leitura falhou.
    pub error: Option<String>,
    /// Da pior para a melhor.
    pub stations: Vec<WifiStation>,
    /// O plugin do equipamento mede latência até as estações.
    pub can_ping: bool,
    /// As redes que o equipamento transmite (mesmo sem cliente nelas).
    #[serde(default)]
    pub networks: Vec<WifiNetwork>,
    /// O plugin sabe pedir a um aparelho que troque de AP.
    #[serde(default)]
    pub can_steer: bool,
    /// O plugin sabe desconectar um aparelho.
    #[serde(default)]
    pub can_disconnect: bool,
}

/// Pedido de leitura: um equipamento, ou todos sem `deviceId`.
#[derive(Debug, Clone, Default, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct WifiRefreshInput {
    #[serde(default)]
    #[ts(optional, type = "number")]
    pub device_id: Option<i64>,
}

/// A leitura começou; o resultado chega pelo SSE.
#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct WifiRefreshStarted {
    /// Os equipamentos lidos — numa leitura de todos, quem ficou de fora não
    /// tem mais Wi-Fi e sai da tela.
    #[ts(type = "Array<number>")]
    pub device_ids: Vec<i64>,
}

#[derive(Debug, Clone, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct WifiPingInput {
    #[ts(type = "number")]
    pub device_id: i64,
    /// IP da estação.
    pub target: String,
}

/// Latência do equipamento até uma estação.
#[derive(Debug, Clone, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct WifiPingResult {
    #[ts(type = "number")]
    pub device_id: i64,
    pub target: String,
    pub sent: u32,
    pub received: u32,
    pub loss_pct: f64,
    /// Média das respostas; sem resposta, não há média.
    pub avg_ms: Option<f64>,
    pub grade: WifiGrade,
}

/// Onde está um aparelho vigiado, pela última leitura completa da frota.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum WifiWatchState {
    /// Ainda sem leitura completa desde que passou a ser vigiado.
    Pending,
    Connected,
    /// Nenhum roteador o enxerga.
    Offline,
}

/// Um aparelho que deveria estar sempre conectado (câmera, IoT). Só eles
/// geram alerta de Wi-Fi.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct WifiWatchedClient {
    #[ts(type = "number")]
    pub id: i64,
    /// `aa:bb:cc:dd:ee:ff`.
    pub mac: String,
    pub name: String,
    /// MAC privado: pode mudar e o aparelho "sumir" sem ter saído.
    pub randomized_mac: bool,
    pub state: WifiWatchState,
    /// O roteador onde apareceu por último.
    #[ts(type = "number | null")]
    pub device_id: Option<i64>,
    pub device_name: Option<String>,
    /// Quando apareceu por último (RFC 3339).
    pub last_seen_at: Option<String>,
}

/// A lista dos vigiados, pelo SSE (`wifi:watched`) — inteira a cada mudança.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct WifiWatchedSnapshot {
    pub clients: Vec<WifiWatchedClient>,
}

/// Passar a vigiar um aparelho.
#[derive(Debug, Clone, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct WifiWatchCreate {
    pub mac: String,
    pub name: String,
}

/// Renomear um aparelho vigiado.
#[derive(Debug, Clone, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct WifiWatchUpdate {
    pub name: String,
}
