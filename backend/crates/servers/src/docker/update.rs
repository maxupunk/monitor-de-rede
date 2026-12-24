//! Atualização de imagem e recriação de container com rollback.
//!
//! O fluxo é o mesmo de ferramentas como o Watchtower, só que com um único
//! alvo e sem deixar nada pela metade:
//!
//! 1. baixa a tag atual da imagem;
//! 2. se a imagem não mudou, para por aí;
//! 3. renomeia o container antigo para `<nome>-old-<ts>` e o para;
//! 4. cria o novo com a mesma configuração (volumes anônimos incluídos) e o
//!    mesmo nome, reconecta as redes e o inicia;
//! 5. espera o healthcheck, quando existe;
//! 6. só então remove o antigo — sem apagar volumes.
//!
//! Qualquer falha a partir do passo 3 desfaz o que foi feito: o novo sai, o
//! antigo volta ao nome e ao estado originais. Se a volta deu certo é
//! conferido na Engine e relatado em [`RollbackState`].

use std::{collections::HashMap, time::Duration};

use agent_protocol::docker::{
    projects::ProjectOperation,
    stacks::RegistryAuth,
    updates::{
        registry_matches, validate_registry_auth, ContainerUpdateOutcome, ContainerUpdateRequest,
    },
};
use bollard::{
    auth::DockerCredentials,
    container::{
        Config, CreateContainerOptions, RemoveContainerOptions, RenameContainerOptions,
        StopContainerOptions,
    },
    image::{CreateImageOptions, TagImageOptions},
    models::EndpointSettings,
    network::ConnectNetworkOptions,
};
use futures::StreamExt;
use serde_json::{Map, Value};

use crate::views::docker::DockerActionResponse;

use super::{
    call, client,
    compose::PROJECT_LABEL,
    helper_call, image_defaults,
    lifecycle_guard::{refuse_auto_remove, ContainerTurn},
    maintenance::Progress,
    project_turn::ProjectTurn,
    protection::{is_current_container, is_protected_inspect},
    source::{DockerEngine, LocalEngine},
    stability::{self, Verdict},
    to_completion, DockerError,
};

const PULL_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const PULL_IDLE_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const HEALTH_STEP: Duration = Duration::from_secs(2);
const CONTAINER_NETWORK: &str = "container:";

/// Como terminou a tentativa de devolver o container original.
///
/// Vai ao progresso como uma linha exata, a última antes do erro: o canal do
/// agente já a leva, sem mudar o protocolo. Quem precisa saber (a execução de
/// uma atualização) usa [`RollbackState::reported`]; sem linha, nada foi
/// desfeito ou o agente é antigo — em nenhum dos casos há prova da volta.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RollbackState {
    Restored,
    NotRestored,
}

impl RollbackState {
    const ALL: [Self; 2] = [Self::Restored, Self::NotRestored];

    #[must_use]
    pub const fn line(self) -> &'static str {
        match self {
            Self::Restored => "Atualização desfeita: o container original está de volta.",
            Self::NotRestored => "Atualização não desfeita: o container original não voltou.",
        }
    }

    /// O que o agente relatou nas linhas de progresso de uma atualização.
    #[must_use]
    pub fn reported<S: AsRef<str>>(lines: &[S]) -> Option<Self> {
        lines.iter().rev().find_map(|line| {
            Self::ALL
                .into_iter()
                .find(|state| state.line() == line.as_ref())
        })
    }
}

/// O que o recreate precisa saber do container atual, já decidido.
#[derive(Debug, Clone, PartialEq)]
pub struct RecreatePlan {
    pub name: String,
    pub image: String,
    pub image_id: String,
    pub running: bool,
    /// Corpo de criação no formato da Engine (`Config` + `HostConfig` +
    /// `NetworkingConfig` com a primeira rede).
    pub create_body: Value,
    /// Redes além da primeira: a Engine só aceita uma no create em APIs antigas.
    pub extra_networks: Vec<(String, Value)>,
}

/// Monta o plano a partir do `inspect` cru. Função pura: é aqui que mora a
/// regra de "o que é preservado", e é isso que os testes fixam. `old_image` é
/// o `inspect` da imagem em uso; sem ela não há como separar o que o
/// container herdou, e tudo é mantido.
///
/// # Errors
///
/// `Validation` quando o container não referencia uma tag que possa ser
/// baixada (imagem por id) ou quando o inspect vem incompleto.
pub fn recreate_plan(
    inspect: &Value,
    old_image: Option<&Value>,
) -> Result<RecreatePlan, DockerError> {
    let id = inspect
        .get("Id")
        .and_then(Value::as_str)
        .ok_or(DockerError::Engine)?;
    let name = inspect
        .get("Name")
        .and_then(Value::as_str)
        .map(|name| name.trim_start_matches('/').to_string())
        .filter(|name| !name.is_empty())
        .ok_or(DockerError::Engine)?;
    let config = inspect
        .get("Config")
        .and_then(Value::as_object)
        .ok_or(DockerError::Engine)?;
    let image = config
        .get("Image")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if image.is_empty() || image.starts_with("sha256:") {
        return Err(DockerError::Validation(
            "O container foi criado a partir de um id de imagem, sem tag para atualizar".into(),
        ));
    }
    let image_id = inspect
        .get("Image")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let running = inspect
        .pointer("/State/Running")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let short_id: String = id.chars().take(12).collect();
    let mut body = match old_image {
        Some(image) => image_defaults::own_config(inspect, image)?,
        None => config.clone(),
    };
    // O Docker usa o id curto como hostname padrão: copiá-lo faria o novo
    // container se apresentar com o nome do antigo.
    if body.get("Hostname").and_then(Value::as_str) == Some(short_id.as_str()) {
        body.remove("Hostname");
    }
    body.insert("Image".into(), Value::String(image.clone()));

    let mut host_config = inspect
        .get("HostConfig")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    preserve_anonymous_volumes(inspect, &mut host_config);
    let network_mode = host_config
        .get("NetworkMode")
        .and_then(Value::as_str)
        .unwrap_or("default")
        .to_string();
    if network_mode.starts_with(CONTAINER_NETWORK) {
        // São do dono da rede: a Engine recusa o create que os declare.
        for field in ["Hostname", "Domainname", "ExposedPorts", "MacAddress"] {
            body.remove(field);
        }
    }
    body.insert("HostConfig".into(), Value::Object(host_config));

    let (first, extra_networks) = endpoints(inspect, &network_mode, &short_id);
    if let Some((network, endpoint)) = first {
        let mut endpoints = Map::new();
        endpoints.insert(network, endpoint);
        body.insert(
            "NetworkingConfig".into(),
            serde_json::json!({ "EndpointsConfig": endpoints }),
        );
    }

    Ok(RecreatePlan {
        name,
        image,
        image_id,
        running,
        create_body: Value::Object(body),
        extra_networks,
    })
}

/// Volume anônimo ganharia um volume **novo e vazio** no recreate. Montá-lo
/// explicitamente pelo nome preserva os dados.
fn preserve_anonymous_volumes(inspect: &Value, host_config: &mut Map<String, Value>) {
    let mounted: Vec<(&str, &str, bool)> = inspect
        .get("Mounts")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|mount| mount.get("Type").and_then(Value::as_str) == Some("volume"))
        .filter_map(|mount| {
            Some((
                mount.get("Destination").and_then(Value::as_str)?,
                mount.get("Name").and_then(Value::as_str)?,
                !mount.get("RW").and_then(Value::as_bool).unwrap_or(true),
            ))
        })
        .collect();

    // Declarado sem origem (`--mount type=volume,target=/dados`, `- /dados`
    // no compose): o nome que a Engine deu só aparece em `Mounts`.
    for mount in host_config
        .get_mut("Mounts")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object_mut)
    {
        let is_volume = mount.get("Type").and_then(Value::as_str) == Some("volume");
        let has_source = mount
            .get("Source")
            .and_then(Value::as_str)
            .is_some_and(|source| !source.is_empty());
        if !is_volume || has_source {
            continue;
        }
        let target = mount.get("Target").and_then(Value::as_str);
        let name = mounted
            .iter()
            .find(|(destination, ..)| Some(*destination) == target)
            .map(|(_, name, _)| (*name).to_string());
        if let Some(name) = name {
            mount.insert("Source".into(), Value::String(name));
        }
    }

    let declared: Vec<String> = host_config
        .get("Binds")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter_map(|bind| bind.split(':').nth(1).map(ToString::to_string))
        .chain(
            host_config
                .get("Mounts")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|mount| mount.get("Target").and_then(Value::as_str))
                .map(ToString::to_string),
        )
        .collect();
    let anonymous: Vec<Value> = mounted
        .iter()
        .filter(|(target, name, _)| {
            let is_anonymous = name.len() == 64 && name.chars().all(|c| c.is_ascii_hexdigit());
            is_anonymous && !declared.iter().any(|path| path == target)
        })
        .map(|(target, name, read_only)| {
            serde_json::json!({
                "Type": "volume",
                "Source": name,
                "Target": target,
                "ReadOnly": read_only,
            })
        })
        .collect();
    if anonymous.is_empty() {
        return;
    }
    let mounts = host_config
        .entry("Mounts")
        .or_insert_with(|| Value::Array(Vec::new()));
    if let Value::Array(items) = mounts {
        items.extend(anonymous);
    } else {
        *mounts = Value::Array(anonymous);
    }
}

/// Os containers que usam a rede deste (`network_mode: service:x`). Recriá-lo
/// os deixaria presos a um id que não existe mais: sem rede e sem reiniciar.
fn network_dependents(containers: &[Value], id: &str, name: &str) -> Vec<String> {
    containers
        .iter()
        .filter(|container| {
            container
                .pointer("/HostConfig/NetworkMode")
                .and_then(Value::as_str)
                .and_then(|mode| mode.strip_prefix(CONTAINER_NETWORK))
                .is_some_and(|owner| owner == name || (owner.len() >= 12 && id.starts_with(owner)))
        })
        .map(|container| {
            container
                .pointer("/Names/0")
                .or_else(|| container.get("Id"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim_start_matches('/')
                .to_string()
        })
        .collect()
}

fn refuse_network_owner(containers: &[Value], id: &str, name: &str) -> Result<(), DockerError> {
    let dependents = network_dependents(containers, id, name);
    if dependents.is_empty() {
        return Ok(());
    }
    Err(DockerError::Validation(format!(
        "{name} empresta a rede dele a {}: recriá-lo os deixaria sem rede. Atualize o projeto \
         inteiro pelo Compose (baixar imagens e aplicar), que recria todos juntos",
        dependents.join(", ")
    )))
}

type Endpoint = (String, Value);

/// Endpoints a recriar. Só a configuração declarada viaja; IP, MAC e ids são
/// atribuídos de novo pela Engine.
fn endpoints(
    inspect: &Value,
    network_mode: &str,
    short_id: &str,
) -> (Option<Endpoint>, Vec<Endpoint>) {
    if matches!(network_mode, "host" | "none") || network_mode.starts_with(CONTAINER_NETWORK) {
        return (None, Vec::new());
    }
    let mut networks: Vec<Endpoint> = inspect
        .pointer("/NetworkSettings/Networks")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .map(|(name, endpoint)| {
            let aliases: Vec<Value> = endpoint
                .get("Aliases")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|alias| alias.as_str() != Some(short_id))
                .cloned()
                .collect();
            let mut settings = Map::new();
            if !aliases.is_empty() {
                settings.insert("Aliases".into(), Value::Array(aliases));
            }
            for key in ["IPAMConfig", "Links", "DriverOpts"] {
                if let Some(value) = endpoint.get(key).filter(|value| !value.is_null()) {
                    settings.insert(key.into(), value.clone());
                }
            }
            (name.clone(), Value::Object(settings))
        })
        .collect();
    // A rede do `NetworkMode` vai no create; as demais, depois.
    networks.sort_by_key(|(name, _)| (name != network_mode, name.clone()));
    let mut iter = networks.into_iter();
    let first = iter.next();
    (first, iter.collect())
}

/// Converte [`RegistryAuth`] no cabeçalho `X-Registry-Auth` da Engine, só se
/// a credencial pertencer ao mesmo registry da imagem (ADR 030).
fn docker_credentials(
    image: &str,
    auth: Option<&RegistryAuth>,
) -> Result<Option<DockerCredentials>, DockerError> {
    let Some(auth) = auth else {
        return Ok(None);
    };
    validate_registry_auth(auth)?;
    if !registry_matches(image, &auth.registry) {
        return Err(DockerError::Validation(format!(
            "A credencial de '{}' não corresponde ao registry da imagem '{image}'",
            auth.registry
        )));
    }
    Ok(Some(DockerCredentials {
        username: Some(auth.username.clone()),
        password: Some(auth.secret.expose().to_string()),
        serveraddress: Some(auth.registry.clone()),
        ..Default::default()
    }))
}

/// Separa `repo` e `tag` de uma imagem de container para o `tag_image` do
/// revert. Recusa referências fixadas por digest (`@sha256:`).
fn split_repo_tag(image: &str) -> Result<(String, String), DockerError> {
    let image = image.trim();
    if image.is_empty() || image.contains('@') {
        return Err(DockerError::Validation(
            "O container usa imagem fixada por digest; não há tag para reverter".into(),
        ));
    }
    let slash = image.rfind('/').map_or(0, |at| at + 1);
    let (repo, tag) = match image[slash..].rfind(':') {
        Some(at) => (&image[..slash + at], &image[slash + at + 1..]),
        None => (image, "latest"),
    };
    if repo.is_empty() || tag.is_empty() {
        return Err(DockerError::Validation(format!(
            "Tag de imagem inválida: '{image}'"
        )));
    }
    Ok((repo.to_string(), tag.to_string()))
}

/// A referência para o pull. Sem tag, a Engine baixaria **todas** as do
/// repositório: quem acrescenta o `latest` é o CLI, não a API.
fn pull_reference(image: &str) -> Result<String, DockerError> {
    if image.contains('@') {
        return Ok(image.to_string());
    }
    let (repo, tag) = split_repo_tag(image)?;
    Ok(format!("{repo}:{tag}"))
}

/// Converte `404` do inspect local da versão anterior em mensagem clara.
fn map_revert_inspect<T>(result: Result<T, DockerError>) -> Result<T, DockerError> {
    match result {
        Err(DockerError::NotFound) => Err(DockerError::Validation(
            "A versão anterior já foi removida do host".into(),
        )),
        other => other,
    }
}

/// Baixa a imagem relatando o progresso da Engine. Quando `auth` é informada,
/// vai só no cabeçalho `X-Registry-Auth` (nunca em disco) e só se o registry
/// corresponder à imagem.
///
/// # Errors
///
/// `Unavailable` por timeout; `Validation` quando a tag ou a credencial são
/// inválidas ou a Engine recusa o pull.
pub async fn pull_image(
    image: &str,
    auth: Option<&RegistryAuth>,
    progress: &Progress,
) -> Result<DockerActionResponse, DockerError> {
    let image = image.trim();
    if image.is_empty() || image.chars().any(char::is_control) || image.len() > 255 {
        return Err(DockerError::Validation("Imagem inválida".into()));
    }
    let credentials = docker_credentials(image, auth)?;
    let reference = pull_reference(image)?;
    let client = client()?;
    let _ = progress.send(format!("Baixando {image}…"));
    let pull = async {
        let mut stream = client.create_image(
            Some(CreateImageOptions {
                from_image: reference.as_str(),
                ..Default::default()
            }),
            None,
            credentials,
        );
        loop {
            let next = tokio::time::timeout(PULL_IDLE_TIMEOUT, stream.next())
                .await
                .map_err(|_| DockerError::Unavailable)?;
            let Some(item) = next else { break };
            let info = item.map_err(|error| match error {
                bollard::errors::Error::DockerResponseServerError { message, .. } => {
                    DockerError::Validation(format!("A Engine recusou o pull: {message}"))
                }
                bollard::errors::Error::DockerStreamError { error } => {
                    DockerError::Validation(format!("A Engine recusou o pull: {error}"))
                }
                _ => DockerError::Engine,
            })?;
            if let Some(error) = info.error {
                return Err(DockerError::Validation(format!("Falha no pull: {error}")));
            }
            if let Some(line) = progress_line(
                info.id.as_deref(),
                info.status.as_deref(),
                info.progress.as_deref(),
            ) {
                let _ = progress.send(line);
            }
        }
        Ok::<(), DockerError>(())
    };
    tokio::time::timeout(PULL_TIMEOUT, pull)
        .await
        .map_err(|_| DockerError::Unavailable)??;
    Ok(DockerActionResponse {
        success: true,
        message: format!("Imagem {image} atualizada."),
    })
}

fn progress_line(id: Option<&str>, status: Option<&str>, progress: Option<&str>) -> Option<String> {
    let status = status?.trim();
    if status.is_empty() {
        return None;
    }
    let mut line = String::new();
    if let Some(id) = id.filter(|id| !id.is_empty()) {
        line.push_str(id);
        line.push_str(": ");
    }
    line.push_str(status);
    if let Some(progress) = progress.filter(|progress| !progress.is_empty()) {
        line.push(' ');
        line.push_str(progress);
    }
    Some(line)
}

/// Atualiza o container para a versão atual da sua tag ou reverte para uma
/// imagem local (`request.revert_to`).
///
/// # Errors
///
/// Propaga falhas da Engine depois de restaurar o container original.
#[allow(clippy::too_many_lines)]
pub async fn update_container(
    request: &ContainerUpdateRequest,
    progress: &Progress,
) -> Result<ContainerUpdateOutcome, DockerError> {
    request.validate()?;
    let id = request.id.trim();
    let client = client()?;
    let read = || async {
        serde_json::to_value(call(client.inspect_container(id, None)).await?)
            .map_err(|_| DockerError::Engine)
    };
    let mut inspect = read().await?;
    // A vez do projeto vale até o fim da troca; a espera por ela pode ser longa,
    // e a configuração é relida depois.
    let project_turn = match inspect
        .pointer("/Config/Labels")
        .and_then(|labels| labels.get(PROJECT_LABEL))
        .and_then(Value::as_str)
    {
        Some(project) => {
            let turn = ProjectTurn::acquire(project, ProjectOperation::Update).await;
            inspect = read().await?;
            Some(turn)
        }
        None => None,
    };
    let full_id = inspect
        .get("Id")
        .and_then(Value::as_str)
        .unwrap_or(id)
        .to_string();
    if is_current_container(&full_id) {
        return Err(DockerError::Forbidden(
            "O container que executa o NetMonitor não pode se recriar".into(),
        ));
    }
    if is_protected_inspect(&inspect) {
        return Err(DockerError::Forbidden(
            "Container protegido da instalação NetMonitor: a ação derrubaria a central".into(),
        ));
    }
    refuse_auto_remove(&inspect)?;
    let old_image = match inspect.get("Image").and_then(Value::as_str) {
        Some(image) => match LocalEngine.inspect_image_raw(image).await {
            Ok(image) => Some(image),
            Err(DockerError::NotFound) => None,
            Err(error) => return Err(error),
        },
        None => None,
    };
    let plan = recreate_plan(&inspect, old_image.as_ref())?;
    let turn = ContainerTurn::acquire(&full_id, &plan.name)?;
    refuse_network_owner(
        &LocalEngine.list_containers_raw().await?,
        &full_id,
        &plan.name,
    )?;

    let (target_image, retag_rollback) = if let Some(revert_to) = request.revert_to.as_deref() {
        let (repo, tag) = split_repo_tag(&plan.image)?;
        let local = map_revert_inspect(call(client.inspect_image(revert_to)).await)?;
        if local.id.as_deref() == Some(plan.image_id.as_str()) {
            let _ = progress.send("O container já usa a versão solicitada da imagem.".into());
            return Ok(ContainerUpdateOutcome {
                message: format!(
                    "{} já usa a versão solicitada de {}.",
                    plan.name, plan.image
                ),
                name: plan.name,
                image: plan.image,
                changed: false,
                previous_image_id: plan.image_id.clone(),
                image_id: plan.image_id,
                repo_digests: local.repo_digests.unwrap_or_default(),
            });
        }
        let _ = progress.send(format!(
            "Reetiquetando versão anterior para {}…",
            plan.image
        ));
        call(client.tag_image(
            revert_to,
            Some(TagImageOptions {
                repo: repo.as_str(),
                tag: tag.as_str(),
            }),
        ))
        .await?;
        (local, Some((repo, tag)))
    } else {
        pull_image(&plan.image, request.registry.as_ref(), progress).await?;
        let pulled = call(client.inspect_image(&plan.image)).await?;
        if pulled.id.as_deref() == Some(plan.image_id.as_str()) {
            let _ = progress.send("A imagem já está na versão mais recente.".into());
            return Ok(ContainerUpdateOutcome {
                message: format!(
                    "{} já usa a versão mais recente de {}.",
                    plan.name, plan.image
                ),
                name: plan.name,
                image: plan.image,
                changed: false,
                previous_image_id: plan.image_id.clone(),
                image_id: plan.image_id,
                repo_digests: pulled.repo_digests.unwrap_or_default(),
            });
        }
        (pulled, None)
    };

    // Daqui em diante não há meio-termo: se quem pediu desistir (prazo do
    // pedido), a troca ou a volta ainda termina.
    let new_id = {
        let (full_id, plan, progress) = (full_id, plan.clone(), progress.clone());
        to_completion(async move {
            let _turns = (turn, project_turn);
            replace_or_restore(&client, &full_id, &plan, retag_rollback.as_ref(), &progress).await
        })
        .await?
    };
    let short_id: String = new_id.chars().take(12).collect();
    let message = if request.revert_to.is_some() {
        format!(
            "{} revertido para a versão anterior de {} ({short_id}).",
            plan.name, plan.image
        )
    } else {
        format!(
            "{} recriado com a imagem atual de {} ({short_id}).",
            plan.name, plan.image
        )
    };
    Ok(ContainerUpdateOutcome {
        name: plan.name,
        image: plan.image,
        changed: true,
        previous_image_id: plan.image_id,
        image_id: target_image.id.unwrap_or_default(),
        repo_digests: target_image.repo_digests.unwrap_or_default(),
        message,
    })
}

/// Troca o container; qualquer falha devolve o original.
async fn replace_or_restore(
    client: &bollard::Docker,
    original_id: &str,
    plan: &RecreatePlan,
    retag_rollback: Option<&(String, String)>,
    progress: &Progress,
) -> Result<String, DockerError> {
    // O pull pode ter levado minutos: quem parou o container nesse meio (uma
    // migração, o operador) não pode vê-lo voltar.
    let current =
        serde_json::to_value(helper_call(client.inspect_container(original_id, None)).await?)
            .map_err(|_| DockerError::Engine)?;
    let plan = &as_it_is_now(plan, &current);
    let (error, created) = match replace(client, original_id, plan, progress).await {
        Ok(new_id) => {
            let _ = progress.send("Removendo o container anterior…".into());
            // Sem `v: true`: volumes nomeados e anônimos agora pertencem ao novo.
            if let Err(error) = force_remove(client, original_id).await {
                tracing::warn!(%error, container = original_id, "falha ao remover container antigo após atualização");
            }
            return Ok(new_id);
        }
        Err(failure) => failure,
    };
    let restored = rollback(
        client,
        original_id,
        plan,
        created.as_deref(),
        retag_rollback,
        progress,
    )
    .await;
    let state = if restored.is_ok() {
        RollbackState::Restored
    } else {
        RollbackState::NotRestored
    };
    let _ = progress.send(state.line().into());
    Err(match restored {
        Ok(()) => error,
        Err(reason) => DockerError::Validation(format!(
            "{error}. O container original não voltou: {reason}"
        )),
    })
}

/// O plano com o que pode ter mudado desde que foi montado: se roda e a política
/// de reinício.
fn as_it_is_now(plan: &RecreatePlan, current: &Value) -> RecreatePlan {
    let mut plan = plan.clone();
    plan.running = current
        .pointer("/State/Running")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if let (Some(policy), Some(host_config)) = (
        current.pointer("/HostConfig/RestartPolicy"),
        plan.create_body
            .get_mut("HostConfig")
            .and_then(Value::as_object_mut),
    ) {
        host_config.insert("RestartPolicy".into(), policy.clone());
    }
    plan
}

async fn replace(
    client: &bollard::Docker,
    original_id: &str,
    plan: &RecreatePlan,
    progress: &Progress,
) -> Result<String, (DockerError, Option<String>)> {
    let backup = format!("{}-old-{}", plan.name, chrono::Utc::now().timestamp());
    let _ = progress.send(format!("Renomeando {} para {backup}…", plan.name));
    helper_call(client.rename_container(original_id, RenameContainerOptions { name: backup }))
        .await
        .map_err(|error| (error, None))?;
    if plan.running {
        let _ = progress.send("Parando o container atual…".into());
        helper_call(client.stop_container(original_id, None::<StopContainerOptions>))
            .await
            .map_err(|error| (error, None))?;
    }
    create_and_start(client, plan, progress).await
}

async fn force_remove(client: &bollard::Docker, id: &str) -> Result<(), DockerError> {
    helper_call(client.remove_container(
        id,
        Some(RemoveContainerOptions {
            force: true,
            ..Default::default()
        }),
    ))
    .await
}

/// Depois de um create sem resposta: a Engine pode tê-lo concluído, e o
/// container ficaria com o nome que o original precisa de volta. Só vale para
/// falta de resposta — num conflito, o dono do nome é de outra pessoa.
async fn created_anyway(
    client: &bollard::Docker,
    plan: &RecreatePlan,
    error: &DockerError,
) -> Option<String> {
    if !matches!(error, DockerError::Unavailable) {
        return None;
    }
    helper_call(client.inspect_container(&plan.name, None))
        .await
        .ok()?
        .id
}

async fn create_and_start(
    client: &bollard::Docker,
    plan: &RecreatePlan,
    progress: &Progress,
) -> Result<String, (DockerError, Option<String>)> {
    let config: Config<String> = serde_json::from_value(plan.create_body.clone())
        .map_err(|_| (DockerError::Engine, None))?;
    let _ = progress.send(format!("Criando {} com a nova imagem…", plan.name));
    let created = match helper_call(client.create_container(
        Some(CreateContainerOptions {
            name: plan.name.clone(),
            platform: None,
        }),
        config,
    ))
    .await
    {
        Ok(created) => created,
        Err(error) => {
            let leftover = created_anyway(client, plan, &error).await;
            return Err((error, leftover));
        }
    };
    let new_id = created.id;
    for (network, endpoint) in &plan.extra_networks {
        let endpoint: EndpointSettings =
            serde_json::from_value(endpoint.clone()).unwrap_or_default();
        helper_call(client.connect_network(
            network,
            ConnectNetworkOptions {
                container: new_id.clone(),
                endpoint_config: endpoint,
            },
        ))
        .await
        .map_err(|error| (error, Some(new_id.clone())))?;
    }
    if plan.running {
        let _ = progress.send("Iniciando o novo container…".into());
        helper_call(client.start_container::<String>(&new_id, None))
            .await
            .map_err(|error| (error, Some(new_id.clone())))?;
        wait_stable(client, &new_id, progress)
            .await
            .map_err(|error| (error, Some(new_id.clone())))?;
    }
    Ok(new_id)
}

/// Espera o container se firmar ([`stability::judge`]).
async fn wait_stable(
    client: &bollard::Docker,
    id: &str,
    progress: &Progress,
) -> Result<(), DockerError> {
    let started = tokio::time::Instant::now();
    let _ = progress.send("Conferindo se o novo container ficou de pé…".into());
    loop {
        let inspect = serde_json::to_value(helper_call(client.inspect_container(id, None)).await?)
            .map_err(|_| DockerError::Engine)?;
        match stability::judge(&inspect, started.elapsed()) {
            Verdict::Ready => return Ok(()),
            Verdict::Failed(reason) => return Err(DockerError::Validation(reason.into())),
            Verdict::Wait => tokio::time::sleep(HEALTH_STEP).await,
        }
    }
}

/// O original está com o nome dele e rodando, se rodava? `Err` diz o que há.
fn check_restored(inspect: &Value, plan: &RecreatePlan) -> Result<(), String> {
    let name = inspect
        .get("Name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim_start_matches('/');
    let running = inspect
        .pointer("/State/Running")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let state = if running { "rodando" } else { "parado" };
    if name != plan.name {
        return Err(format!("ele está {state}, com o nome {name}"));
    }
    if plan.running && !running {
        return Err("ele está parado; inicie-o e veja o log dele".into());
    }
    Ok(())
}

/// Tenta devolver o original e confere na Engine como ficou: o que vale é o
/// estado final, não cada passo.
async fn rollback(
    client: &bollard::Docker,
    original_id: &str,
    plan: &RecreatePlan,
    created: Option<&str>,
    retag_rollback: Option<&(String, String)>,
    progress: &Progress,
) -> Result<(), String> {
    let _ = progress.send("Falha na atualização; desfazendo…".into());
    if let Some((repo, tag)) = retag_rollback {
        if let Err(error) = call(client.tag_image(
            &plan.image_id,
            Some(TagImageOptions {
                repo: repo.as_str(),
                tag: tag.as_str(),
            }),
        ))
        .await
        {
            tracing::warn!(%error, image = %plan.image, "rollback: falha ao restaurar tag da imagem original");
        }
    }
    if let Some(created) = created {
        if let Err(error) = force_remove(client, created).await {
            tracing::error!(%error, container = created, "rollback: falha ao remover container novo");
        }
    }
    let inspect = || async {
        let inspected = helper_call(client.inspect_container(original_id, None)).await;
        inspected
            .map_err(|error| error.to_string())
            .and_then(|value| serde_json::to_value(value).map_err(|error| error.to_string()))
    };
    let renamed = inspect().await?.get("Name").and_then(Value::as_str)
        != Some(format!("/{}", plan.name).as_str());
    if renamed {
        if let Err(error) = helper_call(client.rename_container(
            original_id,
            RenameContainerOptions {
                name: plan.name.clone(),
            },
        ))
        .await
        {
            tracing::error!(%error, container = original_id, target_name = %plan.name, "rollback: falha ao restaurar nome original");
        }
    }
    if plan.running {
        if let Err(error) = helper_call(client.start_container::<String>(original_id, None)).await {
            tracing::error!(%error, container = original_id, "rollback: falha ao reiniciar container original");
        }
    }
    check_restored(&inspect().await?, plan)
}

/// Rótulos que o novo container herda do antigo; exposto para os testes.
#[must_use]
pub fn labels(plan: &RecreatePlan) -> HashMap<String, String> {
    plan.create_body
        .get("Labels")
        .and_then(Value::as_object)
        .map(|labels| {
            labels
                .iter()
                .filter_map(|(key, value)| value.as_str().map(|value| (key.clone(), value.into())))
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn inspect() -> Value {
        json!({
            "Id": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
            "Name": "/web",
            "Image": "sha256:antiga",
            "State": { "Running": true },
            "Config": {
                "Hostname": "0123456789ab",
                "Image": "nginx:alpine",
                "Env": ["TZ=America/Sao_Paulo"],
                "Labels": { "com.docker.compose.project": "portal" }
            },
            "HostConfig": {
                "NetworkMode": "portal_default",
                "Binds": ["/srv/html:/usr/share/nginx/html:ro"],
                "RestartPolicy": { "Name": "unless-stopped" }
            },
            "Mounts": [
                { "Type": "bind", "Source": "/srv/html", "Destination": "/usr/share/nginx/html", "RW": false },
                { "Type": "volume", "Name": "a".repeat(64), "Destination": "/var/cache/nginx", "RW": true },
                { "Type": "volume", "Name": "dados", "Destination": "/dados", "RW": true }
            ],
            "NetworkSettings": {
                "Networks": {
                    "portal_default": { "Aliases": ["web", "0123456789ab"], "IPAddress": "172.18.0.2" },
                    "monitoramento": { "Aliases": null, "IPAMConfig": { "IPv4Address": "10.9.0.5" } }
                }
            }
        })
    }

    #[test]
    fn plano_preserva_configuracao_e_descarta_o_que_e_dinamico() {
        let plan = recreate_plan(&inspect(), None).expect("plano");
        assert_eq!(plan.name, "web");
        assert_eq!(plan.image, "nginx:alpine");
        assert!(plan.running);
        let body = &plan.create_body;
        assert!(
            body.get("Hostname").is_none(),
            "hostname padrão não é copiado"
        );
        assert_eq!(body["Env"][0], "TZ=America/Sao_Paulo");
        assert_eq!(
            body["HostConfig"]["RestartPolicy"]["Name"],
            "unless-stopped"
        );
        assert_eq!(labels(&plan)["com.docker.compose.project"], "portal");

        let endpoint = &body["NetworkingConfig"]["EndpointsConfig"]["portal_default"];
        assert_eq!(
            endpoint["Aliases"],
            json!(["web"]),
            "alias do id antigo sai"
        );
        assert!(endpoint.get("IPAddress").is_none());
        assert_eq!(plan.extra_networks.len(), 1);
        assert_eq!(plan.extra_networks[0].0, "monitoramento");
        assert_eq!(
            plan.extra_networks[0].1["IPAMConfig"]["IPv4Address"],
            "10.9.0.5"
        );
    }

    #[test]
    fn o_que_parou_durante_o_pull_nao_volta_ligado() {
        let plan = recreate_plan(&inspect(), None).expect("plano");
        assert!(plan.running);
        let mut stopped = inspect();
        stopped["State"]["Running"] = json!(false);
        stopped["HostConfig"]["RestartPolicy"]["Name"] = json!("no");
        let now = as_it_is_now(&plan, &stopped);
        assert!(!now.running);
        assert_eq!(now.create_body["HostConfig"]["RestartPolicy"]["Name"], "no");
        assert_eq!(now.create_body["Env"], plan.create_body["Env"]);
    }

    #[test]
    fn volume_anonimo_e_montado_pelo_nome_para_nao_perder_dados() {
        let plan = recreate_plan(&inspect(), None).expect("plano");
        let mounts = plan.create_body["HostConfig"]["Mounts"]
            .as_array()
            .expect("mounts");
        assert_eq!(
            mounts.len(),
            1,
            "só o anônimo; bind e nomeado já estão declarados"
        );
        assert_eq!(mounts[0]["Source"], "a".repeat(64));
        assert_eq!(mounts[0]["Target"], "/var/cache/nginx");
        assert_eq!(mounts[0]["ReadOnly"], false);
    }

    #[test]
    fn volume_anonimo_declarado_sem_origem_recebe_o_nome() {
        let mut value = inspect();
        value["HostConfig"]["Mounts"] = json!([
            { "Type": "volume", "Target": "/var/cache/nginx" },
            { "Type": "volume", "Source": "dados", "Target": "/dados" },
            { "Type": "tmpfs", "Target": "/tmp" }
        ]);
        let plan = recreate_plan(&value, None).expect("plano");
        let mounts = &plan.create_body["HostConfig"]["Mounts"];
        assert_eq!(mounts.as_array().map(Vec::len), Some(3), "nada duplicado");
        assert_eq!(mounts[0]["Source"], "a".repeat(64));
        assert_eq!(mounts[1]["Source"], "dados");
        assert!(mounts[2].get("Source").is_none());
    }

    #[test]
    fn pull_sem_tag_nao_baixa_o_repositorio_inteiro() {
        for (image, expected) in [
            ("nginx", "nginx:latest"),
            ("nginx:alpine", "nginx:alpine"),
            (
                "registry.local:5000/acme/api",
                "registry.local:5000/acme/api:latest",
            ),
            ("acme/api@sha256:abc", "acme/api@sha256:abc"),
        ] {
            assert_eq!(pull_reference(image).expect(image), expected);
        }
    }

    #[test]
    fn dependente_da_rede_nao_leva_o_que_e_do_dono() {
        let mut value = inspect();
        value["HostConfig"]["NetworkMode"] = json!("container:fff");
        value["Config"]["Hostname"] = json!("vpn");
        value["Config"]["ExposedPorts"] = json!({ "80/tcp": {} });
        let body = recreate_plan(&value, None).expect("plano").create_body;
        assert!(body.get("Hostname").is_none());
        assert!(body.get("ExposedPorts").is_none());
    }

    #[test]
    fn dono_da_rede_com_dependentes_e_recusado() {
        let id = "ab".repeat(32);
        let containers = [
            json!({ "Names": ["/torrent"], "HostConfig": { "NetworkMode": format!("container:{id}") } }),
            json!({ "Names": ["/outro"], "HostConfig": { "NetworkMode": "bridge" } }),
        ];
        let error = refuse_network_owner(&containers, &id, "vpn").expect_err("tem dependente");
        assert!(error.to_string().contains("torrent"), "{error}");
        assert!(!error.to_string().contains("outro"), "{error}");
        assert!(refuse_network_owner(&containers, &"cd".repeat(32), "web").is_ok());
    }

    #[test]
    fn volta_do_original_e_conferida_e_relatada() {
        let plan = recreate_plan(&inspect(), None).expect("plano");
        let original =
            |name: &str, running: bool| json!({ "Name": name, "State": { "Running": running } });
        assert!(check_restored(&original("/web", true), &plan).is_ok());
        assert!(check_restored(&original("/web", false), &plan).is_err());
        let reason = check_restored(&original("/web-old-1", true), &plan).expect_err("nome");
        assert!(reason.contains("web-old-1"), "{reason}");

        for state in RollbackState::ALL {
            assert_eq!(
                RollbackState::reported(&["Baixando…", state.line()]),
                Some(state)
            );
        }
        assert_eq!(
            RollbackState::reported(&["Falha na atualização; restaurando o container original…"]),
            None,
            "tentativa não é prova"
        );
    }

    #[test]
    fn plano_vira_config_da_engine() {
        let plan = recreate_plan(&inspect(), None).expect("plano");
        let config: Config<String> =
            serde_json::from_value(plan.create_body).expect("config de criação");
        assert_eq!(config.image.as_deref(), Some("nginx:alpine"));
        assert!(config.host_config.is_some());
        assert!(config.networking_config.is_some());
    }

    #[test]
    fn rede_do_host_nao_leva_endpoints() {
        let mut value = inspect();
        value["HostConfig"]["NetworkMode"] = json!("host");
        let plan = recreate_plan(&value, None).expect("plano");
        assert!(plan.create_body.get("NetworkingConfig").is_none());
        assert!(plan.extra_networks.is_empty());
    }

    #[test]
    fn imagem_por_id_nao_tem_o_que_atualizar() {
        let mut value = inspect();
        value["Config"]["Image"] = json!("sha256:abc");
        assert!(matches!(
            recreate_plan(&value, None),
            Err(DockerError::Validation(_))
        ));
    }

    #[test]
    fn linha_de_progresso_junta_camada_estado_e_barra() {
        assert_eq!(
            progress_line(Some("abc"), Some("Downloading"), Some("[==>  ] 1MB/2MB")).as_deref(),
            Some("abc: Downloading [==>  ] 1MB/2MB")
        );
        assert_eq!(progress_line(None, Some(" "), None), None);
    }

    #[tokio::test]
    async fn credencial_errada_e_recusada_antes_do_pull() {
        use agent_protocol::docker::stacks::Secret;

        let wrong = RegistryAuth {
            registry: "ghcr.io".into(),
            username: "bot".into(),
            secret: Secret::new("segredo"),
        };
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let error = pull_image("nginx:alpine", Some(&wrong), &tx)
            .await
            .expect_err("devia recusar");
        assert!(matches!(error, DockerError::Validation(_)), "{error:?}");
    }

    #[test]
    fn credencial_que_casa_vira_cabecalho_da_engine() {
        use agent_protocol::docker::stacks::Secret;

        let auth = RegistryAuth {
            registry: "index.docker.io".into(),
            username: "bot".into(),
            secret: Secret::new("s3nh4"),
        };
        let creds = docker_credentials("nginx:alpine", Some(&auth))
            .expect("casa")
            .expect("credencial");
        assert_eq!(creds.username.as_deref(), Some("bot"));
        assert_eq!(creds.password.as_deref(), Some("s3nh4"));
        assert_eq!(creds.serveraddress.as_deref(), Some("index.docker.io"));
        assert!(docker_credentials("nginx:alpine", None).unwrap().is_none());
    }

    #[test]
    fn revert_sem_imagem_local_e_recusado_e_tags_sao_separadas() {
        let error = map_revert_inspect::<()>(Err(DockerError::NotFound)).expect_err("404");
        assert!(
            matches!(error, DockerError::Validation(ref msg) if msg.contains("removida do host")),
            "{error:?}"
        );
        assert_eq!(
            split_repo_tag("nginx").unwrap(),
            ("nginx".into(), "latest".into())
        );
        assert_eq!(
            split_repo_tag("nginx:alpine").unwrap(),
            ("nginx".into(), "alpine".into())
        );
        assert_eq!(
            split_repo_tag("registry.local:5000/acme/api:1.2").unwrap(),
            ("registry.local:5000/acme/api".into(), "1.2".into())
        );
        assert_eq!(
            split_repo_tag("registry.local:5000/acme/api").unwrap(),
            ("registry.local:5000/acme/api".into(), "latest".into())
        );
        assert!(split_repo_tag("ghcr.io/acme/api@sha256:abc").is_err());
    }
}
