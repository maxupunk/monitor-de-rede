//! Uma conexão do agente com a central, vista pelo agente.
//!
//! Como a sessão da central, não conhece WebSocket: fala [`WireFrame`]s por
//! canais.
//! Isso permite ligar as duas pontas em memória nos testes e é o mesmo
//! código que o cliente real liga ao socket.

use std::{collections::HashMap, sync::Arc, time::Duration};

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::{mpsc, Notify, Semaphore};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{
    services::{
        agents::{
            policy::Permission,
            protocol::{
                AgentEvent, Body, Command, DockerCall, Envelope, ErrorCode, Hello, Outcome,
                RemoteError, TunnelFrame, Welcome, WireFrame,
            },
            spawn_priority_writer,
            tunnel::{pump_raw, TunnelStream, INBOUND_CAPACITY},
        },
        monitoring::contracts::CheckResult,
        probes::receiver::ProbeDiscoveryResultPayload,
    },
    views::docker::{DockerInventorySnapshot, DockerLiveSnapshot},
};

use agent_protocol::{
    docker::{
        ci_runners::{NativeRunnerCall, MAX_RUNNERS_PER_HOST},
        images::ImageImportRequest,
        transfers::{ImageSaveRequest, VolumeImportRequest, VolumeSyncRequest},
    },
    firewall::{FirewallTrafficLiveSample, FirewallTrafficRollupPayload},
};
use netmonitor_core::agents::host::{HostDocker, HostFirewall};

use super::{executor::CommandExecutor, outbox::Outbox, tunnel::TunnelOpener};

const WELCOME_TIMEOUT: Duration = Duration::from_secs(15);
const OUTBOX_FLUSH: Duration = Duration::from_secs(5);
/// Entregas enviadas e ainda não confirmadas. Metade da fila de saída: esvaziar
/// o buffer depois de uma queda sempre deixa vaga para as respostas.
const DELIVERY_WINDOW: usize = 32;
/// O mesmo limite em bytes: o controle passa na frente das pontes, e um buffer
/// grande não pode segurar um backup.
const DELIVERY_WINDOW_BYTES: usize = 512 * 1024;
/// Pedidos rápidos simultâneos (monitores, listagens, ações Docker, plugins).
const MAX_CONCURRENT_REQUESTS: usize = 16;
/// Operações longas/de stream simultâneas (`FollowLogs`, `ImageBuild`, `StackDeploy`, etc.)
/// em cota separada para nunca matarem de fome monitores nem ações rápidas.
const MAX_CONCURRENT_STREAMS: usize = 8;
/// Acompanhamentos de runner (`RunnerWait`) simultâneos: cada um só espera, por
/// até um dia. Na cota dos streams, 8 runners vivos deixariam o host sem vaga
/// para deploy, build, logs e para subir o runner seguinte.
const MAX_RUNNER_WAITS: usize = MAX_RUNNERS_PER_HOST as usize;
const INVENTORY_EVERY: u32 = 5;
/// Pontes simultâneas (banco, ADR 013; volume, ADR 014): o resto dos pedidos
/// não pode ficar sem vaga por causa de backups e downloads.
const MAX_TUNNELS: usize = 2;
/// Quadros de ponte na fila de saída; o controle passa na frente.
const TUNNEL_BUFFER: usize = 16;
/// Folga para a tarefa de encaminhamento de chunks drenar após cancelamento/timeout.
const CHUNK_FORWARD_GRACE: Duration = Duration::from_millis(250);

/// De onde vêm os snapshots ao vivo (o Docker e o firewall locais; nos testes, um falso).
#[async_trait]
pub trait LiveSource: Send + Sync {
    async fn live(&self) -> Option<DockerLiveSnapshot>;
    async fn inventory(&self) -> Option<DockerInventorySnapshot>;

    /// Amostra ao vivo efêmera de tráfego do firewall (`conntrack` + contadores `nft`).
    async fn firewall_live(&self, _interval_ms: u64) -> Option<FirewallTrafficLiveSample> {
        None
    }
}

/// O Docker e o firewall deste host, montados pelo binário do agente.
pub struct HostLive {
    pub docker: Arc<dyn HostDocker>,
    pub firewall: Arc<dyn HostFirewall>,
}

#[async_trait]
impl LiveSource for HostLive {
    async fn live(&self) -> Option<DockerLiveSnapshot> {
        self.docker.live().await
    }

    async fn inventory(&self) -> Option<DockerInventorySnapshot> {
        self.docker.inventory().await
    }

    async fn firewall_live(&self, interval_ms: u64) -> Option<FirewallTrafficLiveSample> {
        self.firewall.live_traffic(interval_ms).await
    }
}

/// Não publica nada (host sem Docker ou testes).
pub struct NoLiveSource;

#[async_trait]
impl LiveSource for NoLiveSource {
    async fn live(&self) -> Option<DockerLiveSnapshot> {
        None
    }

    async fn inventory(&self) -> Option<DockerInventorySnapshot> {
        None
    }
}

#[derive(Clone)]
pub struct SessionDeps {
    pub executor: Arc<dyn CommandExecutor>,
    pub outbox: Arc<Outbox>,
    pub live: Arc<dyn LiveSource>,
    pub tunnels: Arc<dyn TunnelOpener>,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SessionError {
    #[error("a central não respondeu ao Hello")]
    NoWelcome,
    #[error("o canal caiu antes da apresentação")]
    Closed,
}

/// Como o resultado vira a entrega confirmada que o leva à central.
enum Replay {
    Monitor { monitor_id: i64, task_id: String },
    Discovery { run_id: i64, task_id: String },
    None,
}

impl Replay {
    fn of(command: &Command) -> Self {
        match command {
            Command::Monitor { task } => Self::Monitor {
                monitor_id: task.monitor_id,
                task_id: task.id.clone(),
            },
            Command::Discovery { task } => Self::Discovery {
                run_id: task.run_id,
                task_id: task.id.clone(),
            },
            _ => Self::None,
        }
    }

    fn event(self, result: &Result<Value, RemoteError>) -> Option<AgentEvent> {
        match (self, result) {
            (
                Self::Monitor {
                    monitor_id,
                    task_id,
                },
                Ok(value),
            ) => CheckResult::deserialize(value)
                .ok()
                .map(|result| AgentEvent::MonitorResult {
                    monitor_id,
                    task_id: Some(task_id),
                    result: Box::new(result),
                }),
            (Self::Discovery { run_id, task_id }, result) => {
                let (hosts, error) = match result {
                    Ok(value) => (Vec::deserialize(value).unwrap_or_default(), None),
                    Err(error) => (Vec::new(), Some(error.message.clone())),
                };
                Some(AgentEvent::DiscoveryResult {
                    result: Box::new(ProbeDiscoveryResultPayload {
                        run_id,
                        task_id: Some(task_id),
                        hosts,
                        error,
                    }),
                })
            }
            _ => None,
        }
    }
}

const fn is_long_running(command: &Command) -> bool {
    matches!(
        command,
        Command::Docker {
            call: DockerCall::FollowLogs { .. }
                | DockerCall::ImageBuild { .. }
                | DockerCall::StackDeploy { .. }
                | DockerCall::PullImage { .. }
                | DockerCall::Compose { .. }
                | DockerCall::UpdateContainer { .. }
                | DockerCall::RunnerStart { .. }
        } | Command::NativeRunner {
            call: NativeRunnerCall::Start { .. }
        } | Command::Throughput { .. }
            | Command::Discovery { .. }
    )
}

const fn is_runner_wait(command: &Command) -> bool {
    matches!(
        command,
        Command::Docker {
            call: DockerCall::RunnerWait { .. }
        } | Command::NativeRunner {
            call: NativeRunnerCall::Wait { .. }
        }
    )
}

const fn is_droppable_stream(command: &Command) -> bool {
    matches!(
        command,
        Command::Docker {
            call: DockerCall::FollowLogs { .. }
        }
    )
}

async fn handshake(
    hello: Hello,
    envelopes: &mpsc::Sender<Envelope>,
    incoming: &mut mpsc::Receiver<WireFrame>,
    stop: &CancellationToken,
) -> Result<Welcome, SessionError> {
    if envelopes
        .send(Envelope::new(Body::Hello(hello)))
        .await
        .is_err()
    {
        return Err(SessionError::Closed);
    }
    let frame = tokio::select! {
        biased;
        () = stop.cancelled() => return Err(SessionError::Closed),
        res = tokio::time::timeout(WELCOME_TIMEOUT, incoming.recv()) => res,
    };
    match frame {
        Ok(Some(WireFrame::Text(text))) => {
            match Envelope::decode(&text).map(|envelope| envelope.body) {
                Ok(Body::Welcome(welcome)) => Ok(welcome),
                _ => Err(SessionError::NoWelcome),
            }
        }
        Ok(Some(WireFrame::Binary(_))) | Err(_) => Err(SessionError::NoWelcome),
        Ok(None) => Err(SessionError::Closed),
    }
}

/// Apresenta-se, espera o `Welcome` e atende pedidos até o canal cair.
///
/// # Errors
///
/// Falha de apresentação. Depois dela, retorna `Ok` quando o canal cai.
pub async fn run(
    deps: SessionDeps,
    hello: Hello,
    incoming: mpsc::Receiver<WireFrame>,
    outgoing: mpsc::Sender<WireFrame>,
) -> Result<Welcome, SessionError> {
    run_with_shutdown(deps, hello, incoming, outgoing, CancellationToken::new()).await
}

/// Como [`run`], mas encerra o laço quando `shutdown` é cancelado.
///
/// # Errors
///
/// Falha de apresentação. Depois dela, retorna `Ok` quando o canal cai ou encerra.
pub async fn run_with_shutdown(
    deps: SessionDeps,
    hello: Hello,
    mut incoming: mpsc::Receiver<WireFrame>,
    outgoing: mpsc::Sender<WireFrame>,
    shutdown: CancellationToken,
) -> Result<Welcome, SessionError> {
    let (envelopes, to_send) = mpsc::channel::<Envelope>(64);
    let (tunnel_out, tunnel_frames) = mpsc::channel::<WireFrame>(TUNNEL_BUFFER);
    let loop_stop = shutdown.child_token();
    let writer = spawn_priority_writer(to_send, tunnel_frames, outgoing, loop_stop.clone());

    let firewall_read_allowed = hello
        .policy
        .iter()
        .any(|p| matches!(p, Permission::FirewallRead | Permission::Firewall));
    let welcome = match handshake(hello, &envelopes, &mut incoming, &loop_stop).await {
        Ok(welcome) => welcome,
        Err(error) => {
            writer.abort();
            return Err(error);
        }
    };
    tracing::info!(probe_id = welcome.probe_id, name = %welcome.name, "conectado à central");

    let refresh = Arc::new(Notify::new());
    let mut live = LivePublisher::new(deps.clone(), envelopes.clone());
    let mut fw_live = FirewallLivePublisher::new(deps.clone(), envelopes.clone());
    let limiter = Arc::new(Semaphore::new(MAX_CONCURRENT_REQUESTS));
    let stream_limiter = Arc::new(Semaphore::new(MAX_CONCURRENT_STREAMS));
    let runner_wait_limiter = Arc::new(Semaphore::new(MAX_RUNNER_WAITS));
    let tunnel_slots = Arc::new(Semaphore::new(MAX_TUNNELS));
    let mut in_flight: HashMap<Uuid, CancellationToken> = HashMap::new();
    let mut tunnel_routes: HashMap<Uuid, mpsc::Sender<Vec<u8>>> = HashMap::new();
    let (finished_tx, mut finished) = mpsc::unbounded_channel::<Uuid>();
    // Cancelado quando o laço termina (canal caiu ou encerramento): distingue
    // essa causa do cancelamento pedido pela central (`Body::Cancel`).
    let session_closed = CancellationToken::new();
    let mut live_interval = welcome.live_interval_ms;
    let mut live_ticks: u32 = 0;
    let mut live_timer = live_ticker(live_interval);
    let mut fw_live_interval: u64 = 0;
    let mut fw_live_timer = live_ticker(0);
    // Nada foi enviado **nesta** conexão: o que a anterior mandou e a central
    // não confirmou sai de novo.
    let mut last_sent: u64 = 0;
    let mut flush_timer = tokio::time::interval(OUTBOX_FLUSH);
    flush_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            biased;
            () = loop_stop.cancelled() => break,
            frame = incoming.recv() => {
                let text = match frame {
                    Some(WireFrame::Text(text)) => text,
                    Some(WireFrame::Binary(bytes)) => {
                        route_tunnel_frame(&mut tunnel_routes, &in_flight, bytes);
                        continue;
                    }
                    None => break,
                };
                let Ok(envelope) = Envelope::decode(&text) else {
                    tracing::warn!("quadro inválido da central");
                    continue;
                };
                match envelope.body {
                    Body::Request { command: Command::SetLive { interval_ms }, .. } => {
                        live_interval = interval_ms;
                        live_timer = live_ticker(live_interval);
                        live_ticks = 0;
                        if live_interval == 0 {
                            live.stop();
                        }
                        send_control_nonblocking(
                            &envelopes,
                            Envelope::reply(
                                envelope.id,
                                Body::Response { outcome: Outcome::Ok { value: Value::Null } },
                            ),
                        );
                    }
                    Body::Request { command: Command::SetFirewallLive { interval_ms }, .. } => {
                        if interval_ms > 0 && !firewall_read_allowed {
                            send_control_nonblocking(
                                &envelopes,
                                Envelope::reply(
                                    envelope.id,
                                    Body::Response {
                                        outcome: Outcome::Err {
                                            error: RemoteError::new(
                                                ErrorCode::Forbidden,
                                                "A política deste host não libera a permissão 'firewall_read'",
                                            ),
                                        },
                                    },
                                ),
                            );
                        } else {
                            fw_live_interval = interval_ms;
                            fw_live_timer = live_ticker(fw_live_interval);
                            if fw_live_interval == 0 {
                                fw_live.stop();
                            }
                            send_control_nonblocking(
                                &envelopes,
                                Envelope::reply(
                                    envelope.id,
                                    Body::Response { outcome: Outcome::Ok { value: Value::Null } },
                                ),
                            );
                        }
                    }
                    Body::Request { deadline_ms, command } => {
                        let token = CancellationToken::new();
                        in_flight.insert(envelope.id, token.clone());
                        match TunnelEnd::of(&command) {
                            Some(end) => {
                                let (route, frames) = mpsc::channel(INBOUND_CAPACITY);
                                tunnel_routes.insert(envelope.id, route);
                                tokio::spawn(serve_tunnel(TunnelRequest {
                                    opener: deps.tunnels.clone(),
                                    slots: tunnel_slots.clone(),
                                    envelopes: envelopes.clone(),
                                    tunnel_out: tunnel_out.clone(),
                                    finished: finished_tx.clone(),
                                    id: envelope.id,
                                    end,
                                    frames,
                                    token,
                                }));
                            }
                            None => {
                                let chosen_limiter = if is_runner_wait(&command) {
                                    runner_wait_limiter.clone()
                                } else if is_long_running(&command) {
                                    stream_limiter.clone()
                                } else {
                                    limiter.clone()
                                };
                                tokio::spawn(handle_request(
                                    deps.clone(),
                                    envelopes.clone(),
                                    refresh.clone(),
                                    chosen_limiter,
                                    finished_tx.clone(),
                                    envelope.id,
                                    Duration::from_millis(deadline_ms),
                                    command,
                                    token,
                                    session_closed.clone(),
                                ));
                            }
                        }
                    }
                    Body::Cancel => {
                        if let Some(token) = in_flight.remove(&envelope.id) {
                            token.cancel();
                        }
                        tunnel_routes.remove(&envelope.id);
                    }
                    Body::DeliveryAck { seq } => {
                        deps.outbox.ack_through(seq.min(last_sent));
                        last_sent = send_deliveries(&deps.outbox, &envelopes, last_sent);
                    }
                    _ => {}
                }
            }
            Some(id) = finished.recv() => {
                in_flight.remove(&id);
                tunnel_routes.remove(&id);
            }
            _ = live_timer.tick(), if live_interval > 0 => {
                live.request(live_ticks.is_multiple_of(INVENTORY_EVERY), false);
                live_ticks = live_ticks.wrapping_add(1);
            }
            () = refresh.notified(), if live_interval > 0 => {
                live.request(true, true);
            }
            () = live.finished() => {
                live.collected(live_interval > 0);
            }
            _ = fw_live_timer.tick(), if fw_live_interval > 0 => {
                fw_live.request(fw_live_interval);
            }
            () = fw_live.finished() => {
                fw_live.collected();
            }
            () = deps.outbox.pushed() => {
                last_sent = send_deliveries(&deps.outbox, &envelopes, last_sent);
            }
            _ = flush_timer.tick() => {
                deps.outbox.save_acks();
                last_sent = send_deliveries(&deps.outbox, &envelopes, last_sent);
            }
        }
    }

    session_closed.cancel();
    for token in in_flight.into_values() {
        token.cancel();
    }
    live.stop();
    fw_live.stop();
    drop(tunnel_routes);
    drop(tunnel_out);
    drop(envelopes);
    writer.abort();
    Ok(welcome)
}

/// Envia um quadro de controle sem jamais bloquear o laço de leitura.
fn send_control_nonblocking(envelopes: &mpsc::Sender<Envelope>, envelope: Envelope) {
    if let Err(mpsc::error::TrySendError::Full(envelope)) = envelopes.try_send(envelope) {
        let envelopes = envelopes.clone();
        tokio::spawn(async move {
            let _ = envelopes.send(envelope).await;
        });
    }
}

fn live_ticker(interval_ms: u64) -> tokio::time::Interval {
    let period = Duration::from_millis(interval_ms.max(500));
    let mut ticker = tokio::time::interval(period);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    ticker
}

/// A coleta ao vivo, **fora** do laço que atende a central.
///
/// Ler status, containers e `stats` de cada container leva segundos (a
/// Engine espera uma segunda amostra para a CPU), e o inventário mais ainda.
/// Feita dentro do `select!`, ela segurava a leitura dos pedidos: uma
/// listagem ou um `stop` ficavam na fila até a coleta acabar e o navegador
/// desistia antes — a ação acontecia e a tela dizia "falha de conexão".
///
/// Uma coleta por vez: um tick que chega no meio dela é dispensado (a leitura
/// em curso já é a mais nova); um pedido de inventário ou de atualização
/// depois de uma mudança fica guardado e roda assim que ela termina.
struct LivePublisher {
    deps: SessionDeps,
    envelopes: mpsc::Sender<Envelope>,
    running: Option<tokio::task::JoinHandle<()>>,
    queued: Option<bool>,
}

impl LivePublisher {
    const fn new(deps: SessionDeps, envelopes: mpsc::Sender<Envelope>) -> Self {
        Self {
            deps,
            envelopes,
            running: None,
            queued: None,
        }
    }

    /// Pede uma coleta. `must_run` vale para depois de uma mudança: mesmo
    /// com outra em curso, uma nova roda em seguida.
    fn request(&mut self, with_inventory: bool, must_run: bool) {
        if self.running.is_none() {
            self.start(with_inventory);
        } else if with_inventory || must_run {
            self.queued = Some(self.queued.unwrap_or(false) || with_inventory);
        }
    }

    fn start(&mut self, with_inventory: bool) {
        let deps = self.deps.clone();
        let envelopes = self.envelopes.clone();
        self.running = Some(tokio::spawn(async move {
            publish_live(&deps, &envelopes, with_inventory).await;
        }));
    }

    /// Termina quando a coleta em curso acaba; sem coleta, nunca.
    async fn finished(&mut self) {
        match self.running.as_mut() {
            Some(handle) => {
                let _ = handle.await;
            }
            None => std::future::pending().await,
        }
    }

    /// A coleta acabou: roda a que ficou guardada, se a central ainda quer.
    fn collected(&mut self, enabled: bool) {
        self.running = None;
        if let Some(with_inventory) = self.queued.take() {
            if enabled {
                self.start(with_inventory);
            }
        }
    }

    fn stop(&mut self) {
        if let Some(handle) = self.running.take() {
            handle.abort();
        }
    }
}

async fn publish_live(
    deps: &SessionDeps,
    envelopes: &mpsc::Sender<Envelope>,
    with_inventory: bool,
) {
    if let Some(snapshot) = deps.live.live().await {
        let available = snapshot.status.available;
        let _ = envelopes
            .send(Envelope::new(Body::Event {
                event: AgentEvent::DockerLive {
                    snapshot: Box::new(snapshot),
                },
            }))
            .await;
        if !available || !with_inventory {
            return;
        }
    } else {
        return;
    }
    if let Some(snapshot) = deps.live.inventory().await {
        let _ = envelopes
            .send(Envelope::new(Body::Event {
                event: AgentEvent::DockerInventory {
                    snapshot: Box::new(snapshot),
                },
            }))
            .await;
    }
}

/// Publicador não-bloqueante de amostras ao vivo do firewall (`SetFirewallLive`).
/// Igual ao [`LivePublisher`]: roda fora do `select!` para nunca atrasar pedidos
/// de controle, com no máximo uma coleta em voo por vez.
struct FirewallLivePublisher {
    deps: SessionDeps,
    envelopes: mpsc::Sender<Envelope>,
    running: Option<tokio::task::JoinHandle<()>>,
}

impl FirewallLivePublisher {
    const fn new(deps: SessionDeps, envelopes: mpsc::Sender<Envelope>) -> Self {
        Self {
            deps,
            envelopes,
            running: None,
        }
    }

    fn request(&mut self, interval_ms: u64) {
        if self.running.is_some() {
            return;
        }
        let deps = self.deps.clone();
        let envelopes = self.envelopes.clone();
        self.running = Some(tokio::spawn(async move {
            if let Some(sample) = deps.live.firewall_live(interval_ms).await {
                let _ = envelopes
                    .send(Envelope::new(Body::Event {
                        event: AgentEvent::FirewallTrafficLive {
                            snapshot: Box::new(sample),
                        },
                    }))
                    .await;
            }
        }));
    }

    async fn finished(&mut self) {
        match self.running.as_mut() {
            Some(handle) => {
                let _ = handle.await;
            }
            None => std::future::pending().await,
        }
    }

    fn collected(&mut self) {
        self.running = None;
    }

    fn stop(&mut self) {
        if let Some(handle) = self.running.take() {
            handle.abort();
        }
    }
}

/// Envia o que cabe na janela sem bloquear o laço de leitura e devolve a última
/// sequência enviada. Nada sai do buffer aqui: quem tira é a confirmação.
fn send_deliveries(outbox: &Outbox, envelopes: &mpsc::Sender<Envelope>, last_sent: u64) -> u64 {
    let mut sent = last_sent;
    for pending in outbox.next_batch(last_sent, DELIVERY_WINDOW, DELIVERY_WINDOW_BYTES) {
        let delivery = Envelope::reply(
            pending.id,
            Body::Delivery {
                seq: pending.seq,
                event: pending.event,
            },
        );
        if envelopes.try_send(delivery).is_err() {
            break;
        }
        sent = pending.seq;
    }
    sent
}

/// Monitor e varredura chegam à central só pela entrega confirmada: o resultado
/// vai ao buffer antes de o pedido ser respondido, e a resposta vira um aviso
/// de fim (`null`). Um caminho só — os dois juntos gravariam em paralelo.
async fn hand_over(
    outbox: &Outbox,
    replay: Replay,
    result: Result<Value, RemoteError>,
) -> Result<Value, RemoteError> {
    let Some(event) = replay.event(&result) else {
        return result;
    };
    if outbox.push(event).await {
        Ok(Value::Null)
    } else {
        Err(RemoteError::new(
            ErrorCode::Validation,
            "O resultado é grande demais para o canal: divida a faixa da varredura",
        ))
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_request(
    deps: SessionDeps,
    envelopes: mpsc::Sender<Envelope>,
    refresh: Arc<Notify>,
    limiter: Arc<Semaphore>,
    finished: mpsc::UnboundedSender<Uuid>,
    id: Uuid,
    deadline: Duration,
    command: Command,
    token: CancellationToken,
    session_closed: CancellationToken,
) {
    let deadline_at = tokio::time::Instant::now() + deadline.max(Duration::from_secs(1));
    let _permit = tokio::select! {
        biased;
        () = token.cancelled() => {
            let _ = finished.send(id);
            return;
        }
        () = tokio::time::sleep_until(deadline_at) => {
            let _ = finished.send(id);
            let _ = envelopes
                .send(Envelope::reply(
                    id,
                    Body::Response {
                        outcome: Err::<Value, RemoteError>(RemoteError::timeout()).into(),
                    },
                ))
                .await;
            return;
        }
        permit = limiter.acquire_owned() => match permit {
            Ok(permit) => permit,
            Err(_) => {
                let _ = finished.send(id);
                return;
            }
        }
    };
    let replay = Replay::of(&command);
    let mutates =
        command.permission() != Permission::Read && matches!(command, Command::Docker { .. });
    let droppable_chunks = is_droppable_stream(&command);

    let (chunks, mut chunk_rx) = mpsc::unbounded_channel::<Value>();
    let exec_cancel = token.child_token();
    let mut forward = {
        let envelopes = envelopes.clone();
        let cancel = exec_cancel.clone();
        tokio::spawn(async move {
            loop {
                let data = tokio::select! {
                    biased;
                    () = cancel.cancelled() => break,
                    item = chunk_rx.recv() => match item {
                        Some(data) => data,
                        None => break,
                    },
                };
                let frame = Envelope::reply(id, Body::Chunk { data });
                if droppable_chunks {
                    match envelopes.try_send(frame) {
                        Ok(()) | Err(mpsc::error::TrySendError::Full(_)) => {}
                        Err(mpsc::error::TrySendError::Closed(_)) => break,
                    }
                } else if envelopes.send(frame).await.is_err() {
                    break;
                }
            }
        })
    };
    let result = match tokio::time::timeout_at(
        deadline_at,
        deps.executor.execute(command, chunks, exec_cancel.clone()),
    )
    .await
    {
        Ok(result) => result,
        Err(_) => {
            exec_cancel.cancel();
            Err(RemoteError::timeout())
        }
    };
    if exec_cancel.is_cancelled() {
        if tokio::time::timeout(CHUNK_FORWARD_GRACE, &mut forward)
            .await
            .is_err()
        {
            forward.abort();
        }
    } else {
        let _ = forward.await;
    }
    let _ = finished.send(id);
    if token.is_cancelled() && (result.is_err() || !session_closed.is_cancelled()) {
        // Cancelado pela central, que já desistiu — ou é só o erro do próprio
        // cancelamento, porque o canal caiu. Timeout local não cancela `token`
        // e ainda avisa a central.
        return;
    }
    let result = hand_over(&deps.outbox, replay, result).await;
    if mutates && result.is_ok() {
        refresh.notify_one();
    }
    let _ = envelopes
        .send(Envelope::reply(
            id,
            Body::Response {
                outcome: result.into(),
            },
        ))
        .await;
}

/// Entrega um quadro binário cru à ponte dele sem descomprimir no laço do
/// WebSocket. Quem estoura a janela de crédito perde a ponte e tem o token
/// cancelado — é violação do protocolo, não carga.
fn route_tunnel_frame(
    routes: &mut HashMap<Uuid, mpsc::Sender<Vec<u8>>>,
    in_flight: &HashMap<Uuid, CancellationToken>,
    bytes: Vec<u8>,
) {
    let Some(id) = TunnelFrame::peek_id(&bytes) else {
        tracing::warn!("quadro de ponte inválido da central");
        return;
    };
    if let Some(route) = routes.get(&id) {
        if route.try_send(bytes).is_err() {
            tracing::warn!("ponte excedeu a janela de crédito; encerrada");
            routes.remove(&id);
            if let Some(token) = in_flight.get(&id) {
                token.cancel();
            }
        }
    }
}

/// A ponta local que a ponte liga ao canal.
enum TunnelEnd {
    Database {
        host: String,
        port: u16,
    },
    Volume {
        name: String,
    },
    /// A imagem compilada aqui, a caminho do registry da central (ADR 023).
    Artifact {
        artifact: Uuid,
    },
    /// Uma imagem do registry da central, a caminho do Docker daqui (ADR 022).
    Import {
        request: ImageImportRequest,
    },
    /// Uma imagem daqui, a caminho de outro servidor (ADR 026).
    ImageSave {
        request: ImageSaveRequest,
    },
    /// Um volume de outro servidor, a caminho do Docker daqui (ADR 026).
    VolumeImport {
        request: VolumeImportRequest,
    },
    /// Uma passada do `rsync` entre servidores (ADR 026).
    VolumeSync {
        request: VolumeSyncRequest,
    },
}

impl TunnelEnd {
    /// A ponta pedida, quando o comando é uma ponte.
    fn of(command: &Command) -> Option<Self> {
        match command {
            Command::DatabaseTunnel { host, port } => Some(Self::Database {
                host: host.clone(),
                port: *port,
            }),
            Command::VolumeExport { name } => Some(Self::Volume { name: name.clone() }),
            Command::ImageExport { artifact } => Some(Self::Artifact {
                artifact: *artifact,
            }),
            Command::ImageImport { request } => Some(Self::Import {
                request: request.clone(),
            }),
            Command::ImageSave { request } => Some(Self::ImageSave {
                request: request.clone(),
            }),
            Command::VolumeImport { request } => Some(Self::VolumeImport {
                request: request.clone(),
            }),
            Command::VolumeSync { request } => Some(Self::VolumeSync {
                request: request.clone(),
            }),
            _ => None,
        }
    }

    async fn open(&self, opener: &dyn TunnelOpener) -> Result<TunnelStream, RemoteError> {
        match self {
            Self::Database { host, port } => opener.open(host, *port).await,
            Self::Volume { name } => opener.open_volume(name).await,
            Self::Artifact { artifact } => opener.open_artifact(*artifact).await,
            Self::Import { request } => opener.open_import(request).await,
            Self::ImageSave { request } => opener.open_image_save(request).await,
            Self::VolumeImport { request } => opener.open_volume_import(request).await,
            Self::VolumeSync { request } => opener.open_volume_sync(request).await,
        }
    }
}

/// O que atender uma ponte precisa.
struct TunnelRequest {
    opener: Arc<dyn TunnelOpener>,
    slots: Arc<Semaphore>,
    envelopes: mpsc::Sender<Envelope>,
    tunnel_out: mpsc::Sender<WireFrame>,
    finished: mpsc::UnboundedSender<Uuid>,
    id: Uuid,
    end: TunnelEnd,
    frames: mpsc::Receiver<Vec<u8>>,
    token: CancellationToken,
}

/// Abre a ponta local, avisa "aberta" e bombeia até o fim. A resposta leva os
/// totais; cancelada pela central, não há resposta.
async fn serve_tunnel(request: TunnelRequest) {
    let TunnelRequest {
        opener,
        slots,
        envelopes,
        tunnel_out,
        finished,
        id,
        end,
        frames,
        token,
    } = request;
    let result = async {
        let _slot = slots.try_acquire_owned().map_err(|_| {
            RemoteError::new(
                ErrorCode::Conflict,
                format!("Este agente já tem {MAX_TUNNELS} pontes abertas; tente em seguida"),
            )
        })?;
        let stream = tokio::select! {
            biased;
            () = token.cancelled() => return Err(RemoteError::cancelled()),
            opened = end.open(opener.as_ref()) => opened?,
        };
        envelopes
            .send(Envelope::reply(
                id,
                Body::Chunk {
                    data: serde_json::json!({ "opened": true }),
                },
            ))
            .await
            .map_err(|_| RemoteError::disconnected())?;
        let totals = pump_raw(id, stream, frames, tunnel_out, token.clone())
            .await
            .map_err(|error| RemoteError::new(ErrorCode::Unavailable, error.to_string()))?;
        Ok(serde_json::json!({
            "sent": totals.sent,
            "sentOnWire": totals.sent_on_wire,
            "received": totals.received,
        }))
    }
    .await;
    let _ = finished.send(id);
    if token.is_cancelled() {
        return;
    }
    let _ = envelopes
        .send(Envelope::reply(
            id,
            Body::Response {
                outcome: result.into(),
            },
        ))
        .await;
}

/// Destino do amostrador no agente: o minuto fechado entra no buffer e sai
/// na próxima descarga (ou na próxima conexão).
pub struct OutboxSink(pub Arc<Outbox>);

#[async_trait]
impl super::sampler::RollupSink for OutboxSink {
    async fn accept(&self, rollup: crate::services::telemetry::rollup::MetricsRollup) {
        self.0
            .push(AgentEvent::MetricsRollup {
                rollup: Box::new(rollup),
            })
            .await;
    }

    async fn accept_firewall(&self, payload: FirewallTrafficRollupPayload) {
        self.0
            .push(AgentEvent::FirewallTrafficRollup {
                rollup: Box::new(payload),
            })
            .await;
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::services::agents::protocol::{Capability, DockerCall, PROTOCOL_VERSION};

    /// Coleta que nunca termina: a Engine travada num `stats`.
    struct StuckLive;

    #[async_trait]
    impl LiveSource for StuckLive {
        async fn live(&self) -> Option<DockerLiveSnapshot> {
            std::future::pending().await
        }

        async fn inventory(&self) -> Option<DockerInventorySnapshot> {
            std::future::pending().await
        }
    }

    struct ListsNothing;

    #[async_trait]
    impl CommandExecutor for ListsNothing {
        async fn execute(
            &self,
            _command: Command,
            _chunks: mpsc::UnboundedSender<Value>,
            _cancel: CancellationToken,
        ) -> Result<Value, RemoteError> {
            Ok(json!([]))
        }
    }

    struct NoTunnels;

    #[async_trait]
    impl TunnelOpener for NoTunnels {
        async fn open(&self, _host: &str, _port: u16) -> Result<TunnelStream, RemoteError> {
            Err(RemoteError::new(ErrorCode::Unsupported, "sem ponte"))
        }

        async fn open_volume(&self, _name: &str) -> Result<TunnelStream, RemoteError> {
            Err(RemoteError::new(ErrorCode::Unsupported, "sem ponte"))
        }
    }

    fn hello() -> Hello {
        Hello {
            protocol: PROTOCOL_VERSION,
            agent_version: "0.1.0".into(),
            hostname: "srv".into(),
            os: "Debian".into(),
            arch: "x86_64".into(),
            in_container: false,
            policy: vec![Permission::Read],
            docker: Capability::default(),
            compose: Capability::default(),
        }
    }

    fn text(envelope: &Envelope) -> WireFrame {
        WireFrame::Text(envelope.encode().expect("quadro"))
    }

    #[tokio::test]
    async fn pedido_da_central_nao_espera_a_coleta_ao_vivo() {
        let (to_agent, incoming) = mpsc::channel(16);
        let (outgoing, mut from_agent) = mpsc::channel(16);
        let deps = SessionDeps {
            executor: Arc::new(ListsNothing),
            outbox: Arc::new(Outbox::in_memory(10)),
            live: Arc::new(StuckLive),
            tunnels: Arc::new(NoTunnels),
        };
        let agent = tokio::spawn(run(deps, hello(), incoming, outgoing));

        // Hello → Welcome com o ao vivo ligado: o primeiro tick dispara na
        // hora e a coleta trava.
        from_agent.recv().await.expect("hello");
        to_agent
            .send(text(&Envelope::new(Body::Welcome(Welcome {
                probe_id: 1,
                name: "srv".into(),
                live_interval_ms: 500,
            }))))
            .await
            .expect("welcome");
        tokio::time::sleep(Duration::from_millis(50)).await;

        let request = Envelope::new(Body::Request {
            deadline_ms: 5_000,
            command: Command::Docker {
                call: DockerCall::ListContainers,
            },
        });
        to_agent.send(text(&request)).await.expect("pedido");

        let answered = tokio::time::timeout(Duration::from_secs(2), async {
            while let Some(WireFrame::Text(text)) = from_agent.recv().await {
                let envelope = Envelope::decode(&text).expect("quadro do agente");
                if envelope.id == request.id {
                    return Some(envelope.body);
                }
            }
            None
        })
        .await
        .expect("a resposta não pode esperar a coleta ao vivo terminar");
        assert!(matches!(
            answered,
            Some(Body::Response {
                outcome: Outcome::Ok { .. }
            })
        ));

        drop(to_agent);
        let _ = tokio::time::timeout(Duration::from_secs(2), agent).await;
    }

    struct SlowFollowFastList;

    #[async_trait]
    impl CommandExecutor for SlowFollowFastList {
        async fn execute(
            &self,
            command: Command,
            _chunks: mpsc::UnboundedSender<Value>,
            cancel: CancellationToken,
        ) -> Result<Value, RemoteError> {
            match command {
                Command::Docker {
                    call: DockerCall::FollowLogs { .. },
                } => {
                    cancel.cancelled().await;
                    Err(RemoteError::cancelled())
                }
                Command::Docker {
                    call: DockerCall::Status,
                } => {
                    std::future::pending::<()>().await;
                    unreachable!()
                }
                _ => Ok(json!(["ok"])),
            }
        }
    }

    #[tokio::test]
    async fn follow_logs_lotado_nao_trava_pedidos_rapidos() {
        let (to_agent, incoming) = mpsc::channel(32);
        let (outgoing, mut from_agent) = mpsc::channel(32);
        let deps = SessionDeps {
            executor: Arc::new(SlowFollowFastList),
            outbox: Arc::new(Outbox::in_memory(10)),
            live: Arc::new(NoLiveSource),
            tunnels: Arc::new(NoTunnels),
        };
        let agent = tokio::spawn(run(deps, hello(), incoming, outgoing));

        from_agent.recv().await.expect("hello");
        to_agent
            .send(text(&Envelope::new(Body::Welcome(Welcome {
                probe_id: 1,
                name: "srv".into(),
                live_interval_ms: 0,
            }))))
            .await
            .expect("welcome");

        // Lotar todos os slots de stream com FollowLogs em aberto.
        for i in 0..MAX_CONCURRENT_STREAMS {
            let follow = Envelope::new(Body::Request {
                deadline_ms: 60_000,
                command: Command::Docker {
                    call: DockerCall::FollowLogs {
                        id: format!("c-{i}"),
                        tail: "10".into(),
                    },
                },
            });
            to_agent.send(text(&follow)).await.expect("follow");
        }
        tokio::time::sleep(Duration::from_millis(30)).await;

        let list = Envelope::new(Body::Request {
            deadline_ms: 5_000,
            command: Command::Docker {
                call: DockerCall::ListContainers,
            },
        });
        to_agent.send(text(&list)).await.expect("list");

        let answered = tokio::time::timeout(Duration::from_secs(2), async {
            while let Some(WireFrame::Text(raw)) = from_agent.recv().await {
                let env = Envelope::decode(&raw).expect("quadro");
                if env.id == list.id {
                    return Some(env.body);
                }
            }
            None
        })
        .await
        .expect("pedido rápido não pode esperar FollowLogs");
        assert!(matches!(
            answered,
            Some(Body::Response {
                outcome: Outcome::Ok { .. }
            })
        ));

        drop(to_agent);
        let _ = tokio::time::timeout(Duration::from_secs(2), agent).await;
    }

    struct EndlessRunnerWait;

    #[async_trait]
    impl CommandExecutor for EndlessRunnerWait {
        async fn execute(
            &self,
            command: Command,
            _chunks: mpsc::UnboundedSender<Value>,
            cancel: CancellationToken,
        ) -> Result<Value, RemoteError> {
            if is_runner_wait(&command) {
                cancel.cancelled().await;
                return Err(RemoteError::cancelled());
            }
            Ok(json!(["ok"]))
        }
    }

    #[tokio::test]
    async fn runners_no_teto_do_host_nao_travam_as_operacoes_longas() {
        let (to_agent, incoming) = mpsc::channel(64);
        let (outgoing, mut from_agent) = mpsc::channel(64);
        let deps = SessionDeps {
            executor: Arc::new(EndlessRunnerWait),
            outbox: Arc::new(Outbox::in_memory(10)),
            live: Arc::new(NoLiveSource),
            tunnels: Arc::new(NoTunnels),
        };
        let agent = tokio::spawn(run(deps, hello(), incoming, outgoing));

        from_agent.recv().await.expect("hello");
        to_agent
            .send(text(&Envelope::new(Body::Welcome(Welcome {
                probe_id: 1,
                name: "srv".into(),
                live_interval_ms: 0,
            }))))
            .await
            .expect("welcome");

        for i in 0..MAX_RUNNERS_PER_HOST {
            let wait = Envelope::new(Body::Request {
                deadline_ms: 60_000,
                command: Command::Docker {
                    call: DockerCall::RunnerWait {
                        name: format!("netmonitor-ci-1-{i}"),
                    },
                },
            });
            to_agent.send(text(&wait)).await.expect("wait");
        }
        let pull = Envelope::new(Body::Request {
            deadline_ms: 5_000,
            command: Command::Docker {
                call: DockerCall::PullImage {
                    image: "nginx:1".into(),
                    registry: None,
                },
            },
        });
        to_agent.send(text(&pull)).await.expect("pull");

        let answered = tokio::time::timeout(Duration::from_secs(2), async {
            while let Some(WireFrame::Text(raw)) = from_agent.recv().await {
                let env = Envelope::decode(&raw).expect("quadro");
                if env.id == pull.id {
                    return Some(env.body);
                }
            }
            None
        })
        .await
        .expect("operação longa não pode esperar os RunnerWait");
        assert!(matches!(
            answered,
            Some(Body::Response {
                outcome: Outcome::Ok { .. }
            })
        ));

        drop(to_agent);
        let _ = tokio::time::timeout(Duration::from_secs(2), agent).await;
    }

    #[tokio::test]
    async fn timeout_local_ainda_responde_erro_timeout() {
        let (to_agent, incoming) = mpsc::channel(16);
        let (outgoing, mut from_agent) = mpsc::channel(16);
        let deps = SessionDeps {
            executor: Arc::new(SlowFollowFastList),
            outbox: Arc::new(Outbox::in_memory(10)),
            live: Arc::new(NoLiveSource),
            tunnels: Arc::new(NoTunnels),
        };
        let agent = tokio::spawn(run(deps, hello(), incoming, outgoing));

        from_agent.recv().await.expect("hello");
        to_agent
            .send(text(&Envelope::new(Body::Welcome(Welcome {
                probe_id: 1,
                name: "srv".into(),
                live_interval_ms: 0,
            }))))
            .await
            .expect("welcome");

        let req = Envelope::new(Body::Request {
            deadline_ms: 1_000,
            command: Command::Docker {
                call: DockerCall::Status,
            },
        });
        to_agent.send(text(&req)).await.expect("pedido");

        let answered = tokio::time::timeout(Duration::from_secs(3), async {
            while let Some(WireFrame::Text(raw)) = from_agent.recv().await {
                let env = Envelope::decode(&raw).expect("quadro");
                if env.id == req.id {
                    return Some(env.body);
                }
            }
            None
        })
        .await
        .expect("timeout local precisa responder à central");
        assert!(matches!(
            answered,
            Some(Body::Response {
                outcome: Outcome::Err { error }
            }) if error.code == ErrorCode::Timeout
        ));

        drop(to_agent);
        let _ = tokio::time::timeout(Duration::from_secs(2), agent).await;
    }

    /// Monitor que termina depois de o canal cair (e ignora o cancelamento,
    /// como o executor real).
    struct SlowMonitor;

    #[async_trait]
    impl CommandExecutor for SlowMonitor {
        async fn execute(
            &self,
            _command: Command,
            _chunks: mpsc::UnboundedSender<Value>,
            _cancel: CancellationToken,
        ) -> Result<Value, RemoteError> {
            tokio::time::sleep(Duration::from_millis(200)).await;
            let now = chrono::Utc::now();
            Ok(serde_json::to_value(CheckResult {
                success: true,
                status: crate::services::monitoring::contracts::MonitorStatus::Up,
                started_at: now,
                finished_at: now,
                duration_ms: 1,
                message: None,
                metrics: Vec::new(),
                data: Value::Null,
            })
            .expect("resultado"))
        }
    }

    #[tokio::test]
    async fn resultado_de_monitor_apos_queda_do_canal_vai_para_o_buffer() {
        let (to_agent, incoming) = mpsc::channel(16);
        let (outgoing, mut from_agent) = mpsc::channel(16);
        let outbox = Arc::new(Outbox::in_memory(10));
        let deps = SessionDeps {
            executor: Arc::new(SlowMonitor),
            outbox: outbox.clone(),
            live: Arc::new(NoLiveSource),
            tunnels: Arc::new(NoTunnels),
        };
        let agent = tokio::spawn(run(deps, hello(), incoming, outgoing));

        from_agent.recv().await.expect("hello");
        to_agent
            .send(text(&Envelope::new(Body::Welcome(Welcome {
                probe_id: 1,
                name: "srv".into(),
                live_interval_ms: 0,
            }))))
            .await
            .expect("welcome");
        let request = Envelope::new(Body::Request {
            deadline_ms: 5_000,
            command: Command::Monitor {
                task: agent_protocol::probes::ProbeTask {
                    id: "t-1".into(),
                    monitor_id: 42,
                    task_type: "ping".into(),
                    timeout_ms: 1_000,
                    payload: Value::Null,
                },
            },
        });
        to_agent.send(text(&request)).await.expect("pedido");
        tokio::time::sleep(Duration::from_millis(30)).await;
        // O canal cai com o monitor em curso.
        drop(to_agent);
        let _ = tokio::time::timeout(Duration::from_secs(2), agent).await;

        let saved = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if !outbox.is_empty() {
                    return outbox.next_batch(0, 10, usize::MAX);
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("o resultado pronto não pode se perder");
        assert_eq!(saved.len(), 1);
        assert!(matches!(
            saved[0].event,
            AgentEvent::MonitorResult { monitor_id: 42, .. }
        ));
    }

    type Wire = (
        mpsc::Sender<WireFrame>,
        mpsc::Receiver<WireFrame>,
        tokio::task::JoinHandle<Result<Welcome, SessionError>>,
    );

    /// Uma conexão já apresentada, com o teste no lugar da central.
    async fn connected(outbox: &Arc<Outbox>) -> Wire {
        let (to_agent, incoming) = mpsc::channel(16);
        let (outgoing, mut from_agent) = mpsc::channel(16);
        let deps = SessionDeps {
            executor: Arc::new(ListsNothing),
            outbox: outbox.clone(),
            live: Arc::new(NoLiveSource),
            tunnels: Arc::new(NoTunnels),
        };
        let agent = tokio::spawn(run(deps, hello(), incoming, outgoing));
        from_agent.recv().await.expect("hello");
        to_agent
            .send(text(&Envelope::new(Body::Welcome(Welcome {
                probe_id: 1,
                name: "srv".into(),
                live_interval_ms: 0,
            }))))
            .await
            .expect("welcome");
        (to_agent, from_agent, agent)
    }

    async fn deliveries(
        from_agent: &mut mpsc::Receiver<WireFrame>,
        count: usize,
    ) -> Vec<(Uuid, u64)> {
        let mut received = Vec::new();
        while received.len() < count {
            let frame = tokio::time::timeout(Duration::from_secs(2), from_agent.recv())
                .await
                .expect("entrega a tempo");
            let Some(WireFrame::Text(raw)) = frame else {
                panic!("canal encerrado");
            };
            let envelope = Envelope::decode(&raw).expect("quadro");
            if let Body::Delivery { seq, .. } = envelope.body {
                received.push((envelope.id, seq));
            }
        }
        received
    }

    async fn outbox_with(count: i64) -> Arc<Outbox> {
        let outbox = Arc::new(Outbox::in_memory(1_000));
        for run_id in 0..count {
            outbox
                .push(AgentEvent::DiscoveryResult {
                    result: Box::new(ProbeDiscoveryResultPayload {
                        run_id,
                        task_id: None,
                        hosts: Vec::new(),
                        error: None,
                    }),
                })
                .await;
        }
        outbox
    }

    #[tokio::test]
    async fn resultado_vai_ao_buffer_antes_da_resposta_e_sobrevive_a_queda() {
        let outbox = Arc::new(Outbox::in_memory(10));
        let (to_agent, incoming) = mpsc::channel(16);
        let (outgoing, mut from_agent) = mpsc::channel(16);
        let deps = SessionDeps {
            executor: Arc::new(SlowMonitor),
            outbox: outbox.clone(),
            live: Arc::new(NoLiveSource),
            tunnels: Arc::new(NoTunnels),
        };
        let agent = tokio::spawn(run(deps, hello(), incoming, outgoing));
        from_agent.recv().await.expect("hello");
        to_agent
            .send(text(&Envelope::new(Body::Welcome(Welcome {
                probe_id: 1,
                name: "srv".into(),
                live_interval_ms: 0,
            }))))
            .await
            .expect("welcome");
        let request = Envelope::new(Body::Request {
            deadline_ms: 5_000,
            command: Command::Monitor {
                task: agent_protocol::probes::ProbeTask {
                    id: "t-1".into(),
                    monitor_id: 42,
                    task_type: "ping".into(),
                    timeout_ms: 1_000,
                    payload: Value::Null,
                },
            },
        });
        to_agent.send(text(&request)).await.expect("pedido");
        let (mut delivered, mut answered) = (false, false);
        while !(delivered && answered) {
            let frame = tokio::time::timeout(Duration::from_secs(2), from_agent.recv()).await;
            let Ok(Some(WireFrame::Text(raw))) = frame else {
                panic!("resultado a tempo");
            };
            match Envelope::decode(&raw).expect("quadro").body {
                Body::Delivery { .. } => delivered = true,
                Body::Response { outcome } => {
                    answered = true;
                    assert_eq!(outcome, Outcome::Ok { value: Value::Null });
                }
                _ => {}
            }
        }
        // Respondido e entregue, mas não confirmado: a queda não o perde.
        drop(to_agent);
        let _ = tokio::time::timeout(Duration::from_secs(2), agent).await;
        assert_eq!(outbox.len(), 1);
    }

    #[tokio::test]
    async fn falha_de_varredura_e_entregue_e_a_de_monitor_so_respondida() {
        let outbox = Outbox::in_memory(10);
        let failure = || Err(RemoteError::timeout());
        let discovery = Replay::Discovery {
            run_id: 1,
            task_id: "d-1".into(),
        };
        assert!(hand_over(&outbox, discovery, failure()).await.is_ok());
        assert_eq!(outbox.len(), 1);
        let monitor = Replay::Monitor {
            monitor_id: 1,
            task_id: "t-1".into(),
        };
        assert!(hand_over(&outbox, monitor, failure()).await.is_err());
        assert_eq!(outbox.len(), 1);
    }

    #[tokio::test]
    async fn o_que_a_central_nao_confirmou_sai_de_novo_com_a_mesma_identidade() {
        let outbox = outbox_with(3).await;
        let (to_agent, mut from_agent, agent) = connected(&outbox).await;
        let first = deliveries(&mut from_agent, 3).await;
        to_agent
            .send(text(&Envelope::new(Body::DeliveryAck { seq: first[0].1 })))
            .await
            .expect("confirmação");
        // O canal cai com duas entregas escritas no socket e não confirmadas.
        drop(to_agent);
        let _ = tokio::time::timeout(Duration::from_secs(2), agent).await;
        assert_eq!(outbox.len(), 2);

        let (_to_agent, mut from_agent, _agent) = connected(&outbox).await;
        assert_eq!(deliveries(&mut from_agent, 2).await, first[1..]);
    }

    #[tokio::test]
    async fn a_janela_espera_a_confirmacao_e_o_controle_continua_livre() {
        let total = DELIVERY_WINDOW + 5;
        let outbox = outbox_with(i64::try_from(total).expect("total")).await;
        let (to_agent, mut from_agent, _agent) = connected(&outbox).await;
        let first = deliveries(&mut from_agent, DELIVERY_WINDOW).await;

        // Janela cheia: o próximo quadro é a resposta, não outra entrega.
        let request = Envelope::new(Body::Request {
            deadline_ms: 5_000,
            command: Command::Docker {
                call: DockerCall::ListContainers,
            },
        });
        to_agent.send(text(&request)).await.expect("pedido");
        let Some(WireFrame::Text(raw)) = from_agent.recv().await else {
            panic!("resposta");
        };
        let answer = Envelope::decode(&raw).expect("quadro");
        assert_eq!(answer.id, request.id);

        let last = first.last().expect("lote").1;
        to_agent
            .send(text(&Envelope::new(Body::DeliveryAck { seq: last })))
            .await
            .expect("confirmação");
        assert_eq!(deliveries(&mut from_agent, 5).await.len(), 5);
        assert_eq!(outbox.len(), 5);
    }

    #[tokio::test]
    async fn confirmacao_alem_do_enviado_nao_apaga_o_que_nao_saiu() {
        let outbox = outbox_with(i64::try_from(DELIVERY_WINDOW + 3).expect("total")).await;
        let (to_agent, mut from_agent, _agent) = connected(&outbox).await;
        deliveries(&mut from_agent, DELIVERY_WINDOW).await;
        to_agent
            .send(text(&Envelope::new(Body::DeliveryAck { seq: u64::MAX })))
            .await
            .expect("confirmação");
        assert_eq!(deliveries(&mut from_agent, 3).await.len(), 3);
        assert_eq!(outbox.len(), 3);
    }

    #[test]
    fn native_runner_classificacao_de_semaforos() {
        use agent_protocol::docker::ci_runners::{NativeRunnerStartRequest, RunnerLimits};
        use agent_protocol::docker::stacks::Secret;

        let wait = Command::NativeRunner {
            call: NativeRunnerCall::Wait {
                name: "netmonitor-ci-1-win".into(),
            },
        };
        let start = Command::NativeRunner {
            call: NativeRunnerCall::Start {
                request: NativeRunnerStartRequest {
                    pool_id: 1,
                    name: "netmonitor-ci-1-win".into(),
                    jit_config: Secret::new("jit"),
                    limits: RunnerLimits::default(),
                    tool_cache: false,
                },
            },
        };
        let readiness = Command::NativeRunner {
            call: NativeRunnerCall::Readiness,
        };
        let list = Command::NativeRunner {
            call: NativeRunnerCall::List,
        };
        let stop = Command::NativeRunner {
            call: NativeRunnerCall::Stop {
                name: "netmonitor-ci-1-win".into(),
            },
        };

        assert!(is_runner_wait(&wait));
        assert!(!is_long_running(&wait));

        assert!(!is_runner_wait(&start));
        assert!(is_long_running(&start));

        for fast in [readiness, list, stop] {
            assert!(!is_runner_wait(&fast));
            assert!(!is_long_running(&fast));
        }
    }

    struct EndlessNativeWaitsAndStarts;

    #[async_trait]
    impl CommandExecutor for EndlessNativeWaitsAndStarts {
        async fn execute(
            &self,
            command: Command,
            _chunks: mpsc::UnboundedSender<Value>,
            cancel: CancellationToken,
        ) -> Result<Value, RemoteError> {
            match command {
                Command::NativeRunner {
                    call: NativeRunnerCall::Wait { .. } | NativeRunnerCall::Start { .. },
                } => {
                    cancel.cancelled().await;
                    Err(RemoteError::cancelled())
                }
                _ => Ok(json!(["ok"])),
            }
        }
    }

    #[tokio::test]
    async fn native_runner_wait_e_start_nao_travam_requisicoes_rapidas() {
        use agent_protocol::docker::ci_runners::{NativeRunnerStartRequest, RunnerLimits};
        use agent_protocol::docker::stacks::Secret;

        let (to_agent, incoming) = mpsc::channel(64);
        let (outgoing, mut from_agent) = mpsc::channel(64);
        let deps = SessionDeps {
            executor: Arc::new(EndlessNativeWaitsAndStarts),
            outbox: Arc::new(Outbox::in_memory(10)),
            live: Arc::new(NoLiveSource),
            tunnels: Arc::new(NoTunnels),
        };
        let agent = tokio::spawn(run(deps, hello(), incoming, outgoing));

        from_agent.recv().await.expect("hello");
        to_agent
            .send(text(&Envelope::new(Body::Welcome(Welcome {
                probe_id: 1,
                name: "win-srv".into(),
                live_interval_ms: 0,
            }))))
            .await
            .expect("welcome");

        // Lotar todos os slots de MAX_RUNNER_WAITS com NativeRunnerCall::Wait.
        for i in 0..MAX_RUNNERS_PER_HOST {
            let wait = Envelope::new(Body::Request {
                deadline_ms: 60_000,
                command: Command::NativeRunner {
                    call: NativeRunnerCall::Wait {
                        name: format!("netmonitor-ci-1-w{i}"),
                    },
                },
            });
            to_agent.send(text(&wait)).await.expect("wait");
        }
        // Lotar todos os slots de MAX_CONCURRENT_STREAMS com NativeRunnerCall::Start.
        for i in 0..MAX_CONCURRENT_STREAMS {
            let start = Envelope::new(Body::Request {
                deadline_ms: 60_000,
                command: Command::NativeRunner {
                    call: NativeRunnerCall::Start {
                        request: NativeRunnerStartRequest {
                            pool_id: 1,
                            name: format!("netmonitor-ci-1-s{i}"),
                            jit_config: Secret::new("jit"),
                            limits: RunnerLimits::default(),
                            tool_cache: false,
                        },
                    },
                },
            });
            to_agent.send(text(&start)).await.expect("start");
        }
        tokio::time::sleep(Duration::from_millis(30)).await;

        let readiness = Envelope::new(Body::Request {
            deadline_ms: 5_000,
            command: Command::NativeRunner {
                call: NativeRunnerCall::Readiness,
            },
        });
        to_agent.send(text(&readiness)).await.expect("readiness");

        let answered = tokio::time::timeout(Duration::from_secs(2), async {
            while let Some(WireFrame::Text(raw)) = from_agent.recv().await {
                let env = Envelope::decode(&raw).expect("quadro");
                if env.id == readiness.id {
                    return Some(env.body);
                }
            }
            None
        })
        .await
        .expect("pedido rápido não pode esperar Wait nem Start nativos");
        assert!(matches!(
            answered,
            Some(Body::Response {
                outcome: Outcome::Ok { .. }
            })
        ));

        drop(to_agent);
        let _ = tokio::time::timeout(Duration::from_secs(2), agent).await;
    }

    struct CountingFirewallLive(Arc<std::sync::atomic::AtomicUsize>);

    #[async_trait]
    impl LiveSource for CountingFirewallLive {
        async fn live(&self) -> Option<DockerLiveSnapshot> {
            None
        }

        async fn inventory(&self) -> Option<DockerInventorySnapshot> {
            None
        }

        async fn firewall_live(&self, interval_ms: u64) -> Option<FirewallTrafficLiveSample> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Some(FirewallTrafficLiveSample {
                collected_at: chrono::Utc::now(),
                interval_ms,
                conntrack_count: 1,
                conntrack_max: 65536,
                conntrack_accounting: true,
                flows: Vec::new(),
                rule_counters: Vec::new(),
                dropped_packets: 0,
                rejected_packets: 0,
                syn_packets: 0,
                udp_packets: 0,
                icmp_packets: 0,
                invalid_packets: 0,
            })
        }
    }

    #[tokio::test]
    async fn set_firewall_live_recusa_sem_permissao_e_aceita_com_firewall_read() {
        // 1. Sem `firewall_read` (política padrão): recusa com `Forbidden` e não coleta.
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (to_agent, incoming) = mpsc::channel(16);
        let (outgoing, mut from_agent) = mpsc::channel(16);
        let deps = SessionDeps {
            executor: Arc::new(ListsNothing),
            outbox: Arc::new(Outbox::in_memory(10)),
            live: Arc::new(CountingFirewallLive(calls.clone())),
            tunnels: Arc::new(NoTunnels),
        };
        let agent = tokio::spawn(run(deps, hello(), incoming, outgoing));

        from_agent.recv().await.expect("hello");
        to_agent
            .send(text(&Envelope::new(Body::Welcome(Welcome {
                probe_id: 1,
                name: "srv".into(),
                live_interval_ms: 0,
            }))))
            .await
            .expect("welcome");

        let req = Envelope::new(Body::Request {
            deadline_ms: 5_000,
            command: Command::SetFirewallLive { interval_ms: 500 },
        });
        to_agent.send(text(&req)).await.expect("set_fw_live");
        let reply = tokio::time::timeout(Duration::from_secs(2), async {
            while let Some(WireFrame::Text(raw)) = from_agent.recv().await {
                let env = Envelope::decode(&raw).expect("quadro");
                if env.id == req.id {
                    return Some(env.body);
                }
            }
            None
        })
        .await
        .expect("resposta");
        assert!(matches!(
            reply,
            Some(Body::Response {
                outcome: Outcome::Err { error }
            }) if error.code == ErrorCode::Forbidden
        ));
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "sem firewall_read nunca pode acionar firewall_live"
        );
        drop(to_agent);
        let _ = tokio::time::timeout(Duration::from_secs(2), agent).await;

        // 2. Com `firewall_read` em `AGENT_ALLOW`: aceita e publica `FirewallTrafficLive`.
        let calls_ok = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (to_agent, incoming) = mpsc::channel(16);
        let (outgoing, mut from_agent) = mpsc::channel(16);
        let mut allowed_hello = hello();
        allowed_hello.policy.push(Permission::FirewallRead);
        let deps_ok = SessionDeps {
            executor: Arc::new(ListsNothing),
            outbox: Arc::new(Outbox::in_memory(10)),
            live: Arc::new(CountingFirewallLive(calls_ok.clone())),
            tunnels: Arc::new(NoTunnels),
        };
        let agent = tokio::spawn(run(deps_ok, allowed_hello, incoming, outgoing));

        from_agent.recv().await.expect("hello");
        to_agent
            .send(text(&Envelope::new(Body::Welcome(Welcome {
                probe_id: 1,
                name: "srv".into(),
                live_interval_ms: 0,
            }))))
            .await
            .expect("welcome");

        let req_ok = Envelope::new(Body::Request {
            deadline_ms: 5_000,
            command: Command::SetFirewallLive { interval_ms: 500 },
        });
        to_agent.send(text(&req_ok)).await.expect("set_fw_live ok");

        let mut got_ok = false;
        let mut got_live_event = false;
        let _ = tokio::time::timeout(Duration::from_secs(2), async {
            while let Some(WireFrame::Text(raw)) = from_agent.recv().await {
                let env = Envelope::decode(&raw).expect("quadro");
                if env.id == req_ok.id
                    && matches!(
                        env.body,
                        Body::Response {
                            outcome: Outcome::Ok { .. }
                        }
                    )
                {
                    got_ok = true;
                } else if matches!(
                    env.body,
                    Body::Event {
                        event: AgentEvent::FirewallTrafficLive { .. }
                    }
                ) {
                    got_live_event = true;
                }
                if got_ok && got_live_event {
                    break;
                }
            }
        })
        .await;
        assert!(
            got_ok,
            "SetFirewallLive deveria ser aceito com firewall_read"
        );
        assert!(
            got_live_event,
            "deveria emitir AgentEvent::FirewallTrafficLive"
        );
        assert!(calls_ok.load(std::sync::atomic::Ordering::SeqCst) >= 1);

        drop(to_agent);
        let _ = tokio::time::timeout(Duration::from_secs(2), agent).await;
    }
}
