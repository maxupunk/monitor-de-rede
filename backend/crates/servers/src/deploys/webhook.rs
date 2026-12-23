//! Do evento verificado do GitHub aos deploys pedidos.
//!
//! O repositório do token escolhe as aplicações; o ref escolhe os alvos. Um
//! alvo que já está nessa versão (no ar, na fila ou rodando) fica de fora:
//! reexecutar o workflow não vira um segundo deploy igual.

use loco_rs::app::AppContext;
use serde::Serialize;
use ts_rs::TS;

use agent_protocol::docker::stacks::{validate_commit, validate_image_tag};
use netmonitor_core::{
    models::{deploy_applications, deploy_targets},
    shared::errors::{AppError, AppResult},
};

use super::{
    applications,
    builds::reuse,
    oidc::GithubClaims,
    orchestrator::{self, Revision},
    refs::{self, GitRef},
    runs::status_of,
    short_sha, RunStatus,
};
use crate::dtos::deploys::{Builder, HookInput};

/// O que a chamada do workflow recebe de volta (aparece no log do Actions).
#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(
    export,
    export_to = "../../frontend/src/bindings/",
    rename = "DeployHookResponse"
)]
pub struct HookResponse {
    pub message: String,
    pub runs: Vec<HookRun>,
}

#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(
    export,
    export_to = "../../frontend/src/bindings/",
    rename = "DeployHookRun"
)]
pub struct HookRun {
    #[ts(type = "number")]
    pub id: i64,
    pub target: String,
    pub status: RunStatus,
}

fn wanted(target: &deploy_targets::Model, reference: &GitRef) -> bool {
    target.enabled && target.probe_id.is_some() && refs::matches(&target.reference, reference)
}

/// Os eventos que disparam deploy: o `push` do workflow gerado e o
/// `workflow_dispatch` de quem o acrescentar. Lista de permissão — PR
/// (`pull_request*`), `schedule`, `workflow_run`, `issue_comment` e o resto
/// ficam de fora, inclusive evento que o GitHub ainda vá criar.
const DEPLOY_EVENTS: &[&str] = &["push", "workflow_dispatch"];

pub(crate) fn is_deploy_event(event_name: Option<&str>) -> bool {
    event_name.is_some_and(|event| DEPLOY_EVENTS.contains(&event))
}

/// # Errors
///
/// `Validation` para ref que não é branch nem tag, commit ou tag inválidos;
/// `404` quando nenhuma aplicação usa o repositório.
pub async fn handle(
    ctx: &AppContext,
    claims: &GithubClaims,
    input: &HookInput,
) -> AppResult<HookResponse> {
    if !is_deploy_event(claims.event_name.as_deref()) {
        return Err(AppError::validation(format!(
            "O evento {} do GitHub não dispara deploy: só push e workflow_dispatch",
            claims.event_name.as_deref().unwrap_or("(sem nome)")
        )));
    }
    let reference = GitRef::parse(&claims.git_ref)?;
    let commit = claims.sha.to_lowercase();
    validate_commit(&commit).map_err(|error| AppError::validation(error.to_string()))?;
    let image_tag = input
        .image_tag
        .as_deref()
        .map(str::trim)
        .filter(|tag| !tag.is_empty())
        .map_or_else(|| commit.clone(), ToString::to_string);
    validate_image_tag(&image_tag).map_err(|error| AppError::validation(error.to_string()))?;

    let applications = applications::by_repository(&ctx.db, &claims.repository).await?;
    if applications.is_empty() {
        return Err(AppError::not_found(format!(
            "Nenhuma aplicação do NetMonitor usa o repositório {}: cadastre-a em Deploys",
            claims.repository
        )));
    }
    let revision = Revision {
        commit_sha: commit,
        commit_message: input.commit_message.clone(),
        reference: Some(reference.name().to_string()),
        image_tag,
        build_id: None,
    };
    let mut created = Vec::new();
    let mut not_built = false;
    for application in &applications {
        // Quem compila esta é a central (ADR 023): sem a imagem no registry o
        // deploy só falharia, e ele já sai sozinho quando a compilação termina.
        if Builder::parse(&application.builder) == Builder::Netmonitor
            && reuse::missing_images(ctx, application, &revision.image_tag).await?
        {
            not_built = true;
            continue;
        }
        created.extend(
            request_revision(
                ctx,
                application,
                &reference,
                &revision,
                claims.actor.clone(),
            )
            .await?,
        );
    }
    let message = if created.is_empty() && not_built {
        format!(
            "Quem compila {} é o NetMonitor, e a versão {} ainda não está no Registry: o deploy \
             sai sozinho quando a compilação terminar",
            claims.repository,
            short_sha(&revision.commit_sha)
        )
    } else if created.is_empty() {
        format!(
            "Nenhum alvo ativo acompanha {} (ou todos já estão nesta versão)",
            reference.name()
        )
    } else {
        format!("{} deploy(s) pedido(s)", created.len())
    };
    Ok(HookResponse {
        message,
        runs: created,
    })
}

/// Os deploys de uma revisão nova de uma aplicação: um por alvo ativo que
/// acompanha o ref e ainda não está nela. Vale para o aviso do GitHub Actions
/// (ADR 021) e para o fim de uma compilação no servidor (ADR 023).
///
/// # Errors
///
/// Banco.
pub async fn request_revision(
    ctx: &AppContext,
    application: &deploy_applications::Model,
    reference: &GitRef,
    revision: &Revision,
    actor: Option<String>,
) -> AppResult<Vec<HookRun>> {
    let targets: Vec<deploy_targets::Model> = applications::targets_of(&ctx.db, application.id)
        .await?
        .into_iter()
        .filter(|target| wanted(target, reference))
        .collect();
    let mut created = Vec::new();
    for run in orchestrator::request_from_hook(ctx, application, &targets, revision, actor).await? {
        let target = targets
            .iter()
            .find(|target| target.id == run.target_id)
            .map_or_else(String::new, |target| target.name.clone());
        created.push(HookRun {
            id: run.id,
            target: format!("{} / {target}", application.name),
            status: status_of(&run),
        });
    }
    Ok(created)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn so_eventos_da_lista_disparam_deploy() {
        assert!(is_deploy_event(Some("push")));
        assert!(is_deploy_event(Some("workflow_dispatch")));
        for event in [
            "pull_request",
            "pull_request_target",
            "workflow_run",
            "schedule",
            "issue_comment",
            "Push",
        ] {
            assert!(!is_deploy_event(Some(event)), "{event}");
        }
        assert!(!is_deploy_event(None));
    }

    #[test]
    fn recusa_todos_os_eventos_de_pull_request() {
        assert!(!is_deploy_event(Some("pull_request")));
        assert!(!is_deploy_event(Some("pull_request_target")));
        assert!(!is_deploy_event(Some("pull_request_review")));
        assert!(is_deploy_event(Some("push")));
    }
}
