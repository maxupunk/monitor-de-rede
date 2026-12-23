//! Medições DNS. Falha de rede vira amostra `success: false`, nunca erro que
//! derrube um checker ou interrompa o benchmark inteiro.

use std::{
    sync::OnceLock,
    time::{Duration, Instant},
};

use hickory_proto::{
    op::{Message, OpCode, ResponseCode},
    rr::RecordType,
};
use serde::Serialize;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpStream, UdpSocket},
};

use crate::services::{
    network_tools::{dns::wire, icmp_probe::duration_to_ms},
    shared::errors::{AppError, AppResult},
};

static DOH_HTTP_CLIENT: OnceLock<reqwest::Client> = OnceLock::new();

fn doh_http_client() -> AppResult<&'static reqwest::Client> {
    if let Some(client) = DOH_HTTP_CLIENT.get() {
        return Ok(client);
    }
    let built = reqwest::Client::builder().build().map_err(internal)?;
    Ok(DOH_HTTP_CLIENT.get_or_init(|| built))
}

pub const DEFAULT_DNS_PORT: u16 = 53;
pub const DEFAULT_DNS_TIMEOUT_MS: u64 = 3_000;
pub const DEFAULT_BENCHMARK_HOSTNAMES: [&str; 3] = ["google.com", "cloudflare.com", "globo.com"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DnsProtocol {
    Udp,
    Tcp,
    Doh,
    System,
}

impl DnsProtocol {
    pub fn parse(value: Option<&str>) -> AppResult<Self> {
        match value.unwrap_or("udp").trim().to_ascii_lowercase().as_str() {
            "udp" => Ok(Self::Udp),
            "tcp" => Ok(Self::Tcp),
            "doh" => Ok(Self::Doh),
            "system" => Ok(Self::System),
            _ => Err(AppError::validation("Protocolo DNS inválido")),
        }
    }
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Udp => "udp",
            Self::Tcp => "tcp",
            Self::Doh => "doh",
            Self::System => "system",
        }
    }
}

#[derive(Debug, Clone)]
pub struct DnsLookupOptions {
    pub hostname: String,
    pub record_type: RecordType,
    pub server: Option<String>,
    pub protocol: DnsProtocol,
    pub doh_url: Option<String>,
    pub timeout_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DnsLookupSample {
    pub hostname: String,
    pub record_type: String,
    pub protocol: String,
    pub server: String,
    pub success: bool,
    pub lookup_time_ms: Option<f64>,
    pub answers: Vec<wire::DnsAnswer>,
    pub truncated: bool,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct DnsServerTarget {
    pub server: String,
    pub label: Option<String>,
    pub protocol: DnsProtocol,
}

#[derive(Debug, Clone)]
pub struct DnsBenchmarkOptions {
    pub servers: Vec<DnsServerTarget>,
    pub hostnames: Vec<String>,
    pub record_type: RecordType,
    pub timeout_ms: u64,
    pub rounds: u8,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DnsServerRanking {
    pub server: String,
    pub label: String,
    pub protocol: String,
    pub avg_lookup_time_ms: Option<f64>,
    pub min_lookup_time_ms: Option<f64>,
    pub max_lookup_time_ms: Option<f64>,
    pub median_lookup_time_ms: Option<f64>,
    pub success_rate: f64,
    pub total_queries: usize,
    pub failed_queries: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

pub const DEFAULT_DNS_SERVERS: &[(&str, &str)] = &[
    ("Cloudflare", "1.1.1.1"),
    ("Google", "8.8.8.8"),
    ("Quad9", "9.9.9.9"),
    ("OpenDNS", "208.67.222.222"),
    ("AdGuard", "94.140.14.14"),
];

/// Separa host e porta sem destruir IPv6 entre colchetes.
pub fn parse_server_address(raw: &str) -> AppResult<(String, u16)> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err(AppError::validation("Informe o endereço do servidor DNS"));
    }
    if let Some(rest) = raw.strip_prefix('[') {
        let Some(end) = rest.find(']') else {
            return Err(AppError::validation("Endereço IPv6 DNS inválido"));
        };
        let host = &rest[..end];
        let suffix = &rest[end + 1..];
        let port = if suffix.is_empty() {
            DEFAULT_DNS_PORT
        } else if let Some(port) = suffix.strip_prefix(':') {
            parse_port(port)?
        } else {
            return Err(AppError::validation("Endereço IPv6 DNS inválido"));
        };
        return Ok((host.to_string(), port));
    }
    // Um único ':' é host:port; mais de um é IPv6 sem colchetes.
    if raw.matches(':').count() == 1 {
        if let Some((host, port)) = raw.rsplit_once(':') {
            // Porta ruim é erro aqui: tratada como parte do nome, viraria uma
            // falha de resolução que não diz o que corrigir.
            return Ok((host.to_string(), parse_port(port)?));
        }
    }
    Ok((raw.to_string(), DEFAULT_DNS_PORT))
}
fn parse_port(raw: &str) -> AppResult<u16> {
    raw.parse::<u16>()
        .ok()
        .filter(|port| *port > 0)
        .ok_or_else(|| AppError::validation("Porta DNS inválida"))
}

pub async fn measure_dns_lookup(options: DnsLookupOptions) -> DnsLookupSample {
    let server = effective_server(&options);
    let record_name = wire::record_type_name(options.record_type).to_string();
    let result = async {
        let query = wire::encode_query(&options.hostname, options.record_type)?;
        let timeout = Duration::from_millis(options.timeout_ms.clamp(200, 15_000));
        let (elapsed, message) = match options.protocol {
            DnsProtocol::Udp => udp_with_tcp_fallback(&server, &query, timeout).await?,
            DnsProtocol::Tcp => tcp(&server, &query, timeout).await?,
            DnsProtocol::Doh => doh(&server, &query, timeout).await?,
            DnsProtocol::System => system_lookup(&options.hostname, timeout).await?,
        };
        Ok::<_, AppError>((elapsed, message))
    }
    .await;
    match result {
        Ok((elapsed, message)) => {
            // NXDOMAIN é resposta: o servidor sabe que o nome não existe. Os
            // demais códigos dizem que ele não respondeu à pergunta.
            let failed_rcode = !matches!(
                message.metadata.response_code,
                ResponseCode::NoError | ResponseCode::NXDomain
            );
            let response_msg = wire::response_message(&message);
            DnsLookupSample {
                hostname: options.hostname,
                record_type: record_name,
                protocol: options.protocol.as_str().into(),
                server,
                success: !failed_rcode,
                lookup_time_ms: Some(duration_to_ms(elapsed)),
                answers: wire::answers(&message),
                truncated: message.metadata.truncation,
                message: response_msg.clone(),
                error: failed_rcode.then_some(response_msg),
            }
        }
        Err(error) => DnsLookupSample {
            hostname: options.hostname,
            record_type: record_name,
            protocol: options.protocol.as_str().into(),
            server,
            success: false,
            lookup_time_ms: None,
            answers: vec![],
            truncated: false,
            message: "Falha na resolução DNS".into(),
            error: Some(error.to_string()),
        },
    }
}

fn effective_server(options: &DnsLookupOptions) -> String {
    match options.protocol {
        DnsProtocol::Doh => options
            .doh_url
            .clone()
            .or_else(|| options.server.clone())
            .unwrap_or_else(|| "https://cloudflare-dns.com/dns-query".into()),
        DnsProtocol::System => "sistema".into(),
        _ => options.server.clone().unwrap_or_else(|| "1.1.1.1".into()),
    }
}

async fn udp(server: &str, query: &[u8], timeout: Duration) -> AppResult<(Duration, Message)> {
    let (host, port) = parse_server_address(server)?;
    tokio::time::timeout(timeout, async {
        let target = tokio::net::lookup_host((host.as_str(), port))
            .await
            .map_err(internal)?
            .next()
            .ok_or_else(|| AppError::BusinessRule("Servidor DNS sem endereço resolvível".into()))?;
        let bind_addr = if target.is_ipv6() {
            "[::]:0"
        } else {
            "0.0.0.0:0"
        };
        let socket = UdpSocket::bind(bind_addr).await.map_err(internal)?;
        socket.connect(target).await.map_err(internal)?;
        let started = Instant::now();
        socket.send(query).await.map_err(internal)?;
        let mut buffer = [0_u8; 4_096];
        let read = socket.recv(&mut buffer).await.map_err(internal)?;
        let message = wire::decode_message(&buffer[..read])?;
        Ok((started.elapsed(), message))
    })
    .await
    .map_err(|_| AppError::BusinessRule("Tempo esgotado na consulta DNS".into()))?
}
/// Resposta que não coube no datagrama (bit TC) é refeita por TCP, como manda
/// a RFC 7766. O tempo é o das duas consultas: é o que o cliente espera. Se o
/// TCP não passar, vale a resposta cortada, que segue marcada como `truncated`.
async fn udp_with_tcp_fallback(
    server: &str,
    query: &[u8],
    timeout: Duration,
) -> AppResult<(Duration, Message)> {
    let (elapsed, message) = udp(server, query, timeout).await?;
    if !message.metadata.truncation {
        return Ok((elapsed, message));
    }
    match tcp(server, query, timeout).await {
        Ok((more, full)) => Ok((elapsed + more, full)),
        Err(error) => {
            tracing::debug!(%error, server, "resposta DNS truncada e TCP indisponível");
            Ok((elapsed, message))
        }
    }
}
async fn tcp(server: &str, query: &[u8], timeout: Duration) -> AppResult<(Duration, Message)> {
    let (host, port) = parse_server_address(server)?;
    let mut stream = tokio::time::timeout(timeout, TcpStream::connect((host.as_str(), port)))
        .await
        .map_err(|_| AppError::BusinessRule("Tempo esgotado ao conectar no DNS".into()))?
        .map_err(internal)?;
    let length = u16::try_from(query.len())
        .map_err(|_| AppError::validation("Consulta DNS muito grande"))?;
    let started = Instant::now();
    tokio::time::timeout(timeout, async {
        stream
            .write_all(&length.to_be_bytes())
            .await
            .map_err(internal)?;
        stream.write_all(query).await.map_err(internal)?;
        let mut prefix = [0_u8; 2];
        stream.read_exact(&mut prefix).await.map_err(internal)?;
        let mut body = vec![0; usize::from(u16::from_be_bytes(prefix))];
        stream.read_exact(&mut body).await.map_err(internal)?;
        wire::decode_message(&body)
    })
    .await
    .map_err(|_| AppError::BusinessRule("Tempo esgotado na consulta DNS".into()))?
    .map(|message| (started.elapsed(), message))
}
async fn doh(url: &str, query: &[u8], timeout: Duration) -> AppResult<(Duration, Message)> {
    if !url.starts_with("https://") {
        return Err(AppError::validation(
            "O endpoint DoH precisa começar com https://",
        ));
    }
    let client = doh_http_client()?;
    let started = Instant::now();
    let response = client
        .post(url)
        .timeout(timeout)
        .header("content-type", "application/dns-message")
        .header("accept", "application/dns-message")
        .body(query.to_vec())
        .send()
        .await
        .map_err(internal)?
        .error_for_status()
        .map_err(internal)?
        .bytes()
        .await
        .map_err(internal)?;
    wire::decode_message(&response).map(|message| (started.elapsed(), message))
}
async fn system_lookup(hostname: &str, timeout: Duration) -> AppResult<(Duration, Message)> {
    // Sem fornecedor específico, o sistema só é usado em lookup avulso. Criamos
    // resposta vazia válida: a métrica e o sucesso continuam precisos.
    let started = Instant::now();
    let mut addresses = tokio::time::timeout(timeout, tokio::net::lookup_host((hostname, 0)))
        .await
        .map_err(|_| AppError::BusinessRule("Tempo esgotado na consulta DNS".into()))?
        .map_err(internal)?;
    addresses
        .next()
        .ok_or_else(|| AppError::BusinessRule("Hostname DNS sem endereço".into()))?;
    Ok((started.elapsed(), Message::response(0, OpCode::Query)))
}
fn internal(error: impl std::fmt::Display) -> AppError {
    AppError::Internal(anyhow::anyhow!(error.to_string()))
}

pub async fn benchmark_dns_servers(options: DnsBenchmarkOptions) -> Vec<DnsServerRanking> {
    let mut ranking = Vec::with_capacity(options.servers.len());
    // Serial por desenho: cada resolvedor recebe a mesma carga em sequência.
    for target in options.servers {
        let mut values = Vec::new();
        let mut errors = Vec::new();
        let mut total = 0;
        for _ in 0..options.rounds.clamp(1, 5) {
            for hostname in &options.hostnames {
                total += 1;
                let sample = measure_dns_lookup(DnsLookupOptions {
                    hostname: hostname.clone(),
                    record_type: options.record_type,
                    server: Some(target.server.clone()),
                    protocol: target.protocol,
                    doh_url: (target.protocol == DnsProtocol::Doh).then(|| target.server.clone()),
                    timeout_ms: options.timeout_ms,
                })
                .await;
                if let Some(value) = sample.lookup_time_ms.filter(|_| sample.success) {
                    values.push(value);
                } else if let Some(error) = sample.error {
                    errors.push(error);
                }
            }
        }
        values.sort_by(f64::total_cmp);
        let count = values.len();
        let median = count.checked_sub(1).map(|_| {
            if count % 2 == 0 {
                (values[count / 2 - 1] + values[count / 2]) / 2.0
            } else {
                values[count / 2]
            }
        });
        ranking.push(DnsServerRanking {
            server: target.server.clone(),
            label: target.label.unwrap_or(target.server),
            protocol: target.protocol.as_str().into(),
            avg_lookup_time_ms: (!values.is_empty())
                .then(|| round_value(values.iter().sum::<f64>() / count as f64)),
            min_lookup_time_ms: values.first().copied(),
            max_lookup_time_ms: values.last().copied(),
            median_lookup_time_ms: median.map(round_value),
            success_rate: if total == 0 {
                0.0
            } else {
                round_value(count as f64 / total as f64)
            },
            total_queries: total,
            failed_queries: total - count,
            error: errors.into_iter().next(),
        });
    }
    sort_by_latency(ranking)
}
fn round_value(value: f64) -> f64 {
    (value * 1_000.0).round() / 1_000.0
}
pub fn sort_by_latency(mut values: Vec<DnsServerRanking>) -> Vec<DnsServerRanking> {
    values.sort_by(|a, b| match (a.avg_lookup_time_ms, b.avg_lookup_time_ms) {
        (Some(left), Some(right)) => left.total_cmp(&right),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => a.label.cmp(&b.label),
    });
    values
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserva_ipv6_entre_colchetes() {
        assert_eq!(
            parse_server_address("[2606:4700:4700::1111]:5353").unwrap(),
            ("2606:4700:4700::1111".into(), 5353)
        );
        assert_eq!(
            parse_server_address("2001:db8::1").unwrap(),
            ("2001:db8::1".into(), 53)
        );
    }

    #[test]
    fn porta_invalida_e_dita_e_nao_vira_nome() {
        assert!(matches!(
            parse_server_address("1.1.1.1:99999"),
            Err(AppError::Validation(_))
        ));
        assert_eq!(
            parse_server_address("dns.local:5353").unwrap(),
            ("dns.local".into(), 5353)
        );
    }

    /// Responde à consulta com o código e o bit TC pedidos; `answers` são
    /// registros A.
    fn reply(query: &[u8], code: ResponseCode, truncated: bool, answers: u8) -> Vec<u8> {
        use hickory_proto::rr::{rdata::A, RData, Record};
        let query = wire::decode_message(query).unwrap();
        let mut message = Message::response(query.metadata.id, OpCode::Query);
        message.metadata.response_code = code;
        message.metadata.truncation = truncated;
        let name = query.queries[0].name().clone();
        message.add_query(query.queries[0].clone());
        for last in 1..=answers {
            message.add_answer(Record::from_rdata(
                name.clone(),
                60,
                RData::A(A::new(192, 0, 2, last)),
            ));
        }
        message.to_vec().unwrap()
    }

    async fn lookup(port: u16) -> DnsLookupSample {
        measure_dns_lookup(DnsLookupOptions {
            hostname: "exemplo.test".into(),
            record_type: RecordType::A,
            server: Some(format!("127.0.0.1:{port}")),
            protocol: DnsProtocol::Udp,
            doh_url: None,
            timeout_ms: 2_000,
        })
        .await
    }

    /// Um servidor UDP que devolve sempre a mesma resposta.
    async fn udp_server(code: ResponseCode, truncated: bool, answers: u8) -> u16 {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let port = socket.local_addr().unwrap().port();
        tokio::spawn(async move {
            let mut buf = [0_u8; 1_024];
            while let Ok((read, from)) = socket.recv_from(&mut buf).await {
                let message = reply(&buf[..read], code, truncated, answers);
                let _ = socket.send_to(&message, from).await;
            }
        });
        port
    }

    #[tokio::test]
    async fn resposta_truncada_e_refeita_por_tcp() {
        // Sem TCP do outro lado, vale a cortada — e ela se declara cortada.
        let cut = lookup(udp_server(ResponseCode::NoError, true, 0).await).await;
        assert!(cut.truncated && cut.answers.is_empty());

        // A porta sorteada para o UDP pode estar tomada ou reservada no TCP.
        let (port, listener) = loop {
            let port = udp_server(ResponseCode::NoError, true, 0).await;
            if let Ok(listener) = tokio::net::TcpListener::bind(("127.0.0.1", port)).await {
                break (port, listener);
            }
        };
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let size = stream.read_u16().await.unwrap();
            let mut query = vec![0; usize::from(size)];
            stream.read_exact(&mut query).await.unwrap();
            let message = reply(&query, ResponseCode::NoError, false, 40);
            stream
                .write_u16(u16::try_from(message.len()).unwrap())
                .await
                .unwrap();
            stream.write_all(&message).await.unwrap();
        });
        let full = lookup(port).await;
        assert!(full.success && !full.truncated, "{full:?}");
        assert_eq!(full.answers.len(), 40);
    }

    #[tokio::test]
    async fn servidor_que_nao_atende_a_consulta_nao_conta_como_sucesso() {
        let missing = lookup(udp_server(ResponseCode::NXDomain, false, 0).await).await;
        assert!(missing.success, "NXDOMAIN é resposta");
        assert_eq!(missing.message, "Nome de domínio não encontrado");
        for code in [ResponseCode::NotImp, ResponseCode::NotAuth] {
            let refused = lookup(udp_server(code, false, 0).await).await;
            assert!(!refused.success, "{code:?}");
            assert!(refused.error.is_some());
        }
    }

    #[test]
    fn ordena_latencia_nula_no_fim() {
        let values = vec![
            DnsServerRanking {
                server: "b".into(),
                label: "b".into(),
                protocol: "udp".into(),
                avg_lookup_time_ms: None,
                min_lookup_time_ms: None,
                max_lookup_time_ms: None,
                median_lookup_time_ms: None,
                success_rate: 0.0,
                total_queries: 1,
                failed_queries: 1,
                error: None,
            },
            DnsServerRanking {
                server: "a".into(),
                label: "a".into(),
                protocol: "udp".into(),
                avg_lookup_time_ms: Some(2.0),
                min_lookup_time_ms: Some(2.0),
                max_lookup_time_ms: Some(2.0),
                median_lookup_time_ms: Some(2.0),
                success_rate: 1.0,
                total_queries: 1,
                failed_queries: 0,
                error: None,
            },
        ];
        assert_eq!(sort_by_latency(values)[0].server, "a");
    }
}
