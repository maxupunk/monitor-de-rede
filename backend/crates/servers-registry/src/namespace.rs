//! Renomear um namespace do registry (`loja/…` → `mercado/…`).
//!
//! Só o nome do repositório muda: manifests, tags, camadas, envios em
//! andamento e o que está fixado apontam para o **id** dele. Quem decide a
//! troca e guarda os nomes antigos é o deploy
//! (`netmonitor_servers::deploys::identifier`).

use chrono::Utc;
use sea_orm::{ActiveModelTrait, ConnectionTrait, DatabaseConnection, EntityTrait, Set};

use netmonitor_core::{
    models::{
        registry_namespace_aliases::{self, Model as Alias},
        registry_repositories, users,
    },
    shared::{
        errors::{AppError, AppResult},
        personal_token,
        transaction::begin_write,
    },
};

use netmonitor_servers::deploys::identifier;

use crate::{catalog, names, tokens, views::RegistryAliasTokenView};

/// Move os repositórios de `from` para `to`. Cada um é travado antes: a
/// coleta e os envios que o têm nas mãos terminam primeiro, e os próximos já
/// leem o nome novo.
///
/// # Errors
///
/// `Conflict` quando já há imagens em `to`; `Validation` com nome longo
/// demais; erro do banco.
pub async fn rename<C: ConnectionTrait>(db: &C, from: &str, to: &str) -> AppResult<()> {
    if let Some(other) = registry_repositories::in_namespace(db, to).await?.first() {
        return Err(AppError::conflict(format!(
            "Já existem imagens em \"{to}\" no registry ({}): escolha outro identificador",
            other.name
        )));
    }
    for repository in registry_repositories::in_namespace(db, from).await? {
        move_one(db, repository.id, from, to).await?;
    }
    Ok(())
}

async fn move_one<C: ConnectionTrait>(db: &C, id: i64, from: &str, to: &str) -> AppResult<()> {
    let repository = catalog::lock_repository(db, id).await?;
    let Some(rest) = repository.name.strip_prefix(from) else {
        return Ok(());
    };
    let name = format!("{to}{rest}");
    if !names::valid_name(&name) {
        return Err(AppError::validation(format!(
            "Nome de repositório inválido: {name}"
        )));
    }
    let mut active: registry_repositories::ActiveModel = repository.into();
    active.name = Set(name);
    active.update(db).await?;
    Ok(())
}

/// Recolhe o repositório que um envio criou no nome antigo entre a leitura e a
/// confirmação da troca. Depois dela o nome antigo é apelido, e
/// [`catalog::ensure_repository`] não cria mais nada ali.
///
/// # Errors
///
/// Erro do banco.
pub async fn sweep(db: &DatabaseConnection, from: &str, to: &str) -> AppResult<()> {
    for repository in registry_repositories::in_namespace(db, from).await? {
        let name = format!("{to}{}", &repository.name[from.len()..]);
        let txn = begin_write(db).await?;
        if registry_repositories::by_name(&txn, &name).await?.is_some() {
            // O mesmo nome já nasceu do lado novo: o antigo fica como está,
            // sem apagar o que o envio guardou.
            tracing::warn!(repository = %repository.name, %name, "repositório ficou no nome antigo");
            continue;
        }
        move_one(&txn, repository.id, from, to).await?;
        txn.commit().await?;
    }
    Ok(())
}

/// Libera um nome antigo. Os tokens que o citam passam a citar o nome atual na
/// mesma transação: continuam alcançando as mesmas imagens, e nunca as de quem
/// adotar o nome depois. Devolve o apelido e quantos tokens mudaram.
///
/// # Errors
///
/// `NotFound`; erro do banco.
pub async fn release(db: &DatabaseConnection, id: i64) -> AppResult<(Alias, usize)> {
    let txn = begin_write(db).await?;
    let alias = identifier::release_alias(&txn, id).await?;
    let moved = tokens::move_scopes(&txn, &alias.namespace, &alias.target).await?;
    txn.commit().await?;
    Ok((alias, moved))
}

/// Os tokens válidos cujo escopo muda ao liberar este nome.
///
/// # Errors
///
/// `NotFound`; erro do banco.
pub async fn tokens_to_move(
    db: &DatabaseConnection,
    id: i64,
) -> AppResult<Vec<RegistryAliasTokenView>> {
    let alias = registry_namespace_aliases::Entity::find_by_id(id)
        .one(db)
        .await?
        .ok_or_else(|| AppError::not_found("Nome antigo não encontrado"))?;
    let now = Utc::now();
    let affected: Vec<_> = tokens::list(db, None)
        .await?
        .into_iter()
        .filter(|row| personal_token::is_usable(row.revoked_at, row.expires_at, now))
        .filter_map(|row| {
            let from = tokens::scope_of(&row);
            let to = from.moved(&alias.namespace, &alias.target)?;
            Some((row, from.repositories, to.repositories))
        })
        .collect();
    let mut views = Vec::with_capacity(affected.len());
    for (row, from, to) in affected {
        let owner = users::Entity::find_by_id(row.user_id)
            .one(db)
            .await?
            .map(|user| user.name)
            .unwrap_or_default();
        views.push(RegistryAliasTokenView {
            id: row.id,
            name: row.name,
            owner,
            from,
            to,
        });
    }
    Ok(views)
}
