//! Cadastro das tarefas agendadas: catálogo, conferência, criar, editar,
//! pausar, excluir e o histórico de execuções.
//!
//! A tela e a IA passam pelas mesmas funções, com o mesmo [`Author`]: quem
//! salva assina a tarefa e ela roda com o papel dessa pessoa
//! ([`super::runner`]).

use std::collections::{HashMap, HashSet};

use chrono::Utc;
use loco_rs::prelude::AppContext;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder,
    QuerySelect, Set,
};
use serde_json::{json, Value};

use super::{
    access::{self, Reader, Refusal},
    arguments, events,
    model::{
        SchedulableTool, SchedulableToolKind, ScheduledTask, ScheduledTaskInput,
        ScheduledTaskOrigin, ScheduledTaskPreview, ScheduledTaskPreviewInput, ScheduledTaskRun,
    },
    schedule::Schedule,
    view,
};
use crate::{
    models::{_entities::users, scheduled_task_runs, scheduled_tasks},
    services::{
        audit::{
            AuditAction, AuditActor, AuditChanges, AuditEntryInput, AuditService, ResourceType,
        },
        shared::{
            errors::{AppError, AppResult},
            pagination::{paginate, PaginatedResponse},
            transaction::begin_write,
        },
    },
};
use netmonitor_core::{
    ai::{
        args::ToolArgs,
        tools::{invalid_action_reason, ToolContract, UnattendedTools},
    },
    areas::Area,
    roles::{AreaAccess, Role},
};

/// Quantas próximas execuções a conferência mostra.
const UPCOMING: usize = 3;

/// Quem está salvando a tarefa, e por onde.
#[derive(Debug, Clone)]
pub struct Author {
    pub actor: AuditActor,
    pub user_id: i64,
    /// O papel em cada área (ADR 019): é ele que diz o que pode ser agendado.
    pub access: AreaAccess,
    pub origin: ScheduledTaskOrigin,
}

impl Author {
    /// O autor a partir do ator da requisição (ou do chat).
    ///
    /// # Errors
    ///
    /// `Forbidden` sem usuário identificado, desativado ou só de leitura.
    pub async fn load(
        db: &DatabaseConnection,
        actor: AuditActor,
        origin: ScheduledTaskOrigin,
    ) -> AppResult<Self> {
        let user = match actor.user_id {
            Some(id) => users::Entity::find_by_id(id).one(db).await?,
            None => None,
        };
        let Some(user) = user.filter(|user| user.active) else {
            return Err(AppError::forbidden("Usuário não identificado."));
        };
        let access = AreaAccess::of_user(&user)?;
        if !access.role_in(Area::Core).is_some_and(Role::can_write) {
            return Err(AppError::forbidden(
                "Seu perfil é só de leitura: peça a um operador para agendar tarefas.",
            ));
        }
        Ok(Self {
            actor,
            user_id: user.id,
            access,
            origin,
        })
    }

    fn reader(&self) -> Reader {
        Reader {
            user_id: Some(self.user_id),
            access: self.access.clone(),
        }
    }
}

/// O catálogo do que `reader` pode agendar, só com as áreas ligadas (ADR 017).
/// A ação exclusiva do administrador fica, marcada: a tela explica o motivo.
#[must_use]
pub fn catalog(
    areas: netmonitor_core::areas::AreaSet,
    reader: &AreaAccess,
) -> Vec<SchedulableTool> {
    UnattendedTools::for_areas(areas)
        .contracts()
        .into_iter()
        .filter(|contract| {
            matches!(
                access::refusal(reader, contract),
                None | Some(Refusal::AdminOnly)
            )
        })
        .map(|contract| SchedulableTool {
            name: contract.name.to_string(),
            description: contract.description.to_string(),
            group: contract.group.id().to_string(),
            group_label: contract.group.purpose().to_string(),
            kind: SchedulableToolKind::of(contract.kind),
            admin_only: contract.admin_only,
            parameters: contract.parameters,
        })
        .collect()
}

/// Ferramenta, argumentos e agenda já conferidos.
struct Checked {
    contract: ToolContract,
    arguments: Value,
    schedule: Schedule,
}

/// Confere ferramenta, papel, argumentos e agenda, juntando todos os
/// problemas — a tela mostra a lista inteira, não um erro por vez.
async fn check(
    ctx: &AppContext,
    tools: &UnattendedTools,
    input: &ScheduledTaskPreviewInput,
    author: Option<&Author>,
) -> (Result<Checked, Vec<String>>, ScheduledTaskPreview) {
    let mut errors = Vec::new();
    let mut preview = ScheduledTaskPreview {
        valid: false,
        errors: Vec::new(),
        schedule_label: None,
        next_runs: Vec::new(),
        summary: None,
        risk: None,
        risk_reason: None,
    };

    let schedule = match Schedule::parse(&input.cron) {
        Ok(schedule) => {
            preview.schedule_label = Some(schedule.label());
            preview.next_runs = schedule
                .upcoming(Utc::now(), UPCOMING)
                .into_iter()
                .map(view::iso_utc)
                .collect();
            Some(schedule)
        }
        Err(error) => {
            errors.push(error.to_string());
            None
        }
    };

    let tool = input.tool.trim();
    let arguments = arguments::clean(&input.arguments);
    let contract = match tools.contract(tool) {
        Ok(contract) => Some(contract),
        Err(_) if tool.is_empty() => {
            errors.push("Escolha o que a tarefa vai fazer".to_string());
            None
        }
        Err(_) => {
            errors.push(format!(
                "A ferramenta \"{tool}\" não existe ou não pode ser agendada. Agendáveis: {}",
                tools.names().join(", ")
            ));
            None
        }
    };

    if let Some(contract) = &contract {
        let refusal = author.and_then(|author| access::refusal(&author.access, contract));
        if let Some(refusal) = refusal {
            errors.push(refusal.for_author());
        }
        let problems = arguments::problems(&contract.parameters, &arguments);
        let arguments_ok = problems.is_empty();
        errors.extend(problems);
        // A prévia lê o alvo (o container, o alerta): quem não alcança a
        // ferramenta também não a vê.
        if arguments_ok && refusal.is_none() {
            let args = ToolArgs::from_value(arguments.clone())
                .with_actor(author.map_or_else(AuditActor::default, |author| author.actor.clone()));
            match tools.preview(ctx, tool, &args).await {
                Ok(Some(text)) => match invalid_action_reason(&text) {
                    Some(problem) => errors.push(problem.to_string()),
                    None => preview.summary = Some(text),
                },
                Ok(None) => {}
                Err(error) => errors.push(error.to_string()),
            }
            if let Ok(risk) = tools.risk(ctx, tool, &args).await {
                preview.risk = Some(risk.level);
                preview.risk_reason = Some(risk.reason);
            }
        }
    }

    preview.valid = errors.is_empty();
    preview.errors.clone_from(&errors);
    let checked = match (contract, schedule) {
        (Some(contract), Some(schedule)) if errors.is_empty() => Ok(Checked {
            contract,
            arguments,
            schedule,
        }),
        _ => Err(errors),
    };
    (checked, preview)
}

/// Exige que `author` alcance a ferramenta da tarefa ([`access`]).
///
/// # Errors
///
/// `Forbidden` sem acesso à área dela, só com leitura para uma ação ou, na
/// ação exclusiva, sem ser administrador.
pub(super) fn check_tool_permission(tool: &str, author: &Author) -> AppResult<()> {
    match access::refusal_of_tool(&author.access, tool) {
        Some(refusal) => Err(AppError::forbidden(refusal.for_author())),
        None => Ok(()),
    }
}

async fn active_tools(ctx: &AppContext) -> AppResult<UnattendedTools> {
    let enabled = netmonitor_core::areas::load(&ctx.db).await?;
    Ok(UnattendedTools::for_areas(
        netmonitor_core::areas::AreaSet::from_enabled(&enabled),
    ))
}

/// A conferência que a tela mostra enquanto o usuário monta a tarefa.
///
/// # Errors
///
/// Erro do banco.
pub async fn preview(
    ctx: &AppContext,
    input: &ScheduledTaskPreviewInput,
    author: Option<&Author>,
) -> AppResult<ScheduledTaskPreview> {
    let tools = active_tools(ctx).await?;
    Ok(check(ctx, &tools, input, author).await.1)
}

fn validate_name(name: &str) -> AppResult<String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 120 {
        return Err(AppError::validation(
            "Dê um nome à tarefa (até 120 caracteres)",
        ));
    }
    Ok(name.to_string())
}

fn description_of(input: &ScheduledTaskInput) -> Option<String> {
    input
        .description
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

async fn validate(
    ctx: &AppContext,
    input: &ScheduledTaskInput,
    author: &Author,
) -> AppResult<(String, Checked)> {
    let name = validate_name(&input.name)?;
    let probe = ScheduledTaskPreviewInput {
        tool: input.tool.clone(),
        arguments: input.arguments.clone(),
        cron: input.cron.clone(),
    };
    let tools = active_tools(ctx).await?;
    let (checked, _) = check(ctx, &tools, &probe, Some(author)).await;
    let checked = checked.map_err(|errors| AppError::validation(errors.join("; ")))?;
    Ok((name, checked))
}

/// # Errors
///
/// `NotFound` ou erro do banco.
pub async fn find(db: &DatabaseConnection, id: i64) -> AppResult<scheduled_tasks::Model> {
    scheduled_tasks::Entity::find_by_id(id)
        .one(db)
        .await?
        .ok_or_else(|| AppError::not_found("Tarefa agendada não encontrada"))
}

async fn owner_names(
    db: &DatabaseConnection,
    rows: &[scheduled_tasks::Model],
) -> AppResult<HashMap<i64, String>> {
    let ids: HashSet<i64> = rows.iter().filter_map(|row| row.user_id).collect();
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let found: Vec<(i64, String)> = users::Entity::find()
        .select_only()
        .column(users::Column::Id)
        .column(users::Column::Name)
        .filter(users::Column::Id.is_in(ids))
        .into_tuple()
        .all(db)
        .await?;
    Ok(found.into_iter().collect())
}

/// As tarefas que `reader` pode ver, por nome. A do próprio, numa área que ele
/// perdeu, vem sem os dados dela e com o motivo.
///
/// # Errors
///
/// Erro do banco.
pub async fn list(db: &DatabaseConnection, reader: &Reader) -> AppResult<Vec<ScheduledTask>> {
    let mut rows = scheduled_tasks::Entity::find()
        .order_by_asc(scheduled_tasks::Column::Name)
        .all(db)
        .await?;
    rows.retain(|row| reader.can_list(row));
    let names = owner_names(db, &rows).await?;
    let areas = netmonitor_core::areas::load(db).await?;
    Ok(rows
        .iter()
        .map(|row| {
            let owner = row.user_id.and_then(|id| names.get(&id).cloned());
            view::task(row, owner, &areas, reader)
        })
        .collect())
}

/// A linha de uma tarefa cujos dados `reader` pode ver.
///
/// # Errors
///
/// `NotFound`, `Forbidden` (área sem acesso) ou erro do banco.
pub async fn find_readable(
    db: &DatabaseConnection,
    id: i64,
    reader: &Reader,
) -> AppResult<scheduled_tasks::Model> {
    let row = find(db, id).await?;
    match access::unreadable_area(&reader.access, &row.tool) {
        Some(area) => Err(AppError::forbidden(Refusal::NoAccess(area).for_author())),
        None => Ok(row),
    }
}

/// A linha de uma tarefa que `reader` pode pausar ou excluir.
///
/// # Errors
///
/// `NotFound`, `Forbidden` (nem alcança a ferramenta nem é o dono) ou erro do
/// banco.
pub async fn find_stoppable(
    db: &DatabaseConnection,
    id: i64,
    reader: &Reader,
) -> AppResult<scheduled_tasks::Model> {
    let row = find(db, id).await?;
    match reader.stop_refusal(&row) {
        Some(refusal) => Err(AppError::forbidden(refusal.for_author())),
        None => Ok(row),
    }
}

/// Uma tarefa no contrato da tela.
///
/// # Errors
///
/// `NotFound`, `Forbidden` (área sem acesso) ou erro do banco.
pub async fn get(db: &DatabaseConnection, id: i64, reader: &Reader) -> AppResult<ScheduledTask> {
    present(db, &find_readable(db, id, reader).await?, reader).await
}

async fn present(
    db: &DatabaseConnection,
    row: &scheduled_tasks::Model,
    reader: &Reader,
) -> AppResult<ScheduledTask> {
    let names = owner_names(db, std::slice::from_ref(row)).await?;
    let owner = row.user_id.and_then(|id| names.get(&id).cloned());
    let areas = netmonitor_core::areas::load(db).await?;
    Ok(view::task(row, owner, &areas, reader))
}

fn snapshot(row: &scheduled_tasks::Model) -> Value {
    json!({
        "name": row.name,
        "tool": row.tool,
        "arguments": row.arguments,
        "cron": row.cron,
        "enabled": row.enabled,
    })
}

async fn audit(ctx: &AppContext, author: &Author, entry: AuditEntryInput) {
    if let Err(error) = AuditService::new(&ctx.db)
        .log(author.actor.clone(), entry)
        .await
    {
        tracing::warn!(%error, "falha ao auditar tarefa agendada");
    }
}

fn via(author: &Author) -> &'static str {
    match author.origin {
        ScheduledTaskOrigin::Ai => " (via Assistente IA)",
        ScheduledTaskOrigin::User => "",
    }
}

/// Cria a tarefa, assinada por `author`.
///
/// # Errors
///
/// `Validation` com todos os problemas, `Forbidden` ou erro do banco.
pub async fn create(
    ctx: &AppContext,
    input: &ScheduledTaskInput,
    author: &Author,
) -> AppResult<ScheduledTask> {
    let (name, checked) = validate(ctx, input, author).await?;
    let now = Utc::now();
    let row = scheduled_tasks::ActiveModel {
        name: Set(name),
        description: Set(description_of(input)),
        tool: Set(checked.contract.name.to_string()),
        arguments: Set(checked.arguments),
        cron: Set(checked.schedule.expression().to_string()),
        enabled: Set(input.enabled),
        origin: Set(author.origin.as_str().to_string()),
        next_run_at: Set(input
            .enabled
            .then(|| checked.schedule.next_after(now))
            .flatten()
            .map(Into::into)),
        user_id: Set(Some(author.user_id)),
        created_at: Set(now.into()),
        updated_at: Set(now.into()),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await?;
    audit(
        ctx,
        author,
        AuditEntryInput {
            action: AuditAction::Create,
            resource_type: ResourceType::ScheduledTask,
            resource_id: Some(row.id),
            resource_label: Some(row.name.clone()),
            description: Some(format!(
                "Agendou \"{}\" ({}) — {}{}",
                row.name,
                row.tool,
                checked.schedule.label(),
                via(author)
            )),
            changes: Some(AuditChanges {
                old: None,
                new: Some(snapshot(&row)),
            }),
        },
    )
    .await;
    events::publish(ctx, &row, None).await;
    present(&ctx.db, &row, &author.reader()).await
}

/// Substitui a tarefa. Quem salva passa a assiná-la.
///
/// # Errors
///
/// `NotFound`, `Validation`, `Forbidden` ou erro do banco.
pub async fn update(
    ctx: &AppContext,
    id: i64,
    input: &ScheduledTaskInput,
    author: &Author,
) -> AppResult<ScheduledTask> {
    let current = find(&ctx.db, id).await?;
    check_tool_permission(&current.tool, author)?;
    let (name, checked) = validate(ctx, input, author).await?;
    let old = snapshot(&current);
    let now = Utc::now();
    let mut row: scheduled_tasks::ActiveModel = current.into();
    row.name = Set(name);
    row.description = Set(description_of(input));
    row.tool = Set(checked.contract.name.to_string());
    row.arguments = Set(checked.arguments);
    row.cron = Set(checked.schedule.expression().to_string());
    row.enabled = Set(input.enabled);
    row.next_run_at = Set(input
        .enabled
        .then(|| checked.schedule.next_after(now))
        .flatten()
        .map(Into::into));
    row.user_id = Set(Some(author.user_id));
    row.updated_at = Set(now.into());
    let row = row.update(&ctx.db).await?;
    audit(
        ctx,
        author,
        AuditEntryInput {
            action: AuditAction::Update,
            resource_type: ResourceType::ScheduledTask,
            resource_id: Some(row.id),
            resource_label: Some(row.name.clone()),
            description: Some(format!(
                "Alterou a tarefa agendada \"{}\" — {}{}",
                row.name,
                checked.schedule.label(),
                via(author)
            )),
            changes: Some(AuditChanges {
                old: Some(old),
                new: Some(snapshot(&row)),
            }),
        },
    )
    .await;
    events::publish(ctx, &row, None).await;
    present(&ctx.db, &row, &author.reader()).await
}

/// Pausa ou retoma. Retomar recalcula a próxima execução a partir de agora:
/// o que venceu durante a pausa não roda. Pausar, o dono sempre pode; retomar
/// pede o alcance da ferramenta.
///
/// # Errors
///
/// `NotFound`, `Forbidden` ou erro do banco.
pub async fn set_enabled(
    ctx: &AppContext,
    id: i64,
    enabled: bool,
    author: &Author,
) -> AppResult<ScheduledTask> {
    let current = find_stoppable(&ctx.db, id, &author.reader()).await?;
    if enabled {
        check_tool_permission(&current.tool, author)?;
        // Quem retoma assina: confere de novo se pode rodar a ferramenta.
        let input = ScheduledTaskInput {
            name: current.name.clone(),
            description: current.description.clone(),
            tool: current.tool.clone(),
            arguments: current.arguments.clone(),
            cron: current.cron.clone(),
            enabled,
        };
        return update(ctx, id, &input, author).await;
    }
    let mut row: scheduled_tasks::ActiveModel = current.into();
    row.enabled = Set(false);
    row.next_run_at = Set(None);
    row.updated_at = Set(Utc::now().into());
    let row = row.update(&ctx.db).await?;
    audit(
        ctx,
        author,
        AuditEntryInput {
            action: AuditAction::Update,
            resource_type: ResourceType::ScheduledTask,
            resource_id: Some(row.id),
            resource_label: Some(row.name.clone()),
            description: Some(format!(
                "Pausou a tarefa agendada \"{}\"{}",
                row.name,
                via(author)
            )),
            changes: None,
        },
    )
    .await;
    events::publish(ctx, &row, None).await;
    present(&ctx.db, &row, &author.reader()).await
}

/// Exclui a tarefa e o histórico dela. O dono sempre pode.
///
/// # Errors
///
/// `NotFound`, `Forbidden` ou erro do banco.
pub async fn delete(
    ctx: &AppContext,
    id: i64,
    author: &Author,
) -> AppResult<scheduled_tasks::Model> {
    let row = find_stoppable(&ctx.db, id, &author.reader()).await?;
    // O SQLite só aplica o `CASCADE` com `foreign_keys=ON`: o histórico sai à
    // mão, nos dois bancos.
    let txn = begin_write(&ctx.db).await?;
    scheduled_task_runs::Entity::delete_many()
        .filter(scheduled_task_runs::Column::TaskId.eq(id))
        .exec(&txn)
        .await?;
    scheduled_tasks::Entity::delete_by_id(id).exec(&txn).await?;
    txn.commit().await?;
    audit(
        ctx,
        author,
        AuditEntryInput {
            action: AuditAction::Delete,
            resource_type: ResourceType::ScheduledTask,
            resource_id: Some(row.id),
            resource_label: Some(row.name.clone()),
            description: Some(format!(
                "Excluiu a tarefa agendada \"{}\"{}",
                row.name,
                via(author)
            )),
            changes: Some(AuditChanges {
                old: Some(snapshot(&row)),
                new: None,
            }),
        },
    )
    .await;
    events::publish(ctx, &row, None).await;
    Ok(row)
}

/// Histórico de execuções, da mais nova para a mais antiga.
///
/// # Errors
///
/// `NotFound`, `Forbidden` (área sem acesso) ou erro do banco.
pub async fn runs(
    db: &DatabaseConnection,
    task_id: i64,
    reader: &Reader,
    page: u64,
    limit: u64,
) -> AppResult<PaginatedResponse<ScheduledTaskRun>> {
    find_readable(db, task_id, reader).await?;
    paginate(
        db,
        scheduled_task_runs::Entity::find()
            .filter(scheduled_task_runs::Column::TaskId.eq(task_id))
            .order_by_desc(scheduled_task_runs::Column::Id),
        page,
        limit,
        view::run,
    )
    .await
}
