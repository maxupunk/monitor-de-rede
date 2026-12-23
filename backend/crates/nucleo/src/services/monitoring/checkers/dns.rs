//! Checker DNS baseado no mesmo serviço wire-format do benchmark.

use chrono::Utc;
use serde::Deserialize;

use crate::services::{
    monitoring::contracts::{CheckMetric, CheckResult, Checker, MonitorStatus},
    network_tools::dns::{
        latency::{
            measure_dns_lookup, DnsLookupOptions, DnsLookupSample, DnsProtocol,
            DEFAULT_DNS_TIMEOUT_MS,
        },
        wire,
    },
};

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DnsConfig {
    #[serde(alias = "hostname")]
    pub domain: String,
    #[serde(default)]
    pub domains: Vec<String>,
    #[serde(default)]
    pub record_type: Option<String>,
    #[serde(default)]
    pub dns_server: Option<String>,
    #[serde(default)]
    pub protocol: Option<String>,
    #[serde(default)]
    pub doh_url: Option<String>,
    #[serde(default = "default_timeout")]
    pub timeout_ms: u64,
    #[serde(default)]
    pub warning_threshold_ms: Option<f64>,
    /// `true` vigia o nome (não existir é queda); `false` vigia só o servidor
    /// (qualquer resposta dele serve). Ver [`DnsConfig::watches_name`].
    #[serde(default)]
    pub expect_name: Option<bool>,
}

impl DnsConfig {
    /// O que este monitor vigia: o nome ou o servidor DNS.
    ///
    /// Sem `expectName`, decide a origem: o provisionamento em lote de
    /// servidores sempre grava `protocol` e consulta um nome qualquer
    /// (`google.com`) só para ver se o servidor responde — um servidor interno,
    /// que não conhece nomes de fora, responde NXDOMAIN e está no ar. O
    /// formulário e a IA não gravam `protocol`, e ali o nome é o alvo.
    fn watches_name(&self) -> bool {
        self.expect_name.unwrap_or(self.protocol.is_none())
    }
}

/// `true` quando o servidor respondeu que o nome não existe (NXDOMAIN).
fn name_does_not_exist(sample: &DnsLookupSample) -> bool {
    sample.success
        && wire::DNS_RCODE_MESSAGES
            .iter()
            .any(|(code, message)| *code == "NXDomain" && *message == sample.message)
}

const fn default_timeout() -> u64 {
    DEFAULT_DNS_TIMEOUT_MS
}

pub struct DnsChecker;
#[async_trait::async_trait]
impl Checker for DnsChecker {
    type Config = DnsConfig;

    async fn execute(&self, config: Self::Config) -> CheckResult {
        let started_at = Utc::now();
        let record_type = match wire::parse_record_type(config.record_type.as_deref()) {
            Ok(value) => value,
            Err(error) => return failed(started_at, error.to_string()),
        };
        let protocol = match DnsProtocol::parse(config.protocol.as_deref()) {
            Ok(value) => value,
            Err(error) => return failed(started_at, error.to_string()),
        };
        let watches_name = config.watches_name();
        let mut domains = vec![config.domain];
        domains.extend(
            config
                .domains
                .into_iter()
                .filter(|domain| !domain.trim().is_empty()),
        );
        domains.truncate(10);
        let mut samples = Vec::with_capacity(domains.len());
        // Série intencional: taxa de sucesso e tempo médio pertencem à mesma
        // janela, sem a concorrência local distorcer o monitor.
        for hostname in domains {
            samples.push(
                measure_dns_lookup(DnsLookupOptions {
                    hostname,
                    record_type,
                    server: config.dns_server.clone(),
                    protocol,
                    doh_url: config.doh_url.clone(),
                    timeout_ms: config.timeout_ms,
                })
                .await,
            );
        }
        let missing: Vec<&str> = samples
            .iter()
            .filter(|sample| watches_name && name_does_not_exist(sample))
            .map(|sample| sample.hostname.as_str())
            .collect();
        let successful: Vec<f64> = samples
            .iter()
            .filter(|sample| !missing.contains(&sample.hostname.as_str()))
            .filter_map(|sample| sample.success.then_some(sample.lookup_time_ms).flatten())
            .collect();
        let total = samples.len().max(1);
        let rate = successful.len() as f64 * 100.0 / total as f64;
        let average = if successful.is_empty() {
            0.0
        } else {
            successful.iter().sum::<f64>() / successful.len() as f64
        };
        let min = successful.iter().copied().reduce(f64::min).unwrap_or(0.0);
        let max = successful.iter().copied().reduce(f64::max).unwrap_or(0.0);
        let threshold = config.warning_threshold_ms.unwrap_or(f64::INFINITY);
        let status = if successful.is_empty() {
            MonitorStatus::Down
        } else if successful.len() < total || average > threshold {
            MonitorStatus::Warning
        } else {
            MonitorStatus::Up
        };
        let finished_at = Utc::now();
        let server = samples
            .first()
            .map(|sample| sample.server.clone())
            .unwrap_or_default();
        let mut message = format!("DNS: {}/{total} consultas responderam", successful.len());
        if !missing.is_empty() {
            message = format!("{message}; não existe no DNS: {}", missing.join(", "));
        }
        CheckResult {
            success: status != MonitorStatus::Down,
            status,
            started_at,
            finished_at,
            duration_ms: (finished_at - started_at).num_milliseconds().max(0),
            message: Some(message),
            metrics: vec![
                CheckMetric {
                    name: "dns_lookup_time".into(),
                    value: average,
                    unit: "ms".into(),
                },
                CheckMetric {
                    name: "resolution_time".into(),
                    value: average,
                    unit: "ms".into(),
                },
                CheckMetric {
                    name: "dns_lookup_time_min".into(),
                    value: min,
                    unit: "ms".into(),
                },
                CheckMetric {
                    name: "dns_lookup_time_max".into(),
                    value: max,
                    unit: "ms".into(),
                },
                CheckMetric {
                    name: "dns_success_rate".into(),
                    value: rate,
                    unit: "%".into(),
                },
            ],
            data: serde_json::json!({ "server": server, "protocol": protocol.as_str(), "avgLookupTimeMs": average, "samples": samples }),
        }
    }
}

fn failed(started_at: chrono::DateTime<Utc>, error: String) -> CheckResult {
    let finished_at = Utc::now();
    CheckResult {
        success: false,
        status: MonitorStatus::Down,
        started_at,
        finished_at,
        duration_ms: (finished_at - started_at).num_milliseconds().max(0),
        message: Some(format!("Falha na consulta DNS: {error}")),
        metrics: vec![],
        data: serde_json::json!({}),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hickory_proto::op::{Message, OpCode, ResponseCode};
    use tokio::net::UdpSocket;

    /// Servidor DNS local que só conhece `existe.test`.
    async fn servidor() -> String {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let address = socket.local_addr().unwrap().to_string();
        tokio::spawn(async move {
            let mut buffer = [0_u8; 1_024];
            while let Ok((read, from)) = socket.recv_from(&mut buffer).await {
                let query = wire::decode_message(&buffer[..read]).unwrap();
                let mut reply = Message::response(query.metadata.id, OpCode::Query);
                if !query.queries[0].name().to_string().starts_with("existe") {
                    reply.metadata.response_code = ResponseCode::NXDomain;
                }
                let _ = socket.send_to(&reply.to_vec().unwrap(), from).await;
            }
        });
        address
    }

    async fn verificar(mut config: serde_json::Value) -> CheckResult {
        config["dnsServer"] = servidor().await.into();
        config["timeoutMs"] = 2_000.into();
        DnsChecker
            .execute(serde_json::from_value(config).unwrap())
            .await
    }

    #[tokio::test]
    async fn nome_que_nao_existe_e_queda_do_monitor_do_nome() {
        let existe = verificar(serde_json::json!({ "domain": "existe.test" })).await;
        assert_eq!(existe.status, MonitorStatus::Up);

        let sumiu = verificar(serde_json::json!({ "domain": "sumiu.test" })).await;
        assert_eq!(sumiu.status, MonitorStatus::Down);
        assert!(sumiu.message.unwrap().contains("sumiu.test"));

        let um_deles = verificar(serde_json::json!({
            "domain": "existe.test", "domains": ["sumiu.test"]
        }))
        .await;
        assert_eq!(um_deles.status, MonitorStatus::Warning);
    }

    #[tokio::test]
    async fn quem_vigia_o_servidor_aceita_qualquer_resposta_dele() {
        // O que o provisionamento em lote grava.
        let lote = serde_json::json!({
            "domain": "sumiu.test", "recordType": "A", "protocol": "udp"
        });
        assert_eq!(verificar(lote).await.status, MonitorStatus::Up);
    }
}
