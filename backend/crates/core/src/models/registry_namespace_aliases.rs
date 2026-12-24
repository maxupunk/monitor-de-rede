//! Os nomes antigos do registry (ADR 022): `loja/…` depois de o identificador
//! da aplicação virar `mercado`.
//!
//! O nome antigo só serve para **ler**: quem o usa (um container no ar, um
//! compose escrito à mão) continua baixando a imagem, que é a mesma. Enquanto
//! o apelido existe, nenhum repositório mora debaixo dele, e ele aponta sempre
//! para um nome atual — nunca para outro apelido.

use sea_orm::{entity::prelude::*, QueryOrder};

use super::registry_repositories;

pub use super::_entities::registry_namespace_aliases::{ActiveModel, Column, Entity, Model};

pub type RegistryNamespaceAliases = Entity;

impl ActiveModelBehavior for ActiveModel {}

/// O apelido com este nome.
///
/// # Errors
///
/// Banco.
pub async fn find<C: ConnectionTrait>(db: &C, namespace: &str) -> Result<Option<Model>, DbErr> {
    Entity::find()
        .filter(Column::Namespace.eq(namespace))
        .one(db)
        .await
}

/// `loja/api` → `mercado/api`, quando `loja` é um nome antigo.
///
/// # Errors
///
/// Banco.
pub async fn renamed_to<C: ConnectionTrait>(
    db: &C,
    repository: &str,
) -> Result<Option<String>, DbErr> {
    let Some((namespace, rest)) = repository.split_once('/') else {
        return Ok(None);
    };
    Ok(find(db, namespace)
        .await?
        .map(|alias| format!("{}/{rest}", alias.target)))
}

/// Todos os nomes do mesmo repositório: o atual primeiro, depois os antigos.
///
/// # Errors
///
/// Banco.
pub async fn equivalent_names<C: ConnectionTrait>(
    db: &C,
    repository: &str,
) -> Result<Vec<String>, DbErr> {
    let current = renamed_to(db, repository)
        .await?
        .unwrap_or_else(|| repository.to_string());
    let mut names = vec![current.clone()];
    if let Some((namespace, rest)) = current.split_once('/') {
        let aliases = Entity::find()
            .filter(Column::Target.eq(namespace))
            .order_by_asc(Column::Id)
            .all(db)
            .await?;
        names.extend(
            aliases
                .into_iter()
                .map(|alias| format!("{}/{rest}", alias.namespace)),
        );
    }
    Ok(names)
}

/// O repositório por qualquer um dos nomes dele, o atual ou um antigo.
///
/// # Errors
///
/// Banco.
pub async fn find_repository<C: ConnectionTrait>(
    db: &C,
    name: &str,
) -> Result<Option<registry_repositories::Model>, DbErr> {
    if let Some(found) = registry_repositories::by_name(db, name).await? {
        return Ok(Some(found));
    }
    match renamed_to(db, name).await? {
        Some(current) => registry_repositories::by_name(db, &current).await,
        None => Ok(None),
    }
}
