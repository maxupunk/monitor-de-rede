//! Canal Telegram (§8.9).
//!
//! O texto vai em HTML, e não no `Markdown` legado: lá o escape não vale dentro
//! do negrito, então `eth0_wan` no título chegava com a barra à mostra e um `*`
//! fazia o Telegram recusar a mensagem inteira.

use serde_json::json;

use super::{html_escape, truncate_chars};
use crate::services::notifications::contracts::{
    ChannelRequest, HttpChannelSpec, NotificationMessage, Severity,
};

/// O Telegram recusa texto acima de 4096 caracteres, contados sem as tags. O
/// que sobra dos dois tetos cobre o prefixo.
const MAX_TITLE_CHARS: usize = 256;
const MAX_BODY_CHARS: usize = 3_700;

pub struct TelegramChannel {
    bot_token: String,
    chat_id: String,
}

impl TelegramChannel {
    /// Lê `TELEGRAM_BOT_TOKEN` e `TELEGRAM_CHAT_ID` do ambiente.
    #[must_use]
    pub fn from_env() -> Self {
        Self {
            bot_token: std::env::var("TELEGRAM_BOT_TOKEN").unwrap_or_default(),
            chat_id: std::env::var("TELEGRAM_CHAT_ID").unwrap_or_default(),
        }
    }

    #[must_use]
    pub fn new(bot_token: impl Into<String>, chat_id: impl Into<String>) -> Self {
        Self {
            bot_token: bot_token.into(),
            chat_id: chat_id.into(),
        }
    }
}

impl HttpChannelSpec for TelegramChannel {
    fn name(&self) -> &str {
        "telegram"
    }

    fn is_configured(&self) -> bool {
        !self.bot_token.is_empty() && !self.chat_id.is_empty()
    }

    fn build_request(&self, message: &NotificationMessage) -> ChannelRequest {
        let text = format!(
            "{} <b>[{}] {}</b>\n\n{}",
            icon(message.severity),
            message.severity.as_str().to_uppercase(),
            html_escape(&truncate_chars(&message.title, MAX_TITLE_CHARS)),
            html_escape(&truncate_chars(&message.body, MAX_BODY_CHARS))
        );
        ChannelRequest {
            url: format!("https://api.telegram.org/bot{}/sendMessage", self.bot_token),
            body: json!({
                "chat_id": self.chat_id,
                "text": text,
                "parse_mode": "HTML",
            }),
            headers: Vec::new(),
        }
    }
}

/// A volta ao normal é `info`: chegar com a sirene do disparo confundia.
const fn icon(severity: Severity) -> &'static str {
    match severity {
        Severity::Critical => "🚨",
        Severity::Warning => "⚠️",
        Severity::Info => "ℹ️",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mensagem() -> NotificationMessage {
        NotificationMessage {
            title: "Dispositivo sem resposta".into(),
            body: "Roteador: sem resposta".into(),
            severity: Severity::Critical,
            metadata: json!({}),
        }
    }

    #[test]
    fn sem_token_ou_chat_o_canal_nao_tenta() {
        assert!(!TelegramChannel::new("", "").is_configured());
        assert!(!TelegramChannel::new("token", "").is_configured());
        assert!(TelegramChannel::new("token", "123").is_configured());
    }

    #[test]
    fn monta_o_payload_esperado_pelo_telegram() {
        let request = TelegramChannel::new("t", "42").build_request(&mensagem());
        assert_eq!(request.url, "https://api.telegram.org/bott/sendMessage");
        assert_eq!(request.body["chat_id"], "42");
        assert_eq!(request.body["parse_mode"], "HTML");
        assert_eq!(
            request.body["text"],
            "🚨 <b>[CRITICAL] Dispositivo sem resposta</b>\n\nRoteador: sem resposta"
        );
    }

    #[test]
    fn nome_com_marcacao_chega_como_foi_escrito() {
        let request = TelegramChannel::new("t", "42").build_request(&NotificationMessage {
            title: "eth0_wan *principal*".into(),
            body: "Switch <core> & AP".into(),
            severity: Severity::Info,
            metadata: json!({}),
        });
        assert_eq!(
            request.body["text"],
            "ℹ️ <b>[INFO] eth0_wan *principal*</b>\n\nSwitch &lt;core&gt; &amp; AP"
        );
    }

    #[test]
    fn mensagem_longa_cabe_no_limite_do_telegram() {
        let request = TelegramChannel::new("t", "42").build_request(&NotificationMessage {
            title: "t".repeat(1_000),
            body: "ã".repeat(10_000),
            severity: Severity::Critical,
            metadata: json!({}),
        });
        let texto = request.body["text"].as_str().unwrap();
        assert!(texto.chars().count() <= 4_096, "{}", texto.chars().count());
    }
}
