//! Destinos (armazenamentos): cadastro, teste e explorador de arquivos.
//!
//! O que vai para cada destino é dos planos de backup (`/backup/system`,
//! `/databases`). Só administrador chega aqui (`users::request_is_allowed`):
//! o cadastro carrega credenciais de nuvem.

use axum::{
    body::Body,
    http::{header, HeaderMap, StatusCode},
    response::IntoResponse,
};
use loco_rs::prelude::*;
use tokio_util::io::ReaderStream;

use crate::{
    dtos::storages::{
        StorageBrowseQuery, StorageDestinationInput, StorageObjectQuery, StorageTestInput,
    },
    services::{
        audit::{AuditAction, ResourceType},
        shared::errors::{AppError, AppResult},
        storage::{
            assert_deletable, leaf_name, normalize_path, service, StorageError, StorageProvider,
        },
    },
    views::storages::{
        StorageBrowseResponse, StorageDestinationDetail, StorageDestinationResponse,
        StorageTestResponse, StoragesMetaResponse,
    },
};

/// Registra uma ação sobre um destino.
async fn audit(
    ctx: &AppContext,
    headers: &HeaderMap,
    action: AuditAction,
    resource: (i64, &str),
    description: String,
) {
    crate::services::audit::record(
        &ctx.db,
        headers,
        action,
        ResourceType::Storage,
        resource,
        description,
    )
    .await;
}

async fn index(State(ctx): State<AppContext>) -> AppResult<Response> {
    let rows = service::list(&ctx.db).await?;
    let list: Vec<StorageDestinationResponse> = rows
        .into_iter()
        .map(|row| match service::open(row.clone()) {
            Ok(destination) => StorageDestinationResponse::new(&row, Some(&destination.config)),
            // Credencial ilegível não pode esconder o destino da lista: é na
            // lista que o operador descobre que precisa reinformá-la.
            Err(_) => StorageDestinationResponse::new(&row, None),
        })
        .collect();
    Ok(format::json(list)?)
}

async fn meta() -> AppResult<Response> {
    Ok(format::json(StoragesMetaResponse::current())?)
}

async fn show(State(ctx): State<AppContext>, Path(id): Path<i64>) -> AppResult<Response> {
    let row = service::find(&ctx.db, id).await?;
    let provider = StorageProvider::parse(&row.provider)?;
    let detail = match service::open(row.clone()) {
        Ok(destination) => StorageDestinationDetail::from(&destination),
        // O formulário precisa abrir: é nele que a credencial é reinformada.
        Err(_) => StorageDestinationDetail::unreadable(&row, provider),
    };
    Ok(format::json(detail)?)
}

async fn store(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Json(input): Json<StorageDestinationInput>,
) -> AppResult<Response> {
    let row = service::create(&ctx.db, input.into()).await?;
    let destination = service::open(row)?;
    service::publish_updated(&ctx).await;
    audit(
        &ctx,
        &headers,
        AuditAction::Create,
        (destination.row.id, &destination.row.name),
        format!(
            "Destino '{}' ({}) cadastrado",
            destination.row.name,
            destination.provider.label()
        ),
    )
    .await;
    Ok((
        StatusCode::CREATED,
        Json(StorageDestinationDetail::from(&destination)),
    )
        .into_response())
}

async fn update(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(input): Json<StorageDestinationInput>,
) -> AppResult<Response> {
    let row = service::update(&ctx.db, id, input.into()).await?;
    let destination = service::open(row)?;
    service::publish_updated(&ctx).await;
    audit(
        &ctx,
        &headers,
        AuditAction::Update,
        (destination.row.id, &destination.row.name),
        format!("Destino '{}' atualizado", destination.row.name),
    )
    .await;
    Ok(format::json(StorageDestinationDetail::from(&destination))?)
}

async fn destroy(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> AppResult<Response> {
    let row = service::delete(&ctx.db, id).await?;
    service::publish_updated(&ctx).await;
    audit(
        &ctx,
        &headers,
        AuditAction::Delete,
        (row.id, &row.name),
        format!(
            "Destino '{}' removido (os arquivos nele foram mantidos)",
            row.name
        ),
    )
    .await;
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn test_draft(
    State(ctx): State<AppContext>,
    Json(input): Json<StorageTestInput>,
) -> AppResult<Response> {
    let outcome = service::test_draft(&ctx.db, input.id, input.provider, input.config).await?;
    Ok(format::json(StorageTestResponse::from(outcome))?)
}

async fn test_saved(State(ctx): State<AppContext>, Path(id): Path<i64>) -> AppResult<Response> {
    let outcome = service::test_saved(&ctx.db, id).await?;
    Ok(format::json(StorageTestResponse::from(outcome))?)
}

async fn browse(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
    Query(query): Query<StorageBrowseQuery>,
) -> AppResult<Response> {
    let destination = service::load(&ctx.db, id).await?;
    let path = normalize_path(&query.path);
    let page = destination
        .explorer()?
        .list_objects(&path, &query.options())
        .await?;
    Ok(format::json(StorageBrowseResponse::new(path, page))?)
}

async fn download(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Query(query): Query<StorageObjectQuery>,
) -> AppResult<Response> {
    let destination = service::load(&ctx.db, id).await?;
    let key = normalize_path(&query.key);
    let explorer = destination.explorer()?;
    // O tamanho vai no cabeçalho para o navegador recusar um download cortado
    // no meio. Sem ele (credencial que não consulta metadados), só baixa.
    let size = explorer.object_metadata(&key).await.map(|meta| meta.size);
    if let Err(error @ StorageError::NotFound(_)) = size {
        return Err(error.into());
    }
    let reader = explorer.read_object(&key).await?;
    audit(
        &ctx,
        &headers,
        AuditAction::Execute,
        (destination.row.id, &destination.row.name),
        format!(
            "Arquivo '{key}' baixado do destino '{}'",
            destination.row.name
        ),
    )
    .await;

    let mut response = Response::builder()
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::CONTENT_DISPOSITION, attachment(&leaf_name(&key)));
    if let Ok(size) = size {
        response = response.header(header::CONTENT_LENGTH, size);
    }
    response
        .body(Body::from_stream(ReaderStream::new(reader)))
        .map_err(|error| AppError::Internal(error.into()))
}

/// `Content-Disposition` de um nome qualquer (RFC 6266): o nome em UTF-8 vai
/// codificado em `filename*`, e `filename` leva a versão ASCII para quem não o
/// entende. Um caractere de controle no nome não derruba a resposta.
fn attachment(name: &str) -> String {
    let ascii: String = name
        .chars()
        .map(|c| match c {
            '"' | '\\' => '_',
            c if c.is_ascii_graphic() || c == ' ' => c,
            _ => '_',
        })
        .collect();
    let encoded: String = name
        .bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'.' | b'-' | b'_' => {
                char::from(byte).to_string()
            }
            _ => format!("%{byte:02X}"),
        })
        .collect();
    format!("attachment; filename=\"{ascii}\"; filename*=UTF-8''{encoded}")
}

async fn delete_object(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Query(query): Query<StorageObjectQuery>,
) -> AppResult<Response> {
    let destination = service::load(&ctx.db, id).await?;
    let key = assert_deletable(&query.key)?;
    destination
        .explorer()?
        .delete_object(&key, query.directory)
        .await?;
    audit(
        &ctx,
        &headers,
        AuditAction::Delete,
        (destination.row.id, &destination.row.name),
        format!(
            "{} '{key}' excluído do destino '{}'",
            if query.directory { "Pasta" } else { "Arquivo" },
            destination.row.name
        ),
    )
    .await;
    Ok(StatusCode::NO_CONTENT.into_response())
}

pub fn routes() -> Routes {
    Routes::new()
        .prefix("/storages")
        .add("/", get(index).post(store))
        .add("/meta", get(meta))
        .add("/test", post(test_draft))
        .add("/{id}", get(show).put(update).delete(destroy))
        .add("/{id}/test", post(test_saved))
        .add("/{id}/browse", get(browse))
        .add("/{id}/download", get(download))
        .add("/{id}/objects", delete(delete_object))
}

#[cfg(test)]
mod tests {
    use super::attachment;

    #[test]
    fn o_nome_do_anexo_sobrevive_a_acento_aspas_e_controle() {
        assert_eq!(
            attachment("cópia \"1\"\n.gz"),
            "attachment; filename=\"c_pia _1__.gz\"; filename*=UTF-8''c%C3%B3pia%20%221%22%0A.gz"
        );
    }
}
