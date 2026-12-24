use crate::shared::{crypto::sha256_hex, transaction::begin_write};
use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};
use loco_rs::{auth::jwt, hash, prelude::*};
use serde::{Deserialize, Serialize};
use serde_json::Map;
use uuid::Uuid;

pub use super::_entities::users::{self, ActiveModel, Entity, Model};

pub const MAGIC_LINK_LENGTH: i8 = 32;
pub const MAGIC_LINK_EXPIRATION_MIN: i8 = 5;

/// Campo do JWT com a marca da senha — ver [`Model::accepts_session`].
const SESSION_STAMP_CLAIM: &str = "pwd";
/// Campo do JWT com a identidade da sessão: nasce no login e atravessa as
/// renovações e a troca da própria senha. Não é segredo.
const SESSION_ID_CLAIM: &str = "sid";
/// Campo do JWT com o instante da emissão (segundos).
const ISSUED_AT_CLAIM: &str = "iat";
/// Campo do JWT com o instante em que a pessoa provou a senha (segundos): o do
/// login, que a renovação repete.
const SIGNED_IN_AT_CLAIM: &str = "auth_time";

/// Por quanto tempo uma sessão se renova sem a pessoa digitar a senha de novo.
pub const MAX_RENEWAL_DAYS: i64 = 90;

/// Quando a sessão começou. Token de antes do campo conta da emissão; sem ela,
/// de agora.
#[must_use]
pub fn signed_in_at(claims: &Map<String, serde_json::Value>, now: DateTime<Utc>) -> i64 {
    [SIGNED_IN_AT_CLAIM, ISSUED_AT_CLAIM]
        .iter()
        .find_map(|field| claims.get(*field)?.as_i64())
        .unwrap_or_else(|| now.timestamp())
}

/// A sessão a que o token pertence; `None` no que foi emitido antes de o campo
/// existir.
#[must_use]
pub fn session_id_of(claims: &Map<String, serde_json::Value>) -> Option<&str> {
    claims.get(SESSION_ID_CLAIM)?.as_str()
}

/// O token já gastou um sétimo da validade (um dia, com os sete dias padrão)?
///
/// Sem o instante da emissão (token antigo), renova já. Sem a marca da senha,
/// nunca: não há como saber se a senha mudou desde que ele foi emitido. Nem
/// depois de [`MAX_RENEWAL_DAYS`] do login: um token copiado não vale para
/// sempre.
#[must_use]
pub fn session_needs_renewal(
    claims: &Map<String, serde_json::Value>,
    lifetime_seconds: u64,
    now: DateTime<Utc>,
) -> bool {
    let signed_in_for = now.timestamp().saturating_sub(signed_in_at(claims, now));
    if !claims.contains_key(SESSION_STAMP_CLAIM)
        || signed_in_for >= Duration::days(MAX_RENEWAL_DAYS).num_seconds()
    {
        return false;
    }
    let Some(issued_at) = claims
        .get(ISSUED_AT_CLAIM)
        .and_then(serde_json::Value::as_i64)
    else {
        return true;
    };
    let age = now.timestamp().saturating_sub(issued_at);
    u64::try_from(age).is_ok_and(|age| age >= lifetime_seconds / 7)
}

/// Valida a política de senha do sistema: no mínimo 8 caracteres e ao menos 1 letra maiúscula.
pub fn validate_password(password: &str) -> std::result::Result<(), validator::ValidationError> {
    if password.chars().count() < 8 {
        let mut err = validator::ValidationError::new("length");
        err.message = Some("A senha precisa ter ao menos 8 caracteres.".into());
        return Err(err);
    }
    if !password.chars().any(|c| c.is_ascii_uppercase()) {
        let mut err = validator::ValidationError::new("uppercase");
        err.message = Some("A senha precisa conter ao menos uma letra maiúscula.".into());
        return Err(err);
    }
    Ok(())
}

#[derive(Deserialize, Serialize)]
pub struct LoginParams {
    pub email: String,
    pub password: String,
}

impl std::fmt::Debug for LoginParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoginParams")
            .field("email", &self.email)
            .field("password", &"[REDACTED]")
            .finish()
    }
}

#[derive(Deserialize, Serialize, Validate)]
pub struct RegisterParams {
    #[validate(email(message = "Informe um e-mail válido."))]
    pub email: String,
    #[validate(custom(function = "validate_password"))]
    pub password: String,
    #[validate(length(min = 2, message = "O nome precisa ter ao menos 2 caracteres."))]
    pub name: String,
}

impl std::fmt::Debug for RegisterParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RegisterParams")
            .field("email", &self.email)
            .field("name", &self.name)
            .field("password", &"[REDACTED]")
            .finish()
    }
}

/// O que uma conta nova leva além de nome e e-mail — ver
/// [`Model::insert_new`]. A senha chega já em hash
/// ([`hash_password_off_runtime`]): o Argon2 roda antes de abrir a transação,
/// para não segurar a trava de escrita do SQLite.
pub struct NewUser<'a> {
    pub name: &'a str,
    pub email: &'a str,
    pub password_hash: String,
    pub role: &'a str,
    pub active: bool,
    pub area_roles: Option<serde_json::Value>,
    /// Conta criada por quem já está dentro (ou no cadastro inicial) nasce
    /// com o e-mail confirmado.
    pub email_verified: bool,
}

/// Hash Argon2 fora das threads de E/S do Tokio (`spawn_blocking`).
///
/// # Errors
///
/// Falha do hash ou da tarefa bloqueante.
pub async fn hash_password_off_runtime(raw_password: String) -> ModelResult<String> {
    tokio::task::spawn_blocking(move || hash::hash_password(&raw_password))
        .await
        .map_err(|e| ModelError::Any(e.into()))?
        .map_err(|e| ModelError::Any(e.into()))
}

#[derive(Debug, Validate, Deserialize)]
pub struct Validator {
    #[validate(length(min = 2, message = "O nome precisa ter ao menos 2 caracteres."))]
    pub name: Option<String>,
    #[validate(email(message = "Informe um e-mail válido."))]
    pub email: Option<String>,
}

impl Validatable for ActiveModel {
    fn validator(&self) -> Box<dyn Validate> {
        Box::new(Validator {
            name: self.name.try_as_ref().cloned(),
            email: self.email.try_as_ref().cloned(),
        })
    }
}

#[async_trait::async_trait]
impl ActiveModelBehavior for super::_entities::users::ActiveModel {
    async fn before_save<C>(self, _db: &C, insert: bool) -> Result<Self, DbErr>
    where
        C: ConnectionTrait,
    {
        self.validate()?;
        if insert {
            let mut this = self;
            this.pid = ActiveValue::Set(Uuid::new_v4());
            this.api_key = ActiveValue::Set(format!("lo-{}", Uuid::new_v4()));
            Ok(this)
        } else {
            Ok(self)
        }
    }
}

#[async_trait]
impl Authenticable for Model {
    async fn find_by_api_key(db: &DatabaseConnection, api_key: &str) -> ModelResult<Self> {
        Self::find_by_api_key(db, api_key).await
    }

    async fn find_by_claims_key(db: &DatabaseConnection, claims_key: &str) -> ModelResult<Self> {
        Self::find_by_pid(db, claims_key).await
    }
}

impl Model {
    /// finds a user by the provided email
    ///
    /// # Errors
    ///
    /// When could not find user by the given token or DB query error
    pub async fn find_by_email(db: &DatabaseConnection, email: &str) -> ModelResult<Self> {
        let user = users::Entity::find()
            .filter(
                model::query::condition()
                    .eq(users::Column::Email, email)
                    .build(),
            )
            .one(db)
            .await?;
        user.ok_or_else(|| ModelError::EntityNotFound)
    }

    /// finds a user by the provided verification token
    ///
    /// # Errors
    ///
    /// When could not find user by the given token or DB query error
    pub async fn find_by_verification_token(
        db: &DatabaseConnection,
        token: &str,
    ) -> ModelResult<Self> {
        let user = users::Entity::find()
            .filter(
                model::query::condition()
                    .eq(users::Column::EmailVerificationToken, token)
                    .build(),
            )
            .one(db)
            .await?;
        user.ok_or_else(|| ModelError::EntityNotFound)
    }

    /// finds a user by the magic token and verify and token expiration
    ///
    /// # Errors
    ///
    /// When could not find user by the given token or DB query error ot token expired
    pub async fn find_by_magic_token(db: &DatabaseConnection, token: &str) -> ModelResult<Self> {
        let user = users::Entity::find()
            .filter(
                query::condition()
                    .eq(users::Column::MagicLinkToken, token)
                    .build(),
            )
            .one(db)
            .await?;

        let user = user.ok_or_else(|| ModelError::EntityNotFound)?;
        if let Some(expired_at) = user.magic_link_expiration {
            if expired_at >= Utc::now() {
                Ok(user)
            } else {
                tracing::debug!(
                    user_pid = user.pid.to_string(),
                    token_expiration = expired_at.to_string(),
                    "magic token expired for the user."
                );
                Err(ModelError::msg("magic token expired"))
            }
        } else {
            tracing::error!(
                user_pid = user.pid.to_string(),
                "magic link expiration time not exists"
            );
            Err(ModelError::msg("expiration token not exists"))
        }
    }

    /// finds a user by the provided pid
    ///
    /// # Errors
    ///
    /// When could not find user  or DB query error
    pub async fn find_by_pid<C: ConnectionTrait>(db: &C, pid: &str) -> ModelResult<Self> {
        let parse_uuid = Uuid::parse_str(pid).map_err(|e| ModelError::Any(e.into()))?;
        let user = users::Entity::find()
            .filter(
                model::query::condition()
                    .eq(users::Column::Pid, parse_uuid)
                    .build(),
            )
            .one(db)
            .await?;
        user.ok_or_else(|| ModelError::EntityNotFound)
    }

    /// finds a user by the provided api key
    ///
    /// # Errors
    ///
    /// When could not find user by the given token or DB query error
    pub async fn find_by_api_key(db: &DatabaseConnection, api_key: &str) -> ModelResult<Self> {
        let user = users::Entity::find()
            .filter(
                model::query::condition()
                    .eq(users::Column::ApiKey, api_key)
                    .build(),
            )
            .one(db)
            .await?;
        user.ok_or_else(|| ModelError::EntityNotFound)
    }

    /// Verifies whether the provided plain password matches the hashed password
    ///
    /// # Errors
    ///
    /// when could not verify password
    #[must_use]
    pub fn verify_password(&self, password: &str) -> bool {
        hash::verify_password(password, &self.password)
    }

    /// Versão assíncrona de [`Self::verify_password`] que executa o Argon2 em
    /// `spawn_blocking`, evitando bloquear workers do Tokio.
    pub async fn verify_password_async(&self, password: String) -> bool {
        let stored_hash = self.password.clone();
        tokio::task::spawn_blocking(move || hash::verify_password(&password, &stored_hash))
            .await
            .unwrap_or(false)
    }

    /// Asynchronously creates a user with a password and saves it to the
    /// database.
    ///
    /// # Errors
    ///
    /// When could not save the user into the DB
    pub async fn create_with_password(
        db: &DatabaseConnection,
        params: &RegisterParams,
    ) -> ModelResult<Self> {
        Self::create_with_password_and_role(db, params, "admin").await
    }

    /// Cria um usuário já com o perfil informado na mesma transação.
    ///
    /// O chamador valida o vocabulário do perfil. Gravar o papel junto com a
    /// conta impede que uma falha intermediária deixe um novo usuário com o
    /// `admin` padrão da migration.
    pub async fn create_with_password_and_role(
        db: &DatabaseConnection,
        params: &RegisterParams,
        role: &str,
    ) -> ModelResult<Self> {
        validator::Validate::validate(params).map_err(|e| ModelError::Validation(e.into()))?;
        let password_hash = hash_password_off_runtime(params.password.clone()).await?;

        let txn = begin_write(db).await?;
        let user = Self::insert_new(
            &txn,
            NewUser {
                name: &params.name,
                email: &params.email,
                password_hash,
                role,
                active: true,
                area_roles: None,
                email_verified: false,
            },
        )
        .await?;
        txn.commit().await?;

        Ok(user)
    }

    /// Grava uma conta nova dentro da transação de escrita que o chamador já
    /// abriu (`begin_write`) — o cadastro inicial, o de um administrador e o
    /// [`Self::create_with_password_and_role`] passam todos por aqui.
    ///
    /// Único ponto de gravação de usuário no sistema, e por isso o lugar certo
    /// para normalizar o e-mail. `find_by_email` compara por igualdade exata:
    /// sem isto, quem se cadastrasse como `Admin@Casa.com` nunca mais entraria
    /// digitando `admin@casa.com`, e o mesmo endereço em duas caixas diferentes
    /// passaria pela checagem de duplicidade abaixo.
    ///
    /// # Errors
    ///
    /// `EntityAlreadyExists` com o e-mail já cadastrado; reprovação de nome ou
    /// e-mail (`before_save`) ou erro do banco.
    pub async fn insert_new<C: ConnectionTrait>(db: &C, new: NewUser<'_>) -> ModelResult<Self> {
        let email = new.email.trim().to_lowercase();
        let name = new.name.trim().to_string();

        if users::Entity::find()
            .filter(
                model::query::condition()
                    .eq(users::Column::Email, &email)
                    .build(),
            )
            .one(db)
            .await?
            .is_some()
        {
            return Err(ModelError::EntityAlreadyExists {});
        }

        let user = users::ActiveModel {
            email: ActiveValue::set(email),
            password: ActiveValue::set(new.password_hash),
            name: ActiveValue::set(name),
            role: ActiveValue::set(new.role.to_string()),
            active: ActiveValue::set(new.active),
            area_roles: ActiveValue::set(new.area_roles),
            email_verified_at: ActiveValue::set(new.email_verified.then(|| Utc::now().into())),
            ..Default::default()
        }
        .insert(db)
        .await?;

        Ok(user)
    }

    /// O JWT de uma sessão nova.
    ///
    /// # Errors
    ///
    /// when could not convert user claims to jwt token
    pub fn generate_jwt(&self, secret: &str, expiration: u64) -> ModelResult<String> {
        let session_id = Uuid::new_v4().to_string();
        self.generate_jwt_for_session(secret, expiration, &session_id, Utc::now().timestamp())
    }

    /// O JWT que continua a sessão `session_id` (renovação, troca da própria
    /// senha), iniciada em `signed_in_at`.
    ///
    /// # Errors
    ///
    /// when could not convert user claims to jwt token
    pub fn generate_jwt_for_session(
        &self,
        secret: &str,
        expiration: u64,
        session_id: &str,
        signed_in_at: i64,
    ) -> ModelResult<String> {
        let claims = Map::from_iter([
            (SESSION_STAMP_CLAIM.to_owned(), self.session_stamp().into()),
            (SESSION_ID_CLAIM.to_owned(), session_id.into()),
            (ISSUED_AT_CLAIM.to_owned(), Utc::now().timestamp().into()),
            (SIGNED_IN_AT_CLAIM.to_owned(), signed_in_at.into()),
        ]);
        jwt::JWT::new(secret)
            .generate_token(expiration, self.pid.to_string(), claims)
            .map_err(ModelError::from)
    }

    /// Marca da senha atual, levada no JWT: trocar a senha muda a marca e
    /// encerra toda sessão aberta com a anterior, sem guardar token no banco.
    /// É o resumo do hash Argon2 (que tem sal), não da senha.
    fn session_stamp(&self) -> String {
        let mut stamp = sha256_hex(&self.password);
        stamp.truncate(16);
        stamp
    }

    /// O token foi emitido para a senha atual? Token sem a marca (emitido
    /// antes de ela existir) vale até expirar.
    #[must_use]
    pub fn accepts_session(&self, claims: &Map<String, serde_json::Value>) -> bool {
        claims
            .get(SESSION_STAMP_CLAIM)
            .is_none_or(|stamp| stamp.as_str() == Some(self.session_stamp().as_str()))
    }
}

impl ActiveModel {
    /// Sets the email verification information for the user and
    /// updates it in the database.
    ///
    /// This method is used to record the timestamp when the email verification
    /// was sent and generate a unique verification token for the user.
    ///
    /// # Errors
    ///
    /// when has DB query error
    pub async fn set_email_verification_sent(
        mut self,
        db: &DatabaseConnection,
    ) -> ModelResult<Model> {
        self.email_verification_sent_at = ActiveValue::set(Some(Utc::now().into()));
        self.email_verification_token = ActiveValue::Set(Some(Uuid::new_v4().to_string()));
        self.update(db).await.map_err(ModelError::from)
    }

    /// Records the verification time when a user verifies their
    /// email and updates it in the database.
    ///
    /// This method sets the timestamp when the user successfully verifies their
    /// email.
    ///
    /// # Errors
    ///
    /// when has DB query error
    pub async fn verified(mut self, db: &DatabaseConnection) -> ModelResult<Model> {
        self.email_verified_at = ActiveValue::set(Some(Utc::now().into()));
        // Invalidate the verification token so it cannot be replayed after use.
        self.email_verification_token = ActiveValue::Set(None);
        self.update(db).await.map_err(ModelError::from)
    }

    /// Grava a senha nova, em hash. As sessões abertas com a anterior deixam de
    /// valer (ver [`Model::accepts_session`]).
    ///
    /// # Errors
    ///
    /// Senha fora da política, falha do hash ou erro do banco.
    pub async fn change_password(
        mut self,
        db: &DatabaseConnection,
        password: &str,
    ) -> ModelResult<Model> {
        validate_password(password).map_err(|e| {
            let mut errors = validator::ValidationErrors::new();
            errors.add("password", e);
            ModelError::Validation(errors.into())
        })?;
        self.password = ActiveValue::set(hash_password_off_runtime(password.to_owned()).await?);
        self.update(db).await.map_err(ModelError::from)
    }

    /// Creates a magic link token for passwordless authentication.
    ///
    /// Generates a random token with a specified length and sets an expiration time
    /// for the magic link. This method is used to initiate the magic link authentication flow.
    ///
    /// # Errors
    /// - Returns an error if database update fails
    pub async fn create_magic_link(mut self, db: &DatabaseConnection) -> ModelResult<Model> {
        let random_str = hash::random_string(MAGIC_LINK_LENGTH as usize);
        let expired = Utc::now() + Duration::minutes(MAGIC_LINK_EXPIRATION_MIN.into());

        self.magic_link_token = ActiveValue::set(Some(random_str));
        self.magic_link_expiration = ActiveValue::set(Some(expired.into()));
        self.update(db).await.map_err(ModelError::from)
    }

    /// Verifies and invalidates the magic link after successful authentication.
    ///
    /// Clears the magic link token and expiration time after the user has
    /// successfully authenticated using the magic link.
    ///
    /// # Errors
    /// - Returns an error if database update fails
    pub async fn clear_magic_link(mut self, db: &DatabaseConnection) -> ModelResult<Model> {
        self.magic_link_token = ActiveValue::set(None);
        self.magic_link_expiration = ActiveValue::set(None);
        self.update(db).await.map_err(ModelError::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_de_login_nao_exibe_a_senha() {
        let params = LoginParams {
            email: "user@example.com".to_string(),
            password: "SenhaForte1".to_string(),
        };
        let debug = format!("{:?}", params);
        assert!(debug.contains("user@example.com"));
        assert!(!debug.contains("SenhaForte1"));
        assert!(debug.contains("[REDACTED]"));
    }

    #[test]
    fn debug_de_registro_nao_exibe_a_senha() {
        let params = RegisterParams {
            email: "user@example.com".to_string(),
            password: "SenhaForte1".to_string(),
            name: "User".to_string(),
        };
        let debug = format!("{:?}", params);
        assert!(debug.contains("user@example.com"));
        assert!(!debug.contains("SenhaForte1"));
        assert!(debug.contains("[REDACTED]"));
    }

    fn claims(value: serde_json::Value) -> Map<String, serde_json::Value> {
        value.as_object().cloned().expect("objeto")
    }

    #[test]
    fn a_sessao_renova_depois_de_um_setimo_da_validade() {
        const WEEK: u64 = 604_800;
        let now = Utc::now();
        let issued = |age: Duration| {
            claims(serde_json::json!({ "pwd": "x", "iat": (now - age).timestamp() }))
        };
        assert!(!session_needs_renewal(
            &issued(Duration::hours(23)),
            WEEK,
            now
        ));
        assert!(session_needs_renewal(
            &issued(Duration::hours(25)),
            WEEK,
            now
        ));
        // Relógio que andou para trás não renova a cada pedido.
        assert!(!session_needs_renewal(
            &issued(Duration::hours(-2)),
            WEEK,
            now
        ));
    }

    #[test]
    fn token_antigo_renova_so_se_a_senha_dele_for_conhecida() {
        let now = Utc::now();
        let with_stamp = claims(serde_json::json!({ "pwd": "x" }));
        assert!(session_needs_renewal(&with_stamp, 604_800, now));
        let without_stamp = claims(serde_json::json!({ "iat": 0 }));
        assert!(!session_needs_renewal(&without_stamp, 604_800, now));
    }

    #[test]
    fn a_renovacao_para_noventa_dias_depois_do_login() {
        let now = Utc::now();
        let ago = |days| (now - Duration::days(days)).timestamp();
        let due = |value| session_needs_renewal(&claims(value), 604_800, now);
        assert!(due(
            serde_json::json!({ "pwd": "x", "iat": ago(2), "auth_time": ago(89) })
        ));
        assert!(!due(
            serde_json::json!({ "pwd": "x", "iat": ago(2), "auth_time": ago(90) })
        ));

        // Token antigo: conta da emissão; sem ela, da renovação.
        let old = claims(serde_json::json!({ "pwd": "x", "iat": ago(5) }));
        assert_eq!(signed_in_at(&old, now), ago(5));
        let older = claims(serde_json::json!({ "pwd": "x" }));
        assert_eq!(signed_in_at(&older, now), now.timestamp());
    }
}
