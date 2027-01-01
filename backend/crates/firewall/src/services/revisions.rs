//! Versionamento e histórico imutável de revisões canônicas (`firewall_revisions`).
//!
//! Todas as escritas usam `shared::transaction::begin_write` (PG 18 + SQLite)
//! e preservam os ponteiros de revisão em `firewall_targets` sem FK circular.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use netmonitor_core::{
    models::_entities::users,
    shared::{
        errors::{AppError, AppResult},
        pagination::{normalize_limit, normalize_page, paginate, PaginatedResponse},
        transaction::begin_write,
    },
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, EntityTrait, QueryFilter,
    QueryOrder, QuerySelect, Set,
};

use crate::{
    driver::{hash::canonical_sha256, RenderedArtifact},
    entities::{firewall_revisions, firewall_targets},
    model::{CanonicalRuleset, RevisionStatus},
    views::{
        FirewallRevisionDetail, FirewallRevisionSummary, RevisionDiffCounts, SaveDraftInput,
        SaveDraftResponse,
    },
};

#[must_use]
pub fn parse_revision_status(raw: &str) -> RevisionStatus {
    match raw {
        "draft" => RevisionStatus::Draft,
        "pending_confirm" => RevisionStatus::PendingConfirm,
        "applied" => RevisionStatus::Applied,
        "rolled_back" => RevisionStatus::RolledBack,
        "superseded" => RevisionStatus::Superseded,
        _ => RevisionStatus::Failed,
    }
}

fn parse_diff_counts(raw: Option<&serde_json::Value>) -> RevisionDiffCounts {
    raw.and_then(|v| serde_json::from_value::<RevisionDiffCounts>(v.clone()).ok())
        .unwrap_or_default()
}

fn map_summary(
    row: &firewall_revisions::Model,
    user_names: &HashMap<i64, String>,
) -> FirewallRevisionSummary {
    let diff = parse_diff_counts(row.diff_summary_json.as_ref());
    FirewallRevisionSummary {
        id: row.id,
        target_id: row.target_id,
        version: row.version,
        status: parse_revision_status(&row.status),
        change_note: row.change_note.clone(),
        created_by_name: row.created_by.and_then(|id| user_names.get(&id).cloned()),
        applied_by_name: row.applied_by.and_then(|id| user_names.get(&id).cloned()),
        created_at: row.created_at.with_timezone(&Utc),
        applied_at: row.applied_at.map(|t| t.with_timezone(&Utc)),
        confirmed_at: row.confirmed_at.map(|t| t.with_timezone(&Utc)),
        rolled_back_at: row.rolled_back_at.map(|t| t.with_timezone(&Utc)),
        added_count: diff.added,
        modified_count: diff.modified,
        removed_count: diff.removed,
        diff_summary: diff,
    }
}

async fn load_user_names<C: ConnectionTrait>(
    db: &C,
    rows: &[firewall_revisions::Model],
) -> AppResult<HashMap<i64, String>> {
    let mut ids: Vec<i64> = rows
        .iter()
        .flat_map(|r| [r.created_by, r.applied_by].into_iter().flatten())
        .collect();
    ids.sort_unstable();
    ids.dedup();
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let found = users::Entity::find()
        .filter(users::Column::Id.is_in(ids))
        .all(db)
        .await?;
    Ok(found.into_iter().map(|u| (u.id, u.name)).collect())
}

/// Lista todas as revisões de um alvo (modo array sem `?page`).
///
/// # Errors
///
/// `NotFound` se o alvo não existir; propaga erro do banco.
pub async fn list_all<C: ConnectionTrait>(
    db: &C,
    target_id: i64,
) -> AppResult<Vec<FirewallRevisionSummary>> {
    ensure_target_exists(db, target_id).await?;
    let rows = firewall_revisions::Entity::find()
        .filter(firewall_revisions::Column::TargetId.eq(target_id))
        .order_by_desc(firewall_revisions::Column::Version)
        .all(db)
        .await?;
    let names = load_user_names(db, &rows).await?;
    Ok(rows.iter().map(|r| map_summary(r, &names)).collect())
}

/// Lista revisões paginadas (`?page=`).
///
/// # Errors
///
/// `NotFound` se o alvo não existir; propaga erro do banco.
pub async fn list_paginated<C: ConnectionTrait>(
    db: &C,
    target_id: i64,
    page: Option<u64>,
    limit: Option<u64>,
) -> AppResult<PaginatedResponse<FirewallRevisionSummary>> {
    ensure_target_exists(db, target_id).await?;
    let query = firewall_revisions::Entity::find()
        .filter(firewall_revisions::Column::TargetId.eq(target_id))
        .order_by_desc(firewall_revisions::Column::Version);
    let raw_page = paginate(
        db,
        query,
        normalize_page(page),
        normalize_limit(limit),
        |m| m,
    )
    .await?;
    let names = load_user_names(db, &raw_page.data).await?;
    Ok(PaginatedResponse {
        data: raw_page
            .data
            .iter()
            .map(|r| map_summary(r, &names))
            .collect(),
        meta: raw_page.meta,
    })
}

/// Obtém detalhe completo de uma revisão, incluindo `canonical` e `renderedArtifacts`.
///
/// # Errors
///
/// `NotFound` se a revisão não existir para o alvo.
pub async fn get_detail<C: ConnectionTrait>(
    db: &C,
    target_id: i64,
    revision_id: i64,
) -> AppResult<FirewallRevisionDetail> {
    let row = firewall_revisions::Entity::find_by_id(revision_id)
        .filter(firewall_revisions::Column::TargetId.eq(target_id))
        .one(db)
        .await?
        .ok_or_else(|| AppError::not_found("Revisão de firewall não encontrada."))?;
    let names = load_user_names(db, std::slice::from_ref(&row)).await?;
    let canonical: CanonicalRuleset = serde_json::from_value(row.canonical_json.clone())
        .map_err(|err| AppError::Internal(anyhow::anyhow!("revisão corrompida: {err}")))?;
    let rendered_artifacts: Vec<RenderedArtifact> = row
        .rendered_artifacts_json
        .as_ref()
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();

    Ok(FirewallRevisionDetail {
        summary: map_summary(&row, &names),
        canonical,
        canonical_hash: row.canonical_hash,
        rendered_artifacts,
    })
}

/// Calcula a próxima versão sequencial para o alvo dentro da transação atual.
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn next_version<C: ConnectionTrait>(db: &C, target_id: i64) -> AppResult<i32> {
    let latest = firewall_revisions::Entity::find()
        .filter(firewall_revisions::Column::TargetId.eq(target_id))
        .order_by_desc(firewall_revisions::Column::Version)
        .limit(1)
        .one(db)
        .await?;
    Ok(latest.map_or(1, |row| row.version.saturating_add(1)))
}

/// Salva um novo rascunho canônico (`POST /api/firewall/targets/{id}/draft`).
///
/// # Errors
///
/// `NotFound` se o alvo (ou `fromRevisionId`) não existir; `Validation` sem
/// payload canônico nem revisão de origem.
pub async fn save_draft(
    db: &DatabaseConnection,
    target_id: i64,
    input: SaveDraftInput,
    user_id: Option<i64>,
    now: DateTime<Utc>,
) -> AppResult<SaveDraftResponse> {
    let canonical = match (input.canonical, input.from_revision_id) {
        (Some(c), _) => c,
        (None, Some(rev_id)) => get_detail(db, target_id, rev_id).await?.canonical,
        (None, None) => {
            return Err(AppError::validation(
                "Informe o ruleset canônico ou uma revisão de origem (`fromRevisionId`).",
            ));
        }
    };

    let (row, hash) = insert_revision(
        db,
        target_id,
        RevisionStatus::Draft,
        &canonical,
        None,
        None,
        input.change_note.as_deref(),
        user_id,
        None,
        now,
        true,
    )
    .await?;

    Ok(SaveDraftResponse {
        id: row.id,
        revision_id: row.id,
        version: row.version,
        canonical_hash: hash,
    })
}

/// Insere uma revisão imutável dentro de `begin_write`, atualizando opcionalmente
/// `firewall_targets.desired_revision_id`.
///
/// # Errors
///
/// `NotFound` se o alvo não existir; propaga erro do banco.
#[allow(clippy::too_many_arguments)]
pub async fn insert_revision(
    db: &DatabaseConnection,
    target_id: i64,
    status: RevisionStatus,
    canonical: &CanonicalRuleset,
    rendered_artifacts: Option<&[RenderedArtifact]>,
    diff_counts: Option<&RevisionDiffCounts>,
    change_note: Option<&str>,
    created_by: Option<i64>,
    applied_by: Option<i64>,
    now: DateTime<Utc>,
    update_desired_pointer: bool,
) -> AppResult<(firewall_revisions::Model, String)> {
    let canonical_json = serde_json::to_value(canonical)
        .map_err(|err| AppError::Internal(anyhow::anyhow!("erro serializando ruleset: {err}")))?;
    let canonical_hash = canonical_sha256(canonical);
    let rendered_json = rendered_artifacts
        .map(serde_json::to_value)
        .transpose()
        .map_err(|err| AppError::Internal(anyhow::anyhow!("erro serializando artefatos: {err}")))?;
    let diff_json = diff_counts
        .map(serde_json::to_value)
        .transpose()
        .map_err(|err| AppError::Internal(anyhow::anyhow!("erro serializando diff: {err}")))?;

    let txn = begin_write(db).await?;
    let target = firewall_targets::Entity::find_by_id(target_id)
        .lock_exclusive()
        .one(&txn)
        .await?
        .ok_or_else(|| AppError::not_found("Alvo de firewall não encontrado."))?;

    let version = next_version(&txn, target_id).await?;
    let note = change_note
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let applied_at = matches!(
        status,
        RevisionStatus::Applied | RevisionStatus::PendingConfirm
    )
    .then_some(now.into());
    let confirmed_at = matches!(status, RevisionStatus::Applied).then_some(now.into());

    let inserted = firewall_revisions::ActiveModel {
        target_id: Set(target_id),
        version: Set(version),
        status: Set(status.as_str().to_owned()),
        canonical_json: Set(canonical_json),
        canonical_hash: Set(canonical_hash.clone()),
        rendered_artifacts_json: Set(rendered_json),
        diff_summary_json: Set(diff_json),
        change_note: Set(note),
        created_by: Set(created_by),
        applied_by: Set(applied_by),
        applied_at: Set(applied_at),
        confirmed_at: Set(confirmed_at),
        rolled_back_at: Set(None),
        created_at: Set(now.into()),
        ..Default::default()
    }
    .insert(&txn)
    .await?;

    if update_desired_pointer {
        let mut active_target: firewall_targets::ActiveModel = target.into();
        active_target.desired_revision_id = Set(Some(inserted.id));
        active_target.updated_at = Set(now.into());
        active_target.update(&txn).await?;
    }

    txn.commit().await?;
    Ok((inserted, canonical_hash))
}

/// Carrega a revisão ativa (`applied_revision_id`) e seu `CanonicalRuleset`, se existir.
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn load_applied_revision<C: ConnectionTrait>(
    db: &C,
    target: &firewall_targets::Model,
) -> AppResult<Option<(firewall_revisions::Model, CanonicalRuleset)>> {
    let Some(rev_id) = target.applied_revision_id else {
        return Ok(None);
    };
    let Some(row) = firewall_revisions::Entity::find_by_id(rev_id)
        .filter(firewall_revisions::Column::TargetId.eq(target.id))
        .one(db)
        .await?
    else {
        return Ok(None);
    };
    let canonical: CanonicalRuleset = serde_json::from_value(row.canonical_json.clone())
        .map_err(|err| AppError::Internal(anyhow::anyhow!("revisão aplicada inválida: {err}")))?;
    Ok(Some((row, canonical)))
}

/// Carrega a revisão de rascunho (`desired_revision_id`) ou a aplicada, com fallback vazio.
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn load_effective_canonical<C: ConnectionTrait>(
    db: &C,
    target: &firewall_targets::Model,
) -> AppResult<(Option<i64>, CanonicalRuleset)> {
    for candidate in [target.desired_revision_id, target.applied_revision_id]
        .into_iter()
        .flatten()
    {
        if let Some(row) = firewall_revisions::Entity::find_by_id(candidate)
            .filter(firewall_revisions::Column::TargetId.eq(target.id))
            .one(db)
            .await?
        {
            let canonical: CanonicalRuleset = serde_json::from_value(row.canonical_json)
                .map_err(|err| AppError::Internal(anyhow::anyhow!("revisão inválida: {err}")))?;
            return Ok((Some(row.id), canonical));
        }
    }
    let guard = serde_json::from_value(target.management_guard_json.clone()).unwrap_or_default();
    Ok((
        None,
        CanonicalRuleset {
            management_guard: guard,
            ..CanonicalRuleset::default()
        },
    ))
}

async fn ensure_target_exists<C: ConnectionTrait>(db: &C, target_id: i64) -> AppResult<()> {
    firewall_targets::Entity::find_by_id(target_id)
        .one(db)
        .await?
        .ok_or_else(|| AppError::not_found("Alvo de firewall não encontrado."))?;
    Ok(())
}
