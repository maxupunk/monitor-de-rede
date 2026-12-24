//! Limpar o resíduo de um projeto compose (ADR 032).
//!
//! | Peça | Responsabilidade |
//! |---|---|
//! | [`plan`] | as regras, puras: o que é do projeto, o que impede, o que fica |
//! | [`helper`] | o auxiliar sem rede que lista, lê e remove na pasta |
//! | [`local`] | a prévia e a limpeza no agente, pela Engine local |
//! | [`service`] | a central: imagem auxiliar, impedimentos do banco, confirmação |
//! | [`jobs`] | a limpeza em segundo plano, com o andamento pelo SSE |
//!
//! A central fala com isto pelo trait [`ProjectPruneHost`]: no agente, o
//! [`LocalEngine`](super::source::LocalEngine) executa; na central, o
//! [`AgentEngine`](super::remote_engine::AgentEngine) leva o pedido pelo canal.

pub mod helper;
pub mod jobs;
pub mod local;
pub mod plan;
pub mod service;

use async_trait::async_trait;

pub use agent_protocol::docker::projects::{
    ProjectPruneOutcome, ProjectPrunePlan, ProjectPrunePlanRequest, ProjectPruneRequest,
};

use super::{source::LocalEngine, DockerError};

/// A prévia e a limpeza do resíduo de um projeto num host.
#[async_trait]
pub trait ProjectPruneHost: Send + Sync {
    async fn plan_prune(
        &self,
        request: &ProjectPrunePlanRequest,
    ) -> Result<ProjectPrunePlan, DockerError>;

    async fn prune(
        &self,
        request: &ProjectPruneRequest,
    ) -> Result<ProjectPruneOutcome, DockerError>;
}

#[async_trait]
impl ProjectPruneHost for LocalEngine {
    async fn plan_prune(
        &self,
        request: &ProjectPrunePlanRequest,
    ) -> Result<ProjectPrunePlan, DockerError> {
        local::plan(self, request).await
    }

    async fn prune(
        &self,
        request: &ProjectPruneRequest,
    ) -> Result<ProjectPruneOutcome, DockerError> {
        local::prune(request).await
    }
}
