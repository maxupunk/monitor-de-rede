//! Camada única de autenticação para as rotas de negócio.
//!
//! A validação usa o extractor JWT nativo do Loco, inclusive a cadeia de locais
//! configurada em `auth.jwt.location` (Bearer e `?token=` para SSE).

use axum::{
    extract::{Request, State},
    http::{HeaderValue, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
};
use loco_rs::{app::AppContext, controller::extractor::auth};
use netmonitor_core::{areas::AreaPolicies, roles::AreaAccess};
use std::{collections::BTreeMap, str::FromStr};

use crate::services::{
    auth::session,
    users::{request_is_allowed, Role},
};

pub use netmonitor_core::audit::AUTHENTICATED_USER_HEADER;

pub async fn require_jwt(
    State(ctx): State<AppContext>,
    mut request: Request,
    next: Next,
) -> Response {
    let (mut parts, body) = request.into_parts();
    let claims = match auth::extract_jwt_from_request_parts(&parts, &ctx) {
        Ok(claims) => claims,
        Err(error) => {
            tracing::warn!(%error, path = %parts.uri.path(), "requisição de negócio sem JWT válido");
            return (
                StatusCode::UNAUTHORIZED,
                axum::Json(serde_json::json!({ "message": "Não autenticado" })),
            )
                .into_response();
        }
    };

    let user = match session::user_of(&ctx.db, &claims.claims).await {
        Ok(user) => user,
        Err(error) => {
            tracing::warn!(%error, pid = %claims.claims.pid, path = %parts.uri.path(), "requisição de negócio recusada: a sessão não vale");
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
    if let Ok(value) = HeaderValue::from_str(&claims.claims.pid) {
        parts.headers.insert(AUTHENTICATED_USER_HEADER, value);
    }

    request = Request::from_parts(parts, body);
    next.run(request).await
}

/// Usuário que passou pelo guarda, e o administrador — moram no núcleo, ao
/// lado do cabeçalho, para o assistente e as áreas também os usarem.
pub use netmonitor_core::audit::{authenticated_user, require_admin};
