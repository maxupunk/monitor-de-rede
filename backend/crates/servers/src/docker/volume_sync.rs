//! O `rsync` em duas passadas entre servidores (ADR 026), do lado do agente.
//!
//! Cada lado roda um container auxiliar efêmero da imagem
//! `netmonitor-rsync`, **sem rede** (`network_mode: none`), com o volume
//! montado em `/volume`, e o agente liga a entrada e a saída padrão dele à
//! ponte:
//!
//! * **origem** (`Sender`): o cliente, com o volume só para leitura. A
//!   "shell remota" dele manda ao destino um cabeçalho de 256 bytes com o
//!   comando do servidor e então faz o relé com `dd` entre o cliente e a
//!   entrada e a saída do container;
//! * **destino** (`Receiver`): lê o cabeçalho, confere que é um
//!   `rsync --server` só com opções e com o destino `/volume/`, e o executa
//!   como root, com ids numéricos.
//!
//! Aprendido na Engine de verdade (o teste `rsync_de_verdade_*`): o `cat` do
//! BusyBox não serve de relé para o `rsync`; o modo daemon pela shell remota
//! não aceita relé na entrada; e fechar só a escrita do attach não dá EOF ao
//! container — é preciso largar a conexão inteira (`StdinOnce`).
//!
//! A central liga as duas pontes; os agentes nunca se falam. Se o `rsync`
//! sair com erro, a leitura da ponte termina em erro com as últimas linhas do
//! `stderr` — é o que a central mostra. Na passada quente (origem no ar), o
//! código 24 (arquivo sumiu no meio) não é erro.
//!
//! O destino só grava num volume vazio ou num que esta mesma migração criou
//! ([`TRANSFER_LABEL`]): a segunda passada encontra o volume da primeira.

use std::{
    future::Future,
    io,
    pin::Pin,
    task::{Context, Poll},
    time::Duration,
};

use bollard::{
    container::{
        AttachContainerOptions, Config, CreateContainerOptions, ListContainersOptions, LogOutput,
        StartContainerOptions, WaitContainerOptions,
    },
    models::{HostConfig, Mount, MountTypeEnum},
    volume::CreateVolumeOptions,
};
use futures::StreamExt;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, DuplexStream, ReadBuf},
    sync::oneshot,
};

use agent_protocol::{
    docker::transfers::{DiskUsage, SyncRole, VolumeSyncRequest, TRANSFER_LABEL},
    tunnel::TunnelStream,
};

use super::{call, call_within, client, helper_call, remove_helper, to_completion, DockerError};

const MOUNT_POINT: &str = "/volume";
/// Teto de uma passada: o maior volume que se espera, com folga.
const SYNC_TIMEOUT: Duration = Duration::from_secs(12 * 60 * 60);
/// O `/system/df` mede todos os volumes: pode demorar.
const DISK_USAGE_TIMEOUT: Duration = Duration::from_secs(90);
/// Linhas finais do `stderr` guardadas para a mensagem de erro.
const STDERR_TAIL_BYTES: usize = 2048;
/// `rsync`: arquivo de origem sumiu durante a cópia.
const RSYNC_VANISHED: i64 = 24;
/// O label que marca os auxiliares: é por ele que a varredura os acha.
const HELPER_LABEL: (&str, &str) = ("com.netmonitor.helper", "rsync");
/// Um auxiliar parado há mais que isto já teve o código de saída lido.
const LEFTOVER_EXITED_AFTER: Duration = Duration::from_secs(2 * 60);
/// Um auxiliar criado e nunca iniciado há mais que isto foi abandonado.
const LEFTOVER_CREATED_AFTER: Duration = Duration::from_secs(10 * 60);

/// O destino: lê o comando do servidor que a origem manda num cabeçalho de
/// tamanho fixo (256 bytes, lidos com `dd iflag=fullblock` — o `read` do
/// `sh` consumiria os bytes do protocolo que vêm logo atrás), confere que é
/// um `rsync --server` só com opções e com o destino `/volume/`, e o executa.
/// O `set -f` impede que um curinga no cabeçalho vire nome de arquivo antes
/// da conferência.
const RECEIVER_SCRIPT: &str = r#"set -f
line=$(dd bs=256 count=1 iflag=fullblock 2>/dev/null) || exit 12
set -- $line
[ "$1 $2" = "rsync --server" ] || { echo "rsync: comando recusado" >&2; exit 12; }
shift 2
last=""
for word in "$@"; do last="$word"; done
[ "$last" = "/volume/" ] || { echo "rsync: destino recusado" >&2; exit 12; }
for word in "$@"; do
  case "$word" in
    .|/volume/) ;;
    -*) case "$word" in *[!A-Za-z0-9.=,_-]*) echo "rsync: opção recusada: $word" >&2; exit 12 ;; esac ;;
    *) echo "rsync: argumento recusado: $word" >&2; exit 12 ;;
  esac
done
exec rsync --server "$@""#;

/// A origem: o cliente, com a própria saída no `stderr` (3 = o que vem do
/// destino, 4 = o que vai a ele) e a entrada em `/dev/null`. A "shell
/// remota" manda o cabeçalho e então faz o relé com `dd` — o `cat` do
/// BusyBox não serve de relé para o `rsync` — e o `--blocking-io` deixa a
/// saída dela bloqueante, como o `dd` espera.
const SENDER_SCRIPT: &str = r#"exec 3<&0 4>&1 1>&2 0</dev/null
exec rsync -aH --blocking-io --numeric-ids --delete --rsh="sh -c 'shift; printf \"%-256.256s\" \"\$*\" >&4; exec 5<&0; dd bs=65536 <&5 >&4 2>/dev/null & exec dd bs=65536 <&3 2>/dev/null' rsh" /volume/ destino:/volume/"#;

/// O comando de cada lado. Puro, para o teste fixar o que roda no host.
#[must_use]
pub fn command(role: SyncRole) -> Vec<String> {
    let script = match role {
        SyncRole::Receiver => RECEIVER_SCRIPT,
        SyncRole::Sender => SENDER_SCRIPT,
    };
    vec!["sh".to_string(), "-c".to_string(), script.to_string()]
}

/// Uma passada terminou bem?
#[must_use]
pub const fn exit_ok(code: i64, tolerate_vanished: bool) -> bool {
    code == 0 || (tolerate_vanished && code == RSYNC_VANISHED)
}

/// A ponta da ponte: os bytes do auxiliar, e o erro dele ao fim da leitura.
struct SyncStream {
    inner: DuplexStream,
    done: Option<oneshot::Receiver<io::Result<()>>>,
}

impl AsyncRead for SyncStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        match Pin::new(&mut self.inner).poll_read(cx, buf) {
            Poll::Ready(Ok(())) if buf.filled().len() == before => {
                let Some(done) = self.done.as_mut() else {
                    return Poll::Ready(Ok(()));
                };
                match Pin::new(done).poll(cx) {
                    Poll::Pending => Poll::Pending,
                    Poll::Ready(result) => {
                        self.done = None;
                        Poll::Ready(
                            result.unwrap_or_else(|_| {
                                Err(io::Error::other("o auxiliar do rsync caiu"))
                            }),
                        )
                    }
                }
            }
            other => other,
        }
    }
}

impl AsyncWrite for SyncStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// O volume do destino pronto para receber: criado (marcado com a
/// migração), vazio, ou o que esta migração criou na primeira passada.
async fn prepare_receiver(
    client: &bollard::Docker,
    request: &VolumeSyncRequest,
) -> Result<(), DockerError> {
    match helper_call(client.inspect_volume(&request.name)).await {
        Ok(volume) => {
            let ours = volume.labels.get(TRANSFER_LABEL).map(String::as_str)
                == Some(request.transfer.to_string().as_str());
            if ours {
                return Ok(());
            }
            let has_data = super::volume_import::has_data(client, &request.name)
                .await
                .map_err(DockerError::Validation)?;
            if has_data {
                return Err(DockerError::Validation(format!(
                    "O volume {} já existe neste servidor e tem dados",
                    request.name
                )));
            }
            Ok(())
        }
        Err(DockerError::NotFound) => {
            let mut labels: std::collections::HashMap<String, String> = request
                .labels
                .iter()
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect();
            labels.insert(TRANSFER_LABEL.to_string(), request.transfer.to_string());
            helper_call(client.create_volume(CreateVolumeOptions {
                name: request.name.clone(),
                driver: "local".to_string(),
                labels,
                ..Default::default()
            }))
            .await
            .map(|_| ())
        }
        Err(error) => Err(error),
    }
}

/// Um auxiliar é sobra quando ninguém mais vai ler o fim dele: parado há
/// [`LEFTOVER_EXITED_AFTER`], ou criado e nunca iniciado há
/// [`LEFTOVER_CREATED_AFTER`]. Um em andamento nunca é.
fn is_leftover(
    status: &str,
    created: chrono::DateTime<chrono::Utc>,
    finished: Option<chrono::DateTime<chrono::Utc>>,
    now: chrono::DateTime<chrono::Utc>,
) -> bool {
    let older = |at: chrono::DateTime<chrono::Utc>, limit: Duration| {
        (now - at).to_std().is_ok_and(|age| age > limit)
    };
    match status {
        "exited" | "dead" => finished.map_or_else(
            || older(created, LEFTOVER_CREATED_AFTER),
            |finished| older(finished, LEFTOVER_EXITED_AFTER),
        ),
        "created" => older(created, LEFTOVER_CREATED_AFTER),
        _ => false,
    }
}

/// Leva os auxiliares que sobraram de passadas anteriores (o processo do
/// agente caiu, ou a Engine não respondeu às remoções). Erro aqui não impede
/// a passada nova.
async fn sweep_leftovers(client: &bollard::Docker) {
    let label = format!("{}={}", HELPER_LABEL.0, HELPER_LABEL.1);
    let listed = call(
        client.list_containers(Some(ListContainersOptions::<String> {
            all: true,
            filters: std::collections::HashMap::from([
                ("label".to_string(), vec![label]),
                (
                    "status".to_string(),
                    vec!["exited".into(), "dead".into(), "created".into()],
                ),
            ]),
            ..Default::default()
        })),
    )
    .await;
    let Ok(listed) = listed else { return };
    let now = chrono::Utc::now();
    let parse = |at: Option<&String>| {
        at.and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
            .map(|at| at.with_timezone(&chrono::Utc))
            // A Engine escreve o ano 1 para "nunca terminou".
            .filter(|at| at.timestamp() > 0)
    };
    for id in listed.into_iter().filter_map(|summary| summary.id) {
        let Ok(inspected) = call(client.inspect_container(&id, None)).await else {
            continue;
        };
        let state = inspected.state.as_ref();
        let status = state
            .and_then(|state| state.status)
            .map(|status| status.to_string())
            .unwrap_or_default();
        let Some(created) = parse(inspected.created.as_ref()) else {
            continue;
        };
        let finished = parse(state.and_then(|state| state.finished_at.as_ref()));
        if is_leftover(&status, created, finished, now) {
            remove_helper(&id).await;
        }
    }
}

/// O que fazer depois de um pedaço da saída do auxiliar.
enum Step {
    Continue,
    Stop,
    Broken,
}

/// A saída padrão vai à ponte; a de erro fica guardada para a mensagem.
async fn forward(
    item: Option<Result<LogOutput, bollard::errors::Error>>,
    to_bridge: &mut tokio::io::WriteHalf<DuplexStream>,
    stderr: &mut Vec<u8>,
) -> Step {
    match item {
        Some(Ok(LogOutput::StdOut { message })) => {
            if to_bridge.write_all(&message).await.is_err() || to_bridge.flush().await.is_err() {
                Step::Broken
            } else {
                Step::Continue
            }
        }
        Some(Ok(LogOutput::StdErr { message })) => {
            stderr.extend_from_slice(&message);
            if stderr.len() > STDERR_TAIL_BYTES * 2 {
                stderr.drain(..stderr.len() - STDERR_TAIL_BYTES);
            }
            Step::Continue
        }
        Some(Ok(_)) => Step::Continue,
        Some(Err(_)) | None => Step::Stop,
    }
}

/// O código de saída do auxiliar (`-1` sem resposta da Engine).
async fn wait_exit(client: &bollard::Docker, id: &str) -> i64 {
    match client
        .wait_container(id, None::<WaitContainerOptions<String>>)
        .next()
        .await
    {
        Some(Ok(status)) => status.status_code,
        Some(Err(bollard::errors::Error::DockerContainerWaitError { code, .. })) => code,
        _ => -1,
    }
}

/// Abre uma passada do `rsync` neste host.
///
/// # Errors
///
/// `Validation` com o pedido inválido, a imagem ausente ou o volume
/// recusado; `NotFound` sem o volume da origem.
pub async fn open(request: VolumeSyncRequest) -> Result<TunnelStream, DockerError> {
    request.validate()?;
    to_completion(start(request)).await
}

/// Cria, liga e inicia o auxiliar — inteira, mesmo que a central desista.
async fn start(request: VolumeSyncRequest) -> Result<TunnelStream, DockerError> {
    let client = client()?;
    match helper_call(client.inspect_image(&request.image)).await {
        Ok(_) => {}
        Err(DockerError::NotFound) => {
            return Err(DockerError::Validation(format!(
                "A imagem {} não está neste servidor",
                request.image
            )))
        }
        Err(error) => return Err(error),
    }
    match request.role {
        SyncRole::Receiver => prepare_receiver(&client, &request).await?,
        SyncRole::Sender => {
            helper_call(client.inspect_volume(&request.name)).await?;
        }
    }
    sweep_leftovers(&client).await;
    let created = helper_call(client.create_container(
        Some(CreateContainerOptions {
            name: format!("netmonitor-rsync-{}", uuid::Uuid::new_v4()),
            platform: None,
        }),
        Config {
            image: Some(request.image.clone()),
            cmd: Some(command(request.role)),
            labels: Some(std::collections::HashMap::from([(
                HELPER_LABEL.0.to_string(),
                HELPER_LABEL.1.to_string(),
            )])),
            user: Some("0:0".to_string()),
            attach_stdin: Some(true),
            attach_stdout: Some(true),
            attach_stderr: Some(true),
            open_stdin: Some(true),
            stdin_once: Some(true),
            tty: Some(false),
            host_config: Some(HostConfig {
                network_mode: Some("none".to_string()),
                mounts: Some(vec![Mount {
                    target: Some(MOUNT_POINT.to_string()),
                    source: Some(request.name.clone()),
                    typ: Some(MountTypeEnum::VOLUME),
                    read_only: Some(request.role == SyncRole::Sender),
                    ..Default::default()
                }]),
                ..Default::default()
            }),
            ..Default::default()
        },
    ))
    .await?;
    let id = created.id;
    let attached = match helper_call(client.attach_container(
        &id,
        Some(AttachContainerOptions::<String> {
            stdin: Some(true),
            stdout: Some(true),
            stderr: Some(true),
            stream: Some(true),
            logs: Some(false),
            detach_keys: None,
        }),
    ))
    .await
    {
        Ok(attached) => attached,
        Err(error) => {
            remove_helper(&id).await;
            return Err(error);
        }
    };
    if let Err(error) = call_within(
        Duration::from_secs(60),
        client.start_container(&id, None::<StartContainerOptions<String>>),
    )
    .await
    {
        remove_helper(&id).await;
        return Err(error);
    }

    let (agent_side, ours) = tokio::io::duplex(256 * 1024);
    let (mut from_bridge, mut to_bridge) = tokio::io::split(ours);
    let (done_tx, done_rx) = oneshot::channel();
    let tolerate = request.tolerate_vanished;
    tokio::spawn(async move {
        let mut input = attached.input;
        // O que chega pela ponte vai à entrada do auxiliar, com `flush` a cada
        // pedaço: o attach não empurra sozinho, e o rsync do outro lado
        // esperaria uma resposta presa no buffer.
        let feed = tokio::spawn(async move {
            let mut buffer = vec![0_u8; 64 * 1024];
            loop {
                match from_bridge.read(&mut buffer).await {
                    Ok(0) | Err(_) => break,
                    Ok(read) => {
                        if input.write_all(&buffer[..read]).await.is_err()
                            || input.flush().await.is_err()
                        {
                            break;
                        }
                    }
                }
            }
            let _ = input.shutdown().await;
        });
        let mut output = attached.output;
        let mut stderr = Vec::new();
        let mut broken = false;
        let mut timed_out = false;
        let mut exited = None;
        // O fim do container é a verdade: a saída do attach não fecha sozinha
        // quando o rsync sai.
        let wait = wait_exit(&client, &id);
        tokio::pin!(wait);
        let deadline = tokio::time::sleep(SYNC_TIMEOUT);
        tokio::pin!(deadline);
        tokio::pin!(feed);
        let mut fed = false;
        loop {
            tokio::select! {
                item = output.next() => match forward(item, &mut to_bridge, &mut stderr).await {
                    Step::Continue => {}
                    Step::Stop => break,
                    Step::Broken => {
                        broken = true;
                        break;
                    }
                },
                code = &mut wait, if exited.is_none() => {
                    exited = Some(code);
                    // O que ainda estava a caminho na saída.
                    let drain = async {
                        while let Step::Continue =
                            forward(output.next().await, &mut to_bridge, &mut stderr).await
                        {}
                    };
                    let _ = tokio::time::timeout(Duration::from_secs(3), drain).await;
                    break;
                }
                _ = &mut feed, if !fed => {
                    // A central fechou a entrada: o outro lado terminou. Fechar
                    // só a escrita do attach não dá EOF ao container; largar a
                    // conexão inteira dá (`StdinOnce`), e o rsync daqui encerra.
                    fed = true;
                    break;
                }
                () = &mut deadline => {
                    timed_out = true;
                    break;
                }
            }
        }
        drop(output);
        let result = if broken || timed_out {
            // A central desistiu (ou a passada estourou o teto): o rsync é
            // morto junto com o auxiliar.
            Err(io::Error::other(if timed_out {
                "a passada do rsync passou do tempo limite"
            } else {
                "a ponte caiu durante o rsync"
            }))
        } else {
            let code = match exited {
                Some(code) => code,
                None => tokio::time::timeout(Duration::from_secs(60), &mut wait)
                    .await
                    .unwrap_or(-1),
            };
            if exit_ok(code, tolerate) {
                Ok(())
            } else {
                let tail = String::from_utf8_lossy(&stderr);
                let last: Vec<&str> = tail
                    .lines()
                    .map(str::trim)
                    .filter(|line| line.starts_with("rsync") || line.contains("error"))
                    .collect();
                let last = last[last.len().saturating_sub(3)..].join(" · ");
                Err(io::Error::other(format!(
                    "rsync saiu com o código {code}: {}",
                    if last.is_empty() {
                        "sem mensagem".to_string()
                    } else {
                        last
                    }
                )))
            }
        };
        if !fed {
            feed.abort();
        }
        let _ = done_tx.send(result);
        let _ = to_bridge.shutdown().await;
        remove_helper(&id).await;
    });
    Ok(Box::new(SyncStream {
        inner: agent_side,
        done: Some(done_rx),
    }))
}

/// O tamanho de cada volume deste host (`/system/df`).
///
/// # Errors
///
/// Engine indisponível.
pub async fn disk_usage() -> Result<DiskUsage, DockerError> {
    let usage = call_within(DISK_USAGE_TIMEOUT, client()?.df()).await?;
    Ok(DiskUsage {
        volumes: usage
            .volumes
            .unwrap_or_default()
            .into_iter()
            .filter_map(|volume| {
                let size = volume.usage_data?.size;
                u64::try_from(size).ok().map(|size| (volume.name, size))
            })
            .collect(),
    })
}

#[cfg(test)]
mod tests {
    use bollard::container::{StartContainerOptions, WaitContainerOptions};

    use super::*;

    #[test]
    fn sobra_e_so_o_auxiliar_que_ninguem_mais_vai_ler() {
        let now = chrono::Utc::now();
        let ago = |secs: i64| now - chrono::Duration::seconds(secs);
        // Em andamento nunca é sobra, por mais velho que seja.
        assert!(!is_leftover("running", ago(86_400), None, now));
        // Parado há pouco: a passada ainda vai ler o código de saída.
        assert!(!is_leftover("exited", ago(3_600), Some(ago(30)), now));
        assert!(is_leftover("exited", ago(3_600), Some(ago(180)), now));
        assert!(is_leftover("dead", ago(3_600), Some(ago(180)), now));
        // Criado e nunca iniciado: a abertura passa por aí entre criar e
        // iniciar, então só depois de bem mais tempo.
        assert!(!is_leftover("created", ago(300), None, now));
        assert!(is_leftover("created", ago(900), None, now));
        assert!(is_leftover("exited", ago(900), None, now));
    }

    #[test]
    fn os_dois_lados_rodam_o_que_se_espera() {
        let receiver = command(SyncRole::Receiver).join(" ");
        assert!(receiver.contains("set -f"), "{receiver}");
        assert!(receiver.contains("iflag=fullblock"), "{receiver}");
        assert!(receiver.contains("exec rsync --server"), "{receiver}");
        let sender = command(SyncRole::Sender).join(" ");
        assert!(sender.contains("0</dev/null"), "{sender}");
        assert!(
            sender.contains("--blocking-io --numeric-ids --delete"),
            "{sender}"
        );
        assert!(sender.contains("dd bs=65536"), "{sender}");
        assert!(
            !sender.contains("cat "),
            "o cat do BusyBox não serve de relé"
        );
        assert!(sender.ends_with("/volume/ destino:/volume/"), "{sender}");
    }

    /// Roda um comando num auxiliar alpine com o volume montado.
    async fn run_in(client: &bollard::Docker, volume: &str, script: &str) {
        let created = call(client.create_container(
            Some(CreateContainerOptions {
                name: format!("nm-teste-{}", uuid::Uuid::new_v4().simple()),
                platform: None,
            }),
            Config {
                image: Some(super::super::volume_export::EXPORT_IMAGE.to_string()),
                cmd: Some(vec!["sh".into(), "-c".into(), script.into()]),
                host_config: Some(HostConfig {
                    mounts: Some(vec![Mount {
                        target: Some(MOUNT_POINT.into()),
                        source: Some(volume.into()),
                        typ: Some(MountTypeEnum::VOLUME),
                        ..Default::default()
                    }]),
                    ..Default::default()
                }),
                ..Default::default()
            },
        ))
        .await
        .expect("auxiliar");
        client
            .start_container(&created.id, None::<StartContainerOptions<String>>)
            .await
            .expect("start");
        let _ = client
            .wait_container(&created.id, None::<WaitContainerOptions<String>>)
            .collect::<Vec<_>>()
            .await;
        remove_helper(&created.id).await;
    }

    /// Os nomes, donos, tamanhos e links do volume, pelo tar da exportação.
    async fn listing(volume: &str) -> Vec<String> {
        use tokio::io::AsyncReadExt;
        let mut export = super::super::volume_export::export(volume)
            .await
            .expect("exportado");
        let mut tar = Vec::new();
        export.read_to_end(&mut tar).await.expect("tar");
        drop(export);
        let mut archive = tar::Archive::new(tar.as_slice());
        let mut names: Vec<String> = archive
            .entries()
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                let header = entry.header();
                format!(
                    "{}:{}:{}:{}",
                    entry.path().unwrap().display(),
                    header.uid().unwrap(),
                    header.size().unwrap(),
                    header
                        .link_name()
                        .ok()
                        .flatten()
                        .map(|link| link.display().to_string())
                        .unwrap_or_default()
                )
            })
            .collect();
        names.sort();
        names
    }

    async fn pass(source: &str, target: &str, image: &str, tolerate: bool) -> io::Result<()> {
        let request = |name: &str, role| VolumeSyncRequest {
            name: name.to_string(),
            role,
            image: image.to_string(),
            transfer: 4242,
            labels: std::collections::BTreeMap::from([(
                "com.docker.compose.project".to_string(),
                "teste".to_string(),
            )]),
            tolerate_vanished: tolerate,
        };
        let mut receiver = open(request(target, SyncRole::Receiver))
            .await
            .map_err(|error| io::Error::other(error.to_string()))?;
        let mut sender = open(request(source, SyncRole::Sender))
            .await
            .map_err(|error| io::Error::other(error.to_string()))?;
        tokio::io::copy_bidirectional(&mut sender, &mut receiver)
            .await
            .map(|_| ())
    }

    /// As duas passadas de verdade pela Engine local, com o rsync do
    /// auxiliar: cópia quente, mudança na origem, só a diferença. Precisa de
    /// Docker e de `RSYNC_ROOTFS_DIR` apontando para o tar do Alpine com rsync:
    /// `cargo test -p netmonitor-servers rsync_de_verdade -- --ignored`.
    #[tokio::test]
    #[ignore = "precisa da Docker Engine local e de RSYNC_ROOTFS_DIR"]
    #[serial_test::serial]
    async fn rsync_de_verdade_em_duas_passadas() {
        use tokio::io::AsyncWriteExt;
        let client = client().expect("Docker");
        super::super::volume_export::ensure_image(&client)
            .await
            .expect("alpine");
        let image = super::super::transfers::rsync_image::available(std::env::consts::ARCH)
            .expect("RSYNC_ROOTFS_DIR");
        let mut load = crate::docker::builds::ImageHost::open_import(
            &crate::docker::source::LocalEngine,
            &crate::docker::builds::ImageImportRequest {
                references: vec![image.reference.clone()],
            },
        )
        .await
        .expect("load");
        load.write_all(&image.archive).await.expect("enviado");
        load.shutdown().await.expect("fim");
        let report = crate::docker::builds::read_report(&mut load)
            .await
            .expect("relatório");
        assert_eq!(report.error, None, "{report:?}");

        let suffix = uuid::Uuid::new_v4().simple().to_string();
        let source = format!("nm-teste-rsync-origem-{suffix}");
        let target = format!("nm-teste-rsync-destino-{suffix}");
        call(client.create_volume(CreateVolumeOptions {
            name: source.clone(),
            ..Default::default()
        }))
        .await
        .expect("origem");
        run_in(
            &client,
            &source,
            "mkdir -p /volume/d && echo oi > /volume/a.txt && echo x > /volume/d/b \
             && head -c 300000 /dev/urandom > /volume/grande.bin \
             && ln -s a.txt /volume/link && chown 999:999 /volume/a.txt",
        )
        .await;

        pass(&source, &target, &image.reference, true)
            .await
            .expect("passada quente");
        assert_eq!(listing(&target).await, listing(&source).await);

        // A origem muda entre as passadas: arquivo novo, apagado, alterado.
        run_in(
            &client,
            &source,
            "echo novo > /volume/novo.txt && rm /volume/d/b && echo mudou >> /volume/a.txt",
        )
        .await;
        pass(&source, &target, &image.reference, false)
            .await
            .expect("passada final");
        let copied = listing(&target).await;
        assert_eq!(copied, listing(&source).await);
        assert!(copied
            .iter()
            .any(|entry| entry.starts_with("volume/novo.txt:")));
        assert!(
            !copied.iter().any(|entry| entry.starts_with("volume/d/b:")),
            "apagado"
        );
        assert!(
            copied
                .iter()
                .any(|entry| entry.starts_with("volume/a.txt:999:")),
            "dono preservado: {copied:?}"
        );
        assert!(
            copied.iter().any(|entry| entry.ends_with(":a.txt")),
            "link como estava: {copied:?}"
        );

        // Outro destino com dados, que não é desta migração, é recusado.
        let other = format!("nm-teste-rsync-outro-{suffix}");
        call(client.create_volume(CreateVolumeOptions {
            name: other.clone(),
            ..Default::default()
        }))
        .await
        .expect("outro");
        run_in(&client, &other, "echo alheio > /volume/x").await;
        let refused = open(VolumeSyncRequest {
            name: other.clone(),
            role: SyncRole::Receiver,
            image: image.reference.clone(),
            transfer: 4242,
            labels: std::collections::BTreeMap::new(),
            tolerate_vanished: false,
        })
        .await;
        assert!(refused.is_err(), "volume alheio com dados");

        for volume in [&source, &target, &other] {
            for _ in 0..20 {
                if call(client.remove_volume(volume, None)).await.is_ok() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        }
    }

    #[test]
    fn so_a_passada_quente_tolera_arquivo_sumido() {
        assert!(exit_ok(0, false));
        assert!(exit_ok(24, true));
        assert!(!exit_ok(24, false));
        assert!(!exit_ok(23, true));
    }
}
