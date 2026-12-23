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
//!
//! Um preparado que não fica de pé não prende o host: depois de
//! [`MAX_STAGED_STARTS`] partidas sem chegar a [`confirm_staged`], ele é
//! descartado, o instalado assume e aquele mesmo binário não é mais baixado
//! sozinho — só outra versão ou o pedido do operador.

use std::{
    cmp::Ordering,
    path::{Path, PathBuf},
};

use sha2::{Digest as _, Sha256};
use tokio::io::AsyncWriteExt as _;

use netmonitor_core::build::{app_version, compare_release};

use crate::{
    services::agents::{protocol::PROTOCOL_VERSION, release::sha256_file},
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
const REQUESTED_BUILD_FILE: &str = "requested_build";
/// Partidas do preparado que ainda não se confirmaram.
const STARTS_FILE: &str = "starts";
/// SHA-256 do último preparado descartado por não ficar de pé.
const REJECTED_FILE: &str = "update-rejected";
/// Partidas seguidas sem confirmação que descartam o preparado.
pub const MAX_STAGED_STARTS: u32 = 5;
/// O download pode levar minutos por uma VPN lenta; o resto é rápido.
const DOWNLOAD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(600);

/// O que fazer com a versão que a central publica.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan<'a> {
    /// Baixar este binário.
    Download(&'a AgentBinary),
    /// A central é mais antiga (ou igual, na recusa por protocolo): nunca rebaixa.
    CentralNotNewer { central: u16 },
    /// O binário em execução já tem o mesmo SHA-256 anunciado pela central.
    AlreadyUpToDate,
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

/// Decide, sem E/S, o que fazer numa atualização sob demanda (`Close` 4427,
/// ADR 033): aceita o mesmo protocolo quando o SHA-256 do executável difere,
/// mas nunca rebaixa protocolo nem release semver.
#[must_use]
pub fn plan_requested<'a>(
    release: &'a AgentRelease,
    arch: &str,
    own_protocol: u16,
    own_build: &str,
    own_sha256: Option<&str>,
) -> Plan<'a> {
    if release.protocol < own_protocol {
        return Plan::CentralNotNewer {
            central: release.protocol,
        };
    }
    let Some(binary) = release.binaries.iter().find(|binary| binary.arch == arch) else {
        return Plan::NoBinary {
            arch: arch.to_string(),
        };
    };
    if own_sha256.is_some_and(|sha| sha.eq_ignore_ascii_case(&binary.sha256)) {
        return Plan::AlreadyUpToDate;
    }
    if release
        .build
        .as_deref()
        .and_then(|central_build| compare_release(central_build, own_build))
        == Some(Ordering::Less)
    {
        return Plan::CentralNotNewer {
            central: release.protocol,
        };
    }
    Plan::Download(binary)
}

/// O binário preparado deve substituir este processo?
#[must_use]
pub const fn should_run_staged(staged: Option<u16>, own: u16, already_staged: bool) -> bool {
    match staged {
        Some(protocol) => !already_staged && protocol > own,
        None => false,
    }
}

/// Versão completa da decisão de partida (ADR 031 + ADR 033): além de protocolo
/// mais novo, aceita staged de mesmo protocolo vindo de pedido explícito com
/// build diferente do instalado — menos quando o instalado já é de release mais
/// nova (reinstalação, imagem nova do container): o agente nunca se rebaixa.
#[must_use]
pub fn should_run_staged_with_build(
    staged_protocol: Option<u16>,
    staged_requested_build: Option<&str>,
    own_protocol: u16,
    own_build: &str,
    already_staged: bool,
) -> bool {
    if already_staged {
        return false;
    }
    match staged_protocol {
        Some(protocol) if protocol > own_protocol => true,
        Some(protocol) if protocol == own_protocol => staged_requested_build
            .map(str::trim)
            .filter(|build| !build.is_empty())
            .is_some_and(|build| {
                build != own_build && compare_release(build, own_build) != Some(Ordering::Less)
            }),
        _ => false,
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

fn staged_requested_build(dir: &Path) -> Option<String> {
    std::fs::read_to_string(dir.join(REQUESTED_BUILD_FILE))
        .ok()
        .map(|raw| raw.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// Na partida: troca este processo pelo binário preparado, se ele for mais
/// novo (ou de build diferente vindo de atualização sob demanda); se não for
/// (o instalado já o alcançou), apaga o que sobrou. Só retorna quando não houve
/// troca.
pub fn exec_staged_if_newer(state_dir: &Path) {
    let dir = update_dir(state_dir);
    let staged = staged_protocol(&dir);
    let requested_build = staged_requested_build(&dir);
    let already = std::env::var_os(STAGED_ENV).is_some();
    let own_build = app_version();
    if should_run_staged_with_build(
        staged,
        requested_build.as_deref(),
        PROTOCOL_VERSION,
        &own_build,
        already,
    ) {
        let binary = dir.join(BINARY_NAME);
        let starts = staged_starts(&dir);
        if starts >= MAX_STAGED_STARTS {
            tracing::error!(
                partidas = starts,
                "o agente atualizado não ficou de pé neste host; descartado, seguindo com o instalado"
            );
            if let Ok(sha256) = sha256_file(&binary) {
                let _ = std::fs::write(state_dir.join(REJECTED_FILE), sha256);
            }
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        let _ = std::fs::write(dir.join(STARTS_FILE), (starts + 1).to_string());
        let error = exec(&binary);
        tracing::error!(%error, "não foi possível executar o agente atualizado; seguindo com o instalado");
        return;
    }
    if !already && dir.exists() {
        // Instalado igual ou mais novo que o preparado: o preparado sobrou.
        let _ = std::fs::remove_dir_all(&dir);
    }
}

fn staged_starts(dir: &Path) -> u32 {
    std::fs::read_to_string(dir.join(STARTS_FILE))
        .ok()
        .and_then(|raw| raw.trim().parse().ok())
        .unwrap_or(0)
}

/// O processo está de pé há tempo suficiente: as partidas do preparado voltam
/// a zero. Sem preparado, não faz nada.
pub fn confirm_staged(state_dir: &Path) {
    let _ = std::fs::remove_file(update_dir(state_dir).join(STARTS_FILE));
}

fn is_rejected(state_dir: &Path, binary: &AgentBinary) -> bool {
    std::fs::read_to_string(state_dir.join(REJECTED_FILE))
        .is_ok_and(|sha256| sha256.trim().eq_ignore_ascii_case(&binary.sha256))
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
        Plan::AlreadyUpToDate => {
            return Ok(Prepared::Skipped(
                "este agente já roda o mesmo binário anunciado pela central".into(),
            ))
        }
        Plan::NoBinary { arch } => {
            return Err(format!(
                "a central não publica o agente para {arch} (AGENT_DIST_DIR)"
            ))
        }
    };
    if is_rejected(&config.state_dir, binary) {
        return Ok(Prepared::Skipped(
            "o binário que a central publica já foi executado aqui e não ficou de pé: veja os \
             erros anteriores deste log e reinstale o agente, ou publique outra versão"
                .into(),
        ));
    }
    let dir = update_dir(&config.state_dir);
    download(&http, config, binary, &dir).await?;
    tokio::fs::write(dir.join(PROTOCOL_FILE), release.protocol.to_string())
        .await
        .map_err(|error| format!("não foi possível gravar a versão preparada: {error}"))?;
    Ok(Prepared::Ready {
        protocol: release.protocol,
    })
}

/// Baixa e confere o binário da central quando o operador pediu atualização sob
/// demanda (`Close` 4427, ADR 033). Respeita `AGENT_AUTO_UPDATE=false`, evita
/// rebaixamento e pula o download quando o SHA-256 do executável atual já bate.
///
/// # Errors
///
/// Central inacessível, binário ausente, tamanho ou hash diferente, disco.
pub async fn prepare_requested(config: &AgentConfig) -> Result<Prepared, String> {
    if !enabled() {
        return Ok(Prepared::Skipped(format!(
            "{AUTO_UPDATE_ENV}=false: atualização sob demanda ignorada"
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

    let own_sha256 = tokio::task::spawn_blocking(|| {
        std::env::current_exe()
            .ok()
            .and_then(|path| sha256_file(&path).ok())
    })
    .await
    .ok()
    .flatten();
    let own_build = app_version();

    let binary = match plan_requested(
        &release,
        std::env::consts::ARCH,
        PROTOCOL_VERSION,
        &own_build,
        own_sha256.as_deref(),
    ) {
        Plan::Download(binary) => binary,
        Plan::AlreadyUpToDate => {
            return Ok(Prepared::Skipped(
                "este agente já roda o mesmo binário anunciado pela central".into(),
            ))
        }
        Plan::CentralNotNewer { central } => {
            return Ok(Prepared::Skipped(format!(
                "a central (protocolo {central}) não é mais nova que este agente ({own_build}): \
                 rebaixamento recusado"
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
    let marker = release
        .build
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or("requested");
    tokio::fs::write(dir.join(REQUESTED_BUILD_FILE), marker)
        .await
        .map_err(|error| format!("não foi possível gravar o marcador de atualização: {error}"))?;
    tokio::fs::write(dir.join(PROTOCOL_FILE), release.protocol.to_string())
        .await
        .map_err(|error| format!("não foi possível gravar a versão preparada: {error}"))?;
    Ok(Prepared::Ready {
        protocol: release.protocol,
    })
}

/// Baixa para `.part`, confere tamanho e SHA-256 e só então põe no lugar.
///
/// Uma falha (disco cheio, download cortado) não deixa o pedaço baixado
/// ocupando o disco do host nem invalida o preparado que já estava em uso.
async fn download(
    http: &reqwest::Client,
    config: &AgentConfig,
    binary: &AgentBinary,
    dir: &Path,
) -> Result<(), String> {
    tokio::fs::create_dir_all(dir)
        .await
        .map_err(|error| format!("não foi possível criar {}: {error}", dir.display()))?;
    let partial = dir.join(format!("{BINARY_NAME}.part"));
    if let Err(problem) = fetch(http, config, binary, &partial).await {
        let _ = tokio::fs::remove_file(&partial).await;
        return Err(problem);
    }
    // As marcas do anterior não podem valer para o binário novo.
    for marker in [PROTOCOL_FILE, REQUESTED_BUILD_FILE, STARTS_FILE] {
        let _ = tokio::fs::remove_file(dir.join(marker)).await;
    }
    let _ = tokio::fs::remove_file(config.state_dir.join(REJECTED_FILE)).await;
    tokio::fs::rename(&partial, dir.join(BINARY_NAME))
        .await
        .map_err(|error| format!("não foi possível pôr o agente novo no lugar: {error}"))
}

/// O download em si, conferido.
async fn fetch(
    http: &reqwest::Client,
    config: &AgentConfig,
    binary: &AgentBinary,
    partial: &Path,
) -> Result<(), String> {
    let disk = |error: std::io::Error| {
        format!(
            "não foi possível gravar {} (há espaço no disco?): {error}",
            partial.display()
        )
    };
    let mut response = http
        .get(format!(
            "{}/api/agents/download/{}",
            config.server_url, binary.arch
        ))
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|error| format!("download do agente falhou: {error}"))?;
    let mut file = tokio::fs::File::create(partial).await.map_err(disk)?;
    let mut hasher = Sha256::new();
    let mut total: u64 = 0;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| format!("download do agente interrompido: {error}"))?
    {
        total = total.saturating_add(chunk.len() as u64);
        if total > binary.size {
            return Err("o binário baixado é maior que o anunciado".into());
        }
        hasher.update(&chunk);
        file.write_all(&chunk).await.map_err(disk)?;
    }
    file.flush().await.map_err(disk)?;
    drop(file);
    verify(total, &hex::encode(hasher.finalize()), binary)?;
    make_executable(partial)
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
            build: Some("v1.0.17 (a1b2c3d)".into()),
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

    /// Central de mentira: anuncia `announced` e entrega `served`.
    async fn central(announced: &[u8], served: &[u8], state_dir: &Path) -> AgentConfig {
        use axum::{routing::get, Json, Router};

        let described = AgentRelease {
            protocol: PROTOCOL_VERSION + 1,
            build: Some("v1.0.17 (a1b2c3d)".into()),
            binaries: vec![AgentBinary {
                arch: std::env::consts::ARCH.into(),
                sha256: hex::encode(Sha256::digest(announced)),
                size: announced.len() as u64,
            }],
        };
        let body = served.to_vec();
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

        AgentConfig {
            server_url: format!("http://{addr}"),
            enroll_code: None,
            token: None,
            token_file: None,
            state_dir: state_dir.to_path_buf(),
            policy: crate::services::agents::policy::Policy::parse("read").expect("policy"),
            outbox_max: 10,
            database_targets: Vec::new(),
        }
    }

    fn stage(state_dir: &Path, protocol: u16, binary: &[u8]) -> PathBuf {
        let dir = update_dir(state_dir);
        std::fs::create_dir_all(&dir).expect("dir");
        std::fs::write(dir.join(BINARY_NAME), binary).expect("binário");
        std::fs::write(dir.join(PROTOCOL_FILE), protocol.to_string()).expect("protocolo");
        dir
    }

    #[tokio::test]
    async fn download_adulterado_nao_deixa_sobra_nem_invalida_o_preparado_em_uso() {
        let state = tempfile::tempdir().expect("tmp");
        let dir = stage(state.path(), PROTOCOL_VERSION, b"em-uso");
        std::fs::write(dir.join(REQUESTED_BUILD_FILE), "v1.0.16").expect("marca");
        // Mesmo tamanho, outro conteúdo: só o hash pega.
        let config = central(b"agente-novo", b"agente-RUIM", state.path()).await;
        let error = prepare(&config).await.expect_err("hash diferente");
        assert!(error.contains("SHA-256"), "{error}");
        assert!(!dir.join(format!("{BINARY_NAME}.part")).exists());
        assert_eq!(
            std::fs::read(dir.join(BINARY_NAME)).expect("bin"),
            b"em-uso"
        );
        assert_eq!(staged_protocol(&dir), Some(PROTOCOL_VERSION));
        assert_eq!(staged_requested_build(&dir).as_deref(), Some("v1.0.16"));
    }

    #[tokio::test]
    async fn preparado_que_nao_fica_de_pe_e_descartado_e_nao_volta_sozinho() {
        let state = tempfile::tempdir().expect("tmp");
        let dir = stage(state.path(), PROTOCOL_VERSION + 1, b"quebrado");
        // `exec` falha (não é um executável): cada chamada é uma partida.
        for _ in 0..MAX_STAGED_STARTS {
            exec_staged_if_newer(state.path());
            assert!(dir.exists());
        }
        exec_staged_if_newer(state.path());
        assert!(!dir.exists(), "depois do teto o instalado assume");

        let config = central(b"quebrado", b"quebrado", state.path()).await;
        assert!(matches!(
            prepare(&config).await.expect("decisão"),
            Prepared::Skipped(why) if why.contains("não ficou de pé")
        ));
        let outra = central(b"corrigido", b"corrigido", state.path()).await;
        assert!(matches!(
            prepare(&outra).await.expect("outra versão"),
            Prepared::Ready { .. }
        ));
    }

    #[test]
    fn partida_confirmada_zera_a_contagem() {
        let state = tempfile::tempdir().expect("tmp");
        let dir = stage(state.path(), PROTOCOL_VERSION + 1, b"x");
        exec_staged_if_newer(state.path());
        assert_eq!(staged_starts(&dir), 1);
        confirm_staged(state.path());
        assert_eq!(staged_starts(&dir), 0);
        assert!(dir.join(BINARY_NAME).exists());
    }

    #[tokio::test]
    async fn baixa_confere_e_prepara_o_binario_da_central() {
        let payload = b"agente-novo".to_vec();
        let state = tempfile::tempdir().expect("tmp");
        let config = central(&payload, &payload, state.path()).await;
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

    #[test]
    fn plan_requested_aceita_mesmo_protocolo_confere_sha_e_nao_rebaixa() {
        let same = release(12);
        let sha = "ab".repeat(32);
        // Mesmo protocolo, SHA diferente e release mais nova -> baixa.
        assert_eq!(
            plan_requested(
                &same,
                "x86_64",
                12,
                "v1.0.16 (0000000)",
                Some(&"cd".repeat(32))
            ),
            Plan::Download(&same.binaries[0])
        );
        // Mesmo SHA -> já atualizado.
        assert_eq!(
            plan_requested(&same, "x86_64", 12, "v1.0.16 (0000000)", Some(&sha)),
            Plan::AlreadyUpToDate
        );
        // Central em release semver menor -> nunca rebaixa.
        assert_eq!(
            plan_requested(
                &same,
                "x86_64",
                12,
                "v1.0.18 (1111111)",
                Some(&"cd".repeat(32))
            ),
            Plan::CentralNotNewer { central: 12 }
        );
        // Protocolo da central menor -> nunca rebaixa.
        assert_eq!(
            plan_requested(&release(11), "x86_64", 12, "v1.0.16 (0000000)", None),
            Plan::CentralNotNewer { central: 11 }
        );
        // Arquitetura ausente -> NoBinary.
        assert_eq!(
            plan_requested(&same, "aarch64", 12, "v1.0.16 (0000000)", None),
            Plan::NoBinary {
                arch: "aarch64".into()
            }
        );
    }

    #[test]
    fn staged_com_build_diferente_roda_uma_vez_e_descarta_quando_instalado_alcanca() {
        assert!(should_run_staged_with_build(
            Some(12),
            Some("v1.0.17 (a1b2c3d)"),
            12,
            "v1.0.16 (0000000)",
            false,
        ));
        // Já rodando o staged -> não entra em laço.
        assert!(!should_run_staged_with_build(
            Some(12),
            Some("v1.0.17 (a1b2c3d)"),
            12,
            "v1.0.16 (0000000)",
            true,
        ));
        // Binário instalado já alcançou o build -> descarta staged.
        assert!(!should_run_staged_with_build(
            Some(12),
            Some("v1.0.17 (a1b2c3d)"),
            12,
            "v1.0.17 (a1b2c3d)",
            false,
        ));
        // Instalado mais novo que o preparado (imagem nova, mesmo volume) ->
        // nunca rebaixa.
        assert!(!should_run_staged_with_build(
            Some(12),
            Some("v1.0.17 (a1b2c3d)"),
            12,
            "v1.0.18 (fffffff)",
            false,
        ));
        // Sem marcador de pedido explícito -> só protocolo estritamente maior.
        assert!(!should_run_staged_with_build(
            Some(12),
            None,
            12,
            "v1.0.16 (0000000)",
            false,
        ));
    }
}
