//! Pedir, aprovar, agendar e despachar deploys.
//!
//! ## O caminho de um deploy
//!
//! ```text
//! webhook ─┬─(alvo pede aprovação)─▶ awaiting_approval ─(aprovar)─┐
//!          └──────────────────────────────────────────────────────┤
//! manual / rollback (já aprovado por quem pediu) ─────────────────┤
//!                                                                 ▼
//!                          fora da janela ─▶ scheduled ─(abre)─▶ queued
//!                                                                 │ agente conectado,
//!                                                                 │ alvo livre, canário ok
//!                                                                 ▼
//!                                                              running ─▶ succeeded
//!                                                                      ├▶ rolled_back
//!                                                                      └▶ failed
//! ```
//!
//! Um deploy novo de um alvo **substitui** os pendentes dele (`superseded`):
//! não faz sentido aprovar a versão de ontem quando a de hoje já chegou.
//!
//! O despachante é um laço só, no processo da API — é ele que tem os canais
//! dos agentes. Quem cria um deploy na fila o acorda na hora; o laço também
//! roda sozinho a cada [`TICK`] para as janelas que abrem e os agentes que
//! voltam.

use std::time::Duration;

use chrono::{DateTime, Local, Utc};
use loco_rs::app::AppContext;
use sea_orm::{ConnectionTrait, DatabaseTransaction};
use tokio::sync::Notify;

use agent_protocol::{docker::stacks::validate_image_tag, policy::Permission};
use netmonitor_core::{
    agents::hub::AgentHub,
    models::{deploy_applications, deploy_runs, deploy_targets},
    shared::{
        errors::{AppError, AppResult},
        transaction::begin_write,
    },
};

use super::{
    applications::{self, rollout_of},
    builds, env_versions, events, executor,
    live::LiveExecutions,
    next_revision,
    notify::{self, Moment},
    runs::{self, Change, NewRun},
    window::Window,
    Rollout, RunStatus, RunTrigger,
};
use crate::{
    docker::{
        hosts::HostKey,
        project_prune::jobs as prune_jobs,
        transfers::{self, repository::HeldContainers, TransferStatus},
    },
    dtos::deploys::{DeployInput, DeployWhen},
};

/// Intervalo do laço quando ninguém o acorda.
pub const TICK: Duration = Duration::from_secs(15);
/// Quanto um deploy espera o agente voltar antes de falhar.
pub const AGENT_PATIENCE: chrono::Duration = chrono::Duration::minutes(10);

static WAKE: Notify = Notify::const_new();

/// Acorda o despachante agora (um deploy entrou na fila).
pub fn kick() {
    WAKE.notify_one();
}

/// A versão a publicar.
#[derive(Debug, Clone)]
pub struct Revision {
    pub commit_sha: String,
    pub commit_message: Option<String>,
    pub reference: Option<String>,
    pub image_tag: String,
    /// A compilação no servidor que produziu a imagem (ADR 023).
    pub build_id: Option<i64>,
}

/// Estado inicial de um deploy — puro.
///
/// `approved` diz se quem pediu já é a aprovação (um administrador, a IA
/// confirmada); `when` é o "agora ou na janela" dele. O webhook respeita a
/// janela.
#[must_use]
pub fn initial_status(
    target: &deploy_targets::Model,
    approved: bool,
    when: DeployWhen,
    now: DateTime<Local>,
) -> (RunStatus, Option<DateTime<Utc>>) {
    if !approved && target.requires_approval {
        return (RunStatus::AwaitingApproval, None);
    }
    scheduled_status(target, when, now)
}

fn scheduled_status(
    target: &deploy_targets::Model,
    when: DeployWhen,
    now: DateTime<Local>,
) -> (RunStatus, Option<DateTime<Utc>>) {
    if when == DeployWhen::Now {
        return (RunStatus::Queued, None);
    }
    match window_of(target) {
        None => (RunStatus::Queued, None),
        Some(window) => match reopening(&window, now) {
            Some(opening) => (RunStatus::Scheduled, Some(opening)),
            // Dentro da janela o instante também fica gravado: é ele que diz ao
            // despachante que este deploy respeita a janela, se ela fechar
            // antes de chegar a vez dele.
            None => (RunStatus::Queued, Some(now.with_timezone(&Utc))),
        },
    }
}

fn window_of(target: &deploy_targets::Model) -> Option<Window> {
    Window::from_columns(target.window_start.as_deref(), target.window_end.as_deref())
        .ok()
        .flatten()
}

/// Quando a janela volta a abrir; `None` com ela aberta.
fn reopening(window: &Window, now: DateTime<Local>) -> Option<DateTime<Utc>> {
    (!window.contains(now.time())).then(|| window.next_opening(now).with_timezone(&Utc))
}

/// O `.env` com que o deploy sobe.
enum EnvChoice {
    /// O em vigor no alvo, lido na mesma transação que cria o deploy: um `.env`
    /// salvo no meio do pedido não fica para trás.
    Current,
    /// O da versão que está sendo restaurada.
    Restored(Option<i64>),
}

struct Ask<'a> {
    application: &'a deploy_applications::Model,
    target: &'a deploy_targets::Model,
    revision: &'a Revision,
    trigger: RunTrigger,
    triggered_by: Option<String>,
    /// Quem aprovou ao pedir (manual, rollback, IA confirmada).
    approver: Option<String>,
    when: DeployWhen,
    env: EnvChoice,
    rollback_of_run_id: Option<i64>,
    after_run_id: Option<i64>,
}

/// O que um pedido encontrou.
enum Requested {
    Created(deploy_runs::Model),
    /// O alvo já está nesta versão, ou a caminho dela, por este deploy.
    AlreadyThere(deploy_runs::Model),
}

/// Cria o deploy de um aviso, salvo se o alvo já estiver nesta versão. A
/// conferência e a criação são uma coisa só: dois avisos do mesmo commit ao
/// mesmo tempo não viram dois deploys.
async fn create_once(ctx: &AppContext, ask: Ask<'_>) -> AppResult<Requested> {
    let txn = begin_write(&ctx.db).await?;
    applications::lock_target(&txn, ask.target.id).await?;
    let current = runs::at_version(
        &txn,
        ask.target.id,
        &ask.revision.commit_sha,
        &ask.revision.image_tag,
    )
    .await?;
    if let Some(run) = current {
        return Ok(Requested::AlreadyThere(run));
    }
    create_in(ctx, txn, ask).await.map(Requested::Created)
}

async fn create(ctx: &AppContext, ask: Ask<'_>) -> AppResult<deploy_runs::Model> {
    let txn = begin_write(&ctx.db).await?;
    applications::lock_target(&txn, ask.target.id).await?;
    create_in(ctx, txn, ask).await
}

/// Substitui os pendentes e grava o deploy novo, com o alvo já travado.
async fn create_in(
    ctx: &AppContext,
    txn: DatabaseTransaction,
    ask: Ask<'_>,
) -> AppResult<deploy_runs::Model> {
    let mut superseded = Vec::new();
    for run in runs::pending_for_target(&txn, ask.target.id).await? {
        if runs::transition_in(
            &txn,
            run.id,
            &RunStatus::PENDING,
            RunStatus::Superseded,
            Change {
                error: Some(Some("Uma versão mais nova chegou antes desta rodar".into())),
                finished: true,
                ..Change::default()
            },
        )
        .await?
        {
            superseded.push(run.id);
        }
    }
    let (status, scheduled_for) =
        initial_status(ask.target, ask.approver.is_some(), ask.when, Local::now());
    let env_version_id = match ask.env {
        EnvChoice::Current => env_versions::current(&txn, ask.target.id)
            .await?
            .map(|version| version.id),
        EnvChoice::Restored(id) => id,
    };
    let run = runs::insert(
        &txn,
        NewRun {
            application_id: ask.application.id,
            target_id: ask.target.id,
            trigger: ask.trigger,
            triggered_by: ask.triggered_by,
            reference: ask.revision.reference.clone(),
            commit_sha: ask.revision.commit_sha.clone(),
            commit_message: ask.revision.commit_message.clone(),
            image_tag: ask.revision.image_tag.clone(),
            build_id: ask.revision.build_id,
            env_version_id,
            status,
            rollback_of_run_id: ask.rollback_of_run_id,
            after_run_id: ask.after_run_id,
            approved_by: ask.approver,
            scheduled_for,
        },
    )
    .await?;
    txn.commit().await?;
    for id in superseded {
        events::publish_run(ctx, id).await;
    }
    events::publish_run(ctx, run.id).await;
    match status {
        RunStatus::AwaitingApproval => {
            let view = events::view(&ctx.db, &run).await?;
            notify::send(ctx, Moment::AwaitingApproval, &view).await;
        }
        RunStatus::Queued => kick(),
        _ => {}
    }
    Ok(run)
}

/// Os deploys de um push: um por alvo que ainda não está na versão, na ordem
/// dos alvos. Na estratégia sequencial, cada um espera o anterior (canário).
///
/// # Errors
///
/// Banco.
pub async fn request_from_hook(
    ctx: &AppContext,
    application: &deploy_applications::Model,
    targets: &[deploy_targets::Model],
    revision: &Revision,
    actor: Option<String>,
) -> AppResult<Vec<deploy_runs::Model>> {
    let sequential = rollout_of(application) == Rollout::Sequential;
    let mut created = Vec::with_capacity(targets.len());
    let mut previous: Option<i64> = None;
    for target in targets {
        let requested = create_once(
            ctx,
            Ask {
                application,
                target,
                revision,
                trigger: RunTrigger::Webhook,
                triggered_by: actor.clone(),
                approver: None,
                when: DeployWhen::Window,
                env: EnvChoice::Current,
                rollback_of_run_id: None,
                after_run_id: if sequential { previous } else { None },
            },
        )
        .await;
        match requested {
            // Removido enquanto o aviso chegava: os outros seguem.
            Err(AppError::NotFound(_)) => {}
            Err(error) => return Err(error),
            Ok(Requested::Created(run)) => {
                previous = Some(run.id);
                created.push(run);
            }
            // Segue sendo o canário do próximo enquanto não termina.
            Ok(Requested::AlreadyThere(run)) if !runs::status_of(&run).is_terminal() => {
                previous = Some(run.id);
            }
            Ok(Requested::AlreadyThere(_)) => {}
        }
    }
    Ok(created)
}

/// "Publicar": uma versão escolhida, a do ar de novo (com o `.env` atual) ou,
/// num alvo nunca publicado, o commit mais novo da branch
/// ([`next_revision::resolve`]).
///
/// # Errors
///
/// `404`; `Validation` com commit/tag inválidos ou quando o commit vem vazio
/// e não há versão no ar nem como descobrir o mais novo.
pub async fn request_manual(
    ctx: &AppContext,
    target_id: i64,
    input: &DeployInput,
    user: &str,
) -> AppResult<deploy_runs::Model> {
    request_manual_with_approval_policy(ctx, target_id, input, user, true).await
}

/// "Publicar" com política explícita de aprovação: quando `auto_approve` é
/// `false` (ex.: chamada via MCP), alvos com `requires_approval = true` entram
/// em `awaiting_approval` em vez de pular a aprovação humana.
///
/// # Errors
///
/// Como [`request_manual`].
pub async fn request_manual_with_approval_policy(
    ctx: &AppContext,
    target_id: i64,
    input: &DeployInput,
    user: &str,
    auto_approve: bool,
) -> AppResult<deploy_runs::Model> {
    let target = applications::find_target(&ctx.db, target_id).await?;
    ensure_enabled(&target)?;
    let application = applications::find(&ctx.db, target.application_id).await?;
    let db = ctx.db.clone();
    let owner = application.clone();
    let revision = next_revision::resolve(
        &ctx.db,
        &application,
        &target,
        input,
        move |branch| async move { builds::head_of(&db, &owner, &branch).await },
    )
    .await?;
    validate_image_tag(&revision.image_tag)
        .map_err(|error| AppError::validation(error.to_string()))?;
    create(
        ctx,
        Ask {
            application: &application,
            target: &target,
            revision: &revision,
            trigger: RunTrigger::Manual,
            triggered_by: Some(user.to_string()),
            approver: auto_approve.then(|| user.to_string()),
            when: input.when,
            env: EnvChoice::Current,
            rollback_of_run_id: None,
            after_run_id: None,
        },
    )
    .await
}

/// Alvo desativado não recebe deploy pedido à mão: a recusa vem na hora, e
/// não depois, quando o despachante cancelaria o pedido já aceito.
fn ensure_enabled(target: &deploy_targets::Model) -> AppResult<()> {
    if target.enabled {
        Ok(())
    } else {
        Err(AppError::validation(
            "O alvo está desativado: ative-o antes de publicar",
        ))
    }
}

/// "Restaurar esta versão": a imagem **e** o `.env` de um deploy que deu
/// certo.
///
/// # Errors
///
/// `404`; `Validation` para deploy que não terminou bem.
pub async fn request_restore(
    ctx: &AppContext,
    run_id: i64,
    when: DeployWhen,
    user: &str,
) -> AppResult<deploy_runs::Model> {
    request_restore_with_approval_policy(ctx, run_id, when, user, true).await
}

/// "Restaurar esta versão" com política explícita de aprovação.
///
/// # Errors
///
/// `404`; `Validation` para deploy que não terminou bem.
pub async fn request_restore_with_approval_policy(
    ctx: &AppContext,
    run_id: i64,
    when: DeployWhen,
    user: &str,
    auto_approve: bool,
) -> AppResult<deploy_runs::Model> {
    let source = runs::find(&ctx.db, run_id).await?;
    if runs::status_of(&source) != RunStatus::Succeeded {
        return Err(AppError::validation(
            "Só uma versão que subiu com sucesso pode ser restaurada",
        ));
    }
    let target = applications::find_target(&ctx.db, source.target_id).await?;
    ensure_enabled(&target)?;
    let application = applications::find(&ctx.db, target.application_id).await?;
    let revision = Revision {
        commit_sha: source.commit_sha.clone(),
        commit_message: source.commit_message.clone(),
        reference: source.reference.clone(),
        image_tag: source.image_tag.clone(),
        build_id: source.build_id,
    };
    create(
        ctx,
        Ask {
            application: &application,
            target: &target,
            revision: &revision,
            trigger: RunTrigger::Rollback,
            triggered_by: Some(user.to_string()),
            approver: auto_approve.then(|| user.to_string()),
            when,
            env: EnvChoice::Restored(source.env_version_id),
            rollback_of_run_id: Some(source.id),
            after_run_id: None,
        },
    )
    .await
}

async fn settled(
    ctx: &AppContext,
    run_id: i64,
    changed: bool,
    refusal: &str,
) -> AppResult<deploy_runs::Model> {
    if !changed {
        return Err(AppError::conflict(refusal.to_string()));
    }
    events::publish_run(ctx, run_id).await;
    runs::find(&ctx.db, run_id).await
}

/// Aprova um deploy pendente: agora ou na janela do alvo.
///
/// # Errors
///
/// `404`; `409` quando ele já não espera aprovação.
pub async fn approve(
    ctx: &AppContext,
    run_id: i64,
    when: DeployWhen,
    user: &str,
) -> AppResult<deploy_runs::Model> {
    let run = runs::find(&ctx.db, run_id).await?;
    let target = applications::find_target(&ctx.db, run.target_id).await?;
    let (status, scheduled_for) = scheduled_status(&target, when, Local::now());
    let changed = runs::transition(
        &ctx.db,
        run_id,
        &[RunStatus::AwaitingApproval],
        status,
        Change {
            approved_by: Some(user.to_string()),
            scheduled_for: Some(scheduled_for),
            ..Change::default()
        },
    )
    .await?;
    let run = settled(
        ctx,
        run_id,
        changed,
        "Este deploy não está mais aguardando aprovação",
    )
    .await?;
    if status == RunStatus::Queued {
        kick();
    }
    Ok(run)
}

/// # Errors
///
/// `404`; `409` quando ele já não espera aprovação.
pub async fn reject(
    ctx: &AppContext,
    run_id: i64,
    user: &str,
    reason: Option<&str>,
) -> AppResult<deploy_runs::Model> {
    runs::find(&ctx.db, run_id).await?;
    let reason = reason
        .map(str::trim)
        .filter(|reason| !reason.is_empty())
        .map_or_else(
            || format!("Recusado por {user}"),
            |reason| format!("Recusado por {user}: {reason}"),
        );
    let changed = runs::transition(
        &ctx.db,
        run_id,
        &[RunStatus::AwaitingApproval],
        RunStatus::Rejected,
        Change {
            error: Some(Some(reason)),
            finished: true,
            ..Change::default()
        },
    )
    .await?;
    settled(
        ctx,
        run_id,
        changed,
        "Este deploy não está mais aguardando aprovação",
    )
    .await
}

/// Cancela um deploy que ainda não começou. Um deploy rodando não é
/// interrompido: parar no meio deixaria a stack pela metade.
///
/// # Errors
///
/// `404`; `409` quando já começou ou terminou.
pub async fn cancel(ctx: &AppContext, run_id: i64, user: &str) -> AppResult<deploy_runs::Model> {
    runs::find(&ctx.db, run_id).await?;
    let changed = runs::transition(
        &ctx.db,
        run_id,
        &RunStatus::PENDING,
        RunStatus::Cancelled,
        Change {
            error: Some(Some(format!("Cancelado por {user}"))),
            finished: true,
            ..Change::default()
        },
    )
    .await?;
    settled(
        ctx,
        run_id,
        changed,
        "Só um deploy que ainda não começou pode ser cancelado",
    )
    .await
}

/// O despachante, para sempre. Rotina do processo líder (ADR 024), subida
/// pelo ponto de montagem fora do ambiente de teste: recomeça a cada vez que
/// este processo assume. Os deploys sem dono são encerrados pelo primeiro
/// [`dispatch`].
pub async fn run(ctx: AppContext) {
    LiveExecutions::from_context(&ctx).forget_absences();
    if let Err(error) = super::builds::recover(&ctx).await {
        tracing::warn!(%error, "não foi possível retomar as compilações interrompidas");
    }
    loop {
        if let Err(error) = dispatch(&ctx, Utc::now()).await {
            tracing::warn!(%error, "ciclo do despachante de deploys falhou");
        }
        tokio::select! {
            () = WAKE.notified() => {}
            () = tokio::time::sleep(TICK) => {}
        }
    }
}

/// Deploys `running` que ninguém acompanha: a central reiniciou no meio, a
/// tarefa morreu ou o fim não pôde ser gravado. Viram falha, com o que
/// conferir, em vez de segurar o alvo para sempre.
async fn close_orphans(ctx: &AppContext, live: &LiveExecutions) -> AppResult<()> {
    for run in runs::with_status(&ctx.db, &[RunStatus::Running]).await? {
        if live.runs(run.id) {
            continue;
        }
        close(
            ctx,
            run.id,
            RunStatus::Running,
            RunStatus::Failed,
            "A central deixou de acompanhar este deploy (ela reiniciou ou a execução foi \
             interrompida): confira o estado da stack e publique de novo"
                .into(),
        )
        .await?;
    }
    Ok(())
}

/// O agente está ausente há tempo demais?
fn agent_gave_up(absent_since: DateTime<Utc>, now: DateTime<Utc>) -> bool {
    now - absent_since > AGENT_PATIENCE
}

/// Encerra um deploy que não chegou ao fim pelo caminho normal.
async fn close(
    ctx: &AppContext,
    run_id: i64,
    from: RunStatus,
    to: RunStatus,
    message: String,
) -> AppResult<()> {
    if runs::transition(
        &ctx.db,
        run_id,
        &[from],
        to,
        Change {
            error: Some(Some(message)),
            finished: true,
            ..Change::default()
        },
    )
    .await?
    {
        events::publish_run(ctx, run_id).await;
        if to == RunStatus::Failed {
            if let Ok(run) = runs::find(&ctx.db, run_id).await {
                if let Ok(view) = events::view(&ctx.db, &run).await {
                    notify::send(ctx, Moment::Failed, &view).await;
                }
            }
        }
    }
    Ok(())
}

async fn fail(ctx: &AppContext, run_id: i64, to: RunStatus, message: String) -> AppResult<()> {
    close(ctx, run_id, RunStatus::Queued, to, message).await
}

/// Como uma migração prende o projeto de um alvo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hold {
    Free,
    Wait(i64),
    /// É a origem guardada: publicá-la a religaria ao lado do destino.
    Retired(i64),
}

async fn held_by_transfer<C: ConnectionTrait>(
    db: &C,
    target: &deploy_targets::Model,
) -> AppResult<Hold> {
    let Some(probe_id) = target.probe_id else {
        return Ok(Hold::Free);
    };
    let held = HeldContainers::load(db).await?;
    let Some(id) = held.transfer_of_project(probe_id, &target.project) else {
        return Ok(Hold::Free);
    };
    let transfer = transfers::repository::find(db, id).await?;
    let retired = transfers::repository::status_of(&transfer)? == TransferStatus::SourceRetired
        && !transfers::repository::spec_of(&transfer)?.undoing;
    Ok(if retired {
        Hold::Retired(id)
    } else {
        Hold::Wait(id)
    })
}

/// Diz, no próprio deploy, por que ele não sai da fila.
async fn note_waiting(ctx: &AppContext, run: &deploy_runs::Model, transfer: i64) -> AppResult<()> {
    let reason = format!(
        "Esperando a migração #{transfer}, que usa este projeto: ele sobe quando ela for decidida \
         na tela Migrações"
    );
    if run.error.as_deref() == Some(reason.as_str()) {
        return Ok(());
    }
    let noted = runs::transition(
        &ctx.db,
        run.id,
        &[RunStatus::Queued],
        RunStatus::Queued,
        Change {
            error: Some(Some(reason)),
            ..Change::default()
        },
    )
    .await?;
    if noted {
        events::publish_run(ctx, run.id).await;
    }
    Ok(())
}

/// Devolve o deploy à espera da próxima abertura da janela.
async fn reschedule(
    ctx: &AppContext,
    run_id: i64,
    from: RunStatus,
    next: DateTime<Utc>,
) -> AppResult<()> {
    let changed = runs::transition(
        &ctx.db,
        run_id,
        &[from],
        RunStatus::Scheduled,
        Change {
            scheduled_for: Some(Some(next)),
            ..Change::default()
        },
    )
    .await?;
    if changed {
        events::publish_run(ctx, run_id).await;
    }
    Ok(())
}

/// Uma passada: janelas que abriram viram fila; da fila, começa quem pode.
///
/// # Errors
///
/// Banco.
pub async fn dispatch(ctx: &AppContext, now: DateTime<Utc>) -> AppResult<usize> {
    let live = LiveExecutions::from_context(ctx);
    close_orphans(ctx, &live).await?;
    // Cancela pendentes (`awaiting_approval`/`scheduled`) cujo predecessor na
    // sequência já terminou sem sucesso, evitando aprovações ou agendamentos órfãos.
    let pending = runs::with_status(
        &ctx.db,
        &[RunStatus::AwaitingApproval, RunStatus::Scheduled],
    )
    .await?;
    // Os predecessores numa consulta só, sem o log (até 256 KiB cada).
    let upstream_ids: Vec<i64> = pending.iter().filter_map(|run| run.after_run_id).collect();
    let upstreams = runs::find_many_without_log(&ctx.db, &upstream_ids).await?;
    for run in pending {
        let Some(after) = run.after_run_id else {
            continue;
        };
        // O predecessor sumiu: nada a encadear.
        if let Some(upstream) = upstreams.get(&after) {
            let status = runs::status_of(upstream);
            if status.is_terminal()
                && status != RunStatus::Succeeded
                && runs::transition(
                    &ctx.db,
                    run.id,
                    &[RunStatus::AwaitingApproval, RunStatus::Scheduled],
                    RunStatus::Cancelled,
                    Change {
                        error: Some(Some(
                            "O alvo anterior da sequência não subiu: este ficou de fora para \
                                 não espalhar a falha"
                                .into(),
                        )),
                        finished: true,
                        ..Change::default()
                    },
                )
                .await?
            {
                events::publish_run(ctx, run.id).await;
            }
        }
    }

    let local_now = now.with_timezone(&Local);
    for run in runs::with_status(&ctx.db, &[RunStatus::Scheduled]).await? {
        let due = run
            .scheduled_for
            .is_none_or(|at| at.with_timezone(&Utc) <= now);
        if !due {
            continue;
        }
        // Se a central ficou fora e passou do fim da janela de manutenção,
        // reagenda para a próxima abertura em vez de disparar fora da janela.
        if let Ok(target) = applications::find_target(&ctx.db, run.target_id).await {
            if let Some(next) = window_of(&target).and_then(|w| reopening(&w, local_now)) {
                reschedule(ctx, run.id, RunStatus::Scheduled, next).await?;
                continue;
            }
        }
        if runs::transition(
            &ctx.db,
            run.id,
            &[RunStatus::Scheduled],
            RunStatus::Queued,
            Change::default(),
        )
        .await?
        {
            events::publish_run(ctx, run.id).await;
        }
    }

    let hub = AgentHub::from_context(ctx).ok();
    let mut started = 0;
    let queue = runs::with_status(&ctx.db, &[RunStatus::Queued]).await?;
    live.retain_absences(&queue.iter().map(|run| run.id).collect());
    for run in queue {
        let target = match applications::find_target(&ctx.db, run.target_id).await {
            Ok(target) => target,
            Err(AppError::NotFound(_)) => continue,
            Err(error) => return Err(error),
        };
        if !target.enabled {
            fail(
                ctx,
                run.id,
                RunStatus::Cancelled,
                "O alvo foi desativado".into(),
            )
            .await?;
            continue;
        }
        if runs::running_on(&ctx.db, target.id).await? {
            continue;
        }
        // A limpeza do resíduo mexe na pasta do projeto: o deploy espera.
        if target
            .probe_id
            .is_some_and(|id| prune_jobs::running(ctx, HostKey::agent(id), &target.project))
        {
            continue;
        }
        match held_by_transfer(&ctx.db, &target).await? {
            Hold::Free => {}
            // Quem sabe quando ele pode subir é a migração.
            Hold::Wait(transfer) => {
                note_waiting(ctx, &run, transfer).await?;
                continue;
            }
            Hold::Retired(transfer) => {
                fail(
                    ctx,
                    run.id,
                    RunStatus::Failed,
                    format!(
                        "A migração #{transfer} derrubou este projeto e o guardou: aponte o alvo \
                         para o destino na tela Migrações e publique de novo"
                    ),
                )
                .await?;
                continue;
            }
        }
        if let Some(after) = run.after_run_id {
            match runs::find_without_log(&ctx.db, after).await {
                Ok(upstream) => {
                    let status = runs::status_of(&upstream);
                    if !status.is_terminal() {
                        continue;
                    }
                    if status != RunStatus::Succeeded {
                        fail(
                            ctx,
                            run.id,
                            RunStatus::Cancelled,
                            "O alvo anterior da sequência não subiu: este ficou de fora para não \
                             espalhar a falha"
                                .into(),
                        )
                        .await?;
                        continue;
                    }
                }
                Err(AppError::NotFound(_)) => {}
                Err(error) => return Err(error),
            }
        }
        // Entrou na fila dentro da janela, mas a vez só chegou depois de ela
        // fechar (o canário esperou aprovação, o deploy da frente demorou).
        // Quem pediu "agora" não tem horário gravado e segue.
        if run.scheduled_for.is_some() {
            if let Some(next) = window_of(&target).and_then(|w| reopening(&w, local_now)) {
                reschedule(ctx, run.id, RunStatus::Queued, next).await?;
                continue;
            }
        }
        let Some(probe_id) = target.probe_id else {
            fail(
                ctx,
                run.id,
                RunStatus::Failed,
                "O agente deste alvo foi removido: edite o alvo e escolha outro".into(),
            )
            .await?;
            continue;
        };
        let Some(session) = hub.as_ref().and_then(|hub| hub.get(probe_id)) else {
            if agent_gave_up(live.absent_since(run.id, now), now) {
                fail(
                    ctx,
                    run.id,
                    RunStatus::Failed,
                    format!(
                        "O agente ficou desconectado por mais de {} minutos: publique de novo \
                         quando ele voltar",
                        AGENT_PATIENCE.num_minutes()
                    ),
                )
                .await?;
            }
            continue;
        };
        live.agent_present(run.id);
        if !session.allows(Permission::Deploy) {
            fail(
                ctx,
                run.id,
                RunStatus::Failed,
                "A política do agente não libera deploy: acrescente `deploy` ao AGENT_ALLOW \
                 do servidor"
                    .into(),
            )
            .await?;
            continue;
        }
        // Antes do `running`: não há instante em que a linha pareça órfã.
        let Some(guard) = live.begin_run(run.id) else {
            continue;
        };
        if runs::transition(
            &ctx.db,
            run.id,
            &[RunStatus::Queued],
            RunStatus::Running,
            Change {
                started: true,
                // O motivo de uma espera que acabou.
                error: Some(None),
                ..Change::default()
            },
        )
        .await?
        {
            // De novo, já como `running`: a migração que começou nesse meio vê
            // este deploy, ou é vista aqui.
            if !matches!(held_by_transfer(&ctx.db, &target).await, Ok(Hold::Free)) {
                // O motivo é anotado na volta seguinte do despachante.
                runs::transition(
                    &ctx.db,
                    run.id,
                    &[RunStatus::Running],
                    RunStatus::Queued,
                    Change::default(),
                )
                .await?;
                events::publish_run(ctx, run.id).await;
                continue;
            }
            events::publish_run(ctx, run.id).await;
            started += 1;
            let ctx = ctx.clone();
            tokio::spawn(async move {
                let _guard = guard;
                executor::execute(ctx, run.id).await;
            });
        }
    }
    Ok(started)
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;
    use sea_orm::{ActiveModelTrait, Set};

    use super::*;
    use crate::deploys::testing::*;

    fn target(requires_approval: bool, window: Option<(&str, &str)>) -> deploy_targets::Model {
        let now = Utc::now().into();
        deploy_targets::Model {
            id: 1,
            application_id: 1,
            name: "Produção".into(),
            probe_id: Some(1),
            project: "sgc".into(),
            reference: "main".into(),
            requires_approval,
            window_start: window.map(|(start, _)| start.to_string()),
            window_end: window.map(|(_, end)| end.to_string()),
            backup_connection_id: None,
            wait_timeout_secs: 180,
            auto_rollback: true,
            keep_images: 3,
            enabled: true,
            position: 0,
            vulnerability_policy: "warn".into(),
            require_provenance: false,
            created_at: now,
            updated_at: now,
        }
    }

    fn at(hour: u32) -> DateTime<Local> {
        Local
            .with_ymd_and_hms(2026, 11, 8, hour, 0, 0)
            .single()
            .expect("instante")
    }

    #[test]
    fn alvo_desativado_recusa_o_pedido_na_entrada() {
        let mut alvo = target(false, None);
        assert!(ensure_enabled(&alvo).is_ok());
        alvo.enabled = false;
        assert!(ensure_enabled(&alvo).is_err());
    }

    #[test]
    fn producao_espera_aprovacao_e_homologacao_entra_na_fila() {
        let (status, _) = initial_status(&target(true, None), false, DeployWhen::Window, at(10));
        assert_eq!(status, RunStatus::AwaitingApproval);
        let (status, _) = initial_status(&target(false, None), false, DeployWhen::Window, at(10));
        assert_eq!(status, RunStatus::Queued);
    }

    #[test]
    fn quem_aprova_ao_pedir_pula_a_aprovacao() {
        let (status, _) = initial_status(&target(true, None), true, DeployWhen::Now, at(10));
        assert_eq!(status, RunStatus::Queued);
    }

    #[test]
    fn fora_da_janela_fica_agendado_e_agora_ignora_a_janela() {
        let night = target(false, Some(("23:00", "05:00")));
        let (status, scheduled) = initial_status(&night, false, DeployWhen::Window, at(14));
        assert_eq!(status, RunStatus::Scheduled);
        assert_eq!(scheduled.map(|at| at.with_timezone(&Local)), Some(at(23)));
        let (status, _) = initial_status(&night, true, DeployWhen::Now, at(14));
        assert_eq!(status, RunStatus::Queued);
        let (status, _) = initial_status(&night, false, DeployWhen::Window, at(23));
        assert_eq!(status, RunStatus::Queued);
    }

    #[tokio::test]
    async fn quem_so_chega_a_vez_com_a_janela_fechada_espera_a_proxima() {
        let ctx = test_ctx().await;
        let agent = insert_agent(&ctx, "srv").await;
        let app = built_by_github(&ctx, insert_app(&ctx, "App", "app").await).await;
        let _agent = FakeAgent::connect(&ctx, agent.id, vec![Permission::Deploy], vec![]).await;
        let mut ids = Vec::new();
        for (name, when) in [("Janela", DeployWhen::Window), ("Agora", DeployWhen::Now)] {
            let row = insert_target(&ctx, app.id, agent.id, name, name, false).await;
            let mut active: deploy_targets::ActiveModel = row.into();
            active.window_start = Set(Some("23:00".into()));
            active.window_end = Set(Some("05:00".into()));
            let row = active.update(&ctx.db).await.expect("alvo");
            let run = insert_run(&ctx, app.id, row.id, RunStatus::Queued, None).await;
            let (status, scheduled_for) = initial_status(&row, false, when, at(23));
            assert_eq!(status, RunStatus::Queued);
            let mut active: deploy_runs::ActiveModel = run.into();
            active.scheduled_for = Set(scheduled_for.map(Into::into));
            ids.push(active.update(&ctx.db).await.expect("deploy").id);
        }

        // A vez dos dois só chega às 10h, com a janela fechada.
        let started = dispatch(&ctx, at(10).with_timezone(&Utc))
            .await
            .expect("ciclo");

        assert_eq!(started, 1);
        let waiting = runs::find(&ctx.db, ids[0]).await.expect("deploy");
        assert_eq!(runs::status_of(&waiting), RunStatus::Scheduled);
        assert_eq!(
            waiting.scheduled_for.map(|at| at.with_timezone(&Local)),
            Some(at(23))
        );
        let now = runs::find(&ctx.db, ids[1]).await.expect("deploy");
        assert_ne!(runs::status_of(&now), RunStatus::Scheduled);
    }

    fn revision() -> Revision {
        Revision {
            commit_sha: COMMIT_A.into(),
            commit_message: None,
            reference: Some("main".into()),
            image_tag: COMMIT_A.into(),
            build_id: None,
        }
    }

    #[tokio::test]
    async fn dois_avisos_juntos_do_mesmo_commit_abrem_um_deploy_so() {
        let ctx = test_ctx().await;
        let agent = insert_agent(&ctx, "srv").await;
        let app = insert_app(&ctx, "App", "app").await;
        let target = insert_target(&ctx, app.id, agent.id, "Prod", "app", true).await;
        let reference = crate::deploys::refs::GitRef::parse("refs/heads/main").expect("ref");
        let revision = revision();
        let ask =
            || crate::deploys::webhook::request_revision(&ctx, &app, &reference, &revision, None);

        let (first, second) = tokio::join!(ask(), ask());

        let opened = first.expect("aviso").len() + second.expect("aviso").len();
        assert_eq!(opened, 1);
        let runs = runs::recent(&ctx.db, Some(target.id), 10)
            .await
            .expect("deploys");
        assert_eq!(runs.len(), 1);
    }

    #[tokio::test]
    async fn alvo_removido_no_meio_do_aviso_nao_derruba_os_outros() {
        let ctx = test_ctx().await;
        let agent = insert_agent(&ctx, "srv").await;
        let app = insert_app(&ctx, "App", "app").await;
        let gone = insert_target(&ctx, app.id, agent.id, "Antigo", "old", false).await;
        let kept = insert_target(&ctx, app.id, agent.id, "Prod", "app", false).await;
        crate::deploys::removal::remove_target(&ctx, gone.id)
            .await
            .expect("removido");

        let created = request_from_hook(&ctx, &app, &[gone, kept.clone()], &revision(), None)
            .await
            .expect("aviso");

        assert_eq!(created.len(), 1);
        assert_eq!(created[0].target_id, kept.id);
    }

    #[tokio::test]
    async fn o_canario_vale_mesmo_quando_ja_estava_a_caminho() {
        let ctx = test_ctx().await;
        let agent = insert_agent(&ctx, "srv").await;
        let app = insert_app(&ctx, "App", "app").await;
        let mut active: deploy_applications::ActiveModel = app.into();
        active.rollout = Set(Rollout::Sequential.as_str().into());
        let app = active.update(&ctx.db).await.expect("aplicação");
        let first = insert_target(&ctx, app.id, agent.id, "Homologação", "hom", false).await;
        let second = insert_target(&ctx, app.id, agent.id, "Produção", "prod", false).await;
        // Publicado à mão pouco antes do aviso do mesmo commit.
        let canary = insert_run(&ctx, app.id, first.id, RunStatus::Running, None).await;

        let created = request_from_hook(&ctx, &app, &[first, second], &revision(), None)
            .await
            .expect("aviso");

        assert_eq!(created.len(), 1);
        assert_eq!(created[0].after_run_id, Some(canary.id));
    }

    #[test]
    fn o_prazo_do_agente_conta_da_ausencia() {
        let absent = Utc::now();
        assert!(!agent_gave_up(absent, absent + AGENT_PATIENCE));
        assert!(agent_gave_up(
            absent,
            absent + AGENT_PATIENCE + chrono::Duration::seconds(1)
        ));
    }

    #[tokio::test]
    async fn deploy_antigo_na_fila_ainda_espera_o_agente_o_prazo_inteiro() {
        let ctx = test_ctx().await;
        let agent = insert_agent(&ctx, "srv").await;
        let app = insert_app(&ctx, "App", "app").await;
        let target = insert_target(&ctx, app.id, agent.id, "Prod", "app", false).await;
        let run = insert_run(&ctx, app.id, target.id, RunStatus::Queued, None).await;
        let mut active: deploy_runs::ActiveModel = run.into();
        active.created_at = Set((Utc::now() - chrono::Duration::hours(3)).into());
        let run = active.update(&ctx.db).await.expect("antigo");
        let status = || async {
            let run = runs::find(&ctx.db, run.id).await.expect("deploy");
            runs::status_of(&run)
        };

        let first = Utc::now();
        dispatch(&ctx, first).await.expect("ciclo");
        dispatch(&ctx, first + chrono::Duration::minutes(9))
            .await
            .expect("ciclo");
        assert_eq!(status().await, RunStatus::Queued);
        dispatch(&ctx, first + chrono::Duration::minutes(11))
            .await
            .expect("ciclo");
        assert_eq!(status().await, RunStatus::Failed);
    }

    #[tokio::test]
    async fn so_o_running_sem_dono_e_encerrado() {
        let ctx = test_ctx().await;
        let agent = insert_agent(&ctx, "srv").await;
        let app = insert_app(&ctx, "App", "app").await;
        let target = insert_target(&ctx, app.id, agent.id, "Prod", "app", false).await;
        let run = insert_run(&ctx, app.id, target.id, RunStatus::Running, None).await;
        let guard = LiveExecutions::from_context(&ctx)
            .begin_run(run.id)
            .expect("livre");

        // Trocar de líder sem reiniciar não derruba o que segue rodando aqui.
        dispatch(&ctx, Utc::now()).await.expect("ciclo");
        let alive = runs::find(&ctx.db, run.id).await.expect("deploy");
        assert_eq!(runs::status_of(&alive), RunStatus::Running);

        drop(guard);
        dispatch(&ctx, Utc::now()).await.expect("ciclo");
        let closed = runs::find(&ctx.db, run.id).await.expect("deploy");
        assert_eq!(runs::status_of(&closed), RunStatus::Failed);
        assert!(closed.error.unwrap_or_default().contains("confira"));
        assert!(closed.finished_at.is_some());
    }
}
