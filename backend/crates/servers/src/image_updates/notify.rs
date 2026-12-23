//! Notificações das atualizações de imagem (ADR 030 §6): canais configurados e
//! Web Push, seguindo o padrão de `deploys/notify.rs`.
//!
//! * Resumo por host por ciclo ("3 atualizações disponíveis em srv-01"), uma
//!   vez por digest (`notified_digest`).
//! * Em runs automáticos: falha, rollback e aprovação pendente sempre; sucesso
//!   apenas quando `settings.notify_auto_success` está ativo.

use loco_rs::app::AppContext;
use sea_orm::{ActiveModelTrait, EntityTrait, Set};
use serde_json::{json, Value};

use netmonitor_core::{
    agents::HostKey,
    models::{image_update_checks, image_update_runs},
    notifications::{NotificationMessage, Severity},
    shared::transaction::begin_write,
};

use crate::central::Central;

use super::{runs, settings::ImageUpdateSettings, RunTrigger};

/// Momento de um run automático que pode gerar notificação.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunMoment {
    AwaitingApproval,
    Succeeded,
    Failed,
    RolledBack,
}

/// URL da tela de atualizações já filtrada para o servidor.
#[must_use]
pub fn host_url(host_key: &HostKey) -> String {
    format!("/docker/updates?host={host_key}")
}

/// Resumo puro de atualizações disponíveis detectadas em um host.
#[must_use]
pub fn detected_summary(
    host_key: &HostKey,
    host_name: &str,
    containers: &[(&str, &str)],
) -> NotificationMessage {
    let count = containers.len();
    let title = if count == 1 {
        format!("1 atualização disponível em {host_name}")
    } else {
        format!("{count} atualizações disponíveis em {host_name}")
    };
    let listed: Vec<String> = containers
        .iter()
        .take(5)
        .map(|(name, image)| format!("{name} ({image})"))
        .collect();
    let body = if count > 5 {
        format!("{}, e mais {}.", listed.join(", "), count - 5)
    } else {
        format!("{}.", listed.join(", "))
    };
    NotificationMessage {
        title,
        body,
        severity: Severity::Info,
        metadata: json!({
            "kind": "image_updates",
            "hostKey": host_key.to_string(),
            "count": count,
            "url": host_url(host_key),
        }),
    }
}

/// Mensagem pura de evento de execução automática.
#[must_use]
pub fn run_message(
    moment: RunMoment,
    host_name: &str,
    run: &image_update_runs::Model,
) -> NotificationMessage {
    let host_key = HostKey::agent(run.probe_id);
    let place = format!("{} em {host_name}", run.container_name);
    let (title, body, severity) = match moment {
        RunMoment::AwaitingApproval => (
            format!("Atualização aguarda aprovação: {place}"),
            format!("Nova imagem disponível para {}.", run.image),
            Severity::Info,
        ),
        RunMoment::Succeeded => (
            format!("Imagem atualizada: {place}"),
            format!("Container recriado com a nova versão de {}.", run.image),
            Severity::Info,
        ),
        RunMoment::Failed => (
            format!("Falha na atualização: {place}"),
            format!(
                "Não foi possível atualizar {}: {}",
                run.image,
                run.error.as_deref().unwrap_or("erro desconhecido")
            ),
            Severity::Critical,
        ),
        RunMoment::RolledBack => (
            format!("Atualização revertida: {place}"),
            format!(
                "A nova versão de {} falhou e o container voltou à versão anterior. {}",
                run.image,
                run.error.as_deref().unwrap_or_default()
            ),
            Severity::Warning,
        ),
    };
    NotificationMessage {
        title,
        body,
        severity,
        metadata: json!({
            "kind": "image_update_run",
            "runId": run.id,
            "hostKey": host_key.to_string(),
            "containerName": run.container_name,
            "url": host_url(&host_key),
        }),
    }
}

/// Payload de Web Push para a área Servidores.
#[must_use]
pub fn push_payload(
    url: &str,
    tag: &str,
    message: &NotificationMessage,
    action_title: &str,
) -> Value {
    json!({
        "title": message.title,
        "body": message.body,
        "icon": "/icons/Icon-192.png",
        "badge": "/icons/Icon-192.png",
        "tag": tag,
        "data": { "url": url },
        "actions": [{ "action": "open", "title": action_title, "url": url }],
    })
}

/// Envia o resumo de atualizações novas do host e marca `notified_digest` para
/// nunca repetir o aviso pelo mesmo digest.
pub async fn detected(
    ctx: &AppContext,
    host_key: &HostKey,
    host_name: &str,
    cfg: &ImageUpdateSettings,
    pending: &[image_update_checks::Model],
) {
    if !cfg.notify_channels || pending.is_empty() {
        return;
    }
    let pairs: Vec<(&str, &str)> = pending
        .iter()
        .map(|row| (row.container_name.as_str(), row.image.as_str()))
        .collect();
    let msg = detected_summary(host_key, host_name, &pairs);
    let url = host_url(host_key);
    let tag = format!("image-updates-{host_key}");
    deliver(ctx, &msg, &url, &tag, "Ver atualizações").await;

    if let Ok(txn) = begin_write(&ctx.db).await {
        if let Err(error) = runs::lock_checks(&txn, &[host_key.probe_id()]).await {
            tracing::warn!(%host_key, %error, "o aviso enviado não foi anotado");
            return;
        }
        for row in pending {
            if let Ok(Some(current)) = image_update_checks::Entity::find_by_id(row.id)
                .one(&txn)
                .await
            {
                let mut active: image_update_checks::ActiveModel = current.into();
                active.notified_digest = Set(row.remote_digest.clone());
                let _ = active.update(&txn).await;
            }
        }
        let _ = txn.commit().await;
    }
}

/// Envia aviso de resultado/aprovação de um run.
pub async fn run_event(
    ctx: &AppContext,
    host_name: &str,
    moment: RunMoment,
    run: &image_update_runs::Model,
    cfg: &ImageUpdateSettings,
) {
    if !cfg.notify_channels {
        return;
    }
    let is_auto = !matches!(
        RunTrigger::parse(&run.trigger),
        Ok(RunTrigger::Manual | RunTrigger::Revert)
    );
    let should_send = match moment {
        RunMoment::Failed | RunMoment::RolledBack | RunMoment::AwaitingApproval => true,
        RunMoment::Succeeded => is_auto && cfg.notify_auto_success,
    };
    if !should_send {
        return;
    }
    let host_key = HostKey::agent(run.probe_id);
    let msg = run_message(moment, host_name, run);
    let url = host_url(&host_key);
    let tag = format!("image-update-run-{}", run.id);
    let action = if moment == RunMoment::AwaitingApproval {
        "Revisar atualização"
    } else {
        "Ver atualizações"
    };
    deliver(ctx, &msg, &url, &tag, action).await;
}

async fn deliver(
    ctx: &AppContext,
    message: &NotificationMessage,
    url: &str,
    tag: &str,
    action_title: &str,
) {
    let Ok(central) = Central::from_context(ctx) else {
        return;
    };
    central.notify(ctx, message).await;
    let payload = push_payload(url, tag, message, action_title);
    if let Err(error) = central.push_to_servers(&ctx.db, &payload).await {
        tracing::warn!(%error, tag, "Web Push de atualização de imagens falhou");
    }
}

#[cfg(test)]
mod tests {
    use chrono::Utc;

    use super::*;

    fn sample_run() -> image_update_runs::Model {
        let now = Utc::now().into();
        image_update_runs::Model {
            id: 42,
            probe_id: 12,
            container_name: "web".into(),
            project: Some("portal".into()),
            image: "nginx:alpine".into(),
            trigger: "ci".into(),
            status: "rolled_back".into(),
            batch_id: None,
            position: 0,
            from_image_id: None,
            to_image_id: None,
            from_digest: None,
            to_digest: None,
            expected_digest: None,
            revert_to: None,
            requested_by: Some("github:acme/web".into()),
            github_repository: Some("acme/web".into()),
            github_ref: Some("refs/heads/main".into()),
            commit_sha: None,
            operation_id: None,
            not_before: None,
            approved_by: None,
            error: Some("healthcheck expirou".into()),
            log: None,
            started_at: None,
            finished_at: None,
            created_at: now,
            updated_at: now,
        }
    }

    #[test]
    fn resumo_por_host_trata_singular_plural_e_link() {
        let host = HostKey::agent(12);
        let one = detected_summary(&host, "srv-01", &[("web", "nginx:alpine")]);
        assert_eq!(one.title, "1 atualização disponível em srv-01");
        assert_eq!(one.metadata["url"], "/docker/updates?host=agent-12");

        let three = detected_summary(
            &host,
            "srv-01",
            &[
                ("web", "nginx:alpine"),
                ("api", "ghcr.io/acme/api:latest"),
                ("worker", "ghcr.io/acme/worker:latest"),
            ],
        );
        assert_eq!(three.title, "3 atualizações disponíveis em srv-01");
        assert!(three.body.contains("web (nginx:alpine)"));
    }

    #[test]
    fn mensagens_de_run_cobrem_falha_rollback_e_aprovacao() {
        let run = sample_run();
        let rb = run_message(RunMoment::RolledBack, "srv-01", &run);
        assert_eq!(rb.severity, Severity::Warning);
        assert!(rb.body.contains("healthcheck expirou"));

        let fail = run_message(RunMoment::Failed, "srv-01", &run);
        assert_eq!(fail.severity, Severity::Critical);

        let approval = run_message(RunMoment::AwaitingApproval, "srv-01", &run);
        assert!(approval.title.contains("aguarda aprovação"));
        let payload = push_payload("/docker/updates?host=agent-12", "t", &approval, "Revisar");
        assert_eq!(payload["actions"][0]["title"], "Revisar");
    }
}
