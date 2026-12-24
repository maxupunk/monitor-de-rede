//! A limpeza do resíduo em segundo plano (ADR 032, adendo de 2026-12-23).
//!
//! O pedido volta na hora; o andamento e o resultado vão pelo SSE como
//! **snapshot** por projeto (`docker:project-prune`), que quem abre a tela
//! depois recebe ao conectar. O último resultado fica até a limpeza seguinte
//! do mesmo projeto ou por [`KEEP_RESULT`].
//!
//! Uma limpeza por projeto de cada vez, e nunca junto com um deploy ou uma
//! migração dele. Cada lado grava que começou **antes** de olhar o outro: a
//! migração confere de novo ao executar, e aqui os impedimentos do banco são
//! relidos logo antes de apagar.
//!
//! Nada disto vai ao banco: com a central reiniciada no meio, o agente termina
//! o que recebeu, e a tela volta a pedir uma prévia — que mostra o que sobrou.
//! O pedido e o fim que esta central viu ficam na auditoria.

use std::{
    collections::HashSet,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, LazyLock, Mutex,
    },
};

use chrono::{DateTime, Duration, Utc};
use loco_rs::app::AppContext;
use serde_json::json;
use uuid::Uuid;

use netmonitor_core::{
    audit::{AuditAction, AuditActor, AuditEntryInput, AuditService, ResourceType},
    cluster::{leadership::LeaderLock, Coordination},
    events::EventBus,
    shared::errors::{AppError, AppResult},
};

use super::{service, ProjectPruneOutcome};
use crate::{
    docker::hosts::{DockerHost, HostKey},
    heartbeat::Heartbeat,
    views::docker::{ProjectPruneRunView, PruneRunStage, PruneRunState},
};

pub const EVENT: &str = "docker:project-prune";
/// Por quanto tempo o último resultado continua no snapshot.
const KEEP_RESULT: Duration = Duration::hours(24);
/// De quanto em quanto tempo quem acompanha uma limpeza dá sinal. Abaixo do
/// tempo ocioso que a sessão da trava entre processos aguenta (30 s).
const BEAT_EVERY: std::time::Duration = std::time::Duration::from_secs(10);
/// Quanto o banco pode demorar a responder sobre a trava.
const LOCK_LOOK: std::time::Duration = std::time::Duration::from_secs(5);
/// Sem sinal por este tempo, ninguém mais a acompanha (o processo da central
/// caiu). O agente segue com a trava dele.
const ABANDONED_AFTER: Duration = Duration::minutes(2);

/// As limpezas que este processo acompanha, por host e projeto.
static IN_FLIGHT: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

struct Turn(String);

impl Turn {
    fn acquire(key: &str) -> Option<Self> {
        in_flight()
            .insert(key.to_string())
            .then(|| Self(key.to_string()))
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        in_flight().remove(&self.0);
    }
}

fn in_flight() -> std::sync::MutexGuard<'static, HashSet<String>> {
    IN_FLIGHT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn key_of(host_key: &str, project: &str) -> String {
    format!("docker-project-prune:{host_key}/{project}")
}

fn instant(raw: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|at| at.with_timezone(&Utc))
}

/// Em andamento de verdade, e não a sobra de um processo que caiu.
fn is_live(run: &ProjectPruneRunView, now: DateTime<Utc>) -> bool {
    run.state == PruneRunState::Running
        && instant(&run.updated_at).is_some_and(|at| now - at < ABANDONED_AFTER)
}

/// O resultado já ficou tempo bastante no snapshot.
fn is_expired(run: &ProjectPruneRunView, now: DateTime<Utc>) -> bool {
    let since = run.finished_at.as_deref().unwrap_or(&run.started_at);
    !is_live(run, now) && instant(since).is_none_or(|at| now - at >= KEEP_RESULT)
}

/// As últimas limpezas, desta central inteira: o snapshot atravessa os
/// processos.
fn runs(ctx: &AppContext) -> Vec<ProjectPruneRunView> {
    EventBus::from_context(ctx)
        .map(|bus| bus.current_snapshots())
        .unwrap_or_default()
        .into_iter()
        .filter(|event| event.event_type == EVENT)
        .filter_map(|event| serde_json::from_value(event.payload).ok())
        .collect()
}

/// O resíduo deste projeto está sendo limpo agora?
#[must_use]
pub fn running(ctx: &AppContext, host: HostKey, project: &str) -> bool {
    let host_key = host.to_string();
    if in_flight().contains(&key_of(&host_key, project)) {
        return true;
    }
    let now = Utc::now();
    runs(ctx)
        .iter()
        .any(|run| run.host_key == host_key && run.project == project && is_live(run, now))
}

fn publish(bus: &EventBus, run: &ProjectPruneRunView) {
    bus.publish_snapshot(EVENT, key_of(&run.host_key, &run.project), json!(run));
}

/// Uma limpeza anunciada. Enquanto existe, dá sinal de vida; descartada sem
/// terminar (a tarefa caiu), publica a falha em vez de deixar um "em andamento"
/// sem dono.
struct Job {
    bus: EventBus,
    run: Arc<Mutex<ProjectPruneRunView>>,
    lock: Option<Arc<dyn LeaderLock>>,
    _beat: Heartbeat,
    _turn: Turn,
}

impl Job {
    fn announce(
        bus: EventBus,
        run: ProjectPruneRunView,
        lock: Option<Arc<dyn LeaderLock>>,
        turn: Turn,
    ) -> Self {
        publish(&bus, &run);
        let run = Arc::new(Mutex::new(run));
        let beat = {
            let (bus, run, lock) = (bus.clone(), run.clone(), lock.clone());
            let lost = Arc::new(AtomicBool::new(false));
            Heartbeat::start(BEAT_EVERY, move || {
                let (bus, run, lock) = (bus.clone(), run.clone(), lock.clone());
                let lost = lost.clone();
                async move {
                    if let Some(lock) = lock.filter(|_| !lost.load(Ordering::Relaxed)) {
                        // Um banco que não responde não pode calar o sinal de
                        // vida.
                        let held = tokio::time::timeout(LOCK_LOOK, lock.still_held()).await;
                        if !matches!(held, Ok(Ok(true))) {
                            lost.store(true, Ordering::Relaxed);
                            // O agente ainda recusa uma segunda limpeza.
                            tracing::warn!("a trava da limpeza entre processos se perdeu");
                        }
                    }
                    let mut run = locked(&run);
                    if run.state == PruneRunState::Running {
                        run.updated_at = Utc::now().to_rfc3339();
                        publish(&bus, &run);
                    }
                }
            })
        };
        Self {
            bus,
            run,
            lock,
            _beat: beat,
            _turn: turn,
        }
    }

    /// Muda e publica, sem que um sinal de vida atrasado passe por cima.
    fn update(&self, change: impl FnOnce(&mut ProjectPruneRunView)) -> ProjectPruneRunView {
        let mut run = locked(&self.run);
        change(&mut run);
        run.updated_at = Utc::now().to_rfc3339();
        publish(&self.bus, &run);
        run.clone()
    }

    fn snapshot(&self) -> ProjectPruneRunView {
        locked(&self.run).clone()
    }
}

fn locked(run: &Mutex<ProjectPruneRunView>) -> std::sync::MutexGuard<'_, ProjectPruneRunView> {
    run.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Drop for Job {
    fn drop(&mut self) {
        if self.snapshot().state == PruneRunState::Running {
            self.update(|run| {
                run.state = PruneRunState::Failed;
                run.finished_at = Some(Utc::now().to_rfc3339());
                run.error = Some(
                    "A central parou de acompanhar esta limpeza: gere a prévia de novo para ver \
                     o que sobrou"
                        .into(),
                );
            });
        }
    }
}

fn forget_expired(ctx: &AppContext, now: DateTime<Utc>) {
    let Ok(bus) = EventBus::from_context(ctx) else {
        return;
    };
    for run in runs(ctx).iter().filter(|run| is_expired(run, now)) {
        bus.forget_snapshots(&key_of(&run.host_key, &run.project));
    }
}

async fn audit(ctx: &AppContext, actor: &AuditActor, run: &ProjectPruneRunView, what: String) {
    let _ = AuditService::new(&ctx.db)
        .log(
            actor.clone(),
            AuditEntryInput {
                action: AuditAction::Delete,
                resource_type: ResourceType::DockerContainer,
                resource_id: None,
                resource_label: Some(
                    format!("{}/{}", run.host_key, run.project)
                        .chars()
                        .take(255)
                        .collect(),
                ),
                description: Some(what),
                changes: None,
            },
        )
        .await;
}

/// A mensagem de uma limpeza que não terminou bem. `removing`: o pedido de
/// apagar já tinha ido ao agente.
fn failure_text(error: &AppError, removing: bool) -> String {
    let cause = match error {
        // O detalhe interno vai ao log, não à tela.
        AppError::Internal(_) => "Falha ao falar com o servidor".to_string(),
        other => other.to_string(),
    };
    if !removing || cause.contains("prévia de novo") {
        return cause;
    }
    format!(
        "{}. Parte dos arquivos pode já ter saído: gere a prévia de novo para ver o que sobrou",
        cause.trim_end_matches('.')
    )
}

/// Quem pediu a limpeza.
pub struct Requester {
    pub actor: AuditActor,
    pub name: Option<String>,
}

/// Confere o pedido e começa a limpeza em segundo plano.
///
/// # Errors
///
/// `Validation` com a confirmação errada, a política ou um impedimento; `409`
/// com outra limpeza, um deploy ou uma migração do mesmo projeto.
pub async fn start(
    ctx: &AppContext,
    host: DockerHost,
    project: &str,
    token: &str,
    confirm: &str,
    requester: Requester,
) -> AppResult<ProjectPruneRunView> {
    service::check_request(ctx, &host, project, token, confirm)?;
    let host_key = host.key.to_string();
    let key = key_of(&host_key, project);
    let busy = || AppError::conflict("O resíduo deste projeto já está sendo limpo: acompanhe aqui");
    if running(ctx, host.key, project) {
        return Err(busy());
    }
    let turn = Turn::acquire(&key).ok_or_else(busy)?;
    let lock = Coordination::for_database(&ctx.db).exclusive(&key);
    if let Some(lock) = &lock {
        if !lock.try_acquire().await? {
            return Err(busy());
        }
    }
    service::refuse_busy(ctx, &host, project).await?;

    let now = Utc::now();
    forget_expired(ctx, now);
    let run = ProjectPruneRunView {
        run_id: Uuid::new_v4().to_string(),
        host_key,
        project: project.to_string(),
        state: PruneRunState::Running,
        stage: PruneRunStage::Preparing,
        removed: None,
        freed_bytes: None,
        error: None,
        started_by: requester.name,
        started_at: now.to_rfc3339(),
        updated_at: now.to_rfc3339(),
        finished_at: None,
    };
    // Do anúncio em diante não há espera aqui: quem pediu pode desconectar, e a
    // limpeza anunciada já tem dono.
    let job = Job::announce(EventBus::from_context(ctx)?, run.clone(), lock, turn);
    let (ctx, token, actor) = (ctx.clone(), token.to_string(), requester.actor);
    tokio::spawn(async move { carry_out(&ctx, host, job, token, &actor).await });
    Ok(run)
}

async fn carry_out(
    ctx: &AppContext,
    host: DockerHost,
    job: Job,
    token: String,
    actor: &AuditActor,
) {
    audit(
        ctx,
        actor,
        &job.snapshot(),
        "Limpeza do resíduo do projeto pedida".into(),
    )
    .await;
    let result = prepare_and_prune(ctx, &host, &job, &token).await;
    if let Err(error) = &result {
        let run = job.snapshot();
        tracing::warn!(project = %run.project, host = %run.host_key, %error, "limpeza de resíduo falhou");
    }
    let run = job.update(|run| {
        run.finished_at = Some(Utc::now().to_rfc3339());
        match &result {
            Ok(outcome) => {
                run.state = PruneRunState::Succeeded;
                run.removed = Some(outcome.removed as u64);
                run.freed_bytes = Some(outcome.freed_bytes);
            }
            Err(error) => {
                run.state = PruneRunState::Failed;
                run.error = Some(failure_text(error, run.stage == PruneRunStage::Removing));
            }
        }
    });
    let what = match &result {
        Ok(outcome) => format!(
            "Resíduo do projeto removido: {} itens, {} bytes",
            outcome.removed, outcome.freed_bytes
        ),
        Err(_) => format!(
            "Limpeza do resíduo não concluída: {}",
            run.error.as_deref().unwrap_or_default()
        ),
    };
    audit(ctx, actor, &run, what).await;
    if let Some(lock) = &job.lock {
        lock.release().await;
    }
}

async fn prepare_and_prune(
    ctx: &AppContext,
    host: &DockerHost,
    job: &Job,
    token: &str,
) -> AppResult<ProjectPruneOutcome> {
    let project = job.snapshot().project;
    let image = service::helper_image(host).await?;
    // De novo, com a limpeza já anunciada: quem começou nesse meio aparece aqui.
    service::refuse_busy(ctx, host, &project).await?;
    job.update(|run| run.stage = PruneRunStage::Removing);
    service::prune(host, &project, image, token).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(state: PruneRunState, started: DateTime<Utc>) -> ProjectPruneRunView {
        ProjectPruneRunView {
            run_id: "r".into(),
            host_key: "agent-1".into(),
            project: "sgc".into(),
            state,
            stage: PruneRunStage::Removing,
            removed: None,
            freed_bytes: None,
            error: None,
            started_by: None,
            started_at: started.to_rfc3339(),
            updated_at: started.to_rfc3339(),
            finished_at: (state != PruneRunState::Running).then(|| started.to_rfc3339()),
        }
    }

    #[test]
    fn a_abandonada_nao_trava_o_projeto_para_sempre() {
        let now = Utc::now();
        let mut live = run(PruneRunState::Running, now - Duration::minutes(30));
        live.updated_at = (now - Duration::seconds(20)).to_rfc3339();
        assert!(is_live(&live, now));
        assert!(!is_expired(&live, now));
        let abandoned = run(PruneRunState::Running, now - Duration::minutes(3));
        assert!(!is_live(&abandoned, now));
        assert!(!is_live(&run(PruneRunState::Succeeded, now), now));
    }

    #[test]
    fn o_resultado_fica_um_dia() {
        let now = Utc::now();
        assert!(!is_expired(
            &run(PruneRunState::Succeeded, now - Duration::hours(23)),
            now
        ));
        assert!(is_expired(
            &run(PruneRunState::Failed, now - Duration::hours(24)),
            now
        ));
    }

    #[test]
    fn falha_no_meio_diz_que_parte_pode_ter_saido() {
        let down = AppError::service_unavailable("O agente caiu");
        assert_eq!(failure_text(&down, false), "O agente caiu");
        assert!(failure_text(&down, true).contains("pode já ter saído"));
        let changed = AppError::validation("A pasta mudou: gere a prévia de novo");
        assert_eq!(
            failure_text(&changed, true),
            "A pasta mudou: gere a prévia de novo"
        );
        let internal = AppError::Internal(anyhow::anyhow!("senha=x"));
        assert!(!failure_text(&internal, true).contains("senha"));
    }

    #[test]
    fn uma_limpeza_por_projeto() {
        let key = key_of("agent-1", "teste-unico");
        let first = Turn::acquire(&key).expect("primeira");
        assert!(Turn::acquire(&key).is_none());
        assert!(Turn::acquire(&key_of("agent-2", "teste-unico")).is_some());
        drop(first);
        assert!(Turn::acquire(&key).is_some());
    }

    #[tokio::test]
    async fn a_limpeza_descartada_no_meio_publica_a_falha() {
        let bus = EventBus::create();
        let mut started = run(PruneRunState::Running, Utc::now());
        started.project = "teste-descarte".into();
        let key = key_of("agent-1", "teste-descarte");
        let turn = Turn::acquire(&key).expect("livre");
        let job = Job::announce(bus.clone(), started, None, turn);
        drop(job);
        let last: ProjectPruneRunView =
            serde_json::from_value(bus.current_snapshots()[0].payload.clone()).unwrap();
        assert_eq!(last.state, PruneRunState::Failed);
        assert!(last.error.unwrap_or_default().contains("prévia de novo"));
        assert!(Turn::acquire(&key).is_some(), "o projeto ficou livre");
    }
}
