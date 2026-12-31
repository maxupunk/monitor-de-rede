//! Controllers HTTP `/api/firewall/*` (F2 — ADR 036).
//!
//! Registra sob o prefixo `/firewall` (montado em `/api` pelo ponto de montagem)
//! todas as rotas de gestão de alvos, revisões, planejamento/aplicação segura,
//! bloqueios rápidos, presets, serviços conhecidos, supressões, feeds de
//! reputação, GeoIP e consultas históricas/sob demanda de tráfego.

pub mod auth;
pub mod operations;
pub mod targets;
pub mod threats_traffic;

use loco_rs::prelude::*;

/// Rotas HTTP do módulo Firewall sob `/api/firewall/*`.
#[must_use]
pub fn routes() -> Routes {
    Routes::new()
        .prefix("/firewall")
        // Alvos e onboarding
        .add(
            "/targets",
            get(targets::list_targets).post(targets::create_target),
        )
        .add(
            "/targets/{id}",
            get(targets::get_target)
                .put(targets::update_target)
                .delete(targets::delete_target),
        )
        .add("/targets/{id}/probe", post(targets::probe_target))
        .add("/targets/{id}/inspect", post(targets::inspect_target))
        .add("/targets/{id}/import", post(targets::import_target))
        // Revisões e rascunhos
        .add("/targets/{id}/revisions", get(targets::list_revisions))
        .add(
            "/targets/{id}/revisions/{rev_id}",
            get(targets::get_revision),
        )
        .add("/targets/{id}/draft", post(targets::save_draft))
        // Planejamento, aplicação commit-confirm, confirmação e reversão
        .add("/targets/{id}/plan", post(operations::plan_changes))
        .add("/targets/{id}/apply", post(operations::apply_changes))
        .add(
            "/targets/{id}/confirm",
            post(operations::confirm_transaction),
        )
        .add(
            "/targets/{id}/rollback",
            post(operations::rollback_transaction),
        )
        // Bloqueios rápidos de emergência
        .add(
            "/targets/{id}/quick-blocks",
            get(operations::list_quick_blocks).post(operations::create_quick_block),
        )
        .add(
            "/targets/{id}/quick-blocks/{block_id}",
            delete(operations::revoke_quick_block),
        )
        // Serviços conhecidos (new_exposed_service)
        .add(
            "/targets/{id}/known-services",
            get(threats_traffic::list_known_services),
        )
        .add(
            "/targets/{id}/known-services/approve",
            post(threats_traffic::approve_known_service),
        )
        .add(
            "/targets/{id}/known-services/{service_id}",
            delete(threats_traffic::delete_known_service),
        )
        // Tráfego sob demanda (não-live — AGENTS.md §9)
        .add(
            "/targets/{id}/traffic/history",
            get(threats_traffic::traffic_history),
        )
        .add(
            "/targets/{id}/traffic/top",
            get(threats_traffic::traffic_top),
        )
        .add(
            "/targets/{id}/traffic/connections",
            get(threats_traffic::traffic_connections),
        )
        .add(
            "/targets/{id}/traffic/rule-hits",
            get(threats_traffic::traffic_rule_hits),
        )
        // Presets
        .add("/presets", get(targets::list_presets))
        // Supressões anti-falso positivo
        .add(
            "/suppressions",
            get(threats_traffic::list_suppressions).post(threats_traffic::create_suppression),
        )
        .add(
            "/suppressions/{id}",
            delete(threats_traffic::delete_suppression),
        )
        // Feeds de reputação (Threat Intelligence)
        .add(
            "/reputation-feeds",
            get(threats_traffic::list_reputation_feeds)
                .post(threats_traffic::create_reputation_feed),
        )
        .add(
            "/reputation-feeds/global",
            put(threats_traffic::toggle_reputation_global),
        )
        .add(
            "/reputation-feeds/sync",
            post(threats_traffic::sync_reputation_feeds),
        )
        .add(
            "/reputation-feeds/{id}",
            put(threats_traffic::toggle_reputation_feed)
                .delete(threats_traffic::delete_reputation_feed),
        )
        .add(
            "/reputation-feeds/{id}/sync",
            post(threats_traffic::sync_single_reputation_feed),
        )
        // GeoIP DB-IP Lite
        .add(
            "/geoip",
            get(threats_traffic::get_geoip_status).put(threats_traffic::update_geoip_setting),
        )
        .add("/geoip/sync", post(threats_traffic::sync_geoip_now))
}

#[cfg(test)]
pub(crate) fn test_router(ctx: AppContext) -> axum::Router {
    let r = routes();
    let prefix = format!("/api{}", r.prefix.unwrap_or_default());
    let mut inner = axum::Router::new();
    for handler in r.handlers {
        inner = inner.route(&handler.uri, handler.method);
    }
    axum::Router::new().nest(&prefix, inner).with_state(ctx)
}
