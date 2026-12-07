//! Limpar o resíduo de um projeto compose (ADR 032): sobra só o que o
//! projeto usa para subir — os arquivos compose, os de ambiente e o que os
//! containers montam —, e sai o resto da pasta (código-fonte, `.git`,
//! `node_modules`...).
//!
//! A pasta vem **só da Engine** (label `com.docker.compose.project.working_dir`
//! dos containers do projeto); a central manda o nome do projeto e a imagem
//! auxiliar, nunca um caminho. O agente monta a prévia, e a limpeza só
//! executa a mesma prévia que o operador viu: [`ProjectPrunePlan::token`].

use serde::{Deserialize, Serialize};

use super::{images::validate_reference, stacks::validate_project, DockerError};

/// A imagem auxiliar entregue pela central (a do `rsync`, ADR 026): o
/// agente só roda a limpeza nela.
pub const HELPER_REPOSITORY: &str = "netmonitor-rsync";

/// Pedido de prévia (`DockerCall::ProjectPrunePlan`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectPrunePlanRequest {
    pub project: String,
    /// A referência da imagem auxiliar (`netmonitor-rsync:<tag>`).
    pub image: String,
}

impl ProjectPrunePlanRequest {
    /// # Errors
    ///
    /// `Validation` com o primeiro problema encontrado.
    pub fn validate(&self) -> Result<(), DockerError> {
        validate_project(&self.project)?;
        validate_helper_image(&self.image)
    }
}

/// Pedido de limpeza (`DockerCall::ProjectPrune`): a prévia aprovada.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectPruneRequest {
    pub project: String,
    pub image: String,
    /// O [`ProjectPrunePlan::token`] que o operador aprovou.
    pub token: String,
}

impl ProjectPruneRequest {
    /// # Errors
    ///
    /// `Validation` com o primeiro problema encontrado.
    pub fn validate(&self) -> Result<(), DockerError> {
        validate_project(&self.project)?;
        validate_helper_image(&self.image)?;
        let valid_token =
            self.token.len() == 64 && self.token.bytes().all(|byte| byte.is_ascii_hexdigit());
        if valid_token {
            Ok(())
        } else {
            Err(DockerError::Validation(
                "Prévia da limpeza inválida: gere a prévia de novo".into(),
            ))
        }
    }
}

/// Só a imagem auxiliar do NetMonitor roda a limpeza.
///
/// # Errors
///
/// `Validation` para qualquer outra referência.
pub fn validate_helper_image(image: &str) -> Result<(), DockerError> {
    validate_reference(image)?;
    let tag = image
        .strip_prefix(HELPER_REPOSITORY)
        .and_then(|rest| rest.strip_prefix(':'));
    if tag.is_some_and(|tag| !tag.is_empty()) {
        Ok(())
    } else {
        Err(DockerError::Validation(
            "A limpeza só roda na imagem auxiliar do NetMonitor".into(),
        ))
    }
}

/// O tipo de uma entrada da pasta.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PruneEntryKind {
    File,
    Dir,
    Link,
}

/// Por que uma entrada fica.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeepReason {
    /// Um arquivo compose do projeto.
    ComposeFile,
    /// `.env` ou um `env_file`.
    EnvFile,
    /// A origem de um bind mount de um container do projeto.
    BindMount,
    /// Um caminho citado no compose (`./...`, `file:`, `env_file:`).
    ComposeReference,
}

/// Uma entrada da prévia, relativa à pasta do projeto.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PruneEntry {
    pub path: String,
    pub kind: PruneEntryKind,
    pub bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<KeepReason>,
}

/// A prévia da limpeza.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectPrunePlan {
    pub project: String,
    /// A pasta do projeto no host, como a Engine a informa.
    pub working_dir: String,
    pub kept: Vec<PruneEntry>,
    pub removed: Vec<PruneEntry>,
    pub kept_bytes: u64,
    pub removed_bytes: u64,
    /// Motivos que impedem a limpeza; vazio libera.
    pub blockers: Vec<String>,
    /// Avisos que não impedem.
    pub warnings: Vec<String>,
    /// SHA-256 da pasta, do que fica e do que sai: a limpeza só executa a
    /// prévia com este mesmo token.
    pub token: String,
}

impl ProjectPrunePlan {
    /// Pode limpar: nada impede e há o que remover.
    #[must_use]
    pub fn can_prune(&self) -> bool {
        self.blockers.is_empty() && !self.removed.is_empty()
    }
}

/// O resultado da limpeza.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectPruneOutcome {
    pub removed: usize,
    pub freed_bytes: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn so_a_imagem_auxiliar_roda_a_limpeza() {
        assert!(validate_helper_image("netmonitor-rsync:0123456789ab").is_ok());
        assert!(validate_helper_image("netmonitor-rsync").is_err());
        assert!(validate_helper_image("alpine:latest").is_err());
        assert!(validate_helper_image("evil/netmonitor-rsync:1").is_err());
        assert!(validate_helper_image("netmonitor-rsync-x:1").is_err());
    }

    #[test]
    fn pedido_valida_projeto_e_token() {
        let request = ProjectPruneRequest {
            project: "sgcv4".into(),
            image: "netmonitor-rsync:0123456789ab".into(),
            token: "a".repeat(64),
        };
        assert!(request.validate().is_ok());
        let bad_token = ProjectPruneRequest {
            token: "zz".into(),
            ..request.clone()
        };
        assert!(bad_token.validate().is_err());
        let bad_project = ProjectPruneRequest {
            project: "../etc".into(),
            ..request
        };
        assert!(bad_project.validate().is_err());
    }
}
