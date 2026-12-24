//! Entrada de `PUT /api/settings/history-retention`.

use serde::Deserialize;

use crate::services::maintenance::history_retention::HistoryRetention;

/// Os dois prazos, sempre juntos: um que faltasse valeria o padrão e poderia
/// apagar histórico que ninguém pediu para apagar.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HistoryRetentionInput {
    pub monitor_hourly_days: i64,
    pub log_templates_days: i64,
}

impl From<HistoryRetentionInput> for HistoryRetention {
    fn from(input: HistoryRetentionInput) -> Self {
        Self {
            monitor_hourly_days: input.monitor_hourly_days,
            log_templates_days: input.log_templates_days,
        }
    }
}
