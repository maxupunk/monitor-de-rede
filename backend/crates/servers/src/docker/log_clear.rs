//! Limpeza real do arquivo de log de containers com driver `json-file`.

use std::path::{Component, Path};

use bollard::{
    container::{Config, CreateContainerOptions, WaitContainerOptions},
    models::{HostConfig, Mount, MountTypeEnum},
};
use futures::StreamExt;

use crate::views::docker::DockerActionResponse;

use super::{
    call, call_within, client,
    lifecycle_guard::{refuse_auto_remove, ContainerTurn},
    protection::{is_current_container, is_protected},
    remove_helper, volume_export, DockerError, LIFECYCLE_TIMEOUT,
};

const LOG_MOUNT_POINT: &str = "/docker-log";
/// `$1` é o id do container. Os rotacionados (`max-file`) também saem: a
/// Engine os lê junto com o atual.
const CLEAR_SCRIPT: &str = r#"cd /docker-log || exit 1
[ ! -f "$1-json.log" ] || : > "$1-json.log" || exit 1
rm -f -- "$1-json.log".*"#;
const HELPER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

struct LogTarget {
    id: String,
    /// A pasta do container na Engine, só com o que é dele.
    dir: String,
    running: bool,
}

pub async fn clear(id: &str) -> Result<DockerActionResponse, DockerError> {
    let client = client()?;
    let inspected = call(client.inspect_container(id, None)).await?;
    let target = log_target(&inspected)?;
    let _turn = ContainerTurn::acquire(&target.id, inspected.name.as_deref().unwrap_or(id))?;

    // O pull não pode ampliar a indisponibilidade do container alvo.
    volume_export::ensure_image(&client).await?;

    if target.running {
        call_within(LIFECYCLE_TIMEOUT, client.stop_container(id, None)).await?;
    }

    let clear_result = clear_with_helper(&client, &target).await;
    let restore_result = if target.running {
        call_within(
            LIFECYCLE_TIMEOUT,
            client.start_container::<String>(id, None),
        )
        .await
    } else {
        Ok(())
    };

    if restore_result.is_err() {
        return Err(DockerError::Engine);
    }
    clear_result?;

    Ok(DockerActionResponse {
        success: true,
        message: if target.running {
            "Logs removidos da Docker Engine; o container foi reiniciado.".to_string()
        } else {
            "Logs removidos da Docker Engine.".to_string()
        },
    })
}

fn log_target(
    inspected: &bollard::models::ContainerInspectResponse,
) -> Result<LogTarget, DockerError> {
    let driver = inspected
        .host_config
        .as_ref()
        .and_then(|config| config.log_config.as_ref())
        .and_then(|config| config.typ.as_deref())
        .unwrap_or_default();
    if driver != "json-file" {
        return Err(DockerError::Validation(format!(
            "A limpeza real de logs exige o driver json-file; este container usa {driver}"
        )));
    }
    if inspected
        .state
        .as_ref()
        .and_then(|state| state.paused)
        .unwrap_or(false)
    {
        return Err(DockerError::Validation(
            "Despause o container antes de limpar os logs".to_string(),
        ));
    }
    refuse_auto_remove(&serde_json::to_value(inspected).map_err(|_| DockerError::Engine)?)?;

    let id = inspected.id.as_deref().ok_or(DockerError::Engine)?;
    if is_current_container(id) {
        return Err(DockerError::Forbidden(
            "Os logs do container que executa o NetMonitor não podem ser apagados por esta interface"
                .to_string(),
        ));
    }
    if inspected
        .config
        .as_ref()
        .and_then(|config| config.labels.as_ref())
        .is_some_and(is_protected)
    {
        return Err(DockerError::Forbidden(
            "Container protegido da instalação NetMonitor: a ação derrubaria a central".to_string(),
        ));
    }
    let path = inspected.log_path.as_deref().ok_or_else(|| {
        DockerError::Validation("A Docker Engine não informou o arquivo de log".to_string())
    })?;

    Ok(LogTarget {
        id: id.to_string(),
        dir: log_dir(id, path)?,
        running: inspected
            .state
            .as_ref()
            .and_then(|state| state.running)
            .unwrap_or(false),
    })
}

/// A pasta do log, só quando é mesmo a do container: o auxiliar escreve nela.
fn log_dir(id: &str, value: &str) -> Result<String, DockerError> {
    let path = Path::new(value);
    let expected_name = format!("{id}-json.log");
    let valid = value.starts_with('/')
        && !value.chars().any(char::is_control)
        && !path
            .components()
            .any(|component| matches!(component, Component::ParentDir))
        && path.file_name().and_then(|name| name.to_str()) == Some(expected_name.as_str());
    path.parent()
        .filter(|dir| valid && dir.file_name().and_then(|name| name.to_str()) == Some(id))
        .and_then(Path::to_str)
        .map(ToString::to_string)
        .ok_or_else(|| {
            DockerError::Validation(
                "O caminho de logs informado pela Docker Engine não é seguro".to_string(),
            )
        })
}

async fn clear_with_helper(client: &bollard::Docker, log: &LogTarget) -> Result<(), DockerError> {
    let created = call(client.create_container(
        Some(CreateContainerOptions {
            name: format!("netmonitor-log-clear-{}", uuid::Uuid::new_v4()),
            platform: None,
        }),
        Config {
            image: Some(volume_export::EXPORT_IMAGE.to_string()),
            cmd: Some(vec![
                "sh".to_string(),
                "-c".to_string(),
                CLEAR_SCRIPT.to_string(),
                "sh".to_string(),
                log.id.clone(),
            ]),
            host_config: Some(HostConfig {
                cap_drop: Some(vec!["ALL".to_string()]),
                network_mode: Some("none".to_string()),
                readonly_rootfs: Some(true),
                security_opt: Some(vec!["no-new-privileges:true".to_string()]),
                mounts: Some(vec![Mount {
                    target: Some(LOG_MOUNT_POINT.to_string()),
                    source: Some(log.dir.clone()),
                    typ: Some(MountTypeEnum::BIND),
                    read_only: Some(false),
                    ..Default::default()
                }]),
                ..Default::default()
            }),
            ..Default::default()
        },
    ))
    .await?;
    if created.id.is_empty() {
        return Err(DockerError::Engine);
    }
    if let Err(error) = call(client.start_container::<String>(&created.id, None)).await {
        remove_helper(&created.id).await;
        return Err(error);
    }

    let mut wait = client.wait_container(&created.id, None::<WaitContainerOptions<String>>);
    let result = tokio::time::timeout(HELPER_TIMEOUT, wait.next())
        .await
        .ok()
        .flatten()
        .and_then(Result::ok);
    let succeeded = result.is_some_and(|result| result.status_code == 0);
    remove_helper(&created.id).await;
    if !succeeded {
        return Err(DockerError::Engine);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aceita_somente_o_json_log_do_container_inspecionado() {
        let id = "a".repeat(64);
        assert_eq!(
            log_dir(
                &id,
                &format!("/var/lib/docker/containers/{id}/{id}-json.log")
            )
            .expect("pasta"),
            format!("/var/lib/docker/containers/{id}")
        );
        assert!(log_dir(&id, "/etc/passwd").is_err());
        assert!(log_dir(&id, &format!("/tmp/../{id}-json.log")).is_err());
        assert!(
            log_dir(&id, &format!("/var/log/{id}-json.log")).is_err(),
            "pasta que não é só do container"
        );
    }

    #[test]
    fn recusa_container_protegido_da_instalacao() {
        use std::collections::HashMap;
        let id = "b".repeat(64);
        let inspected = bollard::models::ContainerInspectResponse {
            id: Some(id.clone()),
            log_path: Some(format!("/var/lib/docker/containers/{id}/{id}-json.log")),
            host_config: Some(HostConfig {
                log_config: Some(bollard::models::HostConfigLogConfig {
                    typ: Some("json-file".to_string()),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            config: Some(bollard::models::ContainerConfig {
                labels: Some(HashMap::from([(
                    super::super::protection::PROTECTED_LABEL.to_string(),
                    "true".to_string(),
                )])),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(matches!(
            log_target(&inspected),
            Err(DockerError::Forbidden(_))
        ));
    }
}
