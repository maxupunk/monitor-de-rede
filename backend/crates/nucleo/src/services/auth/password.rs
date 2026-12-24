//! A troca da própria senha.

use sea_orm::{DatabaseConnection, IntoActiveModel};
use serde::Deserialize;

use super::setup::map_model_error;
use crate::{
    models::users::{self, validate_password},
    services::shared::errors::{AppError, AppResult, FieldError},
};

/// Sem `Debug`: leva duas senhas.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangePasswordParams {
    pub current_password: String,
    pub new_password: String,
}

/// O que o pedido deu.
pub enum PasswordChange {
    Changed(Box<users::Model>),
    /// A senha atual não confere: nada mudou.
    WrongCurrent,
}

/// O erro da senha atual, no campo dela. Não é um `401`: a sessão vale, e a
/// tela trata o `401` como sessão encerrada.
#[must_use]
pub fn wrong_current_password() -> AppError {
    field_error("currentPassword", "A senha atual não confere.")
}

fn field_error(field: &str, message: impl Into<String>) -> AppError {
    AppError::ValidationFields(vec![FieldError {
        field: field.to_owned(),
        message: message.into(),
    }])
}

/// Troca a senha do usuário, que prova ser ele com a atual.
///
/// # Errors
///
/// `422` com a senha nova fora da política ou igual à atual; erro do banco.
pub async fn change_own(
    db: &DatabaseConnection,
    user: users::Model,
    params: ChangePasswordParams,
) -> AppResult<PasswordChange> {
    validate_password(&params.new_password).map_err(|error| {
        let message = error.message.unwrap_or(error.code);
        field_error("newPassword", message)
    })?;
    if !user
        .verify_password_async(params.current_password.clone())
        .await
    {
        return Ok(PasswordChange::WrongCurrent);
    }
    if params.new_password == params.current_password {
        return Err(field_error(
            "newPassword",
            "A senha nova precisa ser diferente da atual.",
        ));
    }
    let user = user
        .into_active_model()
        .change_password(db, &params.new_password)
        .await
        .map_err(map_model_error)?;
    Ok(PasswordChange::Changed(Box::new(user)))
}
