//! Sincronização periódica de feeds de reputação no líder (ADR 025).
//!
//! - Roda exclusivamente no líder via `Routine` (`cadence::is_due` a cada 6 h).
//! - Valida anti-SSRF tanto na URL quanto nos IPs resolvidos pelo DNS antes da
//!   requisição HTTP (bloqueia DNS rebinding para redes privadas/metadados).
//! - Envia `If-None-Match` (`etag`) e `If-Modified-Since` (`last_modified`).
//! - Lê o corpo por streaming com teto rígido de 10 MiB (`MAX_FEED_RESPONSE_BYTES`).
//! - Opera em *fail-open* em ambientes sem internet: registra `last_error`,
//!   preserva entradas em cache e nunca falha o ciclo do scheduler.
//! - Publica `Notice::ReputationReloaded` via `EventBus::announce_reputation_reloaded`
//!   para os demais processos da central recarregarem o `ReputationIndex`.

use std::{
    net::{IpAddr, SocketAddr},
    time::Duration,
};

use async_trait::async_trait;
use chrono::Utc;
use futures::StreamExt;
use loco_rs::app::AppContext;
use netmonitor_core::{
    areas::Area,
    events::EventBus,
    routines::{cadence, Cycle, Routine},
    shared::{
        errors::{AppError, AppResult},
        transaction::begin_write,
    },
};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};

use crate::{
    entities::{firewall_reputation_entries, firewall_reputation_feeds},
    reputation::{
        feeds::{
            parse_feed_text, validate_feed_url, validate_resolved_ips, FEED_FETCH_TIMEOUT_SECS,
            MAX_FEED_RESPONSE_BYTES, MAX_TOTAL_REPUTATION_ENTRIES,
        },
        index::ReputationStore,
        service::{ensure_builtin_feeds, is_globally_enabled, reload_index_from_db},
    },
};

/// Intervalo entre sincronizações periódicas de feeds no líder (6 horas).
const SYNC_CADENCE_SECS: i64 = 6 * 3_600;

/// Constrói um cliente HTTP com os endereços IP já validados contra SSRF
/// fixados via `resolve_to_addrs`, eliminando TOCTOU de DNS rebinding.
fn build_pinned_client(host: &str, resolved_addrs: &[SocketAddr]) -> AppResult<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(FEED_FETCH_TIMEOUT_SECS))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent("NetMonitor-Firewall-Reputation/1.0")
        .resolve_to_addrs(host, resolved_addrs)
        .build()
        .map_err(|e| AppError::business_rule(format!("Falha ao configurar cliente HTTP: {e}")))
}

/// Resultado de uma rodada de sincronização.
#[derive(Debug, Clone, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReputationSyncSummary {
    pub synced_feeds: usize,
    pub unchanged_feeds: usize,
    pub failed_feeds: usize,
    pub total_loaded_entries: usize,
}

/// Sincroniza todos os feeds habilitados (quando a chave global está ligada).
///
/// # Errors
///
/// Erros de rede/HTTP em feeds individuais são absorvidos (*fail-open*) e
/// registrados em `last_error`; apenas erro de banco sobe.
pub async fn sync_all_enabled(
    ctx: &AppContext,
    store: &ReputationStore,
) -> AppResult<ReputationSyncSummary> {
    ensure_builtin_feeds(&ctx.db).await?;
    if !is_globally_enabled(&ctx.db).await? {
        store.set_enabled(false);
        return Ok(ReputationSyncSummary::default());
    }
    store.set_enabled(true);

    let feeds = firewall_reputation_feeds::Entity::find()
        .filter(firewall_reputation_feeds::Column::Enabled.eq(true))
        .all(&ctx.db)
        .await?;

    let mut summary = ReputationSyncSummary::default();
    let per_feed_cap = (MAX_TOTAL_REPUTATION_ENTRIES / feeds.len().max(1)).max(10_000);

    for feed in feeds {
        match sync_feed_model(&ctx.db, feed, per_feed_cap).await {
            Ok(FeedSyncOutcome::Updated) => summary.synced_feeds += 1,
            Ok(FeedSyncOutcome::NotModified) => summary.unchanged_feeds += 1,
            Err(error) => {
                tracing::warn!(%error, "falha ao sincronizar feed de reputação (fail-open)");
                summary.failed_feeds += 1;
            }
        }
    }

    summary.total_loaded_entries = reload_index_from_db(&ctx.db, store).await?;
    if let Ok(bus) = EventBus::from_context(ctx) {
        bus.announce_reputation_reloaded();
        store.mark_loaded(bus.reputation_generation());
    } else {
        store.mark_loaded(0);
    }
    Ok(summary)
}

/// Sincroniza um feed específico sob demanda (`POST /api/firewall/reputation-feeds/sync`).
///
/// # Errors
///
/// `NotFound` se `feed_id` não existir; erro de banco propaga; erro HTTP grava
/// `last_error` e retorna `AppError::External` ou `Validation`.
pub async fn sync_single_feed(
    ctx: &AppContext,
    store: &ReputationStore,
    feed_id: i64,
) -> AppResult<ReputationSyncSummary> {
    ensure_builtin_feeds(&ctx.db).await?;
    let feed = firewall_reputation_feeds::Entity::find_by_id(feed_id)
        .one(&ctx.db)
        .await?
        .ok_or_else(|| AppError::not_found("Feed de reputação não encontrado."))?;

    let mut summary = ReputationSyncSummary::default();
    match sync_feed_model(&ctx.db, feed, MAX_TOTAL_REPUTATION_ENTRIES).await {
        Ok(FeedSyncOutcome::Updated) => summary.synced_feeds = 1,
        Ok(FeedSyncOutcome::NotModified) => summary.unchanged_feeds = 1,
        Err(error) => {
            tracing::warn!(feed_id, %error, "sincronização sob demanda falhou (fail-open)");
            summary.failed_feeds = 1;
        }
    }
    summary.total_loaded_entries = reload_index_from_db(&ctx.db, store).await?;
    if let Ok(bus) = EventBus::from_context(ctx) {
        bus.announce_reputation_reloaded();
        store.mark_loaded(bus.reputation_generation());
    } else {
        store.mark_loaded(0);
    }
    Ok(summary)
}

enum FeedSyncOutcome {
    Updated,
    NotModified,
}

async fn sync_feed_model(
    db: &sea_orm::DatabaseConnection,
    feed: firewall_reputation_feeds::Model,
    max_entries: usize,
) -> AppResult<FeedSyncOutcome> {
    let feed_id = feed.id;
    let outcome = fetch_and_parse_feed(&feed, max_entries).await;
    let now = Utc::now();

    match outcome {
        Ok(FetchOutcome::NotModified) => {
            let txn = begin_write(db).await?;
            let mut active: firewall_reputation_feeds::ActiveModel = feed.into();
            active.last_synced_at = Set(Some(now.into()));
            active.last_error = Set(None);
            active.updated_at = Set(now.into());
            active.update(&txn).await?;
            txn.commit().await?;
            Ok(FeedSyncOutcome::NotModified)
        }
        Ok(FetchOutcome::Updated {
            entries,
            etag,
            last_modified,
        }) => {
            let count = i32::try_from(entries.len()).unwrap_or(i32::MAX);
            let txn = begin_write(db).await?;
            firewall_reputation_entries::Entity::delete_many()
                .filter(firewall_reputation_entries::Column::FeedId.eq(feed_id))
                .exec(&txn)
                .await?;

            // Inserção em lotes de 500 para compatibilidade PG 18 + SQLite.
            for chunk in entries.chunks(500) {
                let models: Vec<firewall_reputation_entries::ActiveModel> = chunk
                    .iter()
                    .map(|e| firewall_reputation_entries::ActiveModel {
                        feed_id: Set(feed_id),
                        cidr: Set(e.cidr.to_string()),
                        ip_version: Set(match e.cidr {
                            ipnet::IpNet::V4(_) => 4,
                            ipnet::IpNet::V6(_) => 6,
                        }),
                        label: Set(e.label.clone()),
                        updated_at: Set(now.into()),
                        ..Default::default()
                    })
                    .collect();
                firewall_reputation_entries::Entity::insert_many(models)
                    .exec(&txn)
                    .await?;
            }

            let mut active: firewall_reputation_feeds::ActiveModel = feed.into();
            active.etag = Set(etag);
            active.last_modified = Set(last_modified);
            active.entry_count = Set(count);
            active.last_synced_at = Set(Some(now.into()));
            active.last_error = Set(None);
            active.updated_at = Set(now.into());
            active.update(&txn).await?;
            txn.commit().await?;
            Ok(FeedSyncOutcome::Updated)
        }
        Err(error) => {
            // Fail-open: grava o erro para visibilidade na tela e preserva entradas anteriores.
            if let Ok(txn) = begin_write(db).await {
                let mut active: firewall_reputation_feeds::ActiveModel = feed.into();
                active.last_error = Set(Some(error.to_string().chars().take(500).collect()));
                active.updated_at = Set(now.into());
                let _ = active.update(&txn).await;
                let _ = txn.commit().await;
            }
            Err(error)
        }
    }
}

enum FetchOutcome {
    NotModified,
    Updated {
        entries: Vec<crate::reputation::feeds::ParsedReputationEntry>,
        etag: Option<String>,
        last_modified: Option<String>,
    },
}

async fn fetch_and_parse_feed(
    feed: &firewall_reputation_feeds::Model,
    max_entries: usize,
) -> AppResult<FetchOutcome> {
    let url = validate_feed_url(&feed.url)?;
    let host = url
        .host_str()
        .ok_or_else(|| AppError::validation("URL de feed sem host."))?;
    let port = url.port_or_known_default().unwrap_or(443);

    // Resolve DNS explicitamente, valida todos os IPs contra SSRF e fixa os
    // SocketAddr no cliente HTTP (elimina DNS rebinding TOCTOU).
    let resolved_addrs: Vec<SocketAddr> = tokio::time::timeout(
        Duration::from_secs(5),
        tokio::net::lookup_host((host, port)),
    )
    .await
    .map_err(|_| AppError::business_rule("Tempo esgotado ao resolver DNS do feed de reputação."))?
    .map_err(|e| AppError::business_rule(format!("Falha ao resolver DNS do feed: {e}")))?
    .collect();
    let resolved_ips: Vec<IpAddr> = resolved_addrs.iter().map(SocketAddr::ip).collect();
    validate_resolved_ips(&resolved_ips)?;

    let client = build_pinned_client(host, &resolved_addrs)?;
    let mut req = client.get(url);
    if let Some(etag) = feed.etag.as_deref().filter(|s| !s.is_empty()) {
        req = req.header(reqwest::header::IF_NONE_MATCH, etag);
    }
    if let Some(lm) = feed.last_modified.as_deref().filter(|s| !s.is_empty()) {
        req = req.header(reqwest::header::IF_MODIFIED_SINCE, lm);
    }

    let response = req
        .send()
        .await
        .map_err(|e| AppError::business_rule(format!("Falha ao baixar feed de reputação: {e}")))?;

    if response.status() == reqwest::StatusCode::NOT_MODIFIED {
        return Ok(FetchOutcome::NotModified);
    }
    if !response.status().is_success() {
        return Err(AppError::business_rule(format!(
            "Servidor do feed retornou HTTP {}.",
            response.status().as_u16()
        )));
    }

    let etag = response
        .headers()
        .get(reqwest::header::ETAG)
        .and_then(|v| v.to_str().ok())
        .map(ToOwned::to_owned);
    let last_modified = response
        .headers()
        .get(reqwest::header::LAST_MODIFIED)
        .and_then(|v| v.to_str().ok())
        .map(ToOwned::to_owned);

    // Leitura em streaming respeitando teto de 10 MiB.
    let mut bytes = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| {
            AppError::business_rule(format!("Erro de leitura no feed de reputação: {e}"))
        })?;
        if bytes.len().saturating_add(chunk.len()) > MAX_FEED_RESPONSE_BYTES {
            return Err(AppError::validation(
                "Feed de reputação excedeu o limite máximo de 10 MiB.",
            ));
        }
        bytes.extend_from_slice(&chunk);
    }

    let text = String::from_utf8_lossy(&bytes);
    let entries = parse_feed_text(&text, max_entries);
    Ok(FetchOutcome::Updated {
        entries,
        etag,
        last_modified,
    })
}

/// Rotina periódica (líder) de sincronização de feeds de reputação + recarga
/// multi-processo via `EventBus::reputation_generation()` (ADR 025).
///
/// O estado de geração vista vive em [`ReputationStore`] (compartilhado por
/// `Arc`), evitando recargas repetidas mesmo quando a rotina é reinstanciada.
pub struct ReputationSyncRoutine {
    store: ReputationStore,
}

impl ReputationSyncRoutine {
    #[must_use]
    pub fn new(store: ReputationStore) -> Self {
        Self { store }
    }
}

#[async_trait]
impl Routine for ReputationSyncRoutine {
    fn name(&self) -> &'static str {
        "firewall_reputation_sync"
    }

    fn area(&self) -> Area {
        Area::Core
    }

    async fn prepare(&self, ctx: &AppContext, _cycle: Cycle) {
        // Sincroniza o índice local apenas na 1ª carga ou quando outro processo
        // anunciou `Notice::ReputationReloaded` (BDet-01).
        let current_gen = EventBus::from_context(ctx)
            .map(|bus| bus.reputation_generation())
            .unwrap_or(0);
        if self.store.needs_reload(current_gen) {
            if let Ok(loaded) = reload_index_from_db(&ctx.db, &self.store).await {
                self.store.mark_loaded(current_gen);
                tracing::debug!(
                    loaded,
                    generation = current_gen,
                    "índice de reputação recarregado do banco"
                );
            }
        }
    }

    async fn run(&self, ctx: &AppContext, cycle: Cycle) -> AppResult<()> {
        // Em `Environment::Test` a rotina periódica não consulta feeds públicos
        // na internet (AGENTS.md §4); fluxos sob demanda continuam via `sync_all_enabled`.
        if ctx.environment == loco_rs::environment::Environment::Test {
            return Ok(());
        }
        if !cadence::is_due(self.name(), SYNC_CADENCE_SECS, cycle.now) {
            return Ok(());
        }
        if cycle.detached {
            let ctx_clone = ctx.clone();
            let store = self.store.clone();
            tokio::spawn(async move {
                if let Err(error) = sync_all_enabled(&ctx_clone, &store).await {
                    tracing::warn!(%error, "sincronização periódica de reputação falhou");
                }
            });
            return Ok(());
        }
        let _ = sync_all_enabled(ctx, &self.store).await?;
        Ok(())
    }
}
