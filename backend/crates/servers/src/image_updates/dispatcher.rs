//! Despachante de atualizações de imagens (ADR 030 §2.6 / ADR 028).
//!
//! * Estado do processo em [`ImageUpdateDispatcher`] (`Clone` + `Arc` no
//!   `shared_store`, sem `static` de domínio).
//! * Roda no líder da função `Background` (`despachante_de_imagens`), acordando
//!   por `nudge(ctx)`, `probe:status` (agente conectou) ou relógio de controle
//!   de 30 s no backend.
//! * Reivindicação atômica via [`runs::claim`]: funciona mesmo com runs manuais
//!   executados no processo da requisição e com múltiplas réplicas (ADR 025).
//! * Em runs do CI com `expected_digest`, refaz `HEAD` sem cache (até 3
//!   tentativas em 30 s) antes de puxar a imagem no agente.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};

use chrono::{DateTime, Local, Utc};
use loco_rs::app::AppContext;
use tokio::sync::{broadcast, mpsc, Notify};
use uuid::Uuid;

use agent_protocol::docker::updates::{registry_matches, ContainerUpdateRequest};
use netmonitor_core::{
    agents::{hub::AgentHub, HostKey},
    audit::{AuditAction, AuditActor, AuditEntryInput, AuditService, ResourceType},
    events::{DomainEvent, EventBus},
    models::image_update_runs,
    shared::errors::AppResult,
};

use crate::{
    deploys::access,
    docker::{hosts, operations},
    views::docker::DockerOperationEvent,
};

use super::{
    checker, events,
    governor::{self, RegistryGovernor},
    notify::{self, RunMoment},
    plan::{self, NextAction},
    policies,
    reference::ImageRef,
    runs::{self, RunOutcome},
    settings, RunStatus, RunTrigger,
};

/// Relógio de controle interno do despachante (30 s, não alimenta a tela).
pub const CONTROL_TICK: Duration = Duration::from_secs(30);
/// Intervalo mínimo entre eventos `docker:operation` de progresso.
const PROGRESS_THROTTLE: Duration = Duration::from_millis(300);
/// Tentativas de verificação de digest do CI (propagação de CDN: 3 × 10 s).
const CI_DIGEST_ATTEMPTS: usize = 3;
const CI_DIGEST_RETRY_WAIT: Duration = Duration::from_secs(10);
const PROBE_STATUS_EVENT: &str = "probe:status";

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
                    let _ = runs::transition(
                        &ctx.db,
                        row.id,
                        RunStatus::Cancelled,
                        None,
                        Some(reason),
                        Some(Utc::now()),
                    )
                    .await;
                    events::publish_host(&ctx, &HostKey::agent(row.probe_id)).await;
                }
                NextAction::Wait { .. } => {}
            }
        }
        nudge(&ctx);
    });
}

/// Rotina de fundo no líder da função `Background` (`despachante_de_imagens`).
pub async fn run(ctx: AppContext) {
    if let Err(error) = recover_interrupted(&ctx, Utc::now()).await {
        tracing::warn!(%error, "falha ao encerrar atualizações de imagem interrompidas");
    }
    let dispatcher = ImageUpdateDispatcher::from_context(&ctx);
    let mut bus_rx = EventBus::from_context(&ctx).ok().map(|bus| bus.subscribe());

    loop {
        if let Err(error) = dispatch_once(&ctx, Utc::now()).await {
            tracing::warn!(%error, "ciclo do despachante de imagens falhou");
        }
        wait_for_trigger(&dispatcher, &mut bus_rx).await;
    }
}

async fn wait_for_trigger(
    dispatcher: &ImageUpdateDispatcher,
    bus_rx: &mut Option<broadcast::Receiver<DomainEvent>>,
) {
    let sleep = tokio::time::sleep(CONTROL_TICK);
    tokio::pin!(sleep);
    loop {
        tokio::select! {
            () = dispatcher.inner.wake.notified() => return,
            () = &mut sleep => return,
            wake = wait_probe_status(bus_rx) => {
                if wake {
                    return;
                }
            }
        }
    }
}

async fn wait_probe_status(bus_rx: &mut Option<broadcast::Receiver<DomainEvent>>) -> bool {
    let Some(rx) = bus_rx.as_mut() else {
        std::future::pending::<()>().await;
        return false;
    };
    match rx.recv().await {
        Ok(event) => event.event_type == PROBE_STATUS_EVENT,
        Err(broadcast::error::RecvError::Lagged(_)) => true,
        Err(broadcast::error::RecvError::Closed) => {
            *bus_rx = None;
            false
        }
    }
}

async fn recover_interrupted(ctx: &AppContext, now: DateTime<Utc>) -> AppResult<()> {
    let live = runs::live_all(&ctx.db).await?;
    let mut touched = HashSet::new();
    for row in live {
        if row.status == RunStatus::Running.as_str() {
            let outcome = RunOutcome {
                status: RunStatus::Failed,
                to_image_id: None,
                to_digest: None,
                error: Some(
                    "A central reiniciou durante a atualização: confira o container e tente de novo"
                        .into(),
                ),
                log: row.log.clone(),
                finished_at: now,
            };
            let _ = runs::finish(&ctx.db, row.id, &outcome).await;
            touched.insert(row.probe_id);
        }
    }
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
                runs::transition(
                    &ctx.db,
                    row.id,
                    RunStatus::Cancelled,
                    None,
                    Some(reason),
                    Some(now),
                )
                .await?;
                events::publish_host(ctx, &HostKey::agent(row.probe_id)).await;
            }
            NextAction::Wait { until } => {
                if let Some(next_open) = until {
                    let needs_update = row.status != RunStatus::Scheduled.as_str()
                        || row
                            .not_before
                            .is_none_or(|dt| dt.with_timezone(&Utc) != next_open);
                    if needs_update {
                        runs::transition(
                            &ctx.db,
                            row.id,
                            RunStatus::Scheduled,
                            Some(next_open),
                            None,
                            None,
                        )
                        .await?;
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
                    runs::transition(&ctx.db, row.id, RunStatus::Queued, None, None, None).await?;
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

async fn execute_claimed(ctx: &AppContext, run: image_update_runs::Model) {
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
                let outcome = RunOutcome {
                    status: RunStatus::Failed,
                    to_image_id: None,
                    to_digest: None,
                    error: Some(reason),
                    log: None,
                    finished_at: Utc::now(),
                };
                if let Ok(finished) = runs::finish(&ctx.db, run.id, &outcome).await {
                    let name = checker::host_name(ctx, run.probe_id)
                        .await
                        .unwrap_or_else(|| host_key.to_string());
                    notify::run_event(ctx, &name, RunMoment::Failed, &finished, &cfg).await;
                }
                events::publish_host(ctx, &host_key).await;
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
            let outcome = RunOutcome {
                status: RunStatus::Failed,
                to_image_id: None,
                to_digest: None,
                error: Some(msg),
                log: None,
                finished_at: Utc::now(),
            };
            if let Ok(finished) = runs::finish(&ctx.db, run.id, &outcome).await {
                let name = checker::host_name(ctx, run.probe_id)
                    .await
                    .unwrap_or_else(|| host_key.to_string());
                notify::run_event(ctx, &name, RunMoment::Failed, &finished, &cfg).await;
            }
            events::publish_host(ctx, &host_key).await;
            return;
        }
    };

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

    let host_label = checker::host_name(ctx, run.probe_id)
        .await
        .unwrap_or_else(|| host_key.to_string());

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
                to_digest,
                error: None,
                log: log_text,
                finished_at: Utc::now(),
            };
            let finished = runs::finish(&ctx.db, run.id, &outcome).await.ok();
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
            // Relê o host com cache quente para atualizar `image_update_checks` para `up_to_date`.
            let _ = checker::check_host(ctx, &host_key, Utc::now(), false).await;
        }
        Err(error) => {
            let rolled_back = lines.iter().any(|line| {
                let lower = line.to_ascii_lowercase();
                lower.contains("restaurando o container original") || lower.contains("rollback")
            });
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
            let finished = runs::finish(&ctx.db, run.id, &outcome).await.ok();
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

    for attempt in 0..CI_DIGEST_ATTEMPTS {
        let now = Utc::now();
        let remote = if cfg.is_internal_registry(&image.registry) {
            let tag = image.tag.as_deref().unwrap_or("latest");
            checker::resolve_internal_digest(ctx, &image.repository, tag).await
        } else {
            gov.invalidate(image);
            gov.query(image, auth, insecure, true, ttl, true, now).await
        };
        if let Ok(found) = remote {
            if found.digest == expected_digest {
                return Ok(());
            }
        }
        if attempt + 1 < CI_DIGEST_ATTEMPTS {
            tokio::time::sleep(CI_DIGEST_RETRY_WAIT).await;
        }
    }
    Err("O registry ainda não publica o digest informado pelo CI".to_string())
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
