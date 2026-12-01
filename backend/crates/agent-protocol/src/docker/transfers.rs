//! Mover ou copiar um projeto entre servidores (ADR 026): o que atravessa o
//! fio.
//!
//! Os bytes vão **origem → central → destino**, cada perna pelo canal do seu
//! agente: nenhum agente fala com outro, e nenhum abre porta (ADR 011). Do
//! lado do fio são duas pontes novas, ambas sob a permissão `migrate`:
//!
//! * `Command::ImageSave` — na origem, o `docker save` de uma imagem que só
//!   existe ali, só de ida; a central a entrega ao destino pelo
//!   `Command::ImageImport` que já existe;
//! * `Command::VolumeImport` — no destino, grava um volume a partir do tar
//!   que a central retransmite do `Command::VolumeExport` da origem. Fechada a
//!   escrita, o agente responde pela própria ponte com o
//!   [`VolumeImportReport`]: quantos bytes chegaram e o SHA-256 deles, que a
//!   central confere com o que ela mesma mandou.
//!
//! * `Command::VolumeSync` (protocolo 9) — o `rsync` em duas passadas: no
//!   destino, um auxiliar com `rsync --server --daemon` na entrada e saída
//!   padrão; na origem, um auxiliar com o cliente. A central liga as duas
//!   pontes e copia os bytes nos dois sentidos — os agentes nunca se falam.
//!   O código de saída diferente de zero vira erro na própria ponte.
//!
//! A validação abaixo roda **dos dois lados**: a central não manda ao fio o
//! que o agente recusaria, e o agente recusa antes de tocar a Engine.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::{images::validate_reference, DockerError};

/// Label que marca o volume criado por uma migração: a segunda passada do
/// `rsync` só grava num volume que a primeira criou.
pub const TRANSFER_LABEL: &str = "com.netmonitor.transfer";

/// Teto do relatório que o agente escreve no fim de uma ponte de importação.
pub const REPORT_MAX_BYTES: u64 = 64 * 1024;
/// Labels que um volume importado pode receber (as do compose do destino).
pub const MAX_VOLUME_LABELS: usize = 32;

fn invalid(message: impl Into<String>) -> DockerError {
    DockerError::Validation(message.into())
}

/// Nome de volume como a Engine aceita: `[a-zA-Z0-9][a-zA-Z0-9_.-]+`.
///
/// # Errors
///
/// `Validation` fora do formato.
pub fn validate_volume_name(name: &str) -> Result<(), DockerError> {
    let valid = (2..=255).contains(&name.len())
        && name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'));
    if valid {
        Ok(())
    } else {
        Err(invalid(format!(
            "Nome de volume inválido: \"{name}\" (letras, números, '_', '.' e '-')"
        )))
    }
}

/// Gravar um volume a partir de um tar (`Command::VolumeImport`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VolumeImportRequest {
    /// O volume no destino; criado se não existir.
    pub name: String,
    /// Labels do volume criado — as do compose, para o `up` do destino
    /// reconhecê-lo como dele.
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    /// Gravar por cima de um volume que já tem dados. Falso por padrão: um
    /// volume com dados no destino é recusado, nunca misturado.
    #[serde(default)]
    pub replace: bool,
}

impl VolumeImportRequest {
    /// # Errors
    ///
    /// `Validation` com o primeiro problema encontrado.
    pub fn validate(&self) -> Result<(), DockerError> {
        validate_volume_name(&self.name)?;
        if self.labels.len() > MAX_VOLUME_LABELS {
            return Err(invalid(format!(
                "Informe no máximo {MAX_VOLUME_LABELS} labels por volume"
            )));
        }
        for (key, value) in &self.labels {
            if key.is_empty()
                || key.len() > 128
                || value.len() > 1024
                || key.chars().chain(value.chars()).any(char::is_control)
            {
                return Err(invalid(format!("Label de volume inválida: \"{key}\"")));
            }
        }
        Ok(())
    }
}

/// O que o agente responde, pela própria ponte, ao fim de um
/// `VolumeImport`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VolumeImportReport {
    /// Bytes do tar que chegaram ao agente.
    pub bytes: u64,
    /// SHA-256 (hex) desses bytes.
    pub sha256: String,
    /// Por que a gravação falhou; `None` quando o volume ficou gravado.
    pub error: Option<String>,
}

/// O `docker save` de uma imagem (`Command::ImageSave`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageSaveRequest {
    /// `nome:tag` como o container a usa.
    pub reference: String,
}

impl ImageSaveRequest {
    /// # Errors
    ///
    /// `Validation` para referência fora do formato.
    pub fn validate(&self) -> Result<(), DockerError> {
        validate_reference(&self.reference)
    }
}

/// O lado de um auxiliar do `rsync`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncRole {
    /// Na origem: o cliente, que lê o volume (montado só para leitura).
    Sender,
    /// No destino: o servidor, que grava no volume.
    Receiver,
}

/// Uma passada do `rsync` num lado (`Command::VolumeSync`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VolumeSyncRequest {
    pub name: String,
    pub role: SyncRole,
    /// A imagem do auxiliar (`netmonitor-rsync:<versão>`), já no host.
    pub image: String,
    /// A migração: o destino marca o volume que cria com ela
    /// ([`TRANSFER_LABEL`]) e só aceita gravar de novo num volume dela.
    pub transfer: i64,
    /// Labels do volume criado no destino (as do compose).
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    /// Passada quente, com a origem no ar: arquivo que sumiu no meio
    /// (código 24 do `rsync`) não é erro.
    #[serde(default)]
    pub tolerate_vanished: bool,
}

impl VolumeSyncRequest {
    /// # Errors
    ///
    /// `Validation` com o primeiro problema encontrado.
    pub fn validate(&self) -> Result<(), DockerError> {
        validate_volume_name(&self.name)?;
        validate_reference(&self.image)?;
        if self.transfer <= 0 {
            return Err(invalid("Migração inválida"));
        }
        VolumeImportRequest {
            name: self.name.clone(),
            labels: self.labels.clone(),
            replace: false,
        }
        .validate()
    }
}

/// O tamanho dos volumes do host (`DockerCall::DiskUsage`), em bytes; o
/// volume que a Engine não mediu fica de fora.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiskUsage {
    pub volumes: BTreeMap<String, u64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nome_de_volume_segue_a_regra_da_engine() {
        for good in ["sgc_pgdata", "dados", "a1.b-c_d"] {
            assert!(validate_volume_name(good).is_ok(), "{good}");
        }
        for bad in ["", "a", "_x", "../x", "a/b", "a b", "-v"] {
            assert!(validate_volume_name(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn pedido_de_volume_limita_as_labels() {
        let mut request = VolumeImportRequest {
            name: "novo_pgdata".into(),
            labels: BTreeMap::from([(
                "com.docker.compose.project".to_string(),
                "novo".to_string(),
            )]),
            replace: false,
        };
        assert!(request.validate().is_ok());
        request.labels.insert("x\n".into(), "y".into());
        assert!(request.validate().is_err());
        request.labels = (0..=MAX_VOLUME_LABELS)
            .map(|i| (format!("l{i}"), String::new()))
            .collect();
        assert!(request.validate().is_err());
    }

    #[test]
    fn pedido_sem_labels_nem_replace_usa_o_padrao() {
        let request: VolumeImportRequest =
            serde_json::from_value(serde_json::json!({ "name": "dados" })).expect("json");
        assert!(request.labels.is_empty());
        assert!(!request.replace);
    }

    #[test]
    fn passada_do_rsync_e_validada() {
        let mut request = VolumeSyncRequest {
            name: "sgc_pgdata".into(),
            role: SyncRole::Receiver,
            image: "netmonitor-rsync:0.1.0".into(),
            transfer: 7,
            labels: BTreeMap::new(),
            tolerate_vanished: true,
        };
        assert!(request.validate().is_ok());
        request.transfer = 0;
        assert!(request.validate().is_err());
        request.transfer = 7;
        request.image = "--privileged".into();
        assert!(request.validate().is_err());
        let json = serde_json::to_value(SyncRole::Sender).unwrap();
        assert_eq!(json, "sender");
    }

    #[test]
    fn imagem_salva_precisa_de_referencia_valida() {
        assert!(ImageSaveRequest {
            reference: "minha-app:latest".into()
        }
        .validate()
        .is_ok());
        assert!(ImageSaveRequest {
            reference: "--output=/etc".into()
        }
        .validate()
        .is_err());
    }
}
