//! Runners do GitHub Actions num host (ADR 029).
//!
//! [`RunnerHost`] é o que a central pede a um host — a prontidão, a lista, subir,
//! acompanhar e remover um runner efêmero — e tem as duas pontas de sempre: o
//! [`LocalEngine`](super::source::LocalEngine), que faz no host do agente
//! ([`local`]), e o [`AgentEngine`](super::remote_engine::AgentEngine), que
//! pede pelo canal.
//!
//! O container é montado por [`spec`] (puro): imagem da lista local, comando
//! fixo, rede própria, sem `docker.sock`, sem disco do host e sem privilégio.

pub mod log_parse;
pub mod native;
pub mod readiness;
pub mod spec;

mod local;

use async_trait::async_trait;
use tokio::sync::mpsc::UnboundedSender;
use tokio_util::sync::CancellationToken;

pub use agent_protocol::docker::ci_runners::{
    default_runner_image, image_repository, runner_cache_volume, NativeRunnerCall,
    NativeRunnerStartRequest, RunnerChunk, RunnerContainer, RunnerExit, RunnerLimits,
    RunnerReadiness, RunnerRuntime, RunnerStartRequest, RunnerStarted, RunnerToolStatus,
    DEFAULT_RUNNER_IMAGE, DEFAULT_RUNNER_IMAGE_TAG, RUNNER_NAME_LABEL, RUNNER_NETWORK,
    RUNNER_POOL_LABEL,
};

use super::DockerError;

/// Andamento de um runner (pull, registro, job).
pub type RunnerEvents = UnboundedSender<RunnerChunk>;

#[async_trait]
pub trait RunnerHost: Send + Sync {
    /// Como está o host para receber runners com `image`.
    ///
    /// # Errors
    ///
    /// `Validation` para imagem mal escrita; `Forbidden` sem a permissão
    /// `runner` no host.
    async fn runner_readiness(&self, image: &str) -> Result<RunnerReadiness, DockerError>;

    /// Os containers de runner do host (com o label de pool).
    ///
    /// # Errors
    ///
    /// Engine inacessível; `Forbidden` sem a permissão `runner`.
    async fn list_runners(&self) -> Result<Vec<RunnerContainer>, DockerError>;

    /// Pull (se preciso), create e start de um runner efêmero.
    ///
    /// # Errors
    ///
    /// `Validation` com o pedido inválido ou o teto local atingido;
    /// `Forbidden` com imagem fora de `AGENT_RUNNER_IMAGES`; `Conflict` com
    /// um container de mesmo nome.
    async fn start_runner(
        &self,
        request: &RunnerStartRequest,
        events: RunnerEvents,
    ) -> Result<RunnerStarted, DockerError>;

    /// Acompanha o runner até ele sair. `cancel` só para de acompanhar: o
    /// container segue, e outra chamada retoma (idempotente).
    ///
    /// # Errors
    ///
    /// `NotFound` quando o container já não existe; `Forbidden` quando não é
    /// um runner do NetMonitor.
    async fn wait_runner(
        &self,
        name: &str,
        events: RunnerEvents,
        cancel: CancellationToken,
    ) -> Result<RunnerExit, DockerError>;

    /// Para e remove um runner. Já removido conta como feito.
    ///
    /// # Errors
    ///
    /// `Forbidden` quando o container não é um runner do NetMonitor.
    async fn stop_runner(&self, name: &str) -> Result<(), DockerError>;
}

/// Contrato de runners nativos Windows (ADR 034), segregado do fluxo Docker.
#[async_trait]
pub trait NativeRunnerHost: Send + Sync {
    /// Conferência de prontidão nativa do host (SO, ferramentas, binário,
    /// limites locais e elevação).
    ///
    /// # Errors
    ///
    /// `Forbidden` sem a permissão `runner_native` no host.
    async fn native_runner_readiness(&self) -> Result<RunnerReadiness, DockerError>;

    /// Runners nativos ativos gerenciados pelo agente.
    ///
    /// # Errors
    ///
    /// `Forbidden` sem a permissão `runner_native`.
    async fn list_native_runners(&self) -> Result<Vec<RunnerContainer>, DockerError>;

    /// Garante o pacote do runner, prepara o workspace efêmero e inicia o
    /// processo sob Windows Job Object.
    ///
    /// # Errors
    ///
    /// `Validation` para pedido inválido, SO não suportado ou teto local
    /// atingido; `Conflict` para runner ativo de mesmo nome; `Forbidden` sem
    /// a permissão `runner_native`.
    async fn start_native_runner(
        &self,
        request: &NativeRunnerStartRequest,
        events: RunnerEvents,
    ) -> Result<RunnerStarted, DockerError>;

    /// Acompanha o runner nativo em streaming até encerrar. Idempotente:
    /// cancelar `cancel` só interrompe o acompanhamento sem encerrar o processo.
    ///
    /// # Errors
    ///
    /// `NotFound` quando o runner não existe; `Validation` quando cancelado.
    async fn wait_native_runner(
        &self,
        name: &str,
        events: RunnerEvents,
        cancel: CancellationToken,
    ) -> Result<RunnerExit, DockerError>;

    /// Encerra o Job Object do runner nomeado e remove o workspace efêmero.
    /// Já removido conta como feito.
    ///
    /// # Errors
    ///
    /// `Validation` para nome inválido; `Forbidden` sem `runner_native`.
    async fn stop_native_runner(&self, name: &str) -> Result<(), DockerError>;
}
