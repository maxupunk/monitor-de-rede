//! Coordenação da coleta FDB em segundo plano e resolução global com debounce.
//!
//! Separa três preocupações (SRP):
//! - [`FdbAttemptCooldown`]: controla o intervalo mínimo de 5 minutos entre
//!   **tentativas** de coleta por `(device_id, source_kind)` — aplicando-se a
//!   sucesso, retorno vazio e erro para nunca abrir SSH ou walk FDB em todo
//!   poll SNMP;
//! - Controle de concorrência (`Semaphore`) e deduplicação por dispositivo em
//!   voo (`in_flight`), impedindo coletas simultâneas duplicadas no mesmo host;
//! - Worker único com **debounce** (`FdbCoordinator`) que agrupa múltiplos
//!   polls próximos em uma única resolução global serializada.

use std::{
    collections::{HashMap, HashSet},
    future::Future,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, OnceLock, PoisonError,
    },
    time::Duration as StdDuration,
};

use chrono::{DateTime, Duration, Utc};
use loco_rs::{app::AppContext, environment::Environment};
use netmonitor_core::{events::EventBus, memory::IdKeyedMemory, shared::errors::AppResult};
use tokio::sync::{Notify, Semaphore};
use tokio_util::sync::CancellationToken;

use super::{
    store::{resolve_and_persist_fdb_links, FdbPersistOutcome},
    FdbSourceKind,
};

/// Intervalo mínimo entre tentativas automáticas de coleta FDB (SNMP ou SSH)
/// para o mesmo `(device_id, source_kind)`, independentemente de sucesso,
/// retorno vazio ou erro.
pub const FDB_ATTEMPT_COOLDOWN: Duration = Duration::minutes(5);

/// Janela padrão de debounce para agrupar múltiplos polls antes da resolução global.
pub const DEFAULT_DEBOUNCE: StdDuration = StdDuration::from_secs(2);

/// Backoff inicial quando a resolução global em segundo plano falha (dobra até
/// [`MAX_RETRY_BACKOFF`] e reseta ao primeiro sucesso).
pub const DEFAULT_INITIAL_RETRY_BACKOFF: StdDuration = StdDuration::from_secs(5);

/// Teto de backoff entre retentativas consecutivas após falha na resolução global.
pub const MAX_RETRY_BACKOFF: StdDuration = StdDuration::from_secs(300);

/// Limite de coletas FDB em segundo plano rodando simultaneamente.
pub const MAX_CONCURRENT_FDB_COLLECTIONS: usize = 4;

/// No máximo uma resolução por este intervalo quando os retratos só se
/// confirmam (sem mudança): mantém o `last_seen_at` dos enlaces válidos.
pub const CONFIRMING_RESOLVE_EVERY: StdDuration = StdDuration::from_secs(15 * 60);

/// Limiar para expurgo preguiçoso de entradas vencidas no mapa de cooldown.
const COOLDOWN_SWEEP_THRESHOLD: usize = 2_048;

/// Mapa `(device_id, source_kind) -> instante da última tentativa`.
type AttemptMap = HashMap<(i64, FdbSourceKind), DateTime<Utc>>;

/// Rastreamento em memória de tentativas de coleta FDB por `(device_id, source_kind)`.
#[derive(Clone, Default)]
pub struct FdbAttemptCooldown {
    attempts: Arc<Mutex<AttemptMap>>,
}

impl FdbAttemptCooldown {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Verifica se alguma fonte em `sources` ainda está em cooldown para `device_id`.
    #[must_use]
    pub fn is_in_cooldown(
        &self,
        device_id: i64,
        sources: &[FdbSourceKind],
        now: DateTime<Utc>,
        cooldown: Duration,
    ) -> bool {
        if sources.is_empty() {
            return false;
        }
        let guard = self.attempts.lock().unwrap_or_else(PoisonError::into_inner);
        sources.iter().any(|&kind| {
            guard
                .get(&(device_id, kind))
                .is_some_and(|last| now.signed_duration_since(*last) < cooldown)
        })
    }

    /// Tenta reservar uma tentativa para `(device_id, sources)` em `now`.
    ///
    /// Devolve `true` (e registra imediatamente `now` para todas as fontes) se
    /// nenhuma fonte estiver em cooldown; devolve `false` se o dispositivo ainda
    /// estiver na janela de cooldown (seja por tentativa anterior bem-sucedida,
    /// vazia ou com falha).
    #[must_use]
    pub fn try_claim(
        &self,
        device_id: i64,
        sources: &[FdbSourceKind],
        now: DateTime<Utc>,
        cooldown: Duration,
    ) -> bool {
        if sources.is_empty() {
            return false;
        }
        let mut guard = self.attempts.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.len() > COOLDOWN_SWEEP_THRESHOLD {
            let cutoff = now - cooldown;
            guard.retain(|_, last| *last >= cutoff);
        }
        let blocked = sources.iter().any(|&kind| {
            guard
                .get(&(device_id, kind))
                .is_some_and(|last| now.signed_duration_since(*last) < cooldown)
        });
        if blocked {
            return false;
        }
        for &kind in sources {
            guard.insert((device_id, kind), now);
        }
        true
    }

    /// Registra explicitamente uma tentativa em `now` para todas as `sources`.
    pub fn record_attempt(&self, device_id: i64, sources: &[FdbSourceKind], now: DateTime<Utc>) {
        let mut guard = self.attempts.lock().unwrap_or_else(PoisonError::into_inner);
        for &kind in sources {
            guard.insert((device_id, kind), now);
        }
    }

    /// Limpa o histórico em memória (uso em testes `#[serial]` / `truncate`).
    pub fn clear(&self) {
        self.attempts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }
}

/// Guarda RAII que libera `device_id` do conjunto de coletas em voo ao sair de escopo.
pub struct DeviceCollectionGuard {
    device_id: i64,
    in_flight: Arc<Mutex<HashSet<i64>>>,
}

impl Drop for DeviceCollectionGuard {
    fn drop(&mut self) {
        self.in_flight
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.device_id);
    }
}

/// Coordenador único por processo (instalado em `AppContext.shared_store`):
/// gerencia cooldown de tentativas, dedup/semáforo de coletas em fundo e
/// worker único de resolução global FDB com debounce e retentativa com backoff.
#[derive(Clone)]
pub struct FdbCoordinator {
    cooldown: FdbAttemptCooldown,
    collection_semaphore: Arc<Semaphore>,
    in_flight: Arc<Mutex<HashSet<i64>>>,
    notify: Arc<Notify>,
    dirty: Arc<AtomicBool>,
    worker_started: Arc<AtomicBool>,
    background_worker_active: Arc<AtomicBool>,
    /// Quando a última resolução "de confirmação" foi pedida.
    last_confirming_resolve: Arc<Mutex<Option<std::time::Instant>>>,
    debounce: StdDuration,
    initial_retry_backoff: StdDuration,
    max_retry_backoff: StdDuration,
    cancel: CancellationToken,
}

impl Default for FdbCoordinator {
    fn default() -> Self {
        Self::new()
    }
}

fn fallback_coordinator() -> &'static FdbCoordinator {
    static FALLBACK: OnceLock<FdbCoordinator> = OnceLock::new();
    FALLBACK.get_or_init(FdbCoordinator::new)
}

/// Publica `topology:updated` no barramento SSE global após mudança material no grafo.
pub(super) async fn publish_topology_updated(ctx: &AppContext) {
    if let Ok(bus) = EventBus::from_context(ctx) {
        if let Err(error) = bus
            .publish(&ctx.db, "topology:updated", serde_json::json!({}))
            .await
        {
            tracing::warn!(
                %error,
                "falha ao publicar topology:updated após resolução FDB"
            );
        }
    }
}

/// Limpa o estado em memória do coordenador de fallback (e do contexto, se
/// passado) entre testes `#[serial]`.
pub fn clear_for_tests() {
    let coord = fallback_coordinator();
    coord.clear_state();
}

impl FdbCoordinator {
    #[must_use]
    pub fn new() -> Self {
        Self::with_timings(
            DEFAULT_DEBOUNCE,
            DEFAULT_INITIAL_RETRY_BACKOFF,
            MAX_RETRY_BACKOFF,
        )
    }

    #[must_use]
    pub fn with_debounce(debounce: StdDuration) -> Self {
        Self::with_timings(debounce, DEFAULT_INITIAL_RETRY_BACKOFF, MAX_RETRY_BACKOFF)
    }

    #[must_use]
    pub fn with_timings(
        debounce: StdDuration,
        initial_retry_backoff: StdDuration,
        max_retry_backoff: StdDuration,
    ) -> Self {
        Self {
            cooldown: FdbAttemptCooldown::new(),
            collection_semaphore: Arc::new(Semaphore::new(MAX_CONCURRENT_FDB_COLLECTIONS)),
            in_flight: Arc::new(Mutex::new(HashSet::new())),
            notify: Arc::new(Notify::new()),
            dirty: Arc::new(AtomicBool::new(false)),
            worker_started: Arc::new(AtomicBool::new(false)),
            background_worker_active: Arc::new(AtomicBool::new(false)),
            last_confirming_resolve: Arc::new(Mutex::new(None)),
            debounce,
            initial_retry_backoff,
            max_retry_backoff: max_retry_backoff.max(initial_retry_backoff),
            cancel: CancellationToken::new(),
        }
    }

    /// Instala uma instância nova no `shared_store` do contexto.
    ///
    /// Nasce com `background_worker_active = false`: somente processos de longa
    /// duração (servidor HTTP / `scheduler_loop`) ligam o worker em segundo
    /// plano via [`Self::start_background_worker`]. Processos de vida curta
    /// (ex.: `backend-cli task scheduler_run`) drenam de forma síncrona via
    /// [`Self::flush`].
    pub fn install(ctx: &AppContext) -> Self {
        let coordinator = Self::new();
        ctx.shared_store.insert(coordinator.clone());
        coordinator
    }

    /// Obtém o coordenador instalado no `shared_store` (ou fallback em testes
    /// unitários sem `process_deps::install`).
    #[must_use]
    pub fn from_context(ctx: &AppContext) -> Self {
        ctx.shared_store
            .get::<Self>()
            .unwrap_or_else(|| fallback_coordinator().clone())
    }

    #[must_use]
    pub fn cooldown(&self) -> &FdbAttemptCooldown {
        &self.cooldown
    }

    #[must_use]
    pub fn collection_semaphore(&self) -> Arc<Semaphore> {
        self.collection_semaphore.clone()
    }

    /// Indica se o worker em segundo plano de longa duração está ativo neste processo.
    #[must_use]
    pub fn is_background_worker_active(&self) -> bool {
        self.background_worker_active.load(Ordering::Acquire)
    }

    /// Indica se há resolução FDB pendente aguardando execução.
    #[must_use]
    pub fn has_pending_resolve(&self) -> bool {
        self.dirty.load(Ordering::Acquire)
    }

    /// Impede duas coletas FDB em segundo plano simultâneas para o mesmo `device_id`.
    #[must_use]
    pub fn try_acquire_device(&self, device_id: i64) -> Option<DeviceCollectionGuard> {
        let mut guard = self
            .in_flight
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.insert(device_id).then(|| DeviceCollectionGuard {
            device_id,
            in_flight: self.in_flight.clone(),
        })
    }

    /// Limpa cooldown, pendência e estado em voo desta instância (uso em `App::truncate` / testes).
    pub fn clear_state(&self) {
        self.cooldown.clear();
        self.dirty.store(false, Ordering::Release);
        self.in_flight
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }

    /// Apenas sinaliza que há observações FDB novas aguardando resolução.
    pub fn signal_resolve(&self) {
        self.dirty.store(true, Ordering::Release);
        self.notify.notify_one();
    }

    /// Inicia o worker único de resolução global em segundo plano para processos
    /// de longa duração (servidor HTTP ou `scheduler_loop`, fora de
    /// `Environment::Test`). Idempotente: chamadas repetidas são no-op.
    pub fn start_background_worker(&self, ctx: &AppContext) {
        if ctx.environment == Environment::Test {
            return;
        }
        if self
            .worker_started
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            let worker_ctx = ctx.clone();
            drop(self.spawn_worker_with(move || {
                let run_ctx = worker_ctx.clone();
                async move {
                    let outcome = resolve_and_persist_fdb_links(&run_ctx.db, Utc::now()).await?;
                    if outcome.changed() {
                        publish_topology_updated(&run_ctx).await;
                    }
                    Ok::<(), netmonitor_core::shared::errors::AppError>(())
                }
            }));
        }
    }

    /// Sinaliza a necessidade de recalcular a topologia FDB ao worker de longa
    /// duração (quando ativo). Em processos de vida curta sem worker ativo,
    /// apenas marca `dirty = true` para drenagem via [`Self::flush`].
    /// Retrato coletado de novo **sem mudança**: pede uma resolução no máximo a
    /// cada [`CONFIRMING_RESOLVE_EVERY`]. É ela que avança o `last_seen_at` dos
    /// enlaces que continuam valendo — sem isso, numa rede estável a carência
    /// de ausência seria medida desde a última mudança, não desde a última vez
    /// que o enlace foi visto.
    ///
    /// Devolve se pediu: sem worker em segundo plano (CLI de vida curta),
    /// quem chamou drena com [`Self::flush`].
    pub fn request_confirming_resolve(&self, ctx: &AppContext) -> bool {
        let due = self.take_confirming_slot(std::time::Instant::now());
        if due {
            self.request_resolve(ctx);
        }
        due
    }

    /// Já passou [`CONFIRMING_RESOLVE_EVERY`] desde a última confirmação? Se
    /// sim, reserva a vez (as coletas concorrentes não pedem em dobro).
    fn take_confirming_slot(&self, now: std::time::Instant) -> bool {
        let mut last = self
            .last_confirming_resolve
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let due = last.is_none_or(|at: std::time::Instant| {
            now.saturating_duration_since(at) >= CONFIRMING_RESOLVE_EVERY
        });
        if due {
            *last = Some(now);
        }
        due
    }

    pub fn request_resolve(&self, ctx: &AppContext) {
        self.signal_resolve();
        if self.is_background_worker_active() {
            // Garante que o worker exista caso `background_worker_active` esteja ligado.
            self.start_background_worker(ctx);
        }
    }

    /// Drena imediatamente qualquer resolução FDB pendente (`dirty == true`) no
    /// contexto atual, publicando `topology:updated` no SSE se o grafo mudou.
    ///
    /// Se a resolução falhar, remarca `dirty = true` antes de propagar o erro.
    ///
    /// # Errors
    ///
    /// Propaga erro do banco caso a resolução/persistência falhe.
    pub async fn flush(&self, ctx: &AppContext) -> AppResult<Option<FdbPersistOutcome>> {
        self.flush_with(|| async move {
            let outcome = resolve_and_persist_fdb_links(&ctx.db, Utc::now()).await?;
            if outcome.changed() {
                publish_topology_updated(ctx).await;
            }
            Ok(outcome)
        })
        .await
    }

    /// Versão genérica de [`Self::flush`] com executor injetável para testes unitários.
    ///
    /// # Errors
    ///
    /// Propaga o erro retornado por `runner` (mantendo `dirty = true`).
    pub async fn flush_with<F, Fut, T, E>(&self, runner: F) -> Result<Option<T>, E>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<T, E>>,
    {
        if !self.dirty.swap(false, Ordering::AcqRel) {
            return Ok(None);
        }
        match runner().await {
            Ok(value) => Ok(Some(value)),
            Err(error) => {
                self.dirty.store(true, Ordering::Release);
                Err(error)
            }
        }
    }

    /// Sobe o loop do worker único com debounce e retentativa automática com
    /// backoff exponencial em caso de `Err`. Usado em produção e diretamente
    /// testável em unidade.
    pub fn spawn_worker_with<F, Fut, E>(&self, mut runner: F) -> tokio::task::JoinHandle<()>
    where
        F: FnMut() -> Fut + Send + 'static,
        Fut: Future<Output = Result<(), E>> + Send,
        E: std::fmt::Display + Send,
    {
        let notify = self.notify.clone();
        let dirty = self.dirty.clone();
        let debounce = self.debounce;
        let initial_backoff = self.initial_retry_backoff;
        let max_backoff = self.max_retry_backoff.max(initial_backoff);
        let cancel = self.cancel.clone();
        let background_worker_active = self.background_worker_active.clone();
        background_worker_active.store(true, Ordering::Release);
        tokio::spawn(async move {
            let mut retry_backoff = initial_backoff;
            let mut pending_retry = false;
            loop {
                if !pending_retry && !dirty.load(Ordering::Acquire) {
                    tokio::select! {
                        () = cancel.cancelled() => break,
                        () = notify.notified() => {}
                    }
                    if !dirty.load(Ordering::Acquire) {
                        continue;
                    }
                }
                if !pending_retry {
                    tokio::select! {
                        () = cancel.cancelled() => break,
                        () = tokio::time::sleep(debounce) => {}
                    }
                }
                // Sinais que chegaram durante o debounce entram nesta rodada;
                // sinais que chegarem após o início de `runner()` disparam uma nova.
                dirty.store(false, Ordering::Release);
                pending_retry = false;
                match runner().await {
                    Ok(()) => {
                        retry_backoff = initial_backoff;
                    }
                    Err(error) => {
                        tracing::warn!(
                            %error,
                            retry_in_ms = retry_backoff.as_millis(),
                            "falha na resolução global de topologia MAC/FDB em segundo plano; reagendando"
                        );
                        dirty.store(true, Ordering::Release);
                        let wait = retry_backoff;
                        retry_backoff = retry_backoff
                            .checked_mul(2)
                            .map_or(max_backoff, |next| next.min(max_backoff));
                        pending_retry = true;
                        tokio::select! {
                            () = cancel.cancelled() => break,
                            () = tokio::time::sleep(wait) => {}
                        }
                    }
                }
            }
            background_worker_active.store(false, Ordering::Release);
        })
    }

    /// Encerra o worker em segundo plano.
    pub fn shutdown(&self) {
        self.cancel.cancel();
    }
}

/// O cooldown de tentativas é por id de dispositivo: quando os ids do banco
/// deixam de valer (ADR 028), o dispositivo restaurado não herda a espera do
/// de antes. O conjunto em voo não entra — ele protege a coleta que está
/// rodando agora contra uma segunda simultânea, e se esvazia sozinho.
impl IdKeyedMemory for FdbCoordinator {
    fn name(&self) -> &'static str {
        "coleta FDB"
    }

    fn reset(&self) {
        self.cooldown.clear();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use super::*;

    #[test]
    fn confirmacao_sem_mudanca_pede_no_maximo_uma_resolucao_por_intervalo() {
        let coordinator = FdbCoordinator::new();
        let t0 = std::time::Instant::now();
        assert!(coordinator.take_confirming_slot(t0), "a primeira vale");
        assert!(
            !coordinator.take_confirming_slot(t0 + StdDuration::from_secs(60)),
            "dentro do intervalo não repete"
        );
        assert!(coordinator.take_confirming_slot(t0 + CONFIRMING_RESOLVE_EVERY));
    }

    #[test]
    fn cooldown_registra_tentativa_e_bloqueia_por_5_minutos_independente_do_resultado() {
        let tracker = FdbAttemptCooldown::new();
        let t0 = Utc::now();
        let ssh = &[FdbSourceKind::OpenwrtSsh];
        let snmp = &[FdbSourceKind::SnmpBridge, FdbSourceKind::SnmpQbridge];

        // 1ª tentativa é liberada e imediatamente marcada (cobre sucesso, vazio ou falha).
        assert!(tracker.try_claim(10, ssh, t0, FDB_ATTEMPT_COOLDOWN));
        assert!(tracker.is_in_cooldown(10, ssh, t0 + Duration::seconds(1), FDB_ATTEMPT_COOLDOWN));
        // Nova tentativa dentro de 5 min é bloqueada.
        assert!(!tracker.try_claim(10, ssh, t0 + Duration::minutes(4), FDB_ATTEMPT_COOLDOWN));
        // Outra fonte (SNMP) no mesmo dispositivo ou outro dispositivo não é afetada.
        assert!(tracker.try_claim(10, snmp, t0 + Duration::seconds(10), FDB_ATTEMPT_COOLDOWN));
        assert!(tracker.try_claim(11, ssh, t0 + Duration::seconds(10), FDB_ATTEMPT_COOLDOWN));
        // Após 5 min completos, libera novamente.
        assert!(tracker.try_claim(10, ssh, t0 + Duration::minutes(5), FDB_ATTEMPT_COOLDOWN));
    }

    #[test]
    fn dedup_por_dispositivo_impede_coletas_simultaneas_e_libera_no_drop() {
        let coord = FdbCoordinator::new();
        let guard = coord.try_acquire_device(42);
        assert!(guard.is_some());
        assert!(coord.try_acquire_device(42).is_none());
        assert!(coord.try_acquire_device(43).is_some());
        drop(guard);
        assert!(coord.try_acquire_device(42).is_some());
    }

    #[tokio::test]
    async fn worker_com_debounce_agrupa_multiplos_sinais_em_uma_unica_resolucao() {
        let coord = FdbCoordinator::with_debounce(StdDuration::from_millis(60));
        let runs = Arc::new(AtomicUsize::new(0));
        let first_started = Arc::new(Notify::new());
        let release_first = Arc::new(Notify::new());

        let runs_c = runs.clone();
        let first_started_c = first_started.clone();
        let release_first_c = release_first.clone();
        let handle = coord.spawn_worker_with(move || {
            let runs = runs_c.clone();
            let first_started = first_started_c.clone();
            let release_first = release_first_c.clone();
            async move {
                let n = runs.fetch_add(1, Ordering::SeqCst) + 1;
                if n == 1 {
                    first_started.notify_one();
                    release_first.notified().await;
                }
                Ok::<(), &'static str>(())
            }
        });
        assert!(coord.is_background_worker_active());

        // 10 polls seguidos dentro da janela de debounce -> apenas 1 execução!
        for _ in 0..10 {
            coord.signal_resolve();
        }
        tokio::time::timeout(StdDuration::from_secs(2), first_started.notified())
            .await
            .expect("primeira rodada iniciou");
        assert_eq!(runs.load(Ordering::SeqCst), 1);

        // Um novo sinal que chega ENQUANTO a 1ª rodada está rodando dispara exatamente a 2ª rodada.
        coord.signal_resolve();
        release_first.notify_one();

        tokio::time::timeout(StdDuration::from_secs(2), async {
            while runs.load(Ordering::SeqCst) < 2 {
                tokio::time::sleep(StdDuration::from_millis(10)).await;
            }
        })
        .await
        .expect("segunda rodada rodou após sinal durante execução");

        // Aguarda mais uma janela para provar que não há 3ª rodada espúria.
        tokio::time::sleep(StdDuration::from_millis(120)).await;
        assert_eq!(runs.load(Ordering::SeqCst), 2);

        coord.shutdown();
        let _ = handle.await;
        assert!(!coord.is_background_worker_active());
    }

    #[tokio::test]
    async fn worker_retenta_automaticamente_com_backoff_apos_falhas_e_reseta_no_sucesso() {
        // MÉDIA #3: runner falha 2 vezes seguidas e na 3ª retorna Ok, sem nenhum
        // novo `request_resolve()` -> o worker remarca `dirty`, aguarda o backoff
        // dobrando a cada falha e conclui com sucesso na 3ª tentativa, resetando o backoff!
        let coord = FdbCoordinator::with_timings(
            StdDuration::from_millis(15),
            StdDuration::from_millis(40),
            StdDuration::from_millis(200),
        );
        let attempts = Arc::new(AtomicUsize::new(0));
        let timestamps = Arc::new(Mutex::new(Vec::<tokio::time::Instant>::new()));
        let done_third = Arc::new(Notify::new());
        let done_fifth = Arc::new(Notify::new());

        let attempts_c = attempts.clone();
        let timestamps_c = timestamps.clone();
        let done_third_c = done_third.clone();
        let done_fifth_c = done_fifth.clone();
        let handle = coord.spawn_worker_with(move || {
            let attempts = attempts_c.clone();
            let timestamps = timestamps_c.clone();
            let done_third = done_third_c.clone();
            let done_fifth = done_fifth_c.clone();
            async move {
                timestamps
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(tokio::time::Instant::now());
                let n = attempts.fetch_add(1, Ordering::SeqCst) + 1;
                match n {
                    1 | 2 => Err("erro transitório simulado no banco"),
                    3 => {
                        done_third.notify_one();
                        Ok(())
                    }
                    // 2ª rajada: falha 1 vez e passa na 5ª para provar reset do backoff.
                    4 => Err("nova falha após sucesso"),
                    _ => {
                        done_fifth.notify_one();
                        Ok(())
                    }
                }
            }
        });

        // Apenas UM sinal inicial (nenhum novo sinal após as falhas 1 e 2!).
        coord.signal_resolve();
        tokio::time::timeout(StdDuration::from_secs(2), done_third.notified())
            .await
            .expect("worker deve retentar automaticamente e concluir na 3ª tentativa");

        tokio::time::sleep(StdDuration::from_millis(50)).await;
        assert_eq!(attempts.load(Ordering::SeqCst), 3);
        assert!(
            !coord.has_pending_resolve(),
            "após sucesso na 3ª tentativa, dirty deve ficar limpo"
        );

        let times_first_burst = timestamps
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        assert_eq!(times_first_burst.len(), 3);
        let gap_1_2 = times_first_burst[1].duration_since(times_first_burst[0]);
        let gap_2_3 = times_first_burst[2].duration_since(times_first_burst[1]);
        assert!(
            gap_1_2 >= StdDuration::from_millis(30),
            "1ª retentativa deve respeitar backoff inicial (~40ms): {gap_1_2:?}"
        );
        assert!(
            gap_2_3 >= StdDuration::from_millis(65),
            "2ª retentativa deve dobrar o backoff (~80ms): {gap_2_3:?}"
        );

        // Nova falha após sucesso deve voltar ao backoff inicial (~40ms, não ~160ms).
        coord.signal_resolve();
        tokio::time::timeout(StdDuration::from_secs(2), done_fifth.notified())
            .await
            .expect("worker deve retentar a 2ª rajada e concluir na 5ª tentativa");
        let all_times = timestamps
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        assert_eq!(all_times.len(), 5);
        let gap_4_5 = all_times[4].duration_since(all_times[3]);
        assert!(
            gap_4_5 < StdDuration::from_millis(130),
            "backoff deve resetar para o inicial após sucesso anterior: {gap_4_5:?}"
        );

        coord.shutdown();
        let _ = handle.await;
    }

    #[tokio::test]
    async fn flush_drena_resolucao_pendente_e_preserva_dirty_quando_falha() {
        let coord = FdbCoordinator::new();
        assert!(!coord.is_background_worker_active());
        assert!(!coord.has_pending_resolve());

        // Sem pendência -> flush é no-op.
        let noop: Option<usize> = coord
            .flush_with(|| async { Ok::<_, &str>(1) })
            .await
            .unwrap();
        assert_eq!(noop, None);

        // Com pendência e falha -> preserva `dirty = true` para nova tentativa.
        coord.signal_resolve();
        assert!(coord.has_pending_resolve());
        let failed: Result<Option<usize>, &str> = coord.flush_with(|| async { Err("boom") }).await;
        assert!(failed.is_err());
        assert!(coord.has_pending_resolve());

        // Próxima drenagem executa e limpa `dirty`.
        let ok = coord
            .flush_with(|| async { Ok::<_, &str>(42) })
            .await
            .unwrap();
        assert_eq!(ok, Some(42));
        assert!(!coord.has_pending_resolve());
    }
}
