//! Workspace efêmero de um runner nativo Windows (ADR 034).
//!
//! Cada execução recebe um diretório isolado `<state_dir>\runners\<name>\`:
//! - `bin` e `externals` ligados ao pacote compartilhado do runner por
//!   **junction NTFS** no Windows (`cmd /C mklink /J`, funciona sem admin!);
//! - `_work`, `_diag` e `_temp` limpos e exclusivos do job;
//! - `TEMP`, `TMP` e `RUNNER_TEMP` apontando para `_temp`;
//! - quando `tool_cache == true`, `RUNNER_TOOL_CACHE` e `PUB_CACHE` apontam
//!   para subdiretórios controlados em `<state_dir>\runner-cache\pool-<id>\`.
//!
//! Na limpeza ([`cleanup`]), as junctions `bin` e `externals` são removidas
//! **primeiro** via `remove_dir` (sem nunca seguir o alvo) antes de apagar o
//! restante do workspace.

use std::{
    fs, io,
    path::{Path, PathBuf},
    time::Duration,
};

use agent_protocol::docker::ci_runners::validate_runner_name;

use super::binary::listener_path;
use crate::docker::DockerError;

/// Tentativas extras de remoção no Windows com backoff progressivo para
/// tolerar handles de `msbuild.exe`/`cl.exe`/`dart.exe` ou do antivírus
/// fechando após `TerminateJobObject`.
const CLEANUP_ATTEMPTS: usize = 8;
const CLEANUP_BACKOFF_STEP_MS: u64 = 120;

fn cleanup_backoff(attempt: usize) -> Duration {
    Duration::from_millis(
        CLEANUP_BACKOFF_STEP_MS.saturating_mul((attempt as u64).saturating_add(1)),
    )
}

/// Estrutura em disco de um workspace efêmero preparado para execução.
#[derive(Debug, Clone)]
pub struct RunnerWorkspace {
    pub root: PathBuf,
    pub work_dir: PathBuf,
    pub diag_dir: PathBuf,
    pub temp_dir: PathBuf,
    pub listener_exe: PathBuf,
    pub tool_cache_dir: Option<PathBuf>,
    pub pub_cache_dir: Option<PathBuf>,
}

impl RunnerWorkspace {
    /// Variáveis de ambiente não-secretas do processo do runner.
    ///
    /// A configuração JIT (`ACTIONS_RUNNER_INPUT_JITCONFIG`) **nunca** entra
    /// aqui: ela é injetada diretamente no `Command::env` no momento do spawn.
    #[must_use]
    pub fn env_vars(&self) -> Vec<(String, String)> {
        let temp = self.temp_dir.to_string_lossy().to_string();
        let mut vars = vec![
            ("TEMP".to_string(), temp.clone()),
            ("TMP".to_string(), temp.clone()),
            ("RUNNER_TEMP".to_string(), temp),
        ];
        if let Some(dir) = &self.tool_cache_dir {
            vars.push((
                "RUNNER_TOOL_CACHE".to_string(),
                dir.to_string_lossy().to_string(),
            ));
        }
        if let Some(dir) = &self.pub_cache_dir {
            vars.push(("PUB_CACHE".to_string(), dir.to_string_lossy().to_string()));
        }
        vars
    }
}

/// Prepara `<state_dir>\runners\<name>\` com junctions para `bin` e
/// `externals`, diretórios efêmeros limpos e cache opcional por pool.
///
/// # Errors
///
/// `Validation` para `name` ou `pool_id` inválidos; `Engine` para falhas de E/S.
pub fn prepare(
    state_dir: &Path,
    bin_dir: &Path,
    pool_id: i64,
    name: &str,
    tool_cache: bool,
) -> Result<RunnerWorkspace, DockerError> {
    if pool_id <= 0 {
        return Err(DockerError::Validation("Pool de runners inválido".into()));
    }
    validate_runner_name(name)?;

    let root = state_dir.join("runners").join(name);
    if fs::symlink_metadata(&root).is_ok() {
        cleanup(&root).map_err(|error| {
            tracing::error!(%error, dir = %root.display(), "falha ao limpar workspace anterior do runner");
            DockerError::Engine
        })?;
    }

    let work_dir = root.join("_work");
    let diag_dir = root.join("_diag");
    let temp_dir = root.join("_temp");
    for dir in [&root, &work_dir, &diag_dir, &temp_dir] {
        fs::create_dir_all(dir).map_err(|error| {
            tracing::error!(%error, dir = %dir.display(), "falha ao criar diretório do workspace");
            DockerError::Engine
        })?;
    }

    let src_bin = bin_dir.join("bin");
    if !src_bin.is_dir() {
        let _ = cleanup(&root);
        return Err(DockerError::Validation(format!(
            "Diretório de binários do runner não contém 'bin': {}",
            bin_dir.display()
        )));
    }
    link_directory(&src_bin, &root.join("bin")).map_err(|error| {
        tracing::error!(%error, "falha ao vincular pasta bin do runner");
        let _ = cleanup(&root);
        DockerError::Engine
    })?;

    let src_externals = bin_dir.join("externals");
    if src_externals.is_dir() {
        link_directory(&src_externals, &root.join("externals")).map_err(|error| {
            tracing::error!(%error, "falha ao vincular pasta externals do runner");
            let _ = cleanup(&root);
            DockerError::Engine
        })?;
    }

    let (tool_cache_dir, pub_cache_dir) = if tool_cache {
        let cache_root = state_dir
            .join("runner-cache")
            .join(format!("pool-{pool_id}"));
        let tc = cache_root.join("toolcache");
        let pub_dir = cache_root.join("pub");
        fs::create_dir_all(&tc).map_err(|_| DockerError::Engine)?;
        fs::create_dir_all(&pub_dir).map_err(|_| DockerError::Engine)?;
        (Some(tc), Some(pub_dir))
    } else {
        (None, None)
    };

    let listener_exe = listener_path(&root);
    Ok(RunnerWorkspace {
        root,
        work_dir,
        diag_dir,
        temp_dir,
        listener_exe,
        tool_cache_dir,
        pub_cache_dir,
    })
}

/// Remove o workspace efêmero com segurança: desfaz **primeiro** as junctions
/// (`bin` e `externals`) via `remove_dir` sem jamais atravessar para o pacote
/// compartilhado, e só então remove o diretório do runner.
///
/// # Errors
///
/// Erro de E/S caso o diretório não possa ser removido após tentativas.
pub fn cleanup(dir: &Path) -> io::Result<()> {
    if fs::symlink_metadata(dir).is_err() {
        return Ok(());
    }

    let mut last_error = None;
    for attempt in 0..CLEANUP_ATTEMPTS {
        // Remove primeiro os vínculos sem seguir o alvo.
        let mut links_error = None;
        for entry in ["bin", "externals"] {
            if let Err(error) = remove_link_or_dir(&dir.join(entry)) {
                links_error = Some(error);
                break;
            }
        }
        if let Some(error) = links_error {
            last_error = Some(error);
        } else {
            match fs::remove_dir_all(dir) {
                Ok(()) => return Ok(()),
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
                Err(error) => last_error = Some(error),
            }
        }
        if attempt + 1 < CLEANUP_ATTEMPTS {
            std::thread::sleep(cleanup_backoff(attempt));
        }
    }
    Err(last_error.unwrap_or_else(|| io::Error::other("falha ao remover workspace")))
}

fn remove_link_or_dir(path: &Path) -> io::Result<()> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };

    if is_link_or_junction(&meta) {
        #[cfg(windows)]
        {
            // No Windows, junctions e symlinks de diretório são removidos com
            // `remove_dir`, sem nunca tocar no conteúdo do diretório alvo.
            match fs::remove_dir(path) {
                Ok(()) => return Ok(()),
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
                Err(error) => return Err(error),
            }
        }
        #[cfg(not(windows))]
        {
            match fs::remove_file(path) {
                Ok(()) => return Ok(()),
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
                Err(error) => return Err(error),
            }
        }
    }

    // Fallback (caso tenha sido copiado em filesystem sem suporte a junction).
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn is_link_or_junction(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        meta.file_type().is_symlink()
            || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

#[cfg(windows)]
fn link_directory(target: &Path, link: &Path) -> io::Result<()> {
    use std::process::{Command, Stdio};

    let abs_target = fs::canonicalize(target).unwrap_or_else(|_| target.to_path_buf());
    let clean_target = strip_verbatim_prefix(&abs_target);
    let clean_link = strip_verbatim_prefix(link);

    // `mklink /J` cria uma junction NTFS e funciona sem privilégios de Administrador.
    let status = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&clean_link)
        .arg(&clean_target)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();

    if matches!(status, Ok(s) if s.success()) {
        return Ok(());
    }

    tracing::warn!(
        target = %clean_target.display(),
        link = %clean_link.display(),
        "mklink /J falhou; usando cópia segura como fallback"
    );
    copy_dir_recursive(target, link)
}

#[cfg(windows)]
fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if let Some(stripped) = raw.strip_prefix(r"\\?\") {
        // Só remove `\\?\` para caminhos de drive (`C:\...`), mantendo UNC (`\\?\UNC\...`).
        if !stripped.starts_with("UNC\\") {
            return PathBuf::from(stripped);
        }
    }
    path.to_path_buf()
}

#[cfg(not(windows))]
fn link_directory(target: &Path, link: &Path) -> io::Result<()> {
    let abs_target = fs::canonicalize(target).unwrap_or_else(|_| target.to_path_buf());
    std::os::unix::fs::symlink(abs_target, link)
}

#[cfg(windows)]
fn copy_dir_recursive(src: &Path, dst: &Path) -> io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let dst_path = dst.join(entry.file_name());
        if file_type.is_dir() {
            copy_dir_recursive(&entry.path(), &dst_path)?;
        } else if file_type.is_file() {
            fs::copy(entry.path(), dst_path)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleanup_usa_oito_tentativas_com_backoff_progressivo() {
        assert_eq!(CLEANUP_ATTEMPTS, 8);
        assert_eq!(cleanup_backoff(0), Duration::from_millis(120));
        assert_eq!(cleanup_backoff(1), Duration::from_millis(240));
        assert_eq!(cleanup_backoff(7), Duration::from_millis(960));
    }

    #[test]
    fn recusa_nome_com_path_traversal_ou_pool_invalido() {
        let tmp = tempfile::tempdir().unwrap();
        let template = tmp.path().join("template");
        fs::create_dir_all(template.join("bin")).unwrap();

        assert!(prepare(tmp.path(), &template, 1, "../escape", false).is_err());
        assert!(prepare(tmp.path(), &template, 1, "netmonitor-../../a", false).is_err());
        assert!(prepare(tmp.path(), &template, 0, "netmonitor-win-1", false).is_err());
    }

    #[test]
    fn env_vars_configura_temp_e_cache_opcional() {
        let tmp = tempfile::tempdir().unwrap();
        let template = tmp.path().join("template");
        fs::create_dir_all(template.join("bin")).unwrap();
        fs::create_dir_all(template.join("externals")).unwrap();

        let ws_no_cache = prepare(tmp.path(), &template, 4, "netmonitor-win-1", false).unwrap();
        let vars_no_cache = ws_no_cache.env_vars();
        assert!(vars_no_cache.iter().any(|(k, _)| k == "TEMP"));
        assert!(vars_no_cache.iter().any(|(k, _)| k == "TMP"));
        assert!(vars_no_cache.iter().any(|(k, _)| k == "RUNNER_TEMP"));
        assert!(!vars_no_cache.iter().any(|(k, _)| k == "RUNNER_TOOL_CACHE"));
        assert!(!vars_no_cache.iter().any(|(k, _)| k == "PUB_CACHE"));
        cleanup(&ws_no_cache.root).unwrap();

        let ws_cache = prepare(tmp.path(), &template, 4, "netmonitor-win-2", true).unwrap();
        let vars_cache = ws_cache.env_vars();
        let tc = vars_cache
            .iter()
            .find(|(k, _)| k == "RUNNER_TOOL_CACHE")
            .map(|(_, v)| v.as_str())
            .unwrap();
        let pub_cache = vars_cache
            .iter()
            .find(|(k, _)| k == "PUB_CACHE")
            .map(|(_, v)| v.as_str())
            .unwrap();
        assert!(tc.contains("pool-4"));
        assert!(pub_cache.contains("pool-4"));
        assert!(Path::new(tc).is_dir());
        assert!(Path::new(pub_cache).is_dir());
        cleanup(&ws_cache.root).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn cleanup_remove_workspace_e_junctions_sem_tocar_no_template() {
        let tmp = tempfile::tempdir().unwrap();
        let state_dir = tmp.path().join("state");
        let template = tmp.path().join("template");
        fs::create_dir_all(template.join("bin")).unwrap();
        fs::create_dir_all(template.join("externals")).unwrap();

        let bin_file = template.join("bin").join("file.txt");
        let ext_file = template.join("externals").join("file.txt");
        fs::write(&bin_file, "binario-intacto").unwrap();
        fs::write(&ext_file, "externals-intacto").unwrap();

        let ws = prepare(&state_dir, &template, 7, "netmonitor-win-junc-1", false).unwrap();

        // Confirma que `bin` e `externals` são junctions NTFS.
        let bin_meta = fs::symlink_metadata(ws.root.join("bin")).unwrap();
        let ext_meta = fs::symlink_metadata(ws.root.join("externals")).unwrap();
        assert!(
            is_link_or_junction(&bin_meta),
            "esperava junction NTFS em bin"
        );
        assert!(
            is_link_or_junction(&ext_meta),
            "esperava junction NTFS em externals"
        );
        assert_eq!(
            fs::read_to_string(ws.root.join("bin").join("file.txt")).unwrap(),
            "binario-intacto"
        );

        // Escreve lixo no `_work` e `_temp`.
        fs::write(ws.work_dir.join("lixo.txt"), "temporario").unwrap();
        fs::write(ws.temp_dir.join("tmp.txt"), "temporario").unwrap();

        cleanup(&ws.root).unwrap();

        assert!(!ws.work_dir.exists(), "_work deveria ter sido removido");
        assert!(!ws.root.exists(), "raiz do workspace deveria ter sumido");
        assert_eq!(
            fs::read_to_string(&bin_file).unwrap(),
            "binario-intacto",
            "template/bin/file.txt precisa permanecer intacto"
        );
        assert_eq!(
            fs::read_to_string(&ext_file).unwrap(),
            "externals-intacto",
            "template/externals/file.txt precisa permanecer intacto"
        );
    }
}
