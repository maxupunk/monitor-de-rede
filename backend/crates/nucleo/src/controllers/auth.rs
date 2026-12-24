use crate::{
    controllers::auth_guard::with_renewed_token,
    mailers::auth::AuthMailer,
    models::{
        _entities::users,
        users::{hash_password_off_runtime, LoginParams},
    },
    services::{
        audit::{record_as, AuditAction, AuditActor, AuditEntryInput, AuditService, ResourceType},
        auth::{
            password::{self, ChangePasswordParams, PasswordChange},
            refused_login::{self, RefusedLoginGate},
            session::{self, SessionEnd},
            setup::{map_model_error, SetupParams, SetupService},
            stream_ticket::{self, TICKET_TTL_SECONDS},
        },
        shared::{
            errors::{AppError, AppResult},
            transaction::begin_write,
        },
    },
    views::auth::{LoginResponse, SetupStatusResponse, StreamTicketResponse, UserResponse},
};
use axum::http::HeaderMap;
use chrono::Utc;
use loco_rs::prelude::*;
use sea_orm::sea_query::Expr;
use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize, Serialize)]
pub struct MagicLinkParams {
    pub email: String,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct ResendVerificationParams {
    pub email: String,
}

fn enforce_auth_rate_limit(ctx: &AppContext, scope: &str, key: &str) -> AppResult<()> {
    if ctx.environment == loco_rs::environment::Environment::Test {
        return Ok(());
    }
    let decision = crate::services::shared::rate_limit::auth_endpoint_limiter()
        .consume(&format!("auth:{scope}:{key}"));
    if decision.allowed {
        return Ok(());
    }
    Err(AppError::rate_limited(
        format!(
            "Muitas tentativas. Tente novamente em {}s.",
            decision.retry_after_seconds
        ),
        decision.retry_after_seconds,
    ))
}

/// Registra na trilha uma ação do próprio `user` sobre a conta `target`.
async fn audit_account(
    ctx: &AppContext,
    headers: &HeaderMap,
    user: &users::Model,
    action: AuditAction,
    target: &users::Model,
    description: String,
) {
    record_as(
        &ctx.db,
        AuditActor::from_user_id(user.id, headers),
        AuditEntryInput {
            action,
            resource_type: ResourceType::User,
            resource_id: Some(target.id),
            resource_label: Some(target.email.clone()),
            description: Some(description),
            changes: None,
        },
    )
    .await;
}

/// Registra um login recusado, dentro do limite de [`refused_login`].
///
/// Quem tentou não provou quem é: o registro fica sem usuário, só com o IP — e
/// por isso não conta como o último login da conta (`UserService::last_logins`).
/// O e-mail digitado só entra quando é o de uma conta — no campo de e-mail
/// também se digita senha por engano.
async fn audit_refused_login(
    ctx: &AppContext,
    headers: &HeaderMap,
    ip: &str,
    account: Option<&users::Model>,
    reason: &str,
) {
    let refusal = RefusedLoginGate::shared().admit(ip);
    let Some(description) = refused_login::description(refusal, reason) else {
        return;
    };
    let actor = AuditActor {
        user_id: None,
        ..AuditActor::from_user_id(0, headers)
    };
    record_as(
        &ctx.db,
        actor,
        AuditEntryInput {
            action: AuditAction::Login,
            resource_type: ResourceType::User,
            resource_id: account.map(|user| user.id),
            resource_label: account.map(|user| user.email.clone()),
            description: Some(description),
            changes: None,
        },
    )
    .await;
}

/// Diz se a instalação ainda espera o primeiro usuário.
///
/// Público de propósito — é a pergunta que o frontend faz **antes** de ter
/// qualquer credencial, para escolher entre a tela de login e a de cadastro
/// inicial. Não revela nada além de um booleano que qualquer um descobriria
/// tentando entrar.
#[debug_handler]
async fn setup_status(State(ctx): State<AppContext>) -> AppResult<Response> {
    let needs_setup = SetupService::new(&ctx.db).is_pending().await?;
    Ok(format::json(SetupStatusResponse { needs_setup })?)
}

/// Cadastra o primeiro usuário e já devolve a sessão.
///
/// Devolver o `LoginResponse` (em vez de mandar o operador para a tela de
/// login) fecha o fluxo numa tela só: quem acabou de provar a posse do token de
/// instalação não tem o que reprovar num login logo em seguida.
#[debug_handler]
async fn setup(
    headers: HeaderMap,
    State(ctx): State<AppContext>,
    Json(params): Json<SetupParams>,
) -> AppResult<Response> {
    enforce_auth_rate_limit(
        &ctx,
        "setup",
        &crate::services::shared::rate_limit::extract_client_ip(&headers),
    )?;
    let user = SetupService::new(&ctx.db).complete(&params).await?;
    audit_account(
        &ctx,
        &headers,
        &user,
        AuditAction::Create,
        &user,
        format!(
            "Instalação concluída: {} é o primeiro administrador",
            user.email
        ),
    )
    .await;
    Ok(format::json(issue_session(&ctx, &user)?)?)
}

/// Confirma o e-mail pelo link que a `task user:create` manda. O login não o
/// exige.
#[debug_handler]
async fn verify(
    headers: HeaderMap,
    State(ctx): State<AppContext>,
    Path(token): Path<String>,
) -> AppResult<Response> {
    enforce_auth_rate_limit(
        &ctx,
        "verify",
        &crate::services::shared::rate_limit::extract_client_ip(&headers),
    )?;
    let Ok(user) = users::Model::find_by_verification_token(&ctx.db, &token).await else {
        return Err(AppError::unauthorized("invalid token"));
    };

    if user.email_verified_at.is_some() {
        tracing::info!(pid = user.pid.to_string(), "user already verified");
    } else {
        let active_model = user.into_active_model();
        let user = active_model
            .verified(&ctx.db)
            .await
            .map_err(map_model_error)?;
        tracing::info!(pid = user.pid.to_string(), "user verified");
    }

    Ok(format::json(())?)
}

/// Emite o JWT do usuário e monta a resposta de sessão.
///
/// Existe fora dos handlers porque três caminhos chegam ao mesmo lugar — login,
/// magic link e cadastro inicial. Duplicar a leitura do `jwt` de configuração
/// em cada um é como uma expiração passa a divergir da outra sem ninguém notar.
fn issue_session(ctx: &AppContext, user: &users::Model) -> AppResult<LoginResponse> {
    let jwt = ctx.config.get_jwt_config().map_err(AppError::from)?;
    let token = user
        .generate_jwt(&jwt.secret, jwt.expiration)
        .map_err(map_model_error)?;
    Ok(LoginResponse::new(user, &token))
}

/// Autentica por e-mail e senha.
///
/// Todas as recusas devolvem a **mesma** mensagem: distinguir "e-mail não
/// existe" de "senha errada" entrega ao atacante a lista de quem tem conta, que
/// é metade do trabalho de invadir uma. O motivo real fica no log.
#[debug_handler]
async fn login(
    headers: HeaderMap,
    State(ctx): State<AppContext>,
    Json(params): Json<LoginParams>,
) -> AppResult<Response> {
    const RECUSA: &str = "E-mail ou senha inválidos.";

    let email = params.email.trim().to_lowercase();
    let ip = crate::services::shared::rate_limit::extract_client_ip(&headers);
    enforce_auth_rate_limit(&ctx, "login_ip", &ip)?;
    enforce_auth_rate_limit(&ctx, "login_email", &email)?;

    let Ok(user) = users::Model::find_by_email(&ctx.db, &email).await else {
        tracing::debug!(email, "login recusado: e-mail sem cadastro");
        // O mesmo custo da conferência de uma senha: sem ele, a resposta mais
        // rápida entregaria quais e-mails têm conta.
        let _ = hash_password_off_runtime(params.password).await;
        audit_refused_login(&ctx, &headers, &ip, None, "e-mail sem cadastro").await;
        return Err(AppError::unauthorized(RECUSA));
    };

    if !user.verify_password_async(params.password.clone()).await {
        tracing::debug!(email, "login recusado: senha incorreta");
        audit_refused_login(&ctx, &headers, &ip, Some(&user), "senha incorreta").await;
        return Err(AppError::unauthorized(RECUSA));
    }

    // Desativar um operador precisa valer imediatamente. Sem esta checagem a
    // coluna `active` seria decorativa: quem foi desligado continuaria
    // entrando.
    if !user.active {
        tracing::info!(user_pid = %user.pid, "login recusado: usuário desativado");
        audit_refused_login(&ctx, &headers, &ip, Some(&user), "usuário desativado").await;
        return Err(AppError::unauthorized(
            "Este usuário está desativado. Procure um administrador.",
        ));
    }

    let _ = AuditService::new(&ctx.db)
        .log(
            AuditActor::from_user_id(user.id, &headers),
            AuditEntryInput {
                action: AuditAction::Login,
                resource_type: ResourceType::User,
                resource_id: Some(user.id),
                resource_label: Some(user.email.clone()),
                description: Some(format!("Login de {}", user.email)),
                changes: None,
            },
        )
        .await;

    Ok(format::json(issue_session(&ctx, &user)?)?)
}

#[debug_handler]
async fn current(auth: auth::JWT, State(ctx): State<AppContext>) -> AppResult<Response> {
    let user = session::user_of(&ctx.db, &auth.claims).await?;
    let renewed = session::renewed_token(&ctx, &user, &auth.claims, Utc::now());
    let response = format::json(UserResponse::new(&user))?;
    Ok(with_renewed_token(response, renewed))
}

/// `POST /api/auth/stream-ticket` — o bilhete que abre um stream (SSE) pelo
/// navegador, que não manda cabeçalho no `EventSource`. Um por conexão.
#[debug_handler]
async fn stream_ticket(auth: auth::JWT, State(ctx): State<AppContext>) -> AppResult<Response> {
    let user = session::user_of(&ctx.db, &auth.claims).await?;
    let now = Utc::now();
    let renewed = session::renewed_token(&ctx, &user, &auth.claims, now);
    let response = format::json(StreamTicketResponse {
        ticket: stream_ticket::issue(auth.claims, now)?,
        expires_in: TICKET_TTL_SECONDS,
    })?;
    Ok(with_renewed_token(response, renewed))
}

/// `PUT /api/auth/password` — cada um troca a própria senha, com a atual.
///
/// As outras sessões do usuário caem; a que pediu continua, com o token que
/// volta na resposta.
#[debug_handler]
async fn change_password(
    auth: auth::JWT,
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Json(params): Json<ChangePasswordParams>,
) -> AppResult<Response> {
    let user = session::user_of(&ctx.db, &auth.claims).await?;
    enforce_auth_rate_limit(&ctx, "change_password", &user.id.to_string())?;
    let user = match password::change_own(&ctx.db, user.clone(), params).await? {
        PasswordChange::Changed(user) => *user,
        PasswordChange::WrongCurrent => {
            audit_account(
                &ctx,
                &headers,
                &user,
                AuditAction::Update,
                &user,
                format!(
                    "Troca da própria senha recusada para {}: a senha atual não confere",
                    user.email
                ),
            )
            .await;
            return Err(password::wrong_current_password());
        }
    };
    // Acabou de provar a senha: o prazo da renovação recomeça.
    let token = session::continued_token(&ctx, &user, &auth.claims, Utc::now().timestamp())?;
    session::announce_end_except(
        &ctx,
        user.id,
        SessionEnd::PasswordChanged,
        Some(&session::session_id(&auth.claims)),
    );
    audit_account(
        &ctx,
        &headers,
        &user,
        AuditAction::Update,
        &user,
        format!("{} trocou a própria senha", user.email),
    )
    .await;
    Ok(format::json(LoginResponse::new(&user, &token))?)
}

/// JWT é stateless: o logout confirma a operação e o cliente descarta o token.
#[debug_handler]
async fn logout(
    auth: auth::JWT,
    State(ctx): State<AppContext>,
    headers: HeaderMap,
) -> AppResult<Response> {
    if let Ok(user) = users::Model::find_by_pid(&ctx.db, &auth.claims.pid).await {
        let _ = AuditService::new(&ctx.db)
            .log(
                AuditActor::from_user_id(user.id, &headers),
                AuditEntryInput {
                    action: AuditAction::Logout,
                    resource_type: ResourceType::User,
                    resource_id: Some(user.id),
                    resource_label: Some(user.email.clone()),
                    description: Some(format!("Logout de {}", user.email)),
                    changes: None,
                },
            )
            .await;
    }

    Ok(format::json(
        serde_json::json!({ "message": "Sessão encerrada com sucesso" }),
    )?)
}

/// Magic link authentication provides a secure and passwordless way to log in to the application.
///
/// # Flow
/// 1. **Request a Magic Link**:
///    A registered user sends a POST request to `/magic-link` with their email.
///    If the email exists, a short-lived, one-time-use token is generated and sent to the user's email.
///    For security and to avoid exposing whether an email exists, the response always returns 200, even if the email is invalid.
///
/// 2. **Click the Magic Link**:
///    The user clicks the link (/magic-link/{token}), which validates the token and its expiration.
///    If valid, the server generates a JWT and responds with a [`LoginResponse`].
///    If invalid or expired, an unauthorized response is returned.
///
/// This flow enhances security by avoiding traditional passwords and providing a seamless login experience.
async fn magic_link(
    headers: HeaderMap,
    State(ctx): State<AppContext>,
    Json(params): Json<MagicLinkParams>,
) -> AppResult<Response> {
    enforce_auth_rate_limit(
        &ctx,
        "magic_link",
        &crate::services::shared::rate_limit::extract_client_ip(&headers),
    )?;

    let email = params.email.trim().to_lowercase();
    let Ok(user) = users::Model::find_by_email(&ctx.db, &email).await else {
        // we don't want to expose our users email. if the email is invalid we still
        // returning success to the caller
        tracing::debug!(email, "user not found by email");
        return Ok(format::empty_json()?);
    };

    if !user.active {
        tracing::info!(user_pid = %user.pid, "magic link recusado: usuário desativado");
        return Ok(format::empty_json()?);
    }

    let user = user
        .into_active_model()
        .create_magic_link(&ctx.db)
        .await
        .map_err(map_model_error)?;
    AuthMailer::send_magic_link(&ctx, &user).await?;

    Ok(format::empty_json()?)
}

/// Verifies a magic link token and authenticates the user.
async fn magic_link_verify(
    Path(token): Path<String>,
    State(ctx): State<AppContext>,
    headers: HeaderMap,
) -> AppResult<Response> {
    enforce_auth_rate_limit(
        &ctx,
        "magic_link_verify",
        &crate::services::shared::rate_limit::extract_client_ip(&headers),
    )?;

    let txn = begin_write(&ctx.db).await?;
    let Some(user) = users::Entity::find()
        .filter(users::Column::MagicLinkToken.eq(&token))
        .one(&txn)
        .await?
    else {
        return Err(AppError::unauthorized("Link inválido ou expirado."));
    };

    if user
        .magic_link_expiration
        .is_none_or(|expired_at| expired_at < Utc::now())
    {
        return Err(AppError::unauthorized("Link inválido ou expirado."));
    }

    if !user.active {
        tracing::info!(user_pid = %user.pid, "magic link recusado na verificação: usuário desativado");
        return Err(AppError::unauthorized(
            "Este usuário está desativado. Procure um administrador.",
        ));
    }

    let consumed = users::Entity::update_many()
        .col_expr(
            users::Column::MagicLinkToken,
            Expr::value(Option::<String>::None),
        )
        .col_expr(
            users::Column::MagicLinkExpiration,
            Expr::value(Option::<sea_orm::prelude::DateTimeWithTimeZone>::None),
        )
        .filter(users::Column::Id.eq(user.id))
        .filter(users::Column::MagicLinkToken.eq(&token))
        .exec(&txn)
        .await?;

    if consumed.rows_affected == 0 {
        return Err(AppError::unauthorized("Link inválido ou expirado."));
    }

    txn.commit().await?;

    let _ = AuditService::new(&ctx.db)
        .log(
            AuditActor::from_user_id(user.id, &headers),
            AuditEntryInput {
                action: AuditAction::Login,
                resource_type: ResourceType::User,
                resource_id: Some(user.id),
                resource_label: Some(user.email.clone()),
                description: Some(format!("Login via magic link de {}", user.email)),
                changes: None,
            },
        )
        .await;

    Ok(format::json(issue_session(&ctx, &user)?)?)
}

#[debug_handler]
async fn resend_verification_email(
    headers: HeaderMap,
    State(ctx): State<AppContext>,
    Json(params): Json<ResendVerificationParams>,
) -> AppResult<Response> {
    enforce_auth_rate_limit(
        &ctx,
        "resend_verification",
        &crate::services::shared::rate_limit::extract_client_ip(&headers),
    )?;
    let email = params.email.trim().to_lowercase();
    let Ok(user) = users::Model::find_by_email(&ctx.db, &email).await else {
        tracing::info!(email, "User not found for resend verification");
        return Ok(format::json(())?);
    };

    if user.email_verified_at.is_some() {
        tracing::info!(
            pid = user.pid.to_string(),
            "User already verified, skipping resend"
        );
        return Ok(format::json(())?);
    }

    let user = user
        .into_active_model()
        .set_email_verification_sent(&ctx.db)
        .await
        .map_err(map_model_error)?;

    AuthMailer::send_welcome(&ctx, &user).await?;
    tracing::info!(pid = user.pid.to_string(), "Verification email re-sent");

    Ok(format::json(())?)
}

pub fn routes() -> Routes {
    // Prefixo relativo: o `/api` vem do `AppRoutes::prefix` em `app.rs`, para o
    // grupo de negócio inteiro ter uma origem única (§5.6). O scaffold trazia
    // `/api/auth` embutido, o que duplicaria o prefixo.
    Routes::new()
        .prefix("/auth")
        // Instalação: a única rota que serve para algo antes de haver usuário.
        .add("/setup", get(setup_status).post(setup))
        .add("/verify/{token}", get(verify))
        .add("/login", post(login))
        .add("/password", put(change_password))
        .add("/stream-ticket", post(stream_ticket))
        .add("/current", get(current))
        .add("/me", get(current))
        .add("/logout", post(logout))
        .add("/magic-link", post(magic_link))
        .add("/magic-link/{token}", get(magic_link_verify))
        .add("/resend-verification-mail", post(resend_verification_email))
}
