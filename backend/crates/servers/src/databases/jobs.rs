//! Andamento ao vivo de um backup ou de uma restauração de banco.
//!
//! Um dump grande leva minutos: a requisição devolve na hora (`202`) e o
//! andamento chega pelo barramento SSE como snapshot — `database_jobs:updated`,
//! uma chave por conexão e tipo. Quem abre a tela depois recebe o último estado
//! logo ao conectar (AGENTS §9), sem consultar nada por HTTP.
//!
//! A publicação é limitada a uma a cada [`PUBLISH_EVERY`]: o `COPY` de uma
//! tabela grande chama [`Progress::rows`] milhares de vezes por segundo.
//!
//! O cancelamento usa o mesmo caminho, ao contrário: [`request_cancel`] procura
//! a execução no snapshot — que existe em todo processo da central (ADR 025) —
//! e manda o pedido pelo barramento; o [`Job`] que a roda escuta e o atende.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use tokio_util::sync::DropGuard;
use ts_rs::TS;

use super::{DatabaseError, Progress};
use netmonitor_core::{
    events::EventBus,
    shared::{
        cancellation::{self, CancelSwitch, CancelWindow, Cancelled},
        errors::{AppError, AppResult},
        run_guard::RunGuard,
    },
};

pub const EVENT: &str = "database_jobs:updated";

/// O pedido de cancelamento, entre os processos da central.
const CANCEL_EVENT: &str = "database_jobs:cancel";

/// Chave única de snapshot SSE para uma conexão e tipo de job.
#[must_use]
pub fn snapshot_key(kind: DatabaseJobKind, connection_id: i64) -> String {
    format!(
        "{}:{connection_id}",
        match kind {
            DatabaseJobKind::Backup => "backup",
            DatabaseJobKind::Restore => "restore",
        }
    )
}

/// Remove do barramento SSE um snapshot finalizado (ex.: falha antiga de rede)
/// quando não há execução em andamento para aquela conexão.
pub fn forget_idle_snapshot(
    ctx: &loco_rs::app::AppContext,
    kind: DatabaseJobKind,
    connection_id: i64,
) {
    let scope = match kind {
        DatabaseJobKind::Backup => super::backups::BACKUP_SCOPE,
        DatabaseJobKind::Restore => super::backups::RESTORE_SCOPE,
    };
    if RunGuard::is_running(scope, connection_id) {
        return;
    }
    if let Ok(bus) = EventBus::from_context(ctx) {
        bus.forget_snapshots(&snapshot_key(kind, connection_id));
    }
}

const PUBLISH_EVERY: Duration = Duration::from_millis(750);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum DatabaseJobKind {
    Backup,
    Restore,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum DatabaseJobStatus {
    Running,
    Success,
    Failed,
    /// O operador cancelou: não é falha, e nada precisa de conserto.
    Cancelled,
}

/// O que a tela mostra de uma execução em curso ou recém-terminada.
///
/// Sem host, usuário ou senha: o barramento SSE chega a toda sessão aberta.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct DatabaseJobSnapshot {
    pub id: String,
    pub kind: DatabaseJobKind,
    #[ts(type = "number")]
    pub connection_id: i64,
    /// Banco em curso.
    pub database: Option<String>,
    pub stage: String,
    #[ts(type = "number")]
    pub rows: u64,
    #[ts(type = "number")]
    pub bytes: u64,
    pub databases_done: u32,
    pub databases_total: u32,
    pub status: DatabaseJobStatus,
    /// O que cancelar faria agora.
    pub cancel: CancelWindow,
    /// O cancelamento foi pedido e a execução está parando.
    pub cancelling: bool,
    pub message: Option<String>,
    pub started_at: String,
    pub finished_at: Option<String>,
}

/// Uma execução em andamento. Clonar compartilha o mesmo estado.
#[derive(Clone)]
pub struct Job {
    inner: Arc<Inner>,
}

struct JobState {
    snapshot: DatabaseJobSnapshot,
    last_publish: Option<Instant>,
    last_activity: Instant,
}

struct Inner {
    state: Mutex<JobState>,
    bus: Option<EventBus>,
    switch: CancelSwitch,
    /// Para de escutar os pedidos quando a execução sai de cena.
    listener: Mutex<Option<DropGuard>>,
}

impl Inner {
    fn publish(&self, snapshot: &DatabaseJobSnapshot) {
        let Some(bus) = &self.bus else {
            return;
        };
        let key = snapshot_key(snapshot.kind, snapshot.connection_id);
        bus.publish_snapshot(EVENT, key, serde_json::json!(snapshot));
    }
}

/// Uma execução que some sem dizer como terminou (pânico, rotina interrompida
/// porque este processo deixou de ser o líder) deixaria a tela "em andamento"
/// para sempre: o snapshot fica no barramento.
impl Drop for Inner {
    fn drop(&mut self) {
        let snapshot = {
            let state = self
                .state
                .get_mut()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if state.snapshot.status != DatabaseJobStatus::Running {
                return;
            }
            finish_snapshot(
                &mut state.snapshot,
                DatabaseJobStatus::Failed,
                "Interrompido antes de concluir".to_string(),
            );
            state.snapshot.clone()
        };
        self.publish(&snapshot);
    }
}

fn finish_snapshot(state: &mut DatabaseJobSnapshot, status: DatabaseJobStatus, message: String) {
    state.status = status;
    state.stage = match status {
        DatabaseJobStatus::Running => "Em andamento",
        DatabaseJobStatus::Success => "Concluído",
        DatabaseJobStatus::Failed => "Falhou",
        DatabaseJobStatus::Cancelled => "Cancelado",
    }
    .to_string();
    state.cancel = CancelWindow::Closed;
    state.cancelling = false;
    state.message = Some(message);
    state.finished_at = Some(Utc::now().to_rfc3339());
}

impl Job {
    /// Começa uma execução e já a publica.
    #[must_use]
    pub fn start(
        bus: Option<EventBus>,
        kind: DatabaseJobKind,
        connection_id: i64,
        databases_total: u32,
    ) -> Self {
        let job = Self {
            inner: Arc::new(Inner {
                state: Mutex::new(JobState {
                    snapshot: DatabaseJobSnapshot {
                        id: uuid::Uuid::new_v4().to_string(),
                        kind,
                        connection_id,
                        database: None,
                        stage: "Conectando".to_string(),
                        rows: 0,
                        bytes: 0,
                        databases_done: 0,
                        databases_total,
                        status: DatabaseJobStatus::Running,
                        cancel: CancelWindow::Clean,
                        cancelling: false,
                        message: None,
                        started_at: Utc::now().to_rfc3339(),
                        finished_at: None,
                    },
                    last_publish: None,
                    last_activity: Instant::now(),
                }),
                bus,
                switch: CancelSwitch::default(),
                listener: Mutex::new(None),
            }),
        };
        job.listen_for_cancel();
        job.update(|_| {}, true);
        job
    }

    /// Passa a atender os pedidos de cancelamento. Quem escuta não segura a
    /// execução viva: o fim dela é o que encerra a escuta.
    fn listen_for_cancel(&self) {
        let Some(bus) = &self.inner.bus else {
            return;
        };
        let job = Arc::downgrade(&self.inner);
        let guard = cancellation::listen(
            bus,
            CANCEL_EVENT,
            self.snapshot().id,
            self.inner.switch.clone(),
            move |cancelled| {
                if let Some(inner) = job.upgrade() {
                    Self { inner }.update(|state| state.cancelling |= cancelled, true);
                }
            },
        );
        *self
            .inner
            .listener
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = guard;
    }

    /// O interruptor desta execução.
    #[must_use]
    pub fn switch(&self) -> &CancelSwitch {
        &self.inner.switch
    }

    /// "Cancelado por Ana", quando alguém cancelou.
    #[must_use]
    pub fn cancelled_note(&self) -> Option<String> {
        self.inner
            .switch
            .requested_by()
            .map(|by| format!("Cancelado por {by}"))
    }

    /// Não aceita mais cancelamento: o que vem a seguir precisa ir até o fim.
    pub fn close_cancel(&self) {
        self.inner.switch.close();
        self.update(|state| state.cancel = CancelWindow::Closed, true);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, JobState> {
        self.inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    #[must_use]
    pub fn snapshot(&self) -> DatabaseJobSnapshot {
        self.lock().snapshot.clone()
    }

    /// Muda o estado e, quando é hora, o publica — com a trava na mão: solta,
    /// um "cancelando" atrasado sairia depois do estado final e ficaria na
    /// tela. O que chega depois do fim é ignorado.
    fn update(&self, change: impl FnOnce(&mut DatabaseJobSnapshot), force: bool) {
        let mut guard = self.lock();
        if guard.snapshot.status != DatabaseJobStatus::Running {
            return;
        }
        change(&mut guard.snapshot);
        guard.last_activity = Instant::now();
        if force
            || guard
                .last_publish
                .is_none_or(|at| at.elapsed() >= PUBLISH_EVERY)
        {
            guard.last_publish = Some(Instant::now());
            self.inner.publish(&guard.snapshot);
        }
    }

    /// Há quanto tempo nada avança.
    #[must_use]
    pub fn idle_for(&self, now: Instant) -> Duration {
        now.saturating_duration_since(self.lock().last_activity)
    }

    /// Passou para o banco `database`; zera os contadores do anterior.
    pub fn begin_database(&self, database: &str) {
        self.update(
            |state| {
                state.database = Some(database.to_string());
                state.stage = "Conectando".to_string();
                state.rows = 0;
                state.bytes = 0;
            },
            true,
        );
    }

    /// Zera contadores de linhas/bytes do banco atual antes de uma nova
    /// tentativa (ex.: queda do canal do agente durante dump).
    pub fn reset_database_progress(&self) {
        self.update(
            |state| {
                state.rows = 0;
                state.bytes = 0;
            },
            true,
        );
    }

    pub fn database_done(&self) {
        self.update(|state| state.databases_done += 1, true);
    }

    /// Começa a contagem dos bancos. Uma nova passada (o contêiner foi
    /// reencontrado) recomeça do zero, em vez de mostrar "2 de 1".
    pub fn total(&self, databases_total: u32) {
        self.update(
            |state| {
                state.databases_done = 0;
                state.databases_total = databases_total;
            },
            true,
        );
    }

    /// Etapa de alto nível da execução ("Enviando ao armazenamento"): publica
    /// na hora, porque o passo seguinte pode demorar sem nenhum outro aviso.
    pub fn milestone(&self, label: &str) {
        self.update(|state| label.clone_into(&mut state.stage), true);
    }

    /// Fim, com a mensagem que a tela mostra.
    pub fn finish(&self, ok: bool, message: impl Into<String>) {
        let status = if ok {
            DatabaseJobStatus::Success
        } else {
            DatabaseJobStatus::Failed
        };
        self.end(status, message.into());
    }

    /// Fim pelo cancelamento.
    pub fn finish_cancelled(&self, message: impl Into<String>) {
        self.end(DatabaseJobStatus::Cancelled, message.into());
    }

    fn end(&self, status: DatabaseJobStatus, message: String) {
        self.inner.switch.close();
        self.update(|state| finish_snapshot(state, status, message), true);
    }
}

/// Encerra na tela as execuções que o processo anterior deixou "em andamento"
/// ao morrer: o snapshot dele fica no barramento dos outros processos.
pub async fn settle_orphans(bus: &EventBus, wait: Duration) -> usize {
    let silent = cancellation::silent_runs(
        bus,
        EVENT,
        CANCEL_EVENT,
        |job| {
            serde_json::from_value::<DatabaseJobSnapshot>(job.clone())
                .ok()
                .filter(|job| job.status == DatabaseJobStatus::Running)
                .map(|job| job.id)
        },
        wait,
    )
    .await;
    let mut settled = 0;
    for job in silent {
        let Ok(mut job) = serde_json::from_value::<DatabaseJobSnapshot>(job) else {
            continue;
        };
        finish_snapshot(
            &mut job,
            DatabaseJobStatus::Failed,
            "Interrompido: o servidor que fazia a operação parou".to_string(),
        );
        let key = snapshot_key(job.kind, job.connection_id);
        bus.publish_snapshot(EVENT, key, serde_json::json!(job));
        settled += 1;
    }
    settled
}

/// O que [`request_cancel`] encontrou.
#[derive(Debug)]
pub struct CancelReply {
    pub snapshot: DatabaseJobSnapshot,
    /// O pedido foi mandado agora. `false` quando a execução já tinha acabado
    /// ou já estava parando.
    pub sent: bool,
}

/// Pede o cancelamento de uma execução, rode ela neste processo ou noutro.
///
/// Pedir de novo, ou depois do fim, não é erro: volta o estado atual.
///
/// # Errors
///
/// `404` sem essa execução (outra a substituiu, ou o servidor reiniciou);
/// `409` quando interromper agora deixaria o banco pior, ou quando cancelar já
/// não significa o que `window` — o que a tela mostrou — dizia.
pub fn request_cancel(
    ctx: &loco_rs::app::AppContext,
    id: &str,
    by: &str,
    window: CancelWindow,
) -> AppResult<CancelReply> {
    let bus = EventBus::from_context(ctx)?;
    let snapshot = bus
        .current_snapshots()
        .into_iter()
        .filter(|event| event.event_type == EVENT)
        .filter_map(|event| serde_json::from_value::<DatabaseJobSnapshot>(event.payload).ok())
        .find(|snapshot| snapshot.id == id)
        .ok_or_else(|| AppError::not_found("Esta operação não está mais em andamento"))?;
    if snapshot.status != DatabaseJobStatus::Running || snapshot.cancelling {
        return Ok(CancelReply {
            snapshot,
            sent: false,
        });
    }
    if snapshot.cancel == CancelWindow::Closed {
        return Err(AppError::conflict(
            "A operação está na etapa final, e interromper agora poderia deixar o banco \
             incompleto. Aguarde terminar",
        ));
    }
    if snapshot.cancel != window {
        return Err(AppError::conflict(
            "A operação avançou enquanto você confirmava, e cancelar agora tem outro efeito. \
             Leia o aviso de novo e confirme",
        ));
    }
    cancellation::send(&bus, CANCEL_EVENT, id, by, window);
    Ok(CancelReply {
        snapshot,
        sent: true,
    })
}

impl Progress for Job {
    /// Etapa de baixo nível (tabela, comando do script): respeita
    /// [`PUBLISH_EVERY`] — a restauração chama isto a cada DDL/`COPY`, e
    /// publicar cada troca de rótulo inundaria o SSE. As etapas de alto nível
    /// vão por [`Job::milestone`].
    fn stage(&self, label: &str) {
        self.update(
            |state| {
                if state.stage != label {
                    label.clone_into(&mut state.stage);
                }
            },
            false,
        );
    }

    fn rows(&self, count: u64) {
        self.update(|state| state.rows += count, false);
    }

    fn bytes(&self, total: u64) {
        self.update(|state| state.bytes = total, false);
    }

    fn cancel_switch(&self) -> Option<&CancelSwitch> {
        Some(&self.inner.switch)
    }

    fn enter(&self, window: CancelWindow) -> Result<(), DatabaseError> {
        self.inner
            .switch
            .enter(window)
            .map_err(|Cancelled| DatabaseError::Cancelled)?;
        self.update(|state| state.cancel = window, true);
        Ok(())
    }
}

/// O mesmo andamento, para o trabalho que o cancelamento não interrompe:
/// devolver o conteúdo anterior é justamente o que cancelar pede.
pub struct Unstoppable<'a>(pub &'a Job);

impl Progress for Unstoppable<'_> {
    fn stage(&self, label: &str) {
        self.0.stage(label);
    }

    fn rows(&self, count: u64) {
        self.0.rows(count);
    }

    fn bytes(&self, total: u64) {
        self.0.bytes(total);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acumula_linhas_e_zera_ao_trocar_de_banco() {
        let job = Job::start(None, DatabaseJobKind::Backup, 1, 2);
        job.begin_database("vendas");
        job.rows(10);
        job.rows(5);
        job.bytes(1024);
        assert_eq!(job.snapshot().rows, 15);
        job.reset_database_progress();
        assert_eq!(job.snapshot().rows, 0);
        assert_eq!(job.snapshot().bytes, 0);
        job.rows(7);
        assert_eq!(job.snapshot().rows, 7);
        job.database_done();
        job.begin_database("estoque");
        let snapshot = job.snapshot();
        assert_eq!(snapshot.rows, 0);
        assert_eq!(snapshot.databases_done, 1);
        assert_eq!(snapshot.database.as_deref(), Some("estoque"));
        // A segunda passada, depois de reencontrar o contêiner.
        job.database_done();
        job.total(2);
        assert_eq!(job.snapshot().databases_done, 0);
    }

    /// Esvazia o receptor e devolve quantas publicações do job chegaram.
    fn drain(
        rx: &mut tokio::sync::broadcast::Receiver<netmonitor_core::events::DomainEvent>,
    ) -> usize {
        let mut count = 0;
        while let Ok(event) = rx.try_recv() {
            if event.event_type == EVENT {
                count += 1;
            }
        }
        count
    }

    #[test]
    fn trocar_de_etapa_respeita_o_intervalo_e_o_marco_publica_na_hora() {
        let bus = EventBus::create();
        let mut rx = bus.subscribe();
        let job = Job::start(Some(bus.clone()), DatabaseJobKind::Restore, 9, 1);
        job.begin_database("vendas");
        drain(&mut rx);
        for n in 0..500 {
            job.stage(&format!("CREATE TABLE t{n}"));
        }
        assert_eq!(
            drain(&mut rx),
            0,
            "etapa de baixo nível não fura o intervalo"
        );
        assert_eq!(job.snapshot().stage, "CREATE TABLE t499");
        job.milestone("Enviando ao armazenamento");
        assert_eq!(drain(&mut rx), 1);
        job.finish(true, "ok");
        assert_eq!(drain(&mut rx), 1);
    }

    /// Pânico ou troca de líder no meio: a tela não fica "em andamento".
    #[test]
    fn execucao_abandonada_sai_como_falha_no_barramento() {
        let bus = EventBus::create();
        let mut rx = bus.subscribe();
        let job = Job::start(Some(bus.clone()), DatabaseJobKind::Backup, 12, 1);
        drop(job.clone());
        drain(&mut rx);
        drop(job);
        let event = rx.try_recv().expect("o fim é publicado");
        assert!(serde_json::to_string(&event)
            .unwrap()
            .contains("\"failed\""));

        let job = Job::start(Some(bus.clone()), DatabaseJobKind::Backup, 12, 1);
        job.finish(true, "ok");
        drain(&mut rx);
        drop(job);
        assert_eq!(drain(&mut rx), 0, "quem terminou não é republicado");
    }

    /// O pedido chega pelo barramento, a tela vê "cancelando" e o fim não é
    /// falha. A janela fechada recusa.
    #[tokio::test]
    async fn cancelar_marca_a_execucao_e_termina_sem_falha() {
        let bus = EventBus::create();
        let job = Job::start(Some(bus.clone()), DatabaseJobKind::Backup, 21, 1);
        let id = job.snapshot().id;
        for id in ["outra-execucao", &id] {
            cancellation::send(&bus, CANCEL_EVENT, id, "Ana", CancelWindow::Clean);
        }
        tokio::time::timeout(Duration::from_secs(5), job.switch().token().cancelled())
            .await
            .expect("o pedido chega");
        tokio::time::sleep(Duration::from_millis(20)).await;
        let running = job.snapshot();
        assert!(running.cancelling);
        assert_eq!(running.status, DatabaseJobStatus::Running);
        assert!(matches!(
            job.enter(CancelWindow::PutsBack),
            Err(DatabaseError::Cancelled)
        ));
        job.finish_cancelled(job.cancelled_note().unwrap());
        let ended = job.snapshot();
        assert_eq!(ended.status, DatabaseJobStatus::Cancelled);
        assert!(!ended.cancelling);
        assert_eq!(ended.message.as_deref(), Some("Cancelado por Ana"));

        let job = Job::start(Some(bus.clone()), DatabaseJobKind::Restore, 22, 1);
        job.enter(CancelWindow::Closed).unwrap();
        assert_eq!(job.snapshot().cancel, CancelWindow::Closed);
        assert!(!job.switch().request("Ana", CancelWindow::Closed));
    }

    #[test]
    fn nada_muda_depois_do_fim() {
        let bus = EventBus::create();
        let job = Job::start(Some(bus.clone()), DatabaseJobKind::Backup, 23, 1);
        job.finish_cancelled("Cancelado por Ana");
        let mut rx = bus.subscribe();
        job.update(|state| state.cancelling = true, true);
        job.milestone("atrasado");
        assert_eq!(drain(&mut rx), 0);
        assert!(!job.snapshot().cancelling);
        assert_eq!(job.snapshot().status, DatabaseJobStatus::Cancelled);
    }

    #[tokio::test]
    async fn a_execucao_de_um_processo_morto_termina_na_tela_e_a_viva_segue() {
        let bus = EventBus::create();
        let alive = Job::start(Some(bus.clone()), DatabaseJobKind::Backup, 24, 1);
        let mut dead = alive.snapshot();
        dead.id = "morta".into();
        dead.connection_id = 25;
        let key = snapshot_key(dead.kind, 25);
        bus.publish_snapshot(EVENT, key, serde_json::json!(dead));

        assert_eq!(settle_orphans(&bus, Duration::from_millis(30)).await, 1);
        let status = |connection: i64| {
            bus.current_snapshots()
                .into_iter()
                .find(|event| event.payload["connectionId"] == connection)
                .map(|event| event.payload["status"].clone())
        };
        assert_eq!(status(24), Some("running".into()));
        assert_eq!(status(25), Some("failed".into()));
    }

    #[test]
    fn o_fim_registra_status_e_instante() {
        let job = Job::start(None, DatabaseJobKind::Restore, 3, 1);
        job.finish(false, "senha errada");
        let snapshot = job.snapshot();
        assert_eq!(snapshot.status, DatabaseJobStatus::Failed);
        assert_eq!(snapshot.message.as_deref(), Some("senha errada"));
        assert!(snapshot.finished_at.is_some());
    }
}
