//! Entrega confirmada: grava o que o agente manda, confirma e reconhece
//! repetições (ADR 011).
//!
//! O agente guarda cada evento até a central confirmar. A confirmação é
//! cumulativa (`DeliveryAck { seq }`: tudo até `seq`), sai depois da gravação e
//! vale por um lote. Por ser cumulativa, a ordem é sagrada: um evento que não
//! gravou segura os seguintes até gravar ou ser recusado de vez.
//!
//! **Repetição.** O evento reenviado é reconhecido em dois níveis:
//!
//! * aqui, pela identidade (o `id` do envelope) dos últimos eventos de cada
//!   agente, na memória do processo — cobre a queda do canal entre gravar e
//!   confirmar, e a conexão nova que chega com a antiga ainda gravando;
//! * no banco, pela chave natural de cada tipo ([`inbound::store`]) — cobre a
//!   central que reinicia entre gravar e confirmar.

use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
    time::Duration,
};

use chrono::Utc;
use loco_rs::app::AppContext;
use netmonitor_core::{memory::IdKeyedMemory, shared::db_errors::is_content_error};
use sea_orm::DbErr;
use serde_json::Value;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::services::shared::errors::AppError;

use super::{
    inbound,
    protocol::{AgentEvent, Body, Envelope},
};

/// Uma confirmação a cada tantas entregas, ou antes, quando a fila esvazia.
const ACK_BATCH: usize = 16;
/// Identidades lembradas por agente. Folga sobre o que ele pode reenviar: a
/// janela em voo mais as confirmações que ainda não tinha levado ao disco.
const REMEMBERED: usize = 2_048;
/// Tentativas de um evento cujo conteúdo o banco recusa. Mais de uma porque a
/// restrição pode ser de uma corrida (o alvo apagado no meio): a seguinte já o
/// vê apagado.
const MAX_REFUSALS: u32 = 3;
const RETRY_MAX: Duration = Duration::from_secs(30);

/// Um evento do buffer do agente, como chegou.
#[derive(Debug)]
pub struct Delivery {
    pub id: Uuid,
    pub seq: u64,
    pub event: AgentEvent,
}

#[derive(Default)]
struct Recent(VecDeque<Uuid>);

impl Recent {
    fn contains(&self, id: Uuid) -> bool {
        self.0.iter().rev().any(|known| *known == id)
    }

    fn remember(&mut self, id: Uuid) {
        if self.0.len() >= REMEMBERED {
            self.0.pop_front();
        }
        self.0.push_back(id);
    }
}

/// As últimas entregas gravadas de cada agente. A trava de cada um também
/// serializa a gravação: duas conexões do mesmo agente nunca gravam juntas.
#[derive(Clone, Default)]
pub struct DeliveryLedger(Arc<Mutex<HashMap<i64, Arc<tokio::sync::Mutex<Recent>>>>>);

impl DeliveryLedger {
    /// Registra a memória do processo no `shared_store`.
    pub fn install(ctx: &AppContext) -> Self {
        let ledger = Self::default();
        ctx.shared_store.insert(ledger.clone());
        ledger
    }

    #[must_use]
    pub fn from_context(ctx: &AppContext) -> Self {
        ctx.shared_store
            .get::<Self>()
            .unwrap_or_else(|| Self::install(ctx))
    }

    fn of(&self, probe_id: i64) -> Arc<tokio::sync::Mutex<Recent>> {
        self.lock().entry(probe_id).or_default().clone()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<i64, Arc<tokio::sync::Mutex<Recent>>>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl IdKeyedMemory for DeliveryLedger {
    fn name(&self) -> &'static str {
        "entregas dos agentes"
    }

    fn reset(&self) {
        self.lock().clear();
    }
}

/// O que uma falha ao gravar diz sobre o evento.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Failure {
    /// O alvo não existe, não é deste agente ou o dado é inválido.
    Refused,
    /// O banco recusou o conteúdo.
    Content,
    /// O problema não é do evento (banco fora, só leitura, disco cheio).
    Unavailable,
}

impl Failure {
    fn of(error: &AppError) -> Self {
        match error {
            AppError::Validation(_)
            | AppError::ValidationFields(_)
            | AppError::NotFound(_)
            | AppError::Conflict(_)
            | AppError::Unauthorized(_)
            | AppError::Forbidden(_)
            | AppError::BusinessRule(_) => Self::Refused,
            AppError::Internal(cause)
                if cause.downcast_ref::<DbErr>().is_some_and(is_content_error)
                    || cause.is::<serde_json::Error>() =>
            {
                Self::Content
            }
            _ => Self::Unavailable,
        }
    }

    /// Quanto esperar antes da próxima tentativa, depois de `failures` falhas;
    /// `None` para desistir. Só desiste quando a culpa é do evento: descartar
    /// por disco cheio perderia o que o agente guardou.
    fn retry_after(self, failures: u32) -> Option<Duration> {
        let gives_up = match self {
            Self::Refused => true,
            Self::Content => failures >= MAX_REFUSALS,
            Self::Unavailable => false,
        };
        (!gives_up).then(|| Duration::from_secs(1 << failures.min(5)).min(RETRY_MAX))
    }
}

/// Tira os NUL dos textos: o PostgreSQL não os guarda em `text` nem em `jsonb`,
/// e um nome de equipamento mal formado perderia a varredura inteira.
fn without_nul(event: AgentEvent) -> AgentEvent {
    fn clean(value: Value) -> Value {
        match value {
            Value::String(text) => Value::String(text.replace('\0', "")),
            Value::Array(items) => Value::Array(items.into_iter().map(clean).collect()),
            Value::Object(fields) => Value::Object(
                fields
                    .into_iter()
                    .map(|(key, value)| (key.replace('\0', ""), clean(value)))
                    .collect(),
            ),
            other => other,
        }
    }
    let has_nul = serde_json::to_string(&event).is_ok_and(|json| json.contains("\\u0000"));
    if !has_nul {
        return event;
    }
    serde_json::to_value(&event)
        .and_then(|value| serde_json::from_value(clean(value)))
        .unwrap_or(event)
}

/// O que gravar no lugar de um evento descartado pelo conteúdo. A varredura vira
/// falha: em `running`, ela seguraria a próxima até ser dada por abandonada.
fn stand_in(event: &AgentEvent) -> Option<AgentEvent> {
    let AgentEvent::DiscoveryResult { result } = event else {
        return None;
    };
    if result.error.is_some() {
        return None;
    }
    let mut failed = result.as_ref().clone();
    failed.hosts = Vec::new();
    failed.error =
        Some("O resultado chegou, mas o banco recusou os dados dele; veja o log da central".into());
    Some(AgentEvent::DiscoveryResult {
        result: Box::new(failed),
    })
}

/// Grava uma entrega. `false` quando a conexão acabou antes de conseguir: sem
/// confirmação, o agente a manda de novo.
async fn settle(
    ctx: &AppContext,
    ledger: &DeliveryLedger,
    probe_id: i64,
    delivery: Delivery,
    stop: &CancellationToken,
) -> bool {
    let turn = ledger.of(probe_id);
    let mut recent = turn.lock().await;
    if recent.contains(delivery.id) {
        return true;
    }
    let received_at = Utc::now();
    let mut event = without_nul(delivery.event);
    let mut failures: u32 = 0;
    while let Err(error) = inbound::store(ctx, probe_id, &event, received_at).await {
        failures += 1;
        let failure = Failure::of(&error);
        let Some(wait) = failure.retry_after(failures) else {
            tracing::error!(
                %error,
                probe_id,
                tentativas = failures,
                "entrega do agente recusada pelo conteúdo; descartada"
            );
            if failure == Failure::Content {
                if let Some(other) = stand_in(&event) {
                    event = other;
                    failures = 0;
                    continue;
                }
            }
            break;
        };
        tracing::warn!(
            %error,
            probe_id,
            segundos = wait.as_secs(),
            "falha ao gravar entrega do agente; nova tentativa em seguida"
        );
        tokio::select! {
            biased;
            () = stop.cancelled() => return false,
            () = tokio::time::sleep(wait) => {}
        }
    }
    recent.remember(delivery.id);
    true
}

/// Grava as entregas em ordem e confirma cada lote em `replies`, até a fila
/// fechar.
pub async fn run(
    ctx: AppContext,
    probe_id: i64,
    mut deliveries: mpsc::Receiver<Delivery>,
    replies: mpsc::Sender<Envelope>,
    stop: CancellationToken,
) {
    let ledger = DeliveryLedger::from_context(&ctx);
    while let Some(first) = deliveries.recv().await {
        let mut next = Some(first);
        let mut settled = None;
        let mut count = 0;
        let mut interrupted = false;
        while let Some(delivery) = next.take() {
            let seq = delivery.seq;
            if !settle(&ctx, &ledger, probe_id, delivery, &stop).await {
                interrupted = true;
                break;
            }
            settled = Some(seq);
            count += 1;
            if count < ACK_BATCH {
                next = deliveries.try_recv().ok();
            }
        }
        if let Some(seq) = settled {
            let _ = replies.send(Envelope::new(Body::DeliveryAck { seq })).await;
        }
        if interrupted {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn so_desiste_quando_a_culpa_e_do_evento() {
        assert_eq!(Failure::Refused.retry_after(1), None);
        assert_eq!(
            Failure::Content.retry_after(1),
            Some(Duration::from_secs(2))
        );
        assert_eq!(Failure::Content.retry_after(MAX_REFUSALS), None);
        assert_eq!(
            Failure::Unavailable.retry_after(1),
            Some(Duration::from_secs(2))
        );
        assert_eq!(Failure::Unavailable.retry_after(100_000), Some(RETRY_MAX));
    }

    #[test]
    fn a_falha_e_classificada_pelo_erro() {
        assert_eq!(Failure::of(&AppError::not_found("sumiu")), Failure::Refused);
        assert_eq!(
            Failure::of(&AppError::unauthorized("de outro")),
            Failure::Refused
        );
        assert_eq!(
            Failure::of(&AppError::from(DbErr::Json("ilegível".into()))),
            Failure::Content
        );
        assert_eq!(
            Failure::of(&AppError::from(DbErr::Custom("disco cheio".into()))),
            Failure::Unavailable
        );
        assert_eq!(
            Failure::of(&AppError::ServiceUnavailable("reiniciando".into())),
            Failure::Unavailable
        );
    }

    fn discovery(value: Value) -> AgentEvent {
        AgentEvent::DiscoveryResult {
            result: serde_json::from_value(value).expect("varredura"),
        }
    }

    #[test]
    fn nul_sai_dos_textos_e_o_resto_fica_igual() {
        let host = |name: &str, key: &str| {
            serde_json::json!({ "runId": 1, "taskId": null, "error": null, "hosts": [{
                "ipAddress": "10.0.0.7", "macAddress": null, "hostname": name,
                "mdnsName": null, "vendor": null, "deviceType": null,
                "openPorts": [22], "confidence": 20, "data": { key: [name] }
            }] })
        };
        let json = |event: &AgentEvent| serde_json::to_value(event).expect("json");
        let cleaned = without_nul(discovery(host("cam\0era\0", "ti\0po")));
        assert_eq!(json(&cleaned), json(&discovery(host("camera", "tipo"))));
        // A barra escrita por extenso não é um NUL.
        let literal = discovery(host("a\\u0000b", "tipo"));
        assert_eq!(json(&without_nul(literal.clone())), json(&literal));
    }

    #[test]
    fn varredura_descartada_vira_falha_uma_vez_so() {
        let event = discovery(serde_json::json!({
            "runId": 9, "taskId": "d-9", "hosts": [], "error": null
        }));
        let failed = stand_in(&event).expect("falha no lugar");
        let AgentEvent::DiscoveryResult { result } = &failed else {
            panic!("varredura");
        };
        assert_eq!(result.run_id, 9);
        assert!(result.error.is_some());
        assert!(stand_in(&failed).is_none());
    }

    #[test]
    fn a_memoria_esquece_a_mais_antiga_e_zera_no_reset() {
        let ledger = DeliveryLedger::default();
        let turn = ledger.of(1);
        let mut recent = turn.try_lock().expect("livre");
        let first = Uuid::new_v4();
        recent.remember(first);
        assert!(recent.contains(first));
        for _ in 0..REMEMBERED {
            recent.remember(Uuid::new_v4());
        }
        assert!(!recent.contains(first));
        drop(recent);

        ledger.reset();
        assert!(ledger.of(1).try_lock().expect("livre").0.is_empty());
    }
}
