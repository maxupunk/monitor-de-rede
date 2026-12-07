//! A prévia e a limpeza no agente (ADR 032): a pasta vem da Engine, os
//! arquivos são lidos e removidos pelo [`helper`], e a limpeza só executa a
//! prévia que o operador aprovou.

use agent_protocol::docker::projects::{
    ProjectPruneOutcome, ProjectPrunePlan, ProjectPrunePlanRequest, ProjectPruneRequest,
};

use super::{
    helper::{self, Task},
    plan::{self, ComposeFacts, ContainerFacts},
};
use crate::docker::{
    protection::is_current_container,
    source::{DockerEngine, LocalEngine},
    stacks::StacksRoot,
    DockerError,
};

/// A prévia da limpeza de um projeto deste host.
///
/// # Errors
///
/// `NotFound` sem containers do projeto; `Validation` com o pedido inválido
/// ou o auxiliar que falhou.
pub async fn plan(
    engine: &LocalEngine,
    request: &ProjectPrunePlanRequest,
) -> Result<ProjectPrunePlan, DockerError> {
    request.validate()?;
    let all = engine
        .list_containers_raw()
        .await?
        .iter()
        .map(|raw| ContainerFacts::from_summary(raw, is_current_container))
        .collect();
    let containers = plan::project_containers(all, &request.project);
    if containers.is_empty() {
        return Err(DockerError::NotFound);
    }
    let stacks_root = StacksRoot::resolve(engine)
        .await
        .unwrap_or_else(|_| StacksRoot::from_env())
        .path()
        .to_string_lossy()
        .into_owned();
    let facts = plan::project_facts(&request.project, &containers, Some(&stacks_root))
        .map_err(DockerError::Validation)?;
    let mut blockers = facts.blockers.clone();
    // Pasta recusada não é montada nem para olhar.
    if plan::unsafe_working_dir(&facts.working_dir, Some(&stacks_root)).is_some() {
        return Ok(plan::assemble(&facts, &facts.keep, Vec::new(), blockers));
    }

    let compose = read_compose(&request.image, &facts).await?;
    blockers.extend(plan::compose_blockers(&compose));
    let keep = plan::keep_set(&facts, &compose);
    let listing = helper::run(
        &request.image,
        &facts.working_dir,
        Task::List,
        &plan::dirs_to_list(&keep),
    )
    .await?;
    Ok(plan::assemble(
        &facts,
        &keep,
        plan::parse_listing(&listing),
        blockers,
    ))
}

async fn read_compose(
    image: &str,
    facts: &plan::ProjectFacts,
) -> Result<ComposeFacts, DockerError> {
    if facts.config_files.is_empty() {
        return Ok(ComposeFacts::default());
    }
    let output = helper::run(image, &facts.working_dir, Task::Read, &facts.config_files).await?;
    let mut files = Vec::with_capacity(facts.config_files.len());
    let mut missing = Vec::new();
    for (path, content) in facts
        .config_files
        .iter()
        .zip(helper::parse_read(&output, facts.config_files.len()))
    {
        match content {
            Some(content) => files.push((path.clone(), content)),
            None => missing.push(format!(
                "O arquivo compose {path} não existe mais na pasta (ou não é um arquivo comum): \
                 confira o projeto no servidor"
            )),
        }
    }
    let mut compose = plan::compose_facts(&files);
    compose.errors.extend(missing);
    Ok(compose)
}

/// Remove o resíduo — só se a prévia refeita agora for a aprovada.
///
/// # Errors
///
/// `Validation` com o impedimento, a prévia que mudou ou o auxiliar que
/// falhou.
pub async fn prune(
    engine: &LocalEngine,
    request: &ProjectPruneRequest,
) -> Result<ProjectPruneOutcome, DockerError> {
    request.validate()?;
    let current = plan(
        engine,
        &ProjectPrunePlanRequest {
            project: request.project.clone(),
            image: request.image.clone(),
        },
    )
    .await?;
    if let Some(blocker) = current.blockers.first() {
        return Err(DockerError::Validation(blocker.clone()));
    }
    if current.token != request.token {
        return Err(DockerError::Validation(
            "A pasta do projeto mudou desde a prévia: gere a prévia de novo".into(),
        ));
    }
    if current.removed.is_empty() {
        return Ok(ProjectPruneOutcome {
            removed: 0,
            freed_bytes: 0,
        });
    }
    let paths: Vec<String> = current
        .removed
        .iter()
        .map(|entry| entry.path.clone())
        .collect();
    helper::run(&request.image, &current.working_dir, Task::Remove, &paths).await?;
    Ok(ProjectPruneOutcome {
        removed: paths.len(),
        freed_bytes: current.removed_bytes,
    })
}
