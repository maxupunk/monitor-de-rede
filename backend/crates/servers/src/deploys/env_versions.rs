//! As versões do `.env` de cada alvo.
//!
//! Salvar nunca sobrescreve: cria uma versão nova, cifrada. O deploy guarda
//! qual versão usou — é isso que deixa o rollback voltar a imagem **e** o
//! `.env` que funcionava com ela.

use std::collections::HashMap;

use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, EntityTrait, QueryFilter,
    QueryOrder, QuerySelect, Set,
};
use serde_json::json;

use netmonitor_core::{
    models::deploy_env_versions,
    shared::{
        crypto,
        errors::{AppError, AppResult},
        transaction::begin_write,
    },
};

use super::{
    env::{self, EnvDiff},
    runs,
};

/// # Errors
///
/// `Validation` do conteúdo; banco.
pub async fn save<C: ConnectionTrait>(
    db: &C,
    target_id: i64,
    content: &str,
    note: Option<String>,
    author: Option<String>,
) -> AppResult<deploy_env_versions::Model> {
    env::validate(content)?;
    let note = note
        .map(|note| note.trim().chars().take(200).collect::<String>())
        .filter(|note| !note.is_empty());
    Ok(deploy_env_versions::ActiveModel {
        target_id: Set(target_id),
        content_encrypted: Set(crypto::encrypt(content)?),
        keys: Set(json!(env::keys(content))),
        created_by: Set(author.map(|author| author.chars().take(120).collect())),
        note: Set(note),
        ..Default::default()
    }
    .insert(db)
    .await?)
}

/// Salva e leva a versão nova aos deploys do alvo que ainda não começaram:
/// quem corrige o `.env` com um deploy esperando aprovação espera que ele suba
/// já corrigido. Devolve também os deploys que mudaram.
///
/// # Errors
///
/// Como [`save`].
pub async fn save_for_pending(
    db: &DatabaseConnection,
    target_id: i64,
    content: &str,
    note: Option<String>,
    author: Option<String>,
) -> AppResult<(deploy_env_versions::Model, Vec<i64>)> {
    let txn = begin_write(db).await?;
    let version = save(&txn, target_id, content, note, author).await?;
    let adopted = runs::adopt_env(&txn, target_id, version.id).await?;
    txn.commit().await?;
    Ok((version, adopted))
}

/// Mais recentes primeiro.
///
/// # Errors
///
/// Banco.
pub async fn list<C: ConnectionTrait>(
    db: &C,
    target_id: i64,
) -> AppResult<Vec<deploy_env_versions::Model>> {
    Ok(deploy_env_versions::Entity::find()
        .filter(deploy_env_versions::Column::TargetId.eq(target_id))
        .order_by_desc(deploy_env_versions::Column::Id)
        .all(db)
        .await?)
}

/// A versão em vigor: a mais nova.
///
/// # Errors
///
/// Banco.
pub async fn current<C: ConnectionTrait>(
    db: &C,
    target_id: i64,
) -> AppResult<Option<deploy_env_versions::Model>> {
    Ok(deploy_env_versions::Entity::find()
        .filter(deploy_env_versions::Column::TargetId.eq(target_id))
        .order_by_desc(deploy_env_versions::Column::Id)
        .one(db)
        .await?)
}

/// A versão em vigor do `.env` para cada alvo em `target_ids`, em lote (2 consultas).
///
/// # Errors
///
/// Banco.
pub async fn current_by_targets<C: ConnectionTrait>(
    db: &C,
    target_ids: &[i64],
) -> AppResult<HashMap<i64, deploy_env_versions::Model>> {
    if target_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let pairs: Vec<(i64, Option<i64>)> = deploy_env_versions::Entity::find()
        .select_only()
        .column(deploy_env_versions::Column::TargetId)
        .column_as(deploy_env_versions::Column::Id.max(), "max_id")
        .filter(deploy_env_versions::Column::TargetId.is_in(target_ids.iter().copied()))
        .group_by(deploy_env_versions::Column::TargetId)
        .into_tuple::<(i64, Option<i64>)>()
        .all(db)
        .await?;
    let ids: Vec<i64> = pairs.into_iter().filter_map(|(_, id)| id).collect();
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    Ok(deploy_env_versions::Entity::find()
        .filter(deploy_env_versions::Column::Id.is_in(ids))
        .all(db)
        .await?
        .into_iter()
        .map(|version| (version.target_id, version))
        .collect())
}

/// # Errors
///
/// `404`.
pub async fn find<C: ConnectionTrait>(db: &C, id: i64) -> AppResult<deploy_env_versions::Model> {
    deploy_env_versions::Entity::find_by_id(id)
        .one(db)
        .await?
        .ok_or_else(|| AppError::not_found("Versão do .env não encontrada"))
}

/// O conteúdo em claro.
///
/// # Errors
///
/// `Validation` quando a `ENCRYPTION_KEY` mudou.
pub fn reveal(version: &deploy_env_versions::Model) -> AppResult<String> {
    crypto::decrypt(&version.content_encrypted).map_err(|_| {
        AppError::validation(
            "Esta versão do .env não pode ser lida: a ENCRYPTION_KEY mudou. Salve o .env de novo.",
        )
    })
}

/// O que mudaria salvando `content` no lugar da versão atual.
///
/// # Errors
///
/// Banco; versão atual ilegível.
pub async fn preview<C: ConnectionTrait>(
    db: &C,
    target_id: i64,
    content: &str,
) -> AppResult<EnvDiff> {
    env::validate(content)?;
    let before = match current(db, target_id).await? {
        Some(version) => reveal(&version)?,
        None => String::new(),
    };
    Ok(env::diff(&before, content))
}

/// As chaves gravadas na versão, sem decifrar.
#[must_use]
pub fn keys_of(version: &deploy_env_versions::Model) -> Vec<String> {
    serde_json::from_value(version.keys.clone()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use sea_orm::{ActiveModelTrait, Set};

    use super::*;
    use crate::deploys::{testing::*, RunStatus, RunTrigger};

    #[tokio::test]
    async fn salvar_o_env_alcanca_os_pendentes_menos_a_restauracao() {
        let ctx = test_ctx().await;
        let agent = insert_agent(&ctx, "srv").await;
        let app = insert_app(&ctx, "App", "app").await;
        let target = insert_target(&ctx, app.id, agent.id, "Prod", "app", true).await;
        let old = save(&ctx.db, target.id, "A=1", None, None)
            .await
            .expect("versão antiga");
        let mut ids = Vec::new();
        for (status, trigger) in [
            (RunStatus::AwaitingApproval, RunTrigger::Webhook),
            (RunStatus::Scheduled, RunTrigger::Rollback),
            (RunStatus::Running, RunTrigger::Manual),
        ] {
            let run = insert_run(&ctx, app.id, target.id, status, None).await;
            let mut active: netmonitor_core::models::deploy_runs::ActiveModel = run.into();
            active.trigger = Set(trigger.as_str().into());
            active.env_version_id = Set(Some(old.id));
            ids.push(active.update(&ctx.db).await.expect("deploy").id);
        }

        let (version, adopted) = save_for_pending(&ctx.db, target.id, "A=2", None, None)
            .await
            .expect("salvo");

        assert_eq!(adopted, vec![ids[0]]);
        let mut used = Vec::new();
        for id in ids {
            used.push(
                runs::find(&ctx.db, id)
                    .await
                    .expect("deploy")
                    .env_version_id,
            );
        }
        assert_eq!(used, vec![Some(version.id), Some(old.id), Some(old.id)]);
    }
}
