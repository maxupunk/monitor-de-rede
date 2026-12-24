//! O pedido de cancelar uma operação longa (backup, restauração).
//!
//! Três peças, sem estado global:
//!
//! * [`CancelWindow`] — o que cancelar significa **agora**. Muda ao longo da
//!   operação: antes de apagar um banco é parar limpo; depois, é devolver o
//!   conteúdo anterior; ao gravar o fim, já não dá.
//! * [`CancelSwitch`] — o interruptor de uma execução. Trocar a janela e pedir
//!   o cancelamento passam pela mesma trava: ou o pedido chega antes do ponto
//!   sem volta e ele não acontece, ou chega depois e vale a regra nova.
//! * [`listen`]/[`send`] — o caminho do pedido até quem executa. Com vários
//!   processos (ADR 025) a tela pode estar ligada a um e a operação rodar no
//!   líder: o pedido sai pelo barramento, que já atravessa os processos, e só
//!   quem tem aquela execução o atende.

use std::{
    future::Future,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use tokio::sync::broadcast::error::RecvError;
use tokio_util::sync::{CancellationToken, DropGuard};
use ts_rs::TS;

use crate::{events::EventBus, shared::errors::AppError, storage::StorageError};

/// O que acontece se o operador cancelar neste instante.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum CancelWindow {
    /// Para limpo: nada do que existia antes mudou.
    Clean,
    /// Passou do ponto sem volta: cancelar é devolver o conteúdo anterior.
    PutsBack,
    /// Interromper agora deixaria pior: a operação está terminando de gravar
    /// ou de devolver o que havia.
    Closed,
}

/// A operação parou porque alguém a cancelou.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cancelled;

/// Por que um trabalho cancelável não chegou ao fim. A falha que acontece com
/// um pedido pendente continua sendo falha: quem a trata como cancelamento
/// esconde um problema de verdade.
#[derive(Debug)]
pub enum Halted {
    Cancelled,
    Failed(AppError),
}

impl From<Cancelled> for Halted {
    fn from(_: Cancelled) -> Self {
        Self::Cancelled
    }
}

impl From<AppError> for Halted {
    fn from(error: AppError) -> Self {
        Self::Failed(error)
    }
}

impl From<StorageError> for Halted {
    fn from(error: StorageError) -> Self {
        match error {
            StorageError::Cancelled => Self::Cancelled,
            other => Self::Failed(other.into()),
        }
    }
}

struct State {
    window: CancelWindow,
    requested_by: Option<String>,
}

/// O interruptor de uma execução. Clonar compartilha o mesmo.
#[derive(Clone)]
pub struct CancelSwitch {
    state: Arc<Mutex<State>>,
    token: CancellationToken,
}

impl Default for CancelSwitch {
    fn default() -> Self {
        Self {
            state: Arc::new(Mutex::new(State {
                window: CancelWindow::Clean,
                requested_by: None,
            })),
            token: CancellationToken::new(),
        }
    }
}

impl CancelSwitch {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Pede o cancelamento em nome de `by`, que viu a operação em `window`.
    /// `false` quando já não dá, quando alguém já tinha pedido ou quando a
    /// janela mudou: quem confirmou "nada muda" não aceitou devolver um banco
    /// que acabou de ser apagado.
    pub fn request(&self, by: &str, window: CancelWindow) -> bool {
        let mut state = self.lock();
        if state.window == CancelWindow::Closed
            || state.window != window
            || state.requested_by.is_some()
        {
            return false;
        }
        state.requested_by = Some(by.to_string());
        self.token.cancel();
        true
    }

    /// Entra em `window`.
    ///
    /// # Errors
    ///
    /// [`Cancelled`] quando o cancelamento já foi pedido: o passo que viria a
    /// seguir não deve começar, e a janela fica como estava.
    pub fn enter(&self, window: CancelWindow) -> Result<(), Cancelled> {
        let mut state = self.lock();
        if state.requested_by.is_some() {
            return Err(Cancelled);
        }
        state.window = window;
        Ok(())
    }

    /// Não aceita mais pedidos; o que já foi feito continua registrado.
    pub fn close(&self) {
        self.lock().window = CancelWindow::Closed;
    }

    /// Quem cancelou, se alguém cancelou.
    #[must_use]
    pub fn requested_by(&self) -> Option<String> {
        self.lock().requested_by.clone()
    }

    #[must_use]
    pub fn is_requested(&self) -> bool {
        self.token.is_cancelled()
    }

    /// O sinal, para quem precisa parar com cuidado (o envio ao destino).
    #[must_use]
    pub const fn token(&self) -> &CancellationToken {
        &self.token
    }

    /// Executa `work` até o fim ou até o cancelamento, que o descarta.
    ///
    /// # Errors
    ///
    /// [`Cancelled`] quando o pedido veio antes do fim.
    pub async fn guard<T>(&self, work: impl Future<Output = T>) -> Result<T, Cancelled> {
        tokio::select! {
            biased;
            () = self.token.cancelled() => Err(Cancelled),
            value = work => Ok(value),
        }
    }
}

/// O pedido, como viaja no barramento.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Request {
    /// A execução, não o recurso: um clique numa tela velha não cancela o
    /// backup que começou depois.
    run_id: String,
    /// Sem ele, é só a chamada: quem está vivo publica o estado de novo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cancel: Option<CancelRequest>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CancelRequest {
    by: String,
    window: CancelWindow,
}

fn publish(bus: &EventBus, event_type: &str, request: &Request) {
    bus.publish_ephemeral(event_type, serde_json::json!(request));
}

/// Pede o cancelamento da execução `run_id`, rode ela neste processo ou noutro.
/// `window` é o que quem pediu leu que aconteceria (ver [`CancelSwitch::request`]).
pub fn send(bus: &EventBus, event_type: &str, run_id: &str, by: &str, window: CancelWindow) {
    let request = Request {
        run_id: run_id.to_string(),
        cancel: Some(CancelRequest {
            by: by.to_string(),
            window,
        }),
    };
    publish(bus, event_type, &request);
}

/// Quantas vezes chamar uma execução antes de dá-la por morta: um aviso pode
/// se perder numa reconexão da escuta.
const CALLS: u32 = 3;

/// As execuções que o barramento mostra em andamento e que ninguém roda mais:
/// o processo delas morreu sem publicar o fim.
///
/// `run_id` diz se um snapshot de `snapshot_event` está em andamento, e qual é
/// a execução. Quem está vivo, neste processo ou noutro, responde à chamada
/// publicando o estado de novo; o snapshot que não se renova é de um morto.
pub async fn silent_runs(
    bus: &EventBus,
    snapshot_event: &str,
    cancel_event: &str,
    run_id: impl Fn(&serde_json::Value) -> Option<String>,
    wait: Duration,
) -> Vec<serde_json::Value> {
    let running = || {
        bus.current_snapshots()
            .into_iter()
            .filter(|event| event.event_type == snapshot_event)
            .filter_map(|event| Some((run_id(&event.payload)?, event)))
            .collect::<Vec<_>>()
    };
    let mut silent = running();
    for _ in 0..CALLS {
        if silent.is_empty() {
            break;
        }
        for (id, _) in &silent {
            let request = Request {
                run_id: id.clone(),
                cancel: None,
            };
            publish(bus, cancel_event, &request);
        }
        tokio::time::sleep(wait).await;
        let now = running();
        silent.retain(|(id, before)| {
            now.iter()
                .any(|(other, event)| other == id && event.occurred_at == before.occurred_at)
        });
    }
    silent.into_iter().map(|(_, event)| event.payload).collect()
}

/// Atende os pedidos para `run_id` até o [`DropGuard`] devolvido sair de cena.
/// `refresh` publica o estado de novo: com `true` quando o cancelamento foi
/// aceito, com `false` quando é só a chamada de [`silent_runs`].
///
/// A assinatura do barramento é feita antes de voltar: um pedido que chegue
/// logo depois da resposta que anunciou a execução não se perde. Fora de um
/// runtime (teste síncrono) não há quem escute, e volta `None`.
#[must_use]
pub fn listen(
    bus: &EventBus,
    event_type: &'static str,
    run_id: String,
    switch: CancelSwitch,
    refresh: impl Fn(bool) + Send + 'static,
) -> Option<DropGuard> {
    let runtime = tokio::runtime::Handle::try_current().ok()?;
    let mut events = bus.subscribe();
    let stop = CancellationToken::new();
    let stopped = stop.clone();
    runtime.spawn(async move {
        loop {
            let event = tokio::select! {
                () = stopped.cancelled() => return,
                event = events.recv() => event,
            };
            let event = match event {
                Ok(event) if event.event_type == event_type => event,
                // Pedido perdido numa rajada: o operador clica de novo.
                Ok(_) | Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => return,
            };
            let Ok(request) = serde_json::from_value::<Request>(event.payload) else {
                continue;
            };
            if request.run_id != run_id {
                continue;
            }
            match request.cancel {
                None => refresh(false),
                Some(cancel) if switch.request(&cancel.by, cancel.window) => refresh(true),
                Some(_) => {}
            }
        }
    });
    Some(stop.drop_guard())
}

#[cfg(test)]
mod tests {
    use std::{
        sync::atomic::{AtomicUsize, Ordering},
        time::Duration,
    };

    use super::*;

    #[test]
    fn so_o_primeiro_pedido_vale() {
        let switch = CancelSwitch::default();
        assert!(switch.request("Ana", CancelWindow::Clean));
        assert!(
            !switch.request("Beto", CancelWindow::Clean),
            "segundo clique"
        );
        assert_eq!(switch.requested_by().as_deref(), Some("Ana"));
    }

    #[test]
    fn pedido_feito_impede_o_passo_sem_volta_e_a_janela_fechada_recusa() {
        let asked = CancelSwitch::default();
        assert!(asked.request("Ana", CancelWindow::Clean));
        assert_eq!(asked.enter(CancelWindow::PutsBack), Err(Cancelled));

        let closed = CancelSwitch::default();
        closed.enter(CancelWindow::PutsBack).unwrap();
        closed.enter(CancelWindow::Closed).unwrap();
        assert!(!closed.request("Ana", CancelWindow::PutsBack));
        assert!(!closed.request("Ana", CancelWindow::Closed));
        assert!(!closed.is_requested());
    }

    /// O diálogo dizia "nada muda", e o banco foi apagado antes do clique.
    #[test]
    fn a_janela_que_mudou_depois_da_confirmacao_recusa_o_pedido() {
        let switch = CancelSwitch::default();
        switch.enter(CancelWindow::PutsBack).unwrap();
        assert!(!switch.request("Ana", CancelWindow::Clean));
        assert!(switch.request("Ana", CancelWindow::PutsBack));
    }

    #[tokio::test]
    async fn o_pedido_descarta_o_trabalho_em_curso() {
        let switch = CancelSwitch::default();
        assert_eq!(switch.guard(async { 7 }).await, Ok(7));
        let asked = switch.clone();
        let (outcome, ()) = tokio::join!(switch.guard(std::future::pending::<()>()), async move {
            asked.request("Ana", CancelWindow::Clean);
        });
        assert_eq!(outcome, Err(Cancelled));
    }

    /// Só a execução certa atende, e parar de escutar encerra a tarefa.
    #[tokio::test]
    async fn o_pedido_chega_pelo_barramento_a_execucao_certa() {
        const EVENT: &str = "teste:cancel";
        let bus = EventBus::create();
        let switch = CancelSwitch::default();
        let accepted = Arc::new(AtomicUsize::new(0));
        let count = accepted.clone();
        let guard = listen(&bus, EVENT, "a".into(), switch.clone(), move |cancelled| {
            count.fetch_add(usize::from(cancelled), Ordering::SeqCst);
        });
        assert!(guard.is_some());

        send(&bus, EVENT, "outra", "Ana", CancelWindow::Clean);
        send(&bus, "teste:outro", "a", "Ana", CancelWindow::Clean);
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(!switch.is_requested());

        send(&bus, EVENT, "a", "Ana", CancelWindow::Clean);
        send(&bus, EVENT, "a", "Beto", CancelWindow::Clean);
        tokio::time::timeout(Duration::from_secs(5), switch.token().cancelled())
            .await
            .expect("o pedido chega");
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(switch.requested_by().as_deref(), Some("Ana"));
        assert_eq!(accepted.load(Ordering::SeqCst), 1);
    }

    /// O líder que morreu no meio deixou "em andamento"; o vivo responde.
    #[tokio::test]
    async fn so_a_execucao_que_nao_responde_e_dada_por_morta() {
        const RUN: &str = "teste:run";
        const CANCEL: &str = "teste:cancel";
        let bus = EventBus::create();
        for id in ["viva", "morta"] {
            bus.publish_snapshot(RUN, id, serde_json::json!({ "id": id, "running": true }));
        }
        bus.publish_snapshot(
            RUN,
            "fim",
            serde_json::json!({ "id": "fim", "running": false }),
        );
        let alive = bus.clone();
        let _guard = listen(
            &bus,
            CANCEL,
            "viva".into(),
            CancelSwitch::default(),
            move |_| {
                alive.publish_snapshot(
                    RUN,
                    "viva",
                    serde_json::json!({ "id": "viva", "running": true }),
                );
            },
        );
        let silent = silent_runs(
            &bus,
            RUN,
            CANCEL,
            |run| (run["running"] == true).then(|| run["id"].as_str().unwrap().to_string()),
            Duration::from_millis(50),
        )
        .await;
        assert_eq!(silent.len(), 1, "{silent:?}");
        assert_eq!(silent[0]["id"], "morta");
    }

    #[test]
    fn so_o_erro_do_cancelamento_vira_cancelado() {
        assert!(matches!(
            Halted::from(StorageError::Cancelled),
            Halted::Cancelled
        ));
        let failed = Halted::from(StorageError::Backend("disco cheio".into()));
        assert!(matches!(failed, Halted::Failed(_)));
    }
}
