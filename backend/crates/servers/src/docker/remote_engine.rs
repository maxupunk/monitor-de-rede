//! Docker de um servidor remoto, visto pela central através do agente.
//!
//! Implementa os mesmos traits do `LocalEngine`: para o controller e para o
//! mapeamento de `docker/engine.rs`, um host remoto é só outra fonte. Do lado
//! de lá, o agente executa o **mesmo** `LocalEngine` (ADR 011).

use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use agent_protocol::{docker::ci_runners::NativeRunnerCall, Command, DockerCall};
use netmonitor_core::agents::{bridge, session::AgentSession};

use super::{
    builds::{
        BuildChunk, BuildEvents, BuilderReadiness, ImageBuildOutcome, ImageBuildRequest, ImageHost,
        ImageImportRequest,
    },
    ci_runners::{
        NativeRunnerHost, NativeRunnerStartRequest, RunnerChunk, RunnerContainer, RunnerEvents,
        RunnerExit, RunnerHost, RunnerReadiness, RunnerStartRequest, RunnerStarted,
    },
    engine::{ContainerAction, LogFilters},
    maintenance::{
        ComposeRequest, ContainerUpdateOutcome, ContainerUpdateRequest, DockerMaintenance,
        Progress, RegistryAuth, VolumeArchive,
    },
    metrics,
    project_prune::{
        ProjectPruneHost, ProjectPruneOutcome, ProjectPrunePlan, ProjectPrunePlanRequest,
        ProjectPruneRequest,
    },
    source::{DockerEngine, EngineStatusRaw, LogChunk},
    stacks::{
        StackChunk, StackDeployOutcome, StackDeployRequest, StackEvents, StackHost, StackReadiness,
    },
    transfers::TransferHost,
    volume_export, DockerError,
};
use crate::views::docker::{DockerActionResponse, DockerMetricsResponse};

/// Consultas e ciclo de vida: generoso para a volta pelo túnel, curto o
/// bastante para a tela não ficar pendurada.
const QUERY_TIMEOUT: Duration = Duration::from_secs(25);
/// Ciclo de vida de um container: o teto do agente para a Engine, mais a
/// volta pelo túnel. Com o das consultas (25 s), um `stop` de container com
/// `stop_grace_period` longo caía em timeout aqui enquanto o agente o
/// concluía.
const LIFECYCLE_TIMEOUT: Duration = Duration::from_secs(super::LIFECYCLE_TIMEOUT.as_secs() + 30);
/// Pull, recreate e compose podem baixar imagens grandes.
const OPERATION_TIMEOUT: Duration = Duration::from_secs(35 * 60);
/// Deploy de uma stack: o que o agente se dá para baixar (30 min) e subir (o
/// `--wait` mais 5 min), com folga para o Git, o log do que caiu e a espera
/// por outra operação. A central desistir antes não pararia o agente.
const STACK_BASE_TIMEOUT: Duration = Duration::from_secs((30 + 5 + 15) * 60);
/// Teto de um follow de logs; a central encerra antes (ver `log_stream`).
const FOLLOW_TIMEOUT: Duration = Duration::from_secs(15 * 60);
/// O `/system/df` do agente mede todos os volumes (o agente corta em 90 s).
const DISK_USAGE_TIMEOUT: Duration = Duration::from_secs(120);
/// Margem sobre o tempo limite da compilação (o agente corta antes).
const BUILD_GRACE: Duration = Duration::from_secs(5 * 60);
/// Teto de um acompanhamento de runner. Um job self-hosted pode passar de
/// um dia; quem acompanha volta a chamar `RunnerWait`, que é idempotente.
const RUNNER_WAIT_TIMEOUT: Duration = Duration::from_secs(24 * 60 * 60);
/// A prévia da limpeza mede a pasta (`du`): o agente corta em 10 min.
const PRUNE_PLAN_TIMEOUT: Duration = Duration::from_secs(12 * 60);

pub struct AgentEngine {
    session: Arc<AgentSession>,
}

impl AgentEngine {
    #[must_use]
    pub const fn new(session: Arc<AgentSession>) -> Self {
        Self { session }
    }

    async fn call(&self, call: DockerCall, timeout: Duration) -> Result<Value, DockerError> {
        self.session
            .request(Command::Docker { call }, timeout)
            .await
            .map_err(DockerError::from)
    }

    async fn query<T: DeserializeOwned>(&self, call: DockerCall) -> Result<T, DockerError> {
        decode(self.call(call, QUERY_TIMEOUT).await?)
    }

    async fn unit(&self, call: DockerCall) -> Result<(), DockerError> {
        self.call(call, QUERY_TIMEOUT).await.map(|_| ())
    }

    /// Operação longa: cada chunk de texto do agente vira uma linha de progresso.
    async fn operation<T: DeserializeOwned>(
        &self,
        call: DockerCall,
        progress: Progress,
    ) -> Result<T, DockerError> {
        let cancel = CancellationToken::new();
        let value = self
            .session
            .stream(
                Command::Docker { call },
                OPERATION_TIMEOUT,
                &cancel,
                |chunk| {
                    if let Some(line) = chunk.as_str() {
                        let _ = progress.send(line.to_string());
                    }
                },
            )
            .await
            .map_err(DockerError::from)?;
        decode(value)
    }

    /// Operação com andamento de runner (`RunnerChunk` em cada chunk).
    async fn runner_stream(
        &self,
        call: DockerCall,
        timeout: Duration,
        events: &RunnerEvents,
        cancel: &CancellationToken,
    ) -> Result<Value, agent_protocol::RemoteError> {
        self.stream_runner_command(Command::Docker { call }, timeout, events, cancel)
            .await
    }

    async fn native_runner_call(
        &self,
        call: NativeRunnerCall,
        timeout: Duration,
    ) -> Result<Value, DockerError> {
        self.session
            .request(Command::NativeRunner { call }, timeout)
            .await
            .map_err(DockerError::from)
    }

    async fn stream_runner_command(
        &self,
        command: Command,
        timeout: Duration,
        events: &RunnerEvents,
        cancel: &CancellationToken,
    ) -> Result<Value, agent_protocol::RemoteError> {
        self.session
            .stream(command, timeout, cancel, |chunk| {
                if let Ok(chunk) = serde_json::from_value::<RunnerChunk>(chunk) {
                    let _ = events.send(chunk);
                }
            })
            .await
    }
}

fn decode<T: DeserializeOwned>(value: Value) -> Result<T, DockerError> {
    serde_json::from_value(value).map_err(|error| {
        tracing::debug!(%error, "falha ao decodificar resposta Docker do agente");
        DockerError::Engine
    })
}

#[async_trait]
impl DockerEngine for AgentEngine {
    async fn status_raw(&self) -> Result<EngineStatusRaw, DockerError> {
        self.query(DockerCall::Status).await
    }

    async fn list_containers_raw(&self) -> Result<Vec<Value>, DockerError> {
        self.query(DockerCall::ListContainers).await
    }

    async fn inspect_container_raw(&self, id: &str) -> Result<Value, DockerError> {
        self.query(DockerCall::InspectContainer { id: id.into() })
            .await
    }

    async fn container_action(&self, id: &str, action: ContainerAction) -> Result<(), DockerError> {
        self.call(
            DockerCall::ContainerAction {
                id: id.into(),
                action,
            },
            LIFECYCLE_TIMEOUT,
        )
        .await
        .map(|_| ())
    }

    async fn container_logs_raw(
        &self,
        id: &str,
        filters: &LogFilters,
        max_lines: usize,
    ) -> Result<Vec<LogChunk>, DockerError> {
        self.query(DockerCall::Logs {
            id: id.into(),
            filters: filters.clone(),
            max_lines,
        })
        .await
    }

    async fn list_volumes_raw(&self) -> Result<Value, DockerError> {
        self.query(DockerCall::ListVolumes).await
    }

    async fn inspect_volume_raw(&self, name: &str) -> Result<Value, DockerError> {
        self.query(DockerCall::InspectVolume { name: name.into() })
            .await
    }

    async fn remove_volume(&self, name: &str, force: bool) -> Result<(), DockerError> {
        let call = DockerCall::RemoveVolume {
            name: name.into(),
            force,
        };
        self.call(call, LIFECYCLE_TIMEOUT).await.map(|_| ())
    }

    async fn list_networks_raw(&self) -> Result<Vec<Value>, DockerError> {
        self.query(DockerCall::ListNetworks).await
    }

    async fn inspect_network_raw(&self, id: &str) -> Result<Value, DockerError> {
        self.query(DockerCall::InspectNetwork { id: id.into() })
            .await
    }

    async fn create_network(&self, name: &str, driver: &str) -> Result<(), DockerError> {
        self.unit(DockerCall::CreateNetwork {
            name: name.into(),
            driver: driver.into(),
        })
        .await
    }

    async fn remove_network(&self, id: &str) -> Result<(), DockerError> {
        self.unit(DockerCall::RemoveNetwork { id: id.into() }).await
    }

    async fn connect_network(&self, network: &str, container: &str) -> Result<(), DockerError> {
        self.unit(DockerCall::ConnectNetwork {
            network: network.into(),
            container: container.into(),
        })
        .await
    }

    async fn disconnect_network(
        &self,
        network: &str,
        container: &str,
        force: bool,
    ) -> Result<(), DockerError> {
        self.unit(DockerCall::DisconnectNetwork {
            network: network.into(),
            container: container.into(),
            force,
        })
        .await
    }

    async fn list_images_raw(&self) -> Result<Vec<Value>, DockerError> {
        self.query(DockerCall::ListImages).await
    }

    async fn inspect_image_raw(&self, id: &str) -> Result<Value, DockerError> {
        self.query(DockerCall::InspectImage { id: id.into() }).await
    }

    async fn remove_image(&self, id: &str, force: bool) -> Result<(), DockerError> {
        let call = DockerCall::RemoveImage {
            id: id.into(),
            force,
        };
        self.call(call, LIFECYCLE_TIMEOUT).await.map(|_| ())
    }

    async fn prune_images_raw(&self) -> Result<Value, DockerError> {
        self.call(DockerCall::PruneImages, LIFECYCLE_TIMEOUT).await
    }

    async fn metrics(&self) -> DockerMetricsResponse {
        match self.query(DockerCall::Metrics).await {
            Ok(metrics) => metrics,
            Err(error) => metrics::unavailable(&error.to_string()),
        }
    }

    /// Stream até o cancelamento local, que vira `Cancel` para o agente.
    async fn follow_logs(
        &self,
        id: &str,
        tail: &str,
        chunks: mpsc::UnboundedSender<LogChunk>,
        cancel: CancellationToken,
    ) -> Result<(), DockerError> {
        let result = self
            .session
            .stream(
                Command::Docker {
                    call: DockerCall::FollowLogs {
                        id: id.into(),
                        tail: tail.into(),
                    },
                },
                FOLLOW_TIMEOUT,
                &cancel,
                |value| {
                    if let Ok(chunk) = serde_json::from_value::<LogChunk>(value) {
                        if chunks.send(chunk).is_err() {
                            cancel.cancel();
                        }
                    }
                },
            )
            .await;
        match result {
            Ok(_) => Ok(()),
            Err(_) if cancel.is_cancelled() => Ok(()),
            Err(error) => Err(DockerError::from(error)),
        }
    }
}

#[async_trait]
impl DockerMaintenance for AgentEngine {
    async fn clear_logs(&self, id: &str) -> Result<DockerActionResponse, DockerError> {
        decode(
            self.call(DockerCall::ClearLogs { id: id.into() }, OPERATION_TIMEOUT)
                .await?,
        )
    }

    async fn pull_image(
        &self,
        image: &str,
        registry: Option<&RegistryAuth>,
        progress: Progress,
    ) -> Result<DockerActionResponse, DockerError> {
        if let Some(auth) = registry {
            agent_protocol::docker::updates::validate_registry_auth(auth)?;
            if !agent_protocol::docker::updates::registry_matches(image, &auth.registry) {
                return Err(DockerError::Validation(format!(
                    "A credencial de '{}' não corresponde ao registry da imagem '{image}'",
                    auth.registry
                )));
            }
        }
        self.operation(
            DockerCall::PullImage {
                image: image.into(),
                registry: registry.cloned(),
            },
            progress,
        )
        .await
    }

    async fn update_container(
        &self,
        request: &ContainerUpdateRequest,
        progress: Progress,
    ) -> Result<ContainerUpdateOutcome, DockerError> {
        request.validate()?;
        self.operation(
            DockerCall::UpdateContainer {
                request: request.clone(),
            },
            progress,
        )
        .await
    }

    async fn compose(
        &self,
        request: &ComposeRequest,
        progress: Progress,
    ) -> Result<DockerActionResponse, DockerError> {
        self.operation(
            DockerCall::Compose {
                request: request.clone(),
            },
            progress,
        )
        .await
    }

    /// O tar não cabe em JSON: vem pela ponte binária (ADR 014).
    async fn export_volume(&self, name: &str) -> Result<VolumeArchive, DockerError> {
        let reader = bridge::download_volume(self.session.clone(), name)
            .await
            .map_err(DockerError::from)?;
        Ok(VolumeArchive {
            file_name: volume_export::file_name(name),
            reader: Box::pin(reader),
        })
    }
}

/// Deploy de stack pelo agente (ADR 021). O pedido é validado aqui também:
/// a central não manda ao fio o que o agente recusaria.
#[async_trait]
impl StackHost for AgentEngine {
    async fn deploy_stack(
        &self,
        request: &StackDeployRequest,
        events: StackEvents,
    ) -> Result<StackDeployOutcome, DockerError> {
        request.validate()?;
        let cancel = CancellationToken::new();
        let value = self
            .session
            .stream(
                Command::Docker {
                    call: DockerCall::StackDeploy {
                        request: request.clone(),
                    },
                },
                STACK_BASE_TIMEOUT + Duration::from_secs(u64::from(request.wait_timeout_secs)),
                &cancel,
                |chunk| {
                    if let Ok(chunk) = serde_json::from_value::<StackChunk>(chunk) {
                        let _ = events.send(chunk);
                    }
                },
            )
            .await
            .map_err(DockerError::from)?;
        decode(value)
    }

    async fn stack_readiness(&self, project: &str) -> Result<StackReadiness, DockerError> {
        self.query(DockerCall::StackReadiness {
            project: project.into(),
        })
        .await
    }

    async fn project_activity(
        &self,
        project: &str,
    ) -> Result<agent_protocol::docker::projects::ProjectActivity, DockerError> {
        self.query(DockerCall::ProjectActivity {
            project: project.into(),
        })
        .await
    }

    async fn discard_stack(
        &self,
        project: &str,
        transfer: i64,
    ) -> Result<agent_protocol::docker::stacks::StackDiscardOutcome, DockerError> {
        self.query(DockerCall::StackDiscard {
            project: project.into(),
            transfer,
        })
        .await
    }
}

/// A compilação e o trânsito de imagens pelo canal (ADR 022/023). O pedido é
/// validado aqui também: a central não manda ao fio o que o agente recusaria.
#[async_trait]
impl ImageHost for AgentEngine {
    async fn build_images(
        &self,
        request: &ImageBuildRequest,
        events: BuildEvents,
        cancel: CancellationToken,
    ) -> Result<ImageBuildOutcome, DockerError> {
        request.validate()?;
        let timeout = Duration::from_secs(u64::from(request.timeout_secs)) + BUILD_GRACE;
        // Cancelada aqui, o agente recebe o `Cancel` e encerra o `buildx`.
        let result = self
            .session
            .stream(
                Command::Docker {
                    call: DockerCall::ImageBuild {
                        request: request.clone(),
                    },
                },
                timeout,
                &cancel,
                |chunk| {
                    if let Ok(chunk) = serde_json::from_value::<BuildChunk>(chunk) {
                        let _ = events.send(chunk);
                    }
                },
            )
            .await;
        match result {
            Ok(value) => decode(value),
            Err(_) if cancel.is_cancelled() => {
                Err(DockerError::Validation("Compilação cancelada".into()))
            }
            Err(error) => Err(DockerError::from(error)),
        }
    }

    async fn builder_readiness(&self) -> Result<BuilderReadiness, DockerError> {
        self.query(DockerCall::BuilderReadiness).await
    }

    async fn open_artifact(
        &self,
        artifact: uuid::Uuid,
    ) -> Result<agent_protocol::tunnel::TunnelStream, DockerError> {
        let stream = bridge::download(self.session.clone(), Command::ImageExport { artifact })
            .await
            .map_err(DockerError::from)?;
        Ok(Box::new(stream))
    }

    async fn open_import(
        &self,
        request: &ImageImportRequest,
    ) -> Result<agent_protocol::tunnel::TunnelStream, DockerError> {
        request.validate()?;
        let stream = bridge::open_stream(
            self.session.clone(),
            Command::ImageImport {
                request: request.clone(),
            },
        )
        .await
        .map_err(DockerError::from)?;
        Ok(Box::new(stream))
    }
}

/// As pontes da migração entre servidores (ADR 026). O pedido é validado
/// aqui também: a central não manda ao fio o que o agente recusaria.
#[async_trait]
impl TransferHost for AgentEngine {
    async fn open_image_save(
        &self,
        request: &agent_protocol::docker::transfers::ImageSaveRequest,
    ) -> Result<agent_protocol::tunnel::TunnelStream, DockerError> {
        request.validate()?;
        let stream = bridge::download(
            self.session.clone(),
            Command::ImageSave {
                request: request.clone(),
            },
        )
        .await
        .map_err(DockerError::from)?;
        Ok(Box::new(stream))
    }

    async fn open_volume_import(
        &self,
        request: &agent_protocol::docker::transfers::VolumeImportRequest,
    ) -> Result<agent_protocol::tunnel::TunnelStream, DockerError> {
        request.validate()?;
        let stream = bridge::open_stream(
            self.session.clone(),
            Command::VolumeImport {
                request: request.clone(),
            },
        )
        .await
        .map_err(DockerError::from)?;
        Ok(Box::new(stream))
    }

    async fn open_volume_sync(
        &self,
        request: &agent_protocol::docker::transfers::VolumeSyncRequest,
    ) -> Result<bridge::RawTunnel, DockerError> {
        request.validate()?;
        bridge::open_raw(
            self.session.clone(),
            Command::VolumeSync {
                request: request.clone(),
            },
        )
        .await
        .map_err(DockerError::from)
    }

    async fn disk_usage(
        &self,
    ) -> Result<agent_protocol::docker::transfers::DiskUsage, DockerError> {
        decode(self.call(DockerCall::DiskUsage, DISK_USAGE_TIMEOUT).await?)
    }
}

/// Os runners do GitHub pelo canal (ADR 029). O pedido é validado aqui
/// também: a central não manda ao fio o que o agente recusaria.
#[async_trait]
impl RunnerHost for AgentEngine {
    async fn runner_readiness(&self, image: &str) -> Result<RunnerReadiness, DockerError> {
        agent_protocol::docker::ci_runners::validate_runner_image(image)?;
        self.query(DockerCall::RunnerReadiness {
            image: image.into(),
        })
        .await
    }

    async fn list_runners(&self) -> Result<Vec<RunnerContainer>, DockerError> {
        self.query(DockerCall::RunnerList).await
    }

    async fn start_runner(
        &self,
        request: &RunnerStartRequest,
        events: RunnerEvents,
    ) -> Result<RunnerStarted, DockerError> {
        request.validate()?;
        let call = DockerCall::RunnerStart {
            request: request.clone(),
        };
        let cancel = CancellationToken::new();
        let value = self
            .runner_stream(call, OPERATION_TIMEOUT, &events, &cancel)
            .await
            .map_err(DockerError::from)?;
        decode(value)
    }

    /// Cancelada aqui, o agente recebe o `Cancel` e só para de acompanhar.
    async fn wait_runner(
        &self,
        name: &str,
        events: RunnerEvents,
        cancel: CancellationToken,
    ) -> Result<RunnerExit, DockerError> {
        agent_protocol::docker::ci_runners::validate_runner_name(name)?;
        let call = DockerCall::RunnerWait { name: name.into() };
        match self
            .runner_stream(call, RUNNER_WAIT_TIMEOUT, &events, &cancel)
            .await
        {
            Ok(value) => decode(value),
            Err(_) if cancel.is_cancelled() => Err(DockerError::Validation(
                "Acompanhamento do runner cancelado".into(),
            )),
            Err(error) => Err(DockerError::from(error)),
        }
    }

    async fn stop_runner(&self, name: &str) -> Result<(), DockerError> {
        agent_protocol::docker::ci_runners::validate_runner_name(name)?;
        self.call(
            DockerCall::RunnerStop { name: name.into() },
            LIFECYCLE_TIMEOUT,
        )
        .await
        .map(|_| ())
    }
}

/// Os runners nativos Windows pelo canal (ADR 034). O pedido é validado aqui
/// também: a central não manda ao fio o que o agente recusaria.
#[async_trait]
impl NativeRunnerHost for AgentEngine {
    async fn native_runner_readiness(&self) -> Result<RunnerReadiness, DockerError> {
        decode(
            self.native_runner_call(NativeRunnerCall::Readiness, QUERY_TIMEOUT)
                .await?,
        )
    }

    async fn list_native_runners(&self) -> Result<Vec<RunnerContainer>, DockerError> {
        decode(
            self.native_runner_call(NativeRunnerCall::List, QUERY_TIMEOUT)
                .await?,
        )
    }

    async fn start_native_runner(
        &self,
        request: &NativeRunnerStartRequest,
        events: RunnerEvents,
    ) -> Result<RunnerStarted, DockerError> {
        request.validate()?;
        let cancel = CancellationToken::new();
        let value = self
            .stream_runner_command(
                Command::NativeRunner {
                    call: NativeRunnerCall::Start {
                        request: request.clone(),
                    },
                },
                OPERATION_TIMEOUT,
                &events,
                &cancel,
            )
            .await
            .map_err(DockerError::from)?;
        decode(value)
    }

    /// Cancelada aqui, o agente recebe o `Cancel` e só para de acompanhar.
    async fn wait_native_runner(
        &self,
        name: &str,
        events: RunnerEvents,
        cancel: CancellationToken,
    ) -> Result<RunnerExit, DockerError> {
        agent_protocol::docker::ci_runners::validate_runner_name(name)?;
        match self
            .stream_runner_command(
                Command::NativeRunner {
                    call: NativeRunnerCall::Wait { name: name.into() },
                },
                RUNNER_WAIT_TIMEOUT,
                &events,
                &cancel,
            )
            .await
        {
            Ok(value) => decode(value),
            Err(_) if cancel.is_cancelled() => Err(DockerError::Validation(
                "Acompanhamento do runner cancelado".into(),
            )),
            Err(error) => Err(DockerError::from(error)),
        }
    }

    async fn stop_native_runner(&self, name: &str) -> Result<(), DockerError> {
        agent_protocol::docker::ci_runners::validate_runner_name(name)?;
        self.native_runner_call(
            NativeRunnerCall::Stop { name: name.into() },
            LIFECYCLE_TIMEOUT,
        )
        .await
        .map(|_| ())
    }
}

/// A limpeza do resíduo de um projeto pelo canal (ADR 032). O pedido é
/// validado aqui também: a central não manda ao fio o que o agente recusaria.
#[async_trait]
impl ProjectPruneHost for AgentEngine {
    async fn plan_prune(
        &self,
        request: &ProjectPrunePlanRequest,
    ) -> Result<ProjectPrunePlan, DockerError> {
        request.validate()?;
        let call = DockerCall::ProjectPrunePlan {
            request: request.clone(),
        };
        decode(self.call(call, PRUNE_PLAN_TIMEOUT).await?)
    }

    async fn prune(
        &self,
        request: &ProjectPruneRequest,
    ) -> Result<ProjectPruneOutcome, DockerError> {
        request.validate()?;
        let call = DockerCall::ProjectPrune {
            request: request.clone(),
        };
        decode(self.call(call, OPERATION_TIMEOUT).await?)
    }
}
