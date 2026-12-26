//! O binário do agente que esta central publica (ADR 031).
//!
//! O agente recusado por versão consulta `GET /api/agents/release`, baixa o
//! binário da sua arquitetura pela mesma `/api/agents/download/{arch}` da
//! instalação e só o usa se o SHA-256 e o tamanho baterem com o que esta
//! descrição anunciou.

use std::{
    collections::HashMap,
    io::Read,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::SystemTime,
};

use sha2::{Digest as _, Sha256};

use crate::views::agents::{AgentBinary, AgentRelease};

use super::{install, protocol::PROTOCOL_VERSION};

/// Hash já calculado de um arquivo, válido enquanto tamanho e data não mudam.
#[derive(Clone)]
struct Fingerprint {
    modified: Option<SystemTime>,
    size: u64,
    sha256: String,
}

/// Cache do processo: o binário tem dezenas de MB e só muda numa atualização
/// da central, então o hash é calculado uma vez por arquivo publicado.
fn cache() -> &'static Mutex<HashMap<PathBuf, Fingerprint>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, Fingerprint>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// SHA-256 em hex de um arquivo, lido em blocos.
///
/// # Errors
///
/// Falha de leitura.
pub fn sha256_file(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0_u8; 64 * 1024];
    loop {
        let read = file.read(&mut buf)?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
    }
    Ok(hex::encode(hasher.finalize()))
}

fn fingerprint(path: &Path) -> Option<Fingerprint> {
    let meta = std::fs::metadata(path)
        .ok()
        .filter(std::fs::Metadata::is_file)?;
    let modified = meta.modified().ok();
    let size = meta.len();
    let mut cached = cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(hit) = cached
        .get(path)
        .filter(|hit| hit.size == size && hit.modified == modified)
    {
        return Some(hit.clone());
    }
    let sha256 = sha256_file(path).ok()?;
    let entry = Fingerprint {
        modified,
        size,
        sha256,
    };
    cached.insert(path.to_path_buf(), entry.clone());
    Some(entry)
}

/// Protocolo desta central e os binários publicados (só os que existem).
#[must_use]
pub fn describe() -> AgentRelease {
    let binaries = install::SUPPORTED_TARGETS
        .iter()
        .filter_map(|target| {
            let path = install::binary_path(target.arch)?;
            let found = fingerprint(&path)?;
            Some(AgentBinary {
                os: target.os.to_string(),
                arch: target.arch.to_string(),
                sha256: found.sha256,
                size: found.size,
            })
        })
        .collect();
    AgentRelease {
        protocol: PROTOCOL_VERSION,
        build: Some(netmonitor_core::build::app_version()),
        binaries,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_do_arquivo_e_reaproveitado_enquanto_ele_nao_muda() {
        let dir = tempfile::tempdir().expect("tmp");
        let path = dir.path().join("bin");
        std::fs::write(&path, b"abc").expect("write");
        let first = fingerprint(&path).expect("fp");
        assert_eq!(
            first.sha256,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(first.size, 3);
        std::fs::write(&path, b"abcd").expect("write");
        let second = fingerprint(&path).expect("fp");
        assert_eq!(second.size, 4);
        assert_ne!(second.sha256, first.sha256);
        assert!(fingerprint(&dir.path().join("nada")).is_none());
    }

    #[test]
    #[serial_test::serial]
    fn describe_publica_binarios_linux_e_windows_com_alvos_distintos() {
        let dir = tempfile::tempdir().expect("tmp");
        std::fs::write(dir.path().join("netmonitor-agent-x86_64"), b"linux-bin").expect("linux");
        std::fs::write(
            dir.path().join("netmonitor-agent-windows-x86_64.exe"),
            b"win-bin",
        )
        .expect("win");
        std::env::set_var("AGENT_DIST_DIR", dir.path());
        let described = describe();
        std::env::remove_var("AGENT_DIST_DIR");

        assert_eq!(described.binaries.len(), 2);
        let linux = described
            .binaries
            .iter()
            .find(|b| b.os == "linux")
            .expect("linux");
        assert_eq!(linux.arch, "x86_64");
        assert_eq!(linux.size, 9);

        let windows = described
            .binaries
            .iter()
            .find(|b| b.os == "windows")
            .expect("windows");
        assert_eq!(windows.arch, "windows-x86_64");
        assert_eq!(windows.size, 7);
    }
}
