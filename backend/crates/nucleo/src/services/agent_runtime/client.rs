//! Laço principal do agente: enrollment, conexão, reconexão.
//!
//! Só disca para fora — nenhuma porta é aberta no host (ADR 011). A
//! reconexão usa backoff exponencial com jitter para que dezenas de agentes
//! não voltem todos no mesmo segundo depois de uma queda da central.

use std::{
    sync::{
        atomic::{AtomicU16, AtomicU64, Ordering},
        Arc, OnceLock,
    },
    time::Duration,
};

use crate::services::agents::{
    protocol::{WireFrame, CLOSE_OUTDATED, CLOSE_UPDATE_REQUESTED, MAX_FRAME_BYTES},
    send_bounded,
};
use futures::{SinkExt, StreamExt};
use rand::RngExt;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::{
    client::IntoClientRequest,
    http::{HeaderValue, StatusCode},
    protocol::{Message, WebSocketConfig},
    Error as WsError,
};
use tokio_util::sync::CancellationToken;

use netmonitor_core::{
    agents::{
        command::AgentCommandHandlers,
        host::{HostDocker, HostFirewall, NoHostFirewall},
    },
    shared::crypto::sha256_hex,
};

use crate::{
    services::{
        monitoring::runner::CheckDeps, shared::secret_file,
        telemetry::host_metrics::HostMetricsReader,
    },
    views::agents::AgentEnrollResponse,
};

use super::{
    config::AgentConfig,
    executor::LocalExecutor,
    identity,
    outbox::Outbox,
    sampler,
    session::{self, HostLive, OutboxSink, SessionDeps},
    tunnel::LocalTunnelOpener,
    update::{self, Prepared},
};

/// O que as áreas contribuem ao agente, montado pelo binário
/// (`netmonitor-agent`, ponto de montagem do agente): as dependências dos
/// checkers (com os tipos de monitor das áreas), os comandos das áreas e o
/// Docker deste host.
pub struct AgentHost {
    pub deps: CheckDeps,
    pub handlers: AgentCommandHandlers,
    pub docker: Arc<dyn HostDocker>,
    pub firewall: Arc<dyn HostFirewall>,
}

const TOKEN_HEADER: &str = "x-probe-token";
const BACKOFF_MIN: Duration = Duration::from_secs(1);
const BACKOFF_MAX: Duration = Duration::from_secs(60);
/// Conexão que durou isto é considerada estável e zera o backoff.
const STABLE_AFTER: Duration = Duration::from_secs(60);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const PING_INTERVAL: Duration = Duration::from_secs(20);
/// Sem qualquer quadro ou `Pong` neste prazo, a conexão é considerada half-open.
const PONG_TIMEOUT_SECS: u64 = 55;
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
/// Escrita no socket presa além disto (buffer cheio, par sumido) é half-open.
const SEND_TIMEOUT: Duration = Duration::from_secs(PONG_TIMEOUT_SECS);
/// Sem token (código ausente, central fora do ar, arquivo ainda não gravado).
const TOKEN_RETRY: Duration = Duration::from_secs(30);
/// Entre duas tentativas de autoatualização que não deram certo: o binário
/// tem dezenas de MB e a recusa se repete a cada reconexão.
const UPDATE_RETRY: Duration = Duration::from_secs(15 * 60);

/// Por que o laço do agente terminou.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentExit {
    /// Encerramento pedido (SIGTERM/SIGINT).
    Shutdown,
    /// Um binário mais novo foi preparado em `<state>/update` (ADR 031):
    /// quem chamou o executa no lugar deste processo.
    Upgrade,
}

fn http_client() -> Result<&'static reqwest::Client, String> {
    static CLIENT: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .timeout(Duration::from_secs(20))
                .build()
                .map_err(|error| error.to_string())
        })
        .as_ref()
        .map_err(Clone::clone)
}

/// Próxima espera: dobra até o teto e sorteia entre metade e o total.
#[must_use]
pub fn next_backoff(current: Duration) -> Duration {
    (current * 2).min(BACKOFF_MAX)
}

fn jitter(base: Duration) -> Duration {
    let millis = u64::try_from(base.as_millis()).unwrap_or(u64::MAX);
    Duration::from_millis(rand::rng().random_range(millis / 2..=millis.max(1)))
}

async fn read_token_file(path: std::path::PathBuf) -> Option<String> {
    tokio::task::spawn_blocking(move || secret_file::read(&path))
        .await
        .ok()
        .flatten()
}

async fn write_token_file(path: std::path::PathBuf, token: String) -> Result<(), String> {
    tokio::task::spawn_blocking(move || secret_file::write(&path, &token))
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| format!("não foi possível salvar o token: {error}"))
}

/// O arquivo do token pode ser gravado? Escreve um de teste ao lado dele.
async fn ensure_writable(path: std::path::PathBuf) -> Result<(), String> {
    let test = path.with_extension("teste");
    write_token_file(test.clone(), "x".repeat(64)).await?;
    let _ = tokio::fs::remove_file(test).await;
    Ok(())
}

/// Por que o código de enrollment não virou token.
#[derive(Debug)]
enum EnrollError {
    /// A central respondeu que o código não vale (já usado, vencido, revogado):
    /// tentar de novo com ele nunca dá certo.
    Refused(String),
    /// Rede, disco ou central com defeito: o código ainda pode valer.
    Other(String),
}

impl std::fmt::Display for EnrollError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (Self::Refused(text) | Self::Other(text)) = self;
        f.write_str(text)
    }
}

/// O código já foi trocado (ou recusado) neste host?
async fn is_code_spent(config: &AgentConfig, code: &str) -> bool {
    tokio::fs::read_to_string(config.spent_code_path())
        .await
        .is_ok_and(|saved| saved.trim() == sha256_hex(code))
}

/// Guarda só o hash: o código some daqui, mas segue no `agent.env`.
async fn mark_code_spent(config: &AgentConfig, code: &str) {
    if let Err(error) = tokio::fs::write(config.spent_code_path(), sha256_hex(code)).await {
        tracing::warn!(%error, "não foi possível anotar que o código de instalação já foi usado");
    }
}

/// Obtém o token: ambiente, código de enrollment novo ou arquivo.
///
/// O código fica no `agent.env` para sempre e vale uma vez. Um que este host
/// ainda não usou é uma reinstalação e vem antes do token salvo; se a central
/// não o aceitar, o token salvo continua valendo. Assim rodar o instalador duas
/// vezes com o mesmo comando não deixa o agente sem credencial.
///
/// Chamada a cada tentativa de conexão: o agente local lê um arquivo que a
/// central regrava quando gera um token novo (ADR 014), e um token recusado
/// não pode prender o agente até reiniciar.
///
/// # Errors
///
/// Sem token nem código, ou recusa da central.
pub async fn obtain_token(config: &AgentConfig) -> Result<String, String> {
    if let Some(token) = &config.token {
        return Ok(token.clone());
    }
    let saved = read_token_file(config.token_path()).await;
    let Some(code) = config.enroll_code.as_deref() else {
        return saved.ok_or_else(|| {
            "Sem token: defina AGENT_ENROLL_CODE com o código gerado na central (ou, no \
             agente local, monte o arquivo de AGENT_TOKEN_FILE que a central grava)"
                .into()
        });
    };
    let Some(saved) = saved else {
        return enroll(config, code)
            .await
            .map_err(|error| error.to_string());
    };
    // O arquivo do agente local é da central: ela o regrava quando troca o token.
    if config.token_file.is_some() || is_code_spent(config, code).await {
        return Ok(saved);
    }
    match enroll(config, code).await {
        Ok(token) => Ok(token),
        Err(error) => {
            tracing::warn!(
                %error,
                "AGENT_ENROLL_CODE não foi trocado; seguindo com o token já salvo"
            );
            Ok(saved)
        }
    }
}

/// Troca o código de enrollment por um token e só então o grava, por cima do
/// anterior: uma recusa (código já usado ou vencido) não toca no token salvo.
///
/// O código vale uma vez: antes de gastá-lo, confere que o token vai caber no
/// disco. Senão a central trocaria o token e ninguém ficaria com ele.
async fn enroll(config: &AgentConfig, code: &str) -> Result<String, EnrollError> {
    let other = EnrollError::Other;
    ensure_writable(config.token_path()).await.map_err(other)?;
    let response = http_client()
        .map_err(other)?
        .post(format!("{}/api/agents/enroll", config.server_url))
        .json(&serde_json::json!({ "code": code, "hostname": identity::env_hostname() }))
        .send()
        .await
        .map_err(|error| other(format!("central inacessível: {error}")))?;
    let status = response.status();
    if status == reqwest::StatusCode::UNAUTHORIZED {
        mark_code_spent(config, code).await;
        return Err(EnrollError::Refused(format!(
            "a central recusou o código de enrollment ({status}): gere um novo na tela de agentes"
        )));
    }
    if !status.is_success() {
        return Err(other(format!(
            "a central não trocou o código de enrollment agora ({status})"
        )));
    }
    let enrolled: AgentEnrollResponse = response
        .json()
        .await
        .map_err(|error| other(error.to_string()))?;
    write_token_file(config.token_path(), enrolled.token.clone())
        .await
        .map_err(other)?;
    mark_code_spent(config, code).await;
    tracing::info!(probe_id = enrolled.probe_id, name = %enrolled.name, "agente registrado na central");
    Ok(enrolled.token)
}

/// Espera até ter um token ou o encerramento ser pedido.
async fn wait_for_token(config: &AgentConfig, shutdown: &CancellationToken) -> Option<String> {
    loop {
        if shutdown.is_cancelled() {
            return None;
        }
        match obtain_token(config).await {
            Ok(token) => return Some(token),
            Err(error) => {
                tracing::error!(%error, "não foi possível obter o token do agente");
                tokio::select! {
                    biased;
                    () = shutdown.cancelled() => return None,
                    () = tokio::time::sleep(jitter(TOKEN_RETRY)) => {}
                }
            }
        }
    }
}

/// Roda o agente para sempre.
pub async fn run_forever(config: AgentConfig, host: AgentHost) {
    if run_until_shutdown(config.clone(), host, CancellationToken::new()).await
        == AgentExit::Upgrade
    {
        update::exec_prepared_upgrade(&config.state_dir);
    }
}

/// Roda o agente até `shutdown` ser cancelado (encerramento gracioso via
/// SIGTERM/SIGINT) ou até preparar a própria atualização.
pub async fn run_until_shutdown(
    config: AgentConfig,
    host: AgentHost,
    shutdown: CancellationToken,
) -> AgentExit {
    let outbox = Arc::new(
        Outbox::open(config.outbox_path(), config.outbox_max)
            .with_legacy(config.legacy_outbox_path()),
    );
    // Fronteira AGENTS.md §7: a política local (`AGENT_ALLOW`) é soberana.
    // Sem `firewall_read` (ou `firewall`, que a implica), nenhum coletor
    // live nem amostrador 1m de firewall é exposto ao runtime do agente.
    let firewall: Arc<dyn HostFirewall> = if config
        .policy
        .allows(crate::services::agents::policy::Permission::FirewallRead)
    {
        host.firewall.clone()
    } else {
        Arc::new(NoHostFirewall)
    };
    let deps = SessionDeps {
        executor: Arc::new(LocalExecutor::new(
            config.policy.clone(),
            host.deps,
            host.handlers,
        )),
        outbox: outbox.clone(),
        live: Arc::new(HostLive {
            docker: host.docker.clone(),
            firewall: firewall.clone(),
        }),
        tunnels: Arc::new(
            LocalTunnelOpener::new(config.policy.clone(), config.database_targets.clone())
                .with_docker(host.docker.clone()),
        ),
    };
    let sampler_handle = if sampler::enabled() {
        Some(sampler::spawn_with_shutdown(
            sampler::Sampler::new(HostMetricsReader::from_env(), host.docker.clone())
                .with_firewall(firewall),
            Arc::new(OutboxSink(outbox.clone())),
            shutdown.clone(),
        ))
    } else {
        tracing::info!("histórico de métricas do host desligado (TELEMETRY_ENABLED=false)");
        None
    };

    let confirm = {
        let state_dir = config.state_dir.clone();
        tokio::spawn(async move {
            tokio::time::sleep(STABLE_AFTER).await;
            update::confirm_staged(&state_dir);
            outbox.discard_legacy();
        })
    };
    host.docker.starting().await;
    host.firewall.starting().await;
    let mut backoff = BACKOFF_MIN;
    let mut retried_reenroll = false;
    let mut last_update_try: Option<tokio::time::Instant> = None;
    let mut exit = AgentExit::Shutdown;
    while !shutdown.is_cancelled() {
        let Some(token) = wait_for_token(&config, &shutdown).await else {
            break;
        };
        let started = tokio::time::Instant::now();
        match connect_once(
            &config,
            &token,
            deps.clone(),
            host.docker.as_ref(),
            &shutdown,
        )
        .await
        {
            Ok(()) => {
                retried_reenroll = false;
                if shutdown.is_cancelled() {
                    tracing::info!("conexão encerrada para desligamento do agente");
                    break;
                }
                tracing::warn!("conexão com a central encerrada");
            }
            Err(ConnectError::Unauthorized) => {
                // Reinstalação em container com volume preservado + novo
                // AGENT_ENROLL_CODE: descarta o token recusado uma vez para tentar
                // o enrollment novo (não toca em AGENT_TOKEN_FILE do agente local).
                if !retried_reenroll
                    && config.token.is_none()
                    && config.token_file.is_none()
                    && config.enroll_code.is_some()
                {
                    retried_reenroll = true;
                    // O código fica no agent.env para sempre e é de uso único:
                    // troca primeiro e só sobrescreve o token se der certo. Um
                    // 401 transitório (túnel da VPN caído, por exemplo) não
                    // pode destruir o token que ainda vale.
                    let code = config.enroll_code.as_deref().unwrap_or_default();
                    match enroll(&config, code).await {
                        Ok(_) => {
                            tracing::warn!(
                                "token salvo recusado (401); substituído pelo enrollment de AGENT_ENROLL_CODE"
                            );
                            continue;
                        }
                        Err(error) => tracing::warn!(
                            %error,
                            "token salvo recusado (401) e AGENT_ENROLL_CODE não vale mais; o token salvo foi mantido"
                        ),
                    }
                }
                tracing::warn!(
                    "a central recusou o token do agente (401): verifique se o agente foi revogado ou reinstale com novo código"
                );
            }
            Err(ConnectError::Outdated(reason)) => {
                tracing::warn!(
                    central = %reason,
                    agente = crate::services::agents::protocol::PROTOCOL_VERSION,
                    "a central recusou este agente por versão de protocolo"
                );
                if last_update_try.is_none_or(|at| at.elapsed() >= UPDATE_RETRY) {
                    last_update_try = Some(tokio::time::Instant::now());
                    match update::prepare(&config).await {
                        Ok(Prepared::Ready { protocol }) => {
                            tracing::warn!(
                                protocol,
                                "agente atualizado baixado e conferido; reiniciando"
                            );
                            exit = AgentExit::Upgrade;
                            break;
                        }
                        Ok(Prepared::Skipped(why)) => {
                            tracing::warn!(motivo = %why, "autoatualização não aplicada")
                        }
                        Err(error) => {
                            tracing::error!(%error, "autoatualização falhou; nova tentativa em 15 min")
                        }
                    }
                }
            }
            Err(ConnectError::UpdateRequested) => {
                tracing::warn!("a central solicitou atualização sob demanda deste agente (4427)");
                match update::prepare_requested(&config).await {
                    Ok(Prepared::Ready { protocol }) => {
                        tracing::warn!(
                            protocol,
                            "agente atualizado baixado e conferido sob demanda; reiniciando"
                        );
                        exit = AgentExit::Upgrade;
                        break;
                    }
                    Ok(Prepared::Skipped(why)) => {
                        tracing::warn!(motivo = %why, "atualização sob demanda não aplicada");
                    }
                    Err(error) => {
                        tracing::error!(%error, "atualização sob demanda falhou; reconectando");
                    }
                }
                backoff = BACKOFF_MIN;
            }
            Err(ConnectError::Other(error)) => {
                tracing::warn!(%error, "falha ao conectar na central");
            }
        }
        if started.elapsed() >= STABLE_AFTER {
            backoff = BACKOFF_MIN;
        }
        let wait = jitter(backoff);
        tracing::info!(segundos = wait.as_secs_f32(), "reconectando");
        tokio::select! {
            biased;
            () = shutdown.cancelled() => break,
            () = tokio::time::sleep(wait) => {}
        }
        backoff = next_backoff(backoff);
    }

    if exit == AgentExit::Upgrade {
        // Trocar de binário com um `docker compose up` no ar o deixaria criando
        // containers sem dono. Cada operação tem o seu prazo.
        tokio::select! {
            () = shutdown.cancelled() => {}
            () = host.docker.settle() => {}
        }
    }

    confirm.abort();
    if let Some(handle) = sampler_handle {
        let _ = tokio::time::timeout(CLOSE_TIMEOUT, handle).await;
    }
    // O último minuto fechado pelo amostrador e o que ficou pendente chegam
    // ao disco antes de o processo sair.
    let _ = tokio::time::timeout(CLOSE_TIMEOUT, deps.outbox.flush()).await;
    exit
}

enum ConnectError {
    Unauthorized,
    /// A central fechou com [`CLOSE_OUTDATED`]: fala outro protocolo.
    Outdated(String),
    /// A central fechou com [`CLOSE_UPDATE_REQUESTED`]: atualização sob demanda.
    UpdateRequested,
    Other(String),
}

async fn connect_once(
    config: &AgentConfig,
    token: &str,
    deps: SessionDeps,
    docker: &dyn HostDocker,
    shutdown: &CancellationToken,
) -> Result<(), ConnectError> {
    // Antes de discar: a central espera o `Hello` por poucos segundos, e a
    // Engine pode demorar a responder.
    let hello = identity::hello(&config.policy, docker).await;
    let mut request = config
        .websocket_url()
        .into_client_request()
        .map_err(|error| ConnectError::Other(error.to_string()))?;
    request.headers_mut().insert(
        TOKEN_HEADER,
        HeaderValue::from_str(token).map_err(|error| ConnectError::Other(error.to_string()))?,
    );
    let mut ws_config = WebSocketConfig::default();
    ws_config.max_message_size = Some(MAX_FRAME_BYTES);
    ws_config.max_frame_size = Some(MAX_FRAME_BYTES);

    let (socket, _) = tokio::time::timeout(
        CONNECT_TIMEOUT,
        tokio_tungstenite::connect_async_with_config(request, Some(ws_config), true),
    )
    .await
    .map_err(|_| ConnectError::Other("tempo esgotado conectando à central".into()))?
    .map_err(|error| match error {
        WsError::Http(response) if response.status() == StatusCode::UNAUTHORIZED => {
            ConnectError::Unauthorized
        }
        other => ConnectError::Other(other.to_string()),
    })?;
    let (mut sink, mut stream) = socket.split();

    let (incoming_tx, incoming_rx) = mpsc::channel::<WireFrame>(64);
    let (outgoing_tx, mut outgoing_rx) = mpsc::channel::<WireFrame>(64);
    let transport_stop = shutdown.child_token();
    let started_at = tokio::time::Instant::now();
    let last_rx = Arc::new(AtomicU64::new(0));
    let close_code = Arc::new(AtomicU16::new(0));
    let close_reason = Arc::new(std::sync::Mutex::new(String::new()));

    let reader = {
        let stop = transport_stop.clone();
        let last_rx = last_rx.clone();
        let close_code = close_code.clone();
        let close_reason = close_reason.clone();
        tokio::spawn(async move {
            loop {
                let next = tokio::select! {
                    biased;
                    () = stop.cancelled() => break,
                    next = stream.next() => next,
                };
                let Some(Ok(message)) = next else {
                    break;
                };
                last_rx.store(started_at.elapsed().as_secs(), Ordering::Relaxed);
                let frame = match message {
                    Message::Text(text) => WireFrame::Text(text.to_string()),
                    Message::Binary(bytes) => WireFrame::Binary(Vec::from(bytes)),
                    Message::Close(frame) => {
                        if let Some(frame) = frame {
                            close_code.store(u16::from(frame.code), Ordering::Relaxed);
                            *close_reason
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                                frame.reason.to_string();
                        }
                        break;
                    }
                    Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => continue,
                };
                if incoming_tx.send(frame).await.is_err() {
                    break;
                }
            }
            stop.cancel();
        })
    };
    let writer = {
        let stop = transport_stop.clone();
        let last_rx = last_rx.clone();
        tokio::spawn(async move {
            let mut ping = tokio::time::interval(PING_INTERVAL);
            ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            ping.tick().await;
            loop {
                tokio::select! {
                    biased;
                    () = stop.cancelled() => break,
                    frame = outgoing_rx.recv() => {
                        let message = match frame {
                            Some(WireFrame::Text(text)) => Message::Text(text.into()),
                            Some(WireFrame::Binary(bytes)) => Message::Binary(bytes.into()),
                            None => break,
                        };
                        if !send_bounded(&mut sink, message, &stop, SEND_TIMEOUT).await {
                            break;
                        }
                    }
                    _ = ping.tick() => {
                        let idle = started_at
                            .elapsed()
                            .as_secs()
                            .saturating_sub(last_rx.load(Ordering::Relaxed));
                        if idle >= PONG_TIMEOUT_SECS {
                            tracing::warn!(
                                segundos = idle,
                                "canal sem resposta da central (half-open); reconectando"
                            );
                            break;
                        }
                        if !send_bounded(&mut sink, Message::Ping(Vec::new().into()), &stop, SEND_TIMEOUT).await {
                            break;
                        }
                    }
                }
            }
            stop.cancel();
            let _ = tokio::time::timeout(CLOSE_TIMEOUT, sink.close()).await;
        })
    };

    let result = session::run_with_shutdown(
        deps,
        hello,
        incoming_rx,
        outgoing_tx,
        transport_stop.clone(),
    )
    .await
    .map(|_| ())
    .map_err(|error| ConnectError::Other(error.to_string()));
    transport_stop.cancel();
    reader.abort();
    if tokio::time::timeout(CLOSE_TIMEOUT, writer).await.is_err() {
        tracing::debug!("encerramento do socket do agente excedeu o prazo");
    }
    let code = close_code.load(Ordering::Relaxed);
    if code == CLOSE_OUTDATED {
        let reason = close_reason
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        return Err(ConnectError::Outdated(reason));
    }
    if code == CLOSE_UPDATE_REQUESTED {
        return Err(ConnectError::UpdateRequested);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn codigo_nao_e_gasto_quando_o_token_nao_pode_ser_gravado() {
        use std::sync::atomic::AtomicUsize;

        use axum::{routing::post, Json, Router};

        let asked = Arc::new(AtomicUsize::new(0));
        let counter = asked.clone();
        let app = Router::new().route(
            "/api/agents/enroll",
            post(move || {
                counter.fetch_add(1, Ordering::SeqCst);
                async { Json(serde_json::json!({ "probeId": 1, "name": "srv", "token": "novo" })) }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let dir = tempfile::tempdir().expect("tmp");
        // A "pasta" de estado é um arquivo: nada pode ser gravado dentro dela.
        let blocked = dir.path().join("estado");
        std::fs::write(&blocked, b"").expect("arquivo");
        let mut config = AgentConfig {
            server_url: format!("http://{addr}"),
            enroll_code: Some("nma_x".into()),
            token: None,
            token_file: None,
            state_dir: blocked,
            policy: crate::services::agents::policy::Policy::default(),
            outbox_max: 10,
            database_targets: Vec::new(),
        };
        let error = obtain_token(&config).await.expect_err("sem onde gravar");
        assert!(error.contains("salvar o token"), "{error}");
        assert_eq!(asked.load(Ordering::SeqCst), 0, "o código continua valendo");

        config.state_dir = dir.path().join("ok");
        assert_eq!(obtain_token(&config).await.as_deref(), Ok("novo"));
        assert_eq!(asked.load(Ordering::SeqCst), 1);
        let left: Vec<_> = std::fs::read_dir(&config.state_dir)
            .expect("estado")
            .filter_map(|entry| entry.ok().map(|entry| entry.file_name()))
            .collect();
        assert_eq!(left.len(), 2, "o token e a anotação do código: {left:?}");
        assert!(left.contains(&std::ffi::OsString::from("token")));
    }

    /// Uma central que troca cada código uma única vez.
    async fn central_with_code(valid: &'static str) -> String {
        use axum::{http::StatusCode, routing::post, Json, Router};

        let left = Arc::new(std::sync::Mutex::new(Some(valid)));
        let app = Router::new().route(
            "/api/agents/enroll",
            post(move |Json(body): Json<serde_json::Value>| {
                let mut left = left.lock().expect("código");
                let accepted = left.is_some() && body["code"].as_str() == *left;
                if accepted {
                    *left = None;
                }
                async move {
                    if accepted {
                        Ok(Json(
                            serde_json::json!({ "probeId": 1, "name": "srv", "token": "novo" }),
                        ))
                    } else {
                        Err(StatusCode::UNAUTHORIZED)
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        format!("http://{addr}")
    }

    fn config_with(server_url: String, code: &str, state_dir: std::path::PathBuf) -> AgentConfig {
        AgentConfig {
            server_url,
            enroll_code: Some(code.into()),
            token: None,
            token_file: None,
            state_dir,
            policy: crate::services::agents::policy::Policy::default(),
            outbox_max: 10,
            database_targets: Vec::new(),
        }
    }

    #[tokio::test]
    async fn instalar_duas_vezes_com_o_mesmo_codigo_mantem_o_token() {
        let dir = tempfile::tempdir().expect("tmp");
        let url = central_with_code("nma_a").await;
        let config = config_with(url, "nma_a", dir.path().to_path_buf());
        for _ in 0..3 {
            assert_eq!(obtain_token(&config).await.as_deref(), Ok("novo"));
        }
    }

    #[tokio::test]
    async fn codigo_novo_troca_o_token_salvo_e_o_recusado_nao() {
        let dir = tempfile::tempdir().expect("tmp");
        let path = dir.path().join("token");
        write_token_file(path.clone(), "antigo".into())
            .await
            .expect("token");
        let url = central_with_code("nma_b").await;

        let refused = config_with(url.clone(), "nma_vencido", dir.path().to_path_buf());
        assert_eq!(obtain_token(&refused).await.as_deref(), Ok("antigo"));
        assert!(is_code_spent(&refused, "nma_vencido").await);

        let fresh = config_with(url, "nma_b", dir.path().to_path_buf());
        assert_eq!(obtain_token(&fresh).await.as_deref(), Ok("novo"));
        assert_eq!(read_token_file(path).await.as_deref(), Some("novo"));
    }

    #[tokio::test]
    async fn central_fora_do_ar_nao_gasta_o_codigo_nem_o_token() {
        let dir = tempfile::tempdir().expect("tmp");
        write_token_file(dir.path().join("token"), "antigo".into())
            .await
            .expect("token");
        // Porta fechada: ninguém escuta nela depois do `drop`.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        drop(listener);
        let config = config_with(format!("http://{addr}"), "nma_c", dir.path().to_path_buf());
        assert_eq!(obtain_token(&config).await.as_deref(), Ok("antigo"));
        assert!(!is_code_spent(&config, "nma_c").await);
    }

    #[test]
    fn backoff_dobra_ate_o_teto() {
        assert_eq!(next_backoff(Duration::from_secs(1)), Duration::from_secs(2));
        assert_eq!(next_backoff(Duration::from_secs(40)), BACKOFF_MAX);
        let waited = jitter(Duration::from_secs(10));
        assert!(waited >= Duration::from_secs(5) && waited <= Duration::from_secs(10));
    }
}
