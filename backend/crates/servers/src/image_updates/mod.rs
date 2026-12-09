//! Atualização de imagens nos servidores Docker (ADR 030).
//!
//! A central confere os digests (Distribution API v2 via `HEAD` com cache e
//! limites por registry; registry próprio direto do banco) usando apenas
//! `read` no agente, decide política/janela/aprovação/lote e dispara o
//! recreate com rollback que já existe no agente (`DockerCall::UpdateContainer`,
//! permissão `update`), agora com `X-Registry-Auth` e suporte a `revert_to`.
//!
//! * [`reference`] — parser puro de referências de imagem e normalização;
//! * [`policies`], [`runs`], [`settings`] — cadastro, reivindicação atômica,
//!   histórico e configurações globais;
//! * [`registry_client`], [`governor`], [`classify`], [`checker`], [`plan`],
//!   [`auto`], [`dispatcher`], [`events`], [`notify`] — verificação, despacho,
//!   SSE `docker:updates` e notificações.

pub mod auto;
pub mod checker;
pub mod classify;
pub mod dispatcher;
pub mod events;
pub mod governor;
pub mod notify;
pub mod plan;
pub mod policies;
pub mod reference;
pub mod registry_client;
pub mod runs;
pub mod settings;

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use netmonitor_core::shared::errors::{AppError, AppResult};

/// Como um container reage quando há versão nova da imagem.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum UpdateMode {
    /// Não verifica.
    Off,
    /// Verifica, mostra selo e notifica; atualização apenas manual.
    #[default]
    Notify,
    /// Como `notify`, e atualiza automaticamente no hook do CI autorizado.
    AutoCi,
    /// Atualiza automaticamente ao detectar versão nova, respeitando janela.
    Auto,
}

impl UpdateMode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Notify => "notify",
            Self::AutoCi => "auto_ci",
            Self::Auto => "auto",
        }
    }

    /// # Errors
    ///
    /// `Validation` para modo desconhecido.
    pub fn parse(raw: &str) -> AppResult<Self> {
        Ok(match raw {
            "off" => Self::Off,
            "notify" => Self::Notify,
            "auto_ci" => Self::AutoCi,
            "auto" => Self::Auto,
            other => {
                return Err(AppError::validation(format!(
                    "Modo de atualização inválido: '{other}' (use off, notify, auto_ci ou auto)"
                )))
            }
        })
    }
}

/// Escopo de uma política de atualização (`host` < `project` < `container`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum PolicyScope {
    Host,
    Project,
    Container,
}

impl PolicyScope {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Host => "host",
            Self::Project => "project",
            Self::Container => "container",
        }
    }

    /// # Errors
    ///
    /// `Validation` para escopo desconhecido.
    pub fn parse(raw: &str) -> AppResult<Self> {
        Ok(match raw {
            "host" => Self::Host,
            "project" => Self::Project,
            "container" => Self::Container,
            other => {
                return Err(AppError::validation(format!(
                    "Escopo de política inválido: '{other}' (use host, project ou container)"
                )))
            }
        })
    }
}

/// Origem do modo efetivo de um container.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum ModeSource {
    Host,
    Project,
    Container,
    Label,
    Default,
}

impl ModeSource {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Host => "host",
            Self::Project => "project",
            Self::Container => "container",
            Self::Label => "label",
            Self::Default => "default",
        }
    }
}

/// Resultado da última conferência de um container.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum CheckStatus {
    UpToDate,
    UpdateAvailable,
    LocalOnly,
    Pinned,
    Excluded,
    Protected,
    ManagedByDeploy,
    Unauthorized,
    NotFound,
    Unreachable,
    RateLimited,
    Pending,
}

impl CheckStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UpToDate => "up_to_date",
            Self::UpdateAvailable => "update_available",
            Self::LocalOnly => "local_only",
            Self::Pinned => "pinned",
            Self::Excluded => "excluded",
            Self::Protected => "protected",
            Self::ManagedByDeploy => "managed_by_deploy",
            Self::Unauthorized => "unauthorized",
            Self::NotFound => "not_found",
            Self::Unreachable => "unreachable",
            Self::RateLimited => "rate_limited",
            Self::Pending => "pending",
        }
    }

    /// # Errors
    ///
    /// `Validation` para status desconhecido.
    pub fn parse(raw: &str) -> AppResult<Self> {
        Ok(match raw {
            "up_to_date" => Self::UpToDate,
            "update_available" => Self::UpdateAvailable,
            "local_only" => Self::LocalOnly,
            "pinned" => Self::Pinned,
            "excluded" => Self::Excluded,
            "protected" => Self::Protected,
            "managed_by_deploy" => Self::ManagedByDeploy,
            "unauthorized" => Self::Unauthorized,
            "not_found" => Self::NotFound,
            "unreachable" => Self::Unreachable,
            "rate_limited" => Self::RateLimited,
            "pending" => Self::Pending,
            other => {
                return Err(AppError::validation(format!(
                    "Status de verificação inválido: '{other}'"
                )))
            }
        })
    }

    /// Conta no contador `attention` da tela (falhas de consulta ao registry).
    #[must_use]
    pub const fn is_attention(self) -> bool {
        matches!(
            self,
            Self::Unauthorized | Self::NotFound | Self::Unreachable | Self::RateLimited
        )
    }

    /// Há versão nova para aplicar. É a única regra de "pode atualizar": a
    /// tela (`actionable`), o lote e a fila leem daqui — uma imagem já
    /// atualizada não oferece atualização (o digest seria o mesmo).
    #[must_use]
    pub const fn is_actionable(self) -> bool {
        matches!(self, Self::UpdateAvailable)
    }
}

/// [`CheckStatus::is_actionable`] de uma verificação gravada — o que a fila,
/// a atualização automática e o aviso de versão nova consultam. Status
/// desconhecido não é acionável.
#[must_use]
pub fn check_is_actionable(check: &netmonitor_core::models::image_update_checks::Model) -> bool {
    CheckStatus::parse(&check.status).is_ok_and(CheckStatus::is_actionable)
}

/// Origem de uma execução de atualização.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum RunTrigger {
    Manual,
    Ci,
    Schedule,
    Registry,
    Revert,
}

impl RunTrigger {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Ci => "ci",
            Self::Schedule => "schedule",
            Self::Registry => "registry",
            Self::Revert => "revert",
        }
    }

    /// # Errors
    ///
    /// `Validation` para gatilho desconhecido.
    pub fn parse(raw: &str) -> AppResult<Self> {
        Ok(match raw {
            "manual" => Self::Manual,
            "ci" => Self::Ci,
            "schedule" => Self::Schedule,
            "registry" => Self::Registry,
            "revert" => Self::Revert,
            other => {
                return Err(AppError::validation(format!(
                    "Gatilho de atualização inválido: '{other}'"
                )))
            }
        })
    }
}

/// Estado de uma execução de atualização (`image_update_runs.status`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum RunStatus {
    Queued,
    AwaitingApproval,
    Scheduled,
    Running,
    Succeeded,
    Unchanged,
    Failed,
    RolledBack,
    Cancelled,
    Superseded,
}

impl RunStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::AwaitingApproval => "awaiting_approval",
            Self::Scheduled => "scheduled",
            Self::Running => "running",
            Self::Succeeded => "succeeded",
            Self::Unchanged => "unchanged",
            Self::Failed => "failed",
            Self::RolledBack => "rolled_back",
            Self::Cancelled => "cancelled",
            Self::Superseded => "superseded",
        }
    }

    /// # Errors
    ///
    /// `Validation` para status desconhecido.
    pub fn parse(raw: &str) -> AppResult<Self> {
        Ok(match raw {
            "queued" => Self::Queued,
            "awaiting_approval" => Self::AwaitingApproval,
            "scheduled" => Self::Scheduled,
            "running" => Self::Running,
            "succeeded" => Self::Succeeded,
            "unchanged" => Self::Unchanged,
            "failed" => Self::Failed,
            "rolled_back" => Self::RolledBack,
            "cancelled" => Self::Cancelled,
            "superseded" => Self::Superseded,
            other => {
                return Err(AppError::validation(format!(
                    "Status de execução inválido: '{other}'"
                )))
            }
        })
    }

    /// Ainda em andamento ou aguardando despacho/aprovação/janela.
    #[must_use]
    pub const fn is_live(self) -> bool {
        matches!(
            self,
            Self::Queued | Self::AwaitingApproval | Self::Scheduled | Self::Running
        )
    }

    /// Estados vivos para consultas ao banco.
    pub const LIVE: [Self; 4] = [
        Self::Queued,
        Self::AwaitingApproval,
        Self::Scheduled,
        Self::Running,
    ];
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enums_fazem_ida_e_volta() {
        for mode in [
            UpdateMode::Off,
            UpdateMode::Notify,
            UpdateMode::AutoCi,
            UpdateMode::Auto,
        ] {
            assert_eq!(UpdateMode::parse(mode.as_str()).expect("ok"), mode);
        }
        for scope in [
            PolicyScope::Host,
            PolicyScope::Project,
            PolicyScope::Container,
        ] {
            assert_eq!(PolicyScope::parse(scope.as_str()).expect("ok"), scope);
        }
        for status in [
            CheckStatus::UpToDate,
            CheckStatus::UpdateAvailable,
            CheckStatus::LocalOnly,
            CheckStatus::Pinned,
            CheckStatus::Excluded,
            CheckStatus::Protected,
            CheckStatus::ManagedByDeploy,
            CheckStatus::Unauthorized,
            CheckStatus::NotFound,
            CheckStatus::Unreachable,
            CheckStatus::RateLimited,
            CheckStatus::Pending,
        ] {
            assert_eq!(CheckStatus::parse(status.as_str()).expect("ok"), status);
        }
        for trigger in [
            RunTrigger::Manual,
            RunTrigger::Ci,
            RunTrigger::Schedule,
            RunTrigger::Registry,
            RunTrigger::Revert,
        ] {
            assert_eq!(RunTrigger::parse(trigger.as_str()).expect("ok"), trigger);
        }
        for run in [
            RunStatus::Queued,
            RunStatus::AwaitingApproval,
            RunStatus::Scheduled,
            RunStatus::Running,
            RunStatus::Succeeded,
            RunStatus::Unchanged,
            RunStatus::Failed,
            RunStatus::RolledBack,
            RunStatus::Cancelled,
            RunStatus::Superseded,
        ] {
            assert_eq!(RunStatus::parse(run.as_str()).expect("ok"), run);
            assert_eq!(run.is_live(), RunStatus::LIVE.contains(&run));
        }
        assert!(UpdateMode::parse("x").is_err());
        assert!(PolicyScope::parse("x").is_err());
        assert!(CheckStatus::parse("x").is_err());
        assert!(RunTrigger::parse("x").is_err());
        assert!(RunStatus::parse("x").is_err());
    }
}
