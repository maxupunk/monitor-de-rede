//! Operações de manutenção: limpar logs, atualizar imagem, compose e
//! exportação de volume.
//!
//! Ficam fora de [`super::source::DockerEngine`] de propósito (segregação de
//! interface): consultas e ciclo de vida são rápidos e sem estado; estas
//! operações são longas, relatam progresso ou transmitem bytes, e nem todo
//! host oferece todas — compose, por exemplo, depende do CLI no agente.

use std::pin::Pin;

use async_trait::async_trait;
use tokio::{io::AsyncRead, sync::mpsc::UnboundedSender};

use crate::views::docker::DockerActionResponse;

use agent_protocol::docker::projects::ProjectOperation;

use super::{
    compose, log_clear, project_turn::ProjectTurn, source::LocalEngine, to_completion, update,
    volume_export, DockerError,
};

/// Linhas de progresso de uma operação longa. Envio que falha (ninguém
/// ouvindo) não interrompe a operação.
pub type Progress = UnboundedSender<String>;

pub use agent_protocol::docker::{
    stacks::RegistryAuth,
    updates::{ContainerUpdateOutcome, ContainerUpdateRequest},
    ComposeAction, ComposeRequest,
};

/// O tar de um volume a caminho do download. Ler até o fim e soltar o leitor
/// libera o que a origem alocou (o container auxiliar, a ponte do agente).
pub struct VolumeArchive {
    pub file_name: String,
    pub reader: Pin<Box<dyn AsyncRead + Send>>,
}

#[async_trait]
pub trait DockerMaintenance: Send + Sync {
    async fn clear_logs(&self, id: &str) -> Result<DockerActionResponse, DockerError>;
    async fn pull_image(
        &self,
        image: &str,
        registry: Option<&RegistryAuth>,
        progress: Progress,
    ) -> Result<DockerActionResponse, DockerError>;
    /// Baixa a imagem atual da tag (ou reverte para uma imagem local) e recria
    /// o container com a mesma configuração, desfazendo tudo se qualquer passo
    /// falhar.
    async fn update_container(
        &self,
        request: &ContainerUpdateRequest,
        progress: Progress,
    ) -> Result<ContainerUpdateOutcome, DockerError>;
    async fn compose(
        &self,
        request: &ComposeRequest,
        progress: Progress,
    ) -> Result<DockerActionResponse, DockerError>;
    /// Conteúdo do volume em tar, para download.
    async fn export_volume(&self, name: &str) -> Result<VolumeArchive, DockerError>;
}

/// A Engine deste host. Só o agente a usa (ADR 014): é ele que monta o socket
/// e tem o CLI do compose.
#[async_trait]
impl DockerMaintenance for LocalEngine {
    async fn clear_logs(&self, id: &str) -> Result<DockerActionResponse, DockerError> {
        log_clear::clear(id).await
    }

    async fn pull_image(
        &self,
        image: &str,
        registry: Option<&RegistryAuth>,
        progress: Progress,
    ) -> Result<DockerActionResponse, DockerError> {
        update::pull_image(image, registry, &progress).await
    }

    async fn update_container(
        &self,
        request: &ContainerUpdateRequest,
        progress: Progress,
    ) -> Result<ContainerUpdateOutcome, DockerError> {
        update::update_container(request, &progress).await
    }

    async fn compose(
        &self,
        request: &ComposeRequest,
        progress: Progress,
    ) -> Result<DockerActionResponse, DockerError> {
        // Baixar imagens não cria nem liga container.
        let turn = if request.action == ComposeAction::Pull {
            None
        } else {
            Some(ProjectTurn::acquire(&request.project, ProjectOperation::Compose).await)
        };
        let request = request.clone();
        to_completion(async move {
            let _turn = turn;
            compose::execute(&LocalEngine, &request, &progress).await
        })
        .await
    }

    async fn export_volume(&self, name: &str) -> Result<VolumeArchive, DockerError> {
        let export = volume_export::export(name).await?;
        Ok(VolumeArchive {
            file_name: export.file_name.clone(),
            reader: Box::pin(export),
        })
    }
}
