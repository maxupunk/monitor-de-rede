//! Os runners no host do agente (o lado que executa).

use std::{collections::HashMap, time::Duration};

use async_trait::async_trait;
use bollard::{
    container::{
        CreateContainerOptions, RemoveContainerOptions, StartContainerOptions,
        StopContainerOptions, WaitContainerOptions,
    },
    network::CreateNetworkOptions,
};
use futures::StreamExt;
use serde_json::Value;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::{
    log_parse::{parse_line, LineBuffer},
    readiness::{self, RunnerPolicy},
    spec, RunnerChunk, RunnerContainer, RunnerEvents, RunnerExit, RunnerHost, RunnerReadiness,
    RunnerStartRequest, RunnerStarted, RUNNER_NETWORK, RUNNER_POOL_LABEL,
};
use crate::docker::{
    call, cli, client, helper_call, remove_helper,
    source::{DockerEngine, LocalEngine, LogChunk},
    update, DockerError,
};

/// O `stop` dá este tempo ao runner para cancelar o job e sair.
const STOP_GRACE_SECS: i64 = 15;
/// Depois que o container sai, o que o follow ainda tem para entregar.
const LOG_DRAIN: Duration = Duration::from_secs(5);

/// A rede só dos runners: bridge sem ICC, para um job não alcançar outro
/// runner nem as redes das stacks.
async fn ensure_network(client: &bollard::Docker) -> Result<(), DockerError> {
    if call(client.inspect_network::<String>(RUNNER_NETWORK, None))
        .await
        .is_ok()
    {
        return Ok(());
    }
    let options = HashMap::from([("com.docker.network.bridge.enable_icc", "false")]);
    match helper_call(client.create_network(CreateNetworkOptions {
        name: RUNNER_NETWORK,
        driver: "bridge",
        check_duplicate: true,
        options,
        ..Default::default()
    }))
    .await
    {
        // Outro runner criou a rede ao mesmo tempo.
        Ok(_) | Err(DockerError::Conflict) => Ok(()),
        Err(error) => Err(error),
    }
}

/// A imagem no host: baixa só quando falta, com o pull no andamento.
async fn ensure_image(
    client: &bollard::Docker,
    image: &str,
    events: &RunnerEvents,
) -> Result<Option<String>, DockerError> {
    if call(client.inspect_image(image)).await.is_err() {
        cli::forward_lines(
            events,
            |line| RunnerChunk::Pulling { line },
            |progress| async move { update::pull_image(image, None, &progress).await },
        )
        .await?;
    }
    Ok(call(client.inspect_image(image))
        .await?
        .repo_digests
        .and_then(|digests| digests.into_iter().next()))
}

/// O container é um runner do NetMonitor (tem o label de pool)?
fn is_runner(inspected: &Value) -> bool {
    inspected
        .pointer("/Config/Labels")
        .and_then(Value::as_object)
        .is_some_and(|labels| labels.contains_key(RUNNER_POOL_LABEL))
}

async fn inspect_runner(name: &str) -> Result<Value, DockerError> {
    let inspected = LocalEngine.inspect_container_raw(name).await?;
    if is_runner(&inspected) {
        Ok(inspected)
    } else {
        Err(DockerError::Forbidden(
            "O container não é um runner do NetMonitor".into(),
        ))
    }
}

async fn start(
    request: &RunnerStartRequest,
    events: &RunnerEvents,
) -> Result<RunnerStarted, DockerError> {
    request.validate()?;
    let policy = RunnerPolicy::from_env(
        std::thread::available_parallelism()
            .ok()
            .and_then(|count| u32::try_from(count.get()).ok()),
    );
    if !policy.allows_image(&request.image) {
        return Err(DockerError::Forbidden(format!(
            "A imagem {} não está em {} deste host",
            request.image,
            readiness::IMAGES_ENV
        )));
    }
    let alive = readiness::running(&readiness::list().await?);
    if alive >= policy.max_runners {
        return Err(DockerError::Validation(format!(
            "Este host já roda {alive} runner(s), o teto de {}",
            readiness::MAX_ENV
        )));
    }
    let client = client()?;
    ensure_network(&client).await?;
    let image_digest = ensure_image(&client, &request.image, events).await?;
    let built = spec::build(
        request,
        &spec::effective_limits(&request.limits, &policy.limits),
    );
    let created = helper_call(client.create_container(
        Some(CreateContainerOptions {
            name: built.name.as_str(),
            platform: None,
        }),
        built.config,
    ))
    .await?;
    if let Err(error) =
        helper_call(client.start_container(&created.id, None::<StartContainerOptions<String>>))
            .await
    {
        remove_helper(&created.id).await;
        return Err(error);
    }
    Ok(RunnerStarted {
        name: request.name.clone(),
        container: created.id,
        image_digest,
    })
}

/// O que se sabe do job pelo log, para o `RunnerExit`.
#[derive(Default)]
struct JobState {
    job: Option<String>,
    result: Option<String>,
}

impl JobState {
    fn apply(&mut self, chunk: &RunnerChunk) {
        match chunk {
            RunnerChunk::JobStarted { job } => {
                self.job = Some(job.clone());
                self.result = None;
            }
            RunnerChunk::JobCompleted { job, result } => {
                self.job = Some(job.clone());
                self.result = Some(result.clone());
            }
            RunnerChunk::Pulling { .. } | RunnerChunk::Listening => {}
        }
    }
}

/// Lê o follow do log até ele acabar, mandando o andamento.
async fn relay_logs(mut logs: mpsc::UnboundedReceiver<LogChunk>, events: RunnerEvents) -> JobState {
    let mut state = JobState::default();
    let mut buffer = LineBuffer::default();
    let emit = |line: &str, state: &mut JobState| {
        if let Some(chunk) = parse_line(line) {
            state.apply(&chunk);
            let _ = events.send(chunk);
        }
    };
    while let Some(chunk) = logs.recv().await {
        for line in buffer.push(&chunk.text) {
            emit(&line, &mut state);
        }
    }
    if let Some(rest) = buffer.finish() {
        emit(&rest, &mut state);
    }
    state
}

/// O código de saída quando o container é removido (`AutoRemove`).
async fn wait_removed(client: &bollard::Docker, name: &str) -> Result<Option<i64>, DockerError> {
    let mut stream = client.wait_container(
        name,
        Some(WaitContainerOptions {
            condition: "removed",
        }),
    );
    match stream.next().await {
        Some(Ok(status)) => Ok(Some(status.status_code)),
        Some(Err(bollard::errors::Error::DockerContainerWaitError { code, .. })) => Ok(Some(code)),
        // Já tinha saído e sido removido entre o inspect e a espera.
        Some(Err(bollard::errors::Error::DockerResponseServerError {
            status_code: 404, ..
        }))
        | None => Ok(None),
        Some(Err(error)) => {
            tracing::debug!(%error, container = name, "falha ao esperar o runner");
            Err(DockerError::Engine)
        }
    }
}

async fn wait(
    name: &str,
    events: RunnerEvents,
    cancel: CancellationToken,
) -> Result<RunnerExit, DockerError> {
    inspect_runner(name).await?;
    let client = client()?;
    let (logs_tx, logs_rx) = mpsc::unbounded_channel::<LogChunk>();
    let follow_cancel = cancel.child_token();
    let follow = {
        let name = name.to_string();
        let follow_cancel = follow_cancel.clone();
        // `all`: retomar o acompanhamento repete o andamento desde o início.
        tokio::spawn(async move {
            LocalEngine
                .follow_logs(&name, "all", logs_tx, follow_cancel)
                .await
        })
    };
    let relay = tokio::spawn(relay_logs(logs_rx, events));
    let exit_code = tokio::select! {
        () = cancel.cancelled() => {
            follow.abort();
            relay.abort();
            return Err(DockerError::Validation("Acompanhamento do runner cancelado".into()));
        }
        exit = wait_removed(&client, name) => exit,
    };
    // O follow termina sozinho quando o container sai; depois do prazo,
    // o que não chegou fica de fora.
    if tokio::time::timeout(LOG_DRAIN, follow).await.is_err() {
        follow_cancel.cancel();
    }
    let state = tokio::time::timeout(LOG_DRAIN, relay)
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default();
    Ok(RunnerExit {
        exit_code: exit_code?,
        job: state.job,
        result: state.result,
    })
}

async fn stop(name: &str) -> Result<(), DockerError> {
    let inspected = match inspect_runner(name).await {
        Ok(inspected) => inspected,
        Err(DockerError::NotFound) => return Ok(()),
        Err(error) => return Err(error),
    };
    let id = inspected
        .get("Id")
        .and_then(Value::as_str)
        .unwrap_or(name)
        .to_string();
    let client = client()?;
    match helper_call(client.stop_container(&id, Some(StopContainerOptions { t: STOP_GRACE_SECS })))
        .await
    {
        Ok(()) | Err(DockerError::NotFound) => {}
        // 304: já estava parado; segue para a remoção.
        Err(DockerError::Engine) => {}
        Err(error) => return Err(error),
    }
    match helper_call(client.remove_container(
        &id,
        Some(RemoveContainerOptions {
            force: true,
            ..Default::default()
        }),
    ))
    .await
    {
        // `AutoRemove` já levou o container, ou a remoção dele está em curso.
        Ok(()) | Err(DockerError::NotFound | DockerError::Conflict) => Ok(()),
        Err(error) => Err(error),
    }
}

#[async_trait]
impl RunnerHost for LocalEngine {
    async fn runner_readiness(&self, image: &str) -> Result<RunnerReadiness, DockerError> {
        readiness::inspect(image).await
    }

    async fn list_runners(&self) -> Result<Vec<RunnerContainer>, DockerError> {
        readiness::list().await
    }

    async fn start_runner(
        &self,
        request: &RunnerStartRequest,
        events: RunnerEvents,
    ) -> Result<RunnerStarted, DockerError> {
        start(request, &events).await
    }

    async fn wait_runner(
        &self,
        name: &str,
        events: RunnerEvents,
        cancel: CancellationToken,
    ) -> Result<RunnerExit, DockerError> {
        wait(name, events, cancel).await
    }

    async fn stop_runner(&self, name: &str) -> Result<(), DockerError> {
        stop(name).await
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn so_container_com_label_de_pool_e_runner() {
        assert!(is_runner(&json!({
            "Config": { "Labels": { RUNNER_POOL_LABEL: "3" } }
        })));
        assert!(!is_runner(&json!({
            "Config": { "Labels": { "com.docker.compose.project": "netmonitor" } }
        })));
        assert!(!is_runner(&json!({})));
    }

    #[test]
    fn estado_do_job_segue_o_andamento() {
        let mut state = JobState::default();
        state.apply(&RunnerChunk::Listening);
        assert!(state.job.is_none());
        state.apply(&RunnerChunk::JobStarted { job: "fmt".into() });
        assert_eq!(state.job.as_deref(), Some("fmt"));
        assert!(state.result.is_none());
        state.apply(&RunnerChunk::JobCompleted {
            job: "fmt".into(),
            result: "Succeeded".into(),
        });
        assert_eq!(state.result.as_deref(), Some("Succeeded"));
    }

    #[tokio::test]
    async fn andamento_sai_do_log_em_blocos() {
        let (logs_tx, logs_rx) = mpsc::unbounded_channel();
        let (events_tx, mut events_rx) = mpsc::unbounded_channel();
        for text in [
            "2026-12-06T00:40:00.1Z 2026-12-05 21:40:00Z: Listening for Jobs\n2026-12-06T00:40:01.1Z 2026-12-05 21:40:01Z: Running job: cl",
            "ippy\n",
            "2026-12-06T00:41:00.1Z 2026-12-05 21:41:00Z: Job clippy completed with result: Failed",
        ] {
            logs_tx
                .send(LogChunk {
                    stream: "stdout".into(),
                    text: text.into(),
                })
                .unwrap();
        }
        drop(logs_tx);
        let state = relay_logs(logs_rx, events_tx).await;
        assert_eq!(state.job.as_deref(), Some("clippy"));
        assert_eq!(state.result.as_deref(), Some("Failed"));
        let mut chunks = Vec::new();
        while let Some(chunk) = events_rx.recv().await {
            chunks.push(chunk);
        }
        assert_eq!(chunks.len(), 3);
        assert_eq!(chunks[0], RunnerChunk::Listening);
    }
}
