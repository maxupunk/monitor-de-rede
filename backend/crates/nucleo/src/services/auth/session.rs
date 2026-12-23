//! De quem é a sessão de um JWT, e se ela ainda vale.
//!
//! O token é stateless, então quem o recebe confere no banco o que pode ter
//! mudado desde a emissão: a conta existe, está ativa e a senha é a mesma. O
//! guarda das rotas de negócio e os handlers de `/api/auth` passam por aqui.

use std::sync::Arc;

use loco_rs::{auth::jwt::UserClaims, model::ModelError};
use netmonitor_core::{
    events::{access_change_for, EncodedEvent, EventBus},
    roles::{ACCESS_UPDATED_EVENT, REVOKED_ROLE},
};
use sea_orm::ConnectionTrait;
use tokio::sync::broadcast::{error::RecvError, Receiver};

use crate::{
    models::users,
    services::shared::errors::{AppError, AppResult},
};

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

/// Espera a sessão acabar — para o stream que não passa pelo barramento de
/// domínio (o live tail dos logs) fechar junto com ela. Quem se atrasou pode
/// ter perdido o aviso e confere o token de novo.
pub async fn until_end<C: ConnectionTrait>(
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
    if let Ok(bus) = EventBus::from_context(ctx) {
        bus.publish_ephemeral(
            ACCESS_UPDATED_EVENT,
            serde_json::json!({
                "userId": user_id,
                "role": REVOKED_ROLE,
                "areaRoles": {},
                "reason": reason.id(),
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
    use std::time::Duration;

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
