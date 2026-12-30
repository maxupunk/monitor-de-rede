//! O modelo de reserva de um provedor: quem responde quando o escolhido não
//! pode, para a pergunta não ficar sem resposta.

use std::time::Duration;

use reqwest::StatusCode;

#[derive(Debug, Clone, Copy)]
pub struct ModelFallback {
    /// Modelo que assume, no mesmo provedor e com a mesma chave.
    pub model: &'static str,
    /// Como o aviso ao usuário o chama.
    pub label: &'static str,
    /// Recusas que outro modelo do mesmo provedor resolve.
    pub statuses: &'static [StatusCode],
    /// Quanto esperar o início da resposta antes de trocar; `None` não troca
    /// por demora.
    pub patience: Option<Duration>,
}

impl ModelFallback {
    /// Se vale tentar a reserva depois de `failure` (`None` = não respondeu).
    #[must_use]
    pub fn covers(&self, model: &str, failure: Option<StatusCode>) -> bool {
        model != self.model && failure.is_none_or(|status| self.statuses.contains(&status))
    }

    /// O aviso de que outro modelo respondeu, e por quê.
    #[must_use]
    pub fn notice(&self, provider: &str, model: &str, failure: Option<StatusCode>) -> String {
        let reason = match failure {
            None => "demorou demais para responder",
            Some(StatusCode::NOT_FOUND) => "não estava disponível (404)",
            Some(StatusCode::TOO_MANY_REQUESTS) => "atingiu o limite de uso (429)",
            Some(_) => "estava sobrecarregado",
        };
        format!(
            "O modelo '{model}' {reason} no {provider}. A resposta foi gerada usando {}.",
            self.label
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn so_troca_na_recusa_coberta_e_nunca_por_ele_mesmo() {
        let fallback = ModelFallback {
            model: "reserva",
            label: "o reserva",
            statuses: &[StatusCode::SERVICE_UNAVAILABLE],
            patience: None,
        };
        assert!(fallback.covers("m1", Some(StatusCode::SERVICE_UNAVAILABLE)));
        assert!(fallback.covers("m1", None));
        assert!(!fallback.covers("m1", Some(StatusCode::UNAUTHORIZED)));
        assert!(!fallback.covers("reserva", Some(StatusCode::SERVICE_UNAVAILABLE)));
        assert!(fallback
            .notice("Google", "m1", Some(StatusCode::SERVICE_UNAVAILABLE))
            .contains("sobrecarregado"));
    }
}
