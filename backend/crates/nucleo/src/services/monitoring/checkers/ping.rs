//! Checker ICMP nativo usando `surge-ping` e socket ICMP DGRAM não privilegiado.

use std::{net::IpAddr, time::Duration};

use chrono::Utc;
use loco_rs::app::AppContext;
use netmonitor_core::network_tools::icmp_probe::{
    duration_to_ms, probe_icmp_with_client, IcmpProbeOptions,
};
use serde::Deserialize;
use tokio_util::sync::CancellationToken;

use crate::services::{
    monitoring::contracts::{CheckMetric, CheckResult, Checker, MonitorStatus},
    monitoring::ping_diagnostics::PingDiagnosticsConfig,
    shared::errors::AppResult,
};

/// O cliente ICMP do processo é um primitivo de rede do núcleo; o caminho
/// antigo continua valendo.
pub use netmonitor_core::network_tools::ping_client::{PingClient, PingClientCell};

/// Configuração compatível com o payload persistido pelo monitor de ping.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PingConfig {
    pub host: String,
    #[serde(default = "default_packet_count")]
    pub packet_count: u16,
    #[serde(default = "default_packet_size")]
    pub packet_size: usize,
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default, rename = "_diagnostics")]
    pub diagnostics: PingDiagnosticsConfig,
}

const fn default_packet_count() -> u16 {
    3
}
const fn default_packet_size() -> usize {
    56
}
const fn default_timeout_ms() -> u64 {
    5_000
}

const LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, PartialEq)]
enum PingLookupError {
    Timeout,
    NoAddress,
    Dns(String),
}

/// O endereço a pingar, entre os do nome: o primeiro que o processo consegue
/// usar. Num host sem IPv6, o `AAAA` que o resolvedor põe na frente faria o
/// alvo parecer inalcançável tendo um `A` que responde.
fn pick_address(addresses: &[IpAddr], usable: impl Fn(IpAddr) -> bool) -> Option<IpAddr> {
    addresses
        .iter()
        .copied()
        .find(|ip| usable(*ip))
        .or_else(|| addresses.first().copied())
}

async fn resolve_host(
    host: &str,
    usable: impl Fn(IpAddr) -> bool,
) -> Result<IpAddr, PingLookupError> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(ip);
    }

    match tokio::time::timeout(LOOKUP_TIMEOUT, tokio::net::lookup_host((host, 0))).await {
        Ok(Ok(addresses)) => {
            let addresses: Vec<IpAddr> = addresses.map(|address| address.ip()).collect();
            pick_address(&addresses, usable).ok_or(PingLookupError::NoAddress)
        }
        Ok(Err(error)) => Err(PingLookupError::Dns(error.to_string())),
        Err(_) => Err(PingLookupError::Timeout),
    }
}

fn check_result_from_lookup_error(
    started_at: chrono::DateTime<Utc>,
    host: &str,
    error: PingLookupError,
) -> CheckResult {
    let finished_at = Utc::now();
    let failure_kind = match &error {
        PingLookupError::Timeout => "dns_timeout",
        PingLookupError::NoAddress => "dns_no_address",
        PingLookupError::Dns(_) => "dns_error",
    };
    let (status, message) = match error {
        PingLookupError::Timeout => (
            MonitorStatus::Unknown,
            format!("Tempo esgotado ao resolver {host} para ping (timeout de {LOOKUP_TIMEOUT:?})"),
        ),
        PingLookupError::NoAddress => (
            MonitorStatus::Down,
            format!("nenhum endereço IP foi encontrado no DNS para {host}"),
        ),
        PingLookupError::Dns(error) => (
            MonitorStatus::Down,
            format!("falha na resolução DNS de {host}: {error}"),
        ),
    };
    CheckResult {
        success: false,
        status,
        started_at,
        finished_at,
        duration_ms: (finished_at - started_at).num_milliseconds().max(0),
        message: Some(message),
        metrics: vec![
            CheckMetric {
                name: "latency".into(),
                value: 0.0,
                unit: "ms".into(),
            },
            CheckMetric {
                name: "packet_loss".into(),
                value: 100.0,
                unit: "%".into(),
            },
        ],
        data: serde_json::json!({ "failureKind": failure_kind }),
    }
}

/// Checker ICMP associado ao cliente do processo atual.
pub struct PingChecker {
    client: PingClient,
}

impl PingChecker {
    #[must_use]
    pub const fn new(client: PingClient) -> Self {
        Self { client }
    }

    /// Cria o checker usando a dependência injetada pelo `AppContext` do Loco.
    pub fn from_context(ctx: &AppContext) -> AppResult<Self> {
        Ok(Self::new(PingClient::from_context(ctx)?))
    }
}

#[async_trait::async_trait]
impl Checker for PingChecker {
    type Config = PingConfig;

    async fn execute(&self, config: Self::Config) -> CheckResult {
        let started_at = Utc::now();
        let host = config.host.clone();
        let ip: IpAddr = match resolve_host(&host, |ip| self.client.for_ip(ip).is_some()).await {
            Ok(ip) => ip,
            Err(error) => return check_result_from_lookup_error(started_at, &host, error),
        };
        let count = config.packet_count.clamp(1, 20);
        if self.client.for_ip(ip).is_none() {
            return failed_result(started_at, &host, "socket ICMPv6 indisponível".into());
        }
        let per_packet_timeout_ms =
            (config.timeout_ms / u64::from(count)).clamp(200, config.timeout_ms.max(200));
        let options = IcmpProbeOptions {
            count: usize::from(count),
            timeout: Duration::from_millis(per_packet_timeout_ms),
            payload_size: config.packet_size.clamp(1, 65_507),
        };
        let cancel = CancellationToken::new();
        let probe = probe_icmp_with_client(&self.client, ip, &options, &cancel).await;
        let latencies: Vec<Duration> = probe
            .rtts
            .into_iter()
            .flatten()
            .filter(|ms| ms.is_finite() && *ms >= 0.0)
            .map(|ms| Duration::from_secs_f64(ms / 1_000.0))
            .collect();

        let mut result = summarize(started_at, Utc::now(), &host, count, &latencies);
        if let Some(data) = result.data.as_object_mut() {
            data.insert("resolvedIp".into(), serde_json::json!(ip.to_string()));
        }
        result
    }
}

/// Converte as respostas recebidas na observação que o resto do sistema lê.
///
/// Separado do `execute` porque é aqui que mora a regra da matriz de paridade
/// #1 — perda parcial é `warning`, perda total é `down` — e a única forma de
/// provar isso de forma determinística é sem socket ICMP no meio: um teste que
/// dependesse da rede do executor mediria o ambiente, não a regra.
#[must_use]
pub fn summarize(
    started_at: chrono::DateTime<Utc>,
    finished_at: chrono::DateTime<Utc>,
    host: &str,
    sent: u16,
    latencies: &[Duration],
) -> CheckResult {
    let sent = sent.max(1);
    let received = latencies.len();
    let packet_loss = 100.0 * (f64::from(sent) - received as f64) / f64::from(sent);
    let latency_ms = if latencies.is_empty() {
        0.0
    } else {
        latencies.iter().copied().map(duration_to_ms).sum::<f64>() / received as f64
    };
    let status = if latencies.is_empty() {
        MonitorStatus::Down
    } else if packet_loss > 0.0 {
        MonitorStatus::Warning
    } else {
        MonitorStatus::Up
    };
    let message = if status == MonitorStatus::Down {
        format!("Host {host} inacessível (100% perda de pacotes)")
    } else {
        format!("Ping para {host} finalizado em {latency_ms:.1}ms ({packet_loss:.0}% perda)")
    };
    CheckResult {
        success: status != MonitorStatus::Down,
        status,
        started_at,
        finished_at,
        duration_ms: (finished_at - started_at).num_milliseconds().max(0),
        message: Some(message),
        metrics: vec![
            CheckMetric {
                name: "latency".into(),
                value: latency_ms,
                unit: "ms".into(),
            },
            CheckMetric {
                name: "packet_loss".into(),
                value: packet_loss,
                unit: "%".into(),
            },
        ],
        data: if status == MonitorStatus::Down {
            serde_json::json!({ "failureKind": "icmp_no_reply" })
        } else {
            serde_json::json!({})
        },
    }
}

/// Sem socket não há medição: `unknown`, e não a queda do alvo.
fn failed_result(started_at: chrono::DateTime<Utc>, host: &str, error: String) -> CheckResult {
    let finished_at = Utc::now();
    CheckResult {
        success: false,
        status: MonitorStatus::Unknown,
        duration_ms: (finished_at - started_at).num_milliseconds().max(0),
        started_at,
        finished_at,
        message: Some(format!("Falha ao executar ping em {host}: {error}")),
        metrics: vec![
            CheckMetric {
                name: "latency".into(),
                value: 0.0,
                unit: "ms".into(),
            },
            CheckMetric {
                name: "packet_loss".into(),
                value: 100.0,
                unit: "%".into(),
            },
        ],
        data: serde_json::json!({ "failureKind": "icmp_socket_error" }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn medida(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    fn resumo(sent: u16, latencies: &[Duration]) -> CheckResult {
        let started_at = Utc::now();
        summarize(started_at, started_at, "192.0.2.10", sent, latencies)
    }

    fn metrica(result: &CheckResult, name: &str) -> f64 {
        result
            .metrics
            .iter()
            .find(|metric| metric.name == name)
            .map(|metric| metric.value)
            .expect("métrica presente")
    }

    #[test]
    fn resposta_completa_mede_a_media_e_fica_up() {
        let result = resumo(3, &[medida(10), medida(20), medida(30)]);
        assert_eq!(result.status, MonitorStatus::Up);
        assert!(result.success);
        assert!((metrica(&result, "latency") - 20.0).abs() < 0.001);
        assert!((metrica(&result, "packet_loss") - 0.0).abs() < 0.001);
    }

    #[test]
    fn perda_parcial_e_warning_e_nao_down() {
        // Matriz de paridade #1: o host respondeu, então ele está acessível —
        // rebaixar para `down` abriria alerta de queda num link só degradado.
        let result = resumo(3, &[medida(10), medida(20)]);
        assert_eq!(result.status, MonitorStatus::Warning);
        assert!(result.success);
        assert!((metrica(&result, "packet_loss") - 100.0 / 3.0).abs() < 0.001);
        assert!((metrica(&result, "latency") - 15.0).abs() < 0.001);
    }

    #[test]
    fn perda_total_e_down_com_mensagem_clara() {
        let result = resumo(3, &[]);
        assert_eq!(result.status, MonitorStatus::Down);
        assert!(!result.success);
        assert!((metrica(&result, "packet_loss") - 100.0).abs() < 0.001);
        // Sem resposta a latência é 0, e não uma média de conjunto vazio (NaN).
        assert!((metrica(&result, "latency") - 0.0).abs() < 0.001);
        assert_eq!(
            result.message.as_deref(),
            Some("Host 192.0.2.10 inacessível (100% perda de pacotes)")
        );
    }

    #[test]
    fn a_mensagem_de_sucesso_arredonda_para_duas_casas() {
        let result = resumo(2, &[medida(12), medida(13)]);
        assert_eq!(
            result.message.as_deref(),
            Some("Ping para 192.0.2.10 finalizado em 12.5ms (0% perda)")
        );
        // Perda parcial arredonda o percentual para inteiro, como o `toFixed(0)`.
        assert_eq!(
            resumo(3, &[medida(12), medida(13)]).message.as_deref(),
            Some("Ping para 192.0.2.10 finalizado em 12.5ms (33% perda)")
        );
    }

    #[tokio::test]
    async fn resolve_ip_literal_sem_consultar_dns() {
        assert_eq!(
            resolve_host("192.0.2.10", |_| true).await,
            Ok("192.0.2.10".parse::<IpAddr>().unwrap())
        );
        assert_eq!(
            resolve_host("2001:db8::1", |_| true).await,
            Ok("2001:db8::1".parse::<IpAddr>().unwrap())
        );
    }

    #[test]
    fn sem_ipv6_o_nome_e_pingado_pelo_ipv4() {
        let v6: IpAddr = "2001:db8::1".parse().unwrap();
        let v4: IpAddr = "192.0.2.10".parse().unwrap();
        assert_eq!(pick_address(&[v6, v4], |ip| ip.is_ipv4()), Some(v4));
        assert_eq!(pick_address(&[v6, v4], |_| true), Some(v6));
        assert_eq!(pick_address(&[v6], |ip| ip.is_ipv4()), Some(v6));
        assert_eq!(pick_address(&[], |_| true), None);
    }

    #[test]
    fn falta_de_socket_nao_e_queda_do_alvo() {
        let result = failed_result(Utc::now(), "alvo", "socket ICMPv6 indisponível".into());
        assert_eq!(result.status, MonitorStatus::Unknown);
    }

    #[test]
    fn timeout_de_lookup_gera_resultado_unknown() {
        let started_at = Utc::now();
        let result =
            check_result_from_lookup_error(started_at, "router.local", PingLookupError::Timeout);
        assert_eq!(result.status, MonitorStatus::Unknown);
        assert!(!result.success);
        assert!(result
            .message
            .as_deref()
            .expect("mensagem presente")
            .contains("Tempo esgotado ao resolver router.local"));
        assert_eq!(metrica(&result, "packet_loss"), 100.0);
        assert_eq!(metrica(&result, "latency"), 0.0);
    }

    #[test]
    fn erro_de_dns_gera_resultado_down() {
        let started_at = Utc::now();
        let result = check_result_from_lookup_error(
            started_at,
            "router.local",
            PingLookupError::Dns("NXDOMAIN".into()),
        );
        assert_eq!(result.status, MonitorStatus::Down);
        assert!(!result.success);
        assert!(result
            .message
            .as_deref()
            .expect("mensagem presente")
            .contains("falha na resolução DNS de router.local"));
    }

    #[test]
    fn endereco_vazio_gera_resultado_down() {
        let started_at = Utc::now();
        let result =
            check_result_from_lookup_error(started_at, "router.local", PingLookupError::NoAddress);
        assert_eq!(result.status, MonitorStatus::Down);
        assert!(!result.success);
        assert!(result
            .message
            .as_deref()
            .expect("mensagem presente")
            .contains("nenhum endereço IP foi encontrado"));
    }
}
