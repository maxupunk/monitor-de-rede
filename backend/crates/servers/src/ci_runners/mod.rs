//! Runners self-hosted do GitHub Actions providos pelo NetMonitor (ADR 029).
//!
//! A central decide e conversa com o GitHub; o agente só sobe, acompanha e
//! remove os containers efêmeros pelas operações fechadas
//! `DockerCall::Runner*`, sob a permissão `runner`.
//!
//! * [`ai_tools`] — diagnóstico e ações de runners para a IA e o servidor MCP;
//! * [`diagnosis`] — regras puras de diagnóstico por servidor e pool;
//! * [`diagnostics`] — diagnóstico 100% somente leitura dos workflows e das
//!   execuções recentes do GitHub Actions (`Scope::Read`);
//! * [`hosts`] — limites de runners por servidor (quantidade geral e tetos por
//!   runner);
//! * [`pools`] — cadastro e validação dos pools, e a hidratação da tela;
//! * [`github`] — a configuração JIT, a remoção do runner, a visibilidade e
//!   a política de PR de fork, pelo GitHub App;
//! * [`readiness`] — a conferência antes de criar um pool;
//! * [`plan`], [`supervisor`], `store`, [`events`] — a decisão, a
//!   reconciliação no líder, as gravações dela e o tempo real pelo SSE.

pub mod ai_tools;
pub mod demand;
pub mod diagnosis;
pub mod diagnostics;
pub mod events;
pub mod github;
pub mod hosts;
pub mod plan;
pub mod pools;
pub mod readiness;
mod store;
pub mod supervisor;

use netmonitor_core::shared::errors::{AppError, AppResult};

/// Escopo do pool. A v1 só registra runner de repositório.
pub const SCOPE_REPOSITORY: &str = "repository";

/// O estado de um pool, como a tela o mostra.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PoolStatus {
    Starting,
    Healthy,
    Degraded,
    Offline,
    Disabled,
    Error,
    Removing,
}

impl PoolStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Healthy => "healthy",
            Self::Degraded => "degraded",
            Self::Offline => "offline",
            Self::Disabled => "disabled",
            Self::Error => "error",
            Self::Removing => "removing",
        }
    }

    /// # Errors
    ///
    /// `Validation` com um estado desconhecido.
    pub fn parse(raw: &str) -> AppResult<Self> {
        Ok(match raw {
            "starting" => Self::Starting,
            "healthy" => Self::Healthy,
            "degraded" => Self::Degraded,
            "offline" => Self::Offline,
            "disabled" => Self::Disabled,
            "error" => Self::Error,
            "removing" => Self::Removing,
            other => {
                return Err(AppError::validation(format!(
                    "Estado de pool desconhecido: {other}"
                )))
            }
        })
    }
}

/// O estado de um runner efêmero.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunnerStatus {
    /// Container subindo (pull, create, start).
    Starting,
    /// Registrado e esperando job.
    Idle,
    /// Rodando um job.
    Busy,
    Finished,
    Failed,
    /// Parado a pedido.
    Stopped,
    /// O container sumiu sem a central ver a saída.
    Lost,
}

impl RunnerStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Idle => "idle",
            Self::Busy => "busy",
            Self::Finished => "finished",
            Self::Failed => "failed",
            Self::Stopped => "stopped",
            Self::Lost => "lost",
        }
    }

    /// # Errors
    ///
    /// `Validation` com um estado desconhecido.
    pub fn parse(raw: &str) -> AppResult<Self> {
        Ok(match raw {
            "starting" => Self::Starting,
            "idle" => Self::Idle,
            "busy" => Self::Busy,
            "finished" => Self::Finished,
            "failed" => Self::Failed,
            "stopped" => Self::Stopped,
            "lost" => Self::Lost,
            other => {
                return Err(AppError::validation(format!(
                    "Estado de runner desconhecido: {other}"
                )))
            }
        })
    }

    /// Ainda ocupa uma vaga do pool.
    #[must_use]
    pub const fn is_live(self) -> bool {
        matches!(self, Self::Starting | Self::Idle | Self::Busy)
    }

    /// Os estados que ocupam vaga, para filtrar no banco.
    pub const LIVE: [Self; 3] = [Self::Starting, Self::Idle, Self::Busy];
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn estados_fazem_ida_e_volta() {
        for status in [
            PoolStatus::Starting,
            PoolStatus::Healthy,
            PoolStatus::Degraded,
            PoolStatus::Offline,
            PoolStatus::Disabled,
            PoolStatus::Error,
            PoolStatus::Removing,
        ] {
            assert_eq!(PoolStatus::parse(status.as_str()).expect("ok"), status);
        }
        for status in [
            RunnerStatus::Starting,
            RunnerStatus::Idle,
            RunnerStatus::Busy,
            RunnerStatus::Finished,
            RunnerStatus::Failed,
            RunnerStatus::Stopped,
            RunnerStatus::Lost,
        ] {
            assert_eq!(RunnerStatus::parse(status.as_str()).expect("ok"), status);
            assert_eq!(status.is_live(), RunnerStatus::LIVE.contains(&status));
        }
        assert!(PoolStatus::parse("x").is_err());
        assert!(RunnerStatus::parse("x").is_err());
    }
}
