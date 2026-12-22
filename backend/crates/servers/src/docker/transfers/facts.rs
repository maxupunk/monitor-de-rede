//! O que a conferência e a reconstrução precisam saber dos dois hosts.
//!
//! Só leitura, pelos traits de sempre ([`DockerHost`]): a listagem e o
//! `inspect` dos containers, das imagens, dos volumes e das redes; a
//! arquitetura; a política anunciada pelo agente; e a prontidão da raiz das
//! stacks do destino. Um host fora do ar não é erro aqui — é um item de
//! bloqueio na conferência.

use std::collections::{BTreeMap, BTreeSet};

use loco_rs::app::AppContext;
use serde_json::Value;

use netmonitor_core::shared::errors::{AppError, AppResult};

use super::{
    plan::{HostFacts, TargetFacts},
    synthesis::SourceFacts,
    TransferKind,
};
use crate::docker::{
    compose::PROJECT_LABEL,
    engine,
    hosts::{self, DockerHost, HostKey},
    protection::is_current_container,
    DockerError,
};

fn engine_error(error: DockerError) -> AppError {
    AppError::service_unavailable(error.to_string())
}

/// O host como a tela de hosts o vê, mais a arquitetura quando ele responde.
///
/// # Errors
///
/// Banco.
pub async fn host(ctx: &AppContext, key: HostKey) -> AppResult<HostFacts> {
    let key_text = key.to_string();
    let view = hosts::list(ctx)
        .await?
        .into_iter()
        .find(|view| view.key == key_text)
        .ok_or_else(|| AppError::not_found("Servidor Docker não encontrado"))?;
    let architecture = if view.online {
        match hosts::resolve(ctx, key) {
            Ok(host) => host.engine.status_raw().await.ok().and_then(|raw| {
                raw.info
                    .get("Architecture")
                    .and_then(Value::as_str)
                    .map(ToString::to_string)
            }),
            Err(_) => None,
        }
    } else {
        None
    };
    Ok(HostFacts {
        key: view.key,
        name: view.name,
        online: view.online,
        docker: view.docker_available,
        compose: view.compose_available,
        policy: view.policy,
        architecture,
    })
}

fn named(items: Vec<Value>) -> BTreeMap<String, Value> {
    items
        .into_iter()
        .filter_map(|item| {
            let name = item.get("Name").and_then(Value::as_str)?.to_string();
            Some((name, item))
        })
        .collect()
}

pub(in crate::docker) fn volume_list(raw: Value) -> Vec<Value> {
    match raw {
        Value::Array(items) => items,
        Value::Object(mut object) => match object.remove("Volumes") {
            Some(Value::Array(items)) => items,
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

/// A origem: os containers do projeto (ou o container), com tudo o que a
/// reconstrução lê, e se algum deles é da instalação NetMonitor.
///
/// # Errors
///
/// `404` quando o projeto ou o container não existe; `503` sem a Engine.
pub async fn source(
    host: &DockerHost,
    kind: TransferKind,
    source_ref: &str,
) -> AppResult<(SourceFacts, bool)> {
    let engine = host.engine.as_ref();
    let listed = engine::list_containers(engine)
        .await
        .map_err(engine_error)?;
    let selected: Vec<_> = listed
        .iter()
        .filter(|container| match kind {
            TransferKind::Project => {
                container.labels.get(PROJECT_LABEL).map(String::as_str) == Some(source_ref)
            }
            TransferKind::Container => {
                (source_ref.len() >= 12
                    && source_ref.bytes().all(|b| b.is_ascii_hexdigit())
                    && container.id.starts_with(source_ref))
                    || container
                        .names
                        .iter()
                        .any(|name| name.trim_start_matches('/') == source_ref)
            }
        })
        .collect();
    if selected.is_empty() {
        return Err(AppError::not_found(match kind {
            TransferKind::Project => format!("Projeto {source_ref} não encontrado na origem"),
            TransferKind::Container => format!("Container {source_ref} não encontrado na origem"),
        }));
    }
    if kind == TransferKind::Container && selected.len() > 1 {
        return Err(AppError::validation(
            "Mais de um container corresponde: use o nome exato",
        ));
    }
    let protected = selected
        .iter()
        .any(|container| container.protected || is_current_container(&container.id));
    let mut containers = Vec::with_capacity(selected.len());
    for summary in &selected {
        containers.push(
            engine
                .inspect_container_raw(&summary.id)
                .await
                .map_err(engine_error)?,
        );
    }
    let image_ids: BTreeSet<String> = containers
        .iter()
        .filter_map(|container| container.get("Image").and_then(Value::as_str))
        .map(ToString::to_string)
        .collect();
    let mut images = BTreeMap::new();
    for id in image_ids {
        if let Ok(image) = engine.inspect_image_raw(&id).await {
            images.insert(id, image);
        }
    }
    let volumes = named(volume_list(
        engine.list_volumes_raw().await.map_err(engine_error)?,
    ));
    let networks = named(engine.list_networks_raw().await.map_err(engine_error)?);
    Ok((
        SourceFacts {
            project: (kind == TransferKind::Project).then(|| source_ref.to_string()),
            containers,
            images,
            volumes,
            networks,
        },
        protected,
    ))
}

/// O destino: o que já roda lá, os volumes e redes que existem e a raiz das
/// stacks. Fora do ar, só o que a tela de hosts sabe.
///
/// # Errors
///
/// Banco.
pub async fn target(ctx: &AppContext, key: HostKey, project: &str) -> AppResult<TargetFacts> {
    let host_facts = host(ctx, key).await?;
    let mut facts = TargetFacts {
        host: host_facts,
        ..TargetFacts::default()
    };
    if !facts.host.online {
        return Ok(facts);
    }
    let Ok(host) = hosts::resolve(ctx, key) else {
        facts.host.online = false;
        return Ok(facts);
    };
    let engine = host.engine.as_ref();
    let (containers, volumes, networks, readiness) = tokio::join!(
        engine::list_containers(engine),
        engine.list_volumes_raw(),
        engine.list_networks_raw(),
        host.stacks.stack_readiness(project),
    );
    facts.containers = containers.map_err(engine_error)?;
    facts.volumes = volume_list(volumes.map_err(engine_error)?)
        .iter()
        .filter_map(|volume| volume.get("Name").and_then(Value::as_str))
        .map(ToString::to_string)
        .collect();
    facts.networks = networks
        .map_err(engine_error)?
        .iter()
        .filter_map(|network| network.get("Name").and_then(Value::as_str))
        .map(ToString::to_string)
        .collect();
    facts.readiness = readiness.ok();
    Ok(facts)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn listagem_de_volumes_aceita_os_dois_formatos() {
        let wrapped = json!({ "Volumes": [{ "Name": "a" }], "Warnings": [] });
        assert_eq!(volume_list(wrapped).len(), 1);
        assert_eq!(volume_list(json!([{ "Name": "b" }])).len(), 1);
        assert!(volume_list(json!(null)).is_empty());
        let by_name = named(vec![json!({ "Name": "x" }), json!({ "Id": "sem-nome" })]);
        assert_eq!(by_name.keys().collect::<Vec<_>>(), vec!["x"]);
    }
}
