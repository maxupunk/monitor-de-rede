//! Helpers de autenticação, RBAC e extração do chamador nos controllers de Firewall.
//!
//! Regra fechada (#45 / ADR 036):
//! - Toda mutação — inclusive `quick-blocks`, `known-services`, `suppressions`,
//!   `reputation-feeds` e `geoip` — exige `Role::Admin` (`can_manage_firewall`).
//! - `POST /api/firewall/targets/{id}/plan` aceita `Admin` (plano completo) ou
//!   `Operator` (simulação somente leitura, `simulationOnly = true`); `Viewer`
//!   recebe `403 Forbidden`.
//! - Leituras (`GET`) estão disponíveis para qualquer usuário autenticado;
//!   `canApply` no payload reflete se o chamador é `Admin`.

use std::str::FromStr;

use axum::http::HeaderMap;
use loco_rs::app::AppContext;
use netmonitor_core::{
    audit::AUTHENTICATED_USER_HEADER,
    models::users,
    roles::Role,
    shared::errors::{AppError, AppResult},
};

/// Identidade resolvida do usuário autenticado para a requisição atual.
#[derive(Debug, Clone, Copy)]
pub struct Caller {
    pub user_id: i64,
    pub role: Role,
}

impl Caller {
    #[must_use]
    pub const fn is_admin(self) -> bool {
        self.role.can_manage_firewall()
    }
}

/// Resolve o usuário autenticado a partir do cabeçalho interno `x-authenticated-user`
/// gravado pelo middleware JWT.
///
/// # Errors
///
/// `Unauthorized` se o cabeçalho estiver ausente ou o usuário não existir/estiver inativo.
pub async fn resolve_caller(ctx: &AppContext, headers: &HeaderMap) -> AppResult<Caller> {
    let pid = headers
        .get(AUTHENTICATED_USER_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AppError::Unauthorized("Sessão não autenticada.".into()))?;

    let user = users::Model::find_by_pid(&ctx.db, pid)
        .await
        .map_err(|_| AppError::Unauthorized("Usuário autenticado não encontrado.".into()))?;
    if !user.active {
        return Err(AppError::Unauthorized(
            "Conta de usuário desativada.".into(),
        ));
    }
    let role = Role::from_str(&user.role)?;
    Ok(Caller {
        user_id: user.id,
        role,
    })
}

/// Defesa em profundidade: exige `Role::Admin` (`can_manage_firewall`) em toda mutação.
///
/// # Errors
///
/// `Unauthorized` se sem sessão; `Forbidden` se não for `admin`.
pub async fn require_admin(ctx: &AppContext, headers: &HeaderMap) -> AppResult<Caller> {
    let caller = resolve_caller(ctx, headers).await?;
    if !caller.is_admin() {
        return Err(AppError::forbidden(
            "Apenas administradores podem gerenciar regras e configurações de firewall.",
        ));
    }
    Ok(caller)
}

/// Exige `Role::Admin` ou `Role::Operator` para `POST .../plan` (simulação).
///
/// # Errors
///
/// `Unauthorized` se sem sessão; `Forbidden` se o chamador for `viewer`.
pub async fn require_plan_access(ctx: &AppContext, headers: &HeaderMap) -> AppResult<Caller> {
    let caller = resolve_caller(ctx, headers).await?;
    if !caller.role.can_write() {
        return Err(AppError::forbidden(
            "Perfil somente leitura (viewer) não pode executar planejamento/simulação de firewall.",
        ));
    }
    Ok(caller)
}

/// Versão tolerante para rotas `GET`: retorna `true` somente quando há um `admin`
/// autenticado nos cabeçalhos.
pub async fn caller_is_admin(ctx: &AppContext, headers: &HeaderMap) -> bool {
    resolve_caller(ctx, headers)
        .await
        .is_ok_and(Caller::is_admin)
}
