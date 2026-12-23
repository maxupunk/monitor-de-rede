//! Cliente HTTP de envio de notificações Web Push para serviços remotos (RFC 8030).

use reqwest::header::{HeaderMap, HeaderValue, CONTENT_ENCODING, CONTENT_TYPE};
use serde_json::Value;
use std::{sync::OnceLock, time::Duration};
use tracing::{debug, warn};

use super::crypto::{build_vapid_header, encrypt_payload, SubscriptionKeys, VapidKeyPair};
use crate::services::shared::errors::{AppError, AppResult};

static WEBPUSH_HTTP_CLIENT: OnceLock<reqwest::Client> = OnceLock::new();

fn http_client() -> AppResult<&'static reqwest::Client> {
    if let Some(client) = WEBPUSH_HTTP_CLIENT.get() {
        return Ok(client);
    }
    let built = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| AppError::Internal(anyhow::anyhow!("Erro ao criar cliente HTTP: {e}")))?;
    Ok(WEBPUSH_HTTP_CLIENT.get_or_init(|| built))
}

/// Desfecho do envio de uma notificação Web Push.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushOutcome {
    /// Entregue com sucesso ao Push Service do navegador (201 Created / 200 OK / 202 Accepted).
    Success,
    /// A subscrição expirou ou foi cancelada pelo operador (404 Not Found ou 410 Gone).
    Expired,
}

/// Envia uma notificação Web Push encriptada com VAPID para o endpoint do navegador.
///
/// # Errors
///
/// Retorna erro em caso de falha de cifragem, cabeçalho VAPID inválido ou erro de transporte HTTP.
pub async fn send_push(
    endpoint: &str,
    subscription: &SubscriptionKeys,
    vapid: &VapidKeyPair,
    payload: &Value,
) -> AppResult<PushOutcome> {
    let payload_bytes = serde_json::to_vec(payload)
        .map_err(|e| AppError::bad_request(format!("Erro ao serializar payload JSON: {e}")))?;

    let encrypted_body = encrypt_payload(subscription, &payload_bytes)?;

    let now = chrono::Utc::now().timestamp();
    let expiration = now + 12 * 3600; // 12 horas de validade no token JWT VAPID
    let auth_header = build_vapid_header(vapid, endpoint, expiration)?;

    let mut headers = HeaderMap::new();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    headers.insert(CONTENT_ENCODING, HeaderValue::from_static("aes128gcm"));
    headers.insert("TTL", HeaderValue::from_static("86400"));
    headers.insert("Urgency", HeaderValue::from_static("high"));
    headers.insert(
        reqwest::header::AUTHORIZATION,
        HeaderValue::from_str(&auth_header)
            .map_err(|e| AppError::Internal(anyhow::anyhow!("Header VAPID inválido: {e}")))?,
    );

    let client = http_client()?;

    let res = client
        .post(endpoint)
        .headers(headers)
        .body(encrypted_body)
        .send()
        .await
        .map_err(|e| {
            AppError::Internal(anyhow::anyhow!(
                "Erro de rede ao enviar Web Push: {}",
                e.without_url()
            ))
        })?;

    // Só o servidor vai ao log: o caminho do endereço é o que permite enviar
    // ao navegador inscrito.
    let parsed = reqwest::Url::parse(endpoint).ok();
    let host = parsed
        .as_ref()
        .and_then(reqwest::Url::host_str)
        .unwrap_or_default();
    let status = res.status();
    if status.is_success() {
        debug!(host, %status, "Web Push entregue ao Push Service com sucesso");
        Ok(PushOutcome::Success)
    } else if status == reqwest::StatusCode::GONE || status == reqwest::StatusCode::NOT_FOUND {
        debug!(host, %status, "Subscrição Web Push expirada ou cancelada");
        Ok(PushOutcome::Expired)
    } else {
        let err_body = res.text().await.unwrap_or_default();
        warn!(host, %status, err_body = %err_body, "Push Service rejeitou a requisição");
        Err(AppError::Internal(anyhow::anyhow!(
            "Push Service retornou status {}: {}",
            status,
            err_body
        )))
    }
}
