//! Persistência e gerenciamento dos feeds de reputação (`firewall_reputation_feeds`
//! e `firewall_reputation_entries`).
//!
//! Os 3 feeds públicos básicos (`spamhaus_drop`, `firehol_level1`,
//! `abusech_feodo`) vêm ativados por padrão (#45) e podem ser desligados
//! individualmente ou pela chave global `firewall.reputation.enabled` em
//! `system_settings`. Toda escrita usa `begin_write` (PG 18 + SQLite).

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use ipnet::IpNet;
use netmonitor_core::{
    events::EventBus,
    models::system_settings::Model as SystemSetting,
    shared::{
        errors::{AppError, AppResult},
        transaction::begin_write,
    },
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, QueryOrder, Set,
};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::{
    entities::{firewall_reputation_entries, firewall_reputation_feeds},
    reputation::{
        feeds::{
            validate_feed_url, ReputationFeedKind, BUILTIN_FEEDS, MAX_TOTAL_REPUTATION_ENTRIES,
        },
        index::{IndexInputEntry, ReputationIndex, ReputationStore},
    },
};

/// Chave em `system_settings` para ligar/desligar globalmente as listas de reputação.
/// Ausente = `"true"` (ligado por padrão conforme decisão #45).
pub const SYSTEM_SETTING_REPUTATION_ENABLED: &str = "firewall.reputation.enabled";

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct ReputationFeedDto {
    #[ts(type = "number")]
    pub id: i64,
    pub slug: String,
    pub name: String,
    pub url: String,
    pub kind: String,
    pub enabled: bool,
    pub is_builtin: bool,
    pub entry_count: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_synced_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

impl From<firewall_reputation_feeds::Model> for ReputationFeedDto {
    fn from(m: firewall_reputation_feeds::Model) -> Self {
        Self {
            id: m.id,
            slug: m.slug,
            name: m.name,
            url: m.url,
            kind: m.kind,
            enabled: m.enabled,
            is_builtin: m.is_builtin,
            entry_count: m.entry_count,
            last_synced_at: m.last_synced_at.map(|t| t.with_timezone(&Utc)),
            last_error: m.last_error,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct ReputationOverviewDto {
    pub enabled: bool,
    #[ts(type = "number")]
    pub loaded_entries: usize,
    pub feeds: Vec<ReputationFeedDto>,
}

#[derive(Debug, Clone, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct CreateCustomFeedInput {
    pub name: String,
    pub url: String,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub enabled: Option<bool>,
}

#[derive(Debug, Clone, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct ToggleReputationInput {
    pub enabled: bool,
}

/// Lê a chave global `firewall.reputation.enabled` (padrão `true`).
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn is_globally_enabled<C: ConnectionTrait>(db: &C) -> AppResult<bool> {
    let raw = SystemSetting::get(db, SYSTEM_SETTING_REPUTATION_ENABLED)
        .await?
        .and_then(|model| model.value);
    Ok(!matches!(
        raw.as_deref().map(str::trim),
        Some("0" | "false" | "FALSE" | "off")
    ))
}

/// Garante idempotentemente o catálogo curado de 5 feeds em `firewall_reputation_feeds`.
///
/// Nunca sobrescreve `enabled` de feeds já existentes (respeita desligamento manual).
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn ensure_builtin_feeds(db: &sea_orm::DatabaseConnection) -> AppResult<()> {
    let existing = firewall_reputation_feeds::Entity::find().all(db).await?;
    let existing_slugs: std::collections::HashSet<String> =
        existing.into_iter().map(|f| f.slug).collect();

    let missing: Vec<_> = BUILTIN_FEEDS
        .iter()
        .filter(|spec| !existing_slugs.contains(spec.slug))
        .collect();
    if missing.is_empty() {
        return Ok(());
    }

    let now = Utc::now();
    let txn = begin_write(db).await?;
    for spec in missing {
        let already = firewall_reputation_feeds::Entity::find()
            .filter(firewall_reputation_feeds::Column::Slug.eq(spec.slug))
            .one(&txn)
            .await?;
        if already.is_some() {
            continue;
        }
        firewall_reputation_feeds::ActiveModel {
            slug: Set(spec.slug.to_owned()),
            name: Set(spec.name.to_owned()),
            url: Set(spec.url.to_owned()),
            kind: Set(spec.kind.as_str().to_owned()),
            enabled: Set(spec.default_enabled),
            is_builtin: Set(true),
            etag: Set(None),
            last_modified: Set(None),
            entry_count: Set(0),
            last_synced_at: Set(None),
            last_error: Set(None),
            created_at: Set(now.into()),
            updated_at: Set(now.into()),
            ..Default::default()
        }
        .insert(&txn)
        .await?;
    }
    txn.commit().await?;
    Ok(())
}

/// Lista estado global e feeds cadastrados.
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn list_feeds(
    db: &sea_orm::DatabaseConnection,
    store: &ReputationStore,
) -> AppResult<ReputationOverviewDto> {
    ensure_builtin_feeds(db).await?;
    let enabled = is_globally_enabled(db).await?;
    store.set_enabled(enabled);
    let rows = firewall_reputation_feeds::Entity::find()
        .order_by_asc(firewall_reputation_feeds::Column::Id)
        .all(db)
        .await?;
    Ok(ReputationOverviewDto {
        enabled,
        loaded_entries: store.entry_count(),
        feeds: rows.into_iter().map(ReputationFeedDto::from).collect(),
    })
}

/// Liga ou desliga globalmente as listas de reputação.
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn set_global_enabled(
    db: &sea_orm::DatabaseConnection,
    store: &ReputationStore,
    bus: Option<&EventBus>,
    enabled: bool,
) -> AppResult<ReputationOverviewDto> {
    let txn = begin_write(db).await?;
    SystemSetting::set(
        &txn,
        SYSTEM_SETTING_REPUTATION_ENABLED,
        Some(if enabled { "true" } else { "false" }.to_owned()),
    )
    .await?;
    txn.commit().await?;
    store.set_enabled(enabled);
    if let Some(bus) = bus {
        bus.announce_reputation_reloaded();
    }
    list_feeds(db, store).await
}

/// Liga ou desliga um feed específico e recarrega o índice em memória.
///
/// # Errors
///
/// `NotFound` se o feed não existir; propaga erro do banco.
pub async fn set_feed_enabled(
    db: &sea_orm::DatabaseConnection,
    store: &ReputationStore,
    bus: Option<&EventBus>,
    feed_id: i64,
    enabled: bool,
) -> AppResult<ReputationFeedDto> {
    let txn = begin_write(db).await?;
    let feed = firewall_reputation_feeds::Entity::find_by_id(feed_id)
        .one(&txn)
        .await?
        .ok_or_else(|| AppError::not_found("Feed de reputação não encontrado."))?;
    let mut active: firewall_reputation_feeds::ActiveModel = feed.into();
    active.enabled = Set(enabled);
    active.updated_at = Set(Utc::now().into());
    let saved = active.update(&txn).await?;
    txn.commit().await?;

    reload_index_from_db(db, store).await?;
    if let Some(bus) = bus {
        bus.announce_reputation_reloaded();
    }
    Ok(ReputationFeedDto::from(saved))
}

/// Cria um feed customizado (somente `admin`), aplicando validação anti-SSRF.
///
/// # Errors
///
/// `Validation` em nome vazio ou URL bloqueada por anti-SSRF; propaga erro do banco.
pub async fn create_custom_feed(
    db: &sea_orm::DatabaseConnection,
    input: CreateCustomFeedInput,
) -> AppResult<ReputationFeedDto> {
    let name = input.name.trim();
    if name.is_empty() || name.len() > 120 {
        return Err(AppError::validation(
            "Informe um nome entre 1 e 120 caracteres para o feed.",
        ));
    }
    let validated_url = validate_feed_url(&input.url)?;
    let kind = input
        .kind
        .as_deref()
        .map_or(ReputationFeedKind::Custom, ReputationFeedKind::parse);
    let slug = format!(
        "custom_{}_{}",
        slugify(name),
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    );
    let now = Utc::now();

    let txn = begin_write(db).await?;
    let saved = firewall_reputation_feeds::ActiveModel {
        slug: Set(slug),
        name: Set(name.to_owned()),
        url: Set(validated_url.to_string()),
        kind: Set(kind.as_str().to_owned()),
        enabled: Set(input.enabled.unwrap_or(true)),
        is_builtin: Set(false),
        etag: Set(None),
        last_modified: Set(None),
        entry_count: Set(0),
        last_synced_at: Set(None),
        last_error: Set(None),
        created_at: Set(now.into()),
        updated_at: Set(now.into()),
        ..Default::default()
    }
    .insert(&txn)
    .await?;
    txn.commit().await?;
    Ok(ReputationFeedDto::from(saved))
}

/// Remove um feed customizado (feeds embutidos não podem ser excluídos, apenas desativados).
///
/// # Errors
///
/// `NotFound` ou `BusinessRule` ao tentar excluir feed embutido.
pub async fn delete_custom_feed(
    db: &sea_orm::DatabaseConnection,
    store: &ReputationStore,
    bus: Option<&EventBus>,
    feed_id: i64,
) -> AppResult<()> {
    let txn = begin_write(db).await?;
    let feed = firewall_reputation_feeds::Entity::find_by_id(feed_id)
        .one(&txn)
        .await?
        .ok_or_else(|| AppError::not_found("Feed de reputação não encontrado."))?;
    if feed.is_builtin {
        return Err(AppError::business_rule(
            "Feeds embutidos não podem ser excluídos; desative o feed se não quiser usá-lo.",
        ));
    }
    firewall_reputation_feeds::Entity::delete_by_id(feed_id)
        .exec(&txn)
        .await?;
    txn.commit().await?;

    reload_index_from_db(db, store).await?;
    if let Some(bus) = bus {
        bus.announce_reputation_reloaded();
    }
    Ok(())
}

/// Recarrega o [`ReputationIndex`] em memória a partir dos feeds habilitados no banco.
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn reload_index_from_db<C: ConnectionTrait>(
    db: &C,
    store: &ReputationStore,
) -> AppResult<usize> {
    let enabled = is_globally_enabled(db).await?;
    store.set_enabled(enabled);

    let feeds = firewall_reputation_feeds::Entity::find()
        .filter(firewall_reputation_feeds::Column::Enabled.eq(true))
        .all(db)
        .await?;
    if feeds.is_empty() {
        store.replace_index(ReputationIndex::default());
        return Ok(0);
    }

    let feed_meta: HashMap<i64, (String, ReputationFeedKind)> = feeds
        .iter()
        .map(|f| (f.id, (f.slug.clone(), ReputationFeedKind::parse(&f.kind))))
        .collect();
    let feed_ids: Vec<i64> = feed_meta.keys().copied().collect();

    let rows = firewall_reputation_entries::Entity::find()
        .filter(firewall_reputation_entries::Column::FeedId.is_in(feed_ids))
        .all(db)
        .await?;

    let mut entries = Vec::with_capacity(rows.len().min(MAX_TOTAL_REPUTATION_ENTRIES));
    for row in rows {
        if entries.len() >= MAX_TOTAL_REPUTATION_ENTRIES {
            break;
        }
        let Some((slug, kind)) = feed_meta.get(&row.feed_id) else {
            continue;
        };
        let Ok(cidr) = row.cidr.parse::<IpNet>() else {
            continue;
        };
        entries.push(IndexInputEntry {
            feed_slug: slug.clone(),
            feed_kind: *kind,
            cidr,
            label: row.label,
        });
    }

    let index = ReputationIndex::build(entries);
    let count = index.len();
    store.replace_index(index);
    Ok(count)
}

fn slugify(raw: &str) -> String {
    let s: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .take(32)
        .collect();
    let trimmed = s.trim_matches('_');
    if trimmed.is_empty() {
        "feed".to_owned()
    } else {
        trimmed.to_owned()
    }
}
