//! O auxiliar da limpeza (ADR 032): um container efêmero da imagem
//! auxiliar do NetMonitor (`netmonitor-rsync`, a mesma da migração, entregue
//! pela central), **sem rede**, sem privilégio além de ler e apagar
//! arquivos, com o sistema de arquivos só para leitura e a pasta do projeto
//! montada em `/project` — e nada mais.
//!
//! Três scripts fixos, cada um com os caminhos como argumentos (nunca
//! interpolados no texto do script): listar pastas, ler os arquivos compose
//! e remover. Os caminhos já vêm validados ([`super::plan`]).

use std::time::Duration;

use bollard::{
    container::{
        AttachContainerOptions, Config, CreateContainerOptions, LogOutput, StartContainerOptions,
        WaitContainerOptions,
    },
    models::{HostConfig, HostConfigLogConfig, Mount, MountBindOptions, MountTypeEnum},
};
use futures::StreamExt;

use agent_protocol::docker::projects::HELPER_REPOSITORY;

use super::super::{call_within, client, helper_call, remove_helper, DockerError};

const MOUNT_POINT: &str = "/project";
/// O label que marca o auxiliar da limpeza.
const HELPER_LABEL: (&str, &str) = ("com.netmonitor.helper", "project-prune");
/// O label que a central grava na imagem auxiliar.
const IMAGE_LABEL: (&str, &str) = ("com.netmonitor.helper", "rsync");
/// Teto da saída lida do auxiliar.
const MAX_OUTPUT: usize = 16 * 1024 * 1024;
/// Linhas finais do `stderr` guardadas para a mensagem de erro.
const STDERR_TAIL: usize = 1024;

// A imagem auxiliar traz só o binário do BusyBox, sem os links dos applets:
// `rm` sozinho não existe lá.

/// Lista o conteúdo de cada pasta: `tipo\tKiB\tcaminho` e NUL; o link leva
/// mais um campo, para onde ele aponta.
const LIST_SCRIPT: &str = r#"cd /project || exit 3
for dir in "$@"; do
  [ -d "$dir" ] && [ ! -L "$dir" ] || continue
  for entry in "$dir"/* "$dir"/.[!.]* "$dir"/..?*; do
    [ -e "$entry" ] || [ -L "$entry" ] || continue
    if [ -L "$entry" ]; then kind=l; elif [ -d "$entry" ]; then kind=d; else kind=f; fi
    size=$(busybox du -sk "$entry" 2>/dev/null | busybox cut -f1)
    printf '%s\t%s\t%s' "$kind" "${size:-0}" "${entry#./}"
    if [ "$kind" = l ]; then printf '\t%s' "$(busybox readlink "$entry")"; fi
    printf '\0'
  done
done"#;

/// Lê cada arquivo (até 1 MiB): `ok\n<conteúdo>` ou `missing`, e NUL.
const READ_SCRIPT: &str = r#"cd /project || exit 3
for file in "$@"; do
  if [ -f "$file" ] && [ ! -L "$file" ]; then printf 'ok\n'; busybox head -c 1048576 "$file" || exit 5; else printf 'missing'; fi
  printf '\0'
done"#;

/// Remove cada caminho; o primeiro que falha para tudo.
const REMOVE_SCRIPT: &str = r#"cd /project || exit 3
for path in "$@"; do
  busybox rm -rf -- "$path" || exit 4
done"#;

/// Qual script o auxiliar roda.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Task {
    List,
    Read,
    Remove,
}

impl Task {
    const fn script(self) -> &'static str {
        match self {
            Self::List => LIST_SCRIPT,
            Self::Read => READ_SCRIPT,
            Self::Remove => REMOVE_SCRIPT,
        }
    }

    const fn timeout(self) -> Duration {
        match self {
            Self::List => Duration::from_secs(10 * 60),
            Self::Read => Duration::from_secs(60),
            Self::Remove => Duration::from_secs(30 * 60),
        }
    }

    const fn writes(self) -> bool {
        matches!(self, Self::Remove)
    }
}

/// O comando do auxiliar. Puro, para o teste fixar o que roda no host.
#[must_use]
pub fn command(task: Task, args: &[String]) -> Vec<String> {
    let mut command = vec![
        "sh".to_string(),
        "-c".to_string(),
        task.script().to_string(),
        "sh".to_string(),
    ];
    command.extend(args.iter().cloned());
    command
}

/// A configuração do auxiliar. Pura, para o teste fixar o isolamento.
#[must_use]
pub fn config(image: &str, working_dir: &str, task: Task, args: &[String]) -> Config<String> {
    let capabilities = if task.writes() {
        vec!["DAC_OVERRIDE", "DAC_READ_SEARCH", "FOWNER"]
    } else {
        vec!["DAC_READ_SEARCH"]
    };
    Config {
        image: Some(image.to_string()),
        cmd: Some(command(task, args)),
        labels: Some(std::collections::HashMap::from([(
            HELPER_LABEL.0.to_string(),
            HELPER_LABEL.1.to_string(),
        )])),
        user: Some("0:0".to_string()),
        attach_stdout: Some(true),
        attach_stderr: Some(true),
        tty: Some(false),
        network_disabled: Some(true),
        host_config: Some(HostConfig {
            network_mode: Some("none".to_string()),
            readonly_rootfs: Some(true),
            cap_drop: Some(vec!["ALL".to_string()]),
            cap_add: Some(capabilities.into_iter().map(ToString::to_string).collect()),
            security_opt: Some(vec!["no-new-privileges".to_string()]),
            log_config: Some(HostConfigLogConfig {
                typ: Some("none".to_string()),
                config: None,
            }),
            mounts: Some(vec![Mount {
                target: Some(MOUNT_POINT.to_string()),
                source: Some(working_dir.to_string()),
                typ: Some(MountTypeEnum::BIND),
                read_only: Some(!task.writes()),
                // Uma montagem dentro da pasta não entra: o `rm` não a alcança.
                bind_options: Some(MountBindOptions {
                    non_recursive: Some(true),
                    ..Default::default()
                }),
                ..Default::default()
            }]),
            ..Default::default()
        }),
        ..Default::default()
    }
}

/// A imagem existe e é a auxiliar do NetMonitor (o label que a central grava).
async fn check_image(client: &bollard::Docker, image: &str) -> Result<(), DockerError> {
    let inspected = match helper_call(client.inspect_image(image)).await {
        Ok(inspected) => inspected,
        Err(DockerError::NotFound) => {
            return Err(DockerError::Validation(format!(
                "A imagem auxiliar {image} não está neste servidor"
            )))
        }
        Err(error) => return Err(error),
    };
    let labeled = inspected
        .config
        .and_then(|config| config.labels)
        .and_then(|labels| labels.get(IMAGE_LABEL.0).cloned())
        .is_some_and(|value| value == IMAGE_LABEL.1);
    if labeled && image.starts_with(HELPER_REPOSITORY) {
        Ok(())
    } else {
        Err(DockerError::Validation(
            "A imagem informada não é a auxiliar do NetMonitor".into(),
        ))
    }
}

/// Roda um script no auxiliar e devolve a saída padrão.
///
/// # Errors
///
/// `Validation` com a imagem errada, a pasta inexistente ou o script que
/// falhou (com o fim do `stderr`).
pub async fn run(
    image: &str,
    working_dir: &str,
    task: Task,
    args: &[String],
) -> Result<Vec<u8>, DockerError> {
    let client = client()?;
    check_image(&client, image).await?;
    let created = helper_call(client.create_container(
        Some(CreateContainerOptions {
            name: format!("netmonitor-project-prune-{}", uuid::Uuid::new_v4()),
            platform: None,
        }),
        config(image, working_dir, task, args),
    ))
    .await
    .map_err(|error| match error {
        DockerError::Validation(_) | DockerError::NotFound => DockerError::Validation(format!(
            "A Engine não montou a pasta do projeto ({working_dir}): ela ainda existe?"
        )),
        other => other,
    })?;
    let id = created.id;
    let result = execute(&client, &id, task).await;
    remove_helper(&id).await;
    result
}

async fn execute(client: &bollard::Docker, id: &str, task: Task) -> Result<Vec<u8>, DockerError> {
    let attached = helper_call(client.attach_container(
        id,
        Some(AttachContainerOptions::<String> {
            stdout: Some(true),
            stderr: Some(true),
            stream: Some(true),
            logs: Some(false),
            ..Default::default()
        }),
    ))
    .await?;
    call_within(
        Duration::from_secs(60),
        client.start_container(id, None::<StartContainerOptions<String>>),
    )
    .await?;
    let mut output = attached.output;
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let collect = async {
        while let Some(item) = output.next().await {
            match item {
                Ok(LogOutput::StdOut { message }) => {
                    if stdout.len() + message.len() > MAX_OUTPUT {
                        return Err(DockerError::Validation(
                            "A pasta do projeto tem itens demais para a prévia".into(),
                        ));
                    }
                    stdout.extend_from_slice(&message);
                }
                Ok(LogOutput::StdErr { message }) => {
                    stderr.extend_from_slice(&message);
                    if stderr.len() > STDERR_TAIL * 2 {
                        stderr.drain(..stderr.len() - STDERR_TAIL);
                    }
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
        Ok(())
    };
    match tokio::time::timeout(task.timeout(), collect).await {
        Ok(result) => result?,
        Err(_) => {
            return Err(DockerError::Validation(
                "O auxiliar da limpeza passou do tempo limite".into(),
            ))
        }
    }
    let code = match tokio::time::timeout(
        Duration::from_secs(30),
        client
            .wait_container(id, None::<WaitContainerOptions<String>>)
            .next(),
    )
    .await
    {
        Ok(Some(Ok(status))) => status.status_code,
        Ok(Some(Err(bollard::errors::Error::DockerContainerWaitError { code, .. }))) => code,
        _ => -1,
    };
    if code == 0 {
        return Ok(stdout);
    }
    let tail = String::from_utf8_lossy(&stderr).trim().to_string();
    Err(DockerError::Validation(match (code, tail.is_empty()) {
        (3, _) => "O auxiliar não conseguiu abrir a pasta do projeto".to_string(),
        (_, true) => format!("O auxiliar da limpeza terminou com o código {code}"),
        (_, false) => format!("O auxiliar da limpeza falhou: {tail}"),
    }))
}

/// Lê a saída do [`Task::Read`]: o conteúdo de cada arquivo, na ordem, ou
/// `None` para o que não existe (ou não é arquivo comum).
#[must_use]
pub fn parse_read(output: &[u8], expected: usize) -> Vec<Option<String>> {
    let mut files: Vec<Option<String>> = output
        .split(|byte| *byte == 0)
        .take(expected)
        .map(|record| {
            record
                .strip_prefix(b"ok\n")
                .map(|content| String::from_utf8_lossy(content).into_owned())
        })
        .collect();
    files.resize(expected, None);
    files
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auxiliar_sem_rede_so_com_a_pasta_e_sem_privilegio() {
        let args = vec![".".to_string(), "docker".to_string()];
        let list = config("netmonitor-rsync:abc", "/root/sgcv4", Task::List, &args);
        let host = list.host_config.as_ref().unwrap();
        assert_eq!(host.network_mode.as_deref(), Some("none"));
        assert_eq!(list.network_disabled, Some(true));
        assert_eq!(host.readonly_rootfs, Some(true));
        assert_eq!(host.cap_drop, Some(vec!["ALL".to_string()]));
        let mounts = host.mounts.as_ref().unwrap();
        assert_eq!(mounts.len(), 1);
        assert_eq!(mounts[0].source.as_deref(), Some("/root/sgcv4"));
        assert_eq!(mounts[0].read_only, Some(true), "a prévia só lê");
        let remove = config("netmonitor-rsync:abc", "/root/sgcv4", Task::Remove, &args);
        let host = remove.host_config.unwrap();
        assert_eq!(host.mounts.unwrap()[0].read_only, Some(false));
        assert!(host.cap_add.unwrap().contains(&"DAC_OVERRIDE".to_string()));
    }

    #[test]
    fn caminhos_vao_como_argumentos_e_nunca_no_script() {
        let args = vec!["apps".to_string(), "$(reboot)".to_string()];
        let command = command(Task::Remove, &args);
        assert_eq!(command[..2], ["sh".to_string(), "-c".to_string()]);
        assert_eq!(command[2], REMOVE_SCRIPT);
        assert_eq!(command[4..], args[..]);
        insta::assert_snapshot!(
            "scripts_da_limpeza",
            format!("{LIST_SCRIPT}\n---\n{READ_SCRIPT}\n---\n{REMOVE_SCRIPT}")
        );
    }

    #[test]
    fn leitura_separa_os_arquivos_e_os_ausentes() {
        let output = b"ok\nservices: {}\n\0missing\0";
        let files = parse_read(output, 3);
        assert_eq!(files[0].as_deref(), Some("services: {}\n"));
        assert_eq!(files[1], None);
        assert_eq!(files[2], None);
    }
}
