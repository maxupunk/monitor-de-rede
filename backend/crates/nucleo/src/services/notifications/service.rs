//! Entrega de uma notificação a todos os canais configurados (§8.9).

use std::collections::HashMap;

use loco_rs::app::AppContext;

use super::{
    channels::{
        discord::DiscordChannel, email::EmailChannel, telegram::TelegramChannel,
        webhook::WebhookChannel, webpush::WebPushChannel,
    },
    contracts::{ChannelOutcome, NotificationChannel, NotificationMessage},
    http_channel::HttpNotificationChannel,
};

/// O destino da mensagem, somados os canais.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    /// Chegou a algum canal — ou não há canal nenhum a quem entregar.
    Done,
    /// Nenhum canal aceitou, e pelo menos um pode aceitar depois.
    Retry,
    /// Nenhum canal aceitou, e repetir não mudaria isso.
    Rejected,
}

impl Delivery {
    /// Um canal que recebeu basta: o operador foi avisado, e repetir para todos
    /// duplicaria a mensagem em quem já a tem. O canal que falhou tem a fila
    /// dele ([`super::redelivery`]).
    #[must_use]
    pub fn of(outcomes: &[ChannelOutcome]) -> Self {
        if outcomes.contains(&ChannelOutcome::Delivered) {
            Self::Done
        } else if outcomes.contains(&ChannelOutcome::Unreachable) {
            Self::Retry
        } else if outcomes.contains(&ChannelOutcome::Rejected) {
            Self::Rejected
        } else {
            Self::Done
        }
    }
}

/// Despachante de notificações.
///
/// Os canais são montados a partir do ambiente. Quem não tiver token/URL
/// responde `false` sem tentar, então uma instalação que só usa Telegram não
/// paga nada pelos outros três.
pub struct NotificationService {
    channels: Vec<Box<dyn NotificationChannel>>,
}

impl Default for NotificationService {
    fn default() -> Self {
        Self::with_default_channels()
    }
}

impl NotificationService {
    /// Os canais de notificação do sistema (e-mail, telegram, discord, webhook e webpush).
    #[must_use]
    pub fn with_default_channels() -> Self {
        Self {
            channels: vec![
                Box::new(EmailChannel::from_env()),
                Box::new(HttpNotificationChannel(TelegramChannel::from_env())),
                Box::new(HttpNotificationChannel(DiscordChannel::from_env())),
                Box::new(HttpNotificationChannel(WebhookChannel::from_env())),
                Box::new(WebPushChannel::new()),
            ],
        }
    }

    /// Serviço sem canal algum — base para testes e para quem quer registrar
    /// só o que interessa.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            channels: Vec::new(),
        }
    }

    #[must_use]
    pub fn with_channel(mut self, channel: Box<dyn NotificationChannel>) -> Self {
        self.channels.push(channel);
        self
    }

    /// Entrega a mensagem a todos os canais.
    ///
    /// Não devolve erro: a falha de um canal **nunca** propaga (§8.9). O alerta
    /// já está gravado no banco quando chegamos aqui — deixar a exceção subir
    /// desfaria o trabalho útil por causa do acessório.
    pub async fn notify(&self, ctx: &AppContext, message: &NotificationMessage) {
        self.attempt_all(ctx, message, &HashMap::new()).await;
    }

    /// Como [`Self::notify`], dizendo o que aconteceu em cada canal — para quem
    /// tem a mensagem guardada e pode repetir (o outbox). Os canais que são chave
    /// de `except` não são tentados.
    pub async fn attempt_all(
        &self,
        ctx: &AppContext,
        message: &NotificationMessage,
        except: &HashMap<String, bool>,
    ) -> Vec<(String, ChannelOutcome)> {
        let deliveries = futures::future::join_all(
            self.channels
                .iter()
                .filter(|channel| !except.contains_key(channel.name()))
                .map(|channel| async move {
                    let outcome = channel.attempt(ctx, message).await;
                    (channel.name().to_string(), outcome)
                }),
        )
        .await;
        for (channel, outcome) in &deliveries {
            tracing::debug!(
                channel,
                ?outcome,
                title = %message.title,
                "notificação processada"
            );
        }
        deliveries
    }

    /// Tenta um canal só. O que não existe mais responde como não configurado.
    pub async fn attempt_one(
        &self,
        ctx: &AppContext,
        message: &NotificationMessage,
        name: &str,
    ) -> ChannelOutcome {
        match self.channels.iter().find(|channel| channel.name() == name) {
            Some(channel) => channel.attempt(ctx, message).await,
            None => ChannelOutcome::Skipped,
        }
    }
}
