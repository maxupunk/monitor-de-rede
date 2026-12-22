//! O arquivo que ainda está chegando ao destino.
//!
//! Onde existe `rename` (disco local e SFTP), o envio grava num nome
//! provisório e só o troca pelo definitivo depois de conferido: quem lista
//! nunca encontra meia cópia com cara de cópia inteira, e a retenção não a
//! conta no lugar de uma boa. No armazenamento de objetos isso não é preciso:
//! o objeto só aparece quando o envio é concluído.
//!
//! Uma queda no meio deixa o provisório para trás. Ele tem um nome que só este
//! sistema usa, então o envio seguinte na mesma pasta pode apagá-lo sem risco
//! de tocar num arquivo do operador.

use std::time::{Duration, SystemTime};

use super::StorageError;

const PREFIX: &str = ".netmonitor-";
const SUFFIX: &str = ".parcial";

/// Provisório parado há mais que isto é de um envio que morreu: um em
/// andamento atualiza a data do arquivo a cada bloco. A folga absorve a
/// diferença de relógio com o servidor do destino.
const ABANDONED_AFTER: Duration = Duration::from_secs(24 * 60 * 60);

/// Nome provisório de um envio. Não carrega o nome final: um nome no limite
/// do sistema de arquivos passaria dele com qualquer acréscimo.
#[must_use]
pub fn partial_name() -> String {
    format!("{PREFIX}{}{SUFFIX}", uuid::Uuid::new_v4().simple())
}

/// O arquivo é o provisório de um envio que não terminou?
#[must_use]
pub fn is_abandoned(name: &str, modified: Option<SystemTime>, now: SystemTime) -> bool {
    let ours = name
        .strip_prefix(PREFIX)
        .and_then(|rest| rest.strip_suffix(SUFFIX))
        .is_some_and(|id| id.len() == 32 && id.chars().all(|c| c.is_ascii_hexdigit()));
    ours && modified
        .and_then(|modified| now.duration_since(modified).ok())
        .is_some_and(|age| age > ABANDONED_AFTER)
}

/// Confere que o destino guardou o arquivo inteiro.
///
/// # Errors
///
/// Tamanho diferente do enviado.
pub fn ensure_complete(expected: u64, stored: u64) -> Result<(), StorageError> {
    if expected == stored {
        return Ok(());
    }
    Err(StorageError::Backend(format!(
        "O arquivo não chegou inteiro ao destino ({stored} de {expected} bytes)"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn so_o_provisorio_velho_deste_sistema_e_abandonado() {
        let now = SystemTime::now();
        let old = Some(now - Duration::from_secs(48 * 60 * 60));
        let name = partial_name();

        assert!(is_abandoned(&name, old, now));
        // Em andamento, sem data ou com o relógio do destino adiantado.
        assert!(!is_abandoned(&name, Some(now), now));
        assert!(!is_abandoned(&name, None, now));
        assert!(!is_abandoned(
            &name,
            Some(now + Duration::from_secs(60)),
            now
        ));
        for other in [
            "copia.sql.gz",
            ".netmonitor-notas.parcial",
            ".copia.sql.gz.0123456789abcdef0123456789abcdef.tmp",
        ] {
            assert!(!is_abandoned(other, old, now), "apagaria {other}");
        }
    }

    #[test]
    fn arquivo_truncado_e_recusado() {
        assert!(ensure_complete(10, 10).is_ok());
        let error = ensure_complete(10, 4).unwrap_err();
        assert!(error.message().contains("4 de 10 bytes"), "{error}");
    }
}
