//! O push de que uma tarefa agendada falhou, para quem a assina e para os
//! administradores que podem vê-la.
//!
//! Só a primeira falha de uma sequência avisa: enquanto a tarefa continuar
//! falhando a cada horário, ninguém recebe o mesmo aviso de novo. Uma execução
//! que dá certo encerra a sequência. O estado é o próprio histórico de
//! execuções — nada a mais para guardar.
//!
//! "Rodar agora" não avisa (quem pediu está vendo o resultado) e também não
//! conta como falha já avisada; horário pulado não conta para nenhum lado.

use loco_rs::prelude::AppContext;
use netmonitor_core::{
    ai::tools::area_of_tool,
    areas::Area,
    roles::{AreaAccess, Role},
};
use sea_orm::{
    ColumnTrait, Condition, ConnectionTrait, EntityTrait, QueryFilter, QueryOrder, QuerySelect,
};
use serde_json::{json, Value};

use super::{
    access::Reader,
    model::{ScheduledTaskStatus, ScheduledTaskTrigger},
};
use crate::{
    models::{_entities::users, scheduled_task_runs, scheduled_tasks},
    services::{
        notifications::channels::truncate_bytes,
        shared::errors::AppResult,
        webpush::{deliver, Audience},
    },
};

const TASKS_URL: &str = "/scheduled-tasks";
const MAX_TITLE_BYTES: usize = 200;
const MAX_REASON_BYTES: usize = 600;

/// Quem recebe, e se pode ler o motivo da falha.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Recipient {
    user_id: i64,
    can_read: bool,
}

/// Quem assina a tarefa e os administradores (globais ou da área dela), só
/// contas ativas. Quem assina e perdeu a área recebe o aviso sem os dados.
fn recipients(task: &scheduled_tasks::Model, users: &[users::Model]) -> Vec<Recipient> {
    let area = area_of_tool(&task.tool).unwrap_or(Area::Core);
    users
        .iter()
        .filter(|user| user.active)
        .filter_map(|user| {
            let reader = Reader {
                user_id: Some(user.id),
                access: AreaAccess::of_user(user).ok()?,
            };
            let manages = reader.access.role_in(area) == Some(Role::Admin);
            (reader.owns(task) || manages).then(|| Recipient {
                user_id: user.id,
                can_read: reader.can_read(task),
            })
        })
        .collect()
}

fn payload(task: &scheduled_tasks::Model, reason: Option<&str>, can_read: bool) -> Value {
    let why = if can_read {
        truncate_bytes(
            reason.unwrap_or("Veja o motivo no histórico da tarefa."),
            MAX_REASON_BYTES,
        )
    } else {
        "Você não tem mais acesso à área que ela usa. Pause ou exclua a tarefa.".to_string()
    };
    json!({
        "title": truncate_bytes(&format!("Tarefa agendada falhou: {}", task.name), MAX_TITLE_BYTES),
        "body": format!(
            "{why}\nSe continuar falhando, você não recebe este aviso de novo até ela voltar a funcionar."
        ),
        "severity": "warning",
        "icon": "/icons/Icon-192.png",
        "badge": "/icons/Icon-192.png",
        "tag": format!("scheduled-task-failed-{}", task.id),
        "data": { "url": TASKS_URL, "severity": "warning" }
    })
}

/// A execução anterior que conta já era uma falha do horário?
async fn already_failing<C: ConnectionTrait>(db: &C, task_id: i64, run_id: i64) -> AppResult<bool> {
    let failed = ScheduledTaskStatus::Failed.as_str();
    let previous: Option<String> = scheduled_task_runs::Entity::find()
        .select_only()
        .column(scheduled_task_runs::Column::Status)
        .filter(scheduled_task_runs::Column::TaskId.eq(task_id))
        .filter(scheduled_task_runs::Column::Id.lt(run_id))
        .filter(
            Condition::any()
                .add(scheduled_task_runs::Column::Status.eq(ScheduledTaskStatus::Success.as_str()))
                .add(
                    Condition::all()
                        .add(scheduled_task_runs::Column::Status.eq(failed))
                        .add(
                            scheduled_task_runs::Column::Trigger
                                .eq(ScheduledTaskTrigger::Schedule.as_str()),
                        ),
                ),
        )
        .order_by_desc(scheduled_task_runs::Column::Id)
        .into_tuple()
        .one(db)
        .await?;
    Ok(previous.as_deref() == Some(failed))
}

async fn send(
    ctx: &AppContext,
    task: &scheduled_tasks::Model,
    run_id: i64,
    reason: Option<&str>,
) -> AppResult<()> {
    if already_failing(&ctx.db, task.id, run_id).await? {
        return Ok(());
    }
    let users = users::Entity::find()
        .filter(users::Column::Active.eq(true))
        .all(&ctx.db)
        .await?;
    for recipient in recipients(task, &users) {
        deliver(
            &ctx.db,
            Audience::User(recipient.user_id),
            &payload(task, reason, recipient.can_read),
        )
        .await?;
    }
    Ok(())
}

/// Avisa que a execução `run_id`, disparada por `trigger`, falhou. Aviso que
/// não sai vira log: a falha continua na tela.
pub async fn notify(
    ctx: &AppContext,
    task: &scheduled_tasks::Model,
    run_id: i64,
    trigger: ScheduledTaskTrigger,
    reason: Option<&str>,
) {
    if trigger != ScheduledTaskTrigger::Schedule {
        return;
    }
    if let Err(error) = send(ctx, task, run_id, reason).await {
        tracing::warn!(%error, task_id = task.id, "falha ao avisar que a tarefa agendada falhou");
    }
}

#[cfg(test)]
mod tests {
    use chrono::Utc;

    use super::*;

    fn task(user_id: Option<i64>, tool: &str) -> scheduled_tasks::Model {
        serde_json::from_value(json!({
            "id": 7, "name": "Backup dos roteadores", "description": null,
            "tool": tool, "arguments": {}, "cron": "0 3 * * *", "enabled": true,
            "origin": "user", "user_id": user_id, "next_run_at": null,
            "last_run_at": null, "last_status": null, "last_message": null,
            "created_at": Utc::now(), "updated_at": Utc::now(),
        }))
        .expect("tarefa")
    }

    #[test]
    fn quem_nao_pode_ler_recebe_o_aviso_sem_o_motivo() {
        let task = task(Some(1), "get_docker_containers");
        let aberto = payload(&task, Some("host-secreto fora do ar"), true);
        assert!(aberto["body"].as_str().unwrap().contains("host-secreto"));
        let fechado = payload(&task, Some("host-secreto fora do ar"), false);
        assert!(!fechado.to_string().contains("host-secreto"));
        assert_eq!(fechado["data"]["url"], TASKS_URL);
    }

    #[test]
    fn motivo_enorme_cabe_no_push() {
        let task = task(None, "get_system_summary");
        let corpo = payload(&task, Some(&"é".repeat(5_000)), true).to_string();
        assert!(corpo.len() < 2_000, "{}", corpo.len());
    }
}
