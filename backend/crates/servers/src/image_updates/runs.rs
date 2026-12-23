//! Persistência, reivindicação atômica e histórico de `image_update_runs` e
//! leitura de `image_update_checks` (ADR 030).

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use sea_orm::{
    sea_query::Expr, ActiveModelTrait, ColumnTrait, ConnectionTrait, EntityTrait, PaginatorTrait,
    QueryFilter, QueryOrder, QuerySelect, Set, TransactionSession, TransactionTrait,
};

use netmonitor_core::{
    models::{image_update_checks, image_update_runs},
    shared::{
        errors::{AppError, AppResult},
        pagination::{normalize_limit, normalize_page},
        transaction::begin_write,
    },
};

use super::{
    check_is_actionable,
    plan::{self, AutomaticRequest},
    reference::is_valid_digest,
    RunStatus, RunTrigger,
};
use crate::{docker::transfers::repository::HeldContainers, dtos::image_updates::ApplySelection};

/// Limite de linhas guardadas no log de uma execução.
pub const MAX_LOG_LINES: usize = 200;
/// Quantas execuções de um container pesam na decisão de um pedido automático.
const RECENT_RUNS: u64 = 50;

/// Dados para inserir uma linha em `image_update_runs`.
#[derive(Debug, Clone)]
pub struct NewRun {
    pub probe_id: i64,
    pub container_name: String,
    pub project: Option<String>,
    pub image: String,
    pub trigger: RunTrigger,
    pub status: RunStatus,
    pub batch_id: Option<String>,
    pub position: i32,
    pub from_image_id: Option<String>,
    pub from_digest: Option<String>,
    pub expected_digest: Option<String>,
    pub revert_to: Option<String>,
    pub requested_by: Option<String>,
    pub github_repository: Option<String>,
    pub github_ref: Option<String>,
    pub commit_sha: Option<String>,
    pub not_before: Option<DateTime<Utc>>,
}

/// Resultado final gravado ao encerrar uma execução.
#[derive(Debug, Clone)]
pub struct RunOutcome {
    pub status: RunStatus,
    pub to_image_id: Option<String>,
    pub to_digest: Option<String>,
    pub error: Option<String>,
    pub log: Option<String>,
    pub finished_at: DateTime<Utc>,
}

/// Mantém apenas as últimas [`MAX_LOG_LINES`] linhas do log.
#[must_use]
pub fn tail_log(raw: &str) -> String {
    let lines: Vec<&str> = raw.lines().collect();
    if lines.len() <= MAX_LOG_LINES {
        raw.to_string()
    } else {
        lines[lines.len() - MAX_LOG_LINES..].join("\n")
    }
}

/// Insere um ou mais runs atomicamente (dentro de `begin_write`).
///
/// # Errors
///
/// Banco.
pub async fn create<C: ConnectionTrait + TransactionTrait>(
    db: &C,
    items: &[NewRun],
) -> AppResult<Vec<image_update_runs::Model>> {
    if items.is_empty() {
        return Ok(Vec::new());
    }
    let txn = begin_write(db).await?;
    let mut created = Vec::with_capacity(items.len());
    for item in items {
        created.push(insert(&txn, item).await?);
    }
    txn.commit().await?;
    Ok(created)
}

async fn insert<C: ConnectionTrait>(db: &C, item: &NewRun) -> AppResult<image_update_runs::Model> {
    Ok(image_update_runs::ActiveModel {
        probe_id: Set(item.probe_id),
        container_name: Set(item.container_name.clone()),
        project: Set(item.project.clone()),
        image: Set(item.image.clone()),
        trigger: Set(item.trigger.as_str().to_string()),
        status: Set(item.status.as_str().to_string()),
        batch_id: Set(item.batch_id.clone()),
        position: Set(item.position),
        from_image_id: Set(item.from_image_id.clone()),
        to_image_id: Set(None),
        from_digest: Set(item.from_digest.clone()),
        to_digest: Set(None),
        expected_digest: Set(item.expected_digest.clone()),
        revert_to: Set(item.revert_to.clone()),
        requested_by: Set(item.requested_by.clone()),
        github_repository: Set(item.github_repository.clone()),
        github_ref: Set(item.github_ref.clone()),
        commit_sha: Set(item.commit_sha.clone()),
        operation_id: Set(None),
        not_before: Set(item.not_before.map(Into::into)),
        approved_by: Set(None),
        error: Set(None),
        log: Set(None),
        started_at: Set(None),
        finished_at: Set(None),
        ..Default::default()
    }
    .insert(db)
    .await?)
}

/// O que saiu de um pedido automático.
#[derive(Debug, Default)]
pub struct AutomaticRuns {
    pub created: Vec<image_update_runs::Model>,
    /// Por que cada container ficou de fora.
    pub skipped: Vec<&'static str>,
}

/// Cria os runs de um pedido que chegou de fora (CI, registry próprio). Na
/// mesma transação, as que esperavam por uma versão mais antiga viram
/// `superseded`: nunca há duas na fila nem um instante sem nenhuma.
///
/// # Errors
///
/// Banco.
pub async fn create_automatic<C: ConnectionTrait + TransactionTrait>(
    db: &C,
    items: &[NewRun],
    now: DateTime<Utc>,
) -> AppResult<AutomaticRuns> {
    let mut out = AutomaticRuns::default();
    let txn = begin_write(db).await?;
    let probe_ids: Vec<i64> = items.iter().map(|item| item.probe_id).collect();
    lock_checks(&txn, &probe_ids).await?;
    for item in items {
        let recent = image_update_runs::Entity::find()
            .filter(image_update_runs::Column::ProbeId.eq(item.probe_id))
            .filter(image_update_runs::Column::ContainerName.eq(&item.container_name))
            .order_by_desc(image_update_runs::Column::Id)
            .limit(RECENT_RUNS)
            .all(&txn)
            .await?;
        match plan::automatic_request(&recent, item.expected_digest.as_deref()) {
            AutomaticRequest::Skip(reason) => out.skipped.push(reason),
            AutomaticRequest::Create { superseded } => {
                for id in superseded {
                    transition(
                        &txn,
                        id,
                        &PENDING,
                        RunStatus::Superseded,
                        StatusChange {
                            error: Some("Substituída por uma versão mais nova".into()),
                            finished_at: Some(now),
                            ..StatusChange::default()
                        },
                    )
                    .await?;
                }
                out.created.push(insert(&txn, item).await?);
            }
        }
    }
    txn.commit().await?;
    Ok(out)
}

/// Trava as verificações destes servidores até o fim da transação. Quem mexe em
/// mais de uma linha de `image_update_checks` começa por aqui: a ordem única
/// (por id) impede que duas transações esperem uma pela outra.
///
/// # Errors
///
/// Banco.
pub(super) async fn lock_checks<C: ConnectionTrait>(
    db: &C,
    probe_ids: &[i64],
) -> AppResult<Vec<image_update_checks::Model>> {
    Ok(image_update_checks::Entity::find()
        .filter(image_update_checks::Column::ProbeId.is_in(probe_ids.iter().copied()))
        .order_by_asc(image_update_checks::Column::Id)
        .lock_exclusive()
        .all(db)
        .await?)
}

/// Trava a verificação de um container até o fim da transação: dois pedidos ao
/// mesmo tempo para ele entram em fila.
async fn lock_container<C: ConnectionTrait>(
    db: &C,
    probe_id: i64,
    container_name: &str,
) -> AppResult<()> {
    image_update_checks::Entity::find()
        .filter(image_update_checks::Column::ProbeId.eq(probe_id))
        .filter(image_update_checks::Column::ContainerName.eq(container_name))
        .lock_exclusive()
        .one(db)
        .await?;
    Ok(())
}

/// Reivindicação atômica: move `queued` → `running` e devolve o registro se
/// este processo ganhou a corrida (`None` se outro processo já reivindicou, o
/// status mudou ou outra execução ainda recria o mesmo container — ela fica na
/// fila para o próximo ciclo).
///
/// # Errors
///
/// Banco.
pub async fn claim<C: ConnectionTrait + TransactionTrait>(
    db: &C,
    id: i64,
    now: DateTime<Utc>,
) -> AppResult<Option<image_update_runs::Model>> {
    let txn = begin_write(db).await?;
    let Some(run) = image_update_runs::Entity::find_by_id(id).one(&txn).await? else {
        txn.commit().await?;
        return Ok(None);
    };
    lock_container(&txn, run.probe_id, &run.container_name).await?;
    let recreating = image_update_runs::Entity::find()
        .filter(image_update_runs::Column::ProbeId.eq(run.probe_id))
        .filter(image_update_runs::Column::ContainerName.eq(&run.container_name))
        .filter(image_update_runs::Column::Status.eq(RunStatus::Running.as_str()))
        .count(&txn)
        .await?;
    if recreating > 0 {
        txn.commit().await?;
        return Ok(None);
    }
    let res = image_update_runs::Entity::update_many()
        .col_expr(
            image_update_runs::Column::Status,
            Expr::value(RunStatus::Running.as_str()),
        )
        .col_expr(
            image_update_runs::Column::StartedAt,
            Expr::value(Some(now.fixed_offset())),
        )
        .col_expr(
            image_update_runs::Column::UpdatedAt,
            Expr::value(now.fixed_offset()),
        )
        .filter(image_update_runs::Column::Id.eq(id))
        .filter(image_update_runs::Column::Status.eq(RunStatus::Queued.as_str()))
        .exec(&txn)
        .await?;
    if res.rows_affected == 0 {
        txn.commit().await?;
        return Ok(None);
    }
    let row = image_update_runs::Entity::find_by_id(id).one(&txn).await?;
    txn.commit().await?;
    Ok(row)
}

/// Vincula o `operation_id` do `docker:operation` a uma execução em curso.
///
/// # Errors
///
/// `404`; banco.
pub async fn set_operation_id<C: ConnectionTrait + TransactionTrait>(
    db: &C,
    id: i64,
    operation_id: &str,
) -> AppResult<image_update_runs::Model> {
    let txn = begin_write(db).await?;
    let row = find(&txn, id).await?;
    let mut active: image_update_runs::ActiveModel = row.into();
    active.operation_id = Set(Some(operation_id.to_string()));
    let updated = active.update(&txn).await?;
    txn.commit().await?;
    Ok(updated)
}

/// Finaliza uma execução gravando status, imagem/digest novos, erro e log
/// (limitado às últimas [`MAX_LOG_LINES`] linhas).
///
/// # Errors
///
/// `404`; banco.
pub async fn finish<C: ConnectionTrait + TransactionTrait>(
    db: &C,
    id: i64,
    outcome: &RunOutcome,
) -> AppResult<image_update_runs::Model> {
    let txn = begin_write(db).await?;
    let row = find(&txn, id).await?;
    let mut active: image_update_runs::ActiveModel = row.into();
    active.status = Set(outcome.status.as_str().to_string());
    if outcome.to_image_id.is_some() {
        active.to_image_id = Set(outcome.to_image_id.clone());
    }
    if outcome.to_digest.is_some() {
        active.to_digest = Set(outcome.to_digest.clone());
    }
    active.error = Set(outcome.error.clone());
    active.log = Set(outcome.log.as_deref().map(tail_log));
    active.finished_at = Set(Some(outcome.finished_at.into()));
    let updated = active.update(&txn).await?;
    txn.commit().await?;
    Ok(updated)
}

/// Estados de quem ainda não começou.
pub const PENDING: [RunStatus; 3] = [
    RunStatus::Queued,
    RunStatus::AwaitingApproval,
    RunStatus::Scheduled,
];

/// O que uma mudança de estado grava além do estado.
#[derive(Debug, Default)]
pub struct StatusChange {
    pub not_before: Option<DateTime<Utc>>,
    /// `None` mantém o erro gravado.
    pub error: Option<String>,
    /// `None` mantém o fim gravado.
    pub finished_at: Option<DateTime<Utc>>,
    /// `None` mantém quem aprovou.
    pub approved_by: Option<String>,
}

/// Muda o estado se ele ainda é um de `from`. `false` quando outro caminho (o
/// operador que cancelou, outro processo) mudou antes.
///
/// # Errors
///
/// Banco.
pub async fn transition<C: ConnectionTrait>(
    db: &C,
    id: i64,
    from: &[RunStatus],
    to: RunStatus,
    change: StatusChange,
) -> AppResult<bool> {
    let mut update = image_update_runs::Entity::update_many()
        .col_expr(image_update_runs::Column::Status, Expr::value(to.as_str()))
        .col_expr(
            image_update_runs::Column::NotBefore,
            Expr::value(change.not_before),
        )
        .col_expr(
            image_update_runs::Column::UpdatedAt,
            Expr::value(Utc::now()),
        )
        .filter(image_update_runs::Column::Id.eq(id))
        .filter(image_update_runs::Column::Status.is_in(from.iter().map(|s| s.as_str())));
    if let Some(error) = change.error {
        update = update.col_expr(image_update_runs::Column::Error, Expr::value(Some(error)));
    }
    if let Some(finished_at) = change.finished_at {
        update = update.col_expr(
            image_update_runs::Column::FinishedAt,
            Expr::value(Some(finished_at)),
        );
    }
    if let Some(approved_by) = change.approved_by {
        update = update.col_expr(
            image_update_runs::Column::ApprovedBy,
            Expr::value(Some(approved_by)),
        );
    }
    Ok(update.exec(db).await?.rows_affected == 1)
}

/// O sinal de vida de uma execução: quem a executa grava de tempos em tempos,
/// e a recuperação só encerra as que pararam de gravar.
///
/// # Errors
///
/// Banco.
pub async fn touch<C: ConnectionTrait>(db: &C, id: i64) -> AppResult<()> {
    image_update_runs::Entity::update_many()
        .col_expr(
            image_update_runs::Column::UpdatedAt,
            Expr::value(Utc::now()),
        )
        .filter(image_update_runs::Column::Id.eq(id))
        .filter(image_update_runs::Column::Status.eq(RunStatus::Running.as_str()))
        .exec(db)
        .await?;
    Ok(())
}

/// Encerra como falha as execuções sem sinal de vida desde `before` e as
/// devolve, já encerradas.
///
/// # Errors
///
/// Banco.
pub async fn fail_stale<C: ConnectionTrait>(
    db: &C,
    before: DateTime<Utc>,
    reason: &str,
    now: DateTime<Utc>,
) -> AppResult<Vec<image_update_runs::Model>> {
    let stale = image_update_runs::Entity::find()
        .filter(image_update_runs::Column::Status.eq(RunStatus::Running.as_str()))
        .filter(image_update_runs::Column::UpdatedAt.lt(before))
        .all(db)
        .await?;
    let mut ended = Vec::new();
    for run in stale {
        // O sinal pode ter voltado entre a leitura e a escrita.
        let result = image_update_runs::Entity::update_many()
            .col_expr(
                image_update_runs::Column::Status,
                Expr::value(RunStatus::Failed.as_str()),
            )
            .col_expr(image_update_runs::Column::Error, Expr::value(Some(reason)))
            .col_expr(
                image_update_runs::Column::FinishedAt,
                Expr::value(Some(now)),
            )
            .filter(image_update_runs::Column::Id.eq(run.id))
            .filter(image_update_runs::Column::Status.eq(RunStatus::Running.as_str()))
            .filter(image_update_runs::Column::UpdatedAt.lt(before))
            .exec(db)
            .await?;
        if result.rows_affected == 1 {
            ended.push(find(db, run.id).await?);
        }
    }
    Ok(ended)
}

/// Busca uma execução por id.
///
/// # Errors
///
/// `404`.
pub async fn find<C: ConnectionTrait>(db: &C, id: i64) -> AppResult<image_update_runs::Model> {
    image_update_runs::Entity::find_by_id(id)
        .one(db)
        .await?
        .ok_or_else(|| AppError::not_found("Execução de atualização não encontrada"))
}

async fn find_on_probe<C: ConnectionTrait>(
    db: &C,
    probe_id: i64,
    id: i64,
) -> AppResult<image_update_runs::Model> {
    image_update_runs::Entity::find_by_id(id)
        .filter(image_update_runs::Column::ProbeId.eq(probe_id))
        .one(db)
        .await?
        .ok_or_else(|| AppError::not_found("Execução de atualização não encontrada neste servidor"))
}

/// Aprova um run em `awaiting_approval` (passa para `queued`).
///
/// # Errors
///
/// `404`; `409` se não estiver aguardando aprovação.
pub async fn approve<C: ConnectionTrait + TransactionTrait>(
    db: &C,
    probe_id: i64,
    id: i64,
    approver: &str,
) -> AppResult<image_update_runs::Model> {
    let change = StatusChange {
        approved_by: Some(approver.to_string()),
        ..StatusChange::default()
    };
    decide(
        db,
        (probe_id, id),
        &[RunStatus::AwaitingApproval],
        RunStatus::Queued,
        change,
        "Esta atualização não está aguardando aprovação",
    )
    .await
}

/// A decisão do operador sobre uma execução: só vale se o estado ainda é um de
/// `from` na hora de gravar. Lida antes e gravada depois, ela atropelaria a
/// execução que o despachante acabou de começar.
async fn decide<C: ConnectionTrait + TransactionTrait>(
    db: &C,
    (probe_id, id): (i64, i64),
    from: &[RunStatus],
    to: RunStatus,
    change: StatusChange,
    refusal: &str,
) -> AppResult<image_update_runs::Model> {
    let txn = begin_write(db).await?;
    find_on_probe(&txn, probe_id, id).await?;
    if !transition(&txn, id, from, to, change).await? {
        return Err(AppError::conflict(refusal));
    }
    let updated = find(&txn, id).await?;
    txn.commit().await?;
    Ok(updated)
}

/// Rejeita um run em `awaiting_approval` (passa para `cancelled`).
///
/// # Errors
///
/// `404`; `409` se não estiver aguardando aprovação.
pub async fn reject<C: ConnectionTrait + TransactionTrait>(
    db: &C,
    probe_id: i64,
    id: i64,
    actor: &str,
    now: DateTime<Utc>,
) -> AppResult<image_update_runs::Model> {
    let change = StatusChange {
        error: Some(format!("Rejeitada por {actor}")),
        finished_at: Some(now),
        ..StatusChange::default()
    };
    decide(
        db,
        (probe_id, id),
        &[RunStatus::AwaitingApproval],
        RunStatus::Cancelled,
        change,
        "Esta atualização não está aguardando aprovação",
    )
    .await
}

/// Cancela um run ainda não iniciado (`queued`, `awaiting_approval` ou
/// `scheduled`).
///
/// # Errors
///
/// `404`; `409` se já estiver em execução ou encerrado.
pub async fn cancel<C: ConnectionTrait + TransactionTrait>(
    db: &C,
    probe_id: i64,
    id: i64,
    reason: Option<&str>,
    now: DateTime<Utc>,
) -> AppResult<image_update_runs::Model> {
    let change = StatusChange {
        error: reason.map(ToString::to_string),
        finished_at: Some(now),
        ..StatusChange::default()
    };
    decide(
        db,
        (probe_id, id),
        &PENDING,
        RunStatus::Cancelled,
        change,
        "Só é possível cancelar atualizações que ainda não iniciaram",
    )
    .await
}

/// Cria um run `revert` apontando para o `from_image_id` de um run bem-sucedido.
///
/// # Errors
///
/// `404`; `Validation` se o run não tiver `from_image_id` válido ou não tiver
/// terminado em `succeeded`.
pub async fn create_revert<C: ConnectionTrait + TransactionTrait>(
    db: &C,
    probe_id: i64,
    run_id: i64,
    actor: &str,
) -> AppResult<image_update_runs::Model> {
    let original = find_on_probe(db, probe_id, run_id).await?;
    if original.status != RunStatus::Succeeded.as_str() {
        return Err(AppError::validation(
            "Só é possível reverter uma atualização concluída com sucesso",
        ));
    }
    let revert_to = original
        .from_image_id
        .as_deref()
        .map(str::trim)
        .filter(|id| is_valid_digest(id))
        .ok_or_else(|| {
            AppError::validation("A versão anterior desta atualização não está registrada")
        })?
        .to_string();
    let mut created = create(
        db,
        &[NewRun {
            probe_id,
            container_name: original.container_name,
            project: original.project,
            image: original.image,
            trigger: RunTrigger::Revert,
            status: RunStatus::Queued,
            batch_id: None,
            position: 0,
            from_image_id: original.to_image_id,
            from_digest: original.to_digest,
            expected_digest: None,
            revert_to: Some(revert_to),
            requested_by: Some(actor.to_string()),
            github_repository: None,
            github_ref: None,
            commit_sha: None,
            not_before: None,
        }],
    )
    .await?;
    created
        .pop()
        .ok_or_else(|| AppError::Internal(anyhow::anyhow!("create_revert vazio")))
}

/// Monta e grava os runs manuais de `POST /api/docker/{host}/updates/apply`.
///
/// Só entra container com versão nova ([`super::CheckStatus::is_actionable`]),
/// fora de uma migração ativa e sem outra atualização na fila (dois cliques):
/// `Containers(names)` recusa os demais; `Project` e `All` os ignoram.
///
/// # Errors
///
/// `Validation` quando nenhum container elegível casa com a seleção; banco.
pub async fn enqueue_manual<C: ConnectionTrait + TransactionTrait>(
    db: &C,
    probe_id: i64,
    selection: &ApplySelection,
    actor: &str,
) -> AppResult<(Option<String>, Vec<image_update_runs::Model>)> {
    let txn = begin_write(db).await?;
    let checks = lock_checks(&txn, &[probe_id]).await?;
    let held = HeldContainers::load(&txn).await?;
    let started: HashSet<String> = active_for_probes(&txn, &[probe_id])
        .await?
        .into_iter()
        .filter(|run| {
            matches!(
                RunStatus::parse(&run.status),
                Ok(RunStatus::Queued | RunStatus::Running)
            )
        })
        .map(|run| run.container_name)
        .collect();
    let refusal = |check: &image_update_checks::Model| {
        if started.contains(&check.container_name) {
            return Some(AppError::conflict(format!(
                "O container '{}' já está sendo atualizado",
                check.container_name
            )));
        }
        held.refuse(probe_id, &check.container_name, check.project.as_deref())
            .err()
    };
    let selected: Vec<image_update_checks::Model> = match selection {
        ApplySelection::Containers(names) => {
            let mut out = Vec::new();
            for name in names {
                let check = checks
                    .iter()
                    .find(|c| c.container_name == *name)
                    .ok_or_else(|| {
                        AppError::not_found(format!(
                            "Container '{name}' não encontrado na verificação deste servidor"
                        ))
                    })?;
                if !check_is_actionable(check) {
                    return Err(AppError::validation(format!(
                        "Container '{name}' não pode ser atualizado (status: {})",
                        check.status
                    )));
                }
                if let Some(refusal) = refusal(check) {
                    return Err(refusal);
                }
                out.push(check.clone());
            }
            out
        }
        ApplySelection::Project(_) | ApplySelection::All => {
            let mut skipped = None;
            let mut out = Vec::new();
            for check in checks.into_iter().filter(|check| {
                check_is_actionable(check)
                    && match selection {
                        ApplySelection::Project(project) => {
                            check.project.as_deref() == Some(project.as_str())
                        }
                        _ => true,
                    }
            }) {
                match refusal(&check) {
                    Some(reason) => skipped = skipped.or(Some(reason)),
                    None => out.push(check),
                }
            }
            // Há versão nova, e o que impede tem nome.
            if let (true, Some(reason)) = (out.is_empty(), skipped) {
                return Err(reason);
            }
            out
        }
    };
    if selected.is_empty() {
        return Err(AppError::validation(
            "Nenhum container com atualização disponível para aplicar",
        ));
    }
    let selected = plan::order_checks(selected);
    let batch_id = (selected.len() > 1).then(|| uuid::Uuid::new_v4().to_string());
    let new_runs: Vec<NewRun> = selected
        .into_iter()
        .enumerate()
        .map(|(idx, check)| NewRun {
            probe_id,
            container_name: check.container_name,
            project: check.project,
            image: check.image,
            trigger: RunTrigger::Manual,
            status: RunStatus::Queued,
            batch_id: batch_id.clone(),
            position: i32::try_from(idx).unwrap_or(i32::MAX),
            from_image_id: Some(check.local_image_id),
            from_digest: check.local_digest,
            expected_digest: check.remote_digest,
            revert_to: None,
            requested_by: Some(actor.to_string()),
            github_repository: None,
            github_ref: None,
            commit_sha: None,
            not_before: None,
        })
        .collect();
    let mut created = Vec::with_capacity(new_runs.len());
    for item in &new_runs {
        created.push(insert(&txn, item).await?);
    }
    txn.commit().await?;
    Ok((batch_id, created))
}

/// Todos os runs de um lote, em ordem de execução (`position`, `id`).
///
/// # Errors
///
/// Banco.
pub async fn batch_runs<C: ConnectionTrait>(
    db: &C,
    batch_id: &str,
) -> AppResult<Vec<image_update_runs::Model>> {
    Ok(image_update_runs::Entity::find()
        .filter(image_update_runs::Column::BatchId.eq(batch_id))
        .order_by_asc(image_update_runs::Column::Position)
        .order_by_asc(image_update_runs::Column::Id)
        .all(db)
        .await?)
}

/// Todos os runs vivos em todos os servidores (para o despachante).
///
/// # Errors
///
/// Banco.
pub async fn live_all<C: ConnectionTrait>(db: &C) -> AppResult<Vec<image_update_runs::Model>> {
    Ok(image_update_runs::Entity::find()
        .filter(image_update_runs::Column::Status.is_in(RunStatus::LIVE.map(RunStatus::as_str)))
        .order_by_asc(image_update_runs::Column::Position)
        .order_by_asc(image_update_runs::Column::Id)
        .all(db)
        .await?)
}

/// Runs vivos de um conjunto de servidores.
///
/// # Errors
///
/// Banco.
pub async fn active_for_probes<C: ConnectionTrait>(
    db: &C,
    probe_ids: &[i64],
) -> AppResult<Vec<image_update_runs::Model>> {
    if probe_ids.is_empty() {
        return Ok(Vec::new());
    }
    Ok(image_update_runs::Entity::find()
        .filter(image_update_runs::Column::ProbeId.is_in(probe_ids.iter().copied()))
        .filter(image_update_runs::Column::Status.is_in(RunStatus::LIVE.map(RunStatus::as_str)))
        .order_by_asc(image_update_runs::Column::Position)
        .order_by_asc(image_update_runs::Column::Id)
        .all(db)
        .await?)
}

/// Histórico paginado de atualizações, mais recente primeiro.
///
/// # Errors
///
/// Banco.
pub async fn history<C: ConnectionTrait>(
    db: &C,
    probe_id: Option<i64>,
    container: Option<&str>,
    page: Option<u64>,
    per_page: Option<u64>,
) -> AppResult<(Vec<image_update_runs::Model>, u64)> {
    let mut query = image_update_runs::Entity::find().order_by_desc(image_update_runs::Column::Id);
    if let Some(probe_id) = probe_id {
        query = query.filter(image_update_runs::Column::ProbeId.eq(probe_id));
    }
    if let Some(container) = container.map(str::trim).filter(|c| !c.is_empty()) {
        query = query.filter(image_update_runs::Column::ContainerName.eq(container));
    }
    let paginator = query.paginate(db, normalize_limit(per_page));
    let total = paginator.num_items().await?;
    let rows = paginator.fetch_page(normalize_page(page) - 1).await?;
    Ok((rows, total))
}

/// Mapa `(probe_id, container_name) → from_image_id` do último run concluído
/// com sucesso (para oferecer "Voltar à versão anterior").
///
/// # Errors
///
/// Banco.
pub async fn latest_previous_images<C: ConnectionTrait>(
    db: &C,
    probe_ids: &[i64],
) -> AppResult<HashMap<(i64, String), String>> {
    if probe_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows = image_update_runs::Entity::find()
        .filter(image_update_runs::Column::ProbeId.is_in(probe_ids.iter().copied()))
        .filter(image_update_runs::Column::Status.eq(RunStatus::Succeeded.as_str()))
        .filter(image_update_runs::Column::FromImageId.is_not_null())
        .order_by_desc(image_update_runs::Column::Id)
        .all(db)
        .await?;
    let mut out = HashMap::new();
    for row in rows {
        if let Some(from_id) = row.from_image_id {
            if !from_id.trim().is_empty() {
                out.entry((row.probe_id, row.container_name))
                    .or_insert(from_id);
            }
        }
    }
    Ok(out)
}

/// Checks gravados de um servidor.
///
/// # Errors
///
/// Banco.
pub async fn checks_for_probe<C: ConnectionTrait>(
    db: &C,
    probe_id: i64,
) -> AppResult<Vec<image_update_checks::Model>> {
    Ok(image_update_checks::Entity::find()
        .filter(image_update_checks::Column::ProbeId.eq(probe_id))
        .order_by_asc(image_update_checks::Column::Project)
        .order_by_asc(image_update_checks::Column::ContainerName)
        .all(db)
        .await?)
}

/// Checks gravados de um conjunto de servidores.
///
/// # Errors
///
/// Banco.
pub async fn checks_for_probes<C: ConnectionTrait>(
    db: &C,
    probe_ids: &[i64],
) -> AppResult<Vec<image_update_checks::Model>> {
    if probe_ids.is_empty() {
        return Ok(Vec::new());
    }
    Ok(image_update_checks::Entity::find()
        .filter(image_update_checks::Column::ProbeId.is_in(probe_ids.iter().copied()))
        .order_by_asc(image_update_checks::Column::Project)
        .order_by_asc(image_update_checks::Column::ContainerName)
        .all(db)
        .await?)
}

/// Checks em todos os servidores cuja imagem canônica bate (para o hook do CI
/// e push no registry próprio).
///
/// # Errors
///
/// Banco.
pub async fn checks_by_canonical<C: ConnectionTrait>(
    db: &C,
    canonical: &str,
) -> AppResult<Vec<image_update_checks::Model>> {
    Ok(image_update_checks::Entity::find()
        .filter(image_update_checks::Column::ImageCanonical.eq(canonical))
        .order_by_asc(image_update_checks::Column::ProbeId)
        .order_by_asc(image_update_checks::Column::ContainerName)
        .all(db)
        .await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tail_log_mantem_as_duzentas_ultimas_linhas() {
        let many: Vec<String> = (1..=250).map(|i| format!("linha {i}")).collect();
        let trimmed = tail_log(&many.join("\n"));
        let lines: Vec<&str> = trimmed.lines().collect();
        assert_eq!(lines.len(), MAX_LOG_LINES);
        assert_eq!(lines[0], "linha 51");
        assert_eq!(lines[199], "linha 250");
    }
}
