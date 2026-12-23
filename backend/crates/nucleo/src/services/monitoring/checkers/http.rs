//! Checker HTTP com timeout e política explícita de códigos aceitos.

use std::{collections::BTreeMap, sync::OnceLock, time::Duration};

use chrono::Utc;
use reqwest::{Client, Method};
use serde::Deserialize;

use crate::services::monitoring::contracts::{CheckMetric, CheckResult, Checker, MonitorStatus};

/// Configuração serializável de uma verificação HTTP/HTTPS.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HttpConfig {
    pub url: String,
    #[serde(default = "default_method")]
    pub method: String,
    /// Lista explícita de códigos aceitos.
    #[serde(default)]
    pub accepted_status_codes: Option<Vec<u16>>,
    /// O código esperado que o formulário do monitor grava.
    #[serde(default)]
    pub expected_status: Option<u16>,
    #[serde(default = "default_validate_certificate")]
    pub validate_certificate: bool,
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
}

fn default_method() -> String {
    "GET".into()
}
const DEFAULT_CODES: [u16; 6] = [200, 201, 202, 204, 301, 302];
const fn default_validate_certificate() -> bool {
    true
}
const fn default_timeout_ms() -> u64 {
    10_000
}

impl HttpConfig {
    /// Os códigos que contam como sucesso.
    ///
    /// O 200 é o valor de fábrica do formulário e quer dizer "sucesso", então
    /// mantém a lista padrão; qualquer outro código foi uma escolha e vale
    /// sozinho (um 401 esperado não aceita um 200, que seria a porta aberta).
    fn accepted_codes(&self) -> Vec<u16> {
        match (&self.accepted_status_codes, self.expected_status) {
            (Some(codes), expected) => codes.iter().copied().chain(expected).collect(),
            (None, Some(code)) if code != 200 => vec![code],
            (None, _) => DEFAULT_CODES.to_vec(),
        }
    }
}

/// Um cliente por combinação de validação do certificado e redirecionamento.
static CLIENTS: [OnceLock<Result<Client, reqwest::Error>>; 4] = [const { OnceLock::new() }; 4];

fn client(
    validate_certificate: bool,
    follow_redirects: bool,
) -> &'static Result<Client, reqwest::Error> {
    let slot = usize::from(validate_certificate) + 2 * usize::from(follow_redirects);
    CLIENTS[slot].get_or_init(|| {
        let mut builder = Client::builder()
            .danger_accept_invalid_certs(!validate_certificate)
            // Cada checagem abre a sua conexão: reaproveitar a anterior
            // esconderia o DNS que mudou, o certificado que venceu e o
            // servidor que parou de aceitar conexões novas.
            .pool_max_idle_per_host(0);
        if !follow_redirects {
            builder = builder.redirect(reqwest::redirect::Policy::none());
        }
        builder.build()
    })
}

/// O erro com as causas: o texto do `reqwest` sozinho ("error sending
/// request") não diz se foi DNS, certificado ou conexão recusada.
fn describe(error: &reqwest::Error) -> String {
    let error = error as &dyn std::error::Error;
    let mut message = error.to_string();
    let mut cause = error.source();
    while let Some(current) = cause {
        let text = current.to_string();
        if !message.contains(&text) {
            message = format!("{message}: {text}");
        }
        cause = current.source();
    }
    message
}

/// Implementação HTTP baseada em `reqwest` com TLS Rustls.
pub struct HttpChecker;

#[async_trait::async_trait]
impl Checker for HttpChecker {
    type Config = HttpConfig;

    async fn execute(&self, config: Self::Config) -> CheckResult {
        let started_at = Utc::now();
        let method_upper = config.method.trim().to_ascii_uppercase();
        let method = Method::from_bytes(method_upper.as_bytes()).unwrap_or(Method::GET);
        let accepted_codes = config.accepted_codes();
        // Quem espera só redirecionamento quer ver o 3xx, não o destino dele.
        let follow_redirects = !accepted_codes.iter().all(|code| (300..400).contains(code));
        let client = match client(config.validate_certificate, follow_redirects) {
            Ok(client) => client.clone(),
            Err(error) => {
                return failed_result(started_at, &config, method.as_str(), error.to_string())
            }
        };
        let response = client
            .request(method.clone(), &config.url)
            .timeout(Duration::from_millis(config.timeout_ms.max(1)))
            .headers(
                config
                    .headers
                    .iter()
                    .filter_map(|(key, value)| {
                        let name = reqwest::header::HeaderName::try_from(key.as_str()).ok()?;
                        let value = reqwest::header::HeaderValue::try_from(value).ok()?;
                        Some((name, value))
                    })
                    .collect(),
            )
            .send()
            .await;
        let finished_at = Utc::now();
        let duration_ms = (finished_at - started_at).num_milliseconds().max(0);
        match response {
            Ok(response) => {
                let status_code = response.status().as_u16();
                let status_text = response
                    .status()
                    .canonical_reason()
                    .unwrap_or("")
                    .to_string();
                let accepted = accepted_codes.contains(&status_code);
                CheckResult {
                    success: accepted,
                    status: if accepted {
                        MonitorStatus::Up
                    } else {
                        MonitorStatus::Warning
                    },
                    started_at,
                    finished_at,
                    duration_ms,
                    message: Some(format!(
                        "HTTP {} {} respondeu com código {} em {}ms",
                        method, config.url, status_code, duration_ms
                    )),
                    metrics: vec![
                        CheckMetric {
                            name: "response_time".into(),
                            value: duration_ms as f64,
                            unit: "ms".into(),
                        },
                        CheckMetric {
                            name: "status_code".into(),
                            value: f64::from(status_code),
                            unit: "code".into(),
                        },
                    ],
                    data: serde_json::json!({ "statusCode": status_code, "statusText": status_text }),
                }
            }
            Err(error) => failed_result(started_at, &config, method.as_str(), describe(&error)),
        }
    }
}

fn failed_result(
    started_at: chrono::DateTime<Utc>,
    config: &HttpConfig,
    method: &str,
    error: String,
) -> CheckResult {
    let finished_at = Utc::now();
    let duration_ms = (finished_at - started_at).num_milliseconds().max(0);
    CheckResult {
        success: false,
        status: MonitorStatus::Down,
        started_at,
        finished_at,
        duration_ms,
        message: Some(format!(
            "Falha na requisição HTTP {method} para {}: {error}",
            config.url
        )),
        metrics: vec![CheckMetric {
            name: "response_time".into(),
            value: duration_ms as f64,
            unit: "ms".into(),
        }],
        data: serde_json::json!({}),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serial_test::serial;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn clientes_http_sao_cacheados() {
        assert!(std::ptr::eq(client(true, true), client(true, true)));
        assert!(!std::ptr::eq(client(true, true), client(false, true)));
        assert!(!std::ptr::eq(client(true, true), client(true, false)));
    }

    async fn verificar(status_line: &str, extra: serde_json::Value) -> CheckResult {
        let mut config = serde_json::json!({
            "url": spawn_local_server(status_line, "x").await, "timeoutMs": 1_000
        });
        config
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        HttpChecker
            .execute(serde_json::from_value(config).unwrap())
            .await
    }

    #[tokio::test]
    async fn o_codigo_esperado_do_formulario_e_respeitado() {
        let esperado = |code: u16| serde_json::json!({ "expectedStatus": code });
        let nao_autorizado = "HTTP/1.1 401 Unauthorized";
        assert_eq!(
            verificar(nao_autorizado, esperado(401)).await.status,
            MonitorStatus::Up
        );
        assert_eq!(
            verificar("HTTP/1.1 200 OK", esperado(401)).await.status,
            MonitorStatus::Warning
        );
        assert_eq!(
            verificar(nao_autorizado, esperado(200)).await.status,
            MonitorStatus::Warning
        );
        // O 200 de fábrica continua aceitando os outros sucessos.
        assert_eq!(
            verificar("HTTP/1.1 204 No Content", esperado(200))
                .await
                .status,
            MonitorStatus::Up
        );
    }

    #[tokio::test]
    async fn redirecionamento_esperado_nao_e_seguido() {
        let redireciona = "HTTP/1.1 301 Moved Permanently\r\nLocation: http://127.0.0.1:1/";
        let result = verificar(redireciona, serde_json::json!({ "expectedStatus": 301 })).await;
        assert_eq!(result.status, MonitorStatus::Up, "{:?}", result.message);
        let seguido = verificar(redireciona, serde_json::json!({})).await;
        assert_eq!(seguido.status, MonitorStatus::Down);
    }

    #[tokio::test]
    async fn a_falha_diz_a_causa() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let config = serde_json::json!({ "url": format!("http://{addr}/"), "timeoutMs": 3_000 });
        let result = HttpChecker
            .execute(serde_json::from_value(config).unwrap())
            .await;
        let message = result.message.unwrap();
        assert!(message.contains("tcp connect error"), "{message}");
    }

    #[tokio::test]
    #[serial]
    async fn http_200_eh_marcado_como_up() {
        let url = spawn_local_server("HTTP/1.1 200 OK", "OK").await;
        let config = HttpConfig {
            url,
            method: "GET".into(),
            accepted_status_codes: Some(vec![200]),
            expected_status: None,
            validate_certificate: true,
            timeout_ms: 1_000,
            headers: BTreeMap::new(),
        };
        let result = tokio::time::timeout(Duration::from_secs(5), HttpChecker.execute(config))
            .await
            .expect("timeout no teste");
        assert!(result.success);
        assert_eq!(result.status, MonitorStatus::Up);
        let status_metric = result
            .metrics
            .iter()
            .find(|metric| metric.name == "status_code");
        assert_eq!(status_metric.map(|metric| metric.value), Some(200.0));
    }

    #[tokio::test]
    #[serial]
    async fn http_404_eh_marcado_como_warning() {
        let url = spawn_local_server("HTTP/1.1 404 Not Found", "Not Found").await;
        let config = HttpConfig {
            url,
            method: "GET".into(),
            accepted_status_codes: Some(vec![200]),
            expected_status: None,
            validate_certificate: true,
            timeout_ms: 1_000,
            headers: BTreeMap::new(),
        };
        let result = tokio::time::timeout(Duration::from_secs(5), HttpChecker.execute(config))
            .await
            .expect("timeout no teste");
        assert!(!result.success);
        assert_eq!(result.status, MonitorStatus::Warning);
        let status_metric = result
            .metrics
            .iter()
            .find(|metric| metric.name == "status_code");
        assert_eq!(status_metric.map(|metric| metric.value), Some(404.0));
    }

    async fn spawn_local_server(status_line: &str, body: &str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let status = status_line.to_string();
        let body = body.to_string();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 1024];
            let _ = socket.read(&mut buf).await.unwrap();
            let response = format!(
                "{status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        });
        format!("http://{}:{}", addr.ip(), addr.port())
    }
}
