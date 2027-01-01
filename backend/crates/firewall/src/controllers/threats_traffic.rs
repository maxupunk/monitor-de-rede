//! Endpoints HTTP de detecção de ameaças, serviços conhecidos, supressões,
//! listas de reputação, GeoIP e consultas sob demanda de tráfego do Firewall.
//!
//! Delega toda regra de negócio para os serviços de `@deteccao` e `@trafego`,
//! aplicando RBAC (`require_admin` nas mutações) e trilha de auditoria.

use axum::{
    extract::{Path, Query},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
};
use chrono::Utc;
use loco_rs::prelude::*;
use netmonitor_core::{
    audit::{AuditAction, ResourceType},
    events::EventBus,
    shared::{body::optional_body, errors::AppResult},
};
use serde::Deserialize;
use serde_json::json;

use crate::{
    controllers::auth::require_admin,
    detection::{
        known_services::{self, ApproveKnownServiceInput},
        suppressions_service::{self, CreateSuppressionInput},
    },
    reputation::{self, CreateCustomFeedInput, ReputationStore, ToggleReputationInput},
    services::{audit, targets},
    traffic::{
        geoip::{self, GeoIpEnricher},
        query::{self, ConnectionsQuery, HistoryQuery, RuleHitsQuery, TopQuery},
        FirewallTrafficMemory, FirewallTrafficService,
    },
};

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SuppressionsQuery {
    pub target_id: Option<i64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToggleGeoIpInput {
    pub enabled: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncReputationInput {
    pub feed_id: Option<i64>,
}

// ── Serviços conhecidos (new_exposed_service) ────────────────────────────────

/// `GET /api/firewall/targets/{id}/known-services`
pub async fn list_known_services(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
) -> AppResult<Response> {
    let _ = targets::find_target(&ctx.db, id).await?;
    let list = known_services::list_for_target(&ctx.db, id).await?;
    Ok(format::json(list)?)
}

/// `POST /api/firewall/targets/{id}/known-services/approve` (admin-only)
pub async fn approve_known_service(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(input): Json<ApproveKnownServiceInput>,
) -> AppResult<Response> {
    let admin = require_admin(&ctx, &headers).await?;
    let _ = targets::find_target(&ctx.db, id).await?;
    let saved =
        known_services::approve_service(&ctx, id, input, Some(admin.user_id), Utc::now()).await?;
    audit::record_action(
        &ctx.db,
        &headers,
        AuditAction::Update,
        ResourceType::FirewallTarget,
        Some(id),
        &format!("{}:{}", saved.proto, saved.port),
        &format!(
            "Serviço exposto {}:{} marcado como '{}' no alvo #{id}",
            saved.proto, saved.port, saved.status
        ),
        None,
    )
    .await;
    Ok(format::json(saved)?)
}

/// `DELETE /api/firewall/targets/{id}/known-services/{service_id}` (admin-only)
pub async fn delete_known_service(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path((id, service_id)): Path<(i64, i64)>,
) -> AppResult<Response> {
    let _admin = require_admin(&ctx, &headers).await?;
    known_services::delete_service(&ctx.db, id, service_id).await?;
    audit::record_action(
        &ctx.db,
        &headers,
        AuditAction::Delete,
        ResourceType::FirewallTarget,
        Some(id),
        &format!("known-service-{service_id}"),
        &format!("Serviço conhecido #{service_id} removido do alvo #{id}"),
        None,
    )
    .await;
    Ok(StatusCode::NO_CONTENT.into_response())
}

// ── Supressões anti-falso positivo ───────────────────────────────────────────

/// `GET /api/firewall/suppressions`
pub async fn list_suppressions(
    State(ctx): State<AppContext>,
    Query(query): Query<SuppressionsQuery>,
) -> AppResult<Response> {
    let list = suppressions_service::list(&ctx.db, query.target_id).await?;
    Ok(format::json(list)?)
}

/// `POST /api/firewall/suppressions` (admin-only)
pub async fn create_suppression(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Json(input): Json<CreateSuppressionInput>,
) -> AppResult<Response> {
    let admin = require_admin(&ctx, &headers).await?;
    let saved =
        suppressions_service::create(&ctx.db, input, Some(admin.user_id), Utc::now()).await?;
    audit::record_action(
        &ctx.db,
        &headers,
        AuditAction::Create,
        ResourceType::SystemSetting,
        Some(saved.id),
        &saved.match_value,
        &format!(
            "Supressão de ameaça criada ({}={})",
            saved.match_type, saved.match_value
        ),
        None,
    )
    .await;
    Ok((StatusCode::CREATED, axum::Json(saved)).into_response())
}

/// `DELETE /api/firewall/suppressions/{id}` (admin-only)
pub async fn delete_suppression(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> AppResult<Response> {
    let _admin = require_admin(&ctx, &headers).await?;
    suppressions_service::delete(&ctx.db, id).await?;
    audit::record_action(
        &ctx.db,
        &headers,
        AuditAction::Delete,
        ResourceType::SystemSetting,
        Some(id),
        &format!("suppression-{id}"),
        &format!("Supressão de ameaça #{id} removida"),
        None,
    )
    .await;
    Ok(StatusCode::NO_CONTENT.into_response())
}

// ── Feeds de reputação (Threat Intelligence) ─────────────────────────────────

/// `GET /api/firewall/reputation-feeds`
pub async fn list_reputation_feeds(State(ctx): State<AppContext>) -> AppResult<Response> {
    let store = ReputationStore::from_context(&ctx);
    let overview = reputation::list_feeds(&ctx.db, &store).await?;
    let geoip_status = resolve_geoip(&ctx).status();
    Ok(format::json(json!({
        "enabled": overview.enabled,
        "loadedEntries": overview.loaded_entries,
        "feeds": overview.feeds,
        "geoip": geoip_status,
    }))?)
}

/// `POST /api/firewall/reputation-feeds` (admin-only — feed customizado com anti-SSRF)
pub async fn create_reputation_feed(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Json(input): Json<CreateCustomFeedInput>,
) -> AppResult<Response> {
    let _admin = require_admin(&ctx, &headers).await?;
    let feed = reputation::create_custom_feed(&ctx.db, input).await?;
    audit::record_action(
        &ctx.db,
        &headers,
        AuditAction::Create,
        ResourceType::SystemSetting,
        Some(feed.id),
        &feed.name,
        &format!("Feed customizado de reputação criado: {}", feed.name),
        None,
    )
    .await;
    Ok((StatusCode::CREATED, axum::Json(feed)).into_response())
}

/// `PUT /api/firewall/reputation-feeds/global` (admin-only)
pub async fn toggle_reputation_global(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Json(input): Json<ToggleReputationInput>,
) -> AppResult<Response> {
    let _admin = require_admin(&ctx, &headers).await?;
    let store = ReputationStore::from_context(&ctx);
    let bus = EventBus::from_context(&ctx).ok();
    let overview =
        reputation::set_global_enabled(&ctx.db, &store, bus.as_ref(), input.enabled).await?;
    audit::record_action(
        &ctx.db,
        &headers,
        AuditAction::Update,
        ResourceType::SystemSetting,
        None,
        "firewall.reputation.enabled",
        if input.enabled {
            "Listas de reputação de firewall ativadas globalmente"
        } else {
            "Listas de reputação de firewall desativadas globalmente"
        },
        None,
    )
    .await;
    Ok(format::json(overview)?)
}

/// `PUT /api/firewall/reputation-feeds/{id}` (admin-only)
pub async fn toggle_reputation_feed(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(input): Json<ToggleReputationInput>,
) -> AppResult<Response> {
    let _admin = require_admin(&ctx, &headers).await?;
    let store = ReputationStore::from_context(&ctx);
    let bus = EventBus::from_context(&ctx).ok();
    let feed =
        reputation::set_feed_enabled(&ctx.db, &store, bus.as_ref(), id, input.enabled).await?;
    audit::record_action(
        &ctx.db,
        &headers,
        AuditAction::Update,
        ResourceType::SystemSetting,
        Some(feed.id),
        &feed.name,
        &format!(
            "Feed de reputação '{}' {}",
            feed.name,
            if input.enabled {
                "ativado"
            } else {
                "desativado"
            }
        ),
        None,
    )
    .await;
    Ok(format::json(feed)?)
}

/// `DELETE /api/firewall/reputation-feeds/{id}` (admin-only — apenas customizados)
pub async fn delete_reputation_feed(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> AppResult<Response> {
    let _admin = require_admin(&ctx, &headers).await?;
    let store = ReputationStore::from_context(&ctx);
    let bus = EventBus::from_context(&ctx).ok();
    reputation::delete_custom_feed(&ctx.db, &store, bus.as_ref(), id).await?;
    audit::record_action(
        &ctx.db,
        &headers,
        AuditAction::Delete,
        ResourceType::SystemSetting,
        Some(id),
        &format!("reputation-feed-{id}"),
        &format!("Feed customizado de reputação #{id} removido"),
        None,
    )
    .await;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// `POST /api/firewall/reputation-feeds/{id}/sync` (admin-only)
pub async fn sync_single_reputation_feed(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> AppResult<Response> {
    let _admin = require_admin(&ctx, &headers).await?;
    let store = ReputationStore::from_context(&ctx);
    let summary = reputation::sync_single_feed(&ctx, &store, id).await?;
    Ok(format::json(summary)?)
}

/// `POST /api/firewall/reputation-feeds/sync` (admin-only — sincroniza todos ou `feedId`)
pub async fn sync_reputation_feeds(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    body: String,
) -> AppResult<Response> {
    let _admin = require_admin(&ctx, &headers).await?;
    let input: SyncReputationInput = optional_body(&body);
    let store = ReputationStore::from_context(&ctx);
    let summary = match input.feed_id {
        Some(id) => reputation::sync_single_feed(&ctx, &store, id).await?,
        None => reputation::sync_all_enabled(&ctx, &store).await?,
    };
    Ok(format::json(summary)?)
}

// ── GeoIP DB-IP Lite (ligado por padrão, fail-open, toggle para desligar) ───

/// `GET /api/firewall/geoip`
pub async fn get_geoip_status(State(ctx): State<AppContext>) -> AppResult<Response> {
    let enricher = resolve_geoip(&ctx);
    let enabled = geoip::load_enabled_setting(&ctx.db).await;
    enricher.set_enabled_in_memory(enabled);
    Ok(format::json(enricher.status())?)
}

/// `PUT /api/firewall/geoip` (admin-only)
pub async fn update_geoip_setting(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Json(input): Json<ToggleGeoIpInput>,
) -> AppResult<Response> {
    let _admin = require_admin(&ctx, &headers).await?;
    let enricher = resolve_geoip(&ctx);
    let status = geoip::set_enabled(&ctx.db, &enricher, input.enabled).await?;
    audit::record_action(
        &ctx.db,
        &headers,
        AuditAction::Update,
        ResourceType::SystemSetting,
        None,
        geoip::GEOIP_SETTING_KEY,
        if input.enabled {
            "Enriquecimento GeoIP DB-IP Lite ativado"
        } else {
            "Enriquecimento GeoIP DB-IP Lite desativado"
        },
        None,
    )
    .await;
    Ok(format::json(status)?)
}

/// `POST /api/firewall/geoip/sync` (admin-only)
pub async fn sync_geoip_now(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
) -> AppResult<Response> {
    let _admin = require_admin(&ctx, &headers).await?;
    let enricher = resolve_geoip(&ctx);
    let status = enricher.sync_now(Utc::now()).await;
    Ok(format::json(status)?)
}

// ── Consultas sob demanda de tráfego (não-live — AGENTS.md §9) ───────────────

/// `GET /api/firewall/targets/{id}/traffic/history`
pub async fn traffic_history(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
    Query(query): Query<HistoryQuery>,
) -> AppResult<Response> {
    let _ = targets::find_target(&ctx.db, id).await?;
    let resp = query::history(&ctx.db, id, query, Utc::now()).await?;
    Ok(format::json(resp)?)
}

/// `GET /api/firewall/targets/{id}/traffic/top`
pub async fn traffic_top(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
    Query(query): Query<TopQuery>,
) -> AppResult<Response> {
    let _ = targets::find_target(&ctx.db, id).await?;
    let memory = resolve_traffic_memory(&ctx);
    let resp = query::top(&ctx.db, &memory, id, query, Utc::now()).await?;
    Ok(format::json(resp)?)
}

/// `GET /api/firewall/targets/{id}/traffic/connections`
pub async fn traffic_connections(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
    Query(query): Query<ConnectionsQuery>,
) -> AppResult<Response> {
    let _ = targets::find_target(&ctx.db, id).await?;
    let memory = resolve_traffic_memory(&ctx);
    let page = query::connections(&memory, id, &query);
    Ok(format::json(page)?)
}

/// `GET /api/firewall/targets/{id}/traffic/rule-hits`
pub async fn traffic_rule_hits(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
    Query(query): Query<RuleHitsQuery>,
) -> AppResult<Response> {
    let _ = targets::find_target(&ctx.db, id).await?;
    let memory = resolve_traffic_memory(&ctx);
    let resp = query::rule_hits_with_memory(&ctx.db, Some(&memory), id, query, Utc::now()).await?;
    Ok(format::json(resp)?)
}

fn resolve_traffic_memory(ctx: &AppContext) -> FirewallTrafficMemory {
    FirewallTrafficService::from_context(ctx)
        .map(|svc| svc.memory)
        .unwrap_or_default()
}

fn resolve_geoip(ctx: &AppContext) -> GeoIpEnricher {
    FirewallTrafficService::from_context(ctx)
        .map(|svc| svc.geoip)
        .unwrap_or_default()
}
