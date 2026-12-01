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
    let source_project = match TransferKind::parse(&transfer.kind)? {
        TransferKind::Project => transfer.source_ref.clone(),
        TransferKind::Container => String::new(),
    };
    let monitors = monitors::Entity::find()
        .filter(monitors::Column::Type.eq(CONTAINER_MONITOR))
        .filter(monitors::Column::ProbeId.eq(source_agent))
        .all(db)
        .await?
        .into_iter()
        .filter_map(|monitor| {
            let watched = monitored_container(&monitor)?;
            let name = source_match(&spec, &watched)?;
            Some(FollowerMonitor {
                id: monitor.id,
                name: monitor.name.clone(),
                container: watched,
                target_container: target_container_name(
                    &source_project,
                    &transfer.target_project,
                    name,
                ),
            })
        })
        .collect();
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
/// origem, numa transação. Devolve o que mudou.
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
    let target_agent = agent_of(&transfer.target_host_key)?;
    let txn = begin_write(db).await?;
    for follower in &followers.monitors {
        let Some(monitor) = monitors::Entity::find_by_id(follower.id).one(&txn).await? else {
            continue;
        };
        let mut configuration = monitor.configuration.clone();
        if let Some(object) = configuration.as_object_mut() {
            object.insert(
                "container".to_string(),
                Value::String(follower.target_container.clone()),
            );
        }
        let mut active = monitor.into_active_model();
        active.probe_id = Set(Some(target_agent));
        active.configuration = Set(configuration);
        active.update(&txn).await?;
    }
    for follower in &followers.deploy_targets {
        let Some(target) = deploy_targets::Entity::find_by_id(follower.id)
            .one(&txn)
            .await?
        else {
            continue;
        };
        let mut active = target.into_active_model();
        active.probe_id = Set(Some(target_agent));
        active.project = Set(transfer.target_project.clone());
        active.update(&txn).await?;
    }
    txn.commit().await?;
    Ok(followers)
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
