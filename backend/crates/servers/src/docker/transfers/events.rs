//! O andamento das migrações pelo barramento SSE (AGENTS §9) e os avisos.
//!
//! * `docker:transfer` — o estado de uma migração, como **snapshot** por
//!   migração: quem abre a tela no meio recebe as que pedem atenção (rodando,
//!   esperando a decisão, origem guardada) logo ao conectar. Terminada, ela
//!   sai da memória (a tela já a recebeu; o histórico vem com a página).
//! * `docker:transfer-log` — linhas novas do console, em lotes, efêmeras.
//!
//! Os avisos (canais e Web Push) saem quando o destino fica no ar (é hora de
//! decidir), quando a migração falha e quando o prazo da origem guardada
//! vence.

use async_trait::async_trait;
use loco_rs::app::AppContext;
use serde_json::json;

use netmonitor_core::{
    events::EventBus,
    models::docker_transfers,
    notifications::{NotificationMessage, Severity},
};

use super::{repository, TransferStage};
use crate::{
    central::Central, deploys::console::ConsoleSink, views::docker_transfers::DockerTransferView,
};

pub const TRANSFER_EVENT: &str = "docker:transfer";
pub const LOG_EVENT: &str = "docker:transfer-log";

fn snapshot_key(id: i64) -> String {
    format!("docker-transfer:{id}")
}

/// Publica o estado atual. Falha de banco só vira log: o andamento não pode
/// derrubar a migração.
pub async fn publish(ctx: &AppContext, id: i64) {
    let Ok(bus) = EventBus::from_context(ctx) else {
        return;
    };
    let transfer = match repository::find(&ctx.db, id).await {
        Ok(transfer) => transfer,
        Err(error) => {
            tracing::warn!(id, %error, "migração sumiu antes de ser publicada");
            return;
        }
    };
    let view = DockerTransferView::new(&transfer);
    let key = snapshot_key(id);
    bus.publish_snapshot(TRANSFER_EVENT, key.clone(), json!(view));
    if view.status.is_terminal() {
        bus.forget_snapshots(&key);
    }
}

/// Linhas novas do console.
pub fn publish_lines(ctx: &AppContext, id: i64, lines: Vec<String>) {
    if lines.is_empty() {
        return;
    }
    if let Ok(bus) = EventBus::from_context(ctx) {
        bus.publish_ephemeral(LOG_EVENT, json!({ "transferId": id, "lines": lines }));
    }
}

/// O console de uma migração: SSE, banco e etapa.
pub struct TransferSink {
    pub id: i64,
}

#[async_trait]
impl ConsoleSink for TransferSink {
    type Stage = TransferStage;

    fn publish(&self, ctx: &AppContext, lines: Vec<String>) {
        publish_lines(ctx, self.id, lines);
    }

    async fn save(&self, ctx: &AppContext, text: &str) {
        if let Err(error) = repository::save_log(&ctx.db, self.id, text).await {
            tracing::warn!(id = self.id, %error, "log da migração não foi gravado");
        }
    }

    async fn stage(&self, ctx: &AppContext, stage: TransferStage) {
        if let Err(error) = repository::set_stage(&ctx.db, self.id, stage).await {
            tracing::warn!(id = self.id, %error, "etapa da migração não foi gravada");
        }
        publish(ctx, self.id).await;
    }
}

/// O que aconteceu, para o texto do aviso.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Moment {
    /// O destino está no ar: falta decidir sobre a origem.
    TargetUp,
    Failed,
    /// Cancelada, mas a origem ainda não voltou.
    CancelIncomplete,
    /// O "Desfazer" parou no meio.
    UndoStuck,
    /// A origem voltou, mas o destino pode estar rodando também.
    BothMayRun,
    /// O prazo da origem guardada venceu.
    RetentionExpired,
}

/// A rota da SPA que mostra a migração.
#[must_use]
pub fn url(id: i64) -> String {
    format!("/docker/transfers?transfer={id}")
}

#[must_use]
pub fn message(moment: Moment, transfer: &docker_transfers::Model) -> NotificationMessage {
    let what = format!(
        "{} ({} → {})",
        transfer.target_project, transfer.source_host_name, transfer.target_host_name
    );
    let (title, body, severity) = match moment {
        Moment::TargetUp => (
            format!("Destino no ar: {}", transfer.target_project),
            format!(
                "{what} subiu em {}. Confira e decida o que fazer com a origem.",
                transfer.target_host_name
            ),
            Severity::Info,
        ),
        Moment::Failed => (
            format!("Migração falhou: {}", transfer.target_project),
            format!(
                "{what}: {}",
                transfer.error.as_deref().unwrap_or("erro desconhecido")
            ),
            Severity::Critical,
        ),
        Moment::CancelIncomplete => (
            format!(
                "Cancelada, mas a origem não voltou: {}",
                transfer.source_ref
            ),
            format!(
                "{what}: {}",
                transfer.error.as_deref().unwrap_or("confira a origem")
            ),
            Severity::Critical,
        ),
        Moment::UndoStuck => (
            format!("Desfazer pela metade: {}", transfer.target_project),
            format!(
                "{what}: {}",
                transfer
                    .error
                    .as_deref()
                    .unwrap_or("confira os dois servidores")
            ),
            Severity::Critical,
        ),
        Moment::BothMayRun => (
            format!("Duas cópias podem estar no ar: {}", transfer.target_project),
            format!(
                "{what}: {}",
                transfer.error.as_deref().unwrap_or("confira o destino")
            ),
            Severity::Critical,
        ),
        Moment::RetentionExpired => (
            format!("Origem guardada venceu: {}", transfer.source_ref),
            format!(
                "A origem de {what} está parada há mais tempo que o prazo. Remova-a de vez ou \
                 religue-a."
            ),
            Severity::Warning,
        ),
    };
    NotificationMessage {
        title,
        body,
        severity,
        metadata: json!({
            "kind": "docker_transfer",
            "transferId": transfer.id,
            "url": url(transfer.id),
        }),
    }
}

/// Avisa pelos canais e por Web Push. Nunca falha: aviso que não chegou vira
/// log.
pub async fn notify(ctx: &AppContext, moment: Moment, transfer: &docker_transfers::Model) {
    let Ok(central) = Central::from_context(ctx) else {
        return;
    };
    let message = message(moment, transfer);
    central.notify(ctx, &message).await;
    let payload = json!({
        "title": message.title,
        "body": message.body,
        "icon": "/icons/Icon-192.png",
        "badge": "/icons/Icon-192.png",
        "tag": format!("docker-transfer-{}", transfer.id),
        "data": { "url": url(transfer.id), "transferId": transfer.id },
    });
    if let Err(error) = central.push_to_servers(&ctx.db, &payload).await {
        tracing::warn!(id = transfer.id, %error, "Web Push da migração falhou");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn transfer() -> docker_transfers::Model {
        let now = chrono::Utc::now().into();
        docker_transfers::Model {
            id: 7,
            kind: "project".into(),
            mode: "move".into(),
            copy_method: "direct".into(),
            status: "failed".into(),
            stage: None,
            source_host_key: "agent-1".into(),
            source_host_name: "vps-antiga".into(),
            source_ref: "sgc".into(),
            target_host_key: "agent-2".into(),
            target_host_name: "vps-nova".into(),
            target_project: "sgc".into(),
            spec: "{}".into(),
            compose_encrypted: String::new(),
            env_encrypted: None,
            retain_days: Some(7),
            retain_until: None,
            reminded_at: None,
            error: Some("sem espaço".into()),
            log: None,
            created_by: None,
            decided_by: None,
            scheduled_for: None,
            started_at: None,
            finished_at: None,
            created_at: now,
            updated_at: now,
        }
    }

    #[test]
    fn aviso_leva_o_que_aconteceu_e_o_link() {
        let failed = message(Moment::Failed, &transfer());
        assert!(failed.body.contains("sem espaço"), "{}", failed.body);
        assert!(failed.body.contains("vps-antiga → vps-nova"));
        assert_eq!(failed.metadata["url"], "/docker/transfers?transfer=7");
        let up = message(Moment::TargetUp, &transfer());
        assert!(up.title.starts_with("Destino no ar"));
    }
}
