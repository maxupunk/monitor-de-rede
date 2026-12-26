//! Detecção paralela de ferramentas e recursos do host para runners nativos
//! (ADR 034).
//!
//! As funções de parsing de versão são puras e testadas em todas as
//! plataformas; as consultas Win32 (`GlobalMemoryStatusEx`,
//! `GetDiskFreeSpaceExW`, `GetTokenInformation`) ficam sob `#[cfg(windows)]`
//! com fallback limpo para builds Linux.

use std::{path::Path, process::Stdio, time::Duration};

use agent_protocol::docker::ci_runners::RunnerToolStatus;

/// Tempo limite por ferramenta durante a conferência de prontidão.
const TOOL_TIMEOUT: Duration = Duration::from_secs(5);

/// Detecta em paralelo `git`, `flutter`, `cmake`, `vs_build_tools` e `dotnet`.
pub async fn detect_all() -> Vec<RunnerToolStatus> {
    let (git, flutter, cmake, vs_build_tools, dotnet) = tokio::join!(
        detect_git(),
        detect_flutter(),
        detect_cmake(),
        detect_vs_build_tools(),
        detect_dotnet(),
    );
    vec![git, flutter, cmake, vs_build_tools, dotnet]
}

async fn detect_git() -> RunnerToolStatus {
    detect_cli("git", &["--version"], parse_git_version).await
}

async fn detect_flutter() -> RunnerToolStatus {
    detect_cli("flutter", &["--version"], parse_flutter_version).await
}

async fn detect_cmake() -> RunnerToolStatus {
    detect_cli("cmake", &["--version"], parse_cmake_version).await
}

async fn detect_dotnet() -> RunnerToolStatus {
    detect_cli("dotnet", &["--version"], parse_dotnet_version).await
}

async fn detect_cli(
    tool: &str,
    args: &[&str],
    parse: fn(&str) -> Option<String>,
) -> RunnerToolStatus {
    let resolved = resolve_on_path(tool).await;
    let program = resolved.as_deref().unwrap_or(tool);
    match run_combined(program, args).await {
        Some((true, output)) => RunnerToolStatus {
            name: tool.to_string(),
            available: true,
            version: parse(&output),
            path: resolved,
        },
        _ => RunnerToolStatus {
            name: tool.to_string(),
            available: false,
            version: None,
            path: None,
        },
    }
}

async fn detect_vs_build_tools() -> RunnerToolStatus {
    if let Some(vswhere) = vswhere_path() {
        let vswhere_str = vswhere.to_string_lossy().to_string();
        let args = [
            "-latest",
            "-products",
            "*",
            "-requires",
            "Microsoft.VisualStudio.Component.VC.Tools.x86.x64",
            "-property",
            "installationVersion",
        ];
        if let Some((true, output)) = run_combined(&vswhere_str, &args).await {
            if let Some(version) = parse_vswhere_version(&output) {
                return RunnerToolStatus {
                    name: "vs_build_tools".to_string(),
                    available: true,
                    version: Some(version),
                    path: Some(vswhere_str),
                };
            }
        }
    }

    // Fallback: `cl.exe` já presente no PATH (ex.: Developer Command Prompt ou
    // ambiente configurado manualmente).
    let cl_name = if cfg!(windows) { "cl.exe" } else { "cl" };
    if let Some(cl_path) = resolve_on_path(cl_name).await {
        let version = run_combined(&cl_path, &[])
            .await
            .and_then(|(_, output)| parse_cl_version(&output));
        return RunnerToolStatus {
            name: "vs_build_tools".to_string(),
            available: true,
            version,
            path: Some(cl_path),
        };
    }

    RunnerToolStatus {
        name: "vs_build_tools".to_string(),
        available: false,
        version: None,
        path: None,
    }
}

fn vswhere_path() -> Option<std::path::PathBuf> {
    let base = std::env::var_os("ProgramFiles(x86)")?;
    let path = Path::new(&base)
        .join("Microsoft Visual Studio")
        .join("Installer")
        .join("vswhere.exe");
    path.is_file().then_some(path)
}

async fn resolve_on_path(tool: &str) -> Option<String> {
    let (cmd, args): (&str, &[&str]) = if cfg!(windows) {
        ("where.exe", &[tool])
    } else {
        ("which", &[tool])
    };
    let (ok, output) = run_combined(cmd, args).await?;
    if !ok {
        return None;
    }
    pick_executable_from_where(&output, cfg!(windows))
}

/// Escolhe o caminho executável mais adequado da saída do `where.exe`/`which`.
/// No Windows, `where flutter` devolve `flutter` (script shell) antes de
/// `flutter.bat`: preferimos extensões executáveis nativas (`.exe`, `.cmd`,
/// `.bat`).
#[must_use]
pub fn pick_executable_from_where(output: &str, windows: bool) -> Option<String> {
    let lines: Vec<&str> = output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    if lines.is_empty() {
        return None;
    }
    if windows {
        for ext in [".exe", ".cmd", ".bat"] {
            if let Some(found) = lines
                .iter()
                .find(|line| line.to_ascii_lowercase().ends_with(ext))
            {
                return Some((*found).to_string());
            }
        }
    }
    Some(lines[0].to_string())
}

async fn run_combined(program: &str, args: &[&str]) -> Option<(bool, String)> {
    let mut command = tokio::process::Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let output = tokio::time::timeout(TOOL_TIMEOUT, command.output())
        .await
        .ok()?
        .ok()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let combined = if stdout.trim().is_empty() {
        stderr.trim().to_string()
    } else if stderr.trim().is_empty() {
        stdout.trim().to_string()
    } else {
        format!("{}\n{}", stdout.trim(), stderr.trim())
    };
    Some((output.status.success(), combined))
}

/// `git version 2.47.0.windows.2` → `2.47.0.windows.2`.
#[must_use]
pub fn parse_git_version(output: &str) -> Option<String> {
    let line = output.lines().find(|l| !l.trim().is_empty())?.trim();
    let rest = line
        .strip_prefix("git version ")
        .or_else(|| line.strip_prefix("Git version "))?;
    first_token(rest)
}

/// `Flutter 3.27.1 • channel stable • ...` → `3.27.1`.
#[must_use]
pub fn parse_flutter_version(output: &str) -> Option<String> {
    for line in output.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("Flutter ") {
            if let Some(ver) = first_token(rest) {
                return Some(ver);
            }
        }
    }
    None
}

/// `cmake version 3.31.2` → `3.31.2`.
#[must_use]
pub fn parse_cmake_version(output: &str) -> Option<String> {
    for line in output.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("cmake version ") {
            if let Some(ver) = first_token(rest) {
                return Some(ver);
            }
        }
    }
    None
}

/// `17.12.35527.113` → `17.12.35527.113`.
#[must_use]
pub fn parse_vswhere_version(output: &str) -> Option<String> {
    let line = output.lines().find(|l| !l.trim().is_empty())?.trim();
    let token = first_token(line)?;
    token
        .bytes()
        .next()
        .is_some_and(|b| b.is_ascii_digit())
        .then_some(token)
}

/// `Microsoft (R) C/C++ Optimizing Compiler Version 19.42.34435 for x64` → `19.42.34435`.
#[must_use]
pub fn parse_cl_version(output: &str) -> Option<String> {
    for line in output.lines() {
        if let Some(at) = line.find("Version ") {
            let rest = &line[at + "Version ".len()..];
            if let Some(ver) = first_token(rest) {
                if ver.bytes().next().is_some_and(|b| b.is_ascii_digit()) {
                    return Some(ver);
                }
            }
        }
    }
    None
}

/// `9.0.101` → `9.0.101`.
#[must_use]
pub fn parse_dotnet_version(output: &str) -> Option<String> {
    let line = output.lines().find(|l| !l.trim().is_empty())?.trim();
    let token = first_token(line)?;
    token
        .bytes()
        .next()
        .is_some_and(|b| b.is_ascii_digit())
        .then_some(token)
}

fn first_token(text: &str) -> Option<String> {
    let token = text.split_whitespace().next()?.trim();
    (!token.is_empty()).then(|| token.to_string())
}

/// Núcleos lógicos disponíveis no host.
#[must_use]
pub fn host_cpus() -> Option<u32> {
    std::thread::available_parallelism()
        .ok()
        .and_then(|count| u32::try_from(count.get()).ok())
}

/// Memória RAM física total do host em bytes.
#[must_use]
pub fn host_memory_bytes() -> Option<u64> {
    platform::host_memory_bytes()
}

/// Espaço livre em disco (em bytes) no volume de `path` (subindo para o
/// ancestral existente caso `path` ainda não tenha sido criado).
#[must_use]
pub fn disk_free_bytes(path: &Path) -> Option<u64> {
    platform::disk_free_bytes(path)
}

/// Indica se o processo atual roda elevado (Administrador no Windows).
#[must_use]
pub fn is_elevated() -> Option<bool> {
    platform::is_elevated()
}

#[cfg(windows)]
mod platform {
    use std::{ffi::OsStr, mem::size_of, os::windows::ffi::OsStrExt, path::Path, ptr::null_mut};

    use windows_sys::Win32::{
        Foundation::{CloseHandle, HANDLE},
        Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY},
        Storage::FileSystem::GetDiskFreeSpaceExW,
        System::{
            SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX},
            Threading::{GetCurrentProcess, OpenProcessToken},
        },
    };

    pub fn host_memory_bytes() -> Option<u64> {
        // SAFETY: `MEMORYSTATUSEX` zerada com `dwLength` inicializado conforme contrato Win32.
        let mut status: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        status.dwLength = u32::try_from(size_of::<MEMORYSTATUSEX>()).ok()?;
        // SAFETY: Ponteiro válido para `MEMORYSTATUSEX`.
        let ok = unsafe { GlobalMemoryStatusEx(&mut status) };
        (ok != 0 && status.ullTotalPhys > 0).then_some(status.ullTotalPhys)
    }

    pub fn disk_free_bytes(path: &Path) -> Option<u64> {
        let mut target = path;
        while !target.exists() {
            target = target.parent()?;
        }
        let wide: Vec<u16> = OsStr::new(target)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let mut free_bytes: u64 = 0;
        // SAFETY: `wide` é uma string UTF-16 terminada em NUL e `free_bytes` é um ponteiro válido.
        let ok =
            unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free_bytes, null_mut(), null_mut()) };
        (ok != 0).then_some(free_bytes)
    }

    pub fn is_elevated() -> Option<bool> {
        let mut token: HANDLE = null_mut();
        // SAFETY: `GetCurrentProcess()` retorna o pseudo-handle do processo atual.
        let opened = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) };
        if opened == 0 || token.is_null() {
            return None;
        }
        let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut returned: u32 = 0;
        let len = u32::try_from(size_of::<TOKEN_ELEVATION>()).ok()?;
        // SAFETY: `token` é um handle aberto acima e `elevation` tem o tamanho exato.
        let ok = unsafe {
            GetTokenInformation(
                token,
                TokenElevation,
                std::ptr::addr_of_mut!(elevation).cast(),
                len,
                &mut returned,
            )
        };
        // SAFETY: Fecha o handle aberto nesta função.
        unsafe {
            let _ = CloseHandle(token);
        }
        (ok != 0).then_some(elevation.TokenIsElevated != 0)
    }
}

#[cfg(not(windows))]
mod platform {
    use std::path::Path;

    pub fn host_memory_bytes() -> Option<u64> {
        let text = std::fs::read_to_string("/proc/meminfo").ok()?;
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("MemTotal:") {
                let kb: u64 = rest.split_whitespace().next()?.parse().ok()?;
                return kb.checked_mul(1024);
            }
        }
        None
    }

    pub fn disk_free_bytes(_path: &Path) -> Option<u64> {
        None
    }

    pub fn is_elevated() -> Option<bool> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parseia_versoes_das_ferramentas() {
        assert_eq!(
            parse_git_version("git version 2.47.0.windows.2\r\n"),
            Some("2.47.0.windows.2".into())
        );
        assert_eq!(
            parse_git_version("git version 2.43.0"),
            Some("2.43.0".into())
        );
        assert_eq!(parse_git_version("erro qualquer"), None);

        assert_eq!(
            parse_flutter_version(
                "Flutter 3.27.1 • channel stable • https://github.com/flutter/flutter.git\n\
                 Framework • revision 17025dd882 (3 weeks ago) • 2024-12-17 03:23:09 +0900\n"
            ),
            Some("3.27.1".into())
        );
        assert_eq!(parse_flutter_version("Dart SDK 3.6.0"), None);

        assert_eq!(
            parse_cmake_version(
                "cmake version 3.31.2\r\n\r\nCMake suite maintained and supported by Kitware."
            ),
            Some("3.31.2".into())
        );
        assert_eq!(parse_cmake_version(""), None);

        assert_eq!(
            parse_vswhere_version("17.12.35527.113\r\n"),
            Some("17.12.35527.113".into())
        );
        assert_eq!(parse_vswhere_version("   \n"), None);

        assert_eq!(
            parse_cl_version(
                "Microsoft (R) C/C++ Optimizing Compiler Version 19.42.34435 for x64\r\n\
                 Copyright (C) Microsoft Corporation. All rights reserved."
            ),
            Some("19.42.34435".into())
        );
        assert_eq!(parse_cl_version("sem versao"), None);

        assert_eq!(parse_dotnet_version("9.0.101\r\n"), Some("9.0.101".into()));
        assert_eq!(parse_dotnet_version("erro"), None);
    }

    #[test]
    fn where_prefere_extensao_executavel_no_windows() {
        let out = "C:\\flutter\\bin\\flutter\r\nC:\\flutter\\bin\\flutter.bat\r\n";
        assert_eq!(
            pick_executable_from_where(out, true).as_deref(),
            Some("C:\\flutter\\bin\\flutter.bat")
        );
        assert_eq!(
            pick_executable_from_where("/usr/bin/git\n", false).as_deref(),
            Some("/usr/bin/git")
        );
        assert_eq!(pick_executable_from_where("   \n", true), None);
    }

    #[cfg(windows)]
    #[test]
    fn recursos_do_host_windows_respondem_valores_validos() {
        assert!(host_memory_bytes().is_some_and(|mem| mem > 0));
        let temp = std::env::temp_dir();
        assert!(disk_free_bytes(&temp).is_some_and(|free| free > 0));
        assert!(is_elevated().is_some());
    }
}
