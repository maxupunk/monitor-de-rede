//! Recusas comuns a quem para um container e conta com ele depois (limpar
//! logs, atualizar a imagem, migrar entre servidores).

use std::{
    collections::HashSet,
    sync::{LazyLock, Mutex, PoisonError},
};

use serde_json::Value;

use super::DockerError;

/// Os containers (id e nome) em que uma operação deste agente está mexendo.
static BUSY: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

/// A vez de parar, renomear ou recriar um container. Duas ao mesmo tempo se
/// atropelariam: a volta de uma desfaria o que a outra acabou de criar.
pub(crate) struct ContainerTurn([String; 2]);

impl ContainerTurn {
    /// O nome entra junto: no meio da troca ele já é do container novo.
    ///
    /// # Errors
    ///
    /// `Validation` com outra operação em curso.
    pub(crate) fn acquire(id: &str, name: &str) -> Result<Self, DockerError> {
        let name = name.trim_start_matches('/');
        let keys = [id.to_string(), name.to_string()];
        let mut busy = BUSY.lock().unwrap_or_else(PoisonError::into_inner);
        if keys.iter().any(|key| busy.contains(key)) {
            return Err(DockerError::Validation(format!(
                "Outra operação já está mexendo no container {name}: espere ela terminar"
            )));
        }
        busy.extend(keys.iter().cloned());
        Ok(Self(keys))
    }
}

/// Nenhum container no meio de uma troca?
pub(crate) fn idle() -> bool {
    BUSY.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .is_empty()
}

impl Drop for ContainerTurn {
    fn drop(&mut self) {
        let mut busy = BUSY.lock().unwrap_or_else(PoisonError::into_inner);
        for key in &self.0 {
            busy.remove(key);
        }
    }
}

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
    fn um_container_uma_operacao_por_vez() {
        let first = ContainerTurn::acquire("id-antigo", "/turno-web").expect("primeira");
        assert!(ContainerTurn::acquire("id-novo", "turno-web").is_err());
        assert!(ContainerTurn::acquire("id-antigo", "turno-web-old-1").is_err());
        assert!(ContainerTurn::acquire("id-outro", "turno-api").is_ok());
        drop(first);
        assert!(ContainerTurn::acquire("id-novo", "turno-web").is_ok());
    }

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
