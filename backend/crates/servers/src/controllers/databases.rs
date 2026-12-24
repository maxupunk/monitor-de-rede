//! Bancos de dados: conexões, backup sob demanda, histórico e restauração.
//!
//! Só administrador chega aqui (`users::request_is_allowed`). Backup e
//! restauração respondem `202` com o andamento inicial; o resto vem pelo SSE
//! (`database_jobs:updated`).

use std::collections::HashMap;

use axum::{
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
};
use loco_rs::prelude::*;

use agent_protocol::policy::Permission;
use netmonitor_core::{
    agents::{identity, routes::route_options, HostKey},
    audit::{AuditAction, ResourceType},
    models::{database_connections, probes, storage_destinations},
    shared::{body::stream_reader, errors::AppResult},
    storage,
};

use crate::{
    databases::{
        backups::{self, Trigger},
        discovery,
        follow::{self, Followed},
        import,
        jobs::{self, DatabaseJobKind},
        service, DatabaseEngine,
    },
    dtos::databases::{
        DatabaseConnectionInput, DatabaseContainerLinkInput, DatabaseContainerResolveInput,
        DatabaseJobCancelInput, DatabaseProbeInput, DatabaseRestoreInput,
    },
    views::databases::{
        DatabaseBackupImportResponse, DatabaseBackupResponse, DatabaseConnectionResponse,
        DatabaseProbeResponse,
    },
};

/// Registra uma ação sobre uma conexão de banco.
async fn audit(
    ctx: &AppContext,
    headers: &HeaderMap,
    action: AuditAction,
    resource: (i64, &str),
    description: String,
) {
    netmonitor_core::audit::record(
        &ctx.db,
        headers,
        action,
        ResourceType::DatabaseConnection,
        resource,
        description,
    )
    .await;
}

/// Nomes que a linha mostra: para onde vão as cópias e por qual agente.
struct Names {
    storages: HashMap<i64, String>,
    agents: HashMap<i64, String>,
}

async fn storage_names(ctx: &AppContext) -> AppResult<Names> {
    let (storages, agents) =
        tokio::try_join!(storage::service::list(&ctx.db), identity::list(&ctx.db))?;
    Ok(Names {
        storages: storages.into_iter().map(|row| (row.id, row.name)).collect(),
        agents: agents.into_iter().map(|row| (row.id, row.name)).collect(),
    })
}

/// O agente (host Docker) do contêiner que a conexão acompanha.
fn container_host_id(row: &database_connections::Model) -> Option<i64> {
    row.container_host_key
        .as_deref()
        .and_then(|key| key.parse::<HostKey>().ok())
        .map(|key| key.probe_id())
}

async fn agent_name(ctx: &AppContext, id: Option<i64>) -> Result<Option<String>, sea_orm::DbErr> {
    let Some(id) = id else {
        return Ok(None);
    };
    Ok(probes::Entity::find_by_id(id)
        .one(&ctx.db)
        .await?
        .map(|m| m.name))
}

/// Resolve apenas os nomes de armazenamento e agente referenciados por uma
/// única conexão, evitando carregar tabelas inteiras.
async fn respond_one(
    ctx: &AppContext,
    row: &database_connections::Model,
) -> AppResult<DatabaseConnectionResponse> {
    let (storage_name, agent_name, container_host_name) = tokio::try_join!(
        async {
            if let Some(id) = row.storage_destination_id {
                Ok::<_, sea_orm::DbErr>(
                    storage_destinations::Entity::find_by_id(id)
                        .one(&ctx.db)
                        .await?
                        .map(|m| m.name),
                )
            } else {
                Ok(None)
            }
        },
        agent_name(ctx, row.via_probe_id),
        agent_name(ctx, container_host_id(row)),
    )?;
    Ok(DatabaseConnectionResponse::new(
        row,
        storage_name,
        agent_name,
        container_host_name,
    ))
}

fn respond(row: &database_connections::Model, names: &Names) -> DatabaseConnectionResponse {
    let name =
        |map: &HashMap<i64, String>, id: Option<i64>| id.and_then(|id| map.get(&id).cloned());
    DatabaseConnectionResponse::new(
        row,
        name(&names.storages, row.storage_destination_id),
        name(&names.agents, row.via_probe_id),
        name(&names.agents, container_host_id(row)),
    )
}

async fn index(State(ctx): State<AppContext>) -> AppResult<Response> {
    let (names, rows) = tokio::try_join!(storage_names(&ctx), service::list(&ctx.db))?;
    Ok(format::json(
        rows.iter()
            .map(|row| respond(row, &names))
            .collect::<Vec<_>>(),
    )?)
}

async fn show(State(ctx): State<AppContext>, Path(id): Path<i64>) -> AppResult<Response> {
    let row = service::find(&ctx.db, id).await?;
    Ok(format::json(respond_one(&ctx, &row).await?)?)
}

async fn store(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Json(input): Json<DatabaseConnectionInput>,
) -> AppResult<Response> {
    let row = service::create(&ctx.db, input.into()).await?;
    service::publish_updated(&ctx).await;
    audit(
        &ctx,
        &headers,
        AuditAction::Create,
        (row.id, &row.name),
        format!(
            "Conexão de banco '{}' ({}) cadastrada",
            row.name,
            DatabaseEngine::parse(&row.engine).map_or("?", DatabaseEngine::label)
        ),
    )
    .await;
    Ok((StatusCode::CREATED, Json(respond_one(&ctx, &row).await?)).into_response())
}

async fn update(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(input): Json<DatabaseConnectionInput>,
) -> AppResult<Response> {
    let previous = service::find(&ctx.db, id).await?;
    let row = service::update(&ctx.db, id, input.into()).await?;
    if previous.host != row.host
        || previous.port != row.port
        || previous.via_probe_id != row.via_probe_id
    {
        jobs::forget_idle_snapshot(&ctx, DatabaseJobKind::Backup, row.id);
    }
    service::publish_updated(&ctx).await;
    audit(
        &ctx,
        &headers,
        AuditAction::Update,
        (row.id, &row.name),
        format!("Conexão de banco '{}' atualizada", row.name),
    )
    .await;
    Ok(format::json(respond_one(&ctx, &row).await?)?)
}

async fn destroy(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> AppResult<Response> {
    let row = backups::delete_connection(&ctx.db, id).await?;
    // O último andamento dela não pode chegar a quem abrir a tela depois.
    jobs::forget_idle_snapshot(&ctx, DatabaseJobKind::Backup, id);
    jobs::forget_idle_snapshot(&ctx, DatabaseJobKind::Restore, id);
    service::publish_updated(&ctx).await;
    audit(
        &ctx,
        &headers,
        AuditAction::Delete,
        (row.id, &row.name),
        format!(
            "Conexão de banco '{}' removida (as cópias no armazenamento foram mantidas)",
            row.name
        ),
    )
    .await;
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn probe(
    State(ctx): State<AppContext>,
    Json(input): Json<DatabaseProbeInput>,
) -> AppResult<Response> {
    let probe = service::probe(&ctx, input.into()).await?;
    Ok(format::json(DatabaseProbeResponse::from(probe))?)
}

/// " pela ponte do agente 'X'" para a trilha de auditoria (ADR 013).
async fn route_note(ctx: &AppContext, row: &database_connections::Model) -> String {
    let Some(probe_id) = row.via_probe_id else {
        return String::new();
    };
    let name = probes::Entity::find_by_id(probe_id)
        .one(&ctx.db)
        .await
        .ok()
        .flatten()
        .map_or_else(|| format!("#{probe_id}"), |probe| probe.name);
    format!(" pela ponte do agente '{name}'")
}

/// Agentes que podem levar a central até um banco (ADR 013).
async fn agents(State(ctx): State<AppContext>) -> AppResult<Response> {
    Ok(format::json(
        route_options(&ctx, Permission::Database).await?,
    )?)
}

/// Bancos que rodam em contêineres dos hosts Docker (agentes).
async fn containers(State(ctx): State<AppContext>) -> AppResult<Response> {
    Ok(format::json(discovery::list(&ctx).await?)?)
}

/// Testa os endereços de um contêiner e escolhe o primeiro que responde.
async fn resolve_container(
    State(ctx): State<AppContext>,
    Json(input): Json<DatabaseContainerResolveInput>,
) -> AppResult<Response> {
    let container_id = crate::docker::validate_identifier(&input.container_id, "Container")?;
    Ok(format::json(
        discovery::resolve(&ctx, &input.host_key, &container_id).await?,
    )?)
}

/// "Vincular a um contêiner": o endereço passa a acompanhar o contêiner.
async fn link_container(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(input): Json<DatabaseContainerLinkInput>,
) -> AppResult<Response> {
    let container_id = crate::docker::validate_identifier(&input.container_id, "Container")?;
    let row = follow::link(&ctx, id, &input.host_key, &container_id).await?;
    service::publish_updated(&ctx).await;
    audit(
        &ctx,
        &headers,
        AuditAction::Update,
        (row.id, &row.name),
        format!(
            "Conexão de banco '{}' vinculada ao contêiner '{}' ({}:{})",
            row.name,
            row.container_name.as_deref().unwrap_or("?"),
            row.host,
            row.port
        ),
    )
    .await;
    Ok(format::json(respond_one(&ctx, &row).await?)?)
}

/// Desfaz o vínculo: o endereço fica fixo.
async fn unlink_container(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> AppResult<Response> {
    let row = follow::unlink(&ctx.db, id).await?;
    service::publish_updated(&ctx).await;
    audit(
        &ctx,
        &headers,
        AuditAction::Update,
        (row.id, &row.name),
        format!(
            "Conexão de banco '{}' desvinculada do contêiner; endereço fixo {}:{}",
            row.name, row.host, row.port
        ),
    )
    .await;
    Ok(format::json(respond_one(&ctx, &row).await?)?)
}

/// "Reencontrar endereço agora".
async fn follow_container(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> AppResult<Response> {
    let (row, outcome) = follow::relocate(&ctx, id).await?;
    service::publish_updated(&ctx).await;
    if let Followed::Moved { from, to } = &outcome {
        audit(
            &ctx,
            &headers,
            AuditAction::Update,
            (row.id, &row.name),
            format!(
                "Endereço da conexão de banco '{}' atualizado: {from} → {to}",
                row.name
            ),
        )
        .await;
    }
    Ok(format::json(respond_one(&ctx, &row).await?)?)
}

async fn history(State(ctx): State<AppContext>, Path(id): Path<i64>) -> AppResult<Response> {
    service::find(&ctx.db, id).await?;
    let rows = backups::history(&ctx.db, id).await?;
    Ok(format::json(
        rows.into_iter()
            .map(DatabaseBackupResponse::from)
            .collect::<Vec<_>>(),
    )?)
}

/// "Importar cópia": o `.sql.gz` baixado antes volta ao histórico, cru no
/// corpo (como o `/backup/restore`), e dali se restaura como qualquer cópia.
async fn import_backup(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    body: axum::body::Body,
) -> AppResult<Response> {
    let imported =
        import::import_copy(&ctx.db, id, stream_reader(body), chrono::Utc::now()).await?;
    let row = &imported.connection;
    audit(
        &ctx,
        &headers,
        AuditAction::Create,
        (row.id, &row.name),
        format!(
            "Cópia do banco '{}' importada para o histórico da conexão '{}' (#{})",
            imported.row.database_name, row.name, imported.row.id
        ),
    )
    .await;
    Ok((
        StatusCode::CREATED,
        Json(DatabaseBackupImportResponse::from(imported)),
    )
        .into_response())
}

async fn run_backup(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> AppResult<Response> {
    let job = backups::start_backup(&ctx, id, Trigger::Manual).await?;
    let row = service::find(&ctx.db, id).await?;
    audit(
        &ctx,
        &headers,
        AuditAction::Execute,
        (row.id, &row.name),
        format!(
            "Backup manual da conexão '{}' iniciado{}",
            row.name,
            route_note(&ctx, &row).await
        ),
    )
    .await;
    Ok((StatusCode::ACCEPTED, Json(job)).into_response())
}

/// "Cancelar" um backup ou uma restauração em andamento. Responde `202` com o
/// estado de agora; o "cancelando" e o fim chegam pelo SSE.
async fn cancel_job(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(job_id): Path<String>,
    Json(input): Json<DatabaseJobCancelInput>,
) -> AppResult<Response> {
    let user = netmonitor_core::audit::authenticated_user(&ctx, &headers).await?;
    let reply = jobs::request_cancel(&ctx, &job_id, &user.name, input.window)?;
    let job = reply.snapshot;
    if reply.sent {
        let row = service::find(&ctx.db, job.connection_id).await?;
        let what = match job.kind {
            DatabaseJobKind::Backup => "do backup",
            DatabaseJobKind::Restore => "da restauração",
        };
        audit(
            &ctx,
            &headers,
            AuditAction::Execute,
            (row.id, &row.name),
            format!("Cancelamento {what} da conexão '{}' pedido", row.name),
        )
        .await;
    }
    Ok((StatusCode::ACCEPTED, Json(job)).into_response())
}

async fn restore(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(backup_id): Path<i64>,
    Json(input): Json<DatabaseRestoreInput>,
) -> AppResult<Response> {
    let request = input.into_request(backup_id)?;
    let database = request.database.clone();
    let mode = request.mode;
    let target = request.target_connection_id;
    let job = backups::start_restore(&ctx, request).await?;
    let row = service::find(&ctx.db, target).await?;
    audit(
        &ctx,
        &headers,
        AuditAction::Execute,
        (row.id, &row.name),
        format!(
            "Restauração da cópia #{backup_id} em '{database}' ({}) da conexão '{}' iniciada{}",
            match mode {
                crate::databases::RestoreMode::NewDatabase => "banco novo",
                crate::databases::RestoreMode::Replace => "substituindo o existente",
            },
            row.name,
            route_note(&ctx, &row).await
        ),
    )
    .await;
    Ok((StatusCode::ACCEPTED, Json(job)).into_response())
}

pub fn routes() -> Routes {
    Routes::new()
        .prefix("/databases")
        .add("/", get(index).post(store))
        .add("/probe", post(probe))
        .add("/agents", get(agents))
        .add("/containers", get(containers))
        .add("/containers/resolve", post(resolve_container))
        .add("/{id}", get(show).put(update).delete(destroy))
        .add("/{id}/backups", get(history).post(run_backup))
        .add("/{id}/backups/import", post(import_backup))
        .add(
            "/{id}/container",
            put(link_container).delete(unlink_container),
        )
        .add("/{id}/container/follow", post(follow_container))
        .add("/backups/{backup_id}/restore", post(restore))
        .add("/jobs/{job_id}/cancel", post(cancel_job))
}
