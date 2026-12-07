//! Configurações globais do verificador de atualizações de imagem (ADR 030).
//!
//! Armazenadas em `system_settings` sob a chave `"image_updates"` em JSON com
//! `#[serde(default)]` (sem migration nova quando entra campo novo).

use sea_orm::ConnectionTrait;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use netmonitor_core::{
    models::system_settings,
    shared::errors::{AppError, AppResult},
};

use super::{reference::normalize_registry_host, UpdateMode};

pub const STORAGE_KEY: &str = "image_updates";
pub const MIN_INTERVAL_HOURS: u32 = 1;
pub const MAX_INTERVAL_HOURS: u32 = 168;
pub const MIN_DOCKER_HUB_BUDGET: u32 = 1;
pub const MAX_DOCKER_HUB_BUDGET: u32 = 10_000;

const fn default_true() -> bool {
    true
}

const fn default_interval_hours() -> u32 {
    6
}

const fn default_docker_hub_budget() -> u32 {
    100
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", default)]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct ImageUpdateSettings {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_interval_hours")]
    pub interval_hours: u32,
    #[serde(default)]
    pub default_mode: UpdateMode,
    #[serde(default = "default_true")]
    pub notify_channels: bool,
    #[serde(default)]
    pub notify_auto_success: bool,
    #[serde(default)]
    pub internal_registry_hosts: Vec<String>,
    #[serde(default)]
    pub insecure_registries: Vec<String>,
    #[serde(default = "default_docker_hub_budget")]
    pub docker_hub_budget: u32,
}

impl Default for ImageUpdateSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            interval_hours: default_interval_hours(),
            default_mode: UpdateMode::Notify,
            notify_channels: true,
            notify_auto_success: false,
            internal_registry_hosts: Vec::new(),
            insecure_registries: Vec::new(),
            docker_hub_budget: default_docker_hub_budget(),
        }
    }
}

fn sanitize_hosts(hosts: &[String], label: &str) -> AppResult<Vec<String>> {
    let mut out = Vec::new();
    for raw in hosts {
        let host = raw
            .trim()
            .trim_start_matches("https://")
            .trim_start_matches("http://")
            .trim_end_matches('/')
            .to_ascii_lowercase();
        if host.is_empty() {
            continue;
        }
        if host.len() > 255
            || host.contains('/')
            || host.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(AppError::validation(format!(
                "Host inválido em {label}: '{raw}'"
            )));
        }
        if !out.contains(&host) {
            out.push(host);
        }
    }
    Ok(out)
}

impl ImageUpdateSettings {
    /// Valida e normaliza as listas de hosts.
    ///
    /// # Errors
    ///
    /// `Validation` fora das faixas ou com host malformado.
    pub fn validated(&self) -> AppResult<Self> {
        if !(MIN_INTERVAL_HOURS..=MAX_INTERVAL_HOURS).contains(&self.interval_hours) {
            return Err(AppError::validation(format!(
                "O intervalo de verificação vai de {MIN_INTERVAL_HOURS} a {MAX_INTERVAL_HOURS} horas"
            )));
        }
        if !(MIN_DOCKER_HUB_BUDGET..=MAX_DOCKER_HUB_BUDGET).contains(&self.docker_hub_budget) {
            return Err(AppError::validation(format!(
                "O orçamento do Docker Hub vai de {MIN_DOCKER_HUB_BUDGET} a {MAX_DOCKER_HUB_BUDGET} consultas"
            )));
        }
        Ok(Self {
            enabled: self.enabled,
            interval_hours: self.interval_hours,
            default_mode: self.default_mode,
            notify_channels: self.notify_channels,
            notify_auto_success: self.notify_auto_success,
            internal_registry_hosts: sanitize_hosts(
                &self.internal_registry_hosts,
                "registry próprio",
            )?,
            insecure_registries: sanitize_hosts(&self.insecure_registries, "registries inseguros")?,
            docker_hub_budget: self.docker_hub_budget,
        })
    }

    /// O registry é um dos endereços configurados do registry próprio?
    #[must_use]
    pub fn is_internal_registry(&self, registry_host: &str) -> bool {
        let host = normalize_registry_host(registry_host);
        self.internal_registry_hosts
            .iter()
            .any(|item| normalize_registry_host(item) == host)
    }

    /// O registry aceita `http://` explicitamente?
    #[must_use]
    pub fn is_insecure_registry(&self, registry_host: &str) -> bool {
        let host = normalize_registry_host(registry_host);
        self.insecure_registries
            .iter()
            .any(|item| normalize_registry_host(item) == host)
    }
}

/// Carrega as configurações globais; devolve os padrões se ainda não existirem.
///
/// # Errors
///
/// Erro do banco.
pub async fn load<C: ConnectionTrait>(db: &C) -> AppResult<ImageUpdateSettings> {
    Ok(system_settings::Model::get(db, STORAGE_KEY)
        .await?
        .and_then(|row| row.value)
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default())
}

/// Valida e persiste as configurações globais.
///
/// # Errors
///
/// `Validation`; erro do banco.
pub async fn save<C: ConnectionTrait>(
    db: &C,
    input: &ImageUpdateSettings,
) -> AppResult<ImageUpdateSettings> {
    let clean = input.validated()?;
    let json = serde_json::to_string(&clean)
        .map_err(|error| AppError::Internal(anyhow::anyhow!("image_updates settings: {error}")))?;
    system_settings::Model::set(db, STORAGE_KEY, Some(json)).await?;
    Ok(clean)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn padroes_e_validacao() {
        let defaults = ImageUpdateSettings::default();
        assert!(defaults.enabled);
        assert_eq!(defaults.interval_hours, 6);
        assert_eq!(defaults.default_mode, UpdateMode::Notify);
        assert!(defaults.notify_channels);
        assert!(!defaults.notify_auto_success);
        assert_eq!(defaults.docker_hub_budget, 100);

        let mut bad = defaults.clone();
        bad.interval_hours = 0;
        assert!(bad.validated().is_err());

        let mut bad_budget = defaults.clone();
        bad_budget.docker_hub_budget = 0;
        assert!(bad_budget.validated().is_err());

        let mut hosts = defaults;
        hosts.internal_registry_hosts = vec![
            "https://Registry.Local:5000/".into(),
            "registry.local:5000".into(),
            "   ".into(),
        ];
        hosts.insecure_registries = vec!["10.0.0.5:5000".into()];
        let clean = hosts.validated().expect("ok");
        assert_eq!(clean.internal_registry_hosts, vec!["registry.local:5000"]);
        assert!(clean.is_internal_registry("registry.local:5000"));
        assert!(clean.is_insecure_registry("10.0.0.5:5000"));
        assert!(!clean.is_insecure_registry("ghcr.io"));
    }
}
