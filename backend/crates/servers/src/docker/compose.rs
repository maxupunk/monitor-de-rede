//! Projetos Docker Compose: descoberta pelas labels e execução no agente.
//!
//! A Engine não conhece compose — só as labels que o CLI grava nos
//! containers. A descoberta e a montagem da linha de comando são puras e
//! rodam em qualquer processo. A **execução** ([`execute`]) só acontece no
//! agente — o remoto ou o local, ao lado da central (ADR 014): o processo da
//! API nunca executa o CLI `docker` (ADR 010, AGENTS §7).

use std::{collections::BTreeMap, time::Duration};

use netmonitor_core::{
    models::deploy_targets,
    shared::errors::{AppError, AppResult},
};
use sea_orm::{ColumnTrait, ConnectionTrait, EntityTrait, PaginatorTrait, QueryFilter};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::views::docker::{DockerActionResponse, DockerContainerSummary};

use super::{
    cli::Cli,
    engine,
    maintenance::{ComposeAction, ComposeRequest, Progress},
    project_prune::plan::ENV_FILE_LABEL,
    protection::{is_current_container, is_protected},
    source::DockerEngine,
    DockerError,
};

pub(crate) const PROJECT_LABEL: &str = "com.docker.compose.project";
const WORKING_DIR_LABEL: &str = "com.docker.compose.project.working_dir";
const CONFIG_FILES_LABEL: &str = "com.docker.compose.project.config_files";
pub(crate) const SERVICE_LABEL: &str = "com.docker.compose.service";
const RUN_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const VERSION_TIMEOUT: Duration = Duration::from_secs(10);

/// Um serviço do projeto e o estado dos containers dele (réplicas incluídas).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct ComposeService {
    pub name: String,
    pub containers: usize,
    pub running: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct ComposeProject {
    pub name: String,
    pub working_dir: String,
    pub config_files: Vec<String>,
    /// Os `--env-file` com que o projeto subiu. Só o agente precisa deles,
    /// para montar o comando.
    #[serde(skip)]
    #[ts(skip)]
    pub env_files: Vec<String>,
    pub services: Vec<ComposeService>,
    pub containers: usize,
    pub running: usize,
    /// Algum container do projeto é protegido (a instalação do NetMonitor):
    /// só `pull` é aceito, para o projeto não derrubar a própria central.
    pub protected: bool,
}

impl ComposeProject {
    #[must_use]
    pub fn has_service(&self, name: &str) -> bool {
        self.services.iter().any(|service| service.name == name)
    }
}

/// Uma label do compose com vários caminhos separados por vírgula.
fn label_list(container: &DockerContainerSummary, label: &str) -> Vec<String> {
    container
        .labels
        .get(label)
        .map(|files| {
            files
                .split(',')
                .map(str::trim)
                .filter(|file| !file.is_empty())
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// Agrupa os containers pelas labels do compose. Containers sem diretório de
/// trabalho conhecido ficam de fora: sem ele não há como executar o CLI.
#[must_use]
pub fn projects(containers: &[DockerContainerSummary]) -> Vec<ComposeProject> {
    let mut grouped: BTreeMap<String, ComposeProject> = BTreeMap::new();
    for container in containers {
        let Some(name) = container
            .labels
            .get(PROJECT_LABEL)
            .filter(|v| !v.is_empty())
        else {
            continue;
        };
        let Some(working_dir) = container
            .labels
            .get(WORKING_DIR_LABEL)
            .filter(|v| !v.is_empty())
        else {
            continue;
        };
        let project = grouped
            .entry(name.clone())
            .or_insert_with(|| ComposeProject {
                name: name.clone(),
                working_dir: working_dir.clone(),
                config_files: label_list(container, CONFIG_FILES_LABEL),
                env_files: label_list(container, ENV_FILE_LABEL),
                services: Vec::new(),
                containers: 0,
                running: 0,
                protected: false,
            });
        project.protected |= is_protected(&container.labels) || is_current_container(&container.id);
        let running = usize::from(container.state == "running");
        project.containers += 1;
        project.running += running;
        if let Some(name) = container.labels.get(SERVICE_LABEL) {
            match project
                .services
                .iter_mut()
                .find(|service| &service.name == name)
            {
                Some(service) => {
                    service.containers += 1;
                    service.running += running;
                }
                None => project.services.push(ComposeService {
                    name: name.clone(),
                    containers: 1,
                    running,
                }),
            }
        }
    }
    let mut output: Vec<_> = grouped.into_values().collect();
    for project in &mut output {
        project.services.sort_by(|a, b| a.name.cmp(&b.name));
    }
    output
}

/// Argumentos do CLI (`docker <args>`). Nunca passa por shell: cada item é
/// um argumento, então nome de projeto ou serviço não vira injeção.
///
/// # Errors
///
/// `Validation` para projeto inexistente, serviço desconhecido ou `down` de
/// um serviço só (o compose não tem essa operação).
pub fn build_args(
    known: &[ComposeProject],
    request: &ComposeRequest,
) -> Result<Vec<String>, DockerError> {
    let project = known
        .iter()
        .find(|project| project.name == request.project)
        .ok_or_else(|| {
            DockerError::Validation("Projeto compose não encontrado neste host".into())
        })?;
    if project.protected && request.action != ComposeAction::Pull {
        return Err(DockerError::Forbidden(
            "Projeto da instalação NetMonitor: ações de compose derrubariam a própria central"
                .into(),
        ));
    }
    if let Some(service) = &request.service {
        if !project.has_service(service) {
            return Err(DockerError::Validation(
                "Serviço não pertence ao projeto compose".into(),
            ));
        }
        if request.action == ComposeAction::Down {
            return Err(DockerError::Validation(
                "`down` age sobre o projeto inteiro; para um serviço use stop".into(),
            ));
        }
    }

    let mut args = vec![
        "compose".to_string(),
        "--project-name".to_string(),
        project.name.clone(),
        "--project-directory".to_string(),
        project.working_dir.clone(),
    ];
    for file in &project.config_files {
        args.push("--file".into());
        args.push(file.clone());
    }
    // Sem eles o compose recriaria os serviços com as variáveis vazias.
    for file in &project.env_files {
        args.push("--env-file".into());
        args.push(if file.starts_with('/') {
            file.clone()
        } else {
            format!("{}/{file}", project.working_dir.trim_end_matches('/'))
        });
    }
    match request.action {
        ComposeAction::Pull => args.push("pull".into()),
        ComposeAction::Up => args.extend(["up".into(), "--detach".into()]),
        ComposeAction::Restart => args.push("restart".into()),
        ComposeAction::Stop => args.push("stop".into()),
        ComposeAction::Down => args.push("down".into()),
    }
    if let Some(service) = &request.service {
        // `--` separa opções de nomes: um serviço chamado `-v` não vira flag.
        args.push("--".into());
        args.push(service.clone());
    }
    Ok(args)
}

/// Recusa trocar a versão de um projeto do deploy contínuo por aqui: a tag da
/// imagem só existe no ambiente do deploy, e sem ela o compose subiria outra
/// versão (`latest`) sem registro.
///
/// # Errors
///
/// `409` para `up` e `pull` de um projeto que é alvo de deploy neste host.
pub async fn refuse_deploy_target<C: ConnectionTrait>(
    db: &C,
    probe_id: i64,
    request: &ComposeRequest,
) -> AppResult<()> {
    if !matches!(request.action, ComposeAction::Up | ComposeAction::Pull) {
        return Ok(());
    }
    let targets = deploy_targets::Entity::find()
        .filter(deploy_targets::Column::ProbeId.eq(probe_id))
        .filter(deploy_targets::Column::Project.eq(request.project.as_str()))
        .count(db)
        .await?;
    if targets > 0 {
        return Err(AppError::conflict(format!(
            "O projeto {} é atualizado pelo deploy contínuo: publique ou volte uma versão na tela \
             Deploys",
            request.project
        )));
    }
    Ok(())
}

/// Executa a ação no host desta Engine: confere o CLI, descobre o projeto
/// pelas labels, monta os argumentos e repassa a saída como progresso.
///
/// # Errors
///
/// `Unsupported` sem o CLI; as recusas de [`build_args`]; as de [`run`].
pub async fn execute(
    engine: &dyn DockerEngine,
    request: &ComposeRequest,
    progress: &Progress,
) -> Result<DockerActionResponse, DockerError> {
    availability()
        .await
        .map_err(|reason| DockerError::Unsupported(format!("Compose indisponível: {reason}")))?;
    let containers = engine::list_containers(engine).await?;
    let args = build_args(&projects(&containers), request)?;
    run(args, request, progress).await
}

/// Se o CLI com o plugin compose existe neste host.
pub async fn availability() -> Result<String, String> {
    let (ok, version) = super::cli::capture(
        "docker",
        &["compose", "version", "--short"],
        None,
        VERSION_TIMEOUT,
    )
    .await
    .map_err(|_| "CLI docker indisponível ou não respondeu".to_string())?;
    if ok {
        Ok(version)
    } else {
        Err("plugin docker compose indisponível".to_string())
    }
}

/// Executa o CLI e repassa cada linha de saída como progresso.
///
/// # Errors
///
/// `Unavailable` quando o CLI não existe ou estoura o tempo; `Validation`
/// com as últimas linhas quando o compose termina com erro.
pub async fn run(
    args: Vec<String>,
    request: &ComposeRequest,
    progress: &Progress,
) -> Result<DockerActionResponse, DockerError> {
    let outcome = Cli::new("docker", &args, RUN_TIMEOUT).run(progress).await?;
    let target = request.service.as_ref().map_or_else(
        || request.project.clone(),
        |service| format!("{}/{service}", request.project),
    );
    if outcome.success {
        Ok(DockerActionResponse {
            success: true,
            message: format!("compose {} concluído em {target}.", request.action.label()),
        })
    } else {
        Err(DockerError::Validation(format!(
            "compose {} falhou em {target}: {}",
            request.action.label(),
            outcome.summary()
        )))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn container(project: &str, service: &str, state: &str) -> DockerContainerSummary {
        DockerContainerSummary {
            id: format!("{project}-{service}"),
            names: vec![format!("/{project}-{service}-1")],
            image: "img".into(),
            image_id: String::new(),
            state: state.into(),
            status: String::new(),
            labels: HashMap::from([
                (PROJECT_LABEL.to_string(), project.to_string()),
                (WORKING_DIR_LABEL.to_string(), format!("/srv/{project}")),
                (
                    CONFIG_FILES_LABEL.to_string(),
                    format!("/srv/{project}/compose.yml,/srv/{project}/compose.prod.yml"),
                ),
                (SERVICE_LABEL.to_string(), service.to_string()),
            ]),
            ports: Vec::new(),
            created: 0,
            project_name: Some(project.into()),
            protected: false,
        }
    }

    fn known() -> Vec<ComposeProject> {
        projects(&[
            container("portal", "web", "running"),
            container("portal", "db", "exited"),
            container("erp", "api", "running"),
        ])
    }

    #[test]
    fn agrupa_projetos_pelas_labels() {
        let projects = known();
        assert_eq!(projects.len(), 2);
        let portal = projects
            .iter()
            .find(|p| p.name == "portal")
            .expect("portal");
        let services: Vec<_> = portal
            .services
            .iter()
            .map(|service| (service.name.as_str(), service.running))
            .collect();
        assert_eq!(services, vec![("db", 0), ("web", 1)]);
        assert_eq!((portal.containers, portal.running), (2, 1));
        assert_eq!(portal.config_files.len(), 2);
    }

    #[test]
    fn linhas_de_comando_do_compose() {
        let known = known();
        let cases = [
            ("portal", ComposeAction::Pull, None),
            ("portal", ComposeAction::Up, None),
            ("portal", ComposeAction::Up, Some("web")),
            ("portal", ComposeAction::Restart, Some("db")),
            ("erp", ComposeAction::Stop, None),
            ("erp", ComposeAction::Down, None),
        ];
        let rendered: Vec<String> = cases
            .iter()
            .map(|(project, action, service)| {
                build_args(
                    &known,
                    &ComposeRequest {
                        project: (*project).into(),
                        action: *action,
                        service: service.map(ToString::to_string),
                    },
                )
                .expect("args")
                .join(" ")
            })
            .collect();
        insta::assert_snapshot!(rendered.join("\n"));
    }

    #[test]
    fn env_file_do_projeto_acompanha_o_comando() {
        let mut web = container("portal", "web", "running");
        web.labels.insert(
            ENV_FILE_LABEL.into(),
            "/etc/portal/prod.env,extra.env".into(),
        );
        let request = ComposeRequest {
            project: "portal".into(),
            action: ComposeAction::Up,
            service: None,
        };
        let line = build_args(&projects(&[web]), &request)
            .expect("args")
            .join(" ");
        assert!(
            line.ends_with(
                "--env-file /etc/portal/prod.env --env-file /srv/portal/extra.env up --detach"
            ),
            "{line}"
        );
    }

    #[test]
    fn projeto_da_instalacao_so_aceita_pull() {
        let mut central = container("netmonitor", "netmonitor", "running");
        central.labels.insert(
            crate::docker::protection::PROTECTED_LABEL.into(),
            "true".into(),
        );
        let known = projects(&[central, container("netmonitor", "ollaya", "running")]);
        assert!(known[0].protected);
        let request = |action| ComposeRequest {
            project: "netmonitor".into(),
            action,
            service: None,
        };
        assert!(build_args(&known, &request(ComposeAction::Pull)).is_ok());
        for action in [
            ComposeAction::Up,
            ComposeAction::Restart,
            ComposeAction::Stop,
            ComposeAction::Down,
        ] {
            assert!(matches!(
                build_args(&known, &request(action)),
                Err(DockerError::Forbidden(_))
            ));
        }
    }

    #[test]
    fn recusa_projeto_servico_ou_down_parcial_invalidos() {
        let known = known();
        let request = |project: &str, action, service: Option<&str>| ComposeRequest {
            project: project.into(),
            action,
            service: service.map(ToString::to_string),
        };
        assert!(build_args(&known, &request("outro", ComposeAction::Up, None)).is_err());
        assert!(build_args(&known, &request("portal", ComposeAction::Up, Some("api"))).is_err());
        assert!(build_args(&known, &request("portal", ComposeAction::Down, Some("web"))).is_err());
    }
}
