//! A cópia do NetMonitor em andamento: o que a tela mostra ao vivo e o pedido
//! de cancelamento.
//!
//! O estado vai pelo SSE como snapshot (`backup_plan:run`), então vale para o
//! backup pedido na tela e para o automático, e em qualquer processo da central
//! (ADR 025). O pedido faz o caminho inverso (ver
//! [`netmonitor_core::shared::cancellation`]).

use std::{
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use netmonitor_core::shared::cancellation::{self, CancelSwitch, CancelWindow};
use serde::{Deserialize, Serialize};
use tokio_util::sync::DropGuard;
use ts_rs::TS;

use crate::services::{
    events::EventBus,
    shared::errors::{AppError, AppResult},
};

/// O estado da cópia em andamento.
pub const EVENT: &str = "backup_plan:run";
const CANCEL_EVENT: &str = "backup_plan:cancel";
/// Uma cópia do sistema por vez: uma chave só.
const SNAPSHOT_KEY: &str = "system-backup";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct SystemBackupRunState {
    pub id: String,
    pub running: bool,
    /// Ainda dá para cancelar?
    pub cancellable: bool,
    /// O cancelamento foi pedido e a cópia está parando.
    pub cancelling: bool,
}

struct Shared {
    state: Mutex<SystemBackupRunState>,
    bus: Option<EventBus>,
}

impl Shared {
    fn update(&self, change: impl FnOnce(&mut SystemBackupRunState)) {
        // Publica com a trava na mão: solta, um "cancelando" atrasado ficaria
        // por cima do estado final.
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        change(&mut state);
        if let Some(bus) = &self.bus {
            bus.publish_snapshot(EVENT, SNAPSHOT_KEY, serde_json::json!(*state));
        }
    }
}

/// Uma cópia em andamento. Sair de escopo — no fim, em erro, ou porque quem
/// pediu fechou a página — é o que avisa a tela que acabou.
pub struct SystemRun {
    shared: Arc<Shared>,
    switch: CancelSwitch,
    _listener: Option<DropGuard>,
}

impl SystemRun {
    /// Começa e publica. Quem chama já segura a vez (`RUN_SCOPE`).
    #[must_use]
    pub fn start(bus: Option<EventBus>) -> Self {
        let id = uuid::Uuid::new_v4().to_string();
        let switch = CancelSwitch::default();
        let shared = Arc::new(Shared {
            state: Mutex::new(SystemBackupRunState {
                id: id.clone(),
                running: true,
                cancellable: true,
                cancelling: false,
            }),
            bus: bus.clone(),
        });
        let listener = bus.and_then(|bus| {
            let shared = shared.clone();
            cancellation::listen(&bus, CANCEL_EVENT, id, switch.clone(), move |cancelled| {
                shared.update(|state| state.cancelling |= cancelled && state.running);
            })
        });
        shared.update(|_| {});
        Self {
            shared,
            switch,
            _listener: listener,
        }
    }

    #[must_use]
    pub const fn switch(&self) -> &CancelSwitch {
        &self.switch
    }

    /// A cópia já está no destino: o que falta (conferir e aplicar a
    /// retenção) vai até o fim.
    pub fn close_cancel(&self) {
        self.switch.close();
        self.shared.update(|state| state.cancellable = false);
    }
}

fn end(state: &mut SystemBackupRunState) {
    state.running = false;
    state.cancellable = false;
    state.cancelling = false;
}

impl Drop for SystemRun {
    fn drop(&mut self) {
        self.switch.close();
        self.shared.update(end);
    }
}

/// Publica o fim da cópia que o processo anterior deixou "em andamento" ao
/// morrer: sem isso, as abas dos outros processos ficam com o botão travado.
pub async fn settle_orphans(bus: &EventBus, wait: Duration) -> usize {
    let silent = cancellation::silent_runs(
        bus,
        EVENT,
        CANCEL_EVENT,
        |run| {
            serde_json::from_value::<SystemBackupRunState>(run.clone())
                .ok()
                .filter(|state| state.running)
                .map(|state| state.id)
        },
        wait,
    )
    .await;
    let mut settled = 0;
    for run in silent {
        let Ok(mut state) = serde_json::from_value::<SystemBackupRunState>(run) else {
            continue;
        };
        end(&mut state);
        bus.publish_snapshot(EVENT, SNAPSHOT_KEY, serde_json::json!(state));
        settled += 1;
    }
    settled
}

/// O que há em andamento, neste processo ou noutro.
#[must_use]
pub fn current(bus: &EventBus) -> Option<SystemBackupRunState> {
    bus.current_snapshots()
        .into_iter()
        .find(|event| event.event_type == EVENT)
        .and_then(|event| serde_json::from_value(event.payload).ok())
}

/// Pede o cancelamento da cópia `id`. Devolve o estado e se o pedido foi
/// mandado agora — repetir, ou pedir depois do fim, não é erro.
///
/// # Errors
///
/// `404` quando a cópia já não é a que está em andamento; `409` quando ela já
/// chegou ao destino.
pub fn request_cancel(
    bus: &EventBus,
    id: &str,
    by: &str,
) -> AppResult<(SystemBackupRunState, bool)> {
    let state = current(bus)
        .filter(|state| state.id == id)
        .ok_or_else(|| AppError::not_found("Este backup não está mais em andamento"))?;
    if !state.running || state.cancelling {
        return Ok((state, false));
    }
    if !state.cancellable {
        return Err(AppError::conflict(
            "A cópia já chegou ao destino e está sendo conferida. Aguarde terminar",
        ));
    }
    cancellation::send(bus, CANCEL_EVENT, id, by, CancelWindow::Clean);
    Ok((state, true))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[tokio::test]
    async fn cancelar_chega_a_copia_e_o_fim_limpa_o_andamento() {
        let bus = EventBus::create();
        let run = SystemRun::start(Some(bus.clone()));
        let id = current(&bus).expect("em andamento").id;
        assert!(request_cancel(&bus, "outra", "Ana").is_err());

        assert!(request_cancel(&bus, &id, "Ana").unwrap().1);
        tokio::time::timeout(Duration::from_secs(5), run.switch().token().cancelled())
            .await
            .expect("o pedido chega");
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(current(&bus).unwrap().cancelling);
        assert!(
            !request_cancel(&bus, &id, "Ana").unwrap().1,
            "segundo clique"
        );

        drop(run);
        let ended = current(&bus).unwrap();
        assert!(!ended.running && !ended.cancelling);
        assert!(!request_cancel(&bus, &id, "Ana").unwrap().1, "já terminou");
    }

    #[tokio::test]
    async fn a_copia_de_um_processo_morto_sai_do_andamento_e_a_viva_fica() {
        let wait = Duration::from_millis(30);
        let bus = EventBus::create();
        let run = SystemRun::start(Some(bus.clone()));
        assert_eq!(settle_orphans(&bus, wait).await, 0);
        assert!(current(&bus).unwrap().running, "a viva respondeu");
        drop(run);

        let dead = SystemBackupRunState {
            id: "morta".into(),
            running: true,
            cancellable: true,
            cancelling: true,
        };
        bus.publish_snapshot(EVENT, SNAPSHOT_KEY, serde_json::json!(dead));
        assert_eq!(settle_orphans(&bus, wait).await, 1);
        let ended = current(&bus).unwrap();
        assert!(!ended.running && !ended.cancelling);
    }

    #[tokio::test]
    async fn copia_que_ja_chegou_ao_destino_nao_se_cancela() {
        let bus = EventBus::create();
        let run = SystemRun::start(Some(bus.clone()));
        run.close_cancel();
        let id = current(&bus).unwrap().id;
        let refused = request_cancel(&bus, &id, "Ana").unwrap_err();
        assert!(refused.to_string().contains("já chegou"), "{refused}");
        assert!(!run.switch().request("Ana", CancelWindow::Clean));
    }
}
