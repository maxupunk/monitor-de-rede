//! Migrações de container e de projeto entre servidores (ADR 026):
//! `/api/docker/transfers`.
//!
//! Ver é de quem tem a área Servidores; conferir, começar e decidir são do
//! administrador dela, como toda mutação Docker; o compose e o `.env`
//! gravados (`/files`) também (`users::request_is_allowed`). O andamento
//! chega pelo SSE (`docker:transfer`, `docker:transfer-log`).

use axum::{
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
};
use loco_rs::prelude::*;

use netmonitor_core::{
    audit::{authenticated_user, AuditAction, ResourceType},
    shared::{
        errors::{AppError, AppResult},
        pagination::{normalize_limit, normalize_page},
    },
};

use crate::{
    docker::transfers::{
        cancel, followers, repository,
        runner::{self, Decision, PlanRequest, StartOptions},
        TransferKind, TransferMode, TransferStatus, DEFAULT_RETAIN_DAYS,
    },
    dtos::docker_transfers::{
        DockerTransferPageQuery, DockerTransferPlanInput, DockerTransferRemoveInput,
        DockerTransferRetireInput, DockerTransferRiskInput, DockerTransferStartInput,
    },
    views::docker_transfers::{DockerTransferFilesView, DockerTransferLogView, DockerTransferView},
};

fn plan_request(input: &DockerTransferPlanInput) -> AppResult<PlanRequest> {
    let source_ref = input.source_ref.trim();
    if source_ref.is_empty() || source_ref.len() > 255 || source_ref.chars().any(char::is_control) {
        return Err(AppError::validation(match input.kind {
            TransferKind::Project => "Projeto de origem inválido",
            TransferKind::Container => "Container de origem inválido",
        }));
    }
    Ok(PlanRequest {
        kind: input.kind,
        mode: input.mode,
        source_host: input.source_host.parse()?,
        source_ref: source_ref.to_string(),
        target_host: input.target_host.parse()?,
        target_project: input
            .target_project
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(ToString::to_string),
        compose: input.compose.clone(),
        env: input.env.clone(),
        copy_method: input.copy_method,
    })
}

/// Dias de "origem guardada": `None` é até o operador limpar.
fn retention(retain_days: Option<u32>, keep_until_cleared: bool) -> Option<u32> {
    if keep_until_cleared {
        None
    } else {
        Some(retain_days.unwrap_or(DEFAULT_RETAIN_DAYS))
    }
}

async fn author(ctx: &AppContext, headers: &HeaderMap) -> Option<String> {
    authenticated_user(ctx, headers)
        .await
        .ok()
        .map(|user| user.name)
}

fn label(view: &DockerTransferView) -> String {
    format!(
        "{} ({} → {}/{})",
        view.source_ref, view.source_host_name, view.target_host_name, view.target_project
    )
}

async fn audit(ctx: &AppContext, headers: &HeaderMap, view: &DockerTransferView, what: String) {
    netmonitor_core::audit::record(
        &ctx.db,
        headers,
        AuditAction::Execute,
        ResourceType::DockerTransfer,
        (view.id, &label(view)),
        what,
    )
    .await;
}

async fn list(
    State(ctx): State<AppContext>,
    Query(query): Query<DockerTransferPageQuery>,
) -> AppResult<Response> {
    let page = repository::page(
        &ctx.db,
        normalize_page(query.page),
        normalize_limit(query.limit),
        |transfer| DockerTransferView::new(&transfer),
    )
    .await?;
    Ok(format::json(page)?)
}

async fn plan(
    State(ctx): State<AppContext>,
    Json(input): Json<DockerTransferPlanInput>,
) -> AppResult<Response> {
    let planned = runner::plan(&ctx, &plan_request(&input)?).await?;
    Ok(format::json(planned.view)?)
}

async fn start(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Json(input): Json<DockerTransferStartInput>,
) -> AppResult<Response> {
    let request = plan_request(&input.plan)?;
    let view = runner::start(
        &ctx,
        &request,
        StartOptions {
            retain_days: retention(input.retain_days, input.keep_until_cleared),
            scheduled_for: input.scheduled_for,
            user: author(&ctx, &headers).await,
        },
    )
    .await?;
    let mode = match view.mode {
        TransferMode::Move => "mover",
        TransferMode::Clone => "clonar sem parar",
    };
    let what = match &view.scheduled_for {
        Some(at) => format!("Migração agendada para {at} ({mode})"),
        None => format!("Migração iniciada ({mode})"),
    };
    audit(&ctx, &headers, &view, what).await;
    Ok((StatusCode::ACCEPTED, Json(view)).into_response())
}

async fn show(State(ctx): State<AppContext>, Path(id): Path<i64>) -> AppResult<Response> {
    let transfer = repository::find(&ctx.db, id).await?;
    Ok(format::json(DockerTransferView::new(&transfer))?)
}

async fn log(State(ctx): State<AppContext>, Path(id): Path<i64>) -> AppResult<Response> {
    let transfer = repository::find(&ctx.db, id).await?;
    Ok(format::json(DockerTransferLogView {
        id,
        log: transfer.log.unwrap_or_default(),
    })?)
}

async fn files(State(ctx): State<AppContext>, Path(id): Path<i64>) -> AppResult<Response> {
    let transfer = repository::find(&ctx.db, id).await?;
    Ok(format::json(DockerTransferFilesView {
        compose: repository::compose_of(&transfer)?,
        env: repository::env_of(&transfer)?,
    })?)
}

async fn followers_of(State(ctx): State<AppContext>, Path(id): Path<i64>) -> AppResult<Response> {
    let transfer = repository::find(&ctx.db, id).await?;
    Ok(format::json(followers::of(&ctx.db, &transfer).await?)?)
}

async fn repoint(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> AppResult<Response> {
    let transfer = repository::find(&ctx.db, id).await?;
    let status = repository::status_of(&transfer)?;
    if !matches!(
        status,
        TransferStatus::AwaitingDecision
            | TransferStatus::SourceRetired
            | TransferStatus::Completed
    ) {
        return Err(AppError::conflict(
            "Só depois do destino no ar os monitores e o deploy vão para ele",
        ));
    }
    let spec = repository::spec_of(&transfer)?;
    if spec.undoing || spec.target_gone {
        return Err(AppError::conflict(
            "Esta migração está sendo desfeita: o destino não recebe mais os monitores e o deploy",
        ));
    }
    if runner::running_here(id) {
        return Err(AppError::conflict(
            "Esta migração está executando uma ação: espere ela terminar",
        ));
    }
    let moved = followers::repoint(&ctx.db, &transfer).await?;
    let view = DockerTransferView::new(&transfer);
    audit(
        &ctx,
        &headers,
        &view,
        format!(
            "Apontados para o destino: {} monitor(es), {} alvo(s) de deploy",
            moved.monitors.len(),
            moved.deploy_targets.len()
        ),
    )
    .await;
    Ok(format::json(moved)?)
}

async fn decide(
    ctx: &AppContext,
    headers: &HeaderMap,
    id: i64,
    decision: Decision,
    confirm: Option<&str>,
    retain_days: Option<Option<u32>>,
    what: &str,
) -> AppResult<Response> {
    let view = runner::decide(
        ctx,
        id,
        decision,
        confirm,
        retain_days,
        author(ctx, headers).await,
    )
    .await?;
    audit(ctx, headers, &view, what.to_string()).await;
    Ok((StatusCode::ACCEPTED, Json(view)).into_response())
}

async fn retire_source(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(input): Json<DockerTransferRetireInput>,
) -> AppResult<Response> {
    let retain = (input.keep_until_cleared || input.retain_days.is_some())
        .then(|| retention(input.retain_days, input.keep_until_cleared));
    decide(
        &ctx,
        &headers,
        id,
        Decision::RetireSource,
        None,
        retain,
        "Origem derrubada (guardada)",
    )
    .await
}

async fn keep_both(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> AppResult<Response> {
    decide(
        &ctx,
        &headers,
        id,
        Decision::KeepBoth,
        None,
        None,
        "Origem e destino mantidos no ar",
    )
    .await
}

async fn undo(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> AppResult<Response> {
    decide(
        &ctx,
        &headers,
        id,
        Decision::Undo,
        None,
        None,
        "Migração desfeita: destino removido e origem religada",
    )
    .await
}

async fn cancel_schedule(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> AppResult<Response> {
    decide(
        &ctx,
        &headers,
        id,
        Decision::CancelSchedule,
        None,
        None,
        "Agendamento cancelado",
    )
    .await
}

/// Encerra uma migração cuja limpeza do destino não tem como terminar (o
/// servidor não volta mais).
async fn drop_cleanup(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> AppResult<Response> {
    decide(
        &ctx,
        &headers,
        id,
        Decision::DropCleanup,
        None,
        None,
        "Encerrada sem limpar o destino",
    )
    .await
}

/// "Tentar agora": sem esperar a rotina.
async fn retry_pending(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> AppResult<Response> {
    let what = "Nova tentativa pedida";
    decide(&ctx, &headers, id, Decision::RetryPending, None, None, what).await
}

/// Parte da origem sumiu: o destino fica no lugar dela.
async fn keep_target(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> AppResult<Response> {
    let what = "Ficou com o destino: parte da origem tinha sumido";
    decide(&ctx, &headers, id, Decision::KeepTarget, None, None, what).await
}

/// Religa a origem sem a certeza de que o destino parou, com o termo aceito.
async fn force_source(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(input): Json<DockerTransferRiskInput>,
) -> AppResult<Response> {
    input.accepted()?;
    let what = "Origem religada assim mesmo, com o risco aceito de as duas cópias rodarem juntas";
    decide(&ctx, &headers, id, Decision::ForceSource, None, None, what).await
}

/// Religa a origem guardada com o destino fora do ar, com o termo aceito.
async fn revive_source(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(input): Json<DockerTransferRiskInput>,
) -> AppResult<Response> {
    input.accepted()?;
    let what = "Origem religada com o destino fora do ar, com o risco aceito";
    decide(&ctx, &headers, id, Decision::ReviveSource, None, None, what).await
}

/// Cancela uma migração em andamento: para a transferência e devolve a origem.
async fn abort(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> AppResult<Response> {
    let user = author(&ctx, &headers).await;
    let (view, fresh) = cancel::request(&ctx, id, user.as_deref()).await?;
    if fresh {
        audit(
            &ctx,
            &headers,
            &view,
            "Cancelamento da migração em andamento pedido".into(),
        )
        .await;
    }
    Ok((StatusCode::ACCEPTED, Json(view)).into_response())
}

async fn remove_source(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(input): Json<DockerTransferRemoveInput>,
) -> AppResult<Response> {
    let what = if input.remove_volumes {
        "Origem removida de vez, com os volumes"
    } else {
        "Origem removida de vez (volumes mantidos)"
    };
    decide(
        &ctx,
        &headers,
        id,
        Decision::RemoveSource {
            remove_volumes: input.remove_volumes,
        },
        Some(&input.confirm),
        None,
        what,
    )
    .await
}

pub fn routes() -> Routes {
    Routes::new()
        .prefix("/docker/transfers")
        .add("/", get(list).post(start))
        .add("/plan", post(plan))
        .add("/{id}", get(show))
        .add("/{id}/log", get(log))
        .add("/{id}/files", get(files))
        .add("/{id}/followers", get(followers_of))
        .add("/{id}/repoint", post(repoint))
        .add("/{id}/retire-source", post(retire_source))
        .add("/{id}/keep-both", post(keep_both))
        .add("/{id}/undo", post(undo))
        .add("/{id}/cancel", post(cancel_schedule))
        .add("/{id}/abort", post(abort))
        .add("/{id}/drop-cleanup", post(drop_cleanup))
        .add("/{id}/retry", post(retry_pending))
        .add("/{id}/keep-target", post(keep_target))
        .add("/{id}/force-source", post(force_source))
        .add("/{id}/revive-source", post(revive_source))
        .add("/{id}/remove-source", post(remove_source))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prazo_padrao_e_ate_limpar() {
        assert_eq!(retention(None, false), Some(DEFAULT_RETAIN_DAYS));
        assert_eq!(retention(Some(30), false), Some(30));
        assert_eq!(retention(Some(30), true), None);
    }
}
