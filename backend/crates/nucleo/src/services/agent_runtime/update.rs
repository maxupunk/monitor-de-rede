//! Autoatualização do agente (ADR 031).
//!
//! O handshake é estrito: quando a central sobe de protocolo, o agente antigo
//! é recusado a cada tentativa. A central fecha o canal com o código
//! [`CLOSE_OUTDATED`](crate::services::agents::protocol::CLOSE_OUTDATED), e o
//! agente então:
//!
//! 1. lê `GET /api/agents/release` (protocolo da central, SHA-256 e tamanho
//!    do binário de cada arquitetura);
//! 2. só segue se a central for **mais nova** — nunca se rebaixa;
//! 3. baixa o binário pela mesma `/api/agents/download/{arch}` da instalação
//!    para `<state>/update/`, confere tamanho e SHA-256 e grava ao lado a
//!    versão de protocolo dele;
//! 4. se reexecuta com o binário novo (mesmo PID: o systemd e o Docker não
//!    percebem troca).
//!
//! Na partida, [`exec_staged_if_newer`] faz o mesmo passo 4: o binário
//! preparado só vale enquanto for mais novo que o instalado — reinstalar ou
//! trocar a imagem por uma mais nova o descarta. Nada disso exige root: o
//! binário fica no diretório de estado do agente e roda com o mesmo
//! sandbox da unit (ou do container). `AGENT_AUTO_UPDATE=false` desliga.

use std::path::{Path, PathBuf};

use sha2::{Digest as _, Sha256};
use tokio::io::AsyncWriteExt as _;

use crate::{
    services::agents::protocol::PROTOCOL_VERSION,
    views::agents::{AgentBinary, AgentRelease},
};

use super::config::AgentConfig;

/// Marca, no ambiente, o processo que já é o binário preparado: evita que
/// ele se reexecute em laço.
pub const STAGED_ENV: &str = "NETMONITOR_AGENT_STAGED";
const AUTO_UPDATE_ENV: &str = "AGENT_AUTO_UPDATE";
const UPDATE_DIR: &str = "update";
const BINARY_NAME: &str = "netmonitor-agent";
const PROTOCOL_FILE: &str = "protocol";
/// O download pode levar minutos por uma VPN lenta; o resto é rápido.
const DOWNLOAD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(600);

/// O que fazer com a versão que a central publica.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan<'a> {
    /// Baixar este binário.
    Download(&'a AgentBinary),
    /// A central é mais antiga ou igual: quem precisa de atualização é ela.
    CentralNotNewer { central: u16 },
    /// A central não publica binário para esta arquitetura.
    NoBinary { arch: String },
}

/// Decide, sem E/S, o que fazer com a descrição da central.
#[must_use]
pub fn plan<'a>(release: &'a AgentRelease, arch: &str, own: u16) -> Plan<'a> {
    if release.protocol <= own {
        return Plan::CentralNotNewer {
            central: release.protocol,
        };
    }
    release
        .binaries
        .iter()
        .find(|binary| binary.arch == arch)
        .map_or_else(
            || Plan::NoBinary {
                arch: arch.to_string(),
            },
            Plan::Download,
        )
}

/// O binário preparado deve substituir este processo?
#[must_use]
pub const fn should_run_staged(staged: Option<u16>, own: u16, already_staged: bool) -> bool {
    match staged {
        Some(protocol) => !already_staged && protocol > own,
        None => false,
    }
}

/// A autoatualização está ligada (padrão: sim).
#[must_use]
pub fn enabled() -> bool {
    std::env::var(AUTO_UPDATE_ENV).map_or(true, |raw| {
        !matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "false" | "0" | "no" | "off"
        )
    })
}

fn update_dir(state_dir: &Path) -> PathBuf {
    state_dir.join(UPDATE_DIR)
}

fn staged_protocol(dir: &Path) -> Option<u16> {
    std::fs::read_to_string(dir.join(PROTOCOL_FILE))
        .ok()?
        .trim()
        .parse()
        .ok()
}

/// Na partida: troca este processo pelo binário preparado, se ele for mais
/// novo; se não for (o instalado já o alcançou), apaga o que sobrou. Só
/// retorna quando não houve troca.
pub fn exec_staged_if_newer(state_dir: &Path) {
    let dir = update_dir(state_dir);
    let staged = staged_protocol(&dir);
    let already = std::env::var_os(STAGED_ENV).is_some();
    if should_run_staged(staged, PROTOCOL_VERSION, already) {
        let error = exec(&dir.join(BINARY_NAME));
        tracing::error!(%error, "não foi possível executar o agente atualizado; seguindo com o instalado");
        return;
    }
    if !already && dir.exists() {
        // Instalado igual ou mais novo que o preparado: o preparado sobrou.
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(unix)]
fn exec(binary: &Path) -> std::io::Error {
    use std::os::unix::process::CommandExt as _;
    tracing::warn!(binario = %binary.display(), "reiniciando com o agente atualizado");
    std::process::Command::new(binary)
        .args(std::env::args_os().skip(1))
        .env(STAGED_ENV, "1")
        .exec()
}

#[cfg(not(unix))]
fn exec(_binary: &Path) -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "autoatualização só existe no Linux",
    )
}

/// Resultado de [`prepare`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Prepared {
    /// O binário novo está em `<state>/update`, conferido.
    Ready { protocol: u16 },
    /// Nada a fazer, com o motivo para o log.
    Skipped(String),
}

/// Baixa e confere o binário da central quando ela é mais nova.
///
/// # Errors
///
/// Central inacessível, binário ausente, tamanho ou hash diferente, disco.
pub async fn prepare(config: &AgentConfig) -> Result<Prepared, String> {
    if !enabled() {
        return Ok(Prepared::Skipped(format!(
            "{AUTO_UPDATE_ENV}=false: atualize o agente manualmente"
        )));
    }
    let http = reqwest::Client::builder()
        .timeout(DOWNLOAD_TIMEOUT)
        .build()
        .map_err(|error| error.to_string())?;
    let release: AgentRelease = http
        .get(format!("{}/api/agents/release", config.server_url))
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|error| format!("central não descreveu a versão: {error}"))?
        .json()
        .await
        .map_err(|error| format!("descrição de versão inválida: {error}"))?;
    let binary = match plan(&release, std::env::consts::ARCH, PROTOCOL_VERSION) {
        Plan::Download(binary) => binary,
        Plan::CentralNotNewer { central } => {
            return Ok(Prepared::Skipped(format!(
                "a central fala o protocolo {central} e este agente o {PROTOCOL_VERSION}: \
                 quem precisa de atualização é a central"
            )))
        }
        Plan::NoBinary { arch } => {
            return Err(format!(
                "a central não publica o agente para {arch} (AGENT_DIST_DIR)"
            ))
        }
    };
    let dir = update_dir(&config.state_dir);
    download(&http, config, binary, &dir).await?;
    tokio::fs::write(dir.join(PROTOCOL_FILE), release.protocol.to_string())
        .await
        .map_err(|error| format!("não foi possível gravar a versão preparada: {error}"))?;
    Ok(Prepared::Ready {
        protocol: release.protocol,
    })
}

/// Baixa para `.part`, confere tamanho e SHA-256 e só então põe no lugar.
async fn download(
    http: &reqwest::Client,
    config: &AgentConfig,
    binary: &AgentBinary,
    dir: &Path,
) -> Result<(), String> {
    tokio::fs::create_dir_all(dir)
        .await
        .map_err(|error| format!("não foi possível criar {}: {error}", dir.display()))?;
    // Um preparado antigo não pode valer enquanto o novo é baixado.
    let _ = tokio::fs::remove_file(dir.join(PROTOCOL_FILE)).await;
    let partial = dir.join(format!("{BINARY_NAME}.part"));
    let mut response = http
        .get(format!(
            "{}/api/agents/download/{}",
            config.server_url, binary.arch
        ))
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|error| format!("download do agente falhou: {error}"))?;
    let mut file = tokio::fs::File::create(&partial)
        .await
        .map_err(|error| error.to_string())?;
    let mut hasher = Sha256::new();
    let mut total: u64 = 0;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| format!("download do agente interrompido: {error}"))?
    {
        total = total.saturating_add(chunk.len() as u64);
        if total > binary.size {
            let _ = tokio::fs::remove_file(&partial).await;
            return Err("o binário baixado é maior que o anunciado".into());
        }
        hasher.update(&chunk);
        file.write_all(&chunk)
            .await
            .map_err(|error| error.to_string())?;
    }
    file.flush().await.map_err(|error| error.to_string())?;
    drop(file);
    let digest = hex::encode(hasher.finalize());
    if let Err(problem) = verify(total, &digest, binary) {
        let _ = tokio::fs::remove_file(&partial).await;
        return Err(problem);
    }
    make_executable(&partial)?;
    tokio::fs::rename(&partial, dir.join(BINARY_NAME))
        .await
        .map_err(|error| error.to_string())
}

/// Confere o que chegou contra o que a central anunciou.
///
/// # Errors
///
/// Tamanho ou hash diferente.
pub fn verify(size: u64, sha256: &str, expected: &AgentBinary) -> Result<(), String> {
    if size != expected.size {
        return Err(format!(
            "o binário baixado tem {size} bytes e a central anunciou {}",
            expected.size
        ));
    }
    if !sha256.eq_ignore_ascii_case(&expected.sha256) {
        return Err("o SHA-256 do binário baixado não confere com o anunciado".into());
    }
    Ok(())
}

#[cfg(unix)]
fn make_executable(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
        .map_err(|error| error.to_string())
}

#[cfg(not(unix))]
fn make_executable(_path: &Path) -> Result<(), String> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(protocol: u16) -> AgentRelease {
        AgentRelease {
            protocol,
            binaries: vec![AgentBinary {
                arch: "x86_64".into(),
                sha256: "ab".repeat(32),
                size: 10,
            }],
        }
    }

    #[test]
    fn so_baixa_de_central_mais_nova_e_da_mesma_arquitetura() {
        let newer = release(12);
        assert_eq!(
            plan(&newer, "x86_64", 11),
            Plan::Download(&newer.binaries[0])
        );
        assert_eq!(
            plan(&newer, "aarch64", 11),
            Plan::NoBinary {
                arch: "aarch64".into()
            }
        );
        assert_eq!(
            plan(&release(11), "x86_64", 11),
            Plan::CentralNotNewer { central: 11 }
        );
        assert_eq!(
            plan(&release(10), "x86_64", 11),
            Plan::CentralNotNewer { central: 10 }
        );
    }

    #[test]
    fn preparado_so_vale_se_for_mais_novo_e_uma_vez() {
        assert!(should_run_staged(Some(12), 11, false));
        assert!(!should_run_staged(Some(12), 11, true));
        assert!(!should_run_staged(Some(11), 11, false));
        assert!(!should_run_staged(Some(10), 11, false));
        assert!(!should_run_staged(None, 11, false));
    }

    #[test]
    fn confere_tamanho_e_hash() {
        let binary = &release(12).binaries[0];
        assert!(verify(10, &"AB".repeat(32), binary).is_ok());
        assert!(verify(9, &"ab".repeat(32), binary).is_err());
        assert!(verify(10, &"cd".repeat(32), binary).is_err());
    }

    #[test]
    fn preparado_velho_e_apagado_na_partida() {
        let state = tempfile::tempdir().expect("tmp");
        let dir = update_dir(state.path());
        std::fs::create_dir_all(&dir).expect("dir");
        std::fs::write(dir.join(PROTOCOL_FILE), PROTOCOL_VERSION.to_string()).expect("w");
        std::fs::write(dir.join(BINARY_NAME), b"x").expect("w");
        exec_staged_if_newer(state.path());
        assert!(!dir.exists());
    }

    #[tokio::test]
    async fn baixa_confere_e_prepara_o_binario_da_central() {
        use axum::{routing::get, Json, Router};

        let payload = b"agente-novo".to_vec();
        let described = AgentRelease {
            protocol: PROTOCOL_VERSION + 1,
            binaries: vec![AgentBinary {
                arch: std::env::consts::ARCH.into(),
                sha256: hex::encode(Sha256::digest(&payload)),
                size: payload.len() as u64,
            }],
        };
        let body = payload.clone();
        let app = Router::new()
            .route(
                "/api/agents/release",
                get(move || {
                    let described = described.clone();
                    async move { Json(described) }
                }),
            )
            .route(
                &format!("/api/agents/download/{}", std::env::consts::ARCH),
                get(move || {
                    let body = body.clone();
                    async move { body }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let state = tempfile::tempdir().expect("tmp");
        let config = AgentConfig {
            server_url: format!("http://{addr}"),
            enroll_code: None,
            token: None,
            token_file: None,
            state_dir: state.path().to_path_buf(),
            policy: crate::services::agents::policy::Policy::parse("read").expect("policy"),
            outbox_max: 10,
            database_targets: Vec::new(),
        };
        let prepared = tokio::time::timeout(std::time::Duration::from_secs(5), prepare(&config))
            .await
            .expect("tempo")
            .expect("preparado");
        assert_eq!(
            prepared,
            Prepared::Ready {
                protocol: PROTOCOL_VERSION + 1
            }
        );
        let dir = update_dir(state.path());
        assert_eq!(std::fs::read(dir.join(BINARY_NAME)).expect("bin"), payload);
        assert_eq!(staged_protocol(&dir), Some(PROTOCOL_VERSION + 1));
    }
}
