//! Backup do próprio NetMonitor.
//!
//! Dois caminhos para o mesmo arquivo:
//!
//! * **plano** (`/backup/system`) — a cópia vai para um destino, sozinha ou
//!   pelo "Fazer backup agora", e volta de lá pela restauração;
//! * **arquivo** (`/backup/export|full|preview|restore`) — o operador baixa ou
//!   envia o arquivo pelo navegador: a configuração (`.json`) ou os bancos
//!   inteiros (`/backup/full`, `.json.gz`).
//!
//! O corpo do arquivo trafega cru — o que o operador salva é a própria
//! resposta do `export`/`full`, e é ela que volta no `preview`/`restore`, lida
//! em fluxo (sem limite de tamanho e sem carregá-la na memória). Não há
//! `multipart`: deixa o endpoint utilizável por `curl --data-binary`.
//!
//! Só administrador chega aqui (`users::request_is_allowed`).

use std::time::Duration;

use axum::{
    body::{Body, BodyDataStream},
    http::{header, HeaderMap, StatusCode},
    response::IntoResponse,
};
use loco_rs::prelude::*;

use futures::{stream, StreamExt};
use netmonitor_core::{agents::hub::AgentHub, memory::IdKeyedMemories};
use tokio_util::io::StreamReader;

use crate::{
    dtos::backup::{SystemBackupCopiesQuery, SystemBackupCopyInput, SystemBackupPlanInput},
    services::{
        audit::{self, AuditAction, ResourceType},
        backup::{
            archive,
            catalog::BackupScope,
            copies::{self, RUN_SCOPE},
            plan::{self, PLAN_ID},
            restore as file_restore, running, schedule, service,
        },
        events::EventBus,
        shared::{
            errors::{AppError, AppResult},
            run_guard::RunGuard,
        },
        storage,
        syslog::db::LogsDb,
    },
    views::backup::{
        BackupCountsResponse, BackupRestoreResponse, SystemBackupCopyResponse,
        SystemBackupPlanResponse, SystemBackupRunResponse,
    },
};

/// Como a auditoria nomeia o recurso.
const RESOURCE: (i64, &str) = (PLAN_ID, "NetMonitor");

/// Baixa o backup como anexo.
///
/// O `Content-Disposition` traz um nome com carimbo de data para o operador não
/// acumular meia dúzia de `backup.json (3)` na pasta de downloads.
async fn export(State(ctx): State<AppContext>, headers: HeaderMap) -> AppResult<Response> {
    let file = service::export(&ctx.db, crate::app_version()).await?;
    audit::record(
        &ctx.db,
        &headers,
        AuditAction::Execute,
        ResourceType::Backup,
        RESOURCE,
        "Backup da configuração do NetMonitor baixado",
    )
    .await;
    let filename = format!(
        "netmonitor-backup-{}.json",
        chrono::Utc::now().format("%Y%m%d-%H%M%S")
    );
    Ok((
        [(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{filename}\""),
        )],
        Json(file),
    )
        .into_response())
}

/// Baixa os bancos inteiros — principal e de logs — num `.json.gz` só.
///
/// A resposta é um fluxo: o servidor lê cada tabela em pedaços e comprime no
/// caminho, sem montar o arquivo na memória. Sem `Content-Length` (o tamanho
/// só se sabe no fim); a tela mostra quanto já chegou.
async fn export_full(State(ctx): State<AppContext>, headers: HeaderMap) -> AppResult<Response> {
    let logs = LogsDb::from_context(&ctx).ok().map(|logs| logs.0);
    let stream = archive::export_full(ctx.db.clone(), logs, crate::app_version())?;
    audit::record(
        &ctx.db,
        &headers,
        AuditAction::Execute,
        ResourceType::Backup,
        RESOURCE,
        "Backup completo do NetMonitor baixado (banco principal e de logs)",
    )
    .await;
    let filename = format!(
        "netmonitor-backup-completo-{}.json.gz",
        chrono::Utc::now().format("%Y%m%d-%H%M%S")
    );
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/gzip")
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{filename}\""),
        )
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::from_stream(stream))
        .map_err(|err| AppError::Internal(err.into()))
}

/// Quanto o envio pode ficar parado antes de a restauração desistir dele.
///
/// Ela lê o corpo com a transação aberta e as tabelas bloqueadas: um celular
/// que perdeu o sinal no meio do envio pararia o sistema inteiro até o TCP
/// notar a queda.
const UPLOAD_STALL: Duration = Duration::from_secs(60);

/// Quanto se espera pelo resto de um envio já recusado.
const DISCARD_LIMIT: Duration = Duration::from_secs(300);

/// O corpo ainda por ler. Largado no meio (arquivo recusado pelo cabeçalho ou
/// por uma linha), o resto é lido e jogado fora: sem isso o servidor fechava a
/// conexão com o navegador ainda enviando, e o operador via "falha de conexão"
/// em vez do motivo da recusa.
struct Upload(Option<BodyDataStream>);

impl Upload {
    /// Nada mais a ler (fim, falha ou envio parado): não há o que descartar.
    fn finish(&mut self) {
        drop(self.0.take());
    }
}

impl Drop for Upload {
    fn drop(&mut self) {
        let (Some(mut rest), Ok(runtime)) = (self.0.take(), tokio::runtime::Handle::try_current())
        else {
            return;
        };
        runtime.spawn(tokio::time::timeout(DISCARD_LIMIT, async move {
            while let Some(Ok(_)) = rest.next().await {}
        }));
    }
}

/// O arquivo enviado, lido em fluxo; falha se parar de chegar.
fn body_reader(body: Body) -> impl tokio::io::AsyncRead + Send + Unpin + 'static {
    body_reader_within(body, UPLOAD_STALL)
}

fn body_reader_within(
    body: Body,
    stall: Duration,
) -> impl tokio::io::AsyncRead + Send + Unpin + 'static {
    let chunks = stream::unfold(
        Upload(Some(body.into_data_stream())),
        move |mut upload| async move {
            // O prazo conta só a espera por este pedaço, não o tempo que o banco
            // levou para gravar os anteriores.
            let data = upload.0.as_mut()?;
            match tokio::time::timeout(stall, data.next()).await {
                Ok(None) => {
                    upload.finish();
                    None
                }
                Ok(Some(Ok(chunk))) => Some((Ok(chunk), upload)),
                Ok(Some(Err(error))) => {
                    upload.finish();
                    Some((Err(std::io::Error::other(error)), upload))
                }
                Err(_) => {
                    upload.finish();
                    Some((
                        Err(std::io::Error::other("o envio do arquivo parou no meio")),
                        upload,
                    ))
                }
            }
        },
    );
    StreamReader::new(Box::pin(chunks))
}

/// O destino que recebe a cópia de segurança antes de restaurar um arquivo
/// enviado: o do plano, se houver e abrir.
async fn safety_destination(ctx: &AppContext) -> Option<storage::service::Destination> {
    let id = plan::get(&ctx.db).await.ok()?.storage_destination_id?;
    match storage::service::load(&ctx.db, id).await {
        Ok(destination) => Some(destination),
        Err(error) => {
            tracing::warn!(%error, "sem cópia de segurança antes da restauração: o destino do plano não abre");
            None
        }
    }
}

/// Derruba os canais dos agentes depois de uma restauração.
///
/// A sessão é guardada pelo id do agente **antes** dela. Trocados os ids, a
/// conexão do servidor A responderia pelo B — e um deploy ou uma parada de
/// container iria para a máquina errada. Cada agente reconecta sozinho em
/// segundos e é identificado de novo pelo token.
fn drop_agent_sessions(ctx: &AppContext) {
    if let Ok(hub) = AgentHub::from_context(ctx) {
        for session in hub.sessions() {
            hub.unregister(&session);
        }
    }
}

/// Põe as telas abertas em dia depois de uma restauração, com ou sem sucesso.
///
/// O plano aparece "em andamento" para quem o leu no meio dela, e nada mais o
/// corrigiria. Com sucesso, os ids podem ser de outros registros: uma lista
/// velha apagaria o errado. `stream:resync` é o aviso de "leia de novo o que
/// está na tela".
async fn refresh_screens(ctx: &AppContext, restored: bool) {
    plan::publish_updated(ctx).await;
    if !restored {
        return;
    }
    if let Ok(bus) = EventBus::from_context(ctx) {
        bus.publish_ephemeral("stream:resync", serde_json::json!({ "restored": true }));
    }
}

/// Lê o arquivo e diz o que ele contém, sem escrever nada.
async fn preview(body: Body) -> AppResult<Response> {
    let preview = file_restore::inspect(body_reader(body)).await?;
    Ok(format::json(BackupCountsResponse::from(preview))?)
}

/// Substitui a configuração atual — ou, com o backup completo, os bancos
/// inteiros — pelo que vem no arquivo.
async fn restore(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    body: Body,
) -> AppResult<Response> {
    let logs = LogsDb::from_context(&ctx).ok();
    let session = headers
        .get(crate::controllers::auth_guard::AUTHENTICATED_USER_HEADER)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let restored = file_restore::restore(
        &ctx.db,
        logs.as_ref().map(LogsDb::connection),
        &IdKeyedMemories::from_context(&ctx),
        body_reader(body),
        session.as_deref(),
        safety_destination(&ctx).await.as_ref(),
    )
    .await;
    refresh_screens(&ctx, restored.is_ok()).await;
    let restored = restored?;
    drop_agent_sessions(&ctx);
    let what = match restored.scope {
        BackupScope::Config => "Configuração do NetMonitor restaurada a partir de um arquivo enviado",
        BackupScope::Full => {
            "Bancos do NetMonitor (completo, com usuários e histórico) restaurados a partir de um arquivo enviado"
        }
    };
    audit::record(
        &ctx.db,
        &headers,
        AuditAction::Execute,
        ResourceType::Backup,
        RESOURCE,
        what,
    )
    .await;
    Ok((StatusCode::OK, Json(BackupRestoreResponse::from(restored))).into_response())
}

// --- Plano ---------------------------------------------------------------------

async fn plan_response(ctx: &AppContext) -> AppResult<SystemBackupPlanResponse> {
    let row = plan::get(&ctx.db).await?;
    let storage_name = match row.storage_destination_id {
        Some(id) => storage::service::find(&ctx.db, id)
            .await
            .ok()
            .map(|destination| destination.name),
        None => None,
    };
    Ok(SystemBackupPlanResponse::new(
        &row,
        storage_name,
        RunGuard::is_running(RUN_SCOPE, PLAN_ID),
    ))
}

async fn show_plan(State(ctx): State<AppContext>) -> AppResult<Response> {
    Ok(format::json(plan_response(&ctx).await?)?)
}

async fn update_plan(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Json(input): Json<SystemBackupPlanInput>,
) -> AppResult<Response> {
    plan::update(&ctx.db, input.into()).await?;
    plan::publish_updated(&ctx).await;
    audit::record(
        &ctx.db,
        &headers,
        AuditAction::Update,
        ResourceType::Backup,
        RESOURCE,
        "Plano de backup do NetMonitor alterado",
    )
    .await;
    Ok(format::json(plan_response(&ctx).await?)?)
}

/// "Fazer backup agora". Síncrono: a configuração é pequena e a cópia leva
/// segundos — a resposta já traz o arquivo criado.
async fn run_now(State(ctx): State<AppContext>, headers: HeaderMap) -> AppResult<Response> {
    let current = plan::get(&ctx.db).await?;
    let destination_id = current.storage_destination_id.ok_or_else(|| {
        AppError::validation("Escolha para onde vão as cópias do NetMonitor antes de fazer backup")
    })?;
    let destination = storage::service::load(&ctx.db, destination_id).await?;
    let outcome = schedule::run_plan(&ctx, &current, &destination, "manual").await?;
    audit::record(
        &ctx.db,
        &headers,
        AuditAction::Execute,
        ResourceType::Backup,
        RESOURCE,
        format!(
            "Backup do NetMonitor '{}' enviado para '{}'",
            outcome.entry.name, destination.row.name
        ),
    )
    .await;
    Ok((
        StatusCode::CREATED,
        Json(SystemBackupRunResponse::new(outcome, destination.row.name)),
    )
        .into_response())
}

/// "Cancelar" a cópia em andamento, a pedida na tela ou a automática. O
/// "cancelando" e o fim chegam pelo SSE.
async fn cancel_run(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(run_id): Path<String>,
) -> AppResult<Response> {
    let user = audit::authenticated_user(&ctx, &headers).await?;
    let bus = EventBus::from_context(&ctx)?;
    let (state, sent) = running::request_cancel(&bus, &run_id, &user.name)?;
    if sent {
        audit::record(
            &ctx.db,
            &headers,
            AuditAction::Execute,
            ResourceType::Backup,
            RESOURCE,
            "Cancelamento do backup do NetMonitor pedido",
        )
        .await;
    }
    Ok((StatusCode::ACCEPTED, Json(state)).into_response())
}

/// O destino de onde ler: o pedido ou, sem ele, o do plano.
async fn source_destination(
    ctx: &AppContext,
    requested: Option<i64>,
) -> AppResult<storage::service::Destination> {
    let id = match requested {
        Some(id) => id,
        None => plan::get(&ctx.db)
            .await?
            .storage_destination_id
            .ok_or_else(|| AppError::validation("Escolha de qual destino listar as cópias"))?,
    };
    storage::service::load(&ctx.db, id).await
}

async fn list_copies(
    State(ctx): State<AppContext>,
    Query(query): Query<SystemBackupCopiesQuery>,
) -> AppResult<Response> {
    let destination = source_destination(&ctx, query.storage_destination_id).await?;
    let entries = copies::list(&destination).await?;
    Ok(format::json(
        entries
            .into_iter()
            .map(SystemBackupCopyResponse::from)
            .collect::<Vec<_>>(),
    )?)
}

async fn preview_copy(
    State(ctx): State<AppContext>,
    Json(input): Json<SystemBackupCopyInput>,
) -> AppResult<Response> {
    let destination = source_destination(&ctx, Some(input.storage_destination_id)).await?;
    let counts = copies::preview(&destination, &input.key).await?;
    Ok(format::json(BackupCountsResponse::from(counts))?)
}

async fn restore_copy(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Json(input): Json<SystemBackupCopyInput>,
) -> AppResult<Response> {
    let destination = source_destination(&ctx, Some(input.storage_destination_id)).await?;
    let counts = copies::restore(
        &ctx.db,
        &IdKeyedMemories::from_context(&ctx),
        &destination,
        &input.key,
    )
    .await;
    refresh_screens(&ctx, counts.is_ok()).await;
    let counts = counts?;
    drop_agent_sessions(&ctx);
    audit::record(
        &ctx.db,
        &headers,
        AuditAction::Execute,
        ResourceType::Backup,
        RESOURCE,
        format!(
            "Configuração do NetMonitor restaurada a partir de '{}' em '{}'",
            storage::leaf_name(&input.key),
            destination.row.name
        ),
    )
    .await;
    Ok(format::json(BackupCountsResponse::from(counts))?)
}

pub fn routes() -> Routes {
    Routes::new()
        .prefix("/backup")
        .add("/export", get(export))
        .add("/full", get(export_full))
        .add("/preview", post(preview))
        .add("/restore", post(restore))
        .add("/system", get(show_plan).put(update_plan))
        .add("/system/run", post(run_now))
        .add("/system/run/{run_id}/cancel", post(cancel_run))
        .add("/system/copies", get(list_copies))
        .add("/system/copies/preview", post(preview_copy))
        .add("/system/copies/restore", post(restore_copy))
}

#[cfg(test)]
mod tests {
    use tokio::io::AsyncReadExt;

    use super::*;

    #[tokio::test]
    async fn envio_que_para_no_meio_falha_em_vez_de_esperar_para_sempre() {
        let parado = stream::iter([Ok::<_, std::io::Error>("{\"formatVersion\":1")])
            .chain(stream::pending());
        let mut lido = String::new();
        let erro = body_reader_within(Body::from_stream(parado), Duration::from_millis(50))
            .read_to_string(&mut lido)
            .await
            .unwrap_err();
        assert!(erro.to_string().contains("parou"), "{erro}");

        let mut inteiro = String::new();
        body_reader_within(Body::from("{}"), Duration::from_millis(50))
            .read_to_string(&mut inteiro)
            .await
            .unwrap();
        assert_eq!(inteiro, "{}");
    }
}
