//! Entradas das rotas de atualização de imagens (`/api/docker/.../updates` e
//! `/api/deploy-hooks/github/images`, ADR 030).

use serde::Deserialize;
use ts_rs::TS;

use netmonitor_core::shared::errors::{AppError, AppResult};

use crate::image_updates::{
    reference::{is_valid_digest, ImageRef},
    PolicyScope, UpdateMode,
};

/// Máximo de imagens aceitas em uma chamada do hook OIDC do CI.
pub const MAX_HOOK_IMAGES: usize = 20;

/// Seleção de containers para atualização manual: exatamente um dos três.
#[derive(Debug, Clone, Default, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct ApplyImageUpdatesInput {
    #[serde(default)]
    #[ts(optional)]
    pub containers: Option<Vec<String>>,
    #[serde(default)]
    #[ts(optional)]
    pub project: Option<String>,
    #[serde(default)]
    #[ts(optional)]
    pub all: Option<bool>,
}

/// Seleção validada de [`ApplyImageUpdatesInput`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApplySelection {
    Containers(Vec<String>),
    Project(String),
    All,
}

impl ApplyImageUpdatesInput {
    /// Valida que exatamente um dos três seletores foi informado.
    ///
    /// # Errors
    ///
    /// `Validation` quando nenhum ou mais de um seletor foi enviado, ou nomes
    /// estão vazios.
    pub fn validate(&self) -> AppResult<ApplySelection> {
        let has_containers = self.containers.is_some();
        let has_project = self.project.is_some();
        let has_all = self.all == Some(true);
        let count = usize::from(has_containers) + usize::from(has_project) + usize::from(has_all);
        if count != 1 {
            return Err(AppError::validation(
                "Informe exatamente um entre 'containers', 'project' ou 'all: true'",
            ));
        }
        if let Some(names) = &self.containers {
            let mut clean = Vec::new();
            for raw in names {
                let name = raw.trim().trim_start_matches('/');
                if name.is_empty() || name.len() > 255 || name.chars().any(char::is_control) {
                    return Err(AppError::validation(format!(
                        "Nome de container inválido: '{raw}'"
                    )));
                }
                if !clean.iter().any(|existing| existing == name) {
                    clean.push(name.to_string());
                }
            }
            if clean.is_empty() {
                return Err(AppError::validation("Selecione ao menos um container"));
            }
            return Ok(ApplySelection::Containers(clean));
        }
        if let Some(project) = &self.project {
            let project = project.trim();
            if project.is_empty() || project.len() > 255 || project.chars().any(char::is_control) {
                return Err(AppError::validation("Projeto compose inválido"));
            }
            return Ok(ApplySelection::Project(project.to_string()));
        }
        Ok(ApplySelection::All)
    }
}

/// Cadastro/edição de política de atualização de imagens.
#[derive(Debug, Clone, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct ImageUpdatePolicyInput {
    #[ts(type = "number")]
    pub agent_id: i64,
    pub scope: PolicyScope,
    #[serde(default)]
    pub target: String,
    pub mode: UpdateMode,
    #[serde(default)]
    #[ts(optional)]
    pub github_repository: Option<String>,
    #[serde(default)]
    #[ts(optional)]
    pub github_ref: Option<String>,
    #[serde(default)]
    #[ts(optional, type = "number")]
    pub credential_id: Option<i64>,
    #[serde(default)]
    #[ts(optional)]
    pub window_start: Option<String>,
    #[serde(default)]
    #[ts(optional)]
    pub window_end: Option<String>,
    #[serde(default)]
    pub requires_approval: bool,
}

/// Filtros e paginação do histórico de atualizações (`GET /api/docker/updates/runs`).
#[derive(Debug, Clone, Default, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct ImageUpdateRunsQuery {
    #[ts(optional)]
    pub host: Option<String>,
    #[ts(optional)]
    pub container: Option<String>,
    #[ts(type = "number | null")]
    pub page: Option<u64>,
    #[ts(type = "number | null")]
    pub per_page: Option<u64>,
}

/// Parâmetros para gerar o trecho de workflow do CI (`GET /api/docker/updates/workflow`).
#[derive(Debug, Clone, Default, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct ImageUpdateWorkflowQuery {
    #[ts(optional)]
    pub image: Option<String>,
    #[ts(optional)]
    pub origin: Option<String>,
}

/// Uma imagem publicada pelo CI no hook `/api/deploy-hooks/github/images`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct ImageHookItem {
    pub image: String,
    #[serde(default)]
    #[ts(optional)]
    pub digest: Option<String>,
}

/// Corpo do hook OIDC do CI (`POST /api/deploy-hooks/github/images`).
#[derive(Debug, Clone, Default, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct ImageHookInput {
    #[serde(default)]
    pub images: Vec<ImageHookItem>,
}

impl ImageHookInput {
    /// Valida de 1 a 20 imagens, cada uma com referência válida e digest
    /// opcional em `sha256:<64 hex>`.
    ///
    /// # Errors
    ///
    /// `Validation` com lista vazia, acima de 20 itens, imagem ou digest
    /// malformados.
    pub fn validate(&self) -> AppResult<()> {
        if self.images.is_empty() || self.images.len() > MAX_HOOK_IMAGES {
            return Err(AppError::validation(format!(
                "Informe entre 1 e {MAX_HOOK_IMAGES} imagens em 'images'"
            )));
        }
        for item in &self.images {
            let parsed = ImageRef::parse(&item.image).ok_or_else(|| {
                AppError::validation(format!("Referência de imagem inválida: '{}'", item.image))
            })?;
            if parsed.is_pinned() {
                return Err(AppError::validation(format!(
                    "Informe a imagem por tag, sem '@sha256' em '{}'",
                    item.image
                )));
            }
            if let Some(digest) = item
                .digest
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if !is_valid_digest(digest) {
                    return Err(AppError::validation(format!(
                        "Digest inválido para '{}': use sha256:<64 hex>",
                        item.image
                    )));
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_exige_exatamente_um_seletor() {
        assert!(ApplyImageUpdatesInput::default().validate().is_err());
        let both = ApplyImageUpdatesInput {
            project: Some("portal".into()),
            all: Some(true),
            ..Default::default()
        };
        assert!(both.validate().is_err());

        let containers = ApplyImageUpdatesInput {
            containers: Some(vec!["/web".into(), "web".into(), "worker".into()]),
            ..Default::default()
        };
        assert_eq!(
            containers.validate().expect("ok"),
            ApplySelection::Containers(vec!["web".into(), "worker".into()])
        );
        assert_eq!(
            ApplyImageUpdatesInput {
                project: Some(" portal ".into()),
                ..Default::default()
            }
            .validate()
            .expect("ok"),
            ApplySelection::Project("portal".into())
        );
        assert_eq!(
            ApplyImageUpdatesInput {
                all: Some(true),
                ..Default::default()
            }
            .validate()
            .expect("ok"),
            ApplySelection::All
        );
    }

    #[test]
    fn hook_valida_contagem_imagem_e_digest() {
        assert!(ImageHookInput::default().validate().is_err());
        let ok = ImageHookInput {
            images: vec![ImageHookItem {
                image: "ghcr.io/acme/api:latest".into(),
                digest: Some(format!("sha256:{}", "a".repeat(64))),
            }],
        };
        assert!(ok.validate().is_ok());

        let bad_digest = ImageHookInput {
            images: vec![ImageHookItem {
                image: "ghcr.io/acme/api:latest".into(),
                digest: Some("sha256:curto".into()),
            }],
        };
        assert!(bad_digest.validate().is_err());

        let too_many = ImageHookInput {
            images: (0..=MAX_HOOK_IMAGES)
                .map(|i| ImageHookItem {
                    image: format!("nginx:1.{i}"),
                    digest: None,
                })
                .collect(),
        };
        assert!(too_many.validate().is_err());
    }
}
