//! Backup automático dos bancos: o ciclo que dispara cada conexão vencida.
//!
//! Mesma agenda dos armazenamentos ([`BackupPolicy`]): o cadastro guarda a
//! última execução e o resultado, e é isso que diz quem vence.

use std::time::Duration;

use chrono::{DateTime, Utc};
use loco_rs::app::AppContext;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};

use super::{
    backups::{self, Trigger, STATUS_FAILED},
    jobs::{DatabaseJobKind, Job},
    notify::{self, FailureKind},
    safety, service,
};
use netmonitor_core::{
    events::EventBus,
    models::database_connections,
    shared::{backup_schedule::BackupPolicy, errors::AppResult},
};

const TICK: Duration = Duration::from_secs(60);

/// Depois do boot e do primeiro ciclo dos armazenamentos: não somar as duas
/// rajadas.
const FIRST_TICK_DELAY: Duration = Duration::from_secs(180);

/// O que a agenda compartilhada precisa saber desta conexão.
#[must_use]
pub fn policy(row: &database_connections::Model) -> BackupPolicy {
    BackupPolicy {
        enabled: row.backup_enabled && row.storage_destination_id.is_some(),
        interval_hours: row.backup_interval_hours,
        last_run_at: row.last_backup_at.map(|at| at.with_timezone(&Utc)),
        last_run_failed: row.last_backup_status.as_deref() == Some(backups::STATUS_FAILED),
    }
}

/// O ciclo, para sempre. Rotina do processo líder (ADR 024), subida pelo
/// ponto de montagem fora do ambiente de teste: a reconciliação do começo roda
/// a cada vez que este processo assume — é ele quem herda o que o líder
/// anterior deixou em `running`.
pub async fn run(ctx: AppContext) {
    match backups::recover_stuck_running(&ctx.db).await {
        Ok(0) => {}
        Ok(count) => tracing::warn!(
            count,
            "backups de banco presos em 'running' marcados como falhos no boot"
        ),
        Err(error) => tracing::warn!(
            %error,
            "falha ao reconciliar backups de banco presos em 'running'"
        ),
    }
    match safety::report_interrupted(&ctx).await {
        Ok(0) => {}
        Ok(count) => tracing::warn!(count, "substituições de banco interrompidas no meio"),
        Err(error) => {
            tracing::warn!(%error, "falha ao procurar substituições de banco interrompidas");
        }
    }
    let removed = backups::sweep_temp_files(&std::env::temp_dir(), std::time::SystemTime::now());
    if removed > 0 {
        tracing::info!(
            removed,
            "dumps temporários de um processo anterior apagados"
        );
    }
    tokio::time::sleep(FIRST_TICK_DELAY).await;
    loop {
        if let Err(error) = run_due(&ctx, Utc::now()).await {
            tracing::warn!(%error, "ciclo de backup de bancos falhou");
        }
        tokio::time::sleep(TICK).await;
    }
}

/// O que fica na conexão com backup automático cujo destino foi excluído.
const DESTINATION_REMOVED: &str = "O destino das cópias foi excluído: nenhuma cópia deste banco \
                                   está sendo feita. Escolha outro destino.";

/// O automático está ligado, mas o destino foi excluído (a FK o anula)?
///
/// A API não deixa ligar sem destino; para a agenda, a conexão parecia
/// desligada, e as cópias paravam em silêncio.
fn lost_destination(row: &database_connections::Model) -> bool {
    row.backup_enabled && row.storage_destination_id.is_none()
}

/// Grava na conexão a falha de um backup que nem começou, e avisa.
async fn record_failure(
    ctx: &AppContext,
    row: database_connections::Model,
    now: DateTime<Utc>,
    message: &str,
) {
    let (id, name) = (row.id, row.name.clone());
    let mut active: database_connections::ActiveModel = row.into();
    active.last_backup_at = Set(Some(now.into()));
    active.last_backup_status = Set(Some(STATUS_FAILED.to_string()));
    active.last_backup_error = Set(Some(message.to_string()));
    if let Err(error) = active.update(&ctx.db).await {
        tracing::warn!(connection = id, %error, "falha do backup de banco não gravada");
    }
    service::publish_updated(ctx).await;
    notify::send_failure(
        ctx,
        FailureKind::Backup,
        &name,
        id,
        None,
        Some("scheduled"),
        message,
    )
    .await;
}

/// Faz o backup de cada conexão vencida, uma de cada vez.
///
/// Conexão com backup manual em andamento fica para o próximo ciclo.
///
/// # Errors
///
/// Só a falha da consulta inicial.
pub async fn run_due(ctx: &AppContext, now: DateTime<Utc>) -> AppResult<usize> {
    let rows = database_connections::Entity::find()
        .filter(database_connections::Column::BackupEnabled.eq(true))
        .all(&ctx.db)
        .await?;
    // Uma vez só por conexão: a falha gravada é o que diz que já se avisou.
    for row in rows.iter().filter(|row| {
        lost_destination(row) && row.last_backup_error.as_deref() != Some(DESTINATION_REMOVED)
    }) {
        record_failure(ctx, row.clone(), now, DESTINATION_REMOVED).await;
    }
    let started = std::time::Instant::now();
    let mut ran = 0;
    for row in rows.into_iter().filter(|row| policy(row).is_due(now)) {
        let id = row.id;
        let Ok(_guard) = backups::acquire_exclusive(DatabaseJobKind::Backup, id) else {
            continue;
        };
        // Os backups anteriores desta volta podem ter levado horas: a conexão
        // pode ter sido editada, desligada, removida ou já copiada à mão.
        let now = now + started.elapsed();
        let Some(row) = database_connections::Entity::find_by_id(id)
            .one(&ctx.db)
            .await?
            .filter(|row| policy(row).is_due(now))
        else {
            continue;
        };
        let row_for_error = row.clone();
        let prepared = async {
            let connection = service::open(row)?;
            let destination = backups::destination_of(&ctx.db, &connection).await?;
            AppResult::Ok((connection, destination))
        }
        .await;
        match prepared {
            Ok((connection, destination)) => {
                let job = Job::start(
                    EventBus::from_context(ctx).ok(),
                    DatabaseJobKind::Backup,
                    id,
                    u32::try_from(connection.databases.len()).unwrap_or(0),
                );
                backups::run_backup(ctx, &connection, &destination, &job, Trigger::Scheduled).await;
            }
            Err(error) => {
                tracing::warn!(connection = id, %error, "backup automático de banco não começou");
                record_failure(ctx, row_for_error, now, &error.to_string()).await;
            }
        }
        ran += 1;
    }
    Ok(ran)
}
