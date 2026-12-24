//! A prévia e a limpeza no agente (ADR 032): a pasta vem da Engine, os
//! arquivos são lidos e removidos pelo [`helper`], e a limpeza só executa a
//! prévia que o operador aprovou.

use std::collections::BTreeSet;

use agent_protocol::docker::projects::{
    ProjectOperation, ProjectPruneOutcome, ProjectPrunePlan, ProjectPrunePlanRequest,
    ProjectPruneRequest,
};

use super::{
    helper::{self, Task},
    plan::{self, ComposeFacts, ContainerFacts},
};
use crate::docker::{
    project_turn::{busy_text, ProjectTurn},
    protection::is_current_container,
    source::{DockerEngine, LocalEngine},
    stacks::StacksRoot,
    to_completion,
    transfers::facts::volume_list,
    DockerError,
};

/// Quantos links encadeados a prévia segue.
const MAX_LINK_ROUNDS: usize = 8;
/// Quantos arquivos compose encadeados (`include:` dentro de `include:`).
const MAX_INCLUDE_ROUNDS: usize = 8;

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
    let (containers, others) = plan::split_project(all, &request.project);
    if containers.is_empty() {
        return Err(DockerError::NotFound);
    }
    let stacks_root = StacksRoot::resolve(engine)
        .await
        .unwrap_or_else(|_| StacksRoot::from_env())
        .path()
        .to_string_lossy()
        .into_owned();
    let mut facts = plan::project_facts(&request.project, &containers, Some(&stacks_root))
        .map_err(DockerError::Validation)?;
    let volumes = volume_list(engine.list_volumes_raw().await?);
    plan::keep_for_others(&mut facts, &others, &plan::volume_devices(&volumes));
    let mut blockers = facts.blockers.clone();
    // Pasta recusada não é montada nem para olhar.
    if plan::unsafe_working_dir(&facts.working_dir, Some(&stacks_root)).is_some() {
        return Ok(plan::assemble(&facts, &facts.keep, Vec::new(), blockers));
    }

    let compose = read_compose(&request.image, &facts).await?;
    blockers.extend(plan::compose_blockers(&compose));
    facts.warnings.extend(plan::compose_warnings(&compose));
    let mut keep = plan::keep_set(&facts, &compose);
    // Um link que fica pode apontar para outro: cada volta abre as pastas dos
    // alvos novos.
    for _ in 0..MAX_LINK_ROUNDS {
        let output = helper::run(
            &request.image,
            &facts.working_dir,
            Task::List,
            &plan::dirs_to_list(&keep),
        )
        .await?;
        let listing = plan::parse_listing(&output);
        match plan::link_targets(&facts.working_dir, &keep, &listing) {
            Ok(missing) if missing.is_empty() => {
                return Ok(plan::assemble(&facts, &keep, listing, blockers));
            }
            Ok(missing) => {
                keep.extend(missing);
                keep = plan::outermost(keep);
            }
            Err(blocker) => {
                blockers.push(blocker);
                return Ok(plan::assemble(&facts, &keep, listing, blockers));
            }
        }
    }
    blockers.push("Os links da pasta do projeto se encadeiam demais: limpe pelo servidor".into());
    Ok(plan::assemble(&facts, &keep, Vec::new(), blockers))
}

/// Lê os arquivos pedidos; o que não existe (ou não é arquivo comum) vira
/// impedimento em `missing`.
async fn read_files(
    image: &str,
    working_dir: &str,
    paths: &[String],
    missing: &mut Vec<String>,
) -> Result<Vec<(String, String)>, DockerError> {
    let output = helper::run(image, working_dir, Task::Read, paths).await?;
    let mut files = Vec::with_capacity(paths.len());
    for (path, content) in paths.iter().zip(helper::parse_read(&output, paths.len())) {
        match content {
            Some(content) => files.push((path.clone(), content)),
            None => missing.push(format!(
                "O arquivo compose {path} não existe mais na pasta (ou não é um arquivo comum): \
                 confira o projeto no servidor"
            )),
        }
    }
    Ok(files)
}

/// Os arquivos compose do projeto e os que eles puxam.
async fn read_compose(
    image: &str,
    facts: &plan::ProjectFacts,
) -> Result<ComposeFacts, DockerError> {
    if facts.config_files.is_empty() {
        return Ok(ComposeFacts::default());
    }
    let dir = facts.working_dir.as_str();
    let mut errors = Vec::new();
    let files = read_files(image, dir, &facts.config_files, &mut errors).await?;
    let mut seen: BTreeSet<String> = facts.config_files.iter().cloned().collect();
    let mut nested: Vec<(String, String)> = Vec::new();
    let mut compose = plan::compose_facts(dir, &nested, &files);
    for _ in 0..MAX_INCLUDE_ROUNDS {
        let unread: Vec<String> = compose.nested.difference(&seen).cloned().collect();
        if unread.is_empty() {
            compose.errors.extend(errors);
            return Ok(compose);
        }
        nested.extend(read_files(image, dir, &unread, &mut errors).await?);
        seen.extend(unread);
        compose = plan::compose_facts(dir, &nested, &files);
    }
    errors.push("Os arquivos compose do projeto se incluem demais: limpe pelo servidor".into());
    compose.errors.extend(errors);
    Ok(compose)
}

/// Remove o resíduo — só se a prévia refeita agora for a aprovada, e com a vez
/// do projeto. Vai até o fim mesmo que a central desista: soltar a vez com o
/// auxiliar ainda apagando deixaria um deploy entrar na mesma pasta.
///
/// # Errors
///
/// `Validation` com o impedimento, a prévia que mudou ou o auxiliar que
/// falhou.
pub async fn prune(request: &ProjectPruneRequest) -> Result<ProjectPruneOutcome, DockerError> {
    request.validate()?;
    let turn =
        ProjectTurn::try_acquire(&request.project, ProjectOperation::Prune).map_err(|busy| {
            DockerError::Validation(format!(
                "{}: espere terminar",
                busy_text(&request.project, busy)
            ))
        })?;
    let request = request.clone();
    to_completion(async move {
        let _turn = turn;
        remove(&LocalEngine, &request).await
    })
    .await
}

async fn remove(
    engine: &LocalEngine,
    request: &ProjectPruneRequest,
) -> Result<ProjectPruneOutcome, DockerError> {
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
