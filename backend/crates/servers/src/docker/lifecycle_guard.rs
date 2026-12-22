//! Recusas comuns a quem para um container e conta com ele depois (limpar
//! logs, atualizar a imagem, migrar entre servidores).

use serde_json::Value;

use super::DockerError;

/// Recusa container com `AutoRemove` (`docker run --rm`): o `stop` o apaga na
/// hora, com os volumes anônimos, e não sobra o que religar.
///
/// # Errors
///
/// `Validation` com o motivo e o que fazer.
pub(crate) fn refuse_auto_remove(inspect: &Value) -> Result<(), DockerError> {
    let auto_remove = inspect
        .pointer("/HostConfig/AutoRemove")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if auto_remove {
        return Err(DockerError::Validation(
            "Este container tem remoção automática (--rm): parado, a Engine o apaga e não há como \
             voltar atrás. Recrie-o sem --rm para fazer isto por aqui"
                .into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn so_o_container_com_rm_e_recusado() {
        let with = |value| json!({ "HostConfig": { "AutoRemove": value } });
        assert!(matches!(
            refuse_auto_remove(&with(true)),
            Err(DockerError::Validation(_))
        ));
        assert!(refuse_auto_remove(&with(false)).is_ok());
        assert!(refuse_auto_remove(&json!({})).is_ok());
    }
}
