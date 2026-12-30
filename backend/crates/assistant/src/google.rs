//! Google Gemini: catálogo de modelos da conta e o que a API dele tem de
//! próprio no protocolo compatível com OpenAI.
//!
//! O chat usa o endpoint compatível (`/v1beta/openai`); a lista vem da API
//! nativa (`/v1beta/models`), a única que informa nome de exibição, descrição
//! e janela de contexto. A chave vai sempre em cabeçalho, nunca na URL.

use std::{collections::HashMap, sync::OnceLock, time::Duration};

use async_trait::async_trait;
use serde_json::{json, Value};

use reqwest::StatusCode;

use crate::{
    context_window::sources::{LearnedWindow, WindowLookup},
    drivers::fallback::ModelFallback,
    dtos::{CloudModelItem, CloudModelsResponse},
};

/// API nativa: lista os modelos.
pub const NATIVE_BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta";
/// O mesmo serviço no protocolo da OpenAI: o chat.
pub const OPENAI_BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta/openai";
/// Flash estável: ferramentas, 1M de contexto e camada gratuita.
pub const DEFAULT_MODEL: &str = "gemini-3.8-flash";

/// Os indicados para o Assistente, na ordem da tela.
const RECOMMENDED: [&str; 2] = [DEFAULT_MODEL, LITE_MODEL];
/// O leve: responde mesmo quando o padrão está lotado.
const LITE_MODEL: &str = "gemini-3.5-flash-lite";
/// Na camada gratuita o Google recusa por lotação (`503`), deixa o pedido sem
/// resposta e lista modelos que a chave não usa (`404`, `429`).
pub const FALLBACK: ModelFallback = ModelFallback {
    model: LITE_MODEL,
    label: "o Gemini 3.5 Flash-Lite",
    statuses: &[
        StatusCode::SERVICE_UNAVAILABLE,
        StatusCode::TOO_MANY_REQUESTS,
        StatusCode::NOT_FOUND,
    ],
    patience: Some(Duration::from_secs(25)),
};
/// Modelos com camada gratuita na tabela de preços do Google (2026-12). A API
/// não informa preço.
const FREE_TIER: [&str; 4] = [
    DEFAULT_MODEL,
    "gemini-3.6-flash",
    LITE_MODEL,
    "gemini-3.1-flash-lite",
];
/// Variantes que não conversam por texto com ferramentas.
const NOT_CHAT: [&str; 13] = [
    "image",
    "nano-banana",
    "omni",
    "tts",
    "audio",
    "live",
    "embedding",
    "robotics",
    "computer-use",
    "customtools",
    "deep-research",
    "transcribe",
    "translate",
];
/// Assinatura que o Google documenta para uma chamada de ferramenta que não
/// saiu do modelo (a consulta que a tela antecipa, ou a de outro provedor).
const SKIP_SIGNATURE: &str = "skip_thought_signature_validator";

fn http() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap_or_default()
    })
}

/// O raciocínio do Gemini não desliga: pede-se o menor nível aceito por todos.
/// O Gemma, no mesmo endpoint, não tem esse parâmetro.
#[must_use]
pub fn reasoning_effort(model: &str) -> Option<&'static str> {
    model.starts_with("gemini-").then_some("low")
}

/// Se a recusa por cota é de um modelo sem uso gratuito (limite zero), e não
/// de um limite que passa com o tempo.
#[must_use]
pub fn needs_billing(body: &str) -> bool {
    body.contains("free_tier") && body.contains("limit: 0,")
}

fn is_chat_model(id: &str, entry: &Value) -> bool {
    let generates = entry["supportedGenerationMethods"]
        .as_array()
        .is_none_or(|methods| methods.iter().any(|method| method == "generateContent"));
    generates
        && (id.starts_with("gemini-") || id.starts_with("gemma-"))
        && !NOT_CHAT.iter().any(|marker| id.contains(marker))
}

fn catalog_entries(catalog: &Value) -> impl Iterator<Item = (&str, &Value)> {
    catalog["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let name = entry["name"].as_str()?;
            Some((name.strip_prefix("models/").unwrap_or(name), entry))
        })
}

fn model_item(
    id: &str,
    name: &str,
    description: Option<&str>,
    window: Option<u64>,
) -> CloudModelItem {
    CloudModelItem {
        id: id.to_owned(),
        name: name.to_owned(),
        is_free: FREE_TIER.contains(&id),
        description: description.map(str::to_owned),
        context_length: window,
        supports_tools: id.starts_with("gemini-").then_some(true),
        recommended: RECOMMENDED.contains(&id),
    }
}

/// Os modelos de chat do catálogo: os recomendados, os com camada gratuita e o
/// resto, do mais novo para o mais antigo.
#[must_use]
pub fn parse_models(catalog: &Value) -> Vec<CloudModelItem> {
    let mut models: Vec<CloudModelItem> = catalog_entries(catalog)
        .filter(|(id, entry)| is_chat_model(id, entry))
        .map(|(id, entry)| {
            model_item(
                id,
                entry["displayName"].as_str().unwrap_or(id),
                entry["description"].as_str(),
                entry["inputTokenLimit"]
                    .as_u64()
                    .filter(|tokens| *tokens > 0),
            )
        })
        .collect();
    let rank = |id: &str| {
        RECOMMENDED
            .iter()
            .position(|recommended| *recommended == id)
            .unwrap_or(RECOMMENDED.len())
    };
    models.sort_by(|a, b| {
        rank(&a.id)
            .cmp(&rank(&b.id))
            .then(b.is_free.cmp(&a.is_free))
            .then_with(|| b.id.cmp(&a.id))
    });
    models
}

/// Os recomendados, para a tela ter o que mostrar antes da chave.
#[must_use]
pub fn curated_models() -> Vec<CloudModelItem> {
    vec![
        model_item(
            RECOMMENDED[0],
            "Gemini 3.8 Flash",
            Some("Equilíbrio entre qualidade e velocidade para o dia a dia"),
            Some(1_048_576),
        ),
        model_item(
            RECOMMENDED[1],
            "Gemini 3.5 Flash-Lite",
            Some("O mais rápido e econômico"),
            Some(1_048_576),
        ),
    ]
}

/// O motivo da recusa, com o que fazer. O Google responde chave inválida com
/// `400`, e não `401`.
fn refusal(status: reqwest::StatusCode, body: &str) -> String {
    match status.as_u16() {
        400 | 401 => "O Google não aceitou esta chave. Confira se copiou a chave inteira; uma chave recém-criada pode levar cerca de um minuto para valer.".into(),
        403 => "O Google recusou esta chave: ela está bloqueada ou não tem permissão para a API do Gemini. Crie outra no Google AI Studio.".into(),
        429 => "O Google limitou as consultas desta chave. Espere um pouco e tente de novo.".into(),
        _ => {
            tracing::warn!(%status, body = %body.chars().take(300).collect::<String>(), "Gemini recusou a lista de modelos");
            format!("O Google respondeu HTTP {status} ao listar os modelos. Tente de novo em instantes.")
        }
    }
}

/// O catálogo da conta em `base_url`.
async fn fetch_catalog(base_url: &str, api_key: &str) -> Result<Value, String> {
    let response = http()
        .get(format!("{}/models", base_url.trim_end_matches('/')))
        .query(&[("pageSize", "1000")])
        .header("x-goog-api-key", api_key.trim())
        .send()
        .await
        .map_err(|error| format!("Não foi possível conectar ao Google: {error}"))?;
    let status = response.status();
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        return Err(refusal(status, &body));
    }
    response
        .json()
        .await
        .map_err(|error| format!("Falha ao interpretar a resposta do Google: {error}"))
}

/// Os modelos que a chave alcança. Sem chave, ou recusada, a tela recebe os
/// recomendados e o motivo.
pub async fn list_models(base_url: &str, api_key: Option<&str>) -> CloudModelsResponse {
    let result = match api_key.filter(|key| !key.trim().is_empty()) {
        Some(key) => fetch_catalog(base_url, key).await,
        None => Err("Informe a chave de API do Google para ver os modelos da sua conta.".into()),
    };
    match result {
        Ok(catalog) => CloudModelsResponse {
            models: parse_models(&catalog),
            is_online: true,
            error_message: None,
        },
        Err(message) => CloudModelsResponse {
            models: curated_models(),
            is_online: false,
            error_message: Some(message),
        },
    }
}

/// A janela de contexto (`inputTokenLimit`) dos modelos da conta.
pub struct GoogleLookup {
    pub base_url: String,
    pub api_key: String,
}

#[async_trait]
impl WindowLookup for GoogleLookup {
    fn cache_key(&self) -> String {
        format!("google:{}", self.base_url)
    }

    async fn fetch(&self, _model: &str) -> HashMap<String, LearnedWindow> {
        let Ok(catalog) = fetch_catalog(&self.base_url, &self.api_key).await else {
            return HashMap::new();
        };
        catalog_entries(&catalog)
            .filter_map(|(id, entry)| {
                let tokens = entry["inputTokenLimit"]
                    .as_u64()
                    .filter(|tokens| *tokens > 0)?;
                Some((id.to_owned(), LearnedWindow::confident(tokens)))
            })
            .collect()
    }
}

/// O Gemini 3+ recusa (`400`) o histórico em que a primeira chamada de
/// ferramenta de uma rodada vem sem a assinatura do raciocínio. A que o modelo
/// mandou volta como veio (`AiToolCall::extra_content`); a que não saiu dele
/// recebe a assinatura documentada para esse caso.
pub fn fill_thought_signatures(messages: &mut Value) {
    for message in messages.as_array_mut().into_iter().flatten() {
        let Some(first) = message
            .get_mut("tool_calls")
            .and_then(Value::as_array_mut)
            .and_then(|calls| calls.first_mut())
        else {
            continue;
        };
        if first
            .pointer("/extra_content/google/thought_signature")
            .is_none()
        {
            first["extra_content"] = json!({ "google": { "thought_signature": SKIP_SIGNATURE } });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalogo_traz_so_modelos_de_chat_com_os_recomendados_na_frente() {
        let catalog = json!({ "models": [
            { "name": "models/gemini-9-pro", "displayName": "Gemini 9 Pro",
              "inputTokenLimit": 2_000_000, "supportedGenerationMethods": ["generateContent"] },
            { "name": "models/gemini-3.6-flash", "supportedGenerationMethods": ["generateContent"] },
            { "name": "models/gemini-3.5-flash-lite", "supportedGenerationMethods": ["generateContent"] },
            { "name": "models/gemini-3.8-flash", "displayName": "Gemini 3.8 Flash",
              "inputTokenLimit": 1_048_576, "supportedGenerationMethods": ["generateContent"] },
            { "name": "models/gemini-3.8-flash-tts", "supportedGenerationMethods": ["generateContent"] },
            { "name": "models/gemini-nano-banana-3", "supportedGenerationMethods": ["generateContent"] },
            { "name": "models/gemini-omni-1.2-flash", "supportedGenerationMethods": ["generateContent"] },
            { "name": "models/gemini-embedding-2", "supportedGenerationMethods": ["embedContent"] },
            { "name": "models/veo-4", "supportedGenerationMethods": ["predictLongRunning"] }
        ]});
        let models = parse_models(&catalog);
        let ids: Vec<&str> = models.iter().map(|model| model.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "gemini-3.8-flash",
                "gemini-3.5-flash-lite",
                "gemini-3.6-flash",
                "gemini-9-pro"
            ]
        );
        assert_eq!(models[0].name, "Gemini 3.8 Flash");
        assert_eq!(models[0].context_length, Some(1_048_576));
        assert!(models[0].recommended && models[0].is_free);
        assert_eq!(models[2].name, "gemini-3.6-flash", "sem nome vale o id");
        assert!(!models[3].is_free);
    }

    #[test]
    fn assinatura_do_modelo_e_mantida_e_a_ausente_e_preenchida() {
        let mut messages = json!([
            { "role": "user", "content": "oi" },
            { "role": "assistant", "tool_calls": [
                { "id": "a", "extra_content": { "google": { "thought_signature": "real" } } },
                { "id": "b" }
            ]},
            { "role": "assistant", "tool_calls": [{ "id": "tela-1" }] }
        ]);
        fill_thought_signatures(&mut messages);
        let signature = |message: usize, call: usize| {
            messages[message]["tool_calls"][call]["extra_content"]["google"]["thought_signature"]
                .as_str()
                .map(str::to_owned)
        };
        assert_eq!(signature(1, 0).as_deref(), Some("real"));
        assert_eq!(signature(1, 1), None, "só a primeira da rodada leva");
        assert_eq!(signature(2, 0).as_deref(), Some(SKIP_SIGNATURE));
        assert!(messages[0].get("tool_calls").is_none());
    }

    #[test]
    fn raciocinio_so_e_pedido_a_quem_tem() {
        assert_eq!(reasoning_effort("gemini-3.8-flash"), Some("low"));
        assert_eq!(reasoning_effort("gemma-4-31b-it"), None);
    }

    #[tokio::test]
    async fn chave_vai_no_cabecalho_e_a_recusa_e_explicada() {
        use axum::{
            extract::Request, http::StatusCode, response::IntoResponse, routing::get, Json,
        };

        let app = axum::Router::new().route(
            "/models",
            get(|request: Request| async move {
                assert!(!request.uri().to_string().contains("segredo"));
                if request
                    .headers()
                    .get("x-goog-api-key")
                    .is_some_and(|key| key == "segredo")
                {
                    Json(json!({ "models": [{ "name": "models/gemini-3.8-flash" }] }))
                        .into_response()
                } else {
                    (StatusCode::BAD_REQUEST, "API key not valid").into_response()
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });

        let accepted = list_models(&base, Some(" segredo ")).await;
        assert!(accepted.is_online);
        assert_eq!(accepted.models.len(), 1);

        let refused = list_models(&base, Some("errada")).await;
        assert!(!refused.is_online);
        assert!(refused
            .error_message
            .unwrap()
            .contains("não aceitou esta chave"));
        assert_eq!(
            refused.models.len(),
            2,
            "a tela continua com o que escolher"
        );

        assert!(!list_models(&base, None).await.is_online);
    }
}
