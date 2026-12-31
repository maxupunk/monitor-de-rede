//! O Docker do host do agente (ADR 011, ADR 014), do lado do agente.
//!
//! O agente roda no servidor remoto (e ao lado da central, como agente
//! local). O runtime dele é do núcleo — canal, sessão, caixa de saída,
//! pontes, amostrador —; o que fala com a Docker Engine daquele host é da área
//! Servidores e chega por aqui, montado pelo binário do agente: o `Hello`
//! anuncia o Docker e o compose, o amostrador lê as métricas dos containers,
//! a sessão publica o estado ao vivo e a ponte exporta um volume. Os comandos
//! Docker (`Command::Docker`) vão ao `AgentCommandHandler` da mesma área.

use agent_protocol::{
    docker::views::{DockerInventorySnapshot, DockerLiveSnapshot, DockerMetricsResponse},
    firewall::{FirewallTrafficLiveSample, FirewallTrafficRollupPayload},
    tunnel::TunnelStream,
    Capability, ErrorCode, RemoteError,
};
use async_trait::async_trait;

/// O Docker deste host, contribuído por Servidores.
#[async_trait]
pub trait HostDocker: Send + Sync {
    /// A Engine, como o `Hello` a anuncia. Separada do compose para cada uma
    /// ter o próprio prazo: uma CLI lenta não pode esconder a Engine.
    async fn docker_capability(&self) -> Capability;

    /// O compose, como o `Hello` o anuncia.
    async fn compose_capability(&self) -> Capability;

    /// Na partida do agente, antes de conectar: o que sobrou do processo anterior.
    async fn starting(&self) {}

    /// Espera acabar o que não pode ser largado no meio, antes de o agente
    /// trocar de binário.
    async fn settle(&self) {}

    /// As métricas dos containers, para o histórico de telemetria.
    async fn metrics(&self) -> DockerMetricsResponse;

    /// O estado ao vivo, quando a central pede (`SetLive`).
    async fn live(&self) -> Option<DockerLiveSnapshot>;

    /// O inventário (volumes, redes, imagens), junto do estado ao vivo.
    async fn inventory(&self) -> Option<DockerInventorySnapshot>;

    /// O tar do volume `name` (`Command::VolumeExport`). A política local já
    /// foi conferida por quem chama.
    ///
    /// # Errors
    ///
    /// Volume inexistente ou Engine inacessível.
    async fn export_volume(&self, name: &str) -> Result<TunnelStream, RemoteError>;

    /// O arquivo OCI de uma imagem compilada aqui (`Command::ImageExport`,
    /// ADR 023). A política local já foi conferida por quem chama.
    ///
    /// # Errors
    ///
    /// Artefato inexistente ou Docker indisponível.
    async fn open_artifact(&self, _artifact: uuid::Uuid) -> Result<TunnelStream, RemoteError> {
        Err(docker_missing())
    }

    /// O `docker load` deste host (`Command::ImageImport`, ADR 022).
    ///
    /// # Errors
    ///
    /// Referência inválida ou Docker indisponível.
    async fn open_import(
        &self,
        _request: &agent_protocol::docker::images::ImageImportRequest,
    ) -> Result<TunnelStream, RemoteError> {
        Err(docker_missing())
    }

    /// O `docker save` de uma imagem deste host (`Command::ImageSave`, ADR
    /// 026), só de ida. A política local já foi conferida por quem chama.
    ///
    /// # Errors
    ///
    /// Imagem inexistente ou Docker indisponível.
    async fn open_image_save(
        &self,
        _request: &agent_protocol::docker::transfers::ImageSaveRequest,
    ) -> Result<TunnelStream, RemoteError> {
        Err(docker_missing())
    }

    /// Grava um volume a partir de um tar (`Command::VolumeImport`, ADR 026):
    /// escreve-se o tar, fecha-se a escrita e lê-se o relatório em JSON. A
    /// política local já foi conferida por quem chama.
    ///
    /// # Errors
    ///
    /// Pedido inválido ou Docker indisponível.
    async fn open_volume_import(
        &self,
        _request: &agent_protocol::docker::transfers::VolumeImportRequest,
    ) -> Result<TunnelStream, RemoteError> {
        Err(docker_missing())
    }

    /// Uma passada do `rsync` (`Command::VolumeSync`, ADR 026): o auxiliar
    /// ligado à ponte pela entrada e saída padrão. A política local já foi
    /// conferida por quem chama.
    ///
    /// # Errors
    ///
    /// Pedido inválido, volume recusado ou Docker indisponível.
    async fn open_volume_sync(
        &self,
        _request: &agent_protocol::docker::transfers::VolumeSyncRequest,
    ) -> Result<TunnelStream, RemoteError> {
        Err(docker_missing())
    }
}

fn docker_missing() -> RemoteError {
    RemoteError::new(
        ErrorCode::Unsupported,
        "Docker não está disponível neste agente",
    )
}

/// Agente montado sem a área Servidores: não anuncia Docker nem compose, não
/// publica estado e recusa a exportação de volume.
pub struct NoHostDocker;

fn unavailable() -> Capability {
    Capability {
        available: false,
        version: None,
        reason: Some("Docker não está disponível neste agente".into()),
    }
}

#[async_trait]
impl HostDocker for NoHostDocker {
    async fn docker_capability(&self) -> Capability {
        unavailable()
    }

    async fn compose_capability(&self) -> Capability {
        unavailable()
    }

    async fn metrics(&self) -> DockerMetricsResponse {
        DockerMetricsResponse {
            docker_available: false,
            unavailable_reason: unavailable().reason,
            failed_container_count: 0,
            collected_at: chrono::Utc::now().to_rfc3339(),
            containers: Vec::new(),
        }
    }

    async fn live(&self) -> Option<DockerLiveSnapshot> {
        None
    }

    async fn inventory(&self) -> Option<DockerInventorySnapshot> {
        None
    }

    async fn export_volume(&self, _name: &str) -> Result<TunnelStream, RemoteError> {
        Err(docker_missing())
    }
}

/// O firewall local (`nftables` / `conntrack`) deste host do agente (ADR 036),
/// contribuído por `netmonitor-firewall` no ponto de montagem do binário
/// `netmonitor-agent`.
#[async_trait]
pub trait HostFirewall: Send + Sync {
    /// Chamado no boot do agente antes de conectar: recupera eventual transação
    /// `pending.json` de `commit-confirm` interrompida por reinício.
    async fn starting(&self) {}

    /// Amostra ao vivo efêmera (`conntrack` + contadores `nft`) enquanto
    /// `Command::SetFirewallLive { intervalMs > 0 }` estiver ligado.
    async fn live_traffic(&self, _interval_ms: u64) -> Option<FirewallTrafficLiveSample> {
        None
    }

    /// Rollup de 1 minuto para entrega confirmada (`Body::Delivery`) e detecção 24/7.
    async fn traffic_rollup(&self) -> Option<FirewallTrafficRollupPayload> {
        None
    }
}

/// Agente montado sem o módulo de firewall: no-op seguro.
pub struct NoHostFirewall;

#[async_trait]
impl HostFirewall for NoHostFirewall {}
