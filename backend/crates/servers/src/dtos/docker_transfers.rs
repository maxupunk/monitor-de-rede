//! Entradas HTTP das migrações entre servidores (ADR 026).

use serde::Deserialize;
use ts_rs::TS;

use chrono::{DateTime, Utc};

use netmonitor_core::shared::errors::{AppError, AppResult};

use crate::docker::transfers::{CopyMethod, TransferKind, TransferMode};

/// O que o assistente pede para conferir — e de novo para começar.
#[derive(Debug, Clone, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct DockerTransferPlanInput {
    pub kind: TransferKind,
    pub mode: TransferMode,
    /// `agent-<id>` da origem.
    pub source_host: String,
    /// O projeto compose ou o container.
    pub source_ref: String,
    /// `agent-<id>` do destino (pode ser o mesmo host, para clonar com outro
    /// nome).
    pub target_host: String,
    /// O nome do projeto no destino; vazio usa o da origem.
    pub target_project: Option<String>,
    /// O compose editado; ausente usa o reconstruído.
    pub compose: Option<String>,
    /// O `.env` editado; ausente usa o reconstruído.
    pub env: Option<String>,
    /// Como os volumes viajam (padrão: cópia direta).
    #[serde(default)]
    pub copy_method: CopyMethod,
}

/// Começar a migração: a mesma entrada da conferência e o prazo da origem
/// guardada.
#[derive(Debug, Clone, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct DockerTransferStartInput {
    #[serde(flatten)]
    pub plan: DockerTransferPlanInput,
    /// Dias de "origem guardada" depois de derrubada (padrão 7).
    pub retain_days: Option<u32>,
    /// Guardar a origem até o operador limpar, sem prazo.
    #[serde(default)]
    pub keep_until_cleared: bool,
    /// Agendar para este horário (ISO 8601); ausente começa agora.
    #[ts(type = "string | null")]
    pub scheduled_for: Option<DateTime<Utc>>,
}

/// Derrubar a origem: o prazo pode ser trocado na hora.
#[derive(Debug, Clone, Default, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct DockerTransferRetireInput {
    pub retain_days: Option<u32>,
    #[serde(default)]
    pub keep_until_cleared: bool,
}

/// Remover a origem guardada de vez.
#[derive(Debug, Clone, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct DockerTransferRemoveInput {
    /// O nome da origem digitado, como confirmação.
    pub confirm: String,
    /// Remover também os volumes da origem.
    #[serde(default)]
    pub remove_volumes: bool,
}

/// A página do histórico.
#[derive(Debug, Clone, Default, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct DockerTransferPageQuery {
    #[ts(type = "number | null")]
    pub page: Option<u64>,
    #[ts(type = "number | null")]
    pub limit: Option<u64>,
}

/// O termo de quem religa a origem sem a certeza de que o destino parou.
#[derive(Debug, Clone, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct DockerTransferRiskInput {
    #[serde(default)]
    pub accept_risk: bool,
}

impl DockerTransferRiskInput {
    /// # Errors
    ///
    /// `Validation` sem o aceite.
    pub fn accepted(&self) -> AppResult<()> {
        if self.accept_risk {
            Ok(())
        } else {
            Err(AppError::validation(
                "Confirme que entende o risco: as duas cópias podem rodar e gravar ao mesmo tempo",
            ))
        }
    }
}
