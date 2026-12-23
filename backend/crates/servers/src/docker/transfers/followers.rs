//! O que acompanha a origem e precisa ir junto para o destino (ADR 026 §5):
//! os monitores de container que vigiam os containers dela e o alvo do
//! deploy contínuo que a publica.
//!
//! A migração não cria um segundo dono: depois do destino no ar, o operador
//! aponta, num clique, os monitores e o alvo para o destino. Antes disso, o
//! próximo deploy ainda iria para a origem e os monitores ainda olhariam para
//! ela.

use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, EntityTrait,
    IntoActiveModel, QueryFilter, Set,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use ts_rs::TS;

use netmonitor_core::{
    models::{
        _entities::{deploy_applications, deploy_targets, monitors},
        docker_transfers,
    },
    shared::{errors::AppResult, transaction::begin_write},
};

use super::{repository, TransferKind, TransferSpec};
use crate::{container_monitor::CONTAINER_MONITOR, docker::hosts::HostKey};

/// Um monitor de container que vigia a origem.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(
    export,
    export_to = "../../frontend/src/bindings/",
    rename = "DockerTransferMonitor"
)]
pub struct FollowerMonitor {
    #[ts(type = "number")]
    pub id: i64,
    pub name: String,
    pub container: String,
    /// O container que ele passa a vigiar no destino.
    pub target_container: String,
}

/// O alvo do deploy contínuo que publica a origem.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(
    export,
    export_to = "../../frontend/src/bindings/",
    rename = "DockerTransferDeployTarget"
)]
pub struct FollowerTarget {
    #[ts(type = "number")]
    pub id: i64,
    pub name: String,
    pub application: String,
}

/// O que ainda aponta para a origem.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(
    export,
    export_to = "../../frontend/src/bindings/",
    rename = "DockerTransferFollowers"
)]
pub struct Followers {
    pub monitors: Vec<FollowerMonitor>,
    pub deploy_targets: Vec<FollowerTarget>,
}

impl Followers {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.monitors.is_empty() && self.deploy_targets.is_empty()
    }

    /// Junta `newer`; o mesmo item anotado antes é substituído.
    fn merge(&mut self, newer: &Self) {
        self.monitors
            .retain(|old| newer.monitors.iter().all(|new| new.id != old.id));
        self.monitors.extend(newer.monitors.iter().cloned());
        self.deploy_targets
            .retain(|old| newer.deploy_targets.iter().all(|new| new.id != old.id));
        self.deploy_targets
            .extend(newer.deploy_targets.iter().cloned());
    }
}

/// O nome que um container da origem ganha no destino: o padrão do compose
/// (`projeto-servico-1`) acompanha o projeto renomeado; um `container_name`
/// próprio fica igual.
#[must_use]
pub fn target_container_name(source_project: &str, target_project: &str, name: &str) -> String {
    for separator in ['-', '_'] {
        let prefix = format!("{source_project}{separator}");
        if let Some(rest) = name.strip_prefix(&prefix) {
            if rest
                .rsplit_once(separator)
                .is_some_and(|(_, number)| number.bytes().all(|b| b.is_ascii_digit()))
            {
                return format!("{target_project}{separator}{rest}");
            }
        }
    }
    name.to_string()
}

fn monitored_container(monitor: &monitors::Model) -> Option<String> {
    monitor
        .configuration
        .get("container")
        .and_then(Value::as_str)
        .map(ToString::to_string)
}

/// O container da origem que o monitor vigia (pelo nome ou pelo id).
fn source_match<'a>(spec: &'a TransferSpec, watched: &str) -> Option<&'a str> {
    let watched = watched.trim_start_matches('/');
    spec.containers
        .iter()
        .find(|container| {
            container.name == watched || (watched.len() >= 12 && container.id.starts_with(watched))
        })
        .map(|container| container.name.as_str())
}

fn agent_of(key: &str) -> AppResult<i64> {
    Ok(key.parse::<HostKey>()?.probe_id())
}

/// O projeto da origem; vazio num container avulso.
fn source_project_of(transfer: &docker_transfers::Model) -> AppResult<String> {
    Ok(match TransferKind::parse(&transfer.kind)? {
        TransferKind::Project => transfer.source_ref.clone(),
        TransferKind::Container => String::new(),
    })
}

/// Os monitores de container do servidor `agent` que `destination` reconhece:
/// do container vigiado para o que ele passa a vigiar.
async fn monitors_on<C: ConnectionTrait>(
    db: &C,
    agent: i64,
    destination: impl Fn(&str) -> Option<String>,
) -> AppResult<Vec<FollowerMonitor>> {
    Ok(monitors::Entity::find()
        .filter(monitors::Column::Type.eq(CONTAINER_MONITOR))
        .filter(monitors::Column::ProbeId.eq(agent))
        .all(db)
        .await?
        .into_iter()
        .filter_map(|monitor| {
            let container = monitored_container(&monitor)?;
            Some(FollowerMonitor {
                id: monitor.id,
                name: monitor.name.clone(),
                target_container: destination(&container)?,
                container,
            })
        })
        .collect())
}

/// O que ainda aponta para a origem desta migração.
///
/// # Errors
///
/// Banco.
pub async fn of<C: ConnectionTrait>(
    db: &C,
    transfer: &docker_transfers::Model,
) -> AppResult<Followers> {
    let spec = repository::spec_of(transfer)?;
    let source_agent = agent_of(&transfer.source_host_key)?;
    let source_project = source_project_of(transfer)?;
    let monitors = monitors_on(db, source_agent, |watched| {
        source_match(&spec, watched)
            .map(|name| target_container_name(&source_project, &transfer.target_project, name))
    })
    .await?;
    let deploy_targets = if source_project.is_empty() {
        Vec::new()
    } else {
        deploy_targets_of(db, &transfer.source_host_key, &source_project).await?
    };
    Ok(Followers {
        monitors,
        deploy_targets,
    })
}

/// Os alvos do deploy contínuo que publicam `project` no host `host_key`.
///
/// # Errors
///
/// Banco ou chave de host inválida.
pub async fn deploy_targets_of<C: ConnectionTrait>(
    db: &C,
    host_key: &str,
    project: &str,
) -> AppResult<Vec<FollowerTarget>> {
    let targets = deploy_targets::Entity::find()
        .filter(deploy_targets::Column::ProbeId.eq(agent_of(host_key)?))
        .filter(deploy_targets::Column::Project.eq(project))
        .all(db)
        .await?;
    let mut output = Vec::with_capacity(targets.len());
    for target in targets {
        let application = deploy_applications::Entity::find_by_id(target.application_id)
            .one(db)
            .await?
            .map(|application| application.name)
            .unwrap_or_default();
        output.push(FollowerTarget {
            id: target.id,
            name: target.name,
            application,
        });
    }
    Ok(output)
}

/// Aponta para o destino os monitores e o alvo do deploy que acompanhavam a
/// origem, numa transação, e anota na migração o que mudou: só isso volta se
/// ela for desfeita. Devolve o que mudou.
///
/// # Errors
///
/// Banco.
pub async fn repoint(
    db: &DatabaseConnection,
    transfer: &docker_transfers::Model,
) -> AppResult<Followers> {
    let followers = of(db, transfer).await?;
    if followers.is_empty() {
        return Ok(followers);
    }
    let source_agent = agent_of(&transfer.source_host_key)?;
    let target_agent = agent_of(&transfer.target_host_key)?;
    let source_project = source_project_of(transfer)?;
    let txn = begin_write(db).await?;
    let mut moved = Followers::default();
    for follower in followers.monitors {
        let from = (source_agent, follower.container.as_str());
        let to = (target_agent, follower.target_container.as_str());
        if move_monitor(&txn, follower.id, from, to).await? {
            moved.monitors.push(follower);
        }
    }
    for follower in followers.deploy_targets {
        let from = (source_agent, source_project.as_str());
        let to = (target_agent, transfer.target_project.as_str());
        if move_deploy_target(&txn, follower.id, from, to).await? {
            moved.deploy_targets.push(follower);
        }
    }
    let mut spec = repository::spec_of(&repository::find(&txn, transfer.id).await?)?;
    spec.moved.merge(&moved);
    repository::save_spec(&txn, transfer.id, &spec).await?;
    txn.commit().await?;
    Ok(moved)
}

/// O que aconteceu com quem acompanhava, quando a migração foi desfeita.
#[derive(Debug, Default)]
pub struct PointedBack {
    pub back: Followers,
    /// Alvos de deploy que seguem no destino que saiu do ar: não foi a
    /// migração que os pôs lá, ou a origem já tem outro no lugar.
    pub left: Vec<FollowerTarget>,
}

/// O contrário de [`repoint`], quando a migração é desfeita: o destino saiu do
/// ar, e o que **ela** levou para ele volta à origem — senão os monitores
/// acusariam queda e o próximo deploy recriaria o destino. O que o operador
/// criou para o destino (um alvo de homologação sobre um clone) fica: levá-lo
/// à origem publicaria a homologação na produção.
///
/// # Errors
///
/// Banco.
pub async fn point_back(
    db: &DatabaseConnection,
    transfer: &docker_transfers::Model,
) -> AppResult<PointedBack> {
    let source_agent = agent_of(&transfer.source_host_key)?;
    let target_agent = agent_of(&transfer.target_host_key)?;
    let source_project = source_project_of(transfer)?;
    let txn = begin_write(db).await?;
    // Relida: o `repoint` pode ter anotado depois da leitura de quem chama.
    let moved = repository::spec_of(&repository::find(&txn, transfer.id).await?)?.moved;
    let mut back = Followers::default();
    for follower in moved.monitors {
        let from = (target_agent, follower.target_container.as_str());
        let to = (source_agent, follower.container.as_str());
        if move_monitor(&txn, follower.id, from, to).await? {
            back.monitors.push(follower);
        }
    }
    let source_is_free = source_project.is_empty()
        || deploy_targets_of(&txn, &transfer.source_host_key, &source_project)
            .await?
            .is_empty();
    if source_is_free {
        for follower in moved.deploy_targets {
            let from = (target_agent, transfer.target_project.as_str());
            let to = (source_agent, source_project.as_str());
            if move_deploy_target(&txn, follower.id, from, to).await? {
                back.deploy_targets.push(follower);
            }
        }
    }
    let left = deploy_targets_of(&txn, &transfer.target_host_key, &transfer.target_project).await?;
    txn.commit().await?;
    Ok(PointedBack { back, left })
}

/// Leva o monitor de `(servidor, container)` para outro, se ele ainda é o de
/// `from`: o operador pode tê-lo editado.
async fn move_monitor<C: ConnectionTrait>(
    db: &C,
    id: i64,
    from: (i64, &str),
    to: (i64, &str),
) -> AppResult<bool> {
    let Some(monitor) = monitors::Entity::find_by_id(id).one(db).await? else {
        return Ok(false);
    };
    if monitor.probe_id != Some(from.0) || monitored_container(&monitor).as_deref() != Some(from.1)
    {
        return Ok(false);
    }
    let mut configuration = monitor.configuration.clone();
    if let Some(object) = configuration.as_object_mut() {
        object.insert("container".to_string(), Value::String(to.1.to_string()));
    }
    let mut active = monitor.into_active_model();
    active.probe_id = Set(Some(to.0));
    active.configuration = Set(configuration);
    active.update(db).await?;
    Ok(true)
}

/// Leva o alvo de `(servidor, projeto)` para outro, se ele ainda é o de `from`.
async fn move_deploy_target<C: ConnectionTrait>(
    db: &C,
    id: i64,
    from: (i64, &str),
    to: (i64, &str),
) -> AppResult<bool> {
    let Some(target) = deploy_targets::Entity::find_by_id(id).one(db).await? else {
        return Ok(false);
    };
    if target.probe_id != Some(from.0) || target.project != from.1 {
        return Ok(false);
    }
    let mut active = target.into_active_model();
    active.probe_id = Set(Some(to.0));
    active.project = Set(to.1.to_string());
    active.update(db).await?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nome_padrao_acompanha_o_projeto_renomeado() {
        assert_eq!(
            target_container_name("sgc", "sgc-novo", "sgc-db-1"),
            "sgc-novo-db-1"
        );
        assert_eq!(
            target_container_name("sgc", "novo", "sgc_api_2"),
            "novo_api_2"
        );
        assert_eq!(
            target_container_name("sgc", "novo", "meu-banco"),
            "meu-banco"
        );
        assert_eq!(target_container_name("", "novo", "avulso"), "avulso");
    }

    #[test]
    fn monitor_casa_pelo_nome_ou_pelo_id() {
        let spec = TransferSpec {
            containers: vec![super::super::SourceContainer {
                id: "0123456789abcdef".into(),
                name: "sgc-db-1".into(),
                service: "db".into(),
                restart: "always".into(),
                running: true,
            }],
            ..TransferSpec::default()
        };
        assert_eq!(source_match(&spec, "/sgc-db-1"), Some("sgc-db-1"));
        assert_eq!(source_match(&spec, "0123456789ab"), Some("sgc-db-1"));
        assert_eq!(source_match(&spec, "0123"), None, "id curto demais");
        assert_eq!(source_match(&spec, "outro"), None);
    }
}
