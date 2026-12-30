//! As rotas do OAuth que o **agente** chama, na raiz do host como o `/mcp`
//! (ADR 035): descoberta, registro e troca do código. A decisão da pessoa fica
//! em `/api/mcp/oauth/*`, atrás da sessão ([`crate::controllers`]).
//!
//! Valem as mesmas travas do `/mcp`: servidor ligado e origem permitida.

use axum::{
    extract::State,
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Form, Json, Router,
};
use chrono::Utc;
use loco_rs::app::AppContext;
use serde_json::{json, Value};

use netmonitor_core::{
    audit::AuditActor,
    shared::{errors::AppError, request_url},
};

use crate::{
    auth, events,
    oauth::{self, ExchangeError, RegistrationInput, TokenRequest},
    scopes::McpScope,
    settings::ENDPOINT_PATH,
    tokens,
};

/// Descoberta do recurso protegido (RFC 9728).
const RESOURCE_METADATA_PATH: &str = "/.well-known/oauth-protected-resource";
/// Descoberta do servidor de autorização (RFC 8414).
const SERVER_METADATA_PATH: &str = "/.well-known/oauth-authorization-server";
/// A tela da SPA em que a pessoa decide.
const AUTHORIZE_PATH: &str = "/mcp/authorize";
const TOKEN_PATH: &str = "/mcp/oauth/token";
const REGISTER_PATH: &str = "/mcp/oauth/register";

/// O desafio do `401` do `/mcp`: é por ele que o agente acha o OAuth.
#[must_use]
pub fn challenge(headers: &HeaderMap) -> String {
    format!(
        "Bearer realm=\"netmonitor-mcp\", resource_metadata=\"{}{RESOURCE_METADATA_PATH}{ENDPOINT_PATH}\"",
        request_url::base_url(headers)
    )
}

fn scope_ids() -> Vec<&'static str> {
    McpScope::ALL.into_iter().map(McpScope::id).collect()
}

/// As respostas dependem do endereço de quem pediu e podem levar segredo.
fn no_store(status: StatusCode, body: Value) -> Response {
    (status, [(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
}

fn oauth_error(status: StatusCode, code: &str, description: &str) -> Response {
    no_store(
        status,
        json!({ "error": code, "error_description": description }),
    )
}

async fn resource_metadata(State(ctx): State<AppContext>, headers: HeaderMap) -> Response {
    if let Err(error) = auth::admit_origin(&ctx, &headers).await {
        return error.into_response();
    }
    let base = request_url::base_url(&headers);
    no_store(
        StatusCode::OK,
        json!({
            "resource": format!("{base}{ENDPOINT_PATH}"),
            "resource_name": "NetMonitor",
            "authorization_servers": [base],
            "scopes_supported": scope_ids(),
            "bearer_methods_supported": ["header"],
        }),
    )
}

async fn server_metadata(State(ctx): State<AppContext>, headers: HeaderMap) -> Response {
    if let Err(error) = auth::admit_origin(&ctx, &headers).await {
        return error.into_response();
    }
    let base = request_url::base_url(&headers);
    no_store(
        StatusCode::OK,
        json!({
            "issuer": base,
            "authorization_endpoint": format!("{base}{AUTHORIZE_PATH}"),
            "token_endpoint": format!("{base}{TOKEN_PATH}"),
            "registration_endpoint": format!("{base}{REGISTER_PATH}"),
            "scopes_supported": scope_ids(),
            "response_types_supported": ["code"],
            "grant_types_supported": ["authorization_code"],
            "code_challenge_methods_supported": ["S256"],
            "token_endpoint_auth_methods_supported": ["none"],
        }),
    )
}

async fn register(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Json(input): Json<RegistrationInput>,
) -> Response {
    let admitted = match auth::admit_origin(&ctx, &headers).await {
        Ok(origin) => auth::count_attempt("register", &origin),
        Err(error) => Err(error),
    };
    if let Err(error) = admitted {
        return error.into_response();
    }
    match oauth::register(&input) {
        Ok((client_id, client)) => no_store(
            StatusCode::CREATED,
            json!({
                "client_id": client_id,
                "client_id_issued_at": Utc::now().timestamp(),
                "client_name": client.name,
                "redirect_uris": client.redirect_uris,
                "grant_types": ["authorization_code"],
                "response_types": ["code"],
                "token_endpoint_auth_method": "none",
            }),
        ),
        Err(AppError::Validation(message)) => {
            oauth_error(StatusCode::BAD_REQUEST, "invalid_redirect_uri", &message)
        }
        Err(error) => error.into_response(),
    }
}

async fn token(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Form(input): Form<TokenRequest>,
) -> Response {
    let origin = match auth::admit_origin(&ctx, &headers).await {
        Ok(origin) => origin,
        Err(error) => return error.into_response(),
    };
    if let Err(error) = auth::count_attempt("token", &origin) {
        return error.into_response();
    }
    match oauth::exchange(&ctx.db, &input, Utc::now()).await {
        Ok((row, user, secret)) => {
            tokens::audit_created(
                &ctx.db,
                AuditActor::from_user_id(user.id, &headers),
                &row,
                "por conexão autorizada na tela",
            )
            .await;
            events::publish_changed(&ctx);
            let scopes: Vec<&str> = tokens::scopes_of(&row)
                .into_iter()
                .map(McpScope::id)
                .collect();
            no_store(
                StatusCode::OK,
                json!({
                    "access_token": secret,
                    "token_type": "Bearer",
                    "expires_in": (row.expires_at.to_utc() - Utc::now()).num_seconds(),
                    "scope": scopes.join(" "),
                }),
            )
        }
        Err(error @ ExchangeError::UnsupportedGrant) => oauth_error(
            StatusCode::BAD_REQUEST,
            "unsupported_grant_type",
            &error.to_string(),
        ),
        Err(error @ ExchangeError::InvalidGrant) => {
            oauth_error(StatusCode::BAD_REQUEST, "invalid_grant", &error.to_string())
        }
        Err(ExchangeError::App(error)) => error.into_response(),
    }
}

/// As rotas de raiz do OAuth. A descoberta também responde com o `/mcp` no fim
/// do caminho: a especificação do MCP manda tentar assim primeiro.
pub fn routes() -> Router<AppContext> {
    Router::new()
        .route(RESOURCE_METADATA_PATH, get(resource_metadata))
        .route(
            &format!("{RESOURCE_METADATA_PATH}{ENDPOINT_PATH}"),
            get(resource_metadata),
        )
        .route(SERVER_METADATA_PATH, get(server_metadata))
        .route(
            &format!("{SERVER_METADATA_PATH}{ENDPOINT_PATH}"),
            get(server_metadata),
        )
        .route(REGISTER_PATH, post(register))
        .route(TOKEN_PATH, post(token))
}
