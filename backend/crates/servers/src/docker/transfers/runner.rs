//! As etapas de uma migração, a decisão do operador e o desfazer (ADR 026
//! §3 e §5).
//!
//! ```text
//! Conferir ─▶ Preparar destino ─▶ [Parar origem] ─▶ Copiar volumes ─▶ Subir destino ─▶ Decidir
//! ```
//!
//! * **Conferir** ([`plan`]) é só leitura e roda de novo no começo: o que o
//!   operador viu pode ter mudado.
//! * Uma falha em qualquer etapa **devolve a origem** (política de reinício e
//!   containers que rodavam) e tira do destino o que a migração criou. Se a
//!   origem não responde, a migração segue `running`, sem sinal de vida e com
//!   o motivo no `error`: a rotina tenta devolvê-la de novo.
//! * Nada sai do destino antes de a origem ser conferida: ele pode ser a única
//!   cópia que sobrou.
//! * Depois do destino no ar, nada é derrubado sem o operador. Derrubar a
//!   origem a deixa **guardada** (parada, sem reiniciar sozinha, com os
//!   volumes) até o prazo ou até o operador limpar; remover de vez é outro
//!   passo, com o nome do projeto digitado.
//!
//! O processo da API nunca executa `docker`: cada passo é um comando fechado
//! ao agente do host (ADR 014).

use std::{
    collections::{BTreeSet, HashSet},
    future::Future,
    sync::{LazyLock, Mutex},
    time::Duration,
};

use chrono::Utc;
use loco_rs::app::AppContext;
use serde_json::Value;
use tokio::sync::mpsc;

use agent_protocol::docker::{
    stacks::{
        validate_project, Secret, StackChunk, StackDeployRequest, StackFile, StackSource,
        StackStage,
    },
    transfers::TRANSFER_LABEL,
    ContainerAction, RestartPolicy,
};
use netmonitor_core::{
    models::docker_transfers,
    shared::errors::{AppError, AppResult},
};

use super::{
    compose_file, events, facts, followers, plan, relay, repository,
    repository::{Change, NewTransfer},
    rsync_image,
    synthesis::{self, compose_name},
    CopyMethod, SourceContainer, TransferKind, TransferMode, TransferSpec, TransferStage,
    TransferStatus, VolumeCopy, COMPOSE_FILE, DEFAULT_RETAIN_DAYS, MAX_RETAIN_DAYS,
    MAX_SCHEDULE_DAYS, SCHEDULE_TOLERANCE_MINUTES,
};
use crate::{
    backoff::{retry, PERSISTENT},
    deploys::console::{human_bytes, Console},
    docker::{
        compose::PROJECT_LABEL,
        engine,
        hosts::{self, DockerHost, HostKey},
        lifecycle_guard::refuse_auto_remove,
        DockerError,
    },
    heartbeat::Heartbeat,
    image_updates::{runs as image_runs, RunStatus},
    views::docker_transfers::{DockerTransferPlanView, DockerTransferView},
};

/// Teto do `up --wait` no destino.
const WAIT_TIMEOUT_SECS: u32 = 300;
/// Intervalo da rotina do líder: recupera as interrompidas, começa as
/// agendadas (a tolerância é contada em minutos) e avisa o prazo vencido da
/// origem guardada.
const ROUTINE_TICK: Duration = Duration::from_secs(60);
/// De quanto em quanto tempo uma migração em andamento grava o sinal de vida.
const HEARTBEAT_EVERY: Duration = Duration::from_secs(30);
/// Sem sinal de vida por este tempo, a migração em andamento é dada como
/// interrompida (seis sinais perdidos).
const STALE_AFTER: Duration = Duration::from_secs(3 * 60);
/// Por quanto tempo, depois da falha, a rotina ainda tenta devolver a origem.
const GIVE_UP_RETURN_AFTER: chrono::Duration = chrono::Duration::hours(24);
/// Separa, no `error`, o motivo da falha do aviso de que a origem não voltou.
const RETURN_PENDING: &str = " — a origem ainda não voltou";
/// No máximo quantas passadas quentes antes de parar a origem.
const MAX_HOT_PASSES: u32 = 3;
/// Uma rodada quente mais longa que isto deixa, em geral, diferença demais
/// para a passada final: vale mais uma, com a origem ainda no ar.
const HOT_PASS_REPEAT_ABOVE: Duration = Duration::from_secs(60);

/// Depois de `passes` rodadas quentes, a última levando `last`, faz mais uma?
/// A passada final leva, grosso modo, o que mudou durante a última quente:
/// uma rodada curta garante uma parada curta; uma longa, não.
fn another_hot_pass(passes: u32, last: Duration) -> bool {
    passes < MAX_HOT_PASSES && last > HOT_PASS_REPEAT_ABOVE
}

/// O que o operador pediu na conferência (e de novo ao confirmar).
#[derive(Debug, Clone)]
pub struct PlanRequest {
    pub kind: TransferKind,
    pub mode: TransferMode,
    pub source_host: HostKey,
    pub source_ref: String,
    pub target_host: HostKey,
    /// `None`: o nome da origem.
    pub target_project: Option<String>,
    /// O compose editado no assistente; `None` usa o reconstruído.
    pub compose: Option<String>,
    /// O `.env` editado no assistente; `None` usa o reconstruído.
    pub env: Option<String>,
    /// Como os volumes viajam.
    pub copy_method: CopyMethod,
}

/// O que o operador escolheu além do plano: o prazo da origem guardada, o
/// horário e o método de cópia.
#[derive(Debug, Clone, Default)]
pub struct StartOptions {
    /// Dias de "origem guardada"; `None` é até o operador limpar.
    pub retain_days: Option<u32>,
    /// `Some`: agenda para esse horário; `None`: começa agora.
    pub scheduled_for: Option<chrono::DateTime<Utc>>,
    pub user: Option<String>,
}

/// O horário pedido cabe? Entre agora (com um minuto de folga) e
/// [`MAX_SCHEDULE_DAYS`] dias.
///
/// # Errors
///
/// `Validation` fora da faixa.
pub fn validate_schedule(at: chrono::DateTime<Utc>, now: chrono::DateTime<Utc>) -> AppResult<()> {
    if at < now + chrono::Duration::minutes(1) {
        return Err(AppError::validation(
            "Agende para pelo menos um minuto à frente",
        ));
    }
    if at > now + chrono::Duration::days(MAX_SCHEDULE_DAYS) {
        return Err(AppError::validation(format!(
            "Agende para no máximo {MAX_SCHEDULE_DAYS} dias à frente"
        )));
    }
    Ok(())
}

/// Por que o `rsync` não roda num dos hosts: a central sem a imagem da
/// arquitetura dele (ou a arquitetura desconhecida, com o host fora do ar).
fn rsync_issue_for(hosts: &[&plan::HostFacts]) -> Option<String> {
    hosts
        .iter()
        .find_map(|host| match host.architecture.as_deref() {
            None => Some(format!(
                "Não deu para saber a arquitetura de {} (o servidor respondeu?)",
                host.name
            )),
            Some(arch) => rsync_image::available(arch)
                .err()
                .map(|error| format!("{}: {error}", host.name)),
        })
}

/// A conferência com o que ela usou, para o começo reaproveitar.
pub struct Planned {
    pub view: DockerTransferPlanView,
    source_host_key: String,
}

fn default_project(kind: TransferKind, source_ref: &str) -> String {
    match kind {
        TransferKind::Project => source_ref.to_string(),
        TransferKind::Container => compose_name(source_ref, "app"),
    }
}

/// Um container da origem no meio de uma atualização de imagem está sendo
/// trocado por outro: o que se copiasse agora não seria o que fica.
async fn updating_check(
    ctx: &AppContext,
    source: HostKey,
    spec: &TransferSpec,
) -> AppResult<Option<plan::PlanCheck>> {
    let updating: Vec<String> = image_runs::active_for_probes(&ctx.db, &[source.probe_id()])
        .await?
        .into_iter()
        .filter(|run| run.status == RunStatus::Running.as_str())
        .map(|run| run.container_name)
        .filter(|name| spec.containers.iter().any(|c| c.name == *name))
        .collect();
    Ok((!updating.is_empty()).then(|| plan::PlanCheck {
        level: plan::CheckLevel::Blocker,
        title: "A origem está recebendo uma imagem nova".into(),
        detail: Some(format!(
            "{}: espere a atualização terminar e confira de novo.",
            updating.join(", ")
        )),
    }))
}

/// Confere a migração pedida e propõe o compose e o `.env` do destino.
///
/// # Errors
///
/// `503` com a origem fora do ar; `404` sem o projeto ou o container;
/// `Validation` para o nome do projeto do destino.
pub async fn plan(ctx: &AppContext, request: &PlanRequest) -> AppResult<Planned> {
    let target_project = request
        .target_project
        .clone()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| default_project(request.kind, &request.source_ref));
    validate_project(&target_project).map_err(|error| AppError::validation(error.to_string()))?;
    if request.copy_method == CopyMethod::Rsync && request.mode != TransferMode::Move {
        return Err(AppError::validation(
            "A cópia em duas passadas (rsync) é do modo Mover: no Clonar a origem não para",
        ));
    }
    let source = hosts::resolve(ctx, request.source_host).map_err(|_| {
        AppError::service_unavailable("O agente da origem precisa estar conectado à central")
    })?;
    let (source_facts, protected) =
        facts::source(&source, request.kind, &request.source_ref).await?;
    let source_host = facts::host(ctx, request.source_host).await?;
    let header = format!(
        "# Reconstruído pelo NetMonitor a partir de {} {} em {}.\n\
         # Revise antes de mover: portas do host, pastas montadas e o .env.\n",
        match request.kind {
            TransferKind::Project => "o projeto",
            TransferKind::Container => "o container",
        },
        request.source_ref,
        source_host.name
    );
    let mut synthesized = synthesis::synthesize(&source_facts, &target_project, &header)?;
    // O tamanho de cada volume, quando a Engine mede (só para a estimativa).
    if let Ok(usage) = source.transfers.disk_usage().await {
        for copy in &mut synthesized.spec.volumes {
            copy.size_bytes = usage.volumes.get(&copy.source).copied();
        }
    }
    let compose = request
        .compose
        .clone()
        .unwrap_or_else(|| synthesized.compose.clone());
    let env = request
        .env
        .clone()
        .unwrap_or_else(|| synthesized.env.clone());
    let target = facts::target(ctx, request.target_host, &target_project).await?;
    let rsync_issue = if request.copy_method == CopyMethod::Rsync {
        rsync_issue_for(&[&source_host, &target.host])
    } else {
        None
    };
    let summary = compose_file::parse(&compose);
    if let Ok(summary) = &summary {
        plan::retarget(&mut synthesized.spec.volumes, summary, &target_project);
    }
    let mut checks = match summary {
        Ok(summary) => plan::checks(&plan::PlanInput {
            kind: request.kind,
            mode: request.mode,
            source: &source_host,
            target: &target,
            source_ref: &request.source_ref,
            target_project: &target_project,
            compose: &summary,
            spec: &synthesized.spec,
            source_protected: protected,
            copy_method: request.copy_method,
            rsync_issue,
        }),
        Err(error) => vec![plan::PlanCheck {
            level: plan::CheckLevel::Blocker,
            title: "O compose editado não é válido".into(),
            detail: Some(error.to_string()),
        }],
    };
    if request.mode == TransferMode::Move {
        checks.extend(plan::auto_remove_check(&source_facts.containers));
    }
    if request.kind == TransferKind::Project {
        for target in
            followers::deploy_targets_of(&ctx.db, &source_host.key, &request.source_ref).await?
        {
            checks.push(plan::PlanCheck {
                level: plan::CheckLevel::Warning,
                title: format!(
                    "O deploy contínuo {} ({}) publica este projeto",
                    target.application, target.name
                ),
                detail: Some(
                    "Depois que o destino subir, use \"Apontar para o destino\" no cartão da \
                     migração: senão o próximo deploy ainda vai para a origem."
                        .into(),
                ),
            });
        }
    }
    checks.extend(updating_check(ctx, request.source_host, &synthesized.spec).await?);
    plan::order(&mut checks);
    Ok(Planned {
        view: DockerTransferPlanView {
            kind: request.kind,
            mode: request.mode,
            source_host_name: source_host.name,
            target_host_name: target.host.name,
            target_project,
            blocked: plan::blocked(&checks),
            checks,
            compose,
            env,
            spec: synthesized.spec,
        },
        source_host_key: source_host.key,
    })
}

/// Só uma migração é registrada de cada vez neste processo.
static REGISTERING: LazyLock<tokio::sync::Mutex<()>> =
    LazyLock::new(|| tokio::sync::Mutex::new(()));

/// Confere de novo, registra e começa a migração em segundo plano.
///
/// # Errors
///
/// `409` com um bloqueio ou outra migração ativa sobre a mesma origem ou o
/// mesmo projeto de destino; os da conferência.
pub async fn start(
    ctx: &AppContext,
    request: &PlanRequest,
    options: StartOptions,
) -> AppResult<DockerTransferView> {
    let StartOptions {
        retain_days,
        scheduled_for,
        user,
    } = options;
    if let Some(at) = scheduled_for {
        validate_schedule(at, Utc::now())?;
    }
    if retain_days.is_some_and(|days| days == 0 || days > MAX_RETAIN_DAYS) {
        return Err(AppError::validation(format!(
            "O prazo da origem guardada vai de 1 a {MAX_RETAIN_DAYS} dias"
        )));
    }
    let planned = plan(ctx, request).await?;
    if let Some(blocker) = planned
        .view
        .checks
        .iter()
        .find(|check| check.level == plan::CheckLevel::Blocker)
    {
        return Err(AppError::conflict(format!(
            "A conferência bloqueou a migração: {}",
            blocker.title
        )));
    }
    let target_key = request.target_host.to_string();
    // Dois pedidos iguais ao mesmo tempo: o segundo precisa ver o registro do
    // primeiro.
    let _registering = REGISTERING.lock().await;
    if let Some(active) = repository::active_conflict(
        &ctx.db,
        None,
        &planned.source_host_key,
        &request.source_ref,
        &target_key,
        &planned.view.target_project,
    )
    .await?
    {
        return Err(AppError::conflict(format!(
            "A migração #{} ainda usa esta origem ou este projeto: conclua-a antes",
            active.id
        )));
    }
    let view = planned.view;
    let transfer = repository::create(
        &ctx.db,
        NewTransfer {
            kind: request.kind,
            mode: request.mode,
            source_host_key: planned.source_host_key,
            source_host_name: view.source_host_name.clone(),
            source_ref: request.source_ref.clone(),
            target_host_key: target_key,
            target_host_name: view.target_host_name.clone(),
            target_project: view.target_project.clone(),
            spec: view.spec.clone(),
            compose: view.compose.clone(),
            env: view.env.clone(),
            retain_days,
            created_by: user,
            copy_method: request.copy_method,
            scheduled_for,
        },
    )
    .await?;
    events::publish(ctx, transfer.id).await;
    if scheduled_for.is_none() {
        let id = transfer.id;
        let task_ctx = ctx.clone();
        tokio::spawn(async move { run(task_ctx, id).await });
    }
    Ok(DockerTransferView::new(&transfer))
}

/// O pedido da conferência refeito a partir do registro: o compose e o
/// `.env` que o operador aprovou.
fn request_of(transfer: &docker_transfers::Model) -> AppResult<PlanRequest> {
    Ok(PlanRequest {
        kind: TransferKind::parse(&transfer.kind)?,
        mode: TransferMode::parse(&transfer.mode)?,
        source_host: host_key(&transfer.source_host_key)?,
        source_ref: transfer.source_ref.clone(),
        target_host: host_key(&transfer.target_host_key)?,
        target_project: Some(transfer.target_project.clone()),
        compose: Some(repository::compose_of(transfer)?),
        env: Some(repository::env_of(transfer)?),
        copy_method: CopyMethod::parse(&transfer.copy_method),
    })
}

/// Por que uma agendada ainda não pode começar, ou `None` quando pode (com a
/// conferência fresca).
async fn ready_to_begin(
    ctx: &AppContext,
    transfer: &docker_transfers::Model,
) -> Result<Planned, String> {
    let request = request_of(transfer).map_err(|error| error.to_string())?;
    let planned = plan(ctx, &request)
        .await
        .map_err(|error| error.to_string())?;
    if let Some(blocker) = planned
        .view
        .checks
        .iter()
        .find(|check| check.level == plan::CheckLevel::Blocker)
    {
        return Err(blocker.title.clone());
    }
    match repository::active_conflict(
        &ctx.db,
        Some(transfer.id),
        &transfer.source_host_key,
        &transfer.source_ref,
        &transfer.target_host_key,
        &transfer.target_project,
    )
    .await
    {
        Ok(Some(active)) => Err(format!(
            "a migração #{} ainda usa esta origem ou este projeto",
            active.id
        )),
        Ok(None) => Ok(planned),
        Err(error) => Err(error.to_string()),
    }
}

/// No horário: confere de novo e começa; sem condição, espera até a
/// tolerância e então desiste avisando. Nunca falha: o motivo vai ao
/// registro.
async fn begin_scheduled(ctx: &AppContext, transfer: &docker_transfers::Model) {
    let id = transfer.id;
    // A vez é pega antes de mudar o estado: um "Cancelar" no meio da
    // conferência deixaria a migração em andamento sem ninguém a executando.
    let Ok(turn) = Turn::acquire(id) else {
        return;
    };
    match ready_to_begin(ctx, transfer).await {
        Ok(planned) => {
            let started = repository::transition(
                &ctx.db,
                id,
                &[TransferStatus::Scheduled],
                TransferStatus::Running,
                Change {
                    error: Some(None),
                    started: true,
                    ..Change::default()
                },
            )
            .await;
            if !matches!(started, Ok(true)) {
                return;
            }
            // A conferência fresca: os containers da origem podem ter sido
            // recriados desde o agendamento.
            if let Err(error) =
                repository::save_plan(&ctx.db, id, &planned.view.spec, &planned.view.compose).await
            {
                tracing::warn!(id, %error, "o plano renovado da agendada não foi gravado");
            }
            events::publish(ctx, id).await;
            let task_ctx = ctx.clone();
            tokio::spawn(async move { run_in_turn(task_ctx, id, turn).await });
        }
        Err(reason) => {
            let deadline = transfer.scheduled_for.map(|at| {
                at.with_timezone(&Utc) + chrono::Duration::minutes(SCHEDULE_TOLERANCE_MINUTES)
            });
            if deadline.is_some_and(|deadline| Utc::now() >= deadline) {
                let failed = repository::transition(
                    &ctx.db,
                    id,
                    &[TransferStatus::Scheduled],
                    TransferStatus::Failed,
                    Change {
                        error: Some(Some(format!(
                            "Não começou no horário (esperou {SCHEDULE_TOLERANCE_MINUTES} min): \
                             {reason}. Nada foi mexido."
                        ))),
                        finished: true,
                        ..Change::default()
                    },
                )
                .await;
                if matches!(failed, Ok(true)) {
                    events::publish(ctx, id).await;
                    if let Ok(updated) = repository::find(&ctx.db, id).await {
                        events::notify(ctx, events::Moment::Failed, &updated).await;
                    }
                }
                return;
            }
            let waiting = format!("Esperando para começar: {reason}");
            if transfer.error.as_deref() != Some(waiting.as_str())
                && matches!(
                    repository::note_waiting(&ctx.db, id, &waiting).await,
                    Ok(true)
                )
            {
                events::publish(ctx, id).await;
            }
        }
    }
}

/// As agendadas cujo horário chegou: a rotina do líder chama a cada
/// minuto.
///
/// # Errors
///
/// Banco.
pub async fn begin_due(ctx: &AppContext) -> AppResult<()> {
    for transfer in repository::due_scheduled(&ctx.db, Utc::now()).await? {
        begin_scheduled(ctx, &transfer).await;
    }
    Ok(())
}

/// Uma ação por migração de cada vez neste processo.
static IN_FLIGHT: LazyLock<Mutex<HashSet<i64>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

struct Turn(i64);

impl Turn {
    fn acquire(id: i64) -> AppResult<Self> {
        let mut active = IN_FLIGHT
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !active.insert(id) {
            return Err(AppError::conflict(
                "Esta migração já está executando uma ação: espere ela terminar",
            ));
        }
        Ok(Self(id))
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        IN_FLIGHT
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.0);
    }
}

type TransferConsole = Console<events::TransferSink>;

fn console(ctx: &AppContext, transfer: &docker_transfers::Model) -> TransferConsole {
    Console::new(
        ctx,
        events::TransferSink { id: transfer.id },
        transfer.log.as_deref(),
    )
}

/// Roda `work` relatando o andamento em bytes no console, sem segurar o
/// console durante a cópia.
async fn with_progress<T, F, Fut>(console: &mut TransferConsole, label: &str, work: F) -> T
where
    F: FnOnce(mpsc::UnboundedSender<u64>) -> Fut,
    Fut: Future<Output = T>,
{
    let (sender, mut receiver) = mpsc::unbounded_channel::<u64>();
    let future = work(sender);
    tokio::pin!(future);
    loop {
        tokio::select! {
            result = &mut future => {
                while let Ok(bytes) = receiver.try_recv() {
                    console.line(format!("  {label}: {}", human_bytes(bytes))).await;
                }
                return result;
            }
            Some(bytes) = receiver.recv() => {
                console.line(format!("  {label}: {}", human_bytes(bytes))).await;
            }
        }
    }
}

/// O que a execução fez, para desfazer só isso.
#[derive(Default)]
struct Progress {
    /// A origem foi parada (modo Mover).
    source_stopped: bool,
    /// Volumes que a migração criou no destino.
    created_volumes: Vec<String>,
    /// O destino chegou a subir containers.
    target_started: bool,
}

/// Executa a migração registrada. Nunca falha: o erro vai ao registro.
pub async fn run(ctx: AppContext, id: i64) {
    if let Ok(turn) = Turn::acquire(id) {
        run_in_turn(ctx, id, turn).await;
    }
}

async fn run_in_turn(ctx: AppContext, id: i64, _turn: Turn) {
    let transfer = match repository::find(&ctx.db, id).await {
        Ok(transfer) => transfer,
        Err(error) => {
            tracing::warn!(id, %error, "migração sumiu antes de começar");
            return;
        }
    };
    let mut console = console(&ctx, &transfer);
    let mut progress = Progress::default();
    // Vale até a origem voltar: a recuperação de outro processo (ou do líder
    // novo) não toca numa migração que está viva aqui.
    let heartbeat = keep_alive(&ctx, id);
    let result = execute(&ctx, &transfer, &mut console, &mut progress).await;
    match result {
        Ok(()) => {
            console
                .line("✔ Destino no ar. Confira e decida o que fazer com a origem.")
                .await;
            console.flush().await;
            // Sem este registro, a recuperação desfaria um destino que já
            // recebe dados.
            let recorded = retry("gravar o destino no ar", id, PERSISTENT, || {
                repository::transition(
                    &ctx.db,
                    id,
                    &[TransferStatus::Running],
                    TransferStatus::AwaitingDecision,
                    Change::default(),
                )
            })
            .await;
            if let Ok(true) = recorded {
                events::publish(&ctx, id).await;
                if let Ok(updated) = repository::find(&ctx.db, id).await {
                    events::notify(&ctx, events::Moment::TargetUp, &updated).await;
                }
            }
        }
        Err(error) => {
            console.line(format!("✖ {error}")).await;
            console.line("Devolvendo a origem ao que era…").await;
            let returned = roll_back(&ctx, &transfer, &progress, &mut console).await;
            console.flush().await;
            drop(heartbeat);
            close_failed(&ctx, &transfer, &error.to_string(), &returned, Utc::now()).await;
        }
    }
}

fn keep_alive(ctx: &AppContext, id: i64) -> Heartbeat {
    let ctx = ctx.clone();
    Heartbeat::start(HEARTBEAT_EVERY, move || {
        let ctx = ctx.clone();
        async move {
            if let Err(error) = repository::touch(&ctx.db, id).await {
                tracing::debug!(id, %error, "sinal de vida da migração não foi gravado");
            }
        }
    })
}

/// Como a origem ficou depois de uma falha.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Returned {
    /// A origem não chegou a parar. Leva o que sobrou no destino.
    Untouched { leftovers: Option<String> },
    /// A origem voltou. Leva o que sobrou no destino.
    Back { leftovers: Option<String> },
    /// Ainda não deu: vale tentar de novo.
    Pending(String),
    /// Não há mais o que religar: tentar de novo não resolve.
    Lost(String),
}

/// O motivo da falha, sem o aviso de devolução pendente de uma tentativa
/// anterior.
fn cause_of(error: &str) -> &str {
    error
        .split_once(RETURN_PENDING)
        .map_or(error, |(cause, _)| cause)
}

/// O estado e o texto de uma migração que falhou.
fn closing(
    cause: &str,
    source_host: &str,
    returned: &Returned,
    give_up: bool,
) -> (TransferStatus, String) {
    let cause = cause.trim_end_matches('.');
    let left = |leftovers: &Option<String>| {
        leftovers.as_ref().map_or_else(String::new, |leftovers| {
            format!(
                " No destino ficou o que a migração criou, remova à mão: {}.",
                leftovers.trim_end_matches('.')
            )
        })
    };
    match returned {
        Returned::Untouched { leftovers } => (
            TransferStatus::Failed,
            format!("{cause}. A origem ficou como estava.{}", left(leftovers)),
        ),
        Returned::Back { leftovers } => (
            TransferStatus::Failed,
            format!("{cause}. A origem foi devolvida.{}", left(leftovers)),
        ),
        Returned::Pending(reason) if give_up => (
            TransferStatus::Failed,
            format!(
                "{cause}. A origem NÃO voltou e a central parou de tentar ({reason}): religue-a \
                 à mão em {source_host}"
            ),
        ),
        Returned::Pending(reason) => (
            TransferStatus::Running,
            format!("{cause}{RETURN_PENDING} ({reason}): a central segue tentando sozinha"),
        ),
        Returned::Lost(reason) => (
            TransferStatus::Failed,
            format!("{cause}. A origem NÃO voltou em {source_host}: {reason}"),
        ),
    }
}

/// Registra a falha. Com a origem ainda por devolver, a migração continua em
/// andamento: sem sinal de vida, [`recover_interrupted`] tenta de novo.
/// `finished_at` marca a falha, e é dele que se conta a desistência.
async fn close_failed(
    ctx: &AppContext,
    transfer: &docker_transfers::Model,
    cause: &str,
    returned: &Returned,
    now: chrono::DateTime<Utc>,
) {
    let first = transfer.finished_at.is_none();
    let give_up = transfer
        .finished_at
        .is_some_and(|at| now - at.with_timezone(&Utc) >= GIVE_UP_RETURN_AFTER);
    let (to, error) = closing(cause, &transfer.source_host_name, returned, give_up);
    let recorded = repository::transition(
        &ctx.db,
        transfer.id,
        &[TransferStatus::Running],
        to,
        Change {
            error: Some(Some(error)),
            finished: first || to.is_terminal(),
            ..Change::default()
        },
    )
    .await;
    match recorded {
        Ok(true) => {}
        Ok(false) => return,
        Err(error) => {
            // Segue sem sinal de vida: a rotina do líder refaz a devolução.
            tracing::warn!(id = transfer.id, %error, "a falha da migração não foi gravada");
            return;
        }
    }
    events::publish(ctx, transfer.id).await;
    if first || to.is_terminal() {
        if let Ok(updated) = repository::find(&ctx.db, transfer.id).await {
            events::notify(ctx, events::Moment::Failed, &updated).await;
        }
    }
}

fn host_key(raw: &str) -> AppResult<HostKey> {
    raw.parse()
}

fn connected(ctx: &AppContext, key: &str, name: &str) -> AppResult<DockerHost> {
    hosts::resolve(ctx, host_key(key)?).map_err(|_| {
        AppError::service_unavailable(format!("O agente de {name} não está conectado"))
    })
}

fn source_of(ctx: &AppContext, transfer: &docker_transfers::Model) -> AppResult<DockerHost> {
    connected(ctx, &transfer.source_host_key, &transfer.source_host_name)
}

fn target_of(ctx: &AppContext, transfer: &docker_transfers::Model) -> AppResult<DockerHost> {
    connected(ctx, &transfer.target_host_key, &transfer.target_host_name)
}

#[allow(clippy::too_many_lines)]
async fn execute(
    ctx: &AppContext,
    transfer: &docker_transfers::Model,
    console: &mut TransferConsole,
    progress: &mut Progress,
) -> AppResult<()> {
    let (source, target) = (source_of(ctx, transfer)?, target_of(ctx, transfer)?);
    let mut spec = repository::spec_of(transfer)?;
    let mut compose = repository::compose_of(transfer)?;
    let env = repository::env_of(transfer)?;
    let mode = TransferMode::parse(&transfer.mode)?;
    let declared: BTreeSet<String> = compose_file::parse(&compose)?
        .volumes
        .into_iter()
        .map(|volume| volume.key)
        .collect();
    console
        .line(format!(
            "Migração de {} ({}) para {} em {}",
            transfer.source_ref,
            transfer.source_host_name,
            transfer.target_project,
            transfer.target_host_name
        ))
        .await;

    console.stage(TransferStage::Prepare).await;
    let existing_networks: BTreeSet<String> = target
        .engine
        .list_networks_raw()
        .await?
        .iter()
        .filter_map(|network| network.get("Name").and_then(Value::as_str))
        .map(ToString::to_string)
        .collect();
    for network in &spec.networks {
        if existing_networks.contains(&network.name) {
            continue;
        }
        target
            .engine
            .create_network(&network.name, &network.driver)
            .await?;
        console
            .line(format!("Rede {} criada no destino", network.name))
            .await;
    }
    // No mesmo servidor (clone com outro nome), as imagens já estão lá.
    let same_host = transfer.source_host_key == transfer.target_host_key;
    for image in spec.images.iter().filter(|image| image.carry && !same_host) {
        carry_image(&source, &target, &image.reference, console).await?;
    }
    let copies: Vec<VolumeCopy> = spec
        .volumes
        .iter()
        .filter(|copy| declared.contains(&copy.key))
        .cloned()
        .collect();
    for copy in spec
        .volumes
        .iter()
        .filter(|copy| !declared.contains(&copy.key))
    {
        console
            .line(format!(
                "Volume {} ignorado: o compose não o declara",
                copy.source
            ))
            .await;
    }
    let rsync = if CopyMethod::parse(&transfer.copy_method) == CopyMethod::Rsync
        && mode == TransferMode::Move
        && !copies.is_empty()
    {
        // Cada lado recebe a imagem da arquitetura dele.
        let mut images = Vec::with_capacity(2);
        for (host, name) in [
            (&source, &transfer.source_host_name),
            (&target, &transfer.target_host_name),
        ] {
            let image = rsync_image::available(&rsync_image::architecture_of(host).await?)?;
            if rsync_image::ensure_on(host, &image).await? {
                console
                    .line(format!("Imagem do rsync entregue a {name}"))
                    .await;
            }
            images.push(image.reference.clone());
        }
        Some((images[0].clone(), images[1].clone()))
    } else {
        None
    };

    if let Some(images) = &rsync {
        console.stage(TransferStage::CopyVolumes).await;
        console.line("Cópia quente: a origem continua no ar").await;
        progress
            .created_volumes
            .extend(copies.iter().map(|copy| copy.target.clone()));
        let mut passes = 0;
        loop {
            let started = std::time::Instant::now();
            for copy in &copies {
                sync_volume(&source, &target, transfer.id, images, copy, true, console).await?;
            }
            passes += 1;
            let took = started.elapsed();
            if !another_hot_pass(passes, took) {
                break;
            }
            console
                .line(format!(
                    "A passada quente levou {}s: mais uma, para a parada ficar curta",
                    took.as_secs()
                ))
                .await;
        }
    }

    if mode == TransferMode::Move {
        console.stage(TransferStage::StopSource).await;
        let state = survey(&source, &spec).await?;
        if !state.missing.is_empty() {
            return Err(AppError::conflict(format!(
                "A origem mudou desde a conferência: não existe mais {}",
                state.missing.join(", ")
            )));
        }
        refuse_unstoppable(&state)?;
        progress.source_stopped = true;
        stop_source(&source, &state, console).await?;
    }

    if let Some(images) = &rsync {
        console.stage(TransferStage::FinalSync).await;
        console.line("Só a diferença, com a origem parada").await;
        for copy in &copies {
            sync_volume(&source, &target, transfer.id, images, copy, false, console).await?;
        }
    } else {
        console.stage(TransferStage::CopyVolumes).await;
    }
    for copy in copies.iter().filter(|_| rsync.is_none()) {
        console
            .line(format!(
                "Copiando o volume {} → {}…",
                copy.source, copy.target
            ))
            .await;
        progress.created_volumes.push(copy.target.clone());
        let maintenance = source.maintenance.clone();
        let transfer_id = transfer.id;
        let transfers = target.transfers.clone();
        let sent = with_progress(console, &copy.source, |sender| async move {
            relay::copy_volume(
                maintenance.as_ref(),
                transfers.as_ref(),
                transfer_id,
                copy,
                &move |bytes| {
                    let _ = sender.send(bytes);
                },
            )
            .await
        })
        .await?;
        console
            .line(format!(
                "✔ {} copiado: {} · SHA-256 {}…",
                copy.source,
                human_bytes(sent.bytes),
                &sent.sha256[..12.min(sent.sha256.len())]
            ))
            .await;
    }

    // Remover a origem de vez só apaga o que está marcado aqui.
    for volume in &mut spec.volumes {
        volume.copied = Some(declared.contains(&volume.key));
    }
    retry(
        "gravar o plano da migração",
        transfer.id,
        PERSISTENT,
        || repository::save_plan(&ctx.db, transfer.id, &spec, &compose),
    )
    .await?;

    console.stage(TransferStage::StartTarget).await;
    progress.target_started = true;
    let first = deploy(&target, transfer, &compose, &env, console).await;
    let outcome = match first {
        Ok(outcome) => outcome,
        Err(DeployFailure { error, at_pull }) => {
            let pulled: Vec<String> = spec
                .images
                .iter()
                .filter(|image| !image.carry)
                .map(|image| image.reference.clone())
                .collect();
            if !at_pull || pulled.is_empty() || same_host {
                return Err(error);
            }
            // O destino não alcançou o registry (rede, credencial): leva da
            // origem o que faltou e tenta de novo, uma vez.
            console
                .line("O destino não baixou do registry: levando as imagens da origem…")
                .await;
            for reference in &pulled {
                carry_image(&source, &target, reference, console).await?;
            }
            for image in &mut spec.images {
                image.carry = true;
            }
            compose = compose_file::pin_local(&compose, &pulled)?;
            repository::save_plan(&ctx.db, transfer.id, &spec, &compose).await?;
            deploy(&target, transfer, &compose, &env, console)
                .await
                .map_err(|failure| failure.error)?
        }
    };

    console.stage(TransferStage::Verify).await;
    for service in &outcome.services {
        console
            .line(format!(
                "  {}: {}{}",
                service.name,
                service.state,
                service
                    .health
                    .as_deref()
                    .map(|health| format!(" ({health})"))
                    .unwrap_or_default()
            ))
            .await;
    }
    Ok(())
}

/// Uma passada do `rsync` de um volume, com o andamento no console.
async fn sync_volume(
    source: &DockerHost,
    target: &DockerHost,
    transfer: i64,
    images: &(String, String),
    copy: &VolumeCopy,
    hot: bool,
    console: &mut TransferConsole,
) -> AppResult<()> {
    console
        .line(format!("rsync {} → {}…", copy.source, copy.target))
        .await;
    let from = source.transfers.clone();
    let to = target.transfers.clone();
    let moved = with_progress(console, &copy.source, |sender| async move {
        relay::sync_volume(
            from.as_ref(),
            to.as_ref(),
            &relay::SyncPass {
                transfer,
                source_image: &images.0,
                target_image: &images.1,
                copy,
                hot,
            },
            &move |bytes| {
                let _ = sender.send(bytes);
            },
        )
        .await
    })
    .await?;
    console
        .line(format!(
            "✔ {} sincronizado ({} pelo canal)",
            copy.source,
            human_bytes(moved)
        ))
        .await;
    Ok(())
}

async fn carry_image(
    source: &DockerHost,
    target: &DockerHost,
    reference: &str,
    console: &mut TransferConsole,
) -> AppResult<()> {
    console
        .line(format!("Levando a imagem {reference} da origem…"))
        .await;
    let sent = with_progress(console, reference, |sender| async move {
        relay::copy_image(
            source.transfers.as_ref(),
            target.images.as_ref(),
            reference,
            &move |bytes| {
                let _ = sender.send(bytes);
            },
        )
        .await
    })
    .await?;
    console
        .line(format!(
            "✔ {reference} carregada no destino ({})",
            human_bytes(sent.bytes)
        ))
        .await;
    Ok(())
}

fn is_running(inspect: &Value) -> AppResult<bool> {
    inspect
        .pointer("/State/Running")
        .and_then(Value::as_bool)
        .ok_or_else(|| {
            AppError::service_unavailable("A Engine não informou se o container está rodando")
        })
}

/// Um container da origem como ele está agora na Engine.
struct Located<'a> {
    container: &'a SourceContainer,
    /// O id de agora: muda se o container foi recriado com o mesmo nome.
    id: String,
    inspect: Value,
}

/// O que ainda existe da origem.
struct SourceState<'a> {
    found: Vec<Located<'a>>,
    /// Containers e volumes que não existem mais.
    missing: Vec<String>,
}

/// Procura um container da origem pelo id e, se ele foi recriado (atualização
/// de imagem, `compose up`), pelo nome.
async fn locate<'a>(
    source: &DockerHost,
    container: &'a SourceContainer,
) -> AppResult<Option<Located<'a>>> {
    for reference in [&container.id, &container.name] {
        match source.engine.inspect_container_raw(reference).await {
            Ok(inspect) => {
                let id = inspect
                    .get("Id")
                    .and_then(Value::as_str)
                    .unwrap_or(reference)
                    .to_string();
                return Ok(Some(Located {
                    container,
                    id,
                    inspect,
                }));
            }
            Err(DockerError::NotFound) => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(None)
}

/// Confere, só lendo, se a origem ainda existe inteira.
async fn survey<'a>(source: &DockerHost, spec: &'a TransferSpec) -> AppResult<SourceState<'a>> {
    let mut state = SourceState {
        found: Vec::with_capacity(spec.containers.len()),
        missing: Vec::new(),
    };
    for container in &spec.containers {
        match locate(source, container).await? {
            Some(located) => state.found.push(located),
            None => state
                .missing
                .push(format!("o container {}", container.name)),
        }
    }
    for copy in &spec.volumes {
        match source.engine.inspect_volume_raw(&copy.source).await {
            Ok(_) => {}
            Err(DockerError::NotFound) => state.missing.push(format!("o volume {}", copy.source)),
            Err(error) => return Err(error.into()),
        }
    }
    Ok(state)
}

/// Recusa, antes de mexer em qualquer um, a origem que sumiria ao parar.
fn refuse_unstoppable(state: &SourceState<'_>) -> AppResult<()> {
    for located in &state.found {
        refuse_auto_remove(&located.inspect).map_err(|error| {
            AppError::validation(format!("{}: {error}", located.container.name))
        })?;
    }
    Ok(())
}

/// Para a origem sem deixá-la voltar sozinha: a política de reinício vira
/// `no` antes do `stop` (um reboot do host não religa a cópia antiga). Só
/// volta sem erro com cada container conferido parado.
async fn stop_source(
    source: &DockerHost,
    state: &SourceState<'_>,
    console: &mut TransferConsole,
) -> AppResult<()> {
    for located in &state.found {
        let name = &located.container.name;
        source
            .engine
            .container_action(
                &located.id,
                ContainerAction::SetRestartPolicy {
                    policy: RestartPolicy::No,
                },
            )
            .await?;
        if is_running(&located.inspect)? {
            source
                .engine
                .container_action(&located.id, ContainerAction::Stop)
                .await?;
        }
        let after = source.engine.inspect_container_raw(&located.id).await?;
        if is_running(&after)? {
            return Err(AppError::conflict(format!(
                "{name} continua rodando na origem depois do stop"
            )));
        }
        console.line(format!("Origem parada: {name}")).await;
    }
    Ok(())
}

/// Devolve a origem: a política de reinício de cada container e os que
/// rodavam quando a migração começou.
async fn restore_source(
    source: &DockerHost,
    state: &SourceState<'_>,
    console: &mut TransferConsole,
) -> AppResult<()> {
    let mut failures = Vec::new();
    for located in &state.found {
        match restore_container(source, located).await {
            Ok(()) => {
                console
                    .line(format!("Origem de volta: {}", located.container.name))
                    .await;
            }
            Err(error) => failures.push(format!("{}: {error}", located.container.name)),
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(AppError::service_unavailable(format!(
            "A origem não voltou inteira: {}",
            failures.join("; ")
        )))
    }
}

async fn restore_container(source: &DockerHost, located: &Located<'_>) -> AppResult<()> {
    let policy = RestartPolicy::parse(&located.container.restart).unwrap_or(RestartPolicy::No);
    source
        .engine
        .container_action(&located.id, ContainerAction::SetRestartPolicy { policy })
        .await?;
    if located.container.running && !is_running(&located.inspect)? {
        source
            .engine
            .container_action(&located.id, ContainerAction::Start)
            .await?;
    }
    Ok(())
}

/// Tira do destino os containers do projeto.
async fn remove_target_containers(
    target: &DockerHost,
    project: &str,
    console: &mut TransferConsole,
) -> AppResult<()> {
    let mut failures = Vec::new();
    for container in engine::list_containers(target.engine.as_ref())
        .await?
        .iter()
        .filter(|container| {
            container.labels.get(PROJECT_LABEL).map(String::as_str) == Some(project)
        })
    {
        let name = container
            .names
            .first()
            .map_or(container.id.as_str(), |name| name.trim_start_matches('/'));
        match target
            .engine
            .container_action(&container.id, ContainerAction::Remove { force: true })
            .await
        {
            Ok(()) => console.line(format!("Destino: {name} removido")).await,
            Err(DockerError::NotFound) => {}
            Err(error) => failures.push(format!("container {name} ({error})")),
        }
    }
    leftovers(failures)
}

/// Tira do destino os volumes que esta migração criou (a marca dela).
async fn remove_target_volumes(
    target: &DockerHost,
    transfer: i64,
    volumes: &[String],
    console: &mut TransferConsole,
) -> AppResult<()> {
    let mut failures = Vec::new();
    for volume in volumes {
        let raw = match target.engine.inspect_volume_raw(volume).await {
            Ok(raw) => raw,
            Err(DockerError::NotFound) => continue,
            Err(error) => {
                failures.push(format!("volume {volume} ({error})"));
                continue;
            }
        };
        let ours = raw
            .pointer("/Labels")
            .and_then(|labels| labels.get(TRANSFER_LABEL))
            .and_then(Value::as_str)
            == Some(transfer.to_string().as_str());
        if !ours {
            continue;
        }
        match target.engine.remove_volume(volume, false).await {
            Ok(()) => {
                console
                    .line(format!("Destino: volume {volume} removido"))
                    .await;
            }
            Err(DockerError::NotFound) => {}
            Err(error) => failures.push(format!("volume {volume} ({error})")),
        }
    }
    leftovers(failures)
}

fn leftovers(failures: Vec<String>) -> AppResult<()> {
    if failures.is_empty() {
        Ok(())
    } else {
        Err(AppError::service_unavailable(failures.join("; ")))
    }
}

/// O destino perde o que ganhou.
async fn clear_target(
    ctx: &AppContext,
    transfer: &docker_transfers::Model,
    progress: &Progress,
    console: &mut TransferConsole,
) -> AppResult<()> {
    if !progress.target_started && progress.created_volumes.is_empty() {
        return Ok(());
    }
    let target = target_of(ctx, transfer)?;
    remove_target_containers(&target, &transfer.target_project, console).await?;
    remove_target_volumes(&target, transfer.id, &progress.created_volumes, console).await
}

/// Depois de uma falha: o destino perde o que ganhou e a origem volta. Cada
/// host é tratado em separado: o destino fora do ar não segura a origem.
async fn roll_back(
    ctx: &AppContext,
    transfer: &docker_transfers::Model,
    progress: &Progress,
    console: &mut TransferConsole,
) -> Returned {
    if !progress.source_stopped {
        let leftovers = clear_target(ctx, transfer, progress, console)
            .await
            .err()
            .map(|error| error.to_string());
        return Returned::Untouched { leftovers };
    }
    let spec = match repository::spec_of(transfer) {
        Ok(spec) => spec,
        Err(error) => return Returned::Lost(error.to_string()),
    };
    let source = match source_of(ctx, transfer) {
        Ok(source) => source,
        Err(error) => return Returned::Pending(error.to_string()),
    };
    let state = match survey(&source, &spec).await {
        Ok(state) => state,
        Err(error) => return Returned::Pending(error.to_string()),
    };
    if !state.missing.is_empty() {
        let mut reason = format!(
            "não existe mais {}. O destino não foi mexido, porque pode ser a única cópia",
            state.missing.join(", ")
        );
        if let Err(error) = restore_source(&source, &state, console).await {
            reason = format!("{reason}. {error}");
        }
        return Returned::Lost(reason);
    }
    let leftovers = clear_target(ctx, transfer, progress, console)
        .await
        .err()
        .map(|error| error.to_string());
    match restore_source(&source, &state, console).await {
        Ok(()) => Returned::Back { leftovers },
        Err(error) => {
            console.line(format!("✖ {error}")).await;
            Returned::Pending(error.to_string())
        }
    }
}

struct DeployFailure {
    error: AppError,
    /// A falha foi na etapa de baixar imagens.
    at_pull: bool,
}

async fn deploy(
    target: &DockerHost,
    transfer: &docker_transfers::Model,
    compose: &str,
    env: &str,
    console: &mut TransferConsole,
) -> Result<agent_protocol::docker::stacks::StackDeployOutcome, DeployFailure> {
    let request = StackDeployRequest {
        project: transfer.target_project.clone(),
        source: StackSource::Inline {
            files: vec![StackFile {
                path: COMPOSE_FILE.to_string(),
                content: Secret::new(compose),
            }],
        },
        compose_files: vec![COMPOSE_FILE.to_string()],
        env_file: Some(Secret::new(env)),
        image_tag_variable: String::new(),
        image_tag: String::new(),
        registry: None,
        wait_timeout_secs: WAIT_TIMEOUT_SECS,
        keep_images: 0,
        pull: false,
    };
    let (sender, mut receiver) = mpsc::unbounded_channel::<StackChunk>();
    let stacks = target.stacks.clone();
    let task = tokio::spawn(async move { stacks.deploy_stack(&request, sender).await });
    let mut stage = None;
    while let Some(chunk) = receiver.recv().await {
        match chunk {
            StackChunk::Stage { stage: current } => stage = Some(current),
            StackChunk::Line { text } => console.line(format!("  {text}")).await,
        }
    }
    let result = task.await.map_err(|_| DeployFailure {
        error: AppError::Internal(anyhow::anyhow!("a subida no destino foi interrompida")),
        at_pull: false,
    })?;
    result.map_err(|error| DeployFailure {
        error: AppError::from(error),
        at_pull: stage == Some(StackStage::Pull),
    })
}

/// O que o operador decide depois do destino no ar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Derrubar a origem: parada, sem reiniciar sozinha, guardada.
    RetireSource,
    /// Manter as duas no ar e encerrar a migração.
    KeepBoth,
    /// Tirar o destino do ar e religar a origem.
    Undo,
    /// Remover a origem guardada de vez.
    RemoveSource { remove_volumes: bool },
    /// Cancelar uma migração agendada antes de ela começar.
    CancelSchedule,
}

impl Decision {
    const fn allowed_from(self) -> &'static [TransferStatus] {
        match self {
            Self::RetireSource | Self::KeepBoth => &[TransferStatus::AwaitingDecision],
            Self::Undo => &[
                TransferStatus::AwaitingDecision,
                TransferStatus::SourceRetired,
            ],
            Self::RemoveSource { .. } => &[TransferStatus::SourceRetired],
            Self::CancelSchedule => &[TransferStatus::Scheduled],
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::RetireSource => "Derrubar a origem",
            Self::KeepBoth => "Manter as duas",
            Self::Undo => "Desfazer",
            Self::RemoveSource { .. } => "Remover a origem de vez",
            Self::CancelSchedule => "Cancelar o agendamento",
        }
    }
}

/// Confere se a decisão cabe agora e a executa em segundo plano.
///
/// # Errors
///
/// `409` fora do estado certo ou com outra ação em curso; `Validation` com
/// o nome do projeto digitado errado.
pub async fn decide(
    ctx: &AppContext,
    id: i64,
    decision: Decision,
    confirm: Option<&str>,
    retain_days: Option<Option<u32>>,
    user: Option<String>,
) -> AppResult<DockerTransferView> {
    let transfer = repository::find(&ctx.db, id).await?;
    let status = repository::status_of(&transfer)?;
    if !decision.allowed_from().contains(&status) {
        return Err(AppError::conflict(format!(
            "\"{}\" não cabe numa migração {}",
            decision.label(),
            status.describe()
        )));
    }
    if matches!(decision, Decision::RemoveSource { .. })
        && confirm.map(str::trim) != Some(transfer.source_ref.as_str())
    {
        return Err(AppError::validation(format!(
            "Para remover de vez, digite o nome da origem: {}",
            transfer.source_ref
        )));
    }
    if let Some(Some(days)) = retain_days {
        if days == 0 || days > MAX_RETAIN_DAYS {
            return Err(AppError::validation(format!(
                "O prazo da origem guardada vai de 1 a {MAX_RETAIN_DAYS} dias"
            )));
        }
    }
    let turn = Turn::acquire(id)?;
    let task_ctx = ctx.clone();
    tokio::spawn(async move {
        let _turn = turn;
        apply(&task_ctx, id, decision, retain_days, user).await;
    });
    Ok(DockerTransferView::new(&transfer))
}

async fn apply(
    ctx: &AppContext,
    id: i64,
    decision: Decision,
    retain_days: Option<Option<u32>>,
    user: Option<String>,
) {
    let Ok(transfer) = repository::find(&ctx.db, id).await else {
        return;
    };
    let mut console = console(ctx, &transfer);
    console.line(format!("── {} ──", decision.label())).await;
    let result = perform(ctx, &transfer, decision, &mut console).await;
    let from = decision.allowed_from();
    let change = |to: TransferStatus| Change {
        decided_by: user.clone(),
        finished: to.is_terminal(),
        error: Some(None),
        retain_until: (to == TransferStatus::SourceRetired).then(|| {
            let days = retain_days.unwrap_or_else(|| {
                transfer
                    .retain_days
                    .and_then(|days| u32::try_from(days).ok())
            });
            days.map(|days| Utc::now() + chrono::Duration::days(i64::from(days)))
        }),
        ..Change::default()
    };
    match result {
        Ok(to) => {
            let recorded = retry("gravar a decisão da migração", id, PERSISTENT, || {
                repository::transition(&ctx.db, id, from, to, change(to))
            })
            .await;
            match recorded {
                Ok(true) => console.line("✔ Feito").await,
                Ok(false) => {
                    console
                        .line("✖ A migração mudou de estado antes: nada foi gravado")
                        .await;
                }
                Err(error) => {
                    tracing::warn!(id, %error, "a decisão da migração foi feita e não gravada");
                    console
                        .line(format!("✖ Feito, mas não gravado ({error}): repita a ação"))
                        .await;
                }
            }
            console.flush().await;
        }
        Err(error) => {
            console.line(format!("✖ {error}")).await;
            console.flush().await;
            // Relido: um "Desfazer" pela metade já mudou o estado.
            let status = repository::find(&ctx.db, id)
                .await
                .and_then(|current| repository::status_of(&current))
                .or_else(|_| repository::status_of(&transfer))
                .unwrap_or(TransferStatus::Failed);
            let _ = repository::transition(
                &ctx.db,
                id,
                from,
                status,
                Change {
                    error: Some(Some(format!("{}: {error}", decision.label()))),
                    ..Change::default()
                },
            )
            .await;
        }
    }
    events::publish(ctx, id).await;
}

async fn perform(
    ctx: &AppContext,
    transfer: &docker_transfers::Model,
    decision: Decision,
    console: &mut TransferConsole,
) -> AppResult<TransferStatus> {
    let spec = repository::spec_of(transfer)?;
    let mode = TransferMode::parse(&transfer.mode)?;
    match decision {
        Decision::CancelSchedule => Ok(TransferStatus::Cancelled),
        Decision::RetireSource => {
            let source = source_of(ctx, transfer)?;
            let state = survey(&source, &spec).await?;
            for missing in &state.missing {
                console
                    .line(format!("Origem: {missing} já não existia"))
                    .await;
            }
            refuse_unstoppable(&state)?;
            let Err(error) = stop_source(&source, &state, console).await else {
                return Ok(TransferStatus::SourceRetired);
            };
            // No Clonar a origem ainda atendia: metade dela parada, sem
            // reiniciar sozinha, não pode ser o saldo de uma falha.
            if mode == TransferMode::Clone {
                console.line("Devolvendo a origem ao que era…").await;
                let returned = async {
                    let state = survey(&source, &spec).await?;
                    restore_source(&source, &state, console).await
                }
                .await;
                if let Err(pending) = returned {
                    return Err(AppError::service_unavailable(format!(
                        "{error}. {pending}: confira a origem em {}",
                        transfer.source_host_name
                    )));
                }
            }
            Err(error)
        }
        Decision::KeepBoth => {
            if mode == TransferMode::Move {
                let source = source_of(ctx, transfer)?;
                let state = whole_source(&source, &spec).await?;
                restore_source(&source, &state, console).await?;
            }
            Ok(TransferStatus::Completed)
        }
        Decision::Undo => {
            let (source, target) = (source_of(ctx, transfer)?, target_of(ctx, transfer)?);
            let state = whole_source(&source, &spec).await?;
            let volumes: Vec<String> = spec
                .volumes
                .iter()
                .map(|copy| copy.target.clone())
                .collect();
            // Com um container do destino ainda de pé, a origem não volta: as
            // duas cópias gravariam ao mesmo tempo.
            remove_target_containers(&target, &transfer.target_project, console).await?;
            let volumes = remove_target_volumes(&target, transfer.id, &volumes, console).await;
            restore_source(&source, &state, console).await?;
            match followers::point_back(&ctx.db, transfer).await {
                Ok(followers::PointedBack { back, left }) => {
                    if !back.is_empty() {
                        console
                            .line(format!(
                                "De volta à origem: {} monitor(es), {} alvo(s) de deploy",
                                back.monitors.len(),
                                back.deploy_targets.len()
                            ))
                            .await;
                    }
                    for target in left {
                        console
                            .line(format!(
                                "⚠ O alvo de deploy {} ({}) segue apontando para {} em {}, que \
                                 saiu do ar: o próximo deploy o recria. Mude-o ou remova-o em \
                                 Deploys",
                                target.application,
                                target.name,
                                transfer.target_project,
                                transfer.target_host_name
                            ))
                            .await;
                    }
                }
                Err(error) => {
                    console
                        .line(format!(
                            "✖ Os monitores e o deploy não voltaram à origem ({error}): aponte-os \
                             à mão"
                        ))
                        .await;
                }
            }
            if let Err(error) = volumes {
                // A origem está no ar: não pode continuar como "guardada", de
                // onde ela seria removida de vez.
                repository::transition(
                    &ctx.db,
                    transfer.id,
                    decision.allowed_from(),
                    TransferStatus::AwaitingDecision,
                    Change {
                        retain_until: Some(None),
                        ..Change::default()
                    },
                )
                .await?;
                return Err(AppError::service_unavailable(format!(
                    "a origem voltou, mas no destino ficou {error}. Tente de novo"
                )));
            }
            Ok(TransferStatus::Undone)
        }
        Decision::RemoveSource { remove_volumes } => {
            let source = source_of(ctx, transfer)?;
            remove_source(&source, transfer, &spec, remove_volumes, console).await?;
            Ok(TransferStatus::Completed)
        }
    }
}

/// A origem inteira, ou o que falta dela.
async fn whole_source<'a>(
    source: &DockerHost,
    spec: &'a TransferSpec,
) -> AppResult<SourceState<'a>> {
    let state = survey(source, spec).await?;
    if state.missing.is_empty() {
        return Ok(state);
    }
    Err(AppError::conflict(format!(
        "na origem não existe mais {}. Nada foi mexido: o destino pode ser a única cópia",
        state.missing.join(", ")
    )))
}

async fn remove_source(
    source: &DockerHost,
    transfer: &docker_transfers::Model,
    spec: &TransferSpec,
    remove_volumes: bool,
    console: &mut TransferConsole,
) -> AppResult<()> {
    for container in &spec.containers {
        match source
            .engine
            .container_action(&container.id, ContainerAction::Remove { force: true })
            .await
        {
            Ok(()) => {
                console
                    .line(format!("Origem: {} removido", container.name))
                    .await;
            }
            Err(agent_protocol::docker::DockerError::NotFound) => {
                console
                    .line(format!("Origem: {} já não existia", container.name))
                    .await;
            }
            Err(error) => return Err(error.into()),
        }
    }
    if remove_volumes {
        for copy in &spec.volumes {
            if copy.copied != Some(true) {
                let why = if copy.copied.is_none() {
                    "esta migração é anterior ao registro do que foi copiado"
                } else {
                    "ele não foi copiado para o destino"
                };
                console
                    .line(format!(
                        "Origem: volume {} ficou — {why}. Confira e remova-o em Volumes",
                        copy.source
                    ))
                    .await;
                continue;
            }
            match source.engine.remove_volume(&copy.source, false).await {
                Ok(()) => {
                    console
                        .line(format!("Origem: volume {} removido", copy.source))
                        .await;
                }
                Err(error) => {
                    console
                        .line(format!(
                            "Origem: volume {} ficou ({error}) — outro container o usa?",
                            copy.source
                        ))
                        .await;
                }
            }
        }
    } else if !spec.volumes.is_empty() {
        console
            .line("Os volumes da origem ficaram: remova-os em Volumes quando quiser")
            .await;
    }
    if TransferKind::parse(&transfer.kind)? == TransferKind::Project {
        if let Ok(networks) = source.engine.list_networks_raw().await {
            for network in networks.iter().filter(|network| {
                network
                    .pointer("/Labels/com.docker.compose.project")
                    .and_then(Value::as_str)
                    == Some(transfer.source_ref.as_str())
            }) {
                if let Some(name) = network.get("Name").and_then(Value::as_str) {
                    if source.engine.remove_network(name).await.is_ok() {
                        console.line(format!("Origem: rede {name} removida")).await;
                    }
                }
            }
        }
    }
    Ok(())
}

/// Uma migração em andamento ainda está sendo executada neste processo?
#[must_use]
pub fn running_here(id: i64) -> bool {
    IN_FLIGHT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .contains(&id)
}

/// Migrações em andamento cujo processo caiu (sem sinal de vida há
/// [`STALE_AFTER`]) não têm mais quem as acompanhe, e as que falharam sem a
/// origem voltar esperam outra tentativa: a origem volta e elas viram falha,
/// com o motivo. As que outro processo ainda executa seguem gravando o sinal
/// de vida e ficam.
///
/// # Errors
///
/// Banco.
pub async fn recover_interrupted(ctx: &AppContext, now: chrono::DateTime<Utc>) -> AppResult<()> {
    let before = now
        - chrono::Duration::from_std(STALE_AFTER).unwrap_or_else(|_| chrono::Duration::minutes(3));
    for transfer in repository::stale_running(&ctx.db, before).await? {
        if running_here(transfer.id) {
            continue;
        }
        let Ok(_turn) = Turn::acquire(transfer.id) else {
            continue;
        };
        let heartbeat = keep_alive(ctx, transfer.id);
        let mut console = console(ctx, &transfer);
        // `finished_at` numa em andamento: já falhou, só falta a origem.
        let cause = if transfer.finished_at.is_some() {
            cause_of(transfer.error.as_deref().unwrap_or_default()).to_string()
        } else {
            console
                .line("A migração parou sem sinal de vida: devolvendo a origem…")
                .await;
            "A migração parou sem sinal de vida (a central reiniciou ou o processo caiu)".into()
        };
        let progress = Progress {
            source_stopped: TransferMode::parse(&transfer.mode).unwrap_or(TransferMode::Move)
                == TransferMode::Move,
            created_volumes: repository::spec_of(&transfer)
                .unwrap_or_default()
                .volumes
                .into_iter()
                .map(|copy| copy.target)
                .collect(),
            target_started: true,
        };
        let returned = roll_back(ctx, &transfer, &progress, &mut console).await;
        console.flush().await;
        drop(heartbeat);
        close_failed(ctx, &transfer, &cause, &returned, now).await;
    }
    Ok(())
}

/// Avisa, uma vez, cada origem guardada cujo prazo venceu. Nunca remove
/// nada sozinha.
async fn remind_expired(ctx: &AppContext) -> AppResult<()> {
    for transfer in repository::expired_unreminded(&ctx.db, Utc::now()).await? {
        events::notify(ctx, events::Moment::RetentionExpired, &transfer).await;
        repository::mark_reminded(&ctx.db, transfer.id).await?;
        events::publish(ctx, transfer.id).await;
    }
    Ok(())
}

/// A rotina das migrações, no processo líder (ADR 025): encerra as
/// interrompidas, começa as agendadas e avisa os prazos vencidos.
pub async fn routine(ctx: AppContext) {
    // Os agentes reconectam logo depois do boot: dá a eles a chance de
    // estarem aqui para a origem voltar.
    tokio::time::sleep(Duration::from_secs(30)).await;
    loop {
        if let Err(error) = recover_interrupted(&ctx, Utc::now()).await {
            tracing::warn!(%error, "não foi possível encerrar as migrações interrompidas");
        }
        if let Err(error) = begin_due(&ctx).await {
            tracing::warn!(%error, "não foi possível começar as migrações agendadas");
        }
        if let Err(error) = remind_expired(&ctx).await {
            tracing::warn!(%error, "aviso de origem guardada vencida falhou");
        }
        tokio::time::sleep(ROUTINE_TICK).await;
    }
}

/// O prazo padrão quando a tela não manda nenhum.
#[must_use]
pub const fn default_retain_days() -> Option<u32> {
    Some(DEFAULT_RETAIN_DAYS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passada_quente_se_repete_so_quando_a_anterior_foi_longa() {
        let long = HOT_PASS_REPEAT_ABOVE + Duration::from_secs(1);
        assert!(!another_hot_pass(1, Duration::from_secs(5)), "curta basta");
        assert!(
            !another_hot_pass(1, HOT_PASS_REPEAT_ABOVE),
            "no limite basta"
        );
        assert!(another_hot_pass(1, long));
        assert!(another_hot_pass(MAX_HOT_PASSES - 1, long));
        assert!(!another_hot_pass(MAX_HOT_PASSES, long), "tem teto");
    }

    #[test]
    fn decisao_so_cabe_no_estado_certo() {
        assert_eq!(
            Decision::RetireSource.allowed_from(),
            &[TransferStatus::AwaitingDecision]
        );
        assert!(Decision::Undo
            .allowed_from()
            .contains(&TransferStatus::SourceRetired));
        assert_eq!(
            Decision::RemoveSource {
                remove_volumes: true
            }
            .allowed_from(),
            &[TransferStatus::SourceRetired]
        );
    }

    #[test]
    fn projeto_do_container_avulso_vem_do_nome() {
        assert_eq!(
            default_project(TransferKind::Container, "Meu_App"),
            "meu_app"
        );
        assert_eq!(default_project(TransferKind::Project, "sgc"), "sgc");
    }

    #[test]
    fn agendamento_tem_faixa() {
        let now = Utc::now();
        assert!(validate_schedule(now, now).is_err(), "agora não é agendar");
        assert!(validate_schedule(now + chrono::Duration::minutes(5), now).is_ok());
        assert!(validate_schedule(now + chrono::Duration::days(31), now).is_err());
        assert!(validate_schedule(now - chrono::Duration::hours(1), now).is_err());
    }

    #[test]
    fn cancelar_so_cabe_na_agendada() {
        assert_eq!(
            Decision::CancelSchedule.allowed_from(),
            &[TransferStatus::Scheduled]
        );
    }

    #[test]
    fn falha_so_encerra_com_a_origem_resolvida() {
        let cause = "O agente caiu";
        let pending = Returned::Pending("sem conexão".into());
        let (status, error) = closing(cause, "vps", &pending, false);
        assert_eq!(status, TransferStatus::Running);
        assert!(error.contains("ainda não voltou"), "{error}");
        assert_eq!(cause_of(&error), cause, "a próxima tentativa acha o motivo");

        let (status, error) = closing(cause, "vps", &pending, true);
        assert_eq!(status, TransferStatus::Failed);
        assert!(error.contains("NÃO voltou"), "{error}");

        let back = Returned::Back {
            leftovers: Some("volume x".into()),
        };
        let (status, error) = closing(cause, "vps", &back, false);
        assert_eq!(status, TransferStatus::Failed);
        assert!(error.contains("foi devolvida"), "{error}");
        assert!(error.contains("volume x"), "{error}");

        let (status, error) = closing(cause, "vps", &Returned::Lost("sumiu".into()), false);
        assert_eq!(status, TransferStatus::Failed);
        assert!(error.contains("NÃO voltou"), "{error}");
    }

    #[test]
    fn sem_saber_se_roda_e_erro() {
        assert!(is_running(&serde_json::json!({ "State": {} })).is_err());
        assert!(!is_running(&serde_json::json!({ "State": { "Running": false } })).unwrap());
    }

    #[test]
    fn uma_acao_por_migracao() {
        let first = Turn::acquire(999_001).expect("primeira");
        assert!(Turn::acquire(999_001).is_err());
        drop(first);
        assert!(Turn::acquire(999_001).is_ok());
    }
}
