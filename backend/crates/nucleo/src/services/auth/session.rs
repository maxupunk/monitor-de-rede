//! De quem é a sessão de um JWT, e se ela ainda vale.
//!
//! O token é stateless, então quem o recebe confere no banco o que pode ter
//! mudado desde a emissão: a conta existe, está ativa e a senha é a mesma. O
//! guarda das rotas de negócio e os handlers de `/api/auth` passam por aqui.

use std::{ops::Deref, str::FromStr, sync::Arc, time::Duration};

use chrono::{DateTime, Utc};
use loco_rs::{auth::jwt::UserClaims, model::ModelError};
use netmonitor_core::{
    events::{access_change_for, EncodedEvent, EventBus, KEPT_SESSION_FIELD},
    roles::{ACCESS_UPDATED_EVENT, REVOKED_ROLE},
};
use sea_orm::ConnectionTrait;
use tokio::sync::broadcast::{error::RecvError, Receiver};

use crate::{
    models::users::{self, session_id_of, session_needs_renewal, signed_in_at},
    services::{
        shared::{
            crypto::sha256_hex,
            errors::{AppError, AppResult},
        },
        users::Role,
    },
};

/// Quanto dura uma conexão de stream, no máximo. O painel que fica aberto
/// semanas não faz outra requisição: reconectar uma vez por dia é o que renova
/// a sessão dele, sem temporizador na tela, e o que limita um stream aberto com
/// um token que já venceu.
pub const STREAM_LIFETIME: Duration = Duration::from_secs(24 * 60 * 60);

/// Cabeçalho da resposta com o token renovado da sessão em uso.
pub const RENEWED_TOKEN_HEADER: &str = "x-session-token";

/// A sessão que o guarda validou, para o handler que precisa dela depois (os
/// streams). O guarda a põe na requisição, venha ela do token ou do bilhete.
#[derive(Clone)]
pub struct SessionClaims(Arc<UserClaims>);

impl SessionClaims {
    #[must_use]
    pub fn new(claims: UserClaims) -> Self {
        Self(Arc::new(claims))
    }
}

impl Deref for SessionClaims {
    type Target = UserClaims;

    fn deref(&self) -> &UserClaims {
        &self.0
    }
}

/// A identidade da sessão dona do token.
///
/// O token de antes do `sid` ganha um derivado do próprio conteúdo, sempre o
/// mesmo: a conexão aberta com ele, o token que o renovou e o de cada aba que o
/// guardava são a mesma sessão, e a troca da própria senha poupa todos.
#[must_use]
pub fn session_id(claims: &UserClaims) -> String {
    if let Some(id) = session_id_of(&claims.claims) {
        return id.to_owned();
    }
    // `exp` é privado no Loco, e só sai serializado.
    let expires_at = serde_json::to_value(claims)
        .ok()
        .and_then(|value| value.get("exp")?.as_u64())
        .unwrap_or_default();
    let mut id = sha256_hex(&format!("session:{}:{expires_at}", claims.pid));
    id.truncate(32);
    id
}

/// O token novo da sessão em uso, quando já é hora; `None` se ainda não é, ou
/// se o papel do usuário deixou de valer. `user` é o de [`user_of`]: conta
/// desativada ou senha trocada nem chega aqui.
///
/// Sem isto, quem usa o sistema todo dia era deslogado aos sete dias. A sessão
/// parada continua vencendo no prazo do token (`auth.jwt.expiration`).
#[must_use]
pub fn renewed_token(
    ctx: &loco_rs::app::AppContext,
    user: &users::Model,
    claims: &UserClaims,
    now: DateTime<Utc>,
) -> Option<String> {
    let jwt = ctx.config.get_jwt_config().ok()?;
    if !session_needs_renewal(&claims.claims, jwt.expiration, now)
        || Role::from_str(&user.role).is_err()
    {
        return None;
    }
    match continued_token(ctx, user, claims, signed_in_at(&claims.claims, now)) {
        Ok(token) => Some(token),
        Err(error) => {
            tracing::error!(%error, user_pid = %user.pid, "falha ao renovar a sessão");
            None
        }
    }
}

/// Um token novo para a mesma sessão de `claims`; `signed_in_at` é quando a
/// pessoa provou a senha pela última vez.
///
/// # Errors
///
/// Falta da configuração do JWT ou falha ao assinar.
pub fn continued_token(
    ctx: &loco_rs::app::AppContext,
    user: &users::Model,
    claims: &UserClaims,
    signed_in_at: i64,
) -> AppResult<String> {
    let jwt = ctx.config.get_jwt_config().map_err(AppError::from)?;
    user.generate_jwt_for_session(
        &jwt.secret,
        jwt.expiration,
        &session_id(claims),
        signed_in_at,
    )
    .map_err(super::setup::map_model_error)
}

/// O usuário do token.
///
/// # Errors
///
/// `401` quando a sessão não vale mais (conta excluída, desativada ou senha
/// trocada). `503` com o banco fora do ar: **não** é sessão inválida — com o
/// 401 a tela descarta o token, e uma indisponibilidade de segundos deslogava
/// todo mundo.
pub async fn user_of<C: ConnectionTrait>(db: &C, claims: &UserClaims) -> AppResult<users::Model> {
    let user = match users::Model::find_by_pid(db, &claims.pid).await {
        Ok(user) => user,
        Err(ModelError::EntityNotFound) => return Err(AppError::unauthorized("Não autenticado")),
        Err(error) => {
            tracing::error!(%error, pid = %claims.pid, "falha ao consultar o usuário do JWT");
            return Err(AppError::ServiceUnavailable(
                "Serviço temporariamente indisponível. Tente novamente.".into(),
            ));
        }
    };
    if !user.active {
        return Err(AppError::unauthorized(
            "Este usuário está desativado. Procure um administrador.",
        ));
    }
    if !user.accepts_session(&claims.claims) {
        return Err(AppError::unauthorized(
            "Sessão expirada: a senha deste usuário foi trocada. Entre novamente.",
        ));
    }
    Ok(user)
}

/// Espera a hora de fechar o stream que não passa pelo barramento de domínio (o
/// live tail dos logs): o token dele deixou de valer, ou deu
/// [`STREAM_LIFETIME`]. Quem se atrasou pode ter perdido o aviso e confere o
/// token de novo.
pub async fn until_end<C: ConnectionTrait>(
    db: &C,
    claims: &UserClaims,
    user_id: i64,
    events: Receiver<Arc<EncodedEvent>>,
) {
    let _ = tokio::time::timeout(STREAM_LIFETIME, until_revoked(db, claims, user_id, events)).await;
}

/// Vale também para o aviso que poupa esta sessão (`KEPT_SESSION_FIELD`): o
/// token com que o stream abriu é o de antes da troca da senha.
async fn until_revoked<C: ConnectionTrait>(
    db: &C,
    claims: &UserClaims,
    user_id: i64,
    mut events: Receiver<Arc<EncodedEvent>>,
) {
    loop {
        match events.recv().await {
            Ok(encoded) => {
                if access_change_for(&encoded.event, user_id)
                    .is_some_and(|access| access.is_revoked())
                {
                    return;
                }
            }
            Err(RecvError::Lagged(_)) => {
                if user_of(db, claims).await.is_err() {
                    return;
                }
            }
            Err(RecvError::Closed) => return,
        }
    }
}

/// Por que as sessões abertas de um usuário acabaram — a tela de login explica.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionEnd {
    Disabled,
    Deleted,
    PasswordChanged,
}

impl SessionEnd {
    const fn id(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Deleted => "deleted",
            Self::PasswordChanged => "password",
        }
    }
}

/// Encerra na hora as telas abertas do usuário: o SSE dele entrega este aviso
/// e fecha, e a tela volta para o login. As requisições já são recusadas por
/// [`user_of`].
pub fn announce_end(ctx: &loco_rs::app::AppContext, user_id: i64, reason: SessionEnd) {
    announce_end_except(ctx, user_id, reason, None);
}

/// [`announce_end`] que não avisa a sessão `kept` — a de quem trocou a própria
/// senha: os streams dela fecham calados, e a tela reconecta com o token novo.
pub fn announce_end_except(
    ctx: &loco_rs::app::AppContext,
    user_id: i64,
    reason: SessionEnd,
    kept: Option<&str>,
) {
    if let Ok(bus) = EventBus::from_context(ctx) {
        bus.publish_ephemeral(
            ACCESS_UPDATED_EVENT,
            serde_json::json!({
                "userId": user_id,
                "role": REVOKED_ROLE,
                "areaRoles": {},
                "reason": reason.id(),
                KEPT_SESSION_FIELD: kept,
            }),
        );
    }
}

/// O conteúdo do token que o login emitiria para o usuário.
#[cfg(test)]
pub(crate) fn claims_for_tests(user: &users::Model) -> UserClaims {
    // Só precisa ser base64 válido.
    const SECRET: &str = "c2VncmVkby1kZS10ZXN0ZQ==";
    let token = user.generate_jwt(SECRET, 3_600).expect("emitir o token");
    loco_rs::auth::jwt::JWT::new(SECRET)
        .validate(&token)
        .expect("ler o token")
        .claims
}

#[cfg(test)]
mod tests {
    use super::*;
    use sea_orm::{ActiveModelTrait, DatabaseConnection, IntoActiveModel, Set};

    async fn banco() -> DatabaseConnection {
        use crate::test_schema::{MigratorTrait, TestMigrator};
        let db = sea_orm::Database::connect(
            sea_orm::ConnectOptions::new("sqlite::memory:".to_owned())
                .max_connections(1)
                .min_connections(1)
                .to_owned(),
        )
        .await
        .expect("banco");
        TestMigrator::up(&db, None).await.expect("migrations");
        db
    }

    async fn sessao(db: &DatabaseConnection) -> (users::Model, UserClaims) {
        let user = users::ActiveModel {
            email: Set("ana@example.com".into()),
            password: Set("hash-antigo".into()),
            name: Set("Ana".into()),
            role: Set("viewer".into()),
            active: Set(true),
            ..Default::default()
        }
        .insert(db)
        .await
        .expect("usuário");
        let claims = claims_for_tests(&user);
        (user, claims)
    }

    fn acesso(bus: &EventBus, user_id: i64, role: &str) {
        bus.publish_ephemeral(
            ACCESS_UPDATED_EVENT,
            serde_json::json!({ "userId": user_id, "role": role, "areaRoles": {} }),
        );
    }

    #[tokio::test]
    async fn so_o_fim_da_propria_sessao_fecha_o_stream() {
        let db = banco().await;
        let (user, claims) = sessao(&db).await;
        let bus = EventBus::create();
        let espera = Duration::from_millis(200);

        let events = bus.subscribe_encoded();
        acesso(&bus, user.id, "operator");
        acesso(&bus, user.id + 1, REVOKED_ROLE);
        let fim = until_end(&db, &claims, user.id, events);
        assert!(
            tokio::time::timeout(espera, fim).await.is_err(),
            "papel novo, ou o fim da sessão de outra pessoa, não fecha"
        );

        let events = bus.subscribe_encoded();
        acesso(&bus, user.id, REVOKED_ROLE);
        let fim = until_end(&db, &claims, user.id, events);
        assert!(tokio::time::timeout(espera, fim).await.is_ok());
    }

    #[tokio::test]
    async fn a_troca_da_propria_senha_fecha_o_stream_da_mesma_sessao() {
        let db = banco().await;
        let (user, claims) = sessao(&db).await;
        let bus = EventBus::create();
        let events = bus.subscribe_encoded();
        bus.publish_ephemeral(
            ACCESS_UPDATED_EVENT,
            serde_json::json!({
                "userId": user.id, "role": REVOKED_ROLE, "areaRoles": {},
                KEPT_SESSION_FIELD: session_id(&claims),
            }),
        );
        let fim = until_end(&db, &claims, user.id, events);
        assert!(tokio::time::timeout(Duration::from_millis(200), fim)
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn aviso_perdido_no_atraso_e_descoberto_pelo_token() {
        let db = banco().await;
        let (user, claims) = sessao(&db).await;
        let bus = EventBus::create();
        let id = user.id;
        let rajada = |bus: &EventBus| {
            for _ in 0..1_100 {
                bus.publish_ephemeral("monitor:result", serde_json::json!({}));
            }
        };
        let espera = Duration::from_millis(500);

        let events = bus.subscribe_encoded();
        rajada(&bus);
        let fim = until_end(&db, &claims, id, events);
        assert!(
            tokio::time::timeout(espera, fim).await.is_err(),
            "a sessão ainda vale"
        );

        let mut trocada = user.into_active_model();
        trocada.password = Set("hash-novo".into());
        trocada.update(&db).await.expect("senha nova");
        let events = bus.subscribe_encoded();
        rajada(&bus);
        let fim = until_end(&db, &claims, id, events);
        assert!(tokio::time::timeout(espera, fim).await.is_ok());
    }
}
