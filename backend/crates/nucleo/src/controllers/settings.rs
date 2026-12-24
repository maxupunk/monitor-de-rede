//! Preferências globais do sistema.
//!
//! Controller extrai, valida, delega e serializa: a faixa aceita de cada campo
//! e os padrões vivem em [`crate::services::preferences`], que é também quem os
//! pontos de consumo consultam.

use axum::http::HeaderMap;
use chrono::Utc;
use loco_rs::prelude::*;

use netmonitor_core::memory::IdKeyedMemories;

use crate::{
    controllers::{areas, auth_guard::require_admin},
    dtos::{areas::OnboardingIntentInput, history_retention::HistoryRetentionInput},
    services::{
        audit::{
            record_setting, AuditAction, AuditActor, AuditEntryInput, AuditService, ResourceType,
        },
        maintenance::history_retention,
        onboarding,
        preferences::{self, Preferences},
        server_addresses,
        settings::{database, usage},
        shared::errors::AppResult,
        syslog::db::{self as logs_db, LogsDb},
    },
};

/// `GET /api/settings` — as preferências em vigor.
async fn show(State(ctx): State<AppContext>) -> AppResult<Response> {
    Ok(format::json(preferences::load(&ctx.db).await?)?)
}

/// `PUT /api/settings` — grava e devolve o que ficou valendo.
///
/// Devolve o documento gravado, e não um `{success:true}`: os valores voltam
/// aparados e validados, e a tela precisa refletir exatamente o que passou a
/// valer — não o que foi digitado.
async fn update(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Json(entrada): Json<Preferences>,
) -> AppResult<Response> {
    let antes = preferences::load(&ctx.db).await?;
    let depois = preferences::save(&ctx.db, entrada).await?;
    record_setting(
        &ctx.db,
        &headers,
        "Preferências do sistema",
        "Preferências do sistema alteradas",
        &antes,
        &depois,
    )
    .await;
    Ok(format::json(depois)?)
}

/// `GET /api/settings/history-retention` — por quanto tempo guardar o histórico
/// ajustável na tela, com os limites de cada prazo.
async fn show_history_retention(State(ctx): State<AppContext>) -> AppResult<Response> {
    Ok(format::json(
        history_retention::view(&ctx, Utc::now()).await?,
    )?)
}

/// `PUT /api/settings/history-retention` — só o administrador: encurtar o prazo
/// apaga histórico em definitivo na purga seguinte.
async fn update_history_retention(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Json(input): Json<HistoryRetentionInput>,
) -> AppResult<Response> {
    require_admin(
        &ctx,
        &headers,
        "Só o administrador muda por quanto tempo o histórico é guardado.",
    )
    .await?;
    let before = history_retention::read(&ctx.db).await?;
    let after = history_retention::save(&ctx.db, input.into()).await?;
    record_setting(
        &ctx.db,
        &headers,
        "Prazos do histórico",
        "Prazos de guarda do histórico alterados",
        &before,
        &Some(after),
    )
    .await;
    Ok(format::json(
        history_retention::view(&ctx, Utc::now()).await?,
    )?)
}

/// `GET /api/settings/onboarding` — status do assistente inicial e dados detectados.
async fn onboarding_status(State(ctx): State<AppContext>) -> AppResult<Response> {
    Ok(format::json(
        onboarding::get_status(&ctx.db, &server_addresses::nat_detector(&ctx)).await?,
    )?)
}

/// `POST /api/settings/onboarding/complete` — marca o onboarding como concluído.
/// Só admin, como o resto do assistente: concluído por outro papel, ele nunca
/// abriria para quem de fato configura a central.
async fn complete_onboarding(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
) -> AppResult<Response> {
    require_admin(
        &ctx,
        &headers,
        "Apenas administradores concluem a configuração inicial.",
    )
    .await?;
    Ok(format::json(onboarding::mark_completed(&ctx.db).await?)?)
}

/// `POST /api/settings/onboarding/intent` — a primeira etapa do assistente:
/// o que a instalação vai gerenciar vira o estado das áreas (ADR 017). Só
/// admin, como qualquer mudança de área; auditado e publicado no SSE.
async fn onboarding_intent(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Json(input): Json<OnboardingIntentInput>,
) -> AppResult<Response> {
    let user = require_admin(
        &ctx,
        &headers,
        "Apenas administradores escolhem o que o NetMonitor vai acompanhar.",
    )
    .await?;
    let policies = netmonitor_core::areas::AreaPolicies::from_context(&ctx);
    let outcome = onboarding::apply_intent(&ctx.db, &policies, input).await?;
    for change in &outcome.changes {
        areas::record_change(
            &ctx,
            &headers,
            user.id,
            change.area,
            change.before,
            change.enabled,
        )
        .await;
    }
    areas::publish(&ctx, &outcome.snapshot);
    Ok(format::json(outcome.snapshot)?)
}

/// `GET /api/settings/database-size` — tipo, tamanho e amplitude temporal do histórico do banco de dados.
async fn database_size(State(ctx): State<AppContext>) -> AppResult<Response> {
    let logs_db = LogsDb::from_context(&ctx).ok();
    Ok(format::json(
        database::database_info(
            &ctx.db,
            &ctx.config.database.uri,
            logs_db.as_ref().map(LogsDb::connection),
        )
        .await?,
    )?)
}

/// `GET /api/settings/database-usage` — o que ocupa o espaço: tabela por
/// tabela, do maior para o menor, com o banco de logs quando ele é separado.
async fn database_usage(State(ctx): State<AppContext>) -> AppResult<Response> {
    let logs = logs_db::is_separate(&ctx.config.database.uri)
        .then(|| LogsDb::from_context(&ctx).ok())
        .flatten();
    let policies = netmonitor_core::areas::AreaPolicies::from_context(&ctx);
    Ok(format::json(
        usage::database_usage(&ctx.db, logs.as_ref().map(LogsDb::connection), &policies).await?,
    )?)
}

/// `POST /api/settings/clear-history` — limpa métricas, resultados e logs históricos, liberando disco.
async fn clear_history(headers: HeaderMap, State(ctx): State<AppContext>) -> AppResult<Response> {
    require_admin(
        &ctx,
        &headers,
        "Apenas administradores podem apagar o histórico do sistema.",
    )
    .await?;

    let logs_db = LogsDb::from_context(&ctx).ok();
    let stats = database::clear_history(&ctx.db, logs_db.as_ref().map(LogsDb::connection)).await?;

    let _ = AuditService::new(&ctx.db)
        .log(
            AuditActor::from_headers(&headers, &ctx.db)
                .await
                .unwrap_or_default(),
            AuditEntryInput {
                action: AuditAction::Delete,
                resource_type: ResourceType::SystemSetting,
                resource_id: None,
                resource_label: Some("database_history".to_string()),
                description: Some(format!(
                    "Histórico do sistema apagado ({} registros removidos)",
                    stats.total_deleted
                )),
                changes: None,
            },
        )
        .await;

    Ok(format::json(stats)?)
}

/// `POST /api/settings/clear-all-items` — limpa todos os cadastros e dados, mantendo apenas usuários e preferências.
async fn clear_all_items(headers: HeaderMap, State(ctx): State<AppContext>) -> AppResult<Response> {
    require_admin(
        &ctx,
        &headers,
        "Apenas administradores podem apagar todos os itens do sistema.",
    )
    .await?;

    let logs_db = LogsDb::from_context(&ctx).ok();
    let stats = database::clear_all_items(
        &ctx.db,
        logs_db.as_ref().map(LogsDb::connection),
        &IdKeyedMemories::from_context(&ctx),
    )
    .await?;

    let _ = AuditService::new(&ctx.db)
        .log(
            AuditActor::from_headers(&headers, &ctx.db)
                .await
                .unwrap_or_default(),
            AuditEntryInput {
                action: AuditAction::Delete,
                resource_type: ResourceType::SystemSetting,
                resource_id: None,
                resource_label: Some("database_all_items".to_string()),
                description: Some(format!(
                    "Todos os itens e cadastros apagados ({} dispositivos, {} monitores, {} redes removidos)",
                    stats.devices_deleted, stats.monitors_deleted, stats.networks_deleted
                )),
                changes: None,
            },
        )
        .await;

    Ok(format::json(stats)?)
}

pub fn routes() -> Routes {
    Routes::new()
        .prefix("/settings")
        .add("/", get(show).put(update))
        .add(
            "/history-retention",
            get(show_history_retention).put(update_history_retention),
        )
        .add("/onboarding", get(onboarding_status))
        .add("/onboarding/complete", post(complete_onboarding))
        .add("/onboarding/intent", post(onboarding_intent))
        .add("/database-size", get(database_size))
        .add("/database-usage", get(database_usage))
        .add("/clear-history", post(clear_history))
        .add("/clear-all-items", post(clear_all_items))
}
