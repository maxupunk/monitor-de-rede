//! Despachante de atualizações de imagens (ADR 030 §2.6 / ADR 028).
//!
//! * Estado do processo em [`ImageUpdateDispatcher`] (`Clone` + `Arc` no
//!   `shared_store`, sem `static` de domínio).
//! * Roda no líder da função `Background` (`despachante_de_imagens`), acordando
//!   por `nudge(ctx)`, `probe:status` (agente conectou) ou relógio de controle
//!   de 30 s no backend.
//! * Reivindicação atômica via [`runs::claim`]: funciona mesmo com runs manuais
//!   executados no processo da requisição e com múltiplas réplicas (ADR 025).
//! * Quem executa grava um sinal de vida; a cada ciclo, as execuções sem sinal
//!   viram falha — e só elas: a que outro processo ainda executa fica.
//! * Em runs do CI com `expected_digest`, refaz `HEAD` sem cache (até 3
//!   tentativas em 30 s) antes de puxar a imagem no agente.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};

use chrono::{DateTime, Local, Utc};
use loco_rs::app::AppContext;
use serde_json::Value;
use tokio::sync::{broadcast, mpsc, Notify};
use uuid::Uuid;

use agent_protocol::docker::updates::{registry_matches, ContainerUpdateRequest, UPDATE_LABEL};
use netmonitor_core::{
    agents::{hub::AgentHub, HostKey},
    audit::{AuditAction, AuditActor, AuditEntryInput, AuditService, ResourceType},
    events::{DomainEvent, EventBus},
    models::image_update_runs,
    shared::errors::AppResult,
};

use crate::{
    backoff::{retry, PERSISTENT},
    deploys::access,
    docker::{
        hosts::{self, DockerHost},
        operations,
        transfers::repository::HeldContainers,
        update::RollbackState,
        DockerError,
    },
    heartbeat::Heartbeat,
    views::docker::DockerOperationEvent,
};

use super::{
    checker, events,
    governor::{self, RegistryGovernor},
    notify::{self, RunMoment},
    plan::{self, NextAction},
    policies,
    reference::ImageRef,
    runs::{self, RunOutcome, StatusChange},
    settings, ModeSource, RunStatus, RunTrigger, UpdateMode,
};

/// Relógio de controle interno do despachante (30 s, não alimenta a tela).
pub const CONTROL_TICK: Duration = Duration::from_secs(30);
/// Intervalo mínimo entre eventos `docker:operation` de progresso.
const PROGRESS_THROTTLE: Duration = Duration::from_millis(300);
/// Tentativas de verificação de digest do CI (propagação de CDN: 3 × 10 s).
const CI_DIGEST_ATTEMPTS: usize = 3;
const CI_DIGEST_RETRY_WAIT: Duration = Duration::from_secs(10);
const PROBE_STATUS_EVENT: &str = "probe:status";
/// De quanto em quanto tempo uma execução grava o sinal de vida.
const HEARTBEAT_EVERY: Duration = Duration::from_secs(30);
/// Sem sinal de vida por este tempo, a execução é dada como interrompida.
const STALE_AFTER: chrono::Duration = chrono::Duration::minutes(3);

#[derive(Default)]
struct Inner {
    wake: Notify,
}

/// Estado compartilhado do despachante neste processo (ADR 028).
#[derive(Clone, Default)]
pub struct ImageUpdateDispatcher {
    inner: Arc<Inner>,
}

impl ImageUpdateDispatcher {
    /// Instala o despachante no `shared_store` (idempotente).
    pub fn install(ctx: &AppContext) -> Self {
        if let Some(existing) = ctx.shared_store.get::<Self>() {
            return existing;
        }
        let dispatcher = Self::default();
        ctx.shared_store.insert(dispatcher.clone());
        dispatcher
    }

    /// Obtém o despachante do processo (instala sob demanda em testes).
    #[must_use]
    pub fn from_context(ctx: &AppContext) -> Self {
        ctx.shared_store
            .get::<Self>()
            .unwrap_or_else(|| Self::install(ctx))
    }

    /// Acorda o despachante agora.
    pub fn nudge(&self) {
        self.inner.wake.notify_one();
    }
}

/// Atalho do contrato §9 (`dispatcher::nudge(ctx)`).
pub fn nudge(ctx: &AppContext) {
    ImageUpdateDispatcher::from_context(ctx).nudge();
}

/// Dispara a execução imediata de runs manuais/reversão no próprio processo
/// (usando `runs::claim` atômico e respeitando ordem do lote).
pub fn spawn_runs(ctx: &AppContext, run_ids: Vec<i64>) {
    if run_ids.is_empty() {
        return;
    }
    let ctx = ctx.clone();
    tokio::spawn(async move {
        for run_id in run_ids {
            let Ok(row) = runs::find(&ctx.db, run_id).await else {
                continue;
            };
            // Quem está numa migração fica para o ciclo, que decide.
            if !matches!(held_by(&ctx, &row).await, Ok(None)) {
                continue;
            }
            let batch = match row.batch_id.as_deref() {
                Some(batch_id) => runs::batch_runs(&ctx.db, batch_id)
                    .await
                    .unwrap_or_default(),
                None => Vec::new(),
            };
            match plan::next_action(&row, Utc::now(), Local::now(), None, &batch) {
                NextAction::Claim => {
                    if let Ok(Some(claimed)) = runs::claim(&ctx.db, row.id, Utc::now()).await {
                        execute_claimed(&ctx, claimed).await;
                    }
                }
                NextAction::Cancel { reason } => {
                    if let Err(error) = cancel_pending(&ctx, &row, reason, Utc::now()).await {
                        tracing::warn!(run_id = row.id, %error, "cancelamento não foi gravado");
                    }
                }
                NextAction::Wait { .. } => {}
            }
        }
        nudge(&ctx);
    });
}

async fn held_by(ctx: &AppContext, run: &image_update_runs::Model) -> AppResult<Option<i64>> {
    Ok(HeldContainers::load(&ctx.db).await?.transfer_of(
        run.probe_id,
        &run.container_name,
        run.project.as_deref(),
    ))
}

async fn cancel_pending(
    ctx: &AppContext,
    run: &image_update_runs::Model,
    reason: String,
    now: DateTime<Utc>,
) -> AppResult<()> {
    let change = StatusChange {
        error: Some(reason),
        finished_at: Some(now),
        ..StatusChange::default()
    };
    if runs::transition(
        &ctx.db,
        run.id,
        &runs::PENDING,
        RunStatus::Cancelled,
        change,
    )
    .await?
    {
        events::publish_host(ctx, &HostKey::agent(run.probe_id)).await;
    }
    Ok(())
}

fn is_operator_request(run: &image_update_runs::Model) -> bool {
    matches!(
        RunTrigger::parse(&run.trigger),
        Ok(RunTrigger::Manual | RunTrigger::Revert)
    )
}

/// Rotina de fundo no líder da função `Background` (`despachante_de_imagens`).
pub async fn run(ctx: AppContext) {
    let dispatcher = ImageUpdateDispatcher::from_context(&ctx);
    let mut bus_rx = EventBus::from_context(&ctx).ok().map(|bus| bus.subscribe());

    loop {
        if let Err(error) = recover_interrupted(&ctx, Utc::now()).await {
            tracing::warn!(%error, "falha ao encerrar atualizações de imagem interrompidas");
        }
        if let Err(error) = dispatch_once(&ctx, Utc::now()).await {
            tracing::warn!(%error, "ciclo do despachante de imagens falhou");
        }
        if let Some(change) = wait_for_trigger(&dispatcher, &mut bus_rx).await {
            refresh_hosts(&ctx, change).await;
        }
    }
}

/// Um agente conectou ou caiu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HostChange {
    One(i64),
    /// Eventos perdidos: qualquer um pode ter mudado.
    Unknown,
}

/// Publica de novo o estado dos servidores: "online" e a permissão vão no
/// snapshot, e um velho deixaria a tela com "Servidor offline" e o botão
/// travado depois de o agente voltar.
async fn refresh_hosts(ctx: &AppContext, change: HostChange) {
    let hosts = match hosts::list(ctx).await {
        Ok(hosts) => hosts,
        Err(error) => {
            tracing::warn!(%error, "estado dos servidores não foi republicado");
            return;
        }
    };
    for host in hosts {
        if matches!(change, HostChange::One(id) if id != host.agent_id) {
            continue;
        }
        events::publish_host(ctx, &HostKey::agent(host.agent_id)).await;
    }
}

async fn wait_for_trigger(
    dispatcher: &ImageUpdateDispatcher,
    bus_rx: &mut Option<broadcast::Receiver<DomainEvent>>,
) -> Option<HostChange> {
    let sleep = tokio::time::sleep(CONTROL_TICK);
    tokio::pin!(sleep);
    loop {
        tokio::select! {
            () = dispatcher.inner.wake.notified() => return None,
            () = &mut sleep => return None,
            change = wait_probe_status(bus_rx) => {
                if change.is_some() {
                    return change;
                }
            }
        }
    }
}

async fn wait_probe_status(
    bus_rx: &mut Option<broadcast::Receiver<DomainEvent>>,
) -> Option<HostChange> {
    let Some(rx) = bus_rx.as_mut() else {
        return std::future::pending().await;
    };
    match rx.recv().await {
        Ok(event) if event.event_type == PROBE_STATUS_EVENT => Some(
            event
                .payload
                .get("probeId")
                .and_then(Value::as_i64)
                .map_or(HostChange::Unknown, HostChange::One),
        ),
        Ok(_) => None,
        Err(broadcast::error::RecvError::Lagged(_)) => Some(HostChange::Unknown),
        Err(broadcast::error::RecvError::Closed) => {
            *bus_rx = None;
            None
        }
    }
}

/// Encerra as execuções cujo processo caiu. A que outro processo ainda
/// executa grava o sinal de vida e fica. Falha de execução automática é
/// avisada também aqui (ADR 030 §6): ninguém estava olhando para ela.
///
/// # Errors
///
/// Banco.
pub async fn recover_interrupted(ctx: &AppContext, now: DateTime<Utc>) -> AppResult<()> {
    let ended = runs::fail_stale(
        &ctx.db,
        now - STALE_AFTER,
        "A central parou de acompanhar a atualização (reiniciou ou o processo caiu): confira o \
         container e tente de novo",
        now,
    )
    .await?;
    if ended.is_empty() {
        return Ok(());
    }
    let cfg = settings::load(&ctx.db).await.unwrap_or_default();
    for run in &ended {
        let name = host_label(ctx, run.probe_id).await;
        notify::run_event(ctx, &name, RunMoment::Failed, run, &cfg).await;
    }
    let touched: HashSet<i64> = ended.iter().map(|run| run.probe_id).collect();
    for probe_id in touched {
        events::publish_host(ctx, &HostKey::agent(probe_id)).await;
    }
    Ok(())
}

/// Uma passada do despachante: promove agendados vencidos, cancela lotes
/// quebrados e reivindica os runs prontos cujos agentes estão online.
///
/// # Errors
///
/// Banco.
pub async fn dispatch_once(ctx: &AppContext, now: DateTime<Utc>) -> AppResult<usize> {
    let live = runs::live_all(&ctx.db).await?;
    if live.is_empty() {
        return Ok(0);
    }

    let cfg = settings::load(&ctx.db).await?;
    let all_policies = policies::list(&ctx.db).await?;
    let mut policies_by_probe: HashMap<i64, Vec<_>> = HashMap::new();
    for policy in all_policies {
        policies_by_probe
            .entry(policy.probe_id)
            .or_default()
            .push(policy);
    }

    let hub = AgentHub::from_context(ctx).ok();
    let local_now = now.with_timezone(&Local);
    let empty_labels = HashMap::new();
    let held = HeldContainers::load(&ctx.db).await?;

    // Evita rodar dois updates simultâneos no mesmo servidor (segurança em lotes).
    let mut busy_probes: HashSet<i64> = live
        .iter()
        .filter(|row| row.status == RunStatus::Running.as_str())
        .map(|row| row.probe_id)
        .collect();
    let mut batches: HashMap<String, Vec<image_update_runs::Model>> = HashMap::new();
    let mut started = 0usize;

    for row in live {
        if matches!(
            RunStatus::parse(&row.status).ok(),
            Some(RunStatus::Running | RunStatus::AwaitingApproval)
        ) {
            continue;
        }
        if let Some(transfer) =
            held.transfer_of(row.probe_id, &row.container_name, row.project.as_deref())
        {
            // A automática espera a migração acabar; quem pediu à mão precisa
            // saber já.
            if is_operator_request(&row) {
                let reason = format!("A migração #{transfer} usa este container");
                cancel_pending(ctx, &row, reason, now).await?;
            }
            continue;
        }
        let batch = if let Some(batch_id) = row.batch_id.as_deref() {
            if let std::collections::hash_map::Entry::Vacant(entry) =
                batches.entry(batch_id.to_string())
            {
                let items = runs::batch_runs(&ctx.db, batch_id).await?;
                entry.insert(items);
            }
            batches.get(batch_id).map(Vec::as_slice).unwrap_or(&[])
        } else {
            &[]
        };

        let host_policies = policies_by_probe
            .get(&row.probe_id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let effective = plan::effective_policy(
            host_policies,
            &row.container_name,
            row.project.as_deref(),
            &empty_labels,
            cfg.default_mode,
        );

        match plan::next_action(&row, now, local_now, effective.window(), batch) {
            NextAction::Cancel { reason } => {
                cancel_pending(ctx, &row, reason, now).await?;
            }
            NextAction::Wait { until } => {
                if let Some(next_open) = until {
                    let needs_update = row.status != RunStatus::Scheduled.as_str()
                        || row
                            .not_before
                            .is_none_or(|dt| dt.with_timezone(&Utc) != next_open);
                    if needs_update
                        && runs::transition(
                            &ctx.db,
                            row.id,
                            &[RunStatus::Queued, RunStatus::Scheduled],
                            RunStatus::Scheduled,
                            StatusChange {
                                not_before: Some(next_open),
                                ..StatusChange::default()
                            },
                        )
                        .await?
                    {
                        events::publish_host(ctx, &HostKey::agent(row.probe_id)).await;
                    }
                }
            }
            NextAction::Claim => {
                if busy_probes.contains(&row.probe_id) {
                    continue;
                }
                let online = hub
                    .as_ref()
                    .is_some_and(|hub| hub.get(row.probe_id).is_some());
                if !online {
                    continue;
                }
                if row.status == RunStatus::Scheduled.as_str() {
                    runs::transition(
                        &ctx.db,
                        row.id,
                        &[RunStatus::Scheduled],
                        RunStatus::Queued,
                        StatusChange::default(),
                    )
                    .await?;
                }
                if let Some(claimed) = runs::claim(&ctx.db, row.id, now).await? {
                    busy_probes.insert(row.probe_id);
                    started += 1;
                    let ctx = ctx.clone();
                    tokio::spawn(async move {
                        execute_claimed(&ctx, claimed).await;
                        nudge(&ctx);
                    });
                }
            }
        }
    }

    Ok(started)
}

fn keep_alive(ctx: &AppContext, id: i64) -> Heartbeat {
    let ctx = ctx.clone();
    Heartbeat::start(HEARTBEAT_EVERY, move || {
        let ctx = ctx.clone();
        async move {
            if let Err(error) = runs::touch(&ctx.db, id).await {
                tracing::debug!(id, %error, "sinal de vida da atualização não foi gravado");
            }
        }
    })
}

/// Grava o resultado, insistindo numa falha passageira do banco. Se nenhuma
/// tentativa der certo, a recuperação encerra a execução.
async fn conclude(
    ctx: &AppContext,
    run_id: i64,
    outcome: &RunOutcome,
) -> Option<image_update_runs::Model> {
    retry(
        "gravar o resultado da atualização",
        run_id,
        PERSISTENT,
        || runs::finish(&ctx.db, run_id, outcome),
    )
    .await
    .map_err(|error| {
        tracing::warn!(run_id, %error, "o resultado da atualização não foi gravado");
    })
    .ok()
}

async fn host_label(ctx: &AppContext, probe_id: i64) -> String {
    checker::host_name(ctx, probe_id)
        .await
        .unwrap_or_else(|| HostKey::agent(probe_id).to_string())
}

/// Encerra sem ter mexido no container.
async fn conclude_untouched(
    ctx: &AppContext,
    run: &image_update_runs::Model,
    cfg: &settings::ImageUpdateSettings,
    status: RunStatus,
    reason: String,
) {
    let host_key = HostKey::agent(run.probe_id);
    let outcome = RunOutcome {
        status,
        to_image_id: None,
        to_digest: None,
        error: Some(reason),
        log: None,
        finished_at: Utc::now(),
    };
    let finished = conclude(ctx, run.id, &outcome).await;
    if let (Some(finished), RunStatus::Failed) = (finished, status) {
        let name = host_label(ctx, run.probe_id).await;
        notify::run_event(ctx, &name, RunMoment::Failed, &finished, cfg).await;
    }
    events::publish_host(ctx, &host_key).await;
}

/// A label do container **agora** proíbe a atualização automática? A gravada é
/// a da última verificação, e o container pode ter sido recriado desde então.
async fn label_veto(
    host: &DockerHost,
    run: &image_update_runs::Model,
) -> Result<Option<String>, DockerError> {
    if is_operator_request(run) {
        return Ok(None);
    }
    let inspect = host
        .engine
        .inspect_container_raw(&run.container_name)
        .await?;
    let Some(value) = inspect
        .pointer("/Config/Labels")
        .and_then(|labels| labels.get(UPDATE_LABEL))
        .and_then(Value::as_str)
    else {
        return Ok(None);
    };
    let labels = HashMap::from([(UPDATE_LABEL.to_string(), value.to_string())]);
    let effective = plan::effective_policy(
        &[],
        &run.container_name,
        run.project.as_deref(),
        &labels,
        UpdateMode::Auto,
    );
    Ok((effective.source == ModeSource::Label).then(|| {
        format!("O container tem {UPDATE_LABEL}={value}: ele não aceita atualização automática")
    }))
}

async fn execute_claimed(ctx: &AppContext, run: image_update_runs::Model) {
    let _heartbeat = keep_alive(ctx, run.id);
    let host_key = HostKey::agent(run.probe_id);
    let cfg = settings::load(&ctx.db).await.unwrap_or_default();
    let host_policies = policies::list_for_probe(&ctx.db, run.probe_id)
        .await
        .unwrap_or_default();
    let effective = plan::effective_policy(
        &host_policies,
        &run.container_name,
        run.project.as_deref(),
        &HashMap::new(),
        cfg.default_mode,
    );

    let parsed_ref = ImageRef::parse(&run.image);

    // Credencial só no pull (nunca em revert) e só se o registry casar.
    let registry_auth = if run.revert_to.is_some() {
        None
    } else if let Some(img) = parsed_ref.as_ref() {
        match access::registry_auth_for(&ctx.db, &img.registry, effective.credential_id()).await {
            Ok(Some(auth)) if registry_matches(&run.image, &auth.registry) => Some(auth),
            Ok(_) => None,
            Err(error) => {
                tracing::warn!(run_id = run.id, %error, "falha ao obter credencial de registry");
                None
            }
        }
    } else {
        None
    };

    // Em runs do CI com digest informado, confirma HEAD sem cache antes do pull.
    if run.revert_to.is_none() && run.trigger == RunTrigger::Ci.as_str() {
        if let (Some(expected), Some(img)) = (run.expected_digest.as_deref(), parsed_ref.as_ref()) {
            if let Err(reason) =
                verify_ci_digest(ctx, &cfg, img, registry_auth.as_ref(), expected).await
            {
                conclude_untouched(ctx, &run, &cfg, RunStatus::Failed, reason).await;
                return;
            }
        }
    }

    let operation_id = Uuid::new_v4().to_string();
    let _ = runs::set_operation_id(&ctx.db, run.id, &operation_id).await;
    events::publish_host(ctx, &host_key).await;

    let kind = if run.revert_to.is_some() {
        "revert"
    } else {
        "update"
    };
    publish_operation(
        ctx,
        &operation_id,
        &host_key,
        kind,
        &run.container_name,
        "running",
        None,
        None,
    );

    let host = match hosts::resolve(ctx, host_key) {
        Ok(host) => host,
        Err(error) => {
            let msg = error.to_string();
            publish_operation(
                ctx,
                &operation_id,
                &host_key,
                kind,
                &run.container_name,
                "failed",
                None,
                Some(msg.clone()),
            );
            conclude_untouched(ctx, &run, &cfg, RunStatus::Failed, msg).await;
            return;
        }
    };

    let veto = match label_veto(&host, &run).await {
        Ok(None) => None,
        Ok(Some(reason)) => Some((RunStatus::Cancelled, reason)),
        Err(error) => Some((
            RunStatus::Failed,
            format!("Não deu para conferir o container antes de atualizar: {error}"),
        )),
    };
    if let Some((status, reason)) = veto {
        publish_operation(
            ctx,
            &operation_id,
            &host_key,
            kind,
            &run.container_name,
            "failed",
            None,
            Some(reason.clone()),
        );
        conclude_untouched(ctx, &run, &cfg, status, reason).await;
        return;
    }

    let request = ContainerUpdateRequest {
        id: run.container_name.clone(),
        registry: registry_auth,
        revert_to: run.revert_to.clone(),
    };

    let (progress_tx, mut progress_rx) = mpsc::unbounded_channel::<String>();
    let op_ctx = ctx.clone();
    let op_id = operation_id.clone();
    let op_target = run.container_name.clone();
    let collector = tokio::spawn(async move {
        let mut collected = Vec::new();
        let mut last_sent: Option<tokio::time::Instant> = None;
        let mut pending: Option<String> = None;
        while let Some(line) = progress_rx.recv().await {
            collected.push(line.clone());
            pending = Some(line);
            if last_sent.is_none_or(|at| at.elapsed() >= PROGRESS_THROTTLE) {
                if let Some(latest) = pending.take() {
                    publish_operation(
                        &op_ctx,
                        &op_id,
                        &host_key,
                        kind,
                        &op_target,
                        "running",
                        Some(latest),
                        None,
                    );
                    last_sent = Some(tokio::time::Instant::now());
                }
            }
        }
        if let Some(latest) = pending {
            publish_operation(
                &op_ctx,
                &op_id,
                &host_key,
                kind,
                &op_target,
                "running",
                Some(latest),
                None,
            );
        }
        collected
    });

    let update_result = host
        .maintenance
        .update_container(&request, progress_tx)
        .await;
    let lines = collector.await.unwrap_or_default();
    let log_text = (!lines.is_empty()).then(|| runs::tail_log(&lines.join("\n")));

    let host_label = host_label(ctx, run.probe_id).await;

    match update_result {
        Ok(outcome_resp) => {
            let to_digest = parsed_ref.as_ref().and_then(|img| {
                outcome_resp
                    .repo_digests
                    .iter()
                    .find_map(|entry| img.matching_repo_digest(entry))
                    .map(ToString::to_string)
            });
            let status = if outcome_resp.changed {
                RunStatus::Succeeded
            } else {
                RunStatus::Unchanged
            };
            let outcome = RunOutcome {
                status,
                to_image_id: Some(outcome_resp.image_id.clone()),
                to_digest: to_digest.clone(),
                error: None,
                log: log_text,
                finished_at: Utc::now(),
            };
            let finished = conclude(ctx, run.id, &outcome).await;
            publish_operation(
                ctx,
                &operation_id,
                &host_key,
                kind,
                &run.container_name,
                "succeeded",
                None,
                Some(outcome_resp.message.clone()),
            );
            let _ = AuditService::new(&ctx.db)
                .log(
                    AuditActor::default(),
                    AuditEntryInput {
                        action: AuditAction::Update,
                        resource_type: ResourceType::DockerContainer,
                        resource_id: Some(run.id),
                        resource_label: Some(run.container_name.clone()),
                        description: Some(outcome_resp.message),
                        changes: None,
                    },
                )
                .await;
            if let Some(ref row) = finished {
                if status == RunStatus::Succeeded {
                    notify::run_event(ctx, &host_label, RunMoment::Succeeded, row, &cfg).await;
                }
            }
            // O digest em cache é o de antes do pull: com ele, a releitura
            // compararia o container novo com a versão velha e diria "há
            // atualização". Na reversão ele continua valendo.
            if let (None, Some(image)) = (&run.revert_to, &parsed_ref) {
                let gov = RegistryGovernor::from_context(ctx);
                match to_digest {
                    Some(digest) => gov.record_success(image, digest, Utc::now()),
                    None => gov.invalidate(image),
                }
            }
            let _ = checker::check_host(ctx, &host_key, Utc::now(), false).await;
        }
        Err(error) => {
            let rolled_back = RollbackState::reported(&lines) == Some(RollbackState::Restored);
            let status = if rolled_back {
                RunStatus::RolledBack
            } else {
                RunStatus::Failed
            };
            let msg = error.to_string();
            let outcome = RunOutcome {
                status,
                to_image_id: None,
                to_digest: None,
                error: Some(msg.clone()),
                log: log_text,
                finished_at: Utc::now(),
            };
            let finished = conclude(ctx, run.id, &outcome).await;
            publish_operation(
                ctx,
                &operation_id,
                &host_key,
                kind,
                &run.container_name,
                "failed",
                None,
                Some(msg),
            );
            if let Some(ref row) = finished {
                let moment = if rolled_back {
                    RunMoment::RolledBack
                } else {
                    RunMoment::Failed
                };
                notify::run_event(ctx, &host_label, moment, row, &cfg).await;
            }
            events::publish_host(ctx, &host_key).await;
        }
    }
}

async fn verify_ci_digest(
    ctx: &AppContext,
    cfg: &settings::ImageUpdateSettings,
    image: &ImageRef,
    auth: Option<&agent_protocol::docker::stacks::RegistryAuth>,
    expected_digest: &str,
) -> Result<(), String> {
    let gov = RegistryGovernor::from_context(ctx);
    let ttl = governor::cache_ttl(cfg.interval_hours);
    let insecure = cfg.is_insecure_registry(&image.registry);
    let mut reason = String::new();

    for attempt in 0..CI_DIGEST_ATTEMPTS {
        let now = Utc::now();
        let remote = if cfg.is_internal_registry(&image.registry) {
            let tag = image.tag.as_deref().unwrap_or("latest");
            checker::resolve_internal_digest(ctx, &image.repository, tag).await
        } else {
            gov.invalidate(image);
            gov.query(image, auth, insecure, true, ttl, true, now).await
        };
        reason = match remote {
            Ok(found) if found.digest == expected_digest => return Ok(()),
            Ok(_) => "O registry ainda não publica o digest informado pelo CI".to_string(),
            Err(error) => {
                format!("Não deu para conferir no registry o digest informado pelo CI: {error}")
            }
        };
        if attempt + 1 < CI_DIGEST_ATTEMPTS {
            tokio::time::sleep(CI_DIGEST_RETRY_WAIT).await;
        }
    }
    Err(reason)
}

#[allow(clippy::too_many_arguments)]
fn publish_operation(
    ctx: &AppContext,
    operation_id: &str,
    host_key: &HostKey,
    kind: &str,
    target: &str,
    state: &str,
    line: Option<String>,
    message: Option<String>,
) {
    let event = DockerOperationEvent {
        operation_id: operation_id.to_string(),
        host_key: host_key.to_string(),
        kind: kind.to_string(),
        target: target.to_string(),
        state: state.to_string(),
        line,
        message,
    };
    if let (Ok(bus), Ok(payload)) = (EventBus::from_context(ctx), serde_json::to_value(event)) {
        bus.publish_ephemeral(operations::EVENT, payload);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn nudge_acorda_o_despachante() {
        let dispatcher = ImageUpdateDispatcher::default();
        let wait = dispatcher.inner.wake.notified();
        dispatcher.nudge();
        tokio::time::timeout(Duration::from_secs(1), wait)
            .await
            .expect("nudge deve acordar imediatamente");
    }
}
