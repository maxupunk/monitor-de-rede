//! Serviço de Teste de Velocidade WAN e LAN.
//!
//! Mede Ping, Jitter, Download e Upload via CDN da Cloudflare Speedtest
//! de forma assíncrona com streaming contínuo de progresso.

use std::{
    sync::OnceLock,
    time::{Duration, Instant},
};

use axum::body::Bytes;
use chrono::Utc;
use futures::StreamExt;
use reqwest::Client;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::{
    dtos::diagnostics::{SpeedTestProgress, SpeedTestResult},
    services::network_tools::icmp_probe::{duration_to_ms, round_two},
};

/// Quanto cada sentido mede, no máximo. Num link lento o pacote inteiro não
/// desce no prazo do cliente HTTP; a média do que passou na janela é a medida —
/// falhar ali seria esconder justamente a internet lenta.
const MEASURE_WINDOW: Duration = Duration::from_secs(15);
const CLIENT_TIMEOUT: Duration = Duration::from_secs(25);
static SPEEDTEST_HTTP_CLIENT: OnceLock<Client> = OnceLock::new();

fn shared_http_client() -> Result<&'static Client, reqwest::Error> {
    if let Some(client) = SPEEDTEST_HTTP_CLIENT.get() {
        return Ok(client);
    }
    let mut default_headers = reqwest::header::HeaderMap::new();
    default_headers.insert(
        reqwest::header::USER_AGENT,
        reqwest::header::HeaderValue::from_static(
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36",
        ),
    );
    default_headers.insert(
        reqwest::header::REFERER,
        reqwest::header::HeaderValue::from_static("https://speed.cloudflare.com/"),
    );
    default_headers.insert(
        reqwest::header::ORIGIN,
        reqwest::header::HeaderValue::from_static("https://speed.cloudflare.com"),
    );
    let built = Client::builder()
        .default_headers(default_headers)
        .timeout(CLIENT_TIMEOUT)
        .build()?;
    Ok(SPEEDTEST_HTTP_CLIENT.get_or_init(|| built))
}

/// Onde medir e por quanto tempo. Os testes apontam para o loopback.
struct SpeedTestTarget {
    base: String,
    trace_url: String,
    window: Duration,
}

impl Default for SpeedTestTarget {
    fn default() -> Self {
        Self {
            base: "https://speed.cloudflare.com".into(),
            trace_url: "https://1.1.1.1/cdn-cgi/trace".into(),
            window: MEASURE_WINDOW,
        }
    }
}

/// Motivo de uma fase que não mediu. Vazio quando foi cancelamento: ninguém
/// está mais ouvindo.
type Phase<T> = Result<T, String>;

const CANCELLED: String = String::new();

/// A resposta de uma requisição do teste, ou o motivo em português.
async fn request(
    request: reqwest::RequestBuilder,
    cancel: &CancellationToken,
) -> Phase<reqwest::Response> {
    let response = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err(CANCELLED),
        res = request.send() => res.map_err(|error| network_reason(&error))?,
    };
    let status = response.status();
    if status.is_success() {
        Ok(response)
    } else if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
        Err("o servidor de medição limitou os testes deste endereço; espere alguns minutos".into())
    } else {
        Err(format!(
            "o servidor de medição respondeu HTTP {}",
            status.as_u16()
        ))
    }
}

fn network_reason(error: &reqwest::Error) -> String {
    if error.is_timeout() {
        "o servidor de medição não respondeu a tempo".into()
    } else if error.is_connect() {
        "não foi possível conectar ao servidor de medição".into()
    } else {
        "a conexão com o servidor de medição caiu no meio".into()
    }
}

fn mbps(bytes: usize, elapsed: Duration) -> f64 {
    (bytes as f64 * 8.0) / (elapsed.as_secs_f64().max(0.001) * 1_000_000.0)
}

async fn send_event(
    sender: &mpsc::Sender<SpeedTestEvent>,
    cancel: &CancellationToken,
    event: SpeedTestEvent,
) -> bool {
    if sender.send(event).await.is_err() {
        cancel.cancel();
        return false;
    }
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SpeedTestProfile {
    Simple,
    #[default]
    Medium,
    Complete,
}

impl SpeedTestProfile {
    pub fn from_opt_str(s: Option<&str>) -> Self {
        match s.map(|v| v.to_ascii_lowercase()).as_deref() {
            Some("simple") | Some("simples") | Some("quick") => Self::Simple,
            Some("complete") | Some("completo") | Some("full") => Self::Complete,
            _ => Self::Medium,
        }
    }

    pub fn ping_count(&self) -> usize {
        match self {
            Self::Simple => 3,
            Self::Medium => 5,
            Self::Complete => 10,
        }
    }

    pub fn download_bytes(&self) -> usize {
        match self {
            Self::Simple => 10_000_000,   // 10 MB
            Self::Medium => 25_000_000,   // 25 MB
            Self::Complete => 60_000_000, // 60 MB
        }
    }

    pub fn upload_bytes(&self) -> usize {
        match self {
            Self::Simple => 8_000_000,    // 8 MB
            Self::Medium => 20_000_000,   // 20 MB
            Self::Complete => 50_000_000, // 50 MB
        }
    }

    pub fn upload_chunks(&self) -> usize {
        match self {
            Self::Simple => 16,
            Self::Medium => 32,
            Self::Complete => 50,
        }
    }
}

#[derive(Debug, Clone)]
pub enum SpeedTestEvent {
    Progress(SpeedTestProgress),
    Complete(SpeedTestResult),
    Error(String),
}

/// Executa o teste de velocidade WAN completo transmitindo o progresso em tempo real.
pub async fn execute_wan_speedtest(
    sender: mpsc::Sender<SpeedTestEvent>,
    cancel: CancellationToken,
    profile_str: Option<&str>,
) -> Option<SpeedTestResult> {
    let profile = SpeedTestProfile::from_opt_str(profile_str);
    measure(&SpeedTestTarget::default(), &sender, &cancel, profile).await
}

async fn measure(
    target: &SpeedTestTarget,
    sender: &mpsc::Sender<SpeedTestEvent>,
    cancel: &CancellationToken,
    profile: SpeedTestProfile,
) -> Option<SpeedTestResult> {
    let client = match shared_http_client() {
        Ok(c) => c,
        Err(err) => {
            let _ = sender
                .send(SpeedTestEvent::Error(format!(
                    "Falha ao criar cliente HTTP: {err}"
                )))
                .await;
            return None;
        }
    };

    match measure_phases(client, target, sender, cancel, profile).await {
        Ok(result) => Some(result),
        Err(reason) => {
            if !cancel.is_cancelled() {
                let _ = sender.send(SpeedTestEvent::Error(reason)).await;
            }
            None
        }
    }
}

async fn measure_phases(
    client: &Client,
    target: &SpeedTestTarget,
    sender: &mpsc::Sender<SpeedTestEvent>,
    cancel: &CancellationToken,
    profile: SpeedTestProfile,
) -> Phase<SpeedTestResult> {
    // 1. Fase de Ping & Jitter
    let (ping_ms, jitter_ms, server_location) =
        measure_ping_jitter(client, target, sender, cancel, profile.ping_count())
            .await
            .map_err(|reason| format!("Falha ao medir a latência: {reason}"))?;

    // 2. Fase de Download
    let download_mbps = measure_download(
        client,
        target,
        sender,
        cancel,
        (ping_ms, jitter_ms),
        server_location.as_deref(),
        profile.download_bytes(),
    )
    .await
    .map_err(|reason| format!("Falha durante o teste de download: {reason}"))?;

    // 3. Fase de Upload
    let upload_mbps = measure_upload(
        client,
        target,
        sender,
        cancel,
        UploadOptions {
            ping_ms,
            jitter_ms,
            download_mbps,
            location: server_location.as_deref(),
            bytes: profile.upload_bytes(),
            chunks: profile.upload_chunks(),
        },
    )
    .await
    .map_err(|reason| format!("Falha durante o teste de upload: {reason}"))?;

    let result = SpeedTestResult {
        ping_ms: round_two(ping_ms),
        jitter_ms: round_two(jitter_ms),
        download_mbps: round_two(download_mbps),
        upload_mbps: round_two(upload_mbps),
        server_name: Some("Cloudflare Edge Network".into()),
        server_location,
        timestamp: Utc::now().to_rfc3339(),
    };

    let _ = sender
        .send(SpeedTestEvent::Progress(SpeedTestProgress {
            phase: "complete".into(),
            progress_pct: 100.0,
            current_mbps: None,
            ping_ms: Some(result.ping_ms),
            jitter_ms: Some(result.jitter_ms),
            download_mbps: Some(result.download_mbps),
            upload_mbps: Some(result.upload_mbps),
            server_name: result.server_name.clone(),
            server_location: result.server_location.clone(),
        }))
        .await;

    let _ = sender.send(SpeedTestEvent::Complete(result.clone())).await;
    Ok(result)
}

async fn measure_ping_jitter(
    client: &Client,
    target: &SpeedTestTarget,
    sender: &mpsc::Sender<SpeedTestEvent>,
    cancel: &CancellationToken,
    ping_count: usize,
) -> Phase<(f64, f64, Option<String>)> {
    let mut latencies: Vec<f64> = Vec::with_capacity(ping_count);
    let ping_url = format!("{}/__down?bytes=0", target.base);

    if !send_event(
        sender,
        cancel,
        SpeedTestEvent::Progress(SpeedTestProgress {
            phase: "ping".into(),
            progress_pct: 5.0,
            current_mbps: None,
            ping_ms: None,
            jitter_ms: None,
            download_mbps: None,
            upload_mbps: None,
            server_name: Some("Cloudflare Edge".into()),
            server_location: None,
        }),
    )
    .await
    {
        return Err(CANCELLED);
    }

    // A primeira requisição paga DNS, TCP e TLS: é a que abre a conexão que as
    // medidas reaproveitam, não uma delas.
    request(client.get(&ping_url), cancel).await?;

    for i in 0..ping_count {
        let start = Instant::now();
        request(client.get(&ping_url), cancel).await?;
        latencies.push(duration_to_ms(start.elapsed()));

        let pct = 5.0 + ((i + 1) as f64 / ping_count as f64) * 15.0;
        let current_ping = Some(round_two(
            latencies.iter().sum::<f64>() / latencies.len() as f64,
        ));

        if !send_event(
            sender,
            cancel,
            SpeedTestEvent::Progress(SpeedTestProgress {
                phase: "ping".into(),
                progress_pct: pct,
                current_mbps: None,
                ping_ms: current_ping,
                jitter_ms: None,
                download_mbps: None,
                upload_mbps: None,
                server_name: Some("Cloudflare Edge".into()),
                server_location: None,
            }),
        )
        .await
        {
            return Err(CANCELLED);
        }

        tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(CANCELLED),
            _ = tokio::time::sleep(Duration::from_millis(50)) => {}
        }
    }

    let avg_ping = latencies.iter().sum::<f64>() / latencies.len() as f64;
    let jitter = calculate_jitter(&latencies);

    // Consulta PoP / cidade no trace
    let location = fetch_cloudflare_location(client, target, cancel).await;

    Ok((avg_ping, jitter, location))
}

/// O PoP que atende este servidor; `None` quando ele não diz — sem chutar uma
/// cidade.
async fn fetch_cloudflare_location(
    client: &Client,
    target: &SpeedTestTarget,
    cancel: &CancellationToken,
) -> Option<String> {
    let response = request(client.get(&target.trace_url), cancel).await.ok()?;
    let text = tokio::select! {
        biased;
        _ = cancel.cancelled() => return None,
        res = response.text() => res.ok()?,
    };
    text.lines()
        .find_map(|line| line.strip_prefix("colo="))
        .map(|colo| match_colo_location(colo.trim()))
}

fn match_colo_location(colo: &str) -> String {
    match colo.to_ascii_uppercase().as_str() {
        "GRU" => "São Paulo (GRU), BR".into(),
        "GIG" => "Rio de Janeiro (GIG), BR".into(),
        "BSB" => "Brasília (BSB), BR".into(),
        "FOR" => "Fortaleza (FOR), BR".into(),
        "POA" => "Porto Alegre (POA), BR".into(),
        "CWB" => "Curitiba (CWB), BR".into(),
        "CNF" => "Belo Horizonte (CNF), BR".into(),
        "MIA" => "Miami (MIA), EUA".into(),
        other => format!("Edge ({other})"),
    }
}

async fn measure_download(
    client: &Client,
    target: &SpeedTestTarget,
    sender: &mpsc::Sender<SpeedTestEvent>,
    cancel: &CancellationToken,
    (ping_ms, jitter_ms): (f64, f64),
    location: Option<&str>,
    download_bytes: usize,
) -> Phase<f64> {
    let url = format!("{}/__down?bytes={download_bytes}", target.base);
    let resp = request(client.get(&url), cancel).await?;

    let mut stream = resp.bytes_stream();
    let mut received_bytes: usize = 0;
    let start = Instant::now();
    let mut last_emit = Instant::now();
    let window = tokio::time::sleep(target.window);
    tokio::pin!(window);

    loop {
        let next_chunk = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(CANCELLED),
            () = &mut window, if received_bytes > 0 => break,
            chunk = stream.next() => chunk,
        };
        let Some(chunk_res) = next_chunk else {
            break;
        };

        let chunk = chunk_res.map_err(|error| network_reason(&error))?;
        received_bytes += chunk.len();

        if last_emit.elapsed() >= Duration::from_millis(150) {
            let mbps = mbps(received_bytes, start.elapsed());
            let pct = 20.0 + (received_bytes as f64 / download_bytes as f64).min(1.0) * 45.0;

            if !send_event(
                sender,
                cancel,
                SpeedTestEvent::Progress(SpeedTestProgress {
                    phase: "download".into(),
                    progress_pct: round_two(pct),
                    current_mbps: Some(round_two(mbps)),
                    ping_ms: Some(round_two(ping_ms)),
                    jitter_ms: Some(round_two(jitter_ms)),
                    download_mbps: Some(round_two(mbps)),
                    upload_mbps: None,
                    server_name: Some("Cloudflare Edge Network".into()),
                    server_location: location.map(str::to_string),
                }),
            )
            .await
            {
                return Err(CANCELLED);
            }

            last_emit = Instant::now();
        }
    }

    Ok(mbps(received_bytes, start.elapsed()))
}

struct UploadOptions<'a> {
    ping_ms: f64,
    jitter_ms: f64,
    download_mbps: f64,
    location: Option<&'a str>,
    bytes: usize,
    chunks: usize,
}

async fn measure_upload(
    client: &Client,
    target: &SpeedTestTarget,
    sender: &mpsc::Sender<SpeedTestEvent>,
    cancel: &CancellationToken,
    opts: UploadOptions<'_>,
) -> Phase<f64> {
    let url = format!("{}/__up", target.base);
    let chunk_size = (opts.bytes / opts.chunks).max(1);
    let payload = Bytes::from(vec![0u8; chunk_size]);
    let mut sent_bytes: usize = 0;
    let mut measured = None;

    if !send_event(
        sender,
        cancel,
        SpeedTestEvent::Progress(SpeedTestProgress {
            phase: "upload".into(),
            progress_pct: 68.0,
            current_mbps: None,
            ping_ms: Some(round_two(opts.ping_ms)),
            jitter_ms: Some(round_two(opts.jitter_ms)),
            download_mbps: Some(round_two(opts.download_mbps)),
            upload_mbps: None,
            server_name: Some("Cloudflare Edge Network".into()),
            server_location: opts.location.map(str::to_string),
        }),
    )
    .await
    {
        return Err(CANCELLED);
    }

    let start = Instant::now();
    let window = tokio::time::sleep(target.window);
    tokio::pin!(window);

    for i in 0..opts.chunks {
        // O pedaço que não terminou na janela fica de fora: não se sabe quanto
        // dele chegou.
        tokio::select! {
            biased;
            () = &mut window, if measured.is_some() => break,
            sent = request(client.post(&url).body(payload.clone()), cancel) => sent?,
        };

        sent_bytes += chunk_size;
        let current_mbps = mbps(sent_bytes, start.elapsed());
        measured = Some(current_mbps);
        let pct = 68.0 + ((i + 1) as f64 / opts.chunks as f64) * 28.0;

        if !send_event(
            sender,
            cancel,
            SpeedTestEvent::Progress(SpeedTestProgress {
                phase: "upload".into(),
                progress_pct: round_two(pct),
                current_mbps: Some(round_two(current_mbps)),
                ping_ms: Some(round_two(opts.ping_ms)),
                jitter_ms: Some(round_two(opts.jitter_ms)),
                download_mbps: Some(round_two(opts.download_mbps)),
                upload_mbps: Some(round_two(current_mbps)),
                server_name: Some("Cloudflare Edge Network".into()),
                server_location: opts.location.map(str::to_string),
            }),
        )
        .await
        {
            return Err(CANCELLED);
        }
    }

    measured.ok_or_else(|| "nenhum dado foi enviado".to_string())
}

/// Calcula o jitter delegando para a implementação canônica em `icmp_probe`.
pub fn calculate_jitter(latencies: &[f64]) -> f64 {
    crate::services::network_tools::icmp_probe::calculate_jitter(latencies).unwrap_or(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calculo_de_jitter_correto() {
        // [10, 12, 11, 15]:
        // diffs: |12-10| = 2, |11-12| = 1, |15-11| = 4 -> soma = 7 / 3 = 2.333...
        let latencies = vec![10.0, 12.0, 11.0, 15.0];
        let jitter = calculate_jitter(&latencies);
        assert_eq!(jitter, 2.33);

        // Amostra única ou vazia dá 0.0
        assert_eq!(calculate_jitter(&[10.0]), 0.0);
        assert_eq!(calculate_jitter(&[]), 0.0);
    }

    #[test]
    fn mapeamento_de_colo_location() {
        assert!(match_colo_location("GRU").contains("São Paulo"));
        assert!(match_colo_location("GIG").contains("Rio de Janeiro"));
        assert!(match_colo_location("MIA").contains("Miami"));
        assert_eq!(match_colo_location("XYZ"), "Edge (XYZ)");
    }

    /// Um "servidor de medição" em loopback. `chunk_delay` é a pausa entre os
    /// pedaços do download e a de cada upload: o link lento.
    async fn local_target(chunk_delay: Duration, status: u16) -> SpeedTestTarget {
        use axum::{
            body::Body,
            http::{Response, StatusCode},
            routing::{get, post},
            Router,
        };
        let status = StatusCode::from_u16(status).unwrap();
        let down = move |axum::extract::RawQuery(query): axum::extract::RawQuery| async move {
            let bytes: usize = query
                .and_then(|query| query.strip_prefix("bytes=")?.parse().ok())
                .unwrap_or(0);
            if bytes == 0 {
                return Response::builder().body(Body::empty()).unwrap();
            }
            let body = futures::stream::unfold(bytes, move |left| async move {
                if left == 0 {
                    return None;
                }
                tokio::time::sleep(chunk_delay).await;
                let size = left.min(10_000);
                Some((
                    Ok::<_, std::convert::Infallible>(Bytes::from(vec![0_u8; size])),
                    left - size,
                ))
            });
            Response::builder()
                .status(status)
                .body(Body::from_stream(body))
                .unwrap()
        };
        let app = Router::new()
            .route("/__down", get(down))
            .route(
                "/__up",
                post(move |body: Body| async move {
                    let _ = axum::body::to_bytes(body, usize::MAX).await;
                    tokio::time::sleep(chunk_delay).await;
                }),
            )
            .route("/trace", get(|| async { "fl=1\nip=127.0.0.1\n" }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        SpeedTestTarget {
            trace_url: format!("{base}/trace"),
            base,
            window: Duration::from_millis(300),
        }
    }

    async fn run_against(target: &SpeedTestTarget) -> (Option<SpeedTestResult>, Vec<String>) {
        let (sender, mut receiver) = mpsc::channel(4_096);
        let result = measure(
            target,
            &sender,
            &CancellationToken::new(),
            SpeedTestProfile::Simple,
        )
        .await;
        drop(sender);
        let mut errors = Vec::new();
        while let Some(event) = receiver.recv().await {
            if let SpeedTestEvent::Error(reason) = event {
                errors.push(reason);
            }
        }
        (result, errors)
    }

    #[tokio::test]
    async fn link_lento_da_a_media_da_janela_em_vez_de_falhar() {
        let target = local_target(Duration::from_millis(40), 200).await;
        let (result, errors) = run_against(&target).await;
        assert!(errors.is_empty(), "{errors:?}");
        let result = result.expect("mediu");
        assert!(result.download_mbps > 0.0 && result.download_mbps < 10.0);
        assert!(result.upload_mbps > 0.0);
        assert_eq!(
            result.server_location, None,
            "sem o PoP não se inventa uma cidade"
        );
    }

    #[tokio::test]
    async fn recusa_do_servidor_de_medicao_diz_o_motivo() {
        let target = local_target(Duration::ZERO, 429).await;
        let (result, errors) = run_against(&target).await;
        assert!(result.is_none());
        assert_eq!(errors.len(), 1);
        assert!(
            errors[0].contains("download") && errors[0].contains("limitou"),
            "{errors:?}"
        );
    }
}
