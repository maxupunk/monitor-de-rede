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

use agent_protocol::{Command, DockerCall};
use netmonitor_core::agents::{bridge, session::AgentSession};

use super::{
    builds::{
        BuildChunk, BuildEvents, BuilderReadiness, ImageBuildOutcome, ImageBuildRequest, ImageHost,
        ImageImportRequest,
    },
    engine::{ContainerAction, LogFilters},
    maintenance::{ComposeRequest, DockerMaintenance, Progress, VolumeArchive},
    metrics,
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
/// Teto de um follow de logs; a central encerra antes (ver `log_stream`).
const FOLLOW_TIMEOUT: Duration = Duration::from_secs(15 * 60);
/// O `/system/df` do agente mede todos os volumes (o agente corta em 90 s).
const DISK_USAGE_TIMEOUT: Duration = Duration::from_secs(120);
/// Margem sobre o tempo limite da compilação (o agente corta antes).
const BUILD_GRACE: Duration = Duration::from_secs(5 * 60);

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
    async fn operation(
        &self,
        call: DockerCall,
        progress: Progress,
    ) -> Result<DockerActionResponse, DockerError> {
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
        self.unit(DockerCall::RemoveVolume {
            name: name.into(),
            force,
        })
        .await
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
        self.unit(DockerCall::RemoveImage {
            id: id.into(),
            force,
        })
        .await
    }

    async fn prune_images_raw(&self) -> Result<Value, DockerError> {
        self.query(DockerCall::PruneImages).await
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
        progress: Progress,
    ) -> Result<DockerActionResponse, DockerError> {
        self.operation(
            DockerCall::PullImage {
                image: image.into(),
            },
            progress,
        )
        .await
    }

    async fn update_container(
        &self,
        id: &str,
        progress: Progress,
    ) -> Result<DockerActionResponse, DockerError> {
        self.operation(DockerCall::UpdateContainer { id: id.into() }, progress)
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
                OPERATION_TIMEOUT,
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
