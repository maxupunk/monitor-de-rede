//! Um cliente Wi-Fi vigiado traduzido para o vocabulário das regras.
//!
//! Só publica fatos: onde o aparelho está e como está o sinal. Quanto tempo
//! fora é grave, e com qual severidade, quem diz são as regras
//! (`wifi_watched_offline`, `wifi_watched_poor_signal`).

use serde_json::json;

use crate::dtos::WifiHealth;
use netmonitor_core::alerts::datasets::format_seconds;
use netmonitor_core::alerts::{
    contracts::{AlertDataset, AlertFacts},
    fields::{self, wifi_client_status},
};

/// Onde o aparelho foi visto nesta leitura.
#[derive(Debug, Clone, PartialEq)]
pub enum WifiClientPresence {
    /// Sem `signal_dbm` e `health` quando o AP o lista sem medir o sinal.
    Connected {
        device_name: String,
        signal_dbm: Option<i32>,
        health: Option<WifiHealth>,
        health_reason: Option<String>,
    },
    /// Leitura completa de todos os roteadores e o aparelho em nenhum.
    Offline { seconds: i64 },
}

/// O que se sabe do aparelho neste ciclo.
#[derive(Debug, Clone, Copy)]
pub struct WifiClientFacts<'a> {
    pub name: &'a str,
    pub presence: &'a WifiClientPresence,
}

#[must_use]
pub fn build(facts: &WifiClientFacts<'_>) -> AlertFacts {
    let mut dataset = AlertFacts::new();
    dataset.insert(fields::WIFI_CLIENT_NAME.into(), json!(facts.name));
    match facts.presence {
        WifiClientPresence::Connected {
            signal_dbm, health, ..
        } => {
            dataset.insert(
                fields::WIFI_CLIENT_STATUS.into(),
                json!(wifi_client_status::CONNECTED),
            );
            if let Some(signal_dbm) = signal_dbm {
                dataset.insert(fields::WIFI_CLIENT_SIGNAL_DBM.into(), json!(signal_dbm));
            }
            if let Some(health) = health {
                dataset.insert(fields::WIFI_CLIENT_HEALTH.into(), json!(health));
            }
        }
        WifiClientPresence::Offline { seconds } => {
            dataset.insert(
                fields::WIFI_CLIENT_STATUS.into(),
                json!(wifi_client_status::OFFLINE),
            );
            dataset.insert(fields::WIFI_CLIENT_OFFLINE_SECONDS.into(), json!(seconds));
        }
    }
    dataset
}

/// Conectado: a queda acabou. Se o sinal continua ruim, quem segura o alerta
/// de sinal aberto é a condição da regra dele, que segue batendo — tratar
/// sinal ruim como "não voltou" deixaria o "fora do Wi-Fi" aberto para sempre
/// num aparelho conectado.
#[must_use]
pub const fn is_recovery(presence: &WifiClientPresence) -> bool {
    matches!(presence, WifiClientPresence::Connected { .. })
}

/// Frase legível do que foi observado, usada como mensagem do alerta.
#[must_use]
pub fn describe(facts: &WifiClientFacts<'_>) -> String {
    let name = facts.name;
    match facts.presence {
        WifiClientPresence::Offline { seconds } => {
            format!(
                "{name} está fora do Wi-Fi há {}: não aparece em nenhum roteador.",
                format_seconds(*seconds)
            )
        }
        WifiClientPresence::Connected {
            device_name,
            health_reason: Some(reason),
            ..
        } => format!("{name} em {device_name}: {reason}."),
        WifiClientPresence::Connected {
            device_name,
            signal_dbm: Some(signal_dbm),
            ..
        } => format!("{name} conectado em {device_name}, sinal de {signal_dbm} dBm."),
        WifiClientPresence::Connected { device_name, .. } => {
            format!("{name} conectado em {device_name}; o AP não informou o sinal.")
        }
    }
}

/// O cliente vigiado como dataset de alerta (`wifi_client_state`).
impl AlertDataset for WifiClientFacts<'_> {
    fn event_type(&self) -> &'static str {
        "wifi_client_state"
    }

    fn facts(&self) -> AlertFacts {
        build(self)
    }

    fn describe(&self) -> String {
        describe(self)
    }

    fn is_recovery(&self) -> bool {
        is_recovery(self.presence)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conectado(health: WifiHealth, reason: Option<&str>) -> WifiClientPresence {
        WifiClientPresence::Connected {
            device_name: "AP Portaria".into(),
            signal_dbm: Some(-82),
            health: Some(health),
            health_reason: reason.map(str::to_owned),
        }
    }

    #[test]
    fn fora_do_wifi_publica_ha_quanto_tempo() {
        let presence = WifiClientPresence::Offline { seconds: 720 };
        let facts = WifiClientFacts {
            name: "Câmera Portaria",
            presence: &presence,
        };
        let dataset = build(&facts);
        assert_eq!(dataset[fields::WIFI_CLIENT_STATUS], json!("offline"));
        assert_eq!(dataset[fields::WIFI_CLIENT_OFFLINE_SECONDS], json!(720));
        assert!(!dataset.contains_key(fields::WIFI_CLIENT_SIGNAL_DBM));
        assert!(!is_recovery(&presence));
        assert_eq!(
            describe(&facts),
            "Câmera Portaria está fora do Wi-Fi há 12 min: não aparece em nenhum roteador."
        );
    }

    #[test]
    fn conectado_publica_sinal_e_saude_sem_tempo_fora() {
        let presence = conectado(WifiHealth::Critical, Some("Sinal fraco: -82 dBm"));
        let facts = WifiClientFacts {
            name: "Câmera Portaria",
            presence: &presence,
        };
        let dataset = build(&facts);
        assert_eq!(dataset[fields::WIFI_CLIENT_HEALTH], json!("critical"));
        assert_eq!(dataset[fields::WIFI_CLIENT_SIGNAL_DBM], json!(-82));
        assert!(!dataset.contains_key(fields::WIFI_CLIENT_OFFLINE_SECONDS));
        assert_eq!(
            describe(&facts),
            "Câmera Portaria em AP Portaria: Sinal fraco: -82 dBm."
        );
    }

    #[test]
    fn conectado_e_recuperacao_com_qualquer_sinal() {
        assert!(is_recovery(&conectado(WifiHealth::Healthy, None)));
        assert!(is_recovery(&conectado(WifiHealth::HighRetries, None)));
        assert!(is_recovery(&conectado(WifiHealth::Critical, None)));
        assert!(!is_recovery(&WifiClientPresence::Offline { seconds: 30 }));
    }

    #[test]
    fn conectado_sem_sinal_medido_nao_inventa_medida() {
        let presence = WifiClientPresence::Connected {
            device_name: "AP Portaria".into(),
            signal_dbm: None,
            health: None,
            health_reason: None,
        };
        let facts = WifiClientFacts {
            name: "Câmera Portaria",
            presence: &presence,
        };
        let dataset = build(&facts);
        assert_eq!(dataset[fields::WIFI_CLIENT_STATUS], json!("connected"));
        assert!(!dataset.contains_key(fields::WIFI_CLIENT_SIGNAL_DBM));
        assert!(!dataset.contains_key(fields::WIFI_CLIENT_HEALTH));
        assert_eq!(
            describe(&facts),
            "Câmera Portaria conectado em AP Portaria; o AP não informou o sinal."
        );
    }
}
