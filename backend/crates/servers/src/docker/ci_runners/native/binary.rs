//! Resolução, download verificado por SHA-256 e extração atômica do pacote
//! oficial `actions-runner-win-x64` (ADR 034).
//!
//! Ordem de resolução:
//! 1. `AGENT_RUNNER_BIN_DIR` (se definido e contiver `bin\Runner.Listener.exe`
//!    no Windows / `bin/Runner.Listener` no Unix), sem baixar nada;
//! 2. `<state_dir>\runner-runtime\v<version>\`, baixado da release oficial do
//!    `actions/runner` e validado por SHA-256 antes da extração.
//!
//! Customizar a versão exige informar **ambas** `AGENT_RUNNER_VERSION` e
//! `AGENT_RUNNER_SHA256`: a verificação de integridade nunca é ignorada.

use std::{
    fs::File,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};

use futures::StreamExt;
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;
use uuid::Uuid;

use super::super::{RunnerChunk, RunnerEvents};
use crate::docker::DockerError;

/// Diretório pré-instalado opcional com `bin\Runner.Listener.exe`.
pub const BIN_DIR_ENV: &str = "AGENT_RUNNER_BIN_DIR";
/// Versão customizada do pacote oficial `actions-runner-win-x64`.
pub const VERSION_ENV: &str = "AGENT_RUNNER_VERSION";
/// SHA-256 hexadecimal (64 chars) obrigatório quando `AGENT_RUNNER_VERSION` é definido.
pub const SHA256_ENV: &str = "AGENT_RUNNER_SHA256";

/// Versão estável oficial pinada (`actions/runner` v2.338.2, mesma base da
/// imagem oficial em `DEFAULT_RUNNER_IMAGE_TAG`).
pub const DEFAULT_RUNNER_VERSION: &str = "2.338.2";
/// SHA-256 oficial publicado na release `v2.338.2` de `actions/runner` para
/// `actions-runner-win-x64-2.338.2.zip`.
pub const DEFAULT_WIN_X64_SHA256: &str =
    "a1f17aa987fc8158bc7521d284912267a0d01b7c2c4684b33c86783b5e8221cc";

const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(15 * 60);
const PROGRESS_STEP_BYTES: u64 = 10 * 1024 * 1024;
/// Tentativas de `rename` na instalação atômica do pacote para tolerar
/// `ERROR_ACCESS_DENIED` transitório do Windows Defender sobre `.exe`/`.dll`.
const RENAME_ATTEMPTS: usize = 5;
const RENAME_BACKOFF: Duration = Duration::from_millis(200);

/// Especificação validada de versão, URL oficial e SHA-256 esperado.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BinarySpec {
    pub version: String,
    pub sha256: String,
    pub url: String,
}

/// Pacote pronto para uso no host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedBinary {
    pub dir: PathBuf,
    pub version: String,
}

/// Caminho do executável `Runner.Listener` dentro do diretório de binários.
#[must_use]
pub fn listener_path(bin_dir: &Path) -> PathBuf {
    let exe = if cfg!(windows) {
        "Runner.Listener.exe"
    } else {
        "Runner.Listener"
    };
    bin_dir.join("bin").join(exe)
}

/// Confere se `bin_dir` contém o binário do listener do runner.
#[must_use]
pub fn is_valid_bin_dir(bin_dir: &Path) -> bool {
    listener_path(bin_dir).is_file()
}

/// Diretório gerenciado para a versão `version` dentro do `state_dir`.
#[must_use]
pub fn version_dir(state_dir: &Path, version: &str) -> PathBuf {
    state_dir.join("runner-runtime").join(format!("v{version}"))
}

/// Resolve a especificação de download a partir das variáveis de ambiente.
///
/// # Errors
///
/// `Validation` se apenas uma entre versão e SHA-256 foi definida, ou se
/// qualquer uma tiver formato inválido.
pub fn resolve_spec(
    version_env: Option<&str>,
    sha256_env: Option<&str>,
) -> Result<BinarySpec, DockerError> {
    let version = version_env.map(str::trim).filter(|s| !s.is_empty());
    let sha256 = sha256_env.map(str::trim).filter(|s| !s.is_empty());

    let (version, sha256) = match (version, sha256) {
        (None, None) => (
            DEFAULT_RUNNER_VERSION.to_string(),
            DEFAULT_WIN_X64_SHA256.to_string(),
        ),
        (Some(v), Some(hash)) => (validate_version(v)?, validate_sha256(hash)?),
        _ => {
            return Err(DockerError::Validation(format!(
                "{VERSION_ENV} e {SHA256_ENV} devem ser definidos juntos (a verificação SHA-256 é obrigatória)"
            )));
        }
    };

    let url = format!(
        "https://github.com/actions/runner/releases/download/v{version}/actions-runner-win-x64-{version}.zip"
    );
    Ok(BinarySpec {
        version,
        sha256,
        url,
    })
}

fn validate_version(raw: &str) -> Result<String, DockerError> {
    let trimmed = raw.trim().strip_prefix('v').unwrap_or(raw.trim());
    let valid = !trimmed.is_empty()
        && trimmed.len() <= 32
        && trimmed
            .split('.')
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()));
    if valid {
        Ok(trimmed.to_string())
    } else {
        Err(DockerError::Validation(format!(
            "{VERSION_ENV} inválido: '{raw}' (ex.: 2.338.2)"
        )))
    }
}

fn validate_sha256(raw: &str) -> Result<String, DockerError> {
    let normalized = raw.trim().to_ascii_lowercase();
    let valid = normalized.len() == 64
        && normalized
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    if valid {
        Ok(normalized)
    } else {
        Err(DockerError::Validation(format!(
            "{SHA256_ENV} inválido (esperados 64 dígitos hexadecimais)"
        )))
    }
}

fn env_non_empty(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// Verifica instantaneamente se o binário do runner já está pronto, sem baixar.
#[must_use]
pub fn is_ready(state_dir: &Path) -> (bool, Option<String>) {
    if let Some(custom_dir) = env_non_empty(BIN_DIR_ENV) {
        let dir = PathBuf::from(&custom_dir);
        if is_valid_bin_dir(&dir) {
            let version = env_non_empty(VERSION_ENV)
                .or_else(|| {
                    dir.file_name()
                        .and_then(|n| n.to_str())
                        .and_then(|n| n.strip_prefix('v'))
                        .map(String::from)
                })
                .unwrap_or_else(|| "custom".to_string());
            return (true, Some(version));
        }
        return (false, None);
    }

    let Ok(spec) = resolve_spec(
        env_non_empty(VERSION_ENV).as_deref(),
        env_non_empty(SHA256_ENV).as_deref(),
    ) else {
        return (false, None);
    };

    let target = version_dir(state_dir, &spec.version);
    if is_valid_bin_dir(&target) {
        (true, Some(spec.version))
    } else {
        (false, None)
    }
}

/// Garante que o pacote do runner esteja presente e íntegro, baixando e
/// extraindo atomicamente se necessário.
///
/// # Errors
///
/// `Validation` para configuração/SHA-256 inválido ou pacote corrompido;
/// `Unavailable` quando o download falha; `Engine` em falhas de E/S.
pub async fn ensure(
    state_dir: &Path,
    download_lock: &Mutex<()>,
    events: &RunnerEvents,
) -> Result<ResolvedBinary, DockerError> {
    if let Some(custom_dir) = env_non_empty(BIN_DIR_ENV) {
        let dir = PathBuf::from(&custom_dir);
        if is_valid_bin_dir(&dir) {
            let version = env_non_empty(VERSION_ENV).unwrap_or_else(|| "custom".to_string());
            return Ok(ResolvedBinary { dir, version });
        }
        return Err(DockerError::Validation(format!(
            "{BIN_DIR_ENV} ('{custom_dir}') não contém {}",
            listener_path(Path::new("")).display()
        )));
    }

    let spec = resolve_spec(
        env_non_empty(VERSION_ENV).as_deref(),
        env_non_empty(SHA256_ENV).as_deref(),
    )?;
    let target = version_dir(state_dir, &spec.version);
    if is_valid_bin_dir(&target) {
        return Ok(ResolvedBinary {
            dir: target,
            version: spec.version,
        });
    }

    let _guard = download_lock.lock().await;
    if is_valid_bin_dir(&target) {
        return Ok(ResolvedBinary {
            dir: target,
            version: spec.version,
        });
    }

    download_and_install(state_dir, &spec, &target, events).await?;
    Ok(ResolvedBinary {
        dir: target,
        version: spec.version,
    })
}

async fn download_and_install(
    state_dir: &Path,
    spec: &BinarySpec,
    target: &Path,
    events: &RunnerEvents,
) -> Result<(), DockerError> {
    let runtime_root = state_dir.join("runner-runtime");
    std::fs::create_dir_all(&runtime_root).map_err(|error| {
        tracing::error!(%error, dir = %runtime_root.display(), "falha ao criar diretório runner-runtime");
        DockerError::Engine
    })?;

    let tmp_id = Uuid::new_v4();
    let zip_path = runtime_root.join(format!(".download-{tmp_id}.zip"));
    let staging_dir = runtime_root.join(format!(".staging-v{}-{tmp_id}", spec.version));

    let _ = events.send(RunnerChunk::Pulling {
        line: format!("Baixando actions-runner-win-x64 v{}...", spec.version),
    });

    let download_result = download_zip_streaming(&spec.url, &zip_path, events).await;
    if let Err(error) = download_result {
        let _ = std::fs::remove_file(&zip_path);
        return Err(error);
    }

    let expected_sha = spec.sha256.clone();
    let zip_for_extract = zip_path.clone();
    let staging_for_extract = staging_dir.clone();
    let target_for_move = target.to_path_buf();
    let events_for_extract = events.clone();

    let extract_result = tokio::task::spawn_blocking(move || {
        verify_sha256_file(&zip_for_extract, &expected_sha)?;
        let _ = events_for_extract.send(RunnerChunk::Pulling {
            line: "SHA-256 verificado; extraindo pacote do runner...".to_string(),
        });
        extract_zip_atomic(&zip_for_extract, &staging_for_extract, &target_for_move)
    })
    .await
    .map_err(|_| DockerError::Engine)?;

    let _ = std::fs::remove_file(&zip_path);
    if let Err(error) = extract_result {
        let _ = std::fs::remove_dir_all(&staging_dir);
        return Err(error);
    }

    let _ = events.send(RunnerChunk::Pulling {
        line: format!("Pacote actions-runner-win-x64 v{} pronto.", spec.version),
    });
    Ok(())
}

async fn download_zip_streaming(
    url: &str,
    dest: &Path,
    events: &RunnerEvents,
) -> Result<(), DockerError> {
    let client = reqwest::Client::builder()
        .timeout(DOWNLOAD_TIMEOUT)
        .user_agent(format!(
            "netmonitor-agent/{}",
            netmonitor_core::build::app_version()
        ))
        .build()
        .map_err(|_| DockerError::Unavailable)?;

    let response = client
        .get(url)
        .send()
        .await
        .map_err(|error| {
            tracing::warn!(%error, url, "falha ao baixar pacote do runner");
            DockerError::Unavailable
        })?
        .error_for_status()
        .map_err(|error| {
            tracing::warn!(%error, url, "download do pacote do runner retornou erro HTTP");
            DockerError::Unavailable
        })?;

    let total = response.content_length();
    let mut file = File::create(dest).map_err(|_| DockerError::Engine)?;
    let mut stream = response.bytes_stream();
    let mut downloaded: u64 = 0;
    let mut next_report: u64 = PROGRESS_STEP_BYTES;

    while let Some(chunk) = stream.next().await {
        let bytes = chunk.map_err(|_| DockerError::Unavailable)?;
        file.write_all(&bytes).map_err(|_| DockerError::Engine)?;
        downloaded = downloaded.saturating_add(bytes.len() as u64);
        if downloaded >= next_report {
            next_report = downloaded.saturating_add(PROGRESS_STEP_BYTES);
            let line = match total {
                Some(total) if total > 0 => format!(
                    "Baixando pacote do runner: {} MB / {} MB",
                    downloaded / (1024 * 1024),
                    total / (1024 * 1024)
                ),
                _ => format!(
                    "Baixando pacote do runner: {} MB",
                    downloaded / (1024 * 1024)
                ),
            };
            let _ = events.send(RunnerChunk::Pulling { line });
        }
    }
    file.flush().map_err(|_| DockerError::Engine)?;
    Ok(())
}

/// Valida o SHA-256 de `zip_path` contra `expected_hex`.
///
/// # Errors
///
/// `Validation` quando o hash não confere; `Engine` em erro de leitura.
pub fn verify_sha256_file(zip_path: &Path, expected_hex: &str) -> Result<(), DockerError> {
    let mut file = File::open(zip_path).map_err(|_| DockerError::Engine)?;
    let mut hasher = Sha256::new();
    let mut buf = [0_u8; 64 * 1024];
    loop {
        let read = file.read(&mut buf).map_err(|_| DockerError::Engine)?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
    }
    let actual = hex::encode(hasher.finalize());
    if actual != expected_hex {
        return Err(DockerError::Validation(format!(
            "SHA-256 do pacote do runner não confere (esperado {expected_hex}, obtido {actual})"
        )));
    }
    Ok(())
}

/// Extrai `zip_path` para `staging_dir` (bloqueando zip-slip), verifica o
/// listener e move atomicamente para `target`.
///
/// # Errors
///
/// `Validation` para arquivo ZIP inválido, zip-slip ou pacote sem o listener;
/// `Engine` em falhas de E/S.
pub fn extract_zip_atomic(
    zip_path: &Path,
    staging_dir: &Path,
    target: &Path,
) -> Result<(), DockerError> {
    std::fs::create_dir_all(staging_dir).map_err(|_| DockerError::Engine)?;
    let file = File::open(zip_path).map_err(|_| DockerError::Engine)?;
    let mut archive = zip::ZipArchive::new(file).map_err(|error| {
        DockerError::Validation(format!("Arquivo ZIP do runner inválido: {error}"))
    })?;

    for idx in 0..archive.len() {
        let mut entry = archive
            .by_index(idx)
            .map_err(|error| DockerError::Validation(format!("Entrada ZIP inválida: {error}")))?;
        let Some(rel_path) = entry.enclosed_name() else {
            return Err(DockerError::Validation(
                "Arquivo ZIP contém caminho inseguro (path traversal)".into(),
            ));
        };
        let out_path = staging_dir.join(&rel_path);
        if entry.is_dir() {
            std::fs::create_dir_all(&out_path).map_err(|_| DockerError::Engine)?;
        } else {
            if let Some(parent) = out_path.parent() {
                std::fs::create_dir_all(parent).map_err(|_| DockerError::Engine)?;
            }
            let mut out_file = File::create(&out_path).map_err(|_| DockerError::Engine)?;
            io::copy(&mut entry, &mut out_file).map_err(|_| DockerError::Engine)?;
        }
    }

    if !is_valid_bin_dir(staging_dir) {
        return Err(DockerError::Validation(
            "Pacote extraído não contém bin/Runner.Listener".into(),
        ));
    }

    rename_with_retry(staging_dir, target)
}

fn rename_with_retry(staging_dir: &Path, target: &Path) -> Result<(), DockerError> {
    let mut last_error = None;
    for attempt in 0..RENAME_ATTEMPTS {
        match std::fs::rename(staging_dir, target) {
            Ok(()) => return Ok(()),
            Err(error) => {
                if is_valid_bin_dir(target) {
                    let _ = std::fs::remove_dir_all(staging_dir);
                    return Ok(());
                }
                tracing::debug!(
                    %error,
                    attempt = attempt + 1,
                    max_attempts = RENAME_ATTEMPTS,
                    target = %target.display(),
                    "tentativa de mover pacote do runner falhou; tentando novamente"
                );
                last_error = Some(error);
                if attempt + 1 < RENAME_ATTEMPTS {
                    std::thread::sleep(RENAME_BACKOFF);
                }
            }
        }
    }
    if let Some(error) = last_error {
        tracing::error!(%error, target = %target.display(), "falha ao mover pacote do runner para o destino");
    }
    Err(DockerError::Engine)
}

#[cfg(test)]
mod tests {
    use zip::write::SimpleFileOptions;

    use super::*;

    #[test]
    fn resolve_spec_usa_padrao_e_valida_customizacao() {
        let default = resolve_spec(None, None).unwrap();
        assert_eq!(default.version, DEFAULT_RUNNER_VERSION);
        assert_eq!(default.sha256, DEFAULT_WIN_X64_SHA256);
        assert!(default.url.ends_with(&format!(
            "actions-runner-win-x64-{DEFAULT_RUNNER_VERSION}.zip"
        )));

        let custom = resolve_spec(Some("v2.339.0"), Some(&"A".repeat(64))).unwrap();
        assert_eq!(custom.version, "2.339.0");
        assert_eq!(custom.sha256, "a".repeat(64));

        // Apenas um dos dois é recusado (nunca pular SHA-256).
        assert!(resolve_spec(Some("2.339.0"), None).is_err());
        assert!(resolve_spec(None, Some(&"a".repeat(64))).is_err());

        // Path traversal ou formato inválido na versão.
        assert!(resolve_spec(Some("../2.339.0"), Some(&"a".repeat(64))).is_err());
        assert!(resolve_spec(Some("2.339.0"), Some("sha-curto")).is_err());
    }

    #[test]
    fn verifica_sha256_extrai_atomicamente_e_recusa_zip_slip() {
        let tmp = tempfile::tempdir().unwrap();
        let zip_path = tmp.path().join("runner.zip");
        let exe_rel = if cfg!(windows) {
            "bin/Runner.Listener.exe"
        } else {
            "bin/Runner.Listener"
        };

        {
            let file = File::create(&zip_path).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            writer
                .start_file(exe_rel, SimpleFileOptions::default())
                .unwrap();
            writer.write_all(b"fake-listener").unwrap();
            writer
                .start_file("externals/node/readme.txt", SimpleFileOptions::default())
                .unwrap();
            writer.write_all(b"ok").unwrap();
            writer.finish().unwrap();
        }

        let zip_bytes = std::fs::read(&zip_path).unwrap();
        let good_sha = hex::encode(Sha256::digest(&zip_bytes));
        verify_sha256_file(&zip_path, &good_sha).unwrap();
        assert!(verify_sha256_file(&zip_path, &"0".repeat(64)).is_err());

        let staging = tmp.path().join("staging");
        let target = tmp.path().join("v2.338.2");
        extract_zip_atomic(&zip_path, &staging, &target).unwrap();
        assert!(is_valid_bin_dir(&target));
        assert!(!staging.exists());

        // Zip com entrada maliciosa `../escape.txt` deve ser recusado.
        let evil_zip = tmp.path().join("evil.zip");
        {
            let file = File::create(&evil_zip).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            writer
                .start_file("../escape.txt", SimpleFileOptions::default())
                .unwrap();
            writer.write_all(b"pwn").unwrap();
            writer.finish().unwrap();
        }
        let evil_staging = tmp.path().join("evil-staging");
        let evil_target = tmp.path().join("evil-target");
        assert!(extract_zip_atomic(&evil_zip, &evil_staging, &evil_target).is_err());
        assert!(!tmp.path().join("escape.txt").exists());
    }
}
