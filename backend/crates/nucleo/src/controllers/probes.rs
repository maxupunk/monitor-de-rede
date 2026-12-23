//! CRUD administrativo de probes e o protocolo HTTP dos agentes (§7.10).
//!
//! São dois públicos no mesmo recurso: o operador, autenticado por JWT, e o
//! agente, autenticado pelo token do probe. Por isso as rotas saem em dois
//! grupos — ver [`routes`] e [`agent_routes`].

use agent_protocol::Command;
use axum::{
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
};
use chrono::Utc;
use loco_rs::prelude::*;
use netmonitor_core::agents::command::AgentCommandDispatchers;
use sea_orm::{
    sea_query::Expr, ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set,
};
use serde::Deserialize;
use uuid::Uuid;

use crate::{
    dtos::{optional_body, resources::ProbeInput},
    models::probes,
    services::{
        agents::service::{is_agent, publish_deleted},
        alerts::recovery::{close_for_removal, Removal},
        audit::{
            AuditAction, AuditActor, AuditChanges, AuditEntryInput, AuditService, ResourceType,
        },
        events::EventBus,
        maintenance::resource_cleanup::ResourceCleanupService,
        probes::{
            dispatcher,
            liveness::{is_probe_alive, status_payload, STATUS_ONLINE},
            receiver::{self, ProbeDiscoveryResultPayload, ProbeResultPayload},
        },
        shared::{
            crypto::sha256_hex,
            errors::{AppError, AppResult},
        },
    },
};

/// Cabeçalho que o agente usa para se identificar.
const PROBE_TOKEN_HEADER: &str = "x-probe-token";

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct ProbeResponse {
    id: i64,
    site_id: Option<i64>,
    name: String,
    status: String,
    version: Option<String>,
    last_seen_at: Option<String>,
    registered_at: Option<String>,
    revoked_at: Option<String>,
    configuration: Option<serde_json::Value>,
    created_at: String,
    updated_at: String,
    /// Token cru, só preenchido na criação. Em listagens e consultas vem `null`.
    token: Option<String>,
}
impl ProbeResponse {
    fn from_model(row: probes::Model, token: Option<String>) -> Self {
        Self {
            id: row.id,
            site_id: row.site_id,
            name: row.name,
            status: row.status,
            version: row.version,
            last_seen_at: row.last_seen_at.map(|v| v.to_rfc3339()),
            registered_at: row.registered_at.map(|v| v.to_rfc3339()),
            revoked_at: row.revoked_at.map(|v| v.to_rfc3339()),
            configuration: row.configuration,
            created_at: row.created_at.to_rfc3339(),
            updated_at: row.updated_at.to_rfc3339(),
            token,
        }
    }
}
impl From<probes::Model> for ProbeResponse {
    fn from(row: probes::Model) -> Self {
        Self::from_model(row, None)
    }
}

/// Corpo do heartbeat. `token` no corpo é aceito porque agentes antigos o
/// mandavam assim, antes do cabeçalho existir.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HeartbeatInput {
    token: Option<String>,
    version: Option<String>,
    configuration: Option<serde_json::Value>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProbeResultsInput {
    token: Option<String>,
    /// Lidos item a item ([`readable_items`]): um item ilegível não pode levar
    /// junto o lote, que o agente apaga do buffer ao receber o 200.
    #[serde(default)]
    results: Vec<serde_json::Value>,
    #[serde(default)]
    discovery_results: Vec<serde_json::Value>,
}

/// Os itens que a central entende; os outros são registrados e ignorados.
fn readable_items<T: serde::de::DeserializeOwned>(
    items: Vec<serde_json::Value>,
    probe_id: i64,
) -> Vec<T> {
    items
        .into_iter()
        .filter_map(|item| {
            serde_json::from_value(item)
                .inspect_err(
                    |error| tracing::warn!(%error, probe_id, "item ilegível no lote do probe"),
                )
                .ok()
        })
        .collect()
}

/// Publica no SSE apenas quando o estado do probe realmente muda.
///
/// Sem esta guarda, o heartbeat de 5 em 5 segundos inundaria o stream com um
/// evento por probe por ciclo, sem nenhuma informação nova.
async fn emit_status_if_changed(ctx: &AppContext, probe: &probes::Model, previous: &str) {
    if previous == probe.status {
        return;
    }
    if let Ok(bus) = EventBus::from_context(ctx) {
        if let Err(error) = bus
            .publish(&ctx.db, "probe:status", status_payload(probe))
            .await
        {
            tracing::warn!(%error, probe_id = probe.id, "falha ao publicar probe:status");
        }
    }
}

/// Autentica o agente por `sha256(token)`.
///
/// O hash **não** é único (o `DEFAULT_VPN_PROBE_TOKEN` é compartilhado), então
/// a consulta pode devolver mais de uma linha e fica com a primeira. Probes
/// revogados já são excluídos em `Probe::find_by_token`.
async fn authenticate(
    ctx: &AppContext,
    headers: &HeaderMap,
    body_token: Option<&str>,
) -> AppResult<probes::Model> {
    let raw_token = headers
        .get(PROBE_TOKEN_HEADER)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string)
        .or_else(|| {
            body_token
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(ToString::to_string)
        })
        .ok_or_else(|| AppError::unauthorized("Probe não encontrado ou token inválido"))?;

    // O agente remoto (ADR 011) só fala pelo canal dele, que confere a origem
    // pelo túnel. Aceito aqui, um token vazado leria tarefas de fora da VPN e
    // trocaria a própria configuração, inclusive a exigência do túnel.
    probes::Entity::find_by_token(&raw_token)
        .order_by_asc(probes::Column::Id)
        .all(&ctx.db)
        .await?
        .into_iter()
        .find(|probe| !is_agent(probe))
        .ok_or_else(|| AppError::unauthorized("Probe não encontrado ou token inválido"))
}

/// O probe `id`, para ser alterado por aqui. Um agente remoto é recusado: em
/// `/api/agents` quem muda é o administrador, a conexão cai junto com o acesso
/// e o agente local é protegido — nada disso vale nesta rota.
async fn find_managed(ctx: &AppContext, id: i64) -> AppResult<probes::Model> {
    let probe = probes::Entity::find_by_id(id)
        .one(&ctx.db)
        .await?
        .ok_or_else(|| AppError::not_found("Probe não encontrado"))?;
    if is_agent(&probe) {
        return Err(AppError::business_rule(format!(
            "'{}' é um servidor remoto: gerencie-o em Servidores remotos",
            probe.name
        )));
    }
    Ok(probe)
}

// --- Administração (JWT) ----------------------------------------------------

async fn index(State(ctx): State<AppContext>) -> AppResult<Response> {
    let rows = probes::Entity::find()
        .order_by_asc(probes::Column::Name)
        .all(&ctx.db)
        .await?;
    Ok(format::json(
        rows.into_iter()
            .map(ProbeResponse::from)
            .collect::<Vec<_>>(),
    )?)
}
async fn store(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Json(input): Json<ProbeInput>,
) -> AppResult<Response> {
    let name = input
        .name
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| AppError::validation("Nome do probe é obrigatório"))?;
    let token = input
        .token
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    let token_hash = sha256_hex(&token);
    let row = probes::ActiveModel {
        site_id: Set(input.site_id),
        name: Set(name.into()),
        token_hash: Set(token_hash),
        status: Set(input.status.unwrap_or_else(|| "pending".into())),
        version: Set(input.version),
        configuration: Set(input.configuration),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await?;

    let _ = AuditService::new(&ctx.db)
        .log(
            AuditActor::from_headers(&headers, &ctx.db)
                .await
                .unwrap_or_default(),
            AuditEntryInput {
                action: AuditAction::Create,
                resource_type: ResourceType::Probe,
                resource_id: Some(row.id),
                resource_label: Some(row.name.clone()),
                description: Some(format!("Probe '{}' criado", row.name)),
                changes: None,
            },
        )
        .await;

    Ok((
        StatusCode::CREATED,
        Json(ProbeResponse::from_model(row, Some(token))),
    )
        .into_response())
}
async fn show(State(ctx): State<AppContext>, Path(id): Path<i64>) -> AppResult<Response> {
    let row = probes::Entity::find_by_id(id)
        .one(&ctx.db)
        .await?
        .ok_or_else(|| AppError::not_found("Probe não encontrado"))?;
    Ok(format::json(ProbeResponse::from(row))?)
}
async fn update(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(input): Json<ProbeInput>,
) -> AppResult<Response> {
    let old = find_managed(&ctx, id).await?;
    let old_for_audit = old.clone();
    let previous_status = old.status.clone();
    let row = probes::ActiveModel {
        id: Set(id),
        site_id: Set(input.site_id.or(old.site_id)),
        name: Set(input
            .name
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .unwrap_or(&old.name)
            .into()),
        status: Set(input.status.unwrap_or(old.status)),
        version: Set(input.version.or(old.version)),
        configuration: Set(input.configuration.or(old.configuration)),
        ..Default::default()
    }
    .update(&ctx.db)
    .await?;
    emit_status_if_changed(&ctx, &row, &previous_status).await;

    let _ = AuditService::new(&ctx.db)
        .log(
            AuditActor::from_headers(&headers, &ctx.db)
                .await
                .unwrap_or_default(),
            AuditEntryInput {
                action: AuditAction::Update,
                resource_type: ResourceType::Probe,
                resource_id: Some(row.id),
                resource_label: Some(row.name.clone()),
                description: Some(format!("Probe '{}' atualizado", row.name)),
                changes: Some(AuditChanges {
                    old: serde_json::to_value(ProbeResponse::from(old_for_audit)).ok(),
                    new: serde_json::to_value(ProbeResponse::from(row.clone())).ok(),
                }),
            },
        )
        .await;

    Ok(format::json(ProbeResponse::from(row))?)
}
async fn destroy(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> AppResult<Response> {
    let old = find_managed(&ctx, id).await?;
    close_for_removal(&ctx, Removal::Probe(id), "Sonda removida").await?;
    ResourceCleanupService::delete_probe(&ctx.db, id).await?;
    publish_deleted(&ctx, id).await;

    let _ = AuditService::new(&ctx.db)
        .log(
            AuditActor::from_headers(&headers, &ctx.db)
                .await
                .unwrap_or_default(),
            AuditEntryInput {
                action: AuditAction::Delete,
                resource_type: ResourceType::Probe,
                resource_id: Some(id),
                resource_label: Some(old.name.clone()),
                description: Some(format!("Probe '{}' excluído", old.name)),
                changes: Some(AuditChanges {
                    old: serde_json::to_value(ProbeResponse::from(old)).ok(),
                    new: None,
                }),
            },
        )
        .await;

    Ok(StatusCode::NO_CONTENT.into_response())
}
async fn revoke(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> AppResult<Response> {
    let old = find_managed(&ctx, id).await?;
    let previous_status = old.status.clone();
    let mut active: probes::ActiveModel = old.clone().into();
    active.status = Set(probes::STATUS_REVOKED.into());
    active.revoked_at = Set(Some(Utc::now().into()));
    let saved = active.update(&ctx.db).await?;
    // A fila do agente revogado morre junto: entregar tarefa a quem perdeu o
    // acesso só produziria resultado que nunca chega de volta.
    dispatcher::clear_tasks_for_probe(&ctx.db, saved.id).await?;
    emit_status_if_changed(&ctx, &saved, &previous_status).await;

    let _ = AuditService::new(&ctx.db)
        .log(
            AuditActor::from_headers(&headers, &ctx.db)
                .await
                .unwrap_or_default(),
            AuditEntryInput {
                action: AuditAction::Update,
                resource_type: ResourceType::Probe,
                resource_id: Some(saved.id),
                resource_label: Some(saved.name.clone()),
                description: Some(format!("Probe '{}' revogado", saved.name)),
                changes: Some(AuditChanges {
                    old: serde_json::to_value(ProbeResponse::from(old)).ok(),
                    new: serde_json::to_value(ProbeResponse::from(saved.clone())).ok(),
                }),
            },
        )
        .await;

    Ok(format::json(ProbeResponse::from(saved))?)
}
async fn test(State(ctx): State<AppContext>, Path(id): Path<i64>) -> AppResult<Response> {
    // A central não chama o probe (ele só disca para fora): o que ela sabe é
    // se ele está batendo o heartbeat.
    let probe = probes::Entity::find_by_id(id)
        .one(&ctx.db)
        .await?
        .ok_or_else(|| AppError::not_found("Probe não encontrado"))?;
    let alive = is_probe_alive(Some(&probe));
    let message = if alive {
        format!("O probe '{}' está respondendo", probe.name)
    } else if probe.status == probes::STATUS_REVOKED {
        format!("O probe '{}' está revogado", probe.name)
    } else if probe.last_seen_at.is_none() {
        format!("O probe '{}' nunca se conectou", probe.name)
    } else {
        format!("O probe '{}' parou de responder", probe.name)
    };
    Ok(format::json(serde_json::json!({
        "message": message,
        "alive": alive,
        "lastSeenAt": probe.last_seen_at.map(|value| value.to_rfc3339()),
    }))?)
}

// --- Protocolo do agente (token de probe) -----------------------------------

/// `POST /api/probes/heartbeat` — o agente diz que está vivo.
async fn heartbeat(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    body: String,
) -> AppResult<Response> {
    let input: HeartbeatInput = optional_body(&body);
    let mut probe = authenticate(&ctx, &headers, input.token.as_deref()).await?;
    let previous_status = probe.status.clone();
    let now: sea_orm::prelude::DateTimeWithTimeZone = Utc::now().into();
    let mut query = probes::Entity::update_many()
        .col_expr(probes::Column::Status, Expr::value(STATUS_ONLINE))
        .col_expr(probes::Column::LastSeenAt, Expr::value(Some(now)))
        .col_expr(probes::Column::UpdatedAt, Expr::value(now))
        .filter(probes::Column::Id.eq(probe.id))
        .filter(probes::Column::Status.ne(probes::STATUS_REVOKED));
    if let Some(version) = input.version.clone() {
        query = query.col_expr(probes::Column::Version, Expr::value(Some(version)));
    }
    if let Some(configuration) = input.configuration.clone() {
        query = query.col_expr(
            probes::Column::Configuration,
            Expr::value(Some(configuration)),
        );
    }
    let updated = query.exec(&ctx.db).await?;
    if updated.rows_affected == 0 {
        return Err(AppError::unauthorized("Probe revogado ou removido"));
    }
    probe.status = STATUS_ONLINE.into();
    probe.last_seen_at = Some(now);
    if let Some(version) = input.version {
        probe.version = Some(version);
    }
    if let Some(configuration) = input.configuration {
        probe.configuration = Some(configuration);
    }
    emit_status_if_changed(&ctx, &probe, &previous_status).await;
    Ok(format::json(serde_json::json!({
        "status": "ok",
        "probeId": probe.id,
    }))?)
}

/// `GET /api/probes/tasks` — entrega e remove as tarefas pendentes.
async fn tasks(State(ctx): State<AppContext>, headers: HeaderMap) -> AppResult<Response> {
    let probe = authenticate(&ctx, &headers, None).await?;
    let tasks = dispatcher::get_pending_tasks(&ctx.db, probe.id).await?;
    // O trabalho das áreas (a varredura, da Rede) chega pelos despachantes
    // registrados; o probe por HTTP só entende a varredura.
    let discovery_tasks: Vec<_> = AgentCommandDispatchers::from_context(&ctx)
        .pending_for_probe(&ctx, probe.id)
        .await?
        .into_iter()
        .filter_map(|command| match command {
            Command::Discovery { task } => Some(task),
            _ => None,
        })
        .collect();
    Ok(format::json(serde_json::json!({
        "tasks": tasks,
        "discoveryTasks": discovery_tasks,
    }))?)
}

/// `POST /api/probes/results` — o agente devolve o que mediu.
async fn results(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    body: String,
) -> AppResult<Response> {
    let parsed: Result<ProbeResultsInput, _> = if body.trim().is_empty() {
        Ok(ProbeResultsInput::default())
    } else {
        serde_json::from_str(&body)
    };
    let body_token = parsed
        .as_ref()
        .ok()
        .and_then(|input| input.token.as_deref());
    let probe = authenticate(&ctx, &headers, body_token).await?;
    // Corpo ilegível não é lote vazio: com 200 o agente apagaria do buffer o
    // que não foi lido.
    let input = parsed
        .map_err(|error| AppError::bad_request(format!("Lote de resultados ilegível: {error}")))?;
    let count = input.results.len() + input.discovery_results.len();
    let results: Vec<ProbeResultPayload> = readable_items(input.results, probe.id);
    if !results.is_empty() {
        receiver::receive_batch_results(&ctx, probe.id, &results).await?;
    }
    let discovery: Vec<ProbeDiscoveryResultPayload> =
        readable_items(input.discovery_results, probe.id);
    if !discovery.is_empty() {
        receiver::receive_discovery_results(&ctx, probe.id, &discovery).await?;
    }
    // `count` é o que o agente mandou, não o que foi aceito; o agente usa o
    // campo somente para diagnóstico.
    Ok(format::json(serde_json::json!({
        "status": "processed",
        "count": count,
    }))?)
}

/// Rotas administrativas — vão atrás do guarda JWT.
pub fn routes() -> Routes {
    Routes::new()
        .prefix("/probes")
        .add("/", get(index).post(store))
        .add("/{id}", get(show).put(update).delete(destroy))
        .add("/{id}/revoke", post(revoke))
        .add("/{id}/test", post(test))
}

/// Rotas do agente — **sem** JWT.
///
/// O probe não tem sessão de usuário: ele se autentica pelo `X-Probe-Token` em
/// cada requisição, dentro do próprio handler. Deixá-las no grupo protegido
/// devolveria 401 a todo agente e mataria o monitoramento remoto inteiro.
///
/// Os caminhos são estáticos (`/heartbeat`, `/tasks`, `/results`) e por isso
/// não conflitam com o `/probes/{id}` do grupo administrativo — o roteador
/// casa segmento literal antes de parâmetro.
pub fn agent_routes() -> Routes {
    Routes::new()
        .prefix("/probes")
        .add("/heartbeat", post(heartbeat))
        .add("/tasks", get(tasks))
        .add("/results", post(results))
}
