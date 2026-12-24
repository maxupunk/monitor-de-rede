//! A chave privada VAPID, que assina as notificações Web Push, em
//! `system_settings`.
//!
//! Mora cifrada com a `ENCRYPTION_KEY`, em [`SEALED`]. [`PLAIN`] é de antes da
//! cifra, ou de um backup antigo restaurado; havendo as duas, vale a em claro,
//! gravada depois por uma versão que não cifrava. A pública não é segredo e
//! segue como estava.

use sea_orm::{
    sea_query::{Alias, Expr, ExprTrait, Query},
    ConnectionTrait,
};

use super::{crypto, errors::AppResult};
use crate::models::system_settings;

pub const PLAIN: &str = "vapid_private_key";
pub const SEALED: &str = "vapid_private_key_encrypted";

/// A chave gravada. `None`: não há, ou a `ENCRYPTION_KEY` deste processo não a
/// abre.
///
/// # Errors
///
/// Erro do banco.
pub async fn load<C: ConnectionTrait>(db: &C) -> AppResult<Option<String>> {
    // A em claro primeiro: a cifra a troca pela outra num `UPDATE` só, e nesta
    // ordem uma das duas é sempre vista.
    if let Some(key) = stored(db, PLAIN).await? {
        return Ok(Some(key));
    }
    let Some(sealed) = stored(db, SEALED).await? else {
        return Ok(None);
    };
    match crypto::decrypt(&sealed) {
        Ok(key) => Ok(Some(key)),
        Err(_) => {
            tracing::warn!("a ENCRYPTION_KEY em uso não abre a chave do Web Push");
            Ok(None)
        }
    }
}

/// Grava a chave cifrada, no lugar de qualquer outra.
///
/// # Errors
///
/// Falha ao cifrar ou erro do banco.
pub async fn store<C: ConnectionTrait>(db: &C, key: &str) -> AppResult<()> {
    system_settings::Model::set(db, SEALED, Some(crypto::encrypt(key)?)).await?;
    remove(db, PLAIN).await
}

/// Cifra no lugar a chave gravada em claro. Devolve se havia alguma. Repetir não
/// muda nada.
///
/// # Errors
///
/// Falha ao cifrar ou erro do banco. A chave em claro continua valendo.
pub async fn seal_stored<C: ConnectionTrait>(db: &C) -> AppResult<bool> {
    let Some(plain) = stored(db, PLAIN).await? else {
        return Ok(false);
    };
    let sealed = crypto::encrypt(&plain)?;
    remove(db, SEALED).await?;
    let update = Query::update()
        .table(Alias::new("system_settings"))
        .value(Alias::new("key"), SEALED)
        .value(Alias::new("value"), sealed)
        .and_where(Expr::col(Alias::new("key")).eq(PLAIN))
        .to_owned();
    Ok(db.execute(&update).await?.rows_affected() > 0)
}

async fn remove<C: ConnectionTrait>(db: &C, key: &str) -> AppResult<()> {
    let delete = Query::delete()
        .from_table(Alias::new("system_settings"))
        .and_where(Expr::col(Alias::new("key")).eq(key))
        .to_owned();
    db.execute(&delete).await?;
    Ok(())
}

/// Só a coluna lida: a migration roda antes de qualquer coluna futura da tabela.
async fn stored<C: ConnectionTrait>(db: &C, key: &str) -> AppResult<Option<String>> {
    let select = Query::select()
        .column(Alias::new("value"))
        .from(Alias::new("system_settings"))
        .and_where(Expr::col(Alias::new("key")).eq(key))
        .to_owned();
    let value: Option<String> = match db.query_one(&select).await? {
        Some(row) => row.try_get("", "value")?,
        None => None,
    };
    Ok(value.filter(|value| !value.trim().is_empty()))
}
