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
    services::agents::{install, protocol::PROTOCOL_VERSION, release::sha256_file},
    views::agents::{AgentBinary, AgentRelease},
};

use super::config::AgentConfig;

/// Marca, no ambiente, o processo que já é o binário preparado: evita que
/// ele se reexecute em laço.
pub const STAGED_ENV: &str = "NETMONITOR_AGENT_STAGED";
const AUTO_UPDATE_ENV: &str = "AGENT_AUTO_UPDATE";
const UPDATE_DIR: &str = "update";
#[cfg(windows)]
const BINARY_NAME: &str = "netmonitor-agent.exe";
#[cfg(not(windows))]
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

/// Identificador do binário publicado para este sistema/arquitetura.
///
/// No Linux continua sendo apenas `std::env::consts::ARCH` (`"x86_64"`,
/// `"aarch64"`) para 100% de retrocompatibilidade com agentes antigos em
/// produção (ADR 031); no Windows é `"windows-<arch>"` (ex.: `"windows-x86_64"`)
/// para jamais colidir com o filtro de agentes Linux antigos (ADR 034).
#[must_use]
pub fn binary_target() -> String {
    binary_target_for(std::env::consts::OS, std::env::consts::ARCH)
}

/// Função pura para determinar a chave de alvo usada em `/api/agents/release`
/// e `/api/agents/download/{target}`.
#[must_use]
pub fn binary_target_for(os: &str, arch: &str) -> String {
    install::target_for_host(os, arch)
}

/// Resultado de [`exec_staged_if_newer_with_mode`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StagedExecOutcome {
    /// Nenhum binário novo assumiu o processo: seguir com o executável atual.
    Continue,
    /// No Windows em modo serviço, o executável novo já está no lugar e o
    /// processo deve encerrar com código 75 para o SCM reiniciar nele.
    ExitForServiceRestart,
}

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
    let _ = exec_staged_if_newer_with_mode(state_dir, false);
}

/// Como [`exec_staged_if_newer`], distinguindo modo serviço Windows (`--service`)
/// de modo console: no serviço Windows o executável novo é posicionado no lugar
/// do corrente e a função retorna [`StagedExecOutcome::ExitForServiceRestart`]
/// para que o processo saia com código 75 e o SCM reinicie no novo binário.
#[must_use]
pub fn exec_staged_if_newer_with_mode(state_dir: &Path, service_mode: bool) -> StagedExecOutcome {
    exec_staged_internal(state_dir, service_mode, true)
}

/// Executa o binário recém-baixado após [`super::client::AgentExit::Upgrade`],
/// ignorando um `NETMONITOR_AGENT_STAGED` herdado de uma atualização anterior
/// para que atualizações consecutivas funcionem sem precisar de reinício prévio.
pub fn exec_prepared_upgrade(state_dir: &Path) {
    let _ = exec_prepared_upgrade_with_mode(state_dir, false);
}

/// Como [`exec_prepared_upgrade`], distinguindo modo serviço Windows (`--service`)
/// de modo console.
#[must_use]
pub fn exec_prepared_upgrade_with_mode(state_dir: &Path, service_mode: bool) -> StagedExecOutcome {
    exec_staged_internal(state_dir, service_mode, false)
}

fn exec_staged_internal(
    state_dir: &Path,
    service_mode: bool,
    respect_staged_env: bool,
) -> StagedExecOutcome {
    #[cfg(windows)]
    cleanup_old_executable_of_current();

    let dir = update_dir(state_dir);
    let staged = staged_protocol(&dir);
    let requested_build = staged_requested_build(&dir);
    let inherited_staged = std::env::var_os(STAGED_ENV).is_some();
    let already = respect_staged_env && inherited_staged;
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
            return StagedExecOutcome::Continue;
        }
        let _ = std::fs::write(dir.join(STARTS_FILE), (starts + 1).to_string());
        return apply_staged(&binary, service_mode);
    }
    if !inherited_staged && dir.exists() {
        // Instalado igual ou mais novo que o preparado: o preparado sobrou.
        let _ = std::fs::remove_dir_all(&dir);
    }
    StagedExecOutcome::Continue
}

fn staged_starts(dir: &Path) -> u32 {
    std::fs::read_to_string(dir.join(STARTS_FILE))
        .ok()
        .and_then(|raw| raw.trim().parse().ok())
        .unwrap_or(0)
}

/// O processo está de pé há tempo suficiente: zera as partidas do preparado
/// apenas quando este processo é de fato o binário preparado
/// (`NETMONITOR_AGENT_STAGED` presente), para que uma falha de `execve` que
/// caiu de volta ao binário instalado não limpe o contador de falhas.
pub fn confirm_staged(state_dir: &Path) {
    confirm_staged_if(state_dir, std::env::var_os(STAGED_ENV).is_some());
}

fn confirm_staged_if(state_dir: &Path, running_staged: bool) {
    if running_staged {
        let _ = std::fs::remove_file(update_dir(state_dir).join(STARTS_FILE));
    }
}

fn is_rejected(state_dir: &Path, binary: &AgentBinary) -> bool {
    std::fs::read_to_string(state_dir.join(REJECTED_FILE))
        .is_ok_and(|sha256| sha256.trim().eq_ignore_ascii_case(&binary.sha256))
}

#[cfg(unix)]
fn apply_staged(binary: &Path, _service_mode: bool) -> StagedExecOutcome {
    use std::os::unix::process::CommandExt as _;
    tracing::warn!(binario = %binary.display(), "reiniciando com o agente atualizado");
    let error = std::process::Command::new(binary)
        .args(std::env::args_os().skip(1))
        .env(STAGED_ENV, "1")
        .exec();
    tracing::error!(%error, "não foi possível executar o agente atualizado; seguindo com o instalado");
    StagedExecOutcome::Continue
}

/// Caminho do backup `.old` criado ao trocar o executável em uso no Windows.
#[must_use]
pub fn old_exe_path(current_exe: &Path) -> PathBuf {
    let mut os = current_exe.as_os_str().to_os_string();
    os.push(".old");
    PathBuf::from(os)
}

/// Confere cabeçalho PE (`MZ`) para impedir substituição do executável por um
/// arquivo corrompido ou não-executável no Windows.
#[cfg(any(windows, test))]
fn is_valid_pe_file(path: &Path) -> bool {
    use std::io::Read as _;
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut magic = [0_u8; 2];
    file.read_exact(&mut magic).is_ok() && magic == *b"MZ"
}

/// Troca atômica no Windows: renomeia `<current_exe>` para `<current_exe>.old`
/// (permitido pelo kernel mesmo com o executável em uso) e move `staged` para
/// `<current_exe>`. Em falha na movimentação, desfaz a renomeação.
///
/// # Errors
///
/// Falha de sistema de arquivos ao renomear ou copiar o executável.
pub fn swap_executable(current_exe: &Path, staged: &Path) -> std::io::Result<()> {
    let backup = old_exe_path(current_exe);
    if backup.exists() {
        let _ = std::fs::remove_file(&backup);
    }
    std::fs::rename(current_exe, &backup)?;
    let placed = match std::fs::rename(staged, current_exe) {
        Ok(()) => Ok(()),
        Err(_) => {
            // `state_dir` pode estar em outro volume que `Program Files`:
            // copia e remove o original como fallback seguro.
            std::fs::copy(staged, current_exe).and_then(|_| std::fs::remove_file(staged))
        }
    };
    if let Err(error) = placed {
        let _ = std::fs::rename(&backup, current_exe);
        return Err(error);
    }
    Ok(())
}

/// Limpa a pasta `<state>/update` após a troca bem-sucedida do executável no
/// Windows: o `.exe` já foi movido para o destino e o SCM reinicia sem
/// `STAGED_ENV=1`, então manter marcadores antigos (`protocol`,
/// `requested_build`, `starts`) faria a próxima partida tentar mover um
/// arquivo já inexistente.
#[cfg(any(windows, test))]
fn cleanup_staged_after_swap(staged_binary: &Path) {
    if let Some(dir) = staged_binary.parent() {
        for marker in [PROTOCOL_FILE, REQUESTED_BUILD_FILE, STARTS_FILE] {
            let _ = std::fs::remove_file(dir.join(marker));
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[cfg(windows)]
fn cleanup_old_executable_of_current() {
    if let Ok(current_exe) = std::env::current_exe() {
        let backup = old_exe_path(&current_exe);
        if backup.exists() {
            let _ = std::fs::remove_file(&backup);
        }
    }
}

#[cfg(windows)]
fn apply_staged(binary: &Path, service_mode: bool) -> StagedExecOutcome {
    if !is_valid_pe_file(binary) {
        tracing::error!(
            binario = %binary.display(),
            "o binário preparado não é um executável Windows válido (PE/MZ); seguindo com o instalado"
        );
        return StagedExecOutcome::Continue;
    }
    let current_exe = match std::env::current_exe() {
        Ok(path) => path,
        Err(error) => {
            tracing::error!(%error, "não foi possível descobrir o caminho do executável atual");
            return StagedExecOutcome::Continue;
        }
    };
    if let Err(error) = swap_executable(&current_exe, binary) {
        tracing::error!(
            %error,
            atual = %current_exe.display(),
            preparado = %binary.display(),
            "não foi possível substituir o executável do agente no Windows; seguindo com o instalado"
        );
        return StagedExecOutcome::Continue;
    }
    cleanup_staged_after_swap(binary);
    if service_mode {
        tracing::warn!(
            binario = %current_exe.display(),
            "agente atualizado posicionado; encerrando com código 75 para o Windows Service reiniciar"
        );
        return StagedExecOutcome::ExitForServiceRestart;
    }
    tracing::warn!(
        binario = %current_exe.display(),
        "reiniciando o agente atualizado em modo console"
    );
    match std::process::Command::new(&current_exe)
        .args(std::env::args_os().skip(1))
        .env(STAGED_ENV, "1")
        .spawn()
    {
        Ok(_) => std::process::exit(0),
        Err(error) => {
            tracing::error!(%error, "não foi possível iniciar o novo executável em modo console");
            StagedExecOutcome::Continue
        }
    }
}

#[cfg(not(any(unix, windows)))]
fn apply_staged(_binary: &Path, _service_mode: bool) -> StagedExecOutcome {
    tracing::error!("autoatualização não suportada nesta plataforma");
    StagedExecOutcome::Continue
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
    let target = binary_target();
    let binary = match plan(&release, &target, PROTOCOL_VERSION) {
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

    let target = binary_target();
    let binary = match plan_requested(
        &release,
        &target,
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
                os: "linux".into(),
                arch: "x86_64".into(),
                sha256: "ab".repeat(32),
                size: 10,
            }],
        }
    }

    fn multi_os_release(protocol: u16) -> AgentRelease {
        AgentRelease {
            protocol,
            build: Some("v1.0.17 (a1b2c3d)".into()),
            binaries: vec![
                AgentBinary {
                    os: "windows".into(),
                    arch: "windows-x86_64".into(),
                    sha256: "cd".repeat(32),
                    size: 20,
                },
                AgentBinary {
                    os: "linux".into(),
                    arch: "x86_64".into(),
                    sha256: "ab".repeat(32),
                    size: 10,
                },
            ],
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
    #[serial_test::serial]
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

        let target = binary_target();
        let described = AgentRelease {
            protocol: PROTOCOL_VERSION + 1,
            build: Some("v1.0.17 (a1b2c3d)".into()),
            binaries: vec![AgentBinary {
                os: std::env::consts::OS.into(),
                arch: target.clone(),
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
                &format!("/api/agents/download/{target}"),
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
    #[serial_test::serial]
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

    struct StagedEnvGuard {
        previous: Option<std::ffi::OsString>,
    }

    impl StagedEnvGuard {
        fn set(value: Option<&str>) -> Self {
            let previous = std::env::var_os(STAGED_ENV);
            match value {
                Some(v) => std::env::set_var(STAGED_ENV, v),
                None => std::env::remove_var(STAGED_ENV),
            }
            Self { previous }
        }
    }

    impl Drop for StagedEnvGuard {
        fn drop(&mut self) {
            match &self.previous {
                Some(v) => std::env::set_var(STAGED_ENV, v),
                None => std::env::remove_var(STAGED_ENV),
            }
        }
    }

    #[test]
    #[serial_test::serial]
    fn partida_confirmada_zera_a_contagem_apenas_quando_staged() {
        let _unset = StagedEnvGuard::set(None);
        let state = tempfile::tempdir().expect("tmp");
        let dir = stage(state.path(), PROTOCOL_VERSION + 1, b"x");
        exec_staged_if_newer(state.path());
        assert_eq!(staged_starts(&dir), 1);

        // Processo instalado que caiu de volta após falha de execve não pode
        // zerar o contador de falhas do preparado.
        confirm_staged(state.path());
        assert_eq!(staged_starts(&dir), 1);
        assert!(dir.join(BINARY_NAME).exists());

        // Processo preparado (com STAGED_ENV) confirma e zera o contador.
        let _staged = StagedEnvGuard::set(Some("1"));
        confirm_staged(state.path());
        assert_eq!(staged_starts(&dir), 0);
        assert!(dir.join(BINARY_NAME).exists());
    }

    #[test]
    #[serial_test::serial]
    fn segunda_autoatualizacao_nao_e_bloqueada_por_staged_env() {
        let _staged = StagedEnvGuard::set(Some("1"));
        let state = tempfile::tempdir().expect("tmp");
        let dir = stage(state.path(), PROTOCOL_VERSION + 1, b"x");

        // Na partida, STAGED_ENV impede reexecução em laço e preserva a pasta.
        assert_eq!(
            exec_staged_if_newer_with_mode(state.path(), false),
            StagedExecOutcome::Continue
        );
        assert_eq!(staged_starts(&dir), 0);
        assert!(dir.exists());

        // Após AgentExit::Upgrade, o binário recém-baixado precisa ser aplicado
        // mesmo que o processo anterior já estivesse com STAGED_ENV=1.
        assert_eq!(
            exec_prepared_upgrade_with_mode(state.path(), false),
            StagedExecOutcome::Continue
        );
        assert_eq!(staged_starts(&dir), 1);
        assert!(dir.exists());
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

    #[test]
    fn alvo_windows_e_linux_nunca_colidem_no_plano() {
        assert_eq!(binary_target_for("windows", "x86_64"), "windows-x86_64");
        assert_eq!(binary_target_for("linux", "x86_64"), "x86_64");
        assert_eq!(binary_target_for("linux", "aarch64"), "aarch64");

        let multi = multi_os_release(14);
        // Mesmo com o binário Windows listado primeiro, Linux `x86_64` casa
        // apenas com o binário Linux.
        assert_eq!(
            plan(&multi, "x86_64", 13),
            Plan::Download(&multi.binaries[1])
        );
        assert_eq!(
            plan(&multi, "windows-x86_64", 13),
            Plan::Download(&multi.binaries[0])
        );
        assert_eq!(
            plan_requested(
                &multi,
                "windows-x86_64",
                14,
                "v1.0.16 (0000000)",
                Some(&"ef".repeat(32))
            ),
            Plan::Download(&multi.binaries[0])
        );
        assert_eq!(
            plan_requested(
                &multi,
                "windows-x86_64",
                14,
                "v1.0.16 (0000000)",
                Some(&"cd".repeat(32))
            ),
            Plan::AlreadyUpToDate
        );

        // Central só com binário Windows: agente Linux antigo (`x86_64`) NÃO casa!
        let only_windows = AgentRelease {
            protocol: 14,
            build: Some("v1.0.17 (a1b2c3d)".into()),
            binaries: vec![multi.binaries[0].clone()],
        };
        assert_eq!(
            plan(&only_windows, "x86_64", 13),
            Plan::NoBinary {
                arch: "x86_64".into()
            }
        );
        assert_eq!(
            plan_requested(&only_windows, "x86_64", 14, "v1.0.16 (0000000)", None),
            Plan::NoBinary {
                arch: "x86_64".into()
            }
        );
    }

    #[test]
    fn agent_binary_sem_campo_os_assume_linux_por_padrao() {
        let json = r#"{"arch":"x86_64","sha256":"abcd","size":42}"#;
        let parsed: AgentBinary = serde_json::from_str(json).expect("deserializa legado");
        assert_eq!(parsed.os, "linux");
        assert_eq!(parsed.arch, "x86_64");
    }

    #[test]
    fn troca_executavel_renomeia_antigo_para_old_e_posiciona_novo() {
        let dir = tempfile::tempdir().expect("tmp");
        let current = dir.path().join("netmonitor-agent.exe");
        let staged_dir = update_dir(dir.path());
        std::fs::create_dir_all(&staged_dir).expect("staged_dir");
        let staged = staged_dir.join("netmonitor-agent.exe");
        std::fs::write(&current, b"MZ-old").expect("current");
        std::fs::write(&staged, b"MZ-new").expect("staged");
        std::fs::write(staged_dir.join(PROTOCOL_FILE), "14").expect("protocol");
        std::fs::write(staged_dir.join(REQUESTED_BUILD_FILE), "requested").expect("req");
        std::fs::write(staged_dir.join(STARTS_FILE), "1").expect("starts");

        assert!(is_valid_pe_file(&staged));
        swap_executable(&current, &staged).expect("swap");
        cleanup_staged_after_swap(&staged);

        assert_eq!(std::fs::read(&current).expect("new"), b"MZ-new");
        assert_eq!(
            std::fs::read(old_exe_path(&current)).expect("old"),
            b"MZ-old"
        );
        assert!(!staged.exists());
        assert!(!staged_dir.exists());
        assert_eq!(staged_protocol(&staged_dir), None);
        assert_eq!(staged_requested_build(&staged_dir), None);
    }
}
