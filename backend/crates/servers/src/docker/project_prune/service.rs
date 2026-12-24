//! A limpeza do resíduo vista da central (ADR 032): entrega a imagem
//! auxiliar ao host, junta à prévia do agente o que só o banco sabe (projeto
//! do deploy contínuo, imagem que a conferência de atualizações já
//! reconheceu como compilada no servidor) e confere a confirmação.

use loco_rs::app::AppContext;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};

use agent_protocol::{
    docker::{
        projects::{validate_token, ProjectPrunePlanRequest},
        stacks::validate_project,
    },
    policy::Permission,
};
use netmonitor_core::{
    agents::hub::AgentHub,
    models::{deploy_targets, image_update_checks},
    shared::errors::{AppError, AppResult},
};

use super::{ProjectPruneOutcome, ProjectPrunePlan, ProjectPruneRequest};
use crate::{
    docker::{
        hosts::DockerHost,
        project_turn::busy_text,
        transfers::{repository::HeldContainers, rsync_image},
    },
    image_updates::CheckStatus,
};

/// A política do host libera a limpeza?
fn require_cleanup(ctx: &AppContext, host: &DockerHost) -> AppResult<()> {
    let allowed = AgentHub::from_context(ctx)?
        .get(host.key.probe_id())
        .is_some_and(|session| session.allows(Permission::Cleanup));
    if allowed {
        Ok(())
    } else {
        Err(AppError::validation(
            "A política deste servidor não libera a limpeza de projetos: acrescente cleanup ao \
             AGENT_ALLOW do agente",
        ))
    }
}

/// A imagem auxiliar no host — entregue pela central na primeira vez, pelo
/// mesmo `ImageImport` da migração (ADR 026).
pub(super) async fn helper_image(host: &DockerHost) -> AppResult<String> {
    let image = rsync_image::available(&rsync_image::architecture_of(host).await?)?;
    rsync_image::ensure_on(host, &image)
        .await
        .map_err(|error| {
            AppError::validation(format!(
            "O servidor ainda não tem a imagem auxiliar do NetMonitor e não a recebeu ({error}). \
             A entrega usa o mesmo caminho do deploy: libere deploy no AGENT_ALLOW ao menos \
             para a primeira limpeza"
        ))
        })?;
    Ok(image.reference.clone())
}

/// O que só o banco da central sabe e impede a limpeza.
async fn central_blockers(
    ctx: &AppContext,
    host: &DockerHost,
    project: &str,
) -> AppResult<Vec<String>> {
    let probe_id = host.key.probe_id();
    let mut blockers = Vec::new();
    let deploy = deploy_targets::Entity::find()
        .filter(deploy_targets::Column::ProbeId.eq(probe_id))
        .filter(deploy_targets::Column::Project.eq(project))
        .one(&ctx.db)
        .await?;
    if deploy.is_some() {
        blockers.push(
            "O projeto é do deploy contínuo do NetMonitor: a pasta dele já só tem o que ele usa"
                .to_string(),
        );
    }
    let built_here = image_update_checks::Entity::find()
        .filter(image_update_checks::Column::ProbeId.eq(probe_id))
        .filter(image_update_checks::Column::Project.eq(project))
        .filter(image_update_checks::Column::Status.eq(CheckStatus::LocalOnly.as_str()))
        .all(&ctx.db)
        .await?;
    for check in built_here {
        blockers.push(format!(
            "{} roda uma imagem compilada neste servidor ({}): sem o código, o projeto não sobe \
             de novo. Publique a imagem num registry e tire o build: do compose antes",
            check.container_name, check.image
        ));
    }
    Ok(blockers)
}

/// O trecho comum aos impedimentos de imagem compilada no servidor, aqui e
/// no agente ([`super::plan`]).
const BUILT_HERE: &str = " roda uma imagem compilada neste servidor";

/// Junta os impedimentos sem repetir o que o agente já disse do mesmo
/// container.
fn merge_blockers(plan: &mut ProjectPrunePlan, extra: Vec<String>) {
    for blocker in extra {
        let same_container = blocker
            .split_once(BUILT_HERE)
            .map(|(subject, _)| format!("{subject}{BUILT_HERE}"));
        let repeated = plan.blockers.iter().any(|existing| {
            existing == &blocker
                || same_container
                    .as_deref()
                    .is_some_and(|prefix| existing.starts_with(prefix))
        });
        if !repeated {
            plan.blockers.push(blocker);
        }
    }
}

/// A prévia da limpeza de `project` no host.
///
/// # Errors
///
/// `Validation` com o nome inválido, a política sem `cleanup` ou a imagem
/// auxiliar que não chegou; `NotFound` sem containers do projeto.
pub async fn plan(
    ctx: &AppContext,
    host: &DockerHost,
    project: &str,
) -> AppResult<ProjectPrunePlan> {
    validate_project(project)?;
    require_cleanup(ctx, host)?;
    let image = helper_image(host).await?;
    let mut plan = host
        .projects
        .plan_prune(&ProjectPrunePlanRequest {
            project: project.to_string(),
            image,
        })
        .await
        .map_err(|error| match error {
            crate::docker::DockerError::NotFound => AppError::not_found(format!(
                "O projeto {project} não tem containers neste servidor"
            )),
            other => other.into(),
        })?;
    merge_blockers(&mut plan, central_blockers(ctx, host, project).await?);
    let held = HeldContainers::load(&ctx.db).await?;
    if let Some(transfer) = held.transfer_of_project(host.key.probe_id(), project) {
        plan.blockers.push(held_message(transfer));
    }
    Ok(plan)
}

/// O que dá para recusar sem falar com o servidor: o nome digitado, a prévia e
/// a política.
///
/// # Errors
///
/// `Validation` com o primeiro problema.
pub(super) fn check_request(
    ctx: &AppContext,
    host: &DockerHost,
    project: &str,
    token: &str,
    confirm: &str,
) -> AppResult<()> {
    validate_project(project)?;
    if confirm.trim() != project {
        return Err(AppError::validation(
            "Digite o nome do projeto para confirmar a limpeza",
        ));
    }
    validate_token(token)?;
    require_cleanup(ctx, host)
}

fn held_message(transfer: i64) -> String {
    format!("A migração #{transfer} usa este projeto: conclua-a antes de limpar")
}

/// Recusa o projeto do deploy contínuo, o que roda imagem compilada no servidor
/// e o que uma migração usa.
///
/// # Errors
///
/// `Validation` com o impedimento; `Conflict` com a migração.
pub(super) async fn refuse_busy(
    ctx: &AppContext,
    host: &DockerHost,
    project: &str,
) -> AppResult<()> {
    let held = HeldContainers::load(&ctx.db).await?;
    if let Some(transfer) = held.transfer_of_project(host.key.probe_id(), project) {
        return Err(AppError::conflict(held_message(transfer)));
    }
    if let Some(blocker) = central_blockers(ctx, host, project)
        .await?
        .into_iter()
        .next()
    {
        return Err(AppError::validation(blocker));
    }
    // O agente pode ainda executar o que a central deixou de acompanhar.
    match host.stacks.project_activity(project).await?.operation {
        None => Ok(()),
        Some(operation) => Err(AppError::conflict(format!(
            "{}: espere terminar",
            busy_text(project, operation)
        ))),
    }
}

/// Remove o resíduo de `project` pela prévia aprovada (`token`), que o agente
/// refaz e confere.
///
/// # Errors
///
/// `Validation` com um impedimento ou a prévia que mudou.
pub(super) async fn prune(
    host: &DockerHost,
    project: &str,
    image: String,
    token: &str,
) -> AppResult<ProjectPruneOutcome> {
    let request = ProjectPruneRequest {
        project: project.to_string(),
        image,
        token: token.to_string(),
    };
    request.validate()?;
    Ok(host.projects.prune(&request).await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan_with(blockers: &[&str]) -> ProjectPrunePlan {
        ProjectPrunePlan {
            project: "p".into(),
            working_dir: "/srv/p".into(),
            kept: Vec::new(),
            removed: Vec::new(),
            kept_bytes: 0,
            removed_bytes: 0,
            blockers: blockers.iter().map(ToString::to_string).collect(),
            warnings: Vec::new(),
            token: String::new(),
        }
    }

    #[test]
    fn impedimento_do_mesmo_container_nao_repete() {
        let mut plan = plan_with(&[
            "web roda uma imagem compilada neste servidor (p-web): x",
            "O compose ainda compila",
        ]);
        merge_blockers(
            &mut plan,
            vec![
                "O projeto é do deploy contínuo".into(),
                "web roda uma imagem compilada neste servidor (p-web): y".into(),
                "api roda uma imagem compilada neste servidor (api:prod): y".into(),
            ],
        );
        assert_eq!(plan.blockers.len(), 4);
        assert!(plan.blockers[3].starts_with("api "));
    }
}
