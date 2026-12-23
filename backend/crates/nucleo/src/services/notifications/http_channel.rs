//! Envio HTTP compartilhado pelos canais de webhook (§8.9).

use std::sync::OnceLock;
use std::time::Duration;

use loco_rs::app::AppContext;
use reqwest::StatusCode;

use super::contracts::{ChannelOutcome, HttpChannelSpec, NotificationChannel, NotificationMessage};

/// Teto por entrega. Um webhook lento não pode segurar o ciclo do scheduler:
/// o alerta já está gravado, a notificação é o acessório.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// Um cliente por processo — abrir um por notificação descarta o pool de
/// conexões e o handshake TLS a cada alerta.
fn client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .build()
            .unwrap_or_default()
    })
}

/// Adapta qualquer [`HttpChannelSpec`] a um [`NotificationChannel`].
pub struct HttpNotificationChannel<S: HttpChannelSpec>(pub S);

#[async_trait::async_trait]
impl<S: HttpChannelSpec> NotificationChannel for HttpNotificationChannel<S> {
    fn name(&self) -> &str {
        self.0.name()
    }

    async fn send(&self, ctx: &AppContext, message: &NotificationMessage) -> bool {
        self.attempt(ctx, message).await == ChannelOutcome::Delivered
    }

    async fn attempt(&self, _ctx: &AppContext, message: &NotificationMessage) -> ChannelOutcome {
        if !self.0.is_configured() {
            return ChannelOutcome::Skipped;
        }
        let request = self.0.build_request(message);
        let mut builder = client().post(&request.url).json(&request.body);
        for (key, value) in &request.headers {
            builder = builder.header(key, value);
        }
        match builder.send().await {
            Ok(response) => {
                let status = response.status();
                if !status.is_success() {
                    tracing::warn!(
                        channel = self.0.name(),
                        %status,
                        "canal de notificação recusou a mensagem"
                    );
                }
                outcome_of(status)
            }
            Err(error) => {
                // A URL leva o segredo do canal (o token do bot, o webhook do
                // Discord) e o erro do cliente a traz por extenso.
                let error = error.without_url();
                tracing::warn!(channel = self.0.name(), %error, "erro ao enviar notificação");
                ChannelOutcome::Unreachable
            }
        }
    }
}

/// Limite de envio e erro do servidor passam; o resto dos 4xx é a mensagem ou
/// a configuração, e repetir daria no mesmo.
fn outcome_of(status: StatusCode) -> ChannelOutcome {
    if status.is_success() {
        ChannelOutcome::Delivered
    } else if status.is_server_error()
        || matches!(
            status,
            StatusCode::TOO_MANY_REQUESTS | StatusCode::REQUEST_TIMEOUT
        )
    {
        ChannelOutcome::Unreachable
    } else {
        ChannelOutcome::Rejected
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn so_o_que_pode_passar_e_repetido() {
        for (status, esperado) in [
            (204, ChannelOutcome::Delivered),
            (400, ChannelOutcome::Rejected),
            (404, ChannelOutcome::Rejected),
            (429, ChannelOutcome::Unreachable),
            (502, ChannelOutcome::Unreachable),
        ] {
            assert_eq!(
                outcome_of(StatusCode::from_u16(status).unwrap()),
                esperado,
                "{status}"
            );
        }
    }
}
