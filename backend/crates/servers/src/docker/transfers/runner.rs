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
//! * **Cancelar** ([`cancel`]) é o operador pedindo a mesma devolução: a cópia
//!   para e o caminho é o de uma falha, com o estado `cancelled` no fim.
//! * Depois do destino no ar, nada é derrubado sem o operador. Derrubar a
//!   origem a deixa **guardada** (parada, sem reiniciar sozinha, com os
//!   volumes) até o prazo ou até o operador limpar; remover de vez é outro
//!   passo, com o nome do projeto digitado.
//!
//! O processo da API nunca executa `docker`: cada passo é um comando fechado
//! ao agente do host (ADR 014).

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    future::Future,
    sync::{LazyLock, Mutex},
    time::Duration,
};

use chrono::Utc;
use loco_rs::app::AppContext;
use serde_json::Value;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use agent_protocol::docker::{
    projects::ProjectOperation,
    stacks::{
        validate_project, Secret, StackChunk, StackDeployRequest, StackFile, StackSource,
        StackStage,
    },
    transfers::TRANSFER_LABEL,
    views::DockerContainerSummary,
    ContainerAction, RestartPolicy,
};
use netmonitor_core::{
    agents::hub::AgentHub,
    cluster::Coordination,
    models::docker_transfers,
    shared::errors::{AppError, AppResult},
};

use super::{
    cancel,
    cancel::{interrupted, Gate},
    compose_file, events, facts, followers, plan, relay, repository,
    repository::{Change, NewTransfer, Place},
    rsync_image,
    synthesis::{self, compose_name},
    CopyMethod, PendingReturn, SourceContainer, TransferKind, TransferMode, TransferSpec,
    TransferStage, TransferStatus, VolumeCopy, COMPOSE_FILE, DEFAULT_RETAIN_DAYS, MAX_RETAIN_DAYS,
    MAX_SCHEDULE_DAYS, SCHEDULE_TOLERANCE_MINUTES,
};
use crate::{
    backoff::{retry, PERSISTENT},
    deploys::{
        console::{human_bytes, Console},
        runs as deploy_runs,
    },
    docker::{
        compose::PROJECT_LABEL,
        engine,
        hosts::{self, DockerHost, HostKey},
        lifecycle_guard::refuse_auto_remove,
        operations,
        project_prune::{jobs as prune_jobs, plan::WORKING_DIR_LABEL},
        project_turn::busy_text,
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
/// De quanto em quanto tempo o aviso crítico de uma pendência se repete.
const REMIND_EVERY: chrono::Duration = chrono::Duration::hours(24);
/// Quanto um agente que reconectou depois do `up` fica sob suspeita: o que o
/// processo anterior deixou rodando leva um instante a aparecer.
const RECONNECT_DOUBT: chrono::Duration = chrono::Duration::minutes(2);
/// Quantas leituras seguidas "livre e sem container" bastam, em quantas
/// tentativas, e o espaço entre elas.
const CLEAN_LOOKS: u32 = 2;
const MAX_LOOKS: u32 = 5;
const LOOK_GAP: Duration = Duration::from_millis(1500);
/// A trava entre processos: abaixo dos 30 s que a sessão ociosa aguenta.
const LOCK_BEAT: Duration = Duration::from_secs(10);
const LOCK_TRIES: u32 = 5;
const LOCK_GAP: Duration = Duration::from_millis(200);
/// Separa, no `error`, o motivo da falha do aviso de que a origem não voltou.
const RETURN_PENDING: &str = " — a origem ainda não voltou";
/// Quantas vezes insistir num volume do destino ainda em uso, e a espera entre
/// elas: o auxiliar de uma cópia largada no meio leva alguns segundos a sair.
const VOLUME_REMOVE_ATTEMPTS: u32 = 6;
const VOLUME_REMOVE_WAIT: Duration = Duration::from_secs(4);
/// Quanto uma migração espera, antes de mexer em qualquer coisa, o projeto sair
/// de uma limpeza ou de um deploy, e de quanto em quanto tempo olha.
const BUSY_PATIENCE: Duration = Duration::from_secs(30 * 60);
const BUSY_LOOK_EVERY: Duration = Duration::from_secs(5);
/// Folga sobre o tempo que um container tem para parar.
const STOP_MARGIN: chrono::Duration = chrono::Duration::minutes(2);
/// Separa, no `error`, o motivo do aviso de que o destino pode estar rodando.
const CLEANUP_PENDING: &str = " — limpeza do destino pendente";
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

/// O projeto compose que a origem ocupa: o que se move, ou aquele de onde sai o
/// container avulso.
fn source_project<'a>(
    kind: TransferKind,
    source_ref: &'a str,
    spec: &'a TransferSpec,
) -> Option<&'a str> {
    match kind {
        TransferKind::Project => Some(source_ref),
        TransferKind::Container => spec.source_project.as_deref(),
    }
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
    if request.kind == TransferKind::Container {
        synthesized.spec.source_project = source_facts
            .containers
            .first()
            .and_then(|container| container.pointer("/Config/Labels"))
            .and_then(|labels| labels.get(PROJECT_LABEL))
            .and_then(Value::as_str)
            .map(ToString::to_string);
    }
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
    let mut ends = vec![(
        source.clone(),
        source_project(request.kind, &request.source_ref, &synthesized.spec),
    )];
    if let Ok(target_host) = hosts::resolve(ctx, request.target_host) {
        ends.push((target_host, Some(target_project.as_str())));
    }
    checks.extend(
        occupied(ctx, &ends, &synthesized.spec)
            .await?
            .map(|busy| plan::PlanCheck {
                level: plan::CheckLevel::Blocker,
                title: busy,
                detail: Some("Espere terminar e confira de novo.".into()),
            }),
    );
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
    let places = Place::both(
        request.kind,
        (&planned.source_host_key, &request.source_ref),
        (&target_key, &planned.view.target_project),
        &planned.view.spec,
    );
    // Dois pedidos iguais ao mesmo tempo: o segundo precisa ver o registro do
    // primeiro.
    let _registering = REGISTERING.lock().await;
    if let Some(active) = repository::active_conflict(&ctx.db, None, &places).await? {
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
    let places = Place::both(
        request.kind,
        (&transfer.source_host_key, &transfer.source_ref),
        (&transfer.target_host_key, &transfer.target_project),
        &planned.view.spec,
    );
    match repository::active_conflict(&ctx.db, Some(transfer.id), &places).await {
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
    let Ok(turn) = Turn::acquire(ctx, id).await else {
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

/// Uma ação por migração de cada vez neste processo, com o token que
/// interrompe a que está em andamento.
static IN_FLIGHT: LazyLock<Mutex<HashMap<i64, CancellationToken>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

struct Turn {
    id: i64,
    token: CancellationToken,
    /// A trava entre os processos da central; solta com a vez.
    _between: Option<Heartbeat>,
}

impl Turn {
    /// A vez neste processo e, no PostgreSQL, entre todos os da central.
    async fn acquire(ctx: &AppContext, id: i64) -> AppResult<Self> {
        let mut turn = Self::local(id)?;
        let name = format!("docker-transfer:{id}");
        let Some(lock) = Coordination::for_database(&ctx.db).exclusive(&name) else {
            return Ok(turn);
        };
        let mut tries = 0;
        // Quem acabou de soltar a vez fecha a sessão um instante depois.
        while !lock.try_acquire().await? {
            tries += 1;
            if tries == LOCK_TRIES {
                return Err(busy_elsewhere());
            }
            tokio::time::sleep(LOCK_GAP).await;
        }
        // A sessão ociosa perde a trava; perdida, tenta pegá-la de volta.
        turn._between = Some(Heartbeat::start(LOCK_BEAT, move || {
            let lock = lock.clone();
            async move {
                let kept = tokio::time::timeout(LOCK_BEAT, async {
                    lock.still_held().await.unwrap_or(false)
                        || lock.try_acquire().await.unwrap_or(false)
                })
                .await;
                if !kept.unwrap_or(false) {
                    tracing::debug!(id, "a trava da migração entre processos está solta");
                }
            }
        }));
        Ok(turn)
    }

    fn local(id: i64) -> AppResult<Self> {
        let mut active = IN_FLIGHT
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if active.contains_key(&id) {
            return Err(busy_elsewhere());
        }
        let token = CancellationToken::new();
        active.insert(id, token.clone());
        Ok(Self {
            id,
            token,
            _between: None,
        })
    }
}

fn busy_elsewhere() -> AppError {
    AppError::conflict("Esta migração já está executando uma ação: espere ela terminar")
}

impl Drop for Turn {
    fn drop(&mut self) {
        IN_FLIGHT
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.id);
    }
}

/// Interrompe a migração se é este processo que a executa.
pub(super) fn interrupt_here(id: i64) {
    if let Some(token) = IN_FLIGHT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&id)
    {
        token.cancel();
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
    /// Redes externas que a migração criou no destino.
    created_networks: Vec<String>,
    /// O destino chegou a subir containers.
    target_started: bool,
    /// Imagens foram levadas da origem.
    carried_images: bool,
    /// Os caminhos da stack no destino, lidos antes do `up`.
    target_dirs: Vec<String>,
    /// `stop`s da origem pedidos e sem resposta.
    stops: BTreeMap<String, String>,
    /// Uma tentativa anterior já devolveu a origem: só falta o destino.
    source_back: bool,
    /// Os containers do destino levam a marca desta migração.
    labelled: bool,
    /// Quando o `up` do destino foi pedido.
    up_at: Option<chrono::DateTime<Utc>>,
    /// Os volumes do destino ficam: podem ter dados mais novos.
    keep_volumes: bool,
    /// O operador aceitou o risco: a origem volta mesmo sem certeza do destino.
    force: bool,
}

impl Progress {
    /// O que uma migração que ninguém mais executa pode ter feito.
    fn recorded(transfer: &docker_transfers::Model) -> Self {
        let spec = repository::spec_of(transfer).unwrap_or_default();
        Self {
            source_stopped: TransferMode::parse(&transfer.mode).unwrap_or(TransferMode::Move)
                == TransferMode::Move,
            target_started: spec
                .target_started
                .unwrap_or_else(|| may_have_started(transfer.stage.as_deref())),
            carried_images: spec.images.iter().any(|image| image.carry),
            created_volumes: spec.volumes.into_iter().map(|copy| copy.target).collect(),
            created_networks: spec.created_networks,
            target_dirs: spec.target_dirs,
            stops: spec.stops,
            source_back: spec.pending == Some(PendingReturn::TargetCleanup),
            labelled: spec.labelled,
            up_at: spec.up_at.as_deref().and_then(|raw| raw.parse().ok()),
            keep_volumes: spec.keep_volumes,
            force: false,
        }
    }
}

/// Sem o registro do `up` (migração de antes dele), a etapa gravada é a outra
/// evidência: só as anteriores à subida provam que ele não foi pedido.
fn may_have_started(stage: Option<&str>) -> bool {
    ![
        TransferStage::Prepare,
        TransferStage::StopSource,
        TransferStage::CopyVolumes,
        TransferStage::FinalSync,
    ]
    .iter()
    .any(|before| Some(before.as_str()) == stage)
}

/// Executa a migração registrada. Nunca falha: o erro vai ao registro.
pub async fn run(ctx: AppContext, id: i64) {
    if let Ok(turn) = Turn::acquire(&ctx, id).await {
        run_in_turn(ctx, id, turn).await;
    }
}

async fn run_in_turn(ctx: AppContext, id: i64, turn: Turn) {
    let mut transfer = match repository::find(&ctx.db, id).await {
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
    let gate = Gate::new(&ctx, id, turn.token.clone());
    let heartbeat = keep_alive(&ctx, id, &gate);
    let mut result = match ready_ends(&ctx, &transfer, &gate, &mut console).await {
        Ok(fresh) => {
            transfer = fresh;
            execute(&ctx, &transfer, &mut console, &mut progress, &gate).await
        }
        Err(error) => Err(error),
    };
    if result.is_ok() {
        result = gate.check_recorded().await;
    }
    if result.is_ok() {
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
                Change {
                    unless_cancelling: true,
                    ..Change::default()
                },
            )
        })
        .await;
        match recorded {
            Ok(true) => {
                events::publish(&ctx, id).await;
                if let Ok(updated) = repository::find(&ctx.db, id).await {
                    events::notify(&ctx, events::Moment::TargetUp, &updated).await;
                }
                return;
            }
            // O cancelamento chegou um instante antes.
            Ok(false) if gate.requested().await => result = Err(interrupted()),
            // Mudado por fora: o destino que acabou de subir não tem registro
            // que o acompanhe, e a origem está parada.
            Ok(false) => {
                let status = repository::standing(&ctx.db, id)
                    .await
                    .map_or(TransferStatus::Failed, |(status, _)| status);
                result = Err(cancel::changed_outside(status));
            }
            // Sem banco: segue `running` sem sinal de vida, e a rotina decide.
            Err(_) => return,
        }
    }
    let Err(error) = result else {
        return;
    };
    // O pedido chegou enquanto a etapa rodava, ou foi ele que a parou.
    let stopped = gate.token().is_cancelled() && error.to_string() == interrupted().to_string();
    if stopped {
        console
            .line("Cancelamento pedido: a migração parou aqui.")
            .await;
    } else {
        console.line(format!("✖ {error}")).await;
    }
    console.line("Devolvendo a origem ao que era…").await;
    let returned = roll_back(&ctx, &transfer, &progress, &mut console, Utc::now()).await;
    console.flush().await;
    drop(heartbeat);
    let failure = (!stopped).then(|| error.to_string());
    close_failed(&ctx, &transfer, failure.as_deref(), &returned, Utc::now()).await;
}

/// O sinal de vida, que também lê o pedido de cancelamento feito a outro
/// processo da central.
fn keep_alive(ctx: &AppContext, id: i64, gate: &Gate) -> Heartbeat {
    let ctx = ctx.clone();
    let gate = gate.clone();
    Heartbeat::start(HEARTBEAT_EVERY, move || {
        let ctx = ctx.clone();
        let gate = gate.clone();
        async move {
            if let Err(error) = repository::touch(&ctx.db, id).await {
                tracing::debug!(id, %error, "sinal de vida da migração não foi gravado");
            }
            gate.requested().await;
        }
    })
}

/// O que ficou no destino depois de desfazer no meio.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Leftovers {
    /// Da migração, e não saiu.
    ours: Vec<String>,
    /// No lugar do que é dela, mas sem prova de que ela criou: fica.
    unsure: Vec<String>,
    /// O que nenhuma operação do agente remove, e não roda.
    idle: Vec<String>,
    /// Guardado de propósito: pode ser a cópia mais nova, ou a única.
    kept: Vec<String>,
}

impl Leftovers {
    fn text(&self) -> String {
        let mut text = String::new();
        if !self.kept.is_empty() {
            text.push_str(&format!(
                " Ficaram no destino e podem ter dados mais novos (ou ser a única cópia): {}. \
                 Confira antes de remover.",
                self.kept.join("; ")
            ));
        }
        if !self.ours.is_empty() {
            text.push_str(&format!(
                " No destino ficou o que a migração criou, remova à mão: {}.",
                self.ours.join("; ").trim_end_matches('.')
            ));
        }
        if !self.unsure.is_empty() {
            text.push_str(&format!(
                " Ficou no destino, porque não há prova de que é desta migração: {}. Confira \
                 antes de remover.",
                self.unsure.join("; ")
            ));
        }
        if !self.idle.is_empty() {
            text.push_str(&format!(
                " Também podem ter ficado no destino, sem rodar: {}.",
                self.idle.join("; ")
            ));
        }
        text
    }
}

/// Como a origem ficou depois de uma falha.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Returned {
    /// A origem não chegou a parar. Leva o que sobrou no destino.
    Untouched { leftovers: Leftovers },
    /// A origem voltou. Leva o que sobrou no destino e o que não está certo
    /// nela.
    Back {
        leftovers: Leftovers,
        issue: Option<String>,
    },
    /// A origem está no ar, e os containers do destino podem estar também: a
    /// limpeza do destino segue pendente.
    CleanupPending {
        reason: String,
        leftovers: Leftovers,
    },
    /// Ainda não deu: vale tentar de novo.
    Pending(String),
    /// Parte da origem sumiu e o destino chegou a subir: quem decide é o
    /// operador.
    NeedsChoice(String),
    /// Parte da origem sumiu, e nada dela está no destino.
    Lost(String),
}

/// O motivo da falha, sem o aviso de devolução pendente de uma tentativa
/// anterior.
fn cause_of(error: &str) -> &str {
    [RETURN_PENDING, CLEANUP_PENDING]
        .into_iter()
        .find_map(|marker| error.split_once(marker))
        .map_or(error, |(cause, _)| cause)
}

/// O estado e o texto de uma migração que parou. `settled` é o estado final da
/// que devolveu a origem; com qualquer dúvida ela segue `running` — nunca
/// encerra por tempo, e a saída é de quem decide na tela.
fn closing(
    cause: &str,
    source_host: &str,
    returned: &Returned,
    settled: TransferStatus,
) -> (TransferStatus, String) {
    let cause = cause.trim_end_matches('.');
    match returned {
        Returned::Untouched { leftovers } => (
            settled,
            format!("{cause}. A origem ficou como estava.{}", leftovers.text()),
        ),
        Returned::Back { leftovers, issue } => (
            settled,
            match issue {
                None => format!("{cause}. A origem foi devolvida.{}", leftovers.text()),
                Some(issue) => format!(
                    "{cause}. A origem foi devolvida, mas não está inteira no ar em \
                     {source_host}: {issue}.{}",
                    leftovers.text()
                ),
            },
        ),
        Returned::CleanupPending { reason, leftovers } => (
            TransferStatus::Running,
            format!(
                "{cause}{CLEANUP_PENDING} ({}): a origem está no ar em {source_host}, e os \
                 containers do destino podem estar rodando ao mesmo tempo. A central tenta \
                 tirá-los sozinha até conseguir.{}",
                reason.trim_end_matches('.'),
                leftovers.text()
            ),
        ),
        Returned::Pending(reason) => (
            TransferStatus::Running,
            format!("{cause}{RETURN_PENDING} ({reason}): a central segue tentando sozinha"),
        ),
        Returned::NeedsChoice(reason) => (
            TransferStatus::Running,
            format!(
                "{cause}{RETURN_PENDING} ({reason}): escolha entre ficar com o destino e religar \
                 o que resta da origem em {source_host}"
            ),
        ),
        Returned::Lost(reason) => (
            TransferStatus::Failed,
            format!("{cause}. A origem NÃO voltou em {source_host}: {reason}"),
        ),
    }
}

/// Registra a falha, ou o cancelamento (`failure` vazio: nada falhou, só
/// parou). Com a origem ainda por devolver, a migração continua em
/// andamento: sem sinal de vida, [`recover_interrupted`] tenta de novo.
/// `finished_at` marca a falha, e é dele que se conta a desistência.
async fn close_failed(
    ctx: &AppContext,
    transfer: &docker_transfers::Model,
    failure: Option<&str>,
    returned: &Returned,
    now: chrono::DateTime<Utc>,
) {
    // Relida: o cancelamento pode ter sido pedido durante a devolução.
    let current = repository::find(&ctx.db, transfer.id).await.ok();
    let cancelled = failure.is_none() || current.as_ref().is_some_and(repository::cancel_requested);
    let cause = match (cancelled, failure) {
        // Uma tentativa anterior já gravou o motivo.
        (true, Some(failure)) if transfer.finished_at.is_some() => failure.to_string(),
        (true, failure) => cancel::cause(current.as_ref().unwrap_or(transfer), failure),
        (false, failure) => failure.unwrap_or_default().to_string(),
    };
    let first = transfer.finished_at.is_none();
    // Religada à mão com o destino fora do ar: não foi uma falha.
    let revived = repository::spec_of(transfer).is_ok_and(|spec| spec.keep_volumes);
    let settled = if revived {
        TransferStatus::Undone
    } else if cancelled {
        TransferStatus::Cancelled
    } else {
        TransferStatus::Failed
    };
    let (to, error) = closing(&cause, &transfer.source_host_name, returned, settled);
    let pending = match returned {
        Returned::CleanupPending { .. } => Some(PendingReturn::TargetCleanup),
        Returned::Pending(_) => Some(PendingReturn::SourceReturn),
        Returned::NeedsChoice(_) => Some(PendingReturn::SourceLost),
        _ => None,
    };
    let changed = pending.is_some()
        && repository::spec_of(transfer).map_or(true, |spec| spec.pending != pending);
    if let Err(error) = repository::set_pending(&ctx.db, transfer.id, pending).await {
        // Sem este registro a tentativa seguinte refaria tudo, que é o seguro.
        tracing::warn!(id = transfer.id, %error, "a pendência da migração não foi gravada");
    }
    let recorded = repository::transition(
        &ctx.db,
        transfer.id,
        &[TransferStatus::Running],
        to,
        Change {
            error: Some(Some(error.clone())),
            finished: first || to.is_terminal(),
            ..Change::default()
        },
    )
    .await;
    match recorded {
        Ok(true) => {}
        Ok(false) => {
            settle_outside(ctx, transfer, to, error, pending).await;
            return;
        }
        Err(error) => {
            // Segue sem sinal de vida: a rotina do líder refaz a devolução.
            tracing::warn!(id = transfer.id, %error, "a falha da migração não foi gravada");
            return;
        }
    }
    events::publish(ctx, transfer.id).await;
    // Quem cancelou ou religou está vendo: só avisa se ficou alguma dúvida.
    let moment = match (pending, cancelled, to) {
        (Some(PendingReturn::TargetCleanup), _, _) => events::Moment::BothMayRun,
        (_, _, TransferStatus::Cancelled | TransferStatus::Undone) => return,
        (_, true, _) => events::Moment::CancelIncomplete,
        (_, false, _) => events::Moment::Failed,
    };
    let overdue = pending.is_some()
        && transfer
            .reminded_at
            .is_none_or(|at| now - at.with_timezone(&Utc) >= REMIND_EVERY);
    if first || changed || overdue || to.is_terminal() {
        if let Ok(updated) = repository::find(&ctx.db, transfer.id).await {
            events::notify(ctx, moment, &updated).await;
        }
        if pending.is_some() {
            if let Err(error) = repository::mark_reminded(&ctx.db, transfer.id, now).await {
                tracing::warn!(id = transfer.id, %error, "o aviso da migração não foi anotado");
            }
        }
    }
}

/// O registro saiu de `running` por fora desta execução. O que ela sabe não se
/// perde: avisa sempre como crítico e, se a linha ainda é a desta migração e
/// ficou alguma dúvida, volta a acompanhá-la.
async fn settle_outside(
    ctx: &AppContext,
    transfer: &docker_transfers::Model,
    to: TransferStatus,
    error: String,
    pending: Option<PendingReturn>,
) {
    tracing::error!(id = transfer.id, %error, "o registro da migração mudou por fora");
    // Um backup restaurado pode ter posto outra migração neste id.
    let same = repository::find(&ctx.db, transfer.id)
        .await
        .is_ok_and(|current| {
            current.source_ref == transfer.source_ref
                && current.source_host_key == transfer.source_host_key
                && current.created_at == transfer.created_at
        });
    if same {
        let recorded = repository::transition(
            &ctx.db,
            transfer.id,
            &[
                TransferStatus::Failed,
                TransferStatus::Cancelled,
                TransferStatus::Undone,
                TransferStatus::Completed,
            ],
            to,
            Change {
                error: Some(Some(error.clone())),
                finished: true,
                ..Change::default()
            },
        )
        .await;
        if let Err(error) = recorded {
            tracing::warn!(id = transfer.id, %error, "o desfecho da migração não foi gravado");
        }
        events::publish(ctx, transfer.id).await;
    }
    let shown = docker_transfers::Model {
        error: Some(error),
        ..transfer.clone()
    };
    let moment = if pending == Some(PendingReturn::TargetCleanup) {
        events::Moment::BothMayRun
    } else {
        events::Moment::Failed
    };
    events::notify(ctx, moment, &shown).await;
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

/// O que ocupa um dos projetos das pontas agora: o que a central acompanha (uma
/// limpeza, um deploy, uma operação que ela acabou de aceitar) e o que o agente
/// ainda executa sem que ninguém aqui saiba.
async fn occupied(
    ctx: &AppContext,
    ends: &[(DockerHost, Option<&str>)],
    spec: &TransferSpec,
) -> AppResult<Option<String>> {
    for (host, project) in ends {
        // A origem avulsa não tem projeto, mas pode estar sendo atualizada.
        let updating = operations::in_flight(host.key, "update");
        if let Some(container) = spec.containers.iter().find(|container| {
            updating.iter().any(|target| {
                *target == container.name
                    || (target.len() >= 12 && container.id.starts_with(target.as_str()))
                    || *target == container.id
            })
        }) {
            return Ok(Some(format!(
                "O container {} está recebendo uma imagem nova",
                container.name
            )));
        }
        let Some(project) = project else { continue };
        if prune_jobs::running(ctx, host.key, project) {
            return Ok(Some(busy_text(project, ProjectOperation::Prune)));
        }
        let composing = operations::in_flight(host.key, "compose");
        if composing
            .iter()
            .any(|target| target.split('/').next() == Some(*project))
        {
            return Ok(Some(busy_text(project, ProjectOperation::Compose)));
        }
        if deploying(ctx, host.key, project).await? {
            return Ok(Some(busy_text(project, ProjectOperation::Deploy)));
        }
        if let Some(operation) = host.stacks.project_activity(project).await?.operation {
            return Ok(Some(busy_text(project, operation)));
        }
    }
    Ok(None)
}

/// O deploy contínuo está publicando este projeto?
async fn deploying(ctx: &AppContext, host: HostKey, project: &str) -> AppResult<bool> {
    for target in followers::deploy_targets_of(&ctx.db, &host.to_string(), project).await? {
        if deploy_runs::running_on(&ctx.db, target.id).await? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Espera os dois projetos ficarem livres, sem ter mexido em nada. Se esperou,
/// o que foi conferido pode não valer mais: confere de novo e devolve a migração
/// com o plano renovado.
async fn ready_ends(
    ctx: &AppContext,
    transfer: &docker_transfers::Model,
    gate: &Gate,
    console: &mut TransferConsole,
) -> AppResult<docker_transfers::Model> {
    gate.check_recorded().await?;
    let kind = TransferKind::parse(&transfer.kind)?;
    let spec = repository::spec_of(transfer)?;
    let ends = [
        (
            source_of(ctx, transfer)?,
            source_project(kind, &transfer.source_ref, &spec),
        ),
        (
            target_of(ctx, transfer)?,
            Some(transfer.target_project.as_str()),
        ),
    ];
    let since = tokio::time::Instant::now();
    let mut waited = false;
    while let Some(busy) = occupied(ctx, &ends, &spec).await? {
        if since.elapsed() >= BUSY_PATIENCE {
            return Err(AppError::conflict(format!(
                "{busy} há mais de {} min",
                BUSY_PATIENCE.as_secs() / 60
            )));
        }
        if !waited {
            waited = true;
            console
                .line(format!("{busy}: esperando para começar…"))
                .await;
            console.flush().await;
        }
        gate.or(async {
            tokio::time::sleep(BUSY_LOOK_EVERY).await;
            Ok(())
        })
        .await?;
    }
    if !waited {
        return Ok(transfer.clone());
    }
    console
        .line("Livre. Conferindo de novo, porque a espera pode ter mudado a origem…")
        .await;
    let planned = ready_to_begin(ctx, transfer).await.map_err(|reason| {
        AppError::conflict(format!(
            "Depois da espera a conferência não passou mais: {reason}"
        ))
    })?;
    repository::save_plan(
        &ctx.db,
        transfer.id,
        &planned.view.spec,
        &planned.view.compose,
    )
    .await?;
    gate.check_recorded().await?;
    repository::find(&ctx.db, transfer.id).await
}

#[allow(clippy::too_many_lines)]
async fn execute(
    ctx: &AppContext,
    transfer: &docker_transfers::Model,
    console: &mut TransferConsole,
    progress: &mut Progress,
    gate: &Gate,
) -> AppResult<()> {
    let (source, target) = (source_of(ctx, transfer)?, target_of(ctx, transfer)?);
    let mut spec = repository::spec_of(transfer)?;
    // Antes de criar qualquer coisa: é o que a recuperação lê se este processo
    // cair.
    progress.target_dirs = target
        .stacks
        .project_activity(&transfer.target_project)
        .await?
        .stack_dirs;
    spec.target_dirs.clone_from(&progress.target_dirs);
    spec.target_started = Some(false);
    repository::save_spec(&ctx.db, transfer.id, &spec).await?;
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
    for network in spec.networks.clone() {
        gate.check()?;
        if existing_networks.contains(&network.name) {
            continue;
        }
        target
            .engine
            .create_network(&network.name, &network.driver)
            .await?;
        progress.created_networks.push(network.name.clone());
        spec.created_networks.push(network.name.clone());
        repository::save_spec(&ctx.db, transfer.id, &spec).await?;
        console
            .line(format!("Rede {} criada no destino", network.name))
            .await;
    }
    // No mesmo servidor (clone com outro nome), as imagens já estão lá.
    let same_host = transfer.source_host_key == transfer.target_host_key;
    for image in spec.images.iter().filter(|image| image.carry && !same_host) {
        progress.carried_images = true;
        gate.or(carry_image(&source, &target, &image.reference, console))
            .await?;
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
            gate.check()?;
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
                gate.check()?;
                sync_volume(
                    &source,
                    &target,
                    transfer.id,
                    images,
                    copy,
                    true,
                    gate,
                    console,
                )
                .await?;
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
        gate.check_recorded().await?;
        progress.source_stopped = true;
        stop_source(
            ctx,
            transfer.id,
            &source,
            &state,
            Some(gate),
            &mut progress.stops,
            console,
        )
        .await?;
    }

    if let Some(images) = &rsync {
        console.stage(TransferStage::FinalSync).await;
        console.line("Só a diferença, com a origem parada").await;
        for copy in &copies {
            gate.check()?;
            sync_volume(
                &source,
                &target,
                transfer.id,
                images,
                copy,
                false,
                gate,
                console,
            )
            .await?;
        }
    } else {
        console.stage(TransferStage::CopyVolumes).await;
    }
    for copy in copies.iter().filter(|_| rsync.is_none()) {
        gate.check()?;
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
                gate.token(),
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
    gate.check_recorded().await?;
    spec.target_started = Some(true);
    // A prova de que um container é desta migração, no próprio container.
    compose = compose_file::stamp(&compose, TRANSFER_LABEL, &transfer.id.to_string())?;
    spec.labelled = true;
    let up_at = Utc::now();
    spec.up_at = Some(up_at.to_rfc3339());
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

    gate.check_recorded().await?;
    console.stage(TransferStage::StartTarget).await;
    progress.target_started = true;
    progress.labelled = true;
    progress.up_at = Some(up_at);
    let first = deploy(&target, transfer, &compose, &env, gate, console).await;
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
            gate.check_recorded().await?;
            // O destino não alcançou o registry (rede, credencial): leva da
            // origem o que faltou e tenta de novo, uma vez.
            console
                .line("O destino não baixou do registry: levando as imagens da origem…")
                .await;
            for reference in &pulled {
                progress.carried_images = true;
                gate.or(carry_image(&source, &target, reference, console))
                    .await?;
            }
            for image in &mut spec.images {
                image.carry = true;
            }
            compose = compose_file::pin_local(&compose, &pulled)?;
            repository::save_plan(&ctx.db, transfer.id, &spec, &compose).await?;
            gate.check_recorded().await?;
            deploy(&target, transfer, &compose, &env, gate, console)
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
#[allow(clippy::too_many_arguments)]
async fn sync_volume(
    source: &DockerHost,
    target: &DockerHost,
    transfer: i64,
    images: &(String, String),
    copy: &VolumeCopy,
    hot: bool,
    gate: &Gate,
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
            gate.token(),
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
/// volta sem erro com cada container conferido parado. Com `gate`, o
/// cancelamento é visto entre um container e outro — nunca com um `stop` no ar,
/// que terminaria depois de a origem ser religada.
async fn stop_source(
    ctx: &AppContext,
    transfer: i64,
    source: &DockerHost,
    state: &SourceState<'_>,
    gate: Option<&Gate>,
    stops: &mut BTreeMap<String, String>,
    console: &mut TransferConsole,
) -> AppResult<()> {
    for located in &state.found {
        if let Some(gate) = gate {
            gate.check()?;
        }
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
            // Anotado antes: sem resposta, o `stop` ainda pode acontecer
            // depois.
            let now = Utc::now();
            stops.insert(name.clone(), now.to_rfc3339());
            repository::note_stop(&ctx.db, transfer, name, now).await?;
            source
                .engine
                .container_action(&located.id, ContainerAction::Stop)
                .await?;
            stops.remove(name);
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
    stops: &BTreeMap<String, String>,
    console: &mut TransferConsole,
) -> AppResult<()> {
    let mut failures = Vec::new();
    for located in &state.found {
        match restore_container(source, located, stops, Utc::now()).await {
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

/// Um `stop` pedido em `sent`, sem resposta, ainda pode parar o container? O
/// prazo é o dele (`StopTimeout`; negativo é sem prazo), com folga.
fn may_still_stop(
    sent: Option<&str>,
    stop_timeout: Option<i64>,
    now: chrono::DateTime<Utc>,
) -> bool {
    let Some(sent) = sent.and_then(|raw| chrono::DateTime::parse_from_rfc3339(raw).ok()) else {
        return false;
    };
    let grace = match stop_timeout.unwrap_or(10) {
        seconds if seconds < 0 => chrono::Duration::hours(24),
        seconds => chrono::Duration::seconds(seconds.min(86_400)),
    };
    now - sent.with_timezone(&Utc) < grace + STOP_MARGIN
}

async fn restore_container(
    source: &DockerHost,
    located: &Located<'_>,
    stops: &BTreeMap<String, String>,
    now: chrono::DateTime<Utc>,
) -> AppResult<()> {
    let policy = RestartPolicy::parse(&located.container.restart).unwrap_or(RestartPolicy::No);
    source
        .engine
        .container_action(&located.id, ContainerAction::SetRestartPolicy { policy })
        .await?;
    if !located.container.running {
        return Ok(());
    }
    // Lido de novo: a leitura do começo da devolução pode ter minutos.
    let current = source.engine.inspect_container_raw(&located.id).await?;
    if !is_running(&current)? {
        source
            .engine
            .container_action(&located.id, ContainerAction::Start)
            .await?;
        return Ok(());
    }
    let sent = stops.get(&located.container.name).map(String::as_str);
    let timeout = current
        .pointer("/Config/StopTimeout")
        .and_then(Value::as_i64);
    if may_still_stop(sent, timeout, now) {
        return Err(AppError::service_unavailable(
            "o pedido de parar ficou sem resposta, e o container ainda pode parar",
        ));
    }
    Ok(())
}

async fn project_containers(
    target: &DockerHost,
    project: &str,
) -> AppResult<Vec<DockerContainerSummary>> {
    Ok(engine::list_containers(target.engine.as_ref())
        .await?
        .into_iter()
        .filter(|container| {
            container.labels.get(PROJECT_LABEL).map(String::as_str) == Some(project)
        })
        .collect())
}

/// Remove os containers e devolve os que ficaram, com o motivo.
async fn remove_containers(
    target: &DockerHost,
    containers: &[DockerContainerSummary],
    console: &mut TransferConsole,
) -> Vec<String> {
    let mut failures = Vec::new();
    for container in containers {
        let name = container.display_name();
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
    failures
}

/// Por que um container do projeto é (ou não) desta migração.
struct Proof<'a> {
    transfer: i64,
    /// Os containers dela levam o label; `false` nas de antes dele, que se provam
    /// pela pasta da stack.
    labelled: bool,
    dirs: &'a [String],
}

impl Proof<'_> {
    fn covers(&self, labels: &HashMap<String, String>, dirs: &[String], repository: bool) -> bool {
        match labels.get(TRANSFER_LABEL) {
            Some(id) => *id == self.transfer.to_string(),
            None => {
                !self.labelled
                    && !repository
                    && labels.get(WORKING_DIR_LABEL).is_some_and(|dir| {
                        dirs.iter()
                            .chain(self.dirs)
                            .any(|ours| ours.trim_end_matches('/') == dir.trim_end_matches('/'))
                    })
            }
        }
    }
}

/// O container pode estar atendendo? Só o que parou de vez não conta.
fn may_run(container: &DockerContainerSummary) -> bool {
    !matches!(container.state.as_str(), "exited" | "created" | "dead")
}

/// O agente reconectou depois do `up`, e há pouco: outro processo dele pode ter
/// deixado um comando rodando. Sem saber quando o `up` foi, a reconexão recente
/// já basta.
fn doubtful(
    connected_at: chrono::DateTime<Utc>,
    up_at: Option<chrono::DateTime<Utc>>,
    now: chrono::DateTime<Utc>,
) -> bool {
    now - connected_at < RECONNECT_DOUBT && up_at.is_none_or(|up_at| connected_at > up_at)
}

fn just_reconnected(
    ctx: &AppContext,
    host: HostKey,
    up_at: Option<chrono::DateTime<Utc>>,
    now: chrono::DateTime<Utc>,
) -> bool {
    AgentHub::from_context(ctx)
        .ok()
        .and_then(|hub| hub.get(host.probe_id()))
        .is_none_or(|session| doubtful(session.connected_at, up_at, now))
}

/// Remove um volume, insistindo enquanto ele está em uso.
async fn remove_volume_patiently(target: &DockerHost, volume: &str) -> Result<(), DockerError> {
    let mut attempt = 1;
    loop {
        match target.engine.remove_volume(volume, false).await {
            Err(DockerError::Conflict) if attempt < VOLUME_REMOVE_ATTEMPTS => {
                attempt += 1;
                tokio::time::sleep(VOLUME_REMOVE_WAIT).await;
            }
            result => return result,
        }
    }
}

/// A origem está alcançável, inteira e no ar **agora**? `Err` com o que falta.
async fn source_proof(ctx: &AppContext, transfer: &docker_transfers::Model) -> Result<(), String> {
    let unsure = |error: AppError| format!("não deu para conferir a origem ({error})");
    let spec = repository::spec_of(transfer).map_err(unsure)?;
    if spec.containers.is_empty() {
        return Err("não há registro dos containers dela".into());
    }
    let source = source_of(ctx, transfer).map_err(unsure)?;
    // Um container que cai logo depois de ligado ainda apareceria rodando.
    tokio::time::sleep(LOOK_GAP).await;
    let state = survey(&source, &spec).await.map_err(unsure)?;
    if !state.missing.is_empty() {
        return Err(format!("nela não existe mais {}", state.missing.join(", ")));
    }
    for located in state.found.iter().filter(|found| found.container.running) {
        if !is_running(&located.inspect).map_err(unsure)? {
            return Err(format!("{} não está rodando", located.container.name));
        }
    }
    Ok(())
}

/// O volume é o que esta migração criou?
fn carries_mark(volume: &Value, transfer: i64) -> bool {
    volume
        .pointer("/Labels")
        .and_then(|labels| labels.get(TRANSFER_LABEL))
        .and_then(Value::as_str)
        == Some(transfer.to_string().as_str())
}

/// O que aconteceu com os volumes do destino.
#[derive(Default)]
struct Sweep {
    failures: Vec<String>,
    /// Sem a marca da migração.
    unmarked: Vec<String>,
    /// Nenhum foi tocado, e por quê: a origem não provou que tem os dados.
    withheld: Option<String>,
}

/// Tira do destino os volumes que esta migração criou (a marca dela).
///
/// **Único caminho que apaga volume do destino**: só segue com a origem conferida
/// nesta mesma tentativa ([`source_proof`]), porque a cópia dele pode ser a única.
async fn remove_target_volumes(
    ctx: &AppContext,
    transfer: &docker_transfers::Model,
    target: &DockerHost,
    volumes: &[String],
    console: &mut TransferConsole,
) -> Sweep {
    if volumes.is_empty() {
        return Sweep::default();
    }
    if let Err(issue) = source_proof(ctx, transfer).await {
        console
            .line(format!("Destino: volumes guardados — {issue}"))
            .await;
        return Sweep {
            withheld: Some(issue),
            ..Sweep::default()
        };
    }
    let mut failures = Vec::new();
    let mut unmarked = Vec::new();
    for volume in volumes {
        let raw = match target.engine.inspect_volume_raw(volume).await {
            Ok(raw) => raw,
            Err(DockerError::NotFound) => continue,
            Err(error) => {
                failures.push(format!("volume {volume} ({error})"));
                continue;
            }
        };
        if !carries_mark(&raw, transfer.id) {
            unmarked.push(format!("volume {volume}"));
            continue;
        }
        match remove_volume_patiently(target, volume).await {
            Ok(()) => {
                console
                    .line(format!("Destino: volume {volume} removido"))
                    .await;
            }
            Err(DockerError::NotFound) => {}
            Err(error) => failures.push(format!("volume {volume} ({error})")),
        }
    }
    Sweep {
        failures,
        unmarked,
        withheld: None,
    }
}

fn leftovers(failures: Vec<String>) -> AppResult<()> {
    if failures.is_empty() {
        Ok(())
    } else {
        Err(AppError::service_unavailable(failures.join("; ")))
    }
}

/// Tira os containers da migração do destino. Devolve o que sobrou e, sem dúvida
/// nenhuma, o destino em mãos (`None` quando ele não é preciso e está fora do
/// ar). Os volumes ficam para depois ([`clear_rest`]).
async fn stop_target(
    ctx: &AppContext,
    transfer: &docker_transfers::Model,
    progress: &Progress,
    console: &mut TransferConsole,
    now: chrono::DateTime<Utc>,
) -> (Leftovers, Result<Option<DockerHost>, Alive>) {
    let mut left = Leftovers::default();
    if progress.carried_images {
        left.idle.push("as imagens levadas da origem".into());
    }
    let target = target_of(ctx, transfer);
    if !progress.target_started {
        return (left, Ok(target.ok()));
    }
    left.idle
        .extend([PROJECT_NETWORKS.to_string(), PROJECT_DIR.to_string()]);
    let project = &transfer.target_project;
    let cleared = match &target {
        Err(error) => Err(error.to_string()),
        Ok(target) if just_reconnected(ctx, target.key, progress.up_at, now) => Err(format!(
            "o agente de {} reconectou há pouco, e pode ainda estar terminando o que fazia",
            transfer.target_host_name
        )),
        Ok(target) => {
            let proof = Proof {
                transfer: transfer.id,
                labelled: progress.labelled,
                dirs: &progress.target_dirs,
            };
            clear_containers(ctx, target, project, Some(&proof), &mut left, console).await
        }
    };
    match (cleared, target) {
        (Ok(()), target) => (left, Ok(target.ok())),
        (Err(reason), _) => {
            untouched(progress, &mut left);
            console.line(format!("✖ Destino: {reason}")).await;
            let alive = Alive {
                reason,
                reachable: target_of(ctx, transfer).is_ok(),
            };
            (left, Err(alive))
        }
    }
}

/// As redes que o compose criou para o projeto no destino.
const PROJECT_NETWORKS: &str = "as redes do projeto";
/// A pasta da stack no destino.
const PROJECT_DIR: &str = "a pasta do projeto (o compose e o .env, com as senhas)";

/// Apaga a pasta que a migração gravou no destino, com os containers dela já
/// fora. Devolve o que ficou, para o aviso: a origem já voltou, e uma sobra
/// parada não muda o desfecho.
async fn discard_dir(
    transfer: &docker_transfers::Model,
    target: &DockerHost,
    console: &mut TransferConsole,
) -> Option<String> {
    let left = match target
        .stacks
        .discard_stack(&transfer.target_project, transfer.id)
        .await
    {
        Ok(outcome) if outcome.remaining.is_empty() => {
            console
                .line("Destino: pasta do projeto apagada (o compose e o .env)")
                .await;
            return None;
        }
        Ok(outcome) => format!(
            "na pasta do projeto, o que não é da migração ({})",
            outcome.remaining.join(", ")
        ),
        Err(error) => format!("{PROJECT_DIR}: {error}"),
    };
    console.line(format!("Destino: ficou {left}")).await;
    Some(left)
}

/// Os volumes e as redes que a migração criou e que ficam por ora.
fn untouched(progress: &Progress, left: &mut Leftovers) {
    let volumes = progress.created_volumes.iter();
    left.kept
        .extend(volumes.map(|volume| format!("volume {volume}")));
    let networks = progress.created_networks.iter();
    left.kept
        .extend(networks.map(|network| format!("rede {network}")));
}

/// Os containers do destino podem estar rodando, ou ainda vir a rodar.
struct Alive {
    reason: String,
    /// O agente do destino responde: dá para esperar por ele antes de religar a
    /// origem.
    reachable: bool,
}

/// O resto do que a migração criou no destino, com os containers dela já fora.
/// Devolve o que não está certo na origem, quando foi isso que guardou os
/// volumes.
async fn clear_rest(
    ctx: &AppContext,
    transfer: &docker_transfers::Model,
    target: Option<&DockerHost>,
    progress: &Progress,
    left: &mut Leftovers,
    console: &mut TransferConsole,
) -> Option<String> {
    let Some(target) = target.filter(|_| !progress.keep_volumes) else {
        untouched(progress, left);
        return None;
    };
    let sweep =
        remove_target_volumes(ctx, transfer, target, &progress.created_volumes, console).await;
    left.ours.extend(sweep.failures);
    left.unsure.extend(sweep.unmarked);
    if sweep.withheld.is_some() {
        untouched(progress, left);
        return sweep.withheld;
    }
    for network in &progress.created_networks {
        match target.engine.remove_network(network).await {
            Ok(()) => {
                console
                    .line(format!("Destino: rede {network} removida"))
                    .await;
            }
            Err(DockerError::NotFound) => {}
            Err(error) => left.ours.push(format!("rede {network} ({error})")),
        }
    }
    if progress.target_started {
        left.idle.retain(|item| item != PROJECT_DIR);
        left.idle
            .extend(discard_dir(transfer, target, console).await);
    }
    None
}

/// Tira os containers do projeto — todos, ou só os que `proof` cobre — e confere
/// que ele ficou vazio e parado em [`CLEAN_LOOKS`] leituras espaçadas: um comando
/// que termina entre duas delas ainda aparece na segunda. `Err` com o motivo
/// quando algum pode ter ficado de pé, ou ainda pode subir.
async fn clear_containers(
    ctx: &AppContext,
    target: &DockerHost,
    project: &str,
    proof: Option<&Proof<'_>>,
    left: &mut Leftovers,
    console: &mut TransferConsole,
) -> Result<(), String> {
    let mut clean = 0;
    for look in 0..MAX_LOOKS {
        if look > 0 {
            tokio::time::sleep(LOOK_GAP).await;
        }
        // Primeiro o que está em curso, depois a lista: na ordem contrária, um
        // container criado entre as duas passaria despercebido.
        if deploying(ctx, target.key, project)
            .await
            .map_err(|error| format!("não deu para conferir os deploys: {error}"))?
        {
            return Err(busy_text(project, ProjectOperation::Deploy));
        }
        let activity = target
            .stacks
            .project_activity(project)
            .await
            .map_err(|error| {
                format!("não deu para conferir o que o agente está fazendo: {error}")
            })?;
        if let Some(operation) = activity.operation {
            return Err(busy_text(project, operation));
        }
        let containers = project_containers(target, project)
            .await
            .map_err(|error| format!("não deu para listar os containers: {error}"))?;
        let (ours, others): (Vec<_>, Vec<_>) = containers.into_iter().partition(|container| {
            proof.is_none_or(|proof| {
                proof.covers(
                    &container.labels,
                    &activity.stack_dirs,
                    activity.has_repository,
                )
            })
        });
        let running: Vec<String> = others
            .iter()
            .filter(|container| may_run(container))
            .map(DockerContainerSummary::display_name)
            .collect();
        if !ours.is_empty() {
            clean = 0;
            let failures = remove_containers(target, &ours, console).await;
            if !failures.is_empty() {
                return Err(failures.join("; "));
            }
        }
        if !running.is_empty() {
            return Err(format!(
                "no projeto {project} roda {}, e não há prova de que seja desta migração",
                running.join(", ")
            ));
        }
        if ours.is_empty() {
            clean += 1;
            if clean == CLEAN_LOOKS {
                left.unsure.extend(
                    others
                        .iter()
                        .map(|container| format!("container {}", container.display_name())),
                );
                return Ok(());
            }
        }
    }
    Err(format!(
        "os containers do projeto {project} continuam aparecendo"
    ))
}

/// Depois de uma falha: o destino para, a origem volta e só então o que a
/// migração copiou sai.
///
/// Enquanto o agente do destino responde e os containers dele podem rodar, a
/// origem espera: as duas cópias gravariam ao mesmo tempo. Com ele fora do ar, a
/// origem volta — o serviço não fica refém de um servidor que talvez não volte
/// — e a limpeza do destino segue pendente, com aviso.
async fn roll_back(
    ctx: &AppContext,
    transfer: &docker_transfers::Model,
    progress: &Progress,
    console: &mut TransferConsole,
    now: chrono::DateTime<Utc>,
) -> Returned {
    if !progress.source_stopped || progress.source_back {
        let (mut leftovers, stopped) = stop_target(ctx, transfer, progress, console, now).await;
        return match stopped {
            Err(alive) => Returned::CleanupPending {
                reason: alive.reason,
                leftovers,
            },
            Ok(target) => {
                let issue = clear_rest(
                    ctx,
                    transfer,
                    target.as_ref(),
                    progress,
                    &mut leftovers,
                    console,
                )
                .await;
                if progress.source_back {
                    Returned::Back { leftovers, issue }
                } else {
                    Returned::Untouched { leftovers }
                }
            }
        };
    }
    let spec = match repository::spec_of(transfer) {
        Ok(spec) => spec,
        Err(error) => return Returned::Pending(error.to_string()),
    };
    let surveyed = match source_of(ctx, transfer) {
        Ok(source) => survey(&source, &spec).await.map(|state| (source, state)),
        Err(error) => Err(error),
    };
    let (source, state) = match surveyed {
        Ok(surveyed) => surveyed,
        Err(error) => {
            // Sem ver a origem, o destino para, mas os volumes ficam: podem ser
            // a única cópia.
            let (_, stopped) = stop_target(ctx, transfer, progress, console, now).await;
            return Returned::Pending(match stopped {
                Ok(_) => error.to_string(),
                Err(alive) => format!("{error}; no destino: {}", alive.reason),
            });
        }
    };
    if !state.missing.is_empty() {
        let reason = format!("não existe mais {}", state.missing.join(", "));
        if progress.target_started && !progress.force {
            return Returned::NeedsChoice(format!(
                "{reason}. O destino não foi mexido, porque pode ser a única cópia, e o que resta \
                 da origem ficou parado, para não rodar junto com ele"
            ));
        }
        if !progress.target_started {
            return match restore_source(&source, &state, &progress.stops, console).await {
                Ok(()) => Returned::Lost(reason),
                // Pode ser passageira: a que não voltou não encerra.
                Err(error) => Returned::Pending(format!("{reason}. {error}")),
            };
        }
    }
    let (mut leftovers, stopped) = stop_target(ctx, transfer, progress, console, now).await;
    if let Err(alive) = &stopped {
        if alive.reachable && !progress.force {
            return Returned::Pending(format!(
                "ela espera o destino sair do ar, para as duas cópias não gravarem juntas: {}",
                alive.reason
            ));
        }
    }
    if let Err(error) = restore_source(&source, &state, &progress.stops, console).await {
        console.line(format!("✖ {error}")).await;
        return Returned::Pending(error.to_string());
    }
    match stopped {
        Err(alive) => Returned::CleanupPending {
            reason: alive.reason,
            leftovers,
        },
        Ok(target) => {
            let issue = clear_rest(
                ctx,
                transfer,
                target.as_ref(),
                progress,
                &mut leftovers,
                console,
            )
            .await;
            Returned::Back { leftovers, issue }
        }
    }
}

struct DeployFailure {
    error: AppError,
    /// A falha foi na etapa de baixar imagens.
    at_pull: bool,
}

/// Sobe a stack no destino. O cancelamento não a corta: o agente seguiria
/// criando containers depois de a origem voltar. Ela responde (o `up` tem teto),
/// e só então o destino é desfeito.
async fn deploy(
    target: &DockerHost,
    transfer: &docker_transfers::Model,
    compose: &str,
    env: &str,
    gate: &Gate,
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
    let mut told = false;
    loop {
        tokio::select! {
            chunk = receiver.recv() => match chunk {
                Some(StackChunk::Stage { stage: current }) => stage = Some(current),
                Some(StackChunk::Line { text }) => console.line(format!("  {text}")).await,
                None => break,
            },
            () = gate.token().cancelled(), if !told => {
                told = true;
                console
                    .line(
                        "Cancelamento pedido: esperando o destino responder para tirá-lo sem \
                         deixar nada pela metade…",
                    )
                    .await;
                console.flush().await;
            }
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
    /// Encerrar uma migração pendente sem terminar de desfazê-la (o servidor não
    /// volta mais): o operador assume conferir os dois lados.
    DropCleanup,
    /// Tentar de novo agora o que a rotina tentaria daqui a pouco.
    RetryPending,
    /// Religar a origem de uma migração pendente mesmo sem certeza de que o
    /// destino parou.
    ForceSource,
    /// Parte da origem sumiu: ficar com o destino e encerrar.
    KeepTarget,
    /// Religar a origem com o destino fora do ar, onde "Desfazer" não alcança.
    ReviveSource,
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
            // Também o "Desfazer" que tirou o destino do ar e não terminou.
            Self::DropCleanup => &[TransferStatus::Running, TransferStatus::AwaitingDecision],
            Self::RetryPending | Self::ForceSource | Self::KeepTarget => &[TransferStatus::Running],
            Self::ReviveSource => &[
                TransferStatus::AwaitingDecision,
                TransferStatus::SourceRetired,
            ],
        }
    }

    /// As pendências em que a decisão cabe; vazio quando ela não depende de uma.
    const fn for_pending(self) -> &'static [PendingReturn] {
        use PendingReturn::{SourceLost, SourceReturn, TargetCleanup};
        match self {
            Self::DropCleanup | Self::RetryPending => &[SourceReturn, TargetCleanup, SourceLost],
            Self::ForceSource => &[SourceReturn, SourceLost],
            Self::KeepTarget => &[SourceLost],
            _ => &[],
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::RetireSource => "Derrubar a origem",
            Self::KeepBoth => "Manter as duas",
            Self::Undo => "Desfazer",
            Self::RemoveSource { .. } => "Remover a origem de vez",
            Self::CancelSchedule => "Cancelar o agendamento",
            Self::DropCleanup => "Encerrar sem limpar o destino",
            Self::RetryPending => "Tentar agora",
            Self::ForceSource => "Religar a origem assim mesmo",
            Self::KeepTarget => "Ficar com o destino",
            Self::ReviveSource => "Religar a origem",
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
    // A vez primeiro: o estado lido antes dela pode ser o de uma ação que ainda
    // terminava.
    let turn = Turn::acquire(ctx, id).await?;
    let transfer = repository::find(&ctx.db, id).await?;
    let status = repository::status_of(&transfer)?;
    if !decision.allowed_from().contains(&status) {
        return Err(AppError::conflict(format!(
            "\"{}\" não cabe numa migração {}",
            decision.label(),
            status.describe()
        )));
    }
    let spec = repository::spec_of(&transfer)?;
    if (spec.undoing || spec.target_gone)
        && matches!(
            decision,
            Decision::RetireSource | Decision::RemoveSource { .. } | Decision::KeepBoth
        )
    {
        return Err(AppError::conflict(format!(
            "\"{}\" não cabe com o desfazer pela metade: a origem pode ser a única cópia. Termine \
             de desfazer",
            decision.label()
        )));
    }
    let pending = spec.pending;
    let half_undone = decision == Decision::DropCleanup
        && status == TransferStatus::AwaitingDecision
        && spec.target_gone;
    if !half_undone
        && !decision.for_pending().is_empty()
        && !pending.is_some_and(|pending| decision.for_pending().contains(&pending))
    {
        return Err(AppError::conflict(format!(
            "\"{}\" só cabe numa migração parada com essa pendência",
            decision.label()
        )));
    }
    if decision == Decision::ReviveSource && target_answers(ctx, &transfer).await {
        return Err(AppError::conflict(format!(
            "{} está respondendo: use \"Desfazer\", que tira o destino do ar antes de religar a \
             origem",
            transfer.target_host_name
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
    let task_ctx = ctx.clone();
    if matches!(decision, Decision::RetryPending | Decision::ForceSource) {
        let force = decision == Decision::ForceSource;
        let pending = transfer.clone();
        tokio::spawn(async move { resume(&task_ctx, &pending, turn, force, Utc::now()).await });
        return Ok(DockerTransferView::new(&transfer));
    }
    tokio::spawn(async move {
        let _turn = turn;
        apply(&task_ctx, id, decision, retain_days, user, Utc::now()).await;
    });
    Ok(DockerTransferView::new(&transfer))
}

/// O agente do destino está conectado e a Engine dele responde? Sem as duas,
/// "Desfazer" não alcança o destino.
async fn target_answers(ctx: &AppContext, transfer: &docker_transfers::Model) -> bool {
    match target_of(ctx, transfer) {
        Ok(target) => target.engine.list_containers_raw().await.is_ok(),
        Err(_) => false,
    }
}

async fn apply(
    ctx: &AppContext,
    id: i64,
    decision: Decision,
    retain_days: Option<Option<u32>>,
    user: Option<String>,
    now: chrono::DateTime<Utc>,
) {
    let Ok(transfer) = repository::find(&ctx.db, id).await else {
        return;
    };
    let mut console = console(ctx, &transfer);
    console.line(format!("── {} ──", decision.label())).await;
    let undoing = decision == Decision::Undo;
    let result = match mark_undoing(ctx, id, undoing).await {
        Ok(()) => perform(ctx, &transfer, decision, &mut console, now).await,
        Err(error) => Err(error),
    };
    let from = decision.allowed_from();
    let change = |to: TransferStatus| Change {
        decided_by: user.clone(),
        // A que volta a `running` já parou: só falta o destino.
        finished: to.is_terminal() || to == TransferStatus::Running,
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
        Ok(Settled { to, note }) => {
            let recorded = retry("gravar a decisão da migração", id, PERSISTENT, || {
                let change = Change {
                    error: Some(note.clone()),
                    ..change(to)
                };
                repository::transition(&ctx.db, id, from, to, change)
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
    if undoing {
        if let Err(error) = mark_undoing(ctx, id, false).await {
            // Segue preso ao projeto do destino, que é o lado seguro.
            tracing::warn!(id, %error, "o fim do desfazer não foi anotado");
        }
    }
    events::publish(ctx, id).await;
    if decision == Decision::ReviveSource {
        if let Ok(updated) = repository::find(&ctx.db, id).await {
            if repository::status_of(&updated).is_ok_and(|now| now == TransferStatus::Running) {
                events::notify(ctx, events::Moment::BothMayRun, &updated).await;
                let _ = repository::mark_reminded(&ctx.db, id, Utc::now()).await;
            }
        }
    }
}

/// Enquanto um "Desfazer" corre, o projeto do destino volta a ser desta
/// migração: um deploy ou uma atualização nele recriaria o que ela remove.
async fn mark_undoing(ctx: &AppContext, id: i64, undoing: bool) -> AppResult<()> {
    if repository::spec_of(&repository::find(&ctx.db, id).await?)?.undoing == undoing {
        return Ok(());
    }
    repository::edit_spec(&ctx.db, id, |spec| spec.undoing = undoing).await
}

/// Como uma decisão terminou, e o que a tela precisa dizer além do estado.
struct Settled {
    to: TransferStatus,
    note: Option<String>,
}

impl From<TransferStatus> for Settled {
    fn from(to: TransferStatus) -> Self {
        Self { to, note: None }
    }
}

async fn perform(
    ctx: &AppContext,
    transfer: &docker_transfers::Model,
    decision: Decision,
    console: &mut TransferConsole,
    now: chrono::DateTime<Utc>,
) -> AppResult<Settled> {
    let spec = repository::spec_of(transfer)?;
    let mode = TransferMode::parse(&transfer.mode)?;
    match decision {
        Decision::CancelSchedule => Ok(TransferStatus::Cancelled.into()),
        Decision::RetryPending | Decision::ForceSource => Err(AppError::Internal(anyhow::anyhow!(
            "a retomada não passa por aqui"
        ))),
        Decision::KeepTarget => {
            repository::set_pending(&ctx.db, transfer.id, None).await?;
            Ok(Settled {
                to: TransferStatus::Completed,
                note: Some(format!(
                    "Parte da origem tinha sumido, e o destino ficou no lugar dela. O que resta em \
                     {} está parado: confira {} em {} e remova a sobra quando quiser.",
                    transfer.source_host_name, transfer.target_project, transfer.target_host_name
                )),
            })
        }
        Decision::ReviveSource => {
            let source = source_of(ctx, transfer)?;
            let state = whole_source(&source, &spec).await?;
            restore_source(&source, &state, &spec.stops, console).await?;
            confirm_source(&source, &state).await?;
            point_back(ctx, transfer, console).await;
            repository::edit_spec(&ctx.db, transfer.id, |spec| {
                spec.pending = Some(PendingReturn::TargetCleanup);
                spec.keep_volumes = true;
            })
            .await?;
            let returned = Returned::CleanupPending {
                reason: format!("{} está fora do ar", transfer.target_host_name),
                leftovers: Leftovers::default(),
            };
            let (to, note) = closing(
                "Origem religada com o destino fora do ar",
                &transfer.source_host_name,
                &returned,
                TransferStatus::Undone,
            );
            Ok(Settled {
                to,
                note: Some(note),
            })
        }
        Decision::DropCleanup if spec.target_gone => {
            let proof = source_proof(ctx, transfer).await;
            let mut left = Leftovers::default();
            untouched(&Progress::recorded(transfer), &mut left);
            Ok(match proof {
                Ok(()) => Settled {
                    to: TransferStatus::Undone,
                    note: Some(format!("A origem está no ar.{}", left.text())),
                },
                Err(issue) => Settled {
                    to: TransferStatus::Failed,
                    note: Some(format!(
                        "Desfeita pela metade: o destino saiu do ar, e a origem precisa de \
                         atenção em {}: {issue}.{}",
                        transfer.source_host_name,
                        left.text()
                    )),
                },
            })
        }
        Decision::DropCleanup => {
            let source = if spec.pending == Some(PendingReturn::TargetCleanup) {
                "A origem foi devolvida"
            } else {
                "A origem NÃO foi religada pela central"
            };
            repository::set_pending(&ctx.db, transfer.id, None).await?;
            Ok(Settled {
                to: if repository::cancel_requested(transfer) {
                    TransferStatus::Cancelled
                } else {
                    TransferStatus::Failed
                },
                note: Some(format!(
                    "{}. {source}. Encerrada sem conferir o destino: os containers de {} em {} \
                     podem estar rodando.",
                    cause_of(transfer.error.as_deref().unwrap_or_default()),
                    transfer.target_project,
                    transfer.target_host_name
                )),
            })
        }
        Decision::RetireSource => {
            let source = source_of(ctx, transfer)?;
            let state = survey(&source, &spec).await?;
            for missing in &state.missing {
                console
                    .line(format!("Origem: {missing} já não existia"))
                    .await;
            }
            refuse_unstoppable(&state)?;
            let mut stops = spec.stops.clone();
            let stopped =
                stop_source(ctx, transfer.id, &source, &state, None, &mut stops, console).await;
            let Err(error) = stopped else {
                return Ok(TransferStatus::SourceRetired.into());
            };
            // No Clonar a origem ainda atendia: metade dela parada, sem
            // reiniciar sozinha, não pode ser o saldo de uma falha.
            if mode == TransferMode::Clone {
                console.line("Devolvendo a origem ao que era…").await;
                let returned = async {
                    let state = survey(&source, &spec).await?;
                    restore_source(&source, &state, &stops, console).await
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
                restore_source(&source, &state, &spec.stops, console).await?;
            }
            Ok(TransferStatus::Completed.into())
        }
        Decision::Undo => {
            let (source, target) = (source_of(ctx, transfer)?, target_of(ctx, transfer)?);
            let state = whole_source(&source, &spec).await?;
            let volumes: Vec<String> = spec
                .volumes
                .iter()
                .map(|copy| copy.target.clone())
                .collect();
            let up_at = spec.up_at.as_deref().and_then(|raw| raw.parse().ok());
            if spec.up_at.is_some() && just_reconnected(ctx, target.key, up_at, now) {
                return Err(AppError::conflict(format!(
                    "O agente de {} reconectou há pouco: espere {} min e desfaça de novo",
                    transfer.target_host_name,
                    RECONNECT_DOUBT.num_minutes()
                )));
            }
            // Com um container do destino ainda de pé, a origem não volta: as
            // duas cópias gravariam ao mesmo tempo.
            let project = &transfer.target_project;
            clear_containers(
                ctx,
                &target,
                project,
                None,
                &mut Leftovers::default(),
                console,
            )
            .await
            .map_err(AppError::conflict)?;
            // Daqui em diante a origem é a única cópia que pode atender.
            repository::edit_spec(&ctx.db, transfer.id, |spec| spec.target_gone = true).await?;
            // Os volumes copiados só saem com a origem conferida no ar: até lá
            // eles são a cópia mais nova dos dados.
            let back = async {
                restore_source(&source, &state, &spec.stops, console).await?;
                confirm_source(&source, &state).await
            }
            .await;
            if let Err(error) = back {
                still_deciding(ctx, transfer, decision).await?;
                return Err(AppError::service_unavailable(format!(
                    "o destino saiu do ar, mas a origem não voltou: {error}. Os volumes copiados \
                     ficaram. Tente de novo"
                )));
            }
            let sweep = remove_target_volumes(ctx, transfer, &target, &volumes, console).await;
            point_back(ctx, transfer, console).await;
            if let Some(issue) = sweep.withheld {
                still_deciding(ctx, transfer, decision).await?;
                return Err(AppError::service_unavailable(format!(
                    "o destino saiu do ar e os volumes copiados ficaram, porque a origem não está \
                     inteira no ar: {issue}. Tente de novo"
                )));
            }
            if let Err(error) = leftovers(sweep.failures) {
                still_deciding(ctx, transfer, decision).await?;
                return Err(AppError::service_unavailable(format!(
                    "a origem voltou, mas no destino ficou {error}. Tente de novo"
                )));
            }
            let mut idle = vec![PROJECT_NETWORKS.to_string()];
            idle.extend(discard_dir(transfer, &target, console).await);
            let left = Leftovers {
                unsure: sweep.unmarked,
                idle,
                ..Leftovers::default()
            }
            .text();
            console.line(left.trim().to_string()).await;
            Ok(Settled {
                to: TransferStatus::Undone,
                note: Some(left.trim().to_string()),
            })
        }
        Decision::RemoveSource { remove_volumes } => {
            let source = source_of(ctx, transfer)?;
            remove_source(ctx, &source, transfer, &spec, remove_volumes, console).await?;
            Ok(TransferStatus::Completed.into())
        }
    }
}

/// Um "Desfazer" pela metade não pode continuar como "origem guardada", de onde
/// ela seria removida de vez.
async fn still_deciding(
    ctx: &AppContext,
    transfer: &docker_transfers::Model,
    decision: Decision,
) -> AppResult<()> {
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
    .await
    .map(|_| ())
}

/// Os containers da origem que deviam rodar estão rodando, um instante depois de
/// religados?
async fn confirm_source(source: &DockerHost, state: &SourceState<'_>) -> AppResult<()> {
    tokio::time::sleep(LOOK_GAP).await;
    for located in state.found.iter().filter(|found| found.container.running) {
        let current = source.engine.inspect_container_raw(&located.id).await?;
        if !is_running(&current)? {
            return Err(AppError::service_unavailable(format!(
                "{} foi religado e parou em seguida: veja o log dele",
                located.container.name
            )));
        }
    }
    Ok(())
}

/// Traz de volta os monitores e os alvos de deploy que a migração levou.
async fn point_back(
    ctx: &AppContext,
    transfer: &docker_transfers::Model,
    console: &mut TransferConsole,
) {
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
                        "⚠ O alvo de deploy {} ({}) segue apontando para {} em {}, que saiu do ar: \
                         o próximo deploy o recria. Mude-o ou remova-o em Deploys",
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
                    "✖ Os monitores e o deploy não voltaram à origem ({error}): aponte-os à mão"
                ))
                .await;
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

/// O destino ainda tem a cópia que esta migração levou? Sem essa prova o volume
/// da origem pode ser o único, e fica.
async fn target_copy(
    target: Result<&DockerHost, &AppError>,
    transfer: &docker_transfers::Model,
    volume: &str,
) -> Result<(), String> {
    let target = target.map_err(|error| format!("não deu para conferir o destino ({error})"))?;
    match target.engine.inspect_volume_raw(volume).await {
        Ok(raw) if carries_mark(&raw, transfer.id) => Ok(()),
        Ok(_) => Err(format!(
            "o volume {volume} do destino não é o que esta migração copiou"
        )),
        Err(DockerError::NotFound) => Err(format!("o destino não tem mais o volume {volume}")),
        Err(error) => Err(format!("não deu para conferir o destino ({error})")),
    }
}

async fn remove_source(
    ctx: &AppContext,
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
        let target = target_of(ctx, transfer);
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
            if let Err(why) = target_copy(target.as_ref(), transfer, &copy.target).await {
                console
                    .line(format!(
                        "Origem: volume {} ficou — {why}, e ele pode ser a única cópia. Confira \
                         antes de removê-lo em Volumes",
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
        .contains_key(&id)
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
        let Ok(turn) = Turn::acquire(ctx, transfer.id).await else {
            continue;
        };
        // Relida com a vez na mão: quem a tinha pode ter acabado de encerrá-la.
        match repository::find(&ctx.db, transfer.id).await {
            Ok(current)
                if repository::status_of(&current)? == TransferStatus::Running
                    && current.updated_at.with_timezone(&Utc) < before =>
            {
                resume(ctx, &current, turn, false, now).await;
            }
            Ok(_) | Err(AppError::NotFound(_)) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// "Desfazer" que ninguém mais executa: a central caiu no meio, com o destino
/// talvez já fora do ar. Com os dois agentes de volta, termina; sem eles, avisa
/// como crítico, uma vez por dia.
///
/// # Errors
///
/// Banco.
pub async fn resume_undoing(ctx: &AppContext, now: chrono::DateTime<Utc>) -> AppResult<()> {
    let statuses = Decision::Undo.allowed_from();
    for transfer in repository::with_status(&ctx.db, statuses).await? {
        if running_here(transfer.id) || !repository::spec_of(&transfer)?.undoing {
            continue;
        }
        // Com a vez de outro processo, há quem o execute.
        let Ok(turn) = Turn::acquire(ctx, transfer.id).await else {
            continue;
        };
        let current = repository::find(&ctx.db, transfer.id).await?;
        let stuck = statuses.contains(&repository::status_of(&current)?)
            && repository::spec_of(&current)?.undoing;
        if !stuck {
            continue;
        }
        let up_at = repository::spec_of(&current)?
            .up_at
            .and_then(|raw| raw.parse().ok());
        // O agente que acabou de voltar ganha o mesmo prazo de sempre.
        if target_of(ctx, &current)
            .is_ok_and(|target| just_reconnected(ctx, target.key, up_at, now))
        {
            continue;
        }
        let reason = if source_of(ctx, &current).is_ok() && target_answers(ctx, &current).await {
            apply(ctx, current.id, Decision::Undo, None, None, now).await;
            let after = repository::find(&ctx.db, current.id).await?;
            if repository::status_of(&after)? == TransferStatus::Undone {
                continue;
            }
            after.error.unwrap_or_default()
        } else {
            "a central caiu no meio do desfazer, e um dos servidores está fora do ar. Ele termina \
             sozinho quando os dois voltarem"
                .to_string()
        };
        drop(turn);
        let overdue = current
            .reminded_at
            .is_none_or(|at| now - at.with_timezone(&Utc) >= REMIND_EVERY);
        if overdue {
            let shown = docker_transfers::Model {
                error: Some(reason),
                ..current
            };
            events::notify(ctx, events::Moment::UndoStuck, &shown).await;
            repository::mark_reminded(&ctx.db, shown.id, now).await?;
        }
    }
    Ok(())
}

/// Continua a devolução de uma migração em andamento que ninguém executa.
async fn resume(
    ctx: &AppContext,
    transfer: &docker_transfers::Model,
    turn: Turn,
    force: bool,
    now: chrono::DateTime<Utc>,
) {
    let gate = Gate::new(ctx, transfer.id, turn.token.clone());
    let heartbeat = keep_alive(ctx, transfer.id, &gate);
    let mut console = console(ctx, transfer);
    // `finished_at` numa em andamento: já falhou, só falta a origem.
    let failure = if transfer.finished_at.is_some() {
        Some(cause_of(transfer.error.as_deref().unwrap_or_default()).to_string())
    } else if repository::cancel_requested(transfer) {
        console
            .line("A central reiniciou durante o cancelamento: terminando de devolver a origem…")
            .await;
        None
    } else {
        console
            .line("A migração parou sem sinal de vida: devolvendo a origem…")
            .await;
        Some(
            "A migração parou sem sinal de vida (a central reiniciou ou o processo caiu)"
                .to_string(),
        )
    };
    if force {
        console
            .line("── Religar a origem assim mesmo: as duas cópias podem rodar juntas ──")
            .await;
    }
    let progress = Progress {
        force,
        ..Progress::recorded(transfer)
    };
    let returned = roll_back(ctx, transfer, &progress, &mut console, now).await;
    console.flush().await;
    drop(heartbeat);
    close_failed(ctx, transfer, failure.as_deref(), &returned, now).await;
}

/// Avisa, uma vez, cada origem guardada cujo prazo venceu. Nunca remove
/// nada sozinha.
async fn remind_expired(ctx: &AppContext) -> AppResult<()> {
    for transfer in repository::expired_unreminded(&ctx.db, Utc::now()).await? {
        events::notify(ctx, events::Moment::RetentionExpired, &transfer).await;
        repository::mark_reminded(&ctx.db, transfer.id, Utc::now()).await?;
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
        if let Err(error) = resume_undoing(&ctx, Utc::now()).await {
            tracing::warn!(%error, "não foi possível retomar os desfazeres interrompidos");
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
        let (status, error) = closing(cause, "vps", &pending, TransferStatus::Failed);
        assert_eq!(status, TransferStatus::Running);
        assert!(error.contains("ainda não voltou"), "{error}");
        assert_eq!(cause_of(&error), cause, "a próxima tentativa acha o motivo");

        let back = Returned::Back {
            leftovers: Leftovers {
                ours: vec!["volume x".into()],
                ..Leftovers::default()
            },
            issue: None,
        };
        let (status, error) = closing(cause, "vps", &back, TransferStatus::Failed);
        assert_eq!(status, TransferStatus::Failed);
        assert!(error.contains("foi devolvida"), "{error}");
        assert!(error.contains("volume x"), "{error}");

        let (status, error) = closing(
            cause,
            "vps",
            &Returned::Lost("sumiu".into()),
            TransferStatus::Failed,
        );
        assert_eq!(status, TransferStatus::Failed);
        assert!(error.contains("NÃO voltou"), "{error}");
    }

    #[test]
    fn volume_guardado_nao_manda_remover_e_a_origem_incompleta_e_dita() {
        let progress = Progress {
            created_volumes: vec!["dados".into()],
            ..Progress::default()
        };
        let mut leftovers = Leftovers::default();
        untouched(&progress, &mut leftovers);
        let back = Returned::Back {
            leftovers,
            issue: Some("nela não existe mais o volume sgc_pgdata".into()),
        };
        let (_, text) = closing("Falhou", "vps", &back, TransferStatus::Failed);
        assert!(text.contains("volume dados"), "{text}");
        assert!(text.contains("única cópia"), "{text}");
        assert!(!text.contains("remova à mão"), "{text}");
        assert!(
            text.contains("não existe mais o volume sgc_pgdata"),
            "{text}"
        );
    }

    #[test]
    fn cancelada_so_com_a_origem_de_volta() {
        let cause = "Cancelada por Ana";
        let back = Returned::Back {
            leftovers: Leftovers {
                unsure: vec!["volume dados".into()],
                idle: vec!["as imagens levadas da origem".into()],
                ..Leftovers::default()
            },
            issue: None,
        };
        let (status, text) = closing(cause, "vps", &back, TransferStatus::Cancelled);
        assert_eq!(status, TransferStatus::Cancelled);
        assert!(text.contains("foi devolvida"), "{text}");
        assert!(text.contains("não há prova"), "{text}");
        assert!(text.contains("imagens levadas"), "{text}");
        let (_, failed) = closing(cause, "vps", &back, TransferStatus::Failed);
        assert!(failed.contains("imagens levadas"), "{failed}");

        let pending = Returned::Pending("sem conexão".into());
        let (status, text) = closing(cause, "vps", &pending, TransferStatus::Cancelled);
        assert_eq!(status, TransferStatus::Running, "segue tentando");
        assert_eq!(cause_of(&text), cause);
        let choice = Returned::NeedsChoice("sumiu".into());
        let (status, text) = closing(cause, "vps", &choice, TransferStatus::Cancelled);
        assert_eq!(status, TransferStatus::Running, "quem decide é o operador");
        assert_eq!(cause_of(&text), cause);
    }

    #[test]
    fn so_sai_o_container_com_prova() {
        let in_dir = |dir: &str| HashMap::from([(WORKING_DIR_LABEL.to_string(), dir.to_string())]);
        let marked = |id: &str| {
            let mut labels = in_dir("/stacks/sgc");
            labels.insert(TRANSFER_LABEL.to_string(), id.to_string());
            labels
        };
        let recorded = ["/var/lib/docker/volumes/x/_data/sgc".to_string()];
        let told = ["/stacks/sgc".to_string()];
        let new = Proof {
            transfer: 7,
            labelled: true,
            dirs: &recorded,
        };
        assert!(new.covers(&marked("7"), &[], true), "a marca basta");
        assert!(!new.covers(&marked("8"), &told, false), "de outra migração");
        assert!(
            !new.covers(&in_dir("/stacks/sgc"), &told, false),
            "sem a marca, na mesma pasta: um deploy tomou o lugar"
        );
        // A de antes da marca prova-se pela pasta.
        let old = Proof {
            labelled: false,
            ..new
        };
        assert!(old.covers(&in_dir("/stacks/sgc/"), &told, false));
        assert!(old.covers(&in_dir("/var/lib/docker/volumes/x/_data/sgc"), &[], false));
        assert!(
            !old.covers(&in_dir("/stacks/sgc"), &told, true),
            "repositório"
        );
        assert!(!old.covers(&in_dir("/srv/sgc"), &told, false));
        assert!(!old.covers(&HashMap::new(), &told, false));
    }

    #[test]
    fn agente_que_acabou_de_voltar_fica_sob_suspeita() {
        let now = Utc::now();
        let ago = |seconds: i64| now - chrono::Duration::seconds(seconds);
        assert!(
            !doubtful(ago(30), Some(ago(10)), now),
            "a mesma conexão do up"
        );
        assert!(doubtful(ago(10), Some(ago(60)), now));
        assert!(!doubtful(ago(300), Some(ago(600)), now), "já deu tempo");
        assert!(doubtful(ago(10), None, now), "sem registro do up");
    }

    #[test]
    fn etapa_gravada_serve_de_prova_na_migracao_antiga() {
        for before in ["prepare", "stop_source", "copy_volumes", "final_sync"] {
            assert!(!may_have_started(Some(before)), "{before}");
        }
        for after in [
            Some("start_target"),
            Some("verify"),
            Some("cancelling"),
            None,
        ] {
            assert!(may_have_started(after), "{after:?}");
        }
    }

    #[test]
    fn com_o_destino_talvez_no_ar_nunca_encerra() {
        let pending = Returned::CleanupPending {
            reason: "O agente caiu".into(),
            leftovers: Leftovers {
                ours: vec!["volume dados".into()],
                ..Leftovers::default()
            },
        };
        for settled in [
            TransferStatus::Failed,
            TransferStatus::Cancelled,
            TransferStatus::Undone,
        ] {
            let (status, text) = closing("Falhou", "vps", &pending, settled);
            assert_eq!(status, TransferStatus::Running);
            assert!(text.contains("podem estar rodando"), "{text}");
            assert!(text.contains("volume dados"), "{text}");
            assert_eq!(cause_of(&text), "Falhou");
        }
    }

    #[test]
    fn stop_sem_resposta_segura_a_devolucao_ate_o_prazo_do_container() {
        let now = Utc::now();
        let sent = |seconds: i64| (now - chrono::Duration::seconds(seconds)).to_rfc3339();
        assert!(!may_still_stop(None, Some(600), now), "nada pendente");
        assert!(may_still_stop(Some(&sent(300)), Some(600), now));
        assert!(!may_still_stop(Some(&sent(900)), Some(600), now));
        assert!(may_still_stop(Some(&sent(30)), None, now));
        assert!(!may_still_stop(Some(&sent(300)), None, now));
        assert!(
            may_still_stop(Some(&sent(3600)), Some(-1), now),
            "sem prazo"
        );
    }

    #[test]
    fn interromper_chega_a_quem_executa() {
        let turn = Turn::local(999_002).expect("vez");
        interrupt_here(999_003);
        assert!(!turn.token.is_cancelled(), "outra migração");
        interrupt_here(999_002);
        assert!(turn.token.is_cancelled());
    }

    #[test]
    fn sem_saber_se_roda_e_erro() {
        assert!(is_running(&serde_json::json!({ "State": {} })).is_err());
        assert!(!is_running(&serde_json::json!({ "State": { "Running": false } })).unwrap());
    }

    #[test]
    fn uma_acao_por_migracao() {
        let first = Turn::local(999_001).expect("primeira");
        assert!(Turn::local(999_001).is_err());
        drop(first);
        assert!(Turn::local(999_001).is_ok());
    }
}
