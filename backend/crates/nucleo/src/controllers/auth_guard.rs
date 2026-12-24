//! Camada única de autenticação para as rotas de negócio.
//!
//! A validação usa o extractor JWT nativo do Loco (cabeçalho `Authorization`).
//! Os streams aceitam também o bilhete de uso único do navegador
//! ([`crate::services::auth::stream_ticket`]).
//!
//! É aqui que a sessão em uso se renova: a resposta de qualquer requisição leva
//! o token novo quando já é hora ([`session::renewed_token`]).

use axum::{
    extract::{Request, State},
    http::{header, request::Parts, HeaderValue, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
};
use chrono::Utc;
use loco_rs::{app::AppContext, auth::jwt::UserClaims, controller::extractor::auth};
use netmonitor_core::{
    areas::AreaPolicies,
    roles::AreaAccess,
    shared::stream_token::{LegacyTokenPresented, PresentedTicket},
};
use std::{collections::BTreeMap, str::FromStr};

use crate::services::{
    auth::{
        session::{self, SessionClaims, RENEWED_TOKEN_HEADER},
        stream_ticket::StreamTickets,
    },
    users::{request_is_allowed, Role},
};

pub use netmonitor_core::audit::AUTHENTICATED_USER_HEADER;

/// A sessão da requisição, e se ela veio de um bilhete.
fn session_of_request(ctx: &AppContext, parts: &mut Parts) -> Result<(UserClaims, bool), String> {
    if let Some(PresentedTicket(ticket)) = parts.extensions.remove::<PresentedTicket>() {
        return StreamTickets::from_context(ctx)
            .and_then(|tickets| tickets.redeem(&ticket, Utc::now()))
            .map(|claims| (claims, true))
            .map_err(|error| format!("bilhete recusado: {error}"));
    }
    auth::extract_jwt_from_request_parts(parts, ctx)
        .map(|jwt| (jwt.claims, false))
        .map_err(|error| error.to_string())
}

/// Põe o token renovado na resposta, que não pode ficar em cache nenhum.
pub fn with_renewed_token(mut response: Response, token: Option<String>) -> Response {
    let Some(mut value) = token.and_then(|token| HeaderValue::from_str(&token).ok()) else {
        return response;
    };
    // O stream não é lido por quem guarda a sessão, e o `no-transform` dele
    // precisa ficar.
    let is_stream = response
        .headers()
        .get(header::CONTENT_TYPE)
        .is_some_and(|kind| kind.as_bytes().starts_with(b"text/event-stream"));
    if is_stream {
        return response;
    }
    value.set_sensitive(true);
    let headers = response.headers_mut();
    headers.insert(RENEWED_TOKEN_HEADER, value);
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

pub async fn require_jwt(
    State(ctx): State<AppContext>,
    mut request: Request,
    next: Next,
) -> Response {
    let (mut parts, body) = request.into_parts();
    let (claims, from_ticket) = match session_of_request(&ctx, &mut parts) {
        Ok(session) => session,
        Err(error) => {
            // A aba da versão anterior tenta de novo a cada 30 s, até alguém a
            // recarregar: como aviso, encheria o log.
            if parts.extensions.get::<LegacyTokenPresented>().is_some() {
                tracing::debug!(path = %parts.uri.path(), "aba aberta antes da atualização: precisa ser recarregada");
            } else {
                tracing::warn!(%error, path = %parts.uri.path(), "requisição de negócio sem JWT válido");
            }
            return (
                StatusCode::UNAUTHORIZED,
                axum::Json(serde_json::json!({ "message": "Não autenticado" })),
            )
                .into_response();
        }
    };

    let user = match session::user_of(&ctx.db, &claims).await {
        Ok(user) => user,
        Err(error) => {
            tracing::warn!(%error, pid = %claims.pid, path = %parts.uri.path(), "requisição de negócio recusada: a sessão não vale");
            return error.into_response();
        }
    };

    let Ok(role) = Role::from_str(&user.role) else {
        tracing::warn!(user_pid = %user.pid, role = %user.role, "requisição recusada: perfil inválido");
        return (
            StatusCode::FORBIDDEN,
            axum::Json(serde_json::json!({ "message": "Seu perfil de acesso é inválido. Procure um administrador." })),
        )
            .into_response();
    };

    // Papel por área (ADR 019): a rota é de uma área? Vale o papel do usuário
    // nela — o global no Núcleo, nenhum onde ele não tem acesso.
    let area = AreaPolicies::from_context(&ctx).area_of_path(parts.uri.path());
    let access =
        AreaAccess::of_user(&user).unwrap_or_else(|_| AreaAccess::new(role, BTreeMap::new()));
    let Some(role) = access.role_in(area) else {
        tracing::info!(user_pid = %user.pid, area = %area, path = %parts.uri.path(), "requisição recusada: sem acesso à área");
        return (
            StatusCode::FORBIDDEN,
            axum::Json(serde_json::json!({
                "message": format!("Você não tem acesso à área {}. Peça a um administrador.", area.title()),
                "area": area.id(),
            })),
        )
            .into_response();
    };

    if !request_is_allowed(role, &parts.method, parts.uri.path()) {
        tracing::info!(user_pid = %user.pid, role = %user.role, method = %parts.method, path = %parts.uri.path(), "requisição recusada pelo perfil de acesso");
        return (
            StatusCode::FORBIDDEN,
            axum::Json(serde_json::json!({ "message": "Seu perfil não permite esta ação." })),
        )
            .into_response();
    }

    parts.headers.remove(AUTHENTICATED_USER_HEADER);
    if let Ok(value) = HeaderValue::from_str(&claims.pid) {
        parts.headers.insert(AUTHENTICATED_USER_HEADER, value);
    }

    // O bilhete abre um stream e mais nada: renovar por ele trocaria um segredo
    // que passou pela URL por uma sessão inteira.
    let renewed = if from_ticket {
        None
    } else {
        session::renewed_token(&ctx, &user, &claims, Utc::now())
    };
    parts.extensions.insert(SessionClaims::new(claims));

    request = Request::from_parts(parts, body);
    with_renewed_token(next.run(request).await, renewed)
}

/// Usuário que passou pelo guarda, e o administrador — moram no núcleo, ao
/// lado do cabeçalho, para o assistente e as áreas também os usarem.
pub use netmonitor_core::audit::{authenticated_user, require_admin};
