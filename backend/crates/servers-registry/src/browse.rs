//! O que a tela mostra, montado a partir do catálogo (sem HTTP aqui).

use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::Utc;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, EntityTrait, QueryFilter,
    QueryOrder, Set, Statement,
};
use serde_json::Value;

use netmonitor_core::{
    models::{
        deploy_applications, registry_exceptions, registry_feeds, registry_findings,
        registry_manifests, registry_repositories, registry_tags, users,
    },
    shared::{
        errors::{AppError, AppResult},
        transaction::begin_write,
    },
};

use netmonitor_servers::deploys::{identifier::list_aliases, usage::images_in_use};

use crate::scan::advisory::Severity;
use crate::{
    catalog, manifest, names, settings, tokens,
    views::{
        RegistryExceptionView, RegistryFeedView, RegistryFindingView, RegistryOverview,
        RegistryRepositoryDetail, RegistryRepositoryView, RegistryScanSummary, RegistryTokenView,
        RegistryVersionView,
    },
};

fn summary(row: &registry_manifests::Model) -> Option<RegistryScanSummary> {
    let status = row.scan_status.clone()?;
    let scan = row.scan.clone().unwrap_or(Value::Null);
    let count = |key: &str| {
        scan.get(key)
            .and_then(Value::as_u64)
            .and_then(|value| u32::try_from(value).ok())
            .unwrap_or(0)
    };
    Some(RegistryScanSummary {
        status,
        critical: count("critical"),
        high: count("high"),
        medium: count("medium"),
        low: count("low"),
        unknown: count("unknown"),
        packages: row.sbom_packages,
        source: scan
            .get("source")
            .and_then(Value::as_str)
            .map(ToString::to_string),
        scanned_at: row.scanned_at.map(|at| at.to_rfc3339()),
    })
}

async fn applications(
    db: &DatabaseConnection,
) -> AppResult<HashMap<i64, deploy_applications::Model>> {
    Ok(deploy_applications::Entity::find()
        .all(db)
        .await?
        .into_iter()
        .map(|app| (app.id, app))
        .collect())
}

async fn repo_bytes_all(db: &DatabaseConnection) -> AppResult<HashMap<i64, i64>> {
    let rows = db
        .query_all_raw(Statement::from_string(
            db.get_database_backend(),
            "SELECT rb.repository_id, CAST(COALESCE(SUM(b.size), 0) AS BIGINT) AS total \
             FROM registry_repository_blobs rb \
             JOIN registry_blobs b ON b.digest = rb.digest \
             GROUP BY rb.repository_id",
        ))
        .await?;
    let mut out = HashMap::with_capacity(rows.len());
    for row in rows {
        if let (Ok(repo_id), Ok(total)) = (
            row.try_get::<i64>("", "repository_id"),
            row.try_get::<i64>("", "total"),
        ) {
            out.insert(repo_id, total);
        }
    }
    Ok(out)
}

async fn repo_bytes_one(db: &DatabaseConnection, repository_id: i64) -> AppResult<i64> {
    let backend = db.get_database_backend();
    let placeholder = match backend {
        sea_orm::DatabaseBackend::Postgres => "$1",
        _ => "?",
    };
    let sql = format!(
        "SELECT CAST(COALESCE(SUM(b.size), 0) AS BIGINT) AS total \
         FROM registry_repository_blobs rb \
         JOIN registry_blobs b ON b.digest = rb.digest \
         WHERE rb.repository_id = {placeholder}"
    );
    let row = db
        .query_one_raw(Statement::from_sql_and_values(
            backend,
            sql,
            [repository_id.into()],
        ))
        .await?;
    Ok(row
        .and_then(|row| row.try_get::<i64>("", "total").ok())
        .unwrap_or(0))
}

fn build_repository_view(
    repo: &registry_repositories::Model,
    application_name: Option<String>,
    tags: &[registry_tags::Model],
    bytes: i64,
    latest_manifest: Option<&registry_manifests::Model>,
) -> RegistryRepositoryView {
    let versions: HashSet<&str> = tags
        .iter()
        .map(|tag| tag.manifest_digest.as_str())
        .collect();
    RegistryRepositoryView {
        id: repo.id,
        name: repo.name.clone(),
        application_id: repo.application_id,
        application: application_name,
        versions: u32::try_from(versions.len()).unwrap_or(u32::MAX),
        bytes,
        latest_tag: tags.first().map(|tag| tag.name.clone()),
        last_push: tags.first().map(|tag| tag.updated_at.to_rfc3339()),
        latest_scan: latest_manifest.and_then(summary),
    }
}

/// A visão geral.
///
/// # Errors
///
/// Erro do banco.
pub async fn overview(db: &DatabaseConnection) -> AppResult<RegistryOverview> {
    let settings = settings::load(db).await?;
    let apps = applications(db).await?;
    let repos = registry_repositories::Entity::find()
        .order_by_asc(registry_repositories::Column::Name)
        .all(db)
        .await?;
    let bytes_by_repo = repo_bytes_all(db).await?;
    let all_tags = registry_tags::Entity::find()
        .order_by_desc(registry_tags::Column::UpdatedAt)
        .all(db)
        .await?;
    let mut tags_by_repo: HashMap<i64, Vec<registry_tags::Model>> = HashMap::new();
    for tag in all_tags {
        tags_by_repo.entry(tag.repository_id).or_default().push(tag);
    }
    let latest_digests: Vec<String> = tags_by_repo
        .values()
        .filter_map(|tags| tags.first().map(|tag| tag.manifest_digest.clone()))
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let mut latest_manifests: HashMap<(i64, String), registry_manifests::Model> = HashMap::new();
    for chunk in latest_digests.chunks(400) {
        for row in registry_manifests::Entity::find()
            .filter(registry_manifests::Column::Digest.is_in(chunk.iter().cloned()))
            .all(db)
            .await?
        {
            latest_manifests.insert((row.repository_id, row.digest.clone()), row);
        }
    }
    let repositories: Vec<RegistryRepositoryView> = repos
        .iter()
        .map(|repo| {
            let repo_tags = tags_by_repo.get(&repo.id).map(Vec::as_slice).unwrap_or(&[]);
            let latest = repo_tags
                .first()
                .and_then(|tag| latest_manifests.get(&(repo.id, tag.manifest_digest.clone())));
            let app_name = repo
                .application_id
                .and_then(|id| apps.get(&id))
                .map(|app| app.name.clone());
            let bytes = bytes_by_repo.get(&repo.id).copied().unwrap_or(0);
            build_repository_view(repo, app_name, repo_tags, bytes, latest)
        })
        .collect();
    let feeds = registry_feeds::Entity::find()
        .order_by_asc(registry_feeds::Column::Ecosystem)
        .all(db)
        .await?
        .into_iter()
        .map(|feed| RegistryFeedView {
            ecosystem: feed.ecosystem,
            synced_at: feed.synced_at.map(|at| at.to_rfc3339()),
            entries: feed.entries,
            error: feed.error,
        })
        .collect();
    Ok(RegistryOverview {
        quota_bytes: settings.quota_bytes(),
        used_bytes: settings::usage(db).await?,
        settings,
        repositories,
        feeds,
        aliases: list_aliases(db).await?,
    })
}

/// As versões de um repositório.
///
/// # Errors
///
/// `NotFound`; erro do banco.
pub async fn detail(db: &DatabaseConnection, id: i64) -> AppResult<RegistryRepositoryDetail> {
    let repo = registry_repositories::Entity::find_by_id(id)
        .one(db)
        .await?
        .ok_or_else(|| AppError::not_found("Repositório não encontrado"))?;
    let app_name = match repo.application_id {
        Some(app_id) => deploy_applications::Entity::find_by_id(app_id)
            .one(db)
            .await?
            .map(|app| app.name),
        None => None,
    };
    let bytes = repo_bytes_one(db, repo.id).await?;
    let usage = images_in_use(db).await?;
    let tags = registry_tags::Entity::find()
        .filter(registry_tags::Column::RepositoryId.eq(repo.id))
        .order_by_desc(registry_tags::Column::UpdatedAt)
        .all(db)
        .await?;
    let mut by_digest: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for tag in &tags {
        by_digest
            .entry(tag.manifest_digest.clone())
            .or_default()
            .push(tag.name.clone());
    }
    let manifests = registry_manifests::Entity::find()
        .filter(registry_manifests::Column::RepositoryId.eq(repo.id))
        .order_by_desc(registry_manifests::Column::CreatedAt)
        .all(db)
        .await?;
    let latest_manifest = tags.first().and_then(|tag| {
        manifests
            .iter()
            .find(|row| row.digest == tag.manifest_digest)
    });
    let repository = build_repository_view(&repo, app_name, &tags, bytes, latest_manifest);
    let mut versions = Vec::new();
    for row in &manifests {
        let Some(mut row_tags) = by_digest.remove(&row.digest) else {
            continue;
        };
        row_tags.sort();
        let platforms = manifest::parse(row.content.as_bytes(), Some(&row.media_type))
            .map(|parsed| match &parsed.kind {
                manifest::Kind::Index { .. } => parsed
                    .images()
                    .iter()
                    .filter_map(|image| image.platform.as_ref().map(manifest::Platform::label))
                    .collect(),
                manifest::Kind::Image { .. } => row.platform.clone().into_iter().collect(),
            })
            .unwrap_or_default();
        let used_by: Vec<String> = row_tags
            .iter()
            .flat_map(|tag| usage.live_in(&repo.name, tag).iter().cloned())
            .collect();
        let protected = row_tags
            .iter()
            .any(|tag| usage.is_protected(&repo.name, tag));
        versions.push(RegistryVersionView {
            id: row.id,
            digest: row.digest.clone(),
            immutable: row_tags.iter().any(|tag| names::is_commit_tag(tag)),
            tags: row_tags,
            media_type: row.media_type.clone(),
            platforms,
            bytes: row.total_size,
            pushed_by: row.pushed_by.clone(),
            provenance: row.provenance.clone(),
            pinned: row.pinned,
            created_at: row.created_at.to_rfc3339(),
            scan: summary(row),
            used_by,
            protected,
        });
    }
    Ok(RegistryRepositoryDetail {
        repository,
        versions,
    })
}

/// Uma versão pelo id.
///
/// # Errors
///
/// `NotFound`.
pub async fn version(db: &DatabaseConnection, id: i64) -> AppResult<registry_manifests::Model> {
    registry_manifests::Entity::find_by_id(id)
        .one(db)
        .await?
        .ok_or_else(|| AppError::not_found("Versão não encontrada"))
}

/// Os achados de uma versão, marcando os cobertos por exceção.
///
/// # Errors
///
/// Erro do banco.
pub async fn findings(db: &DatabaseConnection, id: i64) -> AppResult<Vec<RegistryFindingView>> {
    let manifest = version(db, id).await?;
    let repo = registry_repositories::Entity::find_by_id(manifest.repository_id)
        .one(db)
        .await?;
    let application_id = repo.and_then(|repo| repo.application_id);
    let exceptions = crate::scan::Exceptions::active(db, application_id).await?;
    let mut rows = registry_findings::Entity::find()
        .filter(registry_findings::Column::ManifestId.eq(manifest.id))
        .all(db)
        .await?;
    // Mais grave primeiro (a ordem é a do próprio `Severity`).
    rows.sort_by(|a, b| {
        Severity::parse(&b.severity)
            .cmp(&Severity::parse(&a.severity))
            .then(a.package.cmp(&b.package))
    });
    Ok(rows
        .iter()
        .map(|row| RegistryFindingView::new(row, exceptions.covers(row)))
        .collect())
}

/// Fixa ou solta uma versão.
///
/// # Errors
///
/// `NotFound`.
pub async fn pin(
    db: &DatabaseConnection,
    id: i64,
    pinned: bool,
) -> AppResult<registry_manifests::Model> {
    let row = version(db, id).await?;
    let mut active: registry_manifests::ActiveModel = row.into();
    active.pinned = Set(pinned);
    Ok(active.update(db).await?)
}

/// Apaga um manifest ou uma tag de um repositório, com as proteções de
/// sempre: o que um alvo usa (ou guarda para o rollback), o que está fixado e
/// a tag de commit (imutável) não saem. Vale para a tela e para o `DELETE`
/// da API `/v2`.
///
/// # Errors
///
/// `Conflict` com o motivo; erro do banco.
pub async fn remove_reference(
    db: &DatabaseConnection,
    repo: &registry_repositories::Model,
    reference: &str,
) -> AppResult<bool> {
    // As proteções são por nome, e o nome muda com o identificador da
    // aplicação: o repositório travado é a versão que vale.
    let txn = begin_write(db).await?;
    let repo = catalog::lock_repository(&txn, repo.id).await?;
    let usage = images_in_use(&txn).await?;
    if reference.parse::<crate::digest::Digest>().is_err() {
        if names::is_commit_tag(reference) {
            return Err(AppError::conflict(
                "Tag de commit é imutável: apague a versão inteira na tela do Registry",
            ));
        }
        if usage.is_protected(&repo.name, reference) {
            return Err(AppError::conflict(IN_USE));
        }
        let removed = catalog::delete_tag(&txn, repo.id, reference).await?;
        txn.commit().await?;
        return Ok(removed);
    }
    let Some(row) = catalog::manifest_by_digest(&txn, repo.id, reference).await? else {
        return Ok(false);
    };
    if row.pinned {
        return Err(AppError::conflict(
            "Esta versão está fixada: solte-a antes de apagar",
        ));
    }
    let tags = catalog::tags_of(&txn, repo.id, &row.digest).await?;
    if tags.iter().any(|tag| usage.is_protected(&repo.name, tag)) {
        return Err(AppError::conflict(IN_USE));
    }
    // As tags e o manifest saem juntos.
    let removed = catalog::delete_manifest(&txn, repo.id, &row.digest).await?;
    txn.commit().await?;
    Ok(removed)
}

const IN_USE: &str =
    "Esta versão está no ar (ou guardada para o rollback) em algum alvo: não pode ser apagada";

/// Apaga uma versão pela tela.
///
/// # Errors
///
/// `Conflict` quando protegida; `NotFound`.
pub async fn remove(db: &DatabaseConnection, id: i64) -> AppResult<registry_manifests::Model> {
    let row = version(db, id).await?;
    let repo = registry_repositories::Entity::find_by_id(row.repository_id)
        .one(db)
        .await?
        .ok_or_else(|| AppError::not_found("Repositório não encontrado"))?;
    remove_reference(db, &repo, &row.digest).await?;
    Ok(row)
}

/// Os tokens (de quem pede, ou de todos para o administrador).
///
/// # Errors
///
/// Erro do banco.
pub async fn token_views(
    db: &DatabaseConnection,
    user_id: Option<i64>,
) -> AppResult<Vec<RegistryTokenView>> {
    let list = tokens::list(db, user_id).await?;
    let owners: HashMap<i64, String> = match user_id {
        Some(id) => users::Entity::find_by_id(id)
            .one(db)
            .await?
            .into_iter()
            .map(|user| (user.id, user.name))
            .collect(),
        None => {
            let mut ids: Vec<i64> = list.iter().map(|row| row.user_id).collect();
            ids.sort_unstable();
            ids.dedup();
            if ids.is_empty() {
                HashMap::new()
            } else {
                users::Entity::find()
                    .filter(netmonitor_core::models::_entities::users::Column::Id.is_in(ids))
                    .all(db)
                    .await?
                    .into_iter()
                    .map(|user| (user.id, user.name))
                    .collect()
            }
        }
    };
    Ok(list
        .iter()
        .map(|row| {
            RegistryTokenView::new(row, owners.get(&row.user_id).cloned().unwrap_or_default())
        })
        .collect())
}

/// As exceções.
///
/// # Errors
///
/// Erro do banco.
pub async fn exception_views(db: &DatabaseConnection) -> AppResult<Vec<RegistryExceptionView>> {
    let apps = applications(db).await?;
    Ok(registry_exceptions::Entity::find()
        .order_by_desc(registry_exceptions::Column::Id)
        .all(db)
        .await?
        .iter()
        .map(|row| {
            RegistryExceptionView::new(
                row,
                row.application_id
                    .and_then(|id| apps.get(&id))
                    .map(|app| app.name.clone()),
            )
        })
        .collect())
}

/// Registra uma exceção.
///
/// # Errors
///
/// `Validation`.
pub async fn add_exception(
    db: &DatabaseConnection,
    application_id: Option<i64>,
    advisory: &str,
    reason: &str,
    days: i64,
    by: &str,
) -> AppResult<registry_exceptions::Model> {
    let advisory = advisory.trim();
    if advisory.is_empty() || advisory.len() > 64 {
        return Err(AppError::validation(
            "Informe o identificador (CVE, GHSA, DSA…)",
        ));
    }
    if reason.trim().len() < 10 {
        return Err(AppError::validation(
            "Explique o motivo da exceção (ao menos 10 caracteres): ele fica na auditoria",
        ));
    }
    if !(1..=365).contains(&days) {
        return Err(AppError::validation("A exceção vale de 1 a 365 dias"));
    }
    let now = Utc::now();
    Ok(registry_exceptions::ActiveModel {
        application_id: Set(application_id),
        advisory: Set(advisory.to_string()),
        reason: Set(reason.trim().to_string()),
        expires_at: Set((now + chrono::Duration::days(days)).into()),
        created_by: Set(by.to_string()),
        created_at: Set(now.into()),
        updated_at: Set(now.into()),
        ..Default::default()
    }
    .insert(db)
    .await?)
}

/// Remove uma exceção.
///
/// # Errors
///
/// `NotFound`.
pub async fn remove_exception(db: &DatabaseConnection, id: i64) -> AppResult<()> {
    let removed = registry_exceptions::Entity::delete_by_id(id)
        .exec(db)
        .await?;
    if removed.rows_affected == 0 {
        return Err(AppError::not_found("Exceção não encontrada"));
    }
    Ok(())
}
