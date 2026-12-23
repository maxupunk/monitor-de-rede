//! Canal de notificação Web Push (PWA / segundo plano).
//!
//! Entrega alertas em tempo real para os navegadores e dispositivos móveis inscritos,
//! funcionando mesmo quando a aba ou o aplicativo PWA estiver fechado.

use loco_rs::app::AppContext;
use netmonitor_core::areas::Area;
use serde_json::json;
use tracing::{debug, warn};

use super::{
    super::contracts::{ChannelOutcome, NotificationChannel, NotificationMessage},
    truncate_bytes,
};
use crate::services::webpush::{deliver, Audience, Delivery};

/// Teto do título e do corpo, em bytes. O serviço de push aceita 4079 bytes de
/// payload cifrado, com o JSON e os metadados: o resumo de um site inteiro
/// passava disso e não chegava a ninguém.
const MAX_TITLE_BYTES: usize = 300;
const MAX_BODY_BYTES: usize = 1_500;

pub struct WebPushChannel;

impl Default for WebPushChannel {
    fn default() -> Self {
        Self::new()
    }
}

impl WebPushChannel {
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

#[async_trait::async_trait]
impl NotificationChannel for WebPushChannel {
    fn name(&self) -> &str {
        "webpush"
    }

    async fn send(&self, ctx: &AppContext, message: &NotificationMessage) -> bool {
        self.attempt(ctx, message).await == ChannelOutcome::Delivered
    }

    async fn attempt(&self, ctx: &AppContext, message: &NotificationMessage) -> ChannelOutcome {
        let target_url = message
            .metadata
            .get("url")
            .and_then(serde_json::Value::as_str)
            .filter(|url| !url.is_empty())
            .unwrap_or("/alerts");
        let tag = message
            .metadata
            .get("tag")
            .and_then(serde_json::Value::as_str)
            .filter(|tag| !tag.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| format!("alert-{}", chrono::Utc::now().timestamp_millis()));

        let mut payload = json!({
            "title": truncate_bytes(&message.title, MAX_TITLE_BYTES),
            "body": truncate_bytes(&message.body, MAX_BODY_BYTES),
            "severity": message.severity.as_str(),
            "icon": "/icons/Icon-192.png",
            "badge": "/icons/Icon-192.png",
            "tag": tag,
            "data": {
                "url": target_url,
                "severity": message.severity.as_str(),
                "metadata": message.metadata
            }
        });
        if let Some(actions) = message
            .metadata
            .get("actions")
            .filter(|value| value.is_array())
        {
            payload["actions"] = actions.clone();
        }

        // Alerta de área só a quem tem acesso a ela (ADR 019); o do Núcleo, a
        // todos.
        let audience = message
            .metadata
            .get("area")
            .and_then(serde_json::Value::as_str)
            .and_then(Area::from_id)
            .filter(|area| area.is_optional())
            .map_or(Audience::Everyone, Audience::WithAccessTo);
        match deliver(&ctx.db, audience, &payload).await {
            Ok(delivery) => {
                debug!(
                    delivered = delivery.sent,
                    total = delivery.subscriptions,
                    pruned = delivery.expired_pruned,
                    title = %message.title,
                    "Notificações Web Push despachadas"
                );
                outcome_of(delivery)
            }
            Err(error) => {
                warn!(%error, "Falha ao despachar Web Push");
                ChannelOutcome::Unreachable
            }
        }
    }
}

/// Sem navegador inscrito — ou só com inscrição já cancelada — não havia a quem
/// entregar.
fn outcome_of(delivery: Delivery) -> ChannelOutcome {
    if delivery.sent > 0 {
        ChannelOutcome::Delivered
    } else if delivery.subscriptions > delivery.expired_pruned {
        ChannelOutcome::Unreachable
    } else {
        ChannelOutcome::Skipped
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn so_ha_falha_quando_havia_a_quem_entregar() {
        let entrega = |subscriptions, sent, expired_pruned| Delivery {
            subscriptions,
            sent,
            expired_pruned,
        };
        assert_eq!(outcome_of(entrega(0, 0, 0)), ChannelOutcome::Skipped);
        assert_eq!(outcome_of(entrega(2, 0, 2)), ChannelOutcome::Skipped);
        assert_eq!(outcome_of(entrega(2, 0, 1)), ChannelOutcome::Unreachable);
        assert_eq!(outcome_of(entrega(2, 1, 0)), ChannelOutcome::Delivered);
    }
}
