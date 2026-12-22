//! O que **este processo** está executando agora (ADR 028).
//!
//! O estado `running` do banco diz o que alguém começou; só esta memória diz
//! se ainda há quem acompanhe. Um `running` sem dono aqui ficou órfão (a
//! central reiniciou, a tarefa morreu, o fim não pôde ser gravado) e o
//! despachante o encerra em vez de deixar o alvo travado. O contrário também
//! vale: trocar de líder sem reiniciar não derruba o deploy que segue rodando
//! neste mesmo processo.

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, Weak},
};

use chrono::{DateTime, Utc};
use loco_rs::app::AppContext;
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard, Semaphore};
use tokio_util::sync::CancellationToken;

use netmonitor_core::memory::IdKeyedMemory;

type CommitTurns = HashMap<(i64, String), Weak<AsyncMutex<()>>>;

#[derive(Default)]
struct State {
    /// Muda a cada `reset`: a execução de antes não solta a de depois, que
    /// pode ter ganhado o mesmo id.
    generation: u64,
    runs: HashSet<i64>,
    builds: HashMap<i64, CancellationToken>,
    slots: HashMap<i64, Arc<Semaphore>>,
    commits: CommitTurns,
    absences: HashMap<i64, DateTime<Utc>>,
}

/// As execuções vivas de um processo. Clonar compartilha a mesma memória.
#[derive(Clone, Default)]
pub struct LiveExecutions(Arc<Mutex<State>>);

#[derive(Clone, Copy)]
enum Kind {
    Run,
    Build,
}

/// Enquanto existe, a execução está viva. Sai da memória ao ser solto,
/// inclusive quando a tarefa entra em pânico.
pub struct LiveGuard {
    memory: LiveExecutions,
    generation: u64,
    kind: Kind,
    id: i64,
}

impl Drop for LiveGuard {
    fn drop(&mut self) {
        let mut state = self.memory.lock();
        if state.generation != self.generation {
            return;
        }
        match self.kind {
            Kind::Run => {
                state.runs.remove(&self.id);
            }
            Kind::Build => {
                state.builds.remove(&self.id);
            }
        }
    }
}

impl LiveExecutions {
    /// Registra a memória do processo no `shared_store`.
    pub fn install(ctx: &AppContext) -> Self {
        let memory = Self::default();
        ctx.shared_store.insert(memory.clone());
        memory
    }

    #[must_use]
    pub fn from_context(ctx: &AppContext) -> Self {
        ctx.shared_store
            .get::<Self>()
            .unwrap_or_else(|| Self::install(ctx))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Assume um deploy. `None` quando ele já está sendo executado aqui.
    #[must_use]
    pub fn begin_run(&self, id: i64) -> Option<LiveGuard> {
        let mut state = self.lock();
        let generation = state.generation;
        state.runs.insert(id).then(|| LiveGuard {
            memory: self.clone(),
            generation,
            kind: Kind::Run,
            id,
        })
    }

    #[must_use]
    pub fn runs(&self, id: i64) -> bool {
        self.lock().runs.contains(&id)
    }

    /// Assume uma compilação e devolve o token que a cancela. `None` quando
    /// ela já está neste processo (na espera ou compilando).
    #[must_use]
    pub fn begin_build(&self, id: i64) -> Option<(LiveGuard, CancellationToken)> {
        let mut state = self.lock();
        if state.builds.contains_key(&id) {
            return None;
        }
        let token = CancellationToken::new();
        state.builds.insert(id, token.clone());
        let guard = LiveGuard {
            memory: self.clone(),
            generation: state.generation,
            kind: Kind::Build,
            id,
        };
        Some((guard, token))
    }

    #[must_use]
    pub fn builds(&self, id: i64) -> bool {
        self.lock().builds.contains_key(&id)
    }

    /// Interrompe a compilação em curso (o pedido ao agente é cancelado).
    pub fn cancel_build(&self, id: i64) {
        if let Some(token) = self.lock().builds.get(&id) {
            token.cancel();
        }
    }

    /// A vaga do builder de um agente: uma compilação por vez.
    #[must_use]
    pub fn builder_slot(&self, probe_id: i64) -> Arc<Semaphore> {
        self.lock()
            .slots
            .entry(probe_id)
            .or_insert_with(|| Arc::new(Semaphore::new(1)))
            .clone()
    }

    /// A vez de um commit da aplicação: o mesmo commit pedido por dois refs
    /// não compila em dois agentes ao mesmo tempo, o segundo espera e
    /// aproveita o que o primeiro guardou.
    pub async fn commit_turn(&self, application_id: i64, commit: &str) -> OwnedMutexGuard<()> {
        let turn = {
            let mut state = self.lock();
            state.commits.retain(|_, turn| turn.strong_count() > 0);
            let key = (application_id, commit.to_string());
            match state.commits.get(&key).and_then(Weak::upgrade) {
                Some(turn) => turn,
                None => {
                    let turn = Arc::new(AsyncMutex::new(()));
                    state.commits.insert(key, Arc::downgrade(&turn));
                    turn
                }
            }
        };
        turn.lock_owned().await
    }

    /// Desde quando o agente deste deploy está ausente, a contar da primeira
    /// vez que o despachante o procurou e não achou.
    #[must_use]
    pub fn absent_since(&self, run_id: i64, now: DateTime<Utc>) -> DateTime<Utc> {
        *self.lock().absences.entry(run_id).or_insert(now)
    }

    /// O agente está aí (ou o deploy saiu da fila): a contagem recomeça.
    pub fn agent_present(&self, run_id: i64) {
        self.lock().absences.remove(&run_id);
    }

    /// Esquece as ausências contadas por outra passagem pela liderança.
    pub fn forget_absences(&self) {
        self.lock().absences.clear();
    }

    /// Guarda só as ausências dos deploys que continuam na fila.
    pub fn retain_absences(&self, queued: &HashSet<i64>) {
        self.lock().absences.retain(|id, _| queued.contains(id));
    }
}

impl IdKeyedMemory for LiveExecutions {
    fn name(&self) -> &'static str {
        "deploys em execução"
    }

    fn reset(&self) {
        let mut state = self.lock();
        let generation = state.generation + 1;
        *state = State {
            generation,
            ..State::default()
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_execucao_sai_da_memoria_mesmo_com_panico() {
        let live = LiveExecutions::default();
        let guard = live.begin_run(1).expect("livre");
        assert!(live.runs(1));
        assert!(live.begin_run(1).is_none(), "já tem dono");
        let died = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _guard = guard;
            panic!("morreu");
        }));
        assert!(died.is_err());
        assert!(!live.runs(1));
    }

    #[test]
    fn a_execucao_de_antes_do_reset_nao_solta_a_de_depois() {
        let live = LiveExecutions::default();
        let old = live.begin_run(1).expect("livre");
        live.reset();
        assert!(!live.runs(1), "o id deixou de valer");
        let _new = live.begin_run(1).expect("livre");
        drop(old);
        assert!(live.runs(1));
    }

    #[test]
    fn cancelar_alcanca_a_compilacao_viva() {
        let live = LiveExecutions::default();
        let (guard, token) = live.begin_build(3).expect("livre");
        live.cancel_build(3);
        assert!(token.is_cancelled());
        drop(guard);
        assert!(!live.builds(3));
    }

    #[tokio::test]
    async fn o_mesmo_commit_espera_a_vez() {
        let live = LiveExecutions::default();
        let first = live.commit_turn(1, "a").await;
        let waiting = live.commit_turn(1, "a");
        tokio::pin!(waiting);
        assert!(futures::poll!(waiting.as_mut()).is_pending());
        drop(live.commit_turn(1, "b").await);
        drop(first);
        drop(waiting.await);
    }
}
