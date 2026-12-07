//! CRUD e validação das políticas de atualização de imagens (ADR 030).

use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, EntityTrait, PaginatorTrait, QueryFilter,
    QueryOrder, Set, TransactionSession, TransactionTrait,
};

use netmonitor_core::{
    agents::identity,
    models::{image_update_policies, probes},
    shared::{
        errors::{AppError, AppResult},
        transaction::begin_write,
    },
};

use super::{PolicyScope, UpdateMode};
use crate::{
    deploys::{credentials, github::split_repository, window::Window},
    dtos::image_updates::ImageUpdatePolicyInput,
};

/// Entrada já validada e normalizada para gravar em `image_update_policies`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidPolicy {
    pub probe_id: i64,
    pub scope: PolicyScope,
    pub target: String,
    pub mode: UpdateMode,
    pub github_repository: Option<String>,
    pub github_ref: Option<String>,
    pub credential_id: Option<i64>,
    pub window_start: Option<String>,
    pub window_end: Option<String>,
    pub requires_approval: bool,
}

fn clean_opt(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string)
}

impl ValidPolicy {
    /// Validação pura da política (sem acesso ao banco).
    ///
    /// # Errors
    ///
    /// `Validation` com alvo, repositório (obrigatório em `auto_ci`), ref ou
    /// janela inválidos.
    pub fn validate(input: &ImageUpdatePolicyInput) -> AppResult<Self> {
        let target = input.target.trim().trim_start_matches('/');
        match input.scope {
            PolicyScope::Host => {
                if !target.is_empty() {
                    return Err(AppError::validation(
                        "Política de servidor não aceita alvo: deixe 'target' vazio",
                    ));
                }
            }
            PolicyScope::Project | PolicyScope::Container => {
                if target.is_empty() || target.len() > 255 || target.chars().any(char::is_control) {
                    return Err(AppError::validation(
                        "Informe um alvo válido (até 255 caracteres)",
                    ));
                }
            }
        }

        let github_repository = clean_opt(input.github_repository.as_deref())
            .map(|repo| repo.trim_end_matches(".git").to_string());
        if let Some(repo) = github_repository.as_deref() {
            if repo.len() > 140 || split_repository(repo).is_none() {
                return Err(AppError::validation(
                    "Repositório GitHub inválido: use dono/repo",
                ));
            }
        }
        if input.mode == UpdateMode::AutoCi && github_repository.is_none() {
            return Err(AppError::validation(
                "O modo auto_ci exige informar o repositório GitHub (dono/repo)",
            ));
        }

        let github_ref = clean_opt(input.github_ref.as_deref());
        if let Some(reference) = github_ref.as_deref() {
            if reference.len() > 255 || reference.chars().any(char::is_control) {
                return Err(AppError::validation("Ref do GitHub inválida"));
            }
        }

        let window_start = clean_opt(input.window_start.as_deref());
        let window_end = clean_opt(input.window_end.as_deref());
        Window::from_columns(window_start.as_deref(), window_end.as_deref())?;

        Ok(Self {
            probe_id: input.agent_id,
            scope: input.scope,
            target: target.to_string(),
            mode: input.mode,
            github_repository,
            github_ref,
            credential_id: input.credential_id,
            window_start,
            window_end,
            requires_approval: input.requires_approval,
        })
    }
}

async fn ensure_agent<C: ConnectionTrait>(db: &C, id: i64) -> AppResult<probes::Model> {
    identity::list(db)
        .await?
        .into_iter()
        .find(|probe| probe.id == id && probe.status != probes::STATUS_REVOKED)
        .ok_or_else(|| AppError::not_found("Servidor (agente) não encontrado"))
}

async fn ensure_unique<C: ConnectionTrait>(
    db: &C,
    policy: &ValidPolicy,
    except: Option<i64>,
) -> AppResult<()> {
    let mut query = image_update_policies::Entity::find()
        .filter(image_update_policies::Column::ProbeId.eq(policy.probe_id))
        .filter(image_update_policies::Column::Scope.eq(policy.scope.as_str()))
        .filter(image_update_policies::Column::Target.eq(&policy.target));
    if let Some(id) = except {
        query = query.filter(image_update_policies::Column::Id.ne(id));
    }
    if query.count(db).await? > 0 {
        return Err(AppError::conflict(
            "Já existe uma política cadastrada para este servidor, escopo e alvo",
        ));
    }
    Ok(())
}

/// Lista todas as políticas cadastradas, ordenadas por servidor, escopo e alvo.
///
/// # Errors
///
/// Banco.
pub async fn list<C: ConnectionTrait>(db: &C) -> AppResult<Vec<image_update_policies::Model>> {
    Ok(image_update_policies::Entity::find()
        .order_by_asc(image_update_policies::Column::ProbeId)
        .order_by_asc(image_update_policies::Column::Scope)
        .order_by_asc(image_update_policies::Column::Target)
        .all(db)
        .await?)
}

/// Lista as políticas de um servidor específico.
///
/// # Errors
///
/// Banco.
pub async fn list_for_probe<C: ConnectionTrait>(
    db: &C,
    probe_id: i64,
) -> AppResult<Vec<image_update_policies::Model>> {
    Ok(image_update_policies::Entity::find()
        .filter(image_update_policies::Column::ProbeId.eq(probe_id))
        .order_by_asc(image_update_policies::Column::Scope)
        .order_by_asc(image_update_policies::Column::Target)
        .all(db)
        .await?)
}

/// Busca uma política por id.
///
/// # Errors
///
/// `404` quando não existe.
pub async fn find<C: ConnectionTrait>(db: &C, id: i64) -> AppResult<image_update_policies::Model> {
    image_update_policies::Entity::find_by_id(id)
        .one(db)
        .await?
        .ok_or_else(|| AppError::not_found("Política de atualização não encontrada"))
}

/// Cria uma nova política.
///
/// # Errors
///
/// `Validation`; `404` do agente ou credencial; `409` se já existir para
/// `(probe_id, scope, target)`.
pub async fn create<C: ConnectionTrait + TransactionTrait>(
    db: &C,
    input: &ImageUpdatePolicyInput,
    author: Option<&str>,
) -> AppResult<image_update_policies::Model> {
    let valid = ValidPolicy::validate(input)?;
    ensure_agent(db, valid.probe_id).await?;
    if let Some(credential_id) = valid.credential_id {
        credentials::find(db, credential_id).await?;
    }
    let txn = begin_write(db).await?;
    ensure_unique(&txn, &valid, None).await?;
    let row = image_update_policies::ActiveModel {
        probe_id: Set(valid.probe_id),
        scope: Set(valid.scope.as_str().to_string()),
        target: Set(valid.target),
        mode: Set(valid.mode.as_str().to_string()),
        github_repository: Set(valid.github_repository),
        github_ref: Set(valid.github_ref),
        credential_id: Set(valid.credential_id),
        window_start: Set(valid.window_start),
        window_end: Set(valid.window_end),
        requires_approval: Set(valid.requires_approval),
        created_by: Set(author.map(ToString::to_string)),
        ..Default::default()
    }
    .insert(&txn)
    .await?;
    txn.commit().await?;
    Ok(row)
}

/// Atualiza uma política existente.
///
/// # Errors
///
/// `Validation`; `404`; `409` se colidir com outra política.
pub async fn update<C: ConnectionTrait + TransactionTrait>(
    db: &C,
    id: i64,
    input: &ImageUpdatePolicyInput,
) -> AppResult<image_update_policies::Model> {
    let valid = ValidPolicy::validate(input)?;
    ensure_agent(db, valid.probe_id).await?;
    if let Some(credential_id) = valid.credential_id {
        credentials::find(db, credential_id).await?;
    }
    let txn = begin_write(db).await?;
    let row = find(&txn, id).await?;
    ensure_unique(&txn, &valid, Some(id)).await?;
    let mut active: image_update_policies::ActiveModel = row.into();
    active.probe_id = Set(valid.probe_id);
    active.scope = Set(valid.scope.as_str().to_string());
    active.target = Set(valid.target);
    active.mode = Set(valid.mode.as_str().to_string());
    active.github_repository = Set(valid.github_repository);
    active.github_ref = Set(valid.github_ref);
    active.credential_id = Set(valid.credential_id);
    active.window_start = Set(valid.window_start);
    active.window_end = Set(valid.window_end);
    active.requires_approval = Set(valid.requires_approval);
    let updated = active.update(&txn).await?;
    txn.commit().await?;
    Ok(updated)
}

/// Remove uma política.
///
/// # Errors
///
/// `404`; banco.
pub async fn delete<C: ConnectionTrait + TransactionTrait>(
    db: &C,
    id: i64,
) -> AppResult<image_update_policies::Model> {
    let txn = begin_write(db).await?;
    let row = find(&txn, id).await?;
    image_update_policies::Entity::delete_by_id(id)
        .exec(&txn)
        .await?;
    txn.commit().await?;
    Ok(row)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> ImageUpdatePolicyInput {
        ImageUpdatePolicyInput {
            agent_id: 12,
            scope: PolicyScope::Project,
            target: "portal".into(),
            mode: UpdateMode::AutoCi,
            github_repository: Some("acme/portal".into()),
            github_ref: Some("main".into()),
            credential_id: None,
            window_start: Some("23:00".into()),
            window_end: Some("05:00".into()),
            requires_approval: false,
        }
    }

    #[test]
    fn auto_ci_exige_repositorio() {
        let mut input = sample();
        input.github_repository = None;
        assert!(ValidPolicy::validate(&input).is_err());

        let mut ok = sample();
        ok.github_repository = Some(" acme/portal.git ".into());
        let valid = ValidPolicy::validate(&ok).expect("ok");
        assert_eq!(valid.github_repository.as_deref(), Some("acme/portal"));
    }

    #[test]
    fn escopo_e_janela_validados() {
        let mut host_with_target = sample();
        host_with_target.scope = PolicyScope::Host;
        assert!(ValidPolicy::validate(&host_with_target).is_err());

        host_with_target.target = String::new();
        host_with_target.mode = UpdateMode::Notify;
        host_with_target.github_repository = None;
        assert!(ValidPolicy::validate(&host_with_target).is_ok());

        let mut half_window = sample();
        half_window.window_end = None;
        assert!(ValidPolicy::validate(&half_window).is_err());
    }
}
