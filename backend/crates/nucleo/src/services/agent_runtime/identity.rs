//! Quem é este host: o conteúdo do `Hello`.

use std::{future::Future, path::Path, time::Duration};

use netmonitor_core::agents::host::HostDocker;

use crate::services::agents::{
    policy::Policy,
    protocol::{Capability, Hello, PROTOCOL_VERSION},
};

/// Quanto o `Hello` espera **cada** capacidade. Uma Engine travada não pode
/// deixar o servidor inteiro fora do ar: monitores e métricas do host não
/// dependem dela. Passa do prazo da própria CLI (10 s), e pode: o agente só
/// disca depois de montar o `Hello`.
const CAPABILITY_TIMEOUT: Duration = Duration::from_secs(15);

/// `PRETTY_NAME` do `os-release`, quando existe.
#[must_use]
pub fn parse_os_release(text: &str) -> Option<String> {
    text.lines()
        .find_map(|line| line.strip_prefix("PRETTY_NAME="))
        .map(|value| value.trim().trim_matches('"').to_string())
        .filter(|value| !value.is_empty())
}

fn host_root() -> String {
    std::env::var("HOST_ROOT").unwrap_or_else(|_| "/".into())
}

async fn read_host_file(relative: &str) -> Option<String> {
    tokio::fs::read_to_string(Path::new(&host_root()).join(relative))
        .await
        .ok()
}

/// Hostname derivado do ambiente (`HOSTNAME` em POSIX, `COMPUTERNAME` no Windows).
#[must_use]
pub(crate) fn env_hostname() -> Option<String> {
    std::env::var("HOSTNAME")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| {
            std::env::var("COMPUTERNAME")
                .ok()
                .filter(|v| !v.trim().is_empty())
        })
        .map(|v| v.trim().to_string())
}

async fn hostname() -> String {
    read_host_file("etc/hostname")
        .await
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .or_else(env_hostname)
        .unwrap_or_else(|| "desconhecido".into())
}

async fn within(
    limit: Duration,
    name: &str,
    probe: impl Future<Output = Capability>,
) -> Capability {
    tokio::time::timeout(limit, probe)
        .await
        .unwrap_or_else(|_| Capability {
            available: false,
            version: None,
            reason: Some(format!("{name} não respondeu a tempo neste servidor")),
        })
}

async fn capabilities(host_docker: &dyn HostDocker, limit: Duration) -> (Capability, Capability) {
    tokio::join!(
        within(limit, "o Docker", host_docker.docker_capability()),
        within(limit, "o compose", host_docker.compose_capability()),
    )
}

/// Monta o `Hello` com o estado atual do host.
/// O Docker e o compose vêm do Docker do host (Servidores).
pub async fn hello(policy: &Policy, host_docker: &dyn HostDocker) -> Hello {
    let ((docker, compose), hostname, os_release, in_container) = tokio::join!(
        capabilities(host_docker, CAPABILITY_TIMEOUT),
        hostname(),
        read_host_file("etc/os-release"),
        async { tokio::fs::try_exists("/.dockerenv").await.unwrap_or(false) },
    );
    Hello {
        protocol: PROTOCOL_VERSION,
        agent_version: netmonitor_core::build::app_version(),
        hostname,
        os: os_release
            .as_deref()
            .and_then(parse_os_release)
            .unwrap_or_else(|| std::env::consts::OS.to_string()),
        arch: std::env::consts::ARCH.to_string(),
        in_container,
        policy: policy.permissions(),
        docker,
        compose,
    }
}

#[cfg(test)]
mod tests {
    use agent_protocol::docker::views::{
        DockerInventorySnapshot, DockerLiveSnapshot, DockerMetricsResponse,
    };
    use async_trait::async_trait;
    use netmonitor_core::agents::host::NoHostDocker;

    use super::*;
    use crate::services::agents::{protocol::RemoteError, tunnel::TunnelStream};

    /// Um host em que o compose não responde e a Engine responde ou não.
    struct SlowHost {
        engine: Option<Capability>,
    }

    #[async_trait]
    impl HostDocker for SlowHost {
        async fn docker_capability(&self) -> Capability {
            match &self.engine {
                Some(engine) => engine.clone(),
                None => std::future::pending().await,
            }
        }

        async fn compose_capability(&self) -> Capability {
            std::future::pending().await
        }

        async fn metrics(&self) -> DockerMetricsResponse {
            NoHostDocker.metrics().await
        }

        async fn live(&self) -> Option<DockerLiveSnapshot> {
            None
        }

        async fn inventory(&self) -> Option<DockerInventorySnapshot> {
            None
        }

        async fn export_volume(&self, name: &str) -> Result<TunnelStream, RemoteError> {
            NoHostDocker.export_volume(name).await
        }
    }

    #[tokio::test]
    async fn docker_travado_nao_impede_a_apresentacao() {
        let host = SlowHost { engine: None };
        let (docker, compose) = capabilities(&host, Duration::from_millis(20)).await;
        assert!(!docker.available && !compose.available);
        assert!(docker.reason.expect("motivo").contains("não respondeu"));
    }

    #[tokio::test]
    async fn compose_lento_nao_esconde_o_docker() {
        let host = SlowHost {
            engine: Some(Capability {
                available: true,
                version: Some("27.1.0".into()),
                reason: None,
            }),
        };
        let (docker, compose) = capabilities(&host, Duration::from_millis(20)).await;
        assert!(docker.available, "a Engine respondeu");
        assert_eq!(docker.version.as_deref(), Some("27.1.0"));
        assert!(!compose.available);
        assert!(compose.reason.expect("motivo").contains("compose"));
    }

    #[test]
    fn nome_do_sistema_vem_do_os_release() {
        let text = "NAME=\"Ubuntu\"\nPRETTY_NAME=\"Ubuntu 24.04.1 LTS\"\nID=ubuntu\n";
        assert_eq!(
            parse_os_release(text).as_deref(),
            Some("Ubuntu 24.04.1 LTS")
        );
        assert_eq!(parse_os_release("ID=alpine"), None);
    }
}
