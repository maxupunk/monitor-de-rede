//! Apagar a pasta que uma migração desfeita deixou em `AGENT_STACKS_DIR` (ADR
//! 026): o compose e o `.env`, com as senhas da aplicação.
//!
//! O pedido leva o projeto e a migração, nunca um caminho. A prova de que a
//! pasta é dela está no próprio compose, que a central entrega com a marca da
//! migração em cada serviço. Sai só o que ela gravou; a pasta, só se ficar
//! vazia.

use std::{io::ErrorKind, path::Path};

use agent_protocol::docker::{
    projects::ProjectOperation,
    stacks::{validate_project, StackDiscardOutcome},
    transfers::TRANSFER_LABEL,
};

use super::{
    super::{
        compose::PROJECT_LABEL,
        engine,
        project_turn::{self, busy_text, ProjectTurn},
        source::DockerEngine,
        transfers::{compose_file, COMPOSE_FILE},
        DockerError,
    },
    env_file, StacksRoot,
};

/// Apaga a pasta de `project` que a migração `transfer` criou. Sem pasta, não há
/// o que fazer.
///
/// # Errors
///
/// `Validation` com o motivo, sem ter apagado nada, quando o projeto está
/// ocupado, tem containers ou a pasta não prova que é da migração.
pub async fn run(
    engine: &dyn DockerEngine,
    root: &StacksRoot,
    project: &str,
    transfer: i64,
) -> Result<StackDiscardOutcome, DockerError> {
    validate_project(project)?;
    let busy = |operation| DockerError::Validation(busy_text(project, operation));
    if let Some(operation) = project_turn::current(project) {
        return Err(busy(operation));
    }
    let _turn = ProjectTurn::try_acquire(project, ProjectOperation::Prune).map_err(busy)?;
    let in_use = engine::list_containers(engine)
        .await?
        .iter()
        .any(|container| container.labels.get(PROJECT_LABEL).map(String::as_str) == Some(project));
    if in_use {
        return Err(DockerError::Validation(format!(
            "o projeto {project} ainda tem containers neste servidor"
        )));
    }
    discard(&root.project_dir(project), transfer).await
}

async fn discard(dir: &Path, transfer: i64) -> Result<StackDiscardOutcome, DockerError> {
    let failed = |error: std::io::Error| DockerError::Validation(error.to_string());
    match tokio::fs::symlink_metadata(dir).await {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => {
            return Err(DockerError::Validation(
                "o caminho do projeto não é uma pasta".into(),
            ))
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return Ok(StackDiscardOutcome::default());
        }
        Err(error) => return Err(failed(error)),
    }
    let names = entries(dir).await.map_err(failed)?;
    if !names.is_empty() {
        if names.iter().any(|name| name == ".git") || !is_from(dir, transfer).await {
            return Err(DockerError::Validation(
                "não há prova de que ela seja desta migração".into(),
            ));
        }
        // O compose por último: é a prova, e uma tentativa que pare no meio
        // ainda a encontra na seguinte.
        let written = names
            .iter()
            .filter(|name| is_written(name))
            .map(String::as_str)
            .chain([COMPOSE_FILE]);
        for name in written {
            match tokio::fs::remove_file(dir.join(name)).await {
                Err(error) if error.kind() != ErrorKind::NotFound => return Err(failed(error)),
                _ => {}
            }
        }
    }
    let remaining = entries(dir).await.map_err(failed)?;
    if remaining.is_empty() {
        // Só remove pasta vazia: o que aparecer agora fica.
        tokio::fs::remove_dir(dir).await.map_err(failed)?;
    }
    Ok(StackDiscardOutcome { remaining })
}

/// O `.env`, ou o temporário que uma gravação interrompida (dele ou do compose)
/// deixou.
fn is_written(name: &str) -> bool {
    name == env_file::FILE_NAME
        || [env_file::FILE_NAME, COMPOSE_FILE]
            .iter()
            .any(|file| name.starts_with(&env_file::temporary_prefix(file)))
}

async fn is_from(dir: &Path, transfer: i64) -> bool {
    let compose = dir.join(COMPOSE_FILE);
    let regular = tokio::fs::symlink_metadata(&compose)
        .await
        .is_ok_and(|metadata| metadata.is_file());
    regular
        && tokio::fs::read_to_string(&compose).await.is_ok_and(|text| {
            compose_file::is_stamped(&text, TRANSFER_LABEL, &transfer.to_string())
        })
}

async fn entries(dir: &Path) -> std::io::Result<Vec<String>> {
    let mut listing = tokio::fs::read_dir(dir).await?;
    let mut names = Vec::new();
    while let Some(entry) = listing.next_entry().await? {
        names.push(entry.file_name().to_string_lossy().into_owned());
    }
    names.sort();
    Ok(names)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    const COMPOSE: &str = "services:\n  db:\n    image: postgres:16\n";

    async fn stack(transfer: i64) -> (tempfile::TempDir, PathBuf) {
        let root = tempfile::tempdir().expect("tmp");
        let dir = root.path().join("sgc");
        let compose =
            compose_file::stamp(COMPOSE, TRANSFER_LABEL, &transfer.to_string()).expect("marca");
        env_file::write_file(&dir, COMPOSE_FILE, &compose)
            .await
            .expect("compose");
        env_file::write(&dir, "SENHA=x").await.expect("env");
        (root, dir)
    }

    #[tokio::test]
    async fn a_pasta_da_migracao_sai_inteira_e_repetir_nao_e_erro() {
        let (root, dir) = stack(7).await;
        std::fs::write(dir.join("..env.netmonitor-123"), "SENHA=x").expect("sobra");
        let done = discard(&dir, 7).await.expect("apaga");
        assert!(done.remaining.is_empty());
        assert!(!dir.exists());
        assert!(root.path().exists(), "a raiz das stacks fica");
        assert!(discard(&dir, 7)
            .await
            .expect("de novo")
            .remaining
            .is_empty());
    }

    #[tokio::test]
    async fn pasta_de_outra_origem_nao_e_tocada() {
        let (_root, dir) = stack(8).await;
        assert!(discard(&dir, 7).await.is_err(), "de outra migração");
        std::fs::write(dir.join(COMPOSE_FILE), COMPOSE).expect("compose");
        assert!(discard(&dir, 8).await.is_err(), "sem marca");
        std::fs::remove_file(dir.join(COMPOSE_FILE)).expect("sem compose");
        assert!(discard(&dir, 8).await.is_err(), "sem compose");
        assert!(dir.join(".env").exists());
    }

    #[tokio::test]
    async fn pasta_de_deploy_continuo_nao_e_tocada() {
        let (_root, dir) = stack(7).await;
        std::fs::create_dir(dir.join(".git")).expect("git");
        assert!(discard(&dir, 7).await.is_err());
        assert!(dir.join(".env").exists());
    }

    #[tokio::test]
    async fn o_que_alguem_pos_na_pasta_fica_e_e_dito() {
        let (_root, dir) = stack(7).await;
        std::fs::write(dir.join("anotacoes.txt"), "x").expect("arquivo");
        let done = discard(&dir, 7).await.expect("apaga");
        assert_eq!(done.remaining, ["anotacoes.txt"]);
        assert!(!dir.join(".env").exists(), "as senhas saem");
        assert!(!dir.join(COMPOSE_FILE).exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn link_no_lugar_da_pasta_nao_e_seguido() {
        let (root, dir) = stack(7).await;
        let link = root.path().join("outro");
        std::os::unix::fs::symlink(&dir, &link).expect("link");
        assert!(discard(&link, 7).await.is_err());
        assert!(dir.join(".env").exists());
    }
}
