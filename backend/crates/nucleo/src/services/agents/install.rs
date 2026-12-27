//! Instalação do agente como serviço systemd (Linux) ou Windows Service (ADR 034).
//!
//! Os scripts são públicos e **não carregam segredo**: a URL da central e o
//! código de enrollment chegam pelo ambiente de quem os executa (o comando
//! exibido na tela, ou o script da VPN). O binário vem da própria central,
//! pela mesma conexão que o agente vai usar.

/// Unit systemd versionada no repositório (`assets/agent`).
pub const SYSTEMD_UNIT: &str = include_str!("../../../../../assets/agent/netmonitor-agent.service");

/// Metadados de um alvo publicado em `AGENT_DIST_DIR`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentTarget {
    pub os: &'static str,
    pub arch: &'static str,
    pub filename: &'static str,
}

/// Alvos publicados em `AGENT_DIST_DIR`.
///
/// Linux mantém apenas a arquitetura (`x86_64`, `aarch64`) para 100% de
/// retrocompatibilidade com agentes em produção (ADR 031). Windows usa
/// `windows-x86_64` para jamais casar com o filtro de agentes Linux antigos.
pub const SUPPORTED_TARGETS: [AgentTarget; 3] = [
    AgentTarget {
        os: "linux",
        arch: "x86_64",
        filename: "netmonitor-agent-x86_64",
    },
    AgentTarget {
        os: "linux",
        arch: "aarch64",
        filename: "netmonitor-agent-aarch64",
    },
    AgentTarget {
        os: "windows",
        arch: "windows-x86_64",
        filename: "netmonitor-agent-windows-x86_64.exe",
    },
];

/// Arquiteturas Linux publicadas em `AGENT_DIST_DIR`.
pub const SUPPORTED_ARCHES: [&str; 2] = ["x86_64", "aarch64"];

/// Pasta com os binários `netmonitor-agent-<alvo>` servidos pela central.
#[must_use]
pub fn dist_dir() -> std::path::PathBuf {
    std::env::var("AGENT_DIST_DIR").map_or_else(|_| "/app/agent-dist".into(), Into::into)
}

/// Busca um alvo suportado pela chave usada em `/api/agents/download/{arch}`.
/// Bloqueia qualquer valor fora da lista fechada (sem path traversal).
#[must_use]
pub fn find_target(arch: &str) -> Option<AgentTarget> {
    SUPPORTED_TARGETS
        .into_iter()
        .find(|target| target.arch == arch)
}

/// Caminho do binário de um alvo suportado.
#[must_use]
pub fn binary_path(arch: &str) -> Option<std::path::PathBuf> {
    find_target(arch).map(|target| dist_dir().join(target.filename))
}

/// Chave de alvo em `/api/agents/release` e `/api/agents/download/{target}`
/// para um host que se apresentou com `(os, arch)`.
///
/// Linux usa apenas `arch` (`x86_64`, `aarch64`) por retrocompatibilidade
/// com agentes antigos (ADR 031); Windows usa `windows-<arch>` (ADR 034),
/// aceitando tanto `"windows"` quanto nomes descritivos (`"Windows Server 2025"`).
#[must_use]
pub fn target_for_host(os: &str, arch: &str) -> String {
    let normalized = os.trim();
    if normalized.eq_ignore_ascii_case("windows")
        || normalized
            .get(..8)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("windows "))
    {
        format!("windows-{arch}")
    } else {
        arch.to_string()
    }
}

/// Script `install.sh`.
#[must_use]
pub fn script() -> String {
    format!(
        r#"#!/bin/sh
# Instala o agente NetMonitor como serviço systemd.
# Uso: curl -fsSL <central>/api/agents/install.sh | sudo AGENT_SERVER_URL=<central> AGENT_ENROLL_CODE=<código> sh
set -eu

: "${{AGENT_SERVER_URL:?defina AGENT_SERVER_URL com o endereço da central}}"
AGENT_ALLOW="${{AGENT_ALLOW:-read,lifecycle,monitor,discovery}}"

if [ "$(id -u)" -ne 0 ]; then
  echo "Execute como root (sudo)." >&2
  exit 1
fi
if ! command -v systemctl >/dev/null 2>&1; then
  echo "systemd não encontrado; use a instalação em container." >&2
  exit 1
fi

case "$(uname -m)" in
  x86_64|amd64) ARCH=x86_64 ;;
  aarch64|arm64) ARCH=aarch64 ;;
  *) echo "Arquitetura não suportada: $(uname -m)" >&2; exit 1 ;;
esac

echo "Baixando o agente ($ARCH) da central..."
curl -fsSL "$AGENT_SERVER_URL/api/agents/download/$ARCH" -o /usr/local/bin/netmonitor-agent.new
chmod 0755 /usr/local/bin/netmonitor-agent.new
mv /usr/local/bin/netmonitor-agent.new /usr/local/bin/netmonitor-agent

install -d -m 0755 /etc/netmonitor-agent
# Raiz das stacks do deploy contínuo (ADR 021): só vale com `deploy` no
# AGENT_ALLOW, e pede o `git` instalado no host. O grupo `docker` permite
# escrita ao serviço com DynamicUser=yes + SupplementaryGroups=docker.
if getent group docker >/dev/null 2>&1; then
  install -d -m 0770 -g docker /srv/netmonitor/stacks
else
  install -d -m 0750 /srv/netmonitor/stacks
fi
umask 077
# O que o operador pôs à mão no agent.env (AGENT_DEVICE_CIDRS,
# AGENT_RUNNER_IMAGES...) é política deste host: reinstalar não a apaga.
KEEP=""
if [ -f /etc/netmonitor-agent/agent.env ]; then
  KEEP="$(grep -vE '^(AGENT_SERVER_URL|AGENT_ALLOW|AGENT_ENROLL_CODE|AGENT_DATABASE_TARGETS|AGENT_TOKEN)=' /etc/netmonitor-agent/agent.env || true)"
fi
{{
  echo "AGENT_SERVER_URL=$AGENT_SERVER_URL"
  echo "AGENT_ALLOW=$AGENT_ALLOW"
  if [ -n "${{AGENT_ENROLL_CODE:-}}" ]; then echo "AGENT_ENROLL_CODE=$AGENT_ENROLL_CODE"; fi
  if [ -n "${{AGENT_DATABASE_TARGETS:-}}" ]; then echo "AGENT_DATABASE_TARGETS=$AGENT_DATABASE_TARGETS"; fi
  if [ -n "$KEEP" ]; then printf '%s\n' "$KEEP"; fi
}} > /etc/netmonitor-agent/agent.env
# Reinstalação com código novo: descarta credencial antiga (inclusive no
# StateDirectory de DynamicUser) para forçar o enrollment novo em vez de 401.
if [ -n "${{AGENT_ENROLL_CODE:-}}" ]; then
  rm -f /var/lib/netmonitor-agent/token /var/lib/private/netmonitor-agent/token
fi

# O binário recém-instalado vale: um preparado antes pela autoatualização
# (ADR 031) não pode tomar o lugar dele.
rm -rf /var/lib/netmonitor-agent/update /var/lib/private/netmonitor-agent/update
rm -f /var/lib/netmonitor-agent/update-rejected /var/lib/private/netmonitor-agent/update-rejected

cat > /etc/systemd/system/netmonitor-agent.service <<'UNIT'
{unit}UNIT
# Host sem Docker: o systemd não sobe um serviço com grupo inexistente.
if ! getent group docker >/dev/null 2>&1; then
  sed -i '/^SupplementaryGroups=docker$/d' /etc/systemd/system/netmonitor-agent.service
fi

# ICMP sem privilégio (ADR 003) para os monitores de ping deste site.
if [ -w /proc/sys/net/ipv4/ping_group_range ]; then
  echo "net.ipv4.ping_group_range = 0 2147483647" > /etc/sysctl.d/60-netmonitor-agent.conf
  sysctl -q -p /etc/sysctl.d/60-netmonitor-agent.conf || true
fi

systemctl daemon-reload
systemctl enable --now netmonitor-agent
systemctl restart netmonitor-agent
echo "Agente NetMonitor instalado. Acompanhe com: journalctl -u netmonitor-agent -f"
"#,
        unit = SYSTEMD_UNIT
    )
}

/// Script `install.ps1` para instalação do agente no Windows (ADR 034).
///
/// Público e sem segredos embutidos: lê `AGENT_SERVER_URL`, `AGENT_ENROLL_CODE`,
/// `AGENT_ALLOW`, `AGENT_MODE` (`service` ou `console`) e `AGENT_SERVICE_ACCOUNT`
/// do ambiente de quem o executa.
#[must_use]
pub fn powershell_script() -> String {
    r#"# Instala o agente NetMonitor no Windows como Windows Service ou em modo console.
# Uso:
#   $env:AGENT_SERVER_URL = 'https://central.exemplo.com'
#   $env:AGENT_ENROLL_CODE = '<codigo>'
#   $env:AGENT_ALLOW = 'read,runner_native'
#   irm "$env:AGENT_SERVER_URL/api/agents/install.ps1" | iex
$ErrorActionPreference = 'Stop'

if ([string]::IsNullOrWhiteSpace($env:AGENT_SERVER_URL)) {
    throw 'Defina $env:AGENT_SERVER_URL com o endereço da central (ex.: https://central.exemplo.com).'
}

$ServerUrl = $env:AGENT_SERVER_URL.Trim().TrimEnd('/')
$AgentAllow = if ([string]::IsNullOrWhiteSpace($env:AGENT_ALLOW)) { 'read,runner_native' } else { $env:AGENT_ALLOW.Trim() }
$AgentMode = if ([string]::IsNullOrWhiteSpace($env:AGENT_MODE)) { 'service' } else { $env:AGENT_MODE.Trim().ToLowerInvariant() }
if ($AgentMode -ne 'service' -and $AgentMode -ne 'console') {
    throw "AGENT_MODE inválido: '$AgentMode' (use 'service' ou 'console')."
}

$ServiceName = 'NetMonitorAgent'
$ServiceAccount = if ([string]::IsNullOrWhiteSpace($env:AGENT_SERVICE_ACCOUNT)) { $null } else { $env:AGENT_SERVICE_ACCOUNT.Trim() }
$ServicePassword = if ([string]::IsNullOrWhiteSpace($env:AGENT_SERVICE_PASSWORD)) { $null } else { $env:AGENT_SERVICE_PASSWORD }

if ($AgentMode -eq 'service') {
    $Principal = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
    if (-not $Principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
        throw 'Execute este PowerShell como Administrador para instalar o serviço NetMonitorAgent (ou defina $env:AGENT_MODE = "console").'
    }
    $InstallDir = 'C:\Program Files\NetMonitorAgent'
    $StateDir = if ([string]::IsNullOrWhiteSpace($env:AGENT_STATE_DIR)) { 'C:\ProgramData\NetMonitorAgent' } else { $env:AGENT_STATE_DIR.Trim().TrimEnd('\') }
} else {
    $BaseDir = if (-not [string]::IsNullOrWhiteSpace($env:LOCALAPPDATA)) { $env:LOCALAPPDATA } else { (Get-Location).Path }
    $InstallDir = Join-Path $BaseDir 'NetMonitorAgent'
    $StateDir = if ([string]::IsNullOrWhiteSpace($env:AGENT_STATE_DIR)) { Join-Path $InstallDir 'state' } else { $env:AGENT_STATE_DIR.Trim().TrimEnd('\') }
}

$BinaryPath = Join-Path $InstallDir 'netmonitor-agent.exe'
$DownloadTmp = "$BinaryPath.new"
$EnvFile = Join-Path $StateDir 'agent.env'

New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
New-Item -ItemType Directory -Force -Path $StateDir | Out-Null

$DownloadUrl = "$ServerUrl/api/agents/download/windows-x86_64"
Write-Host "Baixando o agente (windows-x86_64) de $DownloadUrl..."
try {
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
} catch {
}
Invoke-WebRequest -Uri $DownloadUrl -OutFile $DownloadTmp -UseBasicParsing

if ($AgentMode -eq 'service') {
    $ExistingService = Get-Service -Name $ServiceName -ErrorAction SilentlyContinue
    if ($ExistingService -and $ExistingService.Status -ne 'Stopped') {
        Write-Host "Parando serviço $ServiceName para substituir o binário..."
        Stop-Service -Name $ServiceName -Force -ErrorAction SilentlyContinue
        $ExistingService.WaitForStatus('Stopped', (New-TimeSpan -Seconds 30))
    }
}

Move-Item -Path $DownloadTmp -Destination $BinaryPath -Force

# Preserva variáveis locais customizadas (AGENT_RUNNER_MAX, AGENT_RUNNER_BIN_DIR,
# AGENT_RUNNER_CPUS, AGENT_RUNNER_MEMORY, AGENT_DEVICE_CIDRS, etc.) ao reinstalar.
$ManagedPattern = '^(AGENT_SERVER_URL|AGENT_ALLOW|AGENT_ENROLL_CODE|AGENT_DATABASE_TARGETS|AGENT_TOKEN|AGENT_STATE_DIR)='
$KeepLines = @()
if (Test-Path -LiteralPath $EnvFile) {
    $KeepLines = Get-Content -LiteralPath $EnvFile | Where-Object {
        $Line = $_.Trim()
        ($Line.Length -gt 0) -and (-not $Line.StartsWith('#')) -and ($Line -notmatch $ManagedPattern)
    }
}

$NewLines = New-Object System.Collections.Generic.List[string]
$NewLines.Add("AGENT_SERVER_URL=$ServerUrl")
$NewLines.Add("AGENT_ALLOW=$AgentAllow")
$NewLines.Add("AGENT_STATE_DIR=$StateDir")
if (-not [string]::IsNullOrWhiteSpace($env:AGENT_ENROLL_CODE)) {
    $NewLines.Add("AGENT_ENROLL_CODE=$($env:AGENT_ENROLL_CODE.Trim())")
}
if (-not [string]::IsNullOrWhiteSpace($env:AGENT_DATABASE_TARGETS)) {
    $NewLines.Add("AGENT_DATABASE_TARGETS=$($env:AGENT_DATABASE_TARGETS.Trim())")
}
foreach ($Line in $KeepLines) {
    $NewLines.Add($Line)
}
[System.IO.File]::WriteAllLines($EnvFile, $NewLines, (New-Object System.Text.UTF8Encoding($false)))

# Reinstalação com código novo: descarta credencial antiga e artefatos de
# autoatualização para forçar o enrollment novo com o binário recém-instalado.
if (-not [string]::IsNullOrWhiteSpace($env:AGENT_ENROLL_CODE)) {
    Remove-Item -LiteralPath (Join-Path $StateDir 'token') -Force -ErrorAction SilentlyContinue
    Remove-Item -LiteralPath (Join-Path $StateDir 'update') -Recurse -Force -ErrorAction SilentlyContinue
    Remove-Item -LiteralPath (Join-Path $StateDir 'update-rejected') -Force -ErrorAction SilentlyContinue
} else {
    Remove-Item -LiteralPath (Join-Path $StateDir 'update') -Recurse -Force -ErrorAction SilentlyContinue
    Remove-Item -LiteralPath (Join-Path $StateDir 'update-rejected') -Force -ErrorAction SilentlyContinue
}

if ($AgentMode -eq 'console') {
    Write-Host "Agente NetMonitor instalado em modo console em $BinaryPath."
    Write-Host "Para iniciar agora, execute:"
    Write-Host "  `$env:AGENT_STATE_DIR = '$StateDir'; & '$BinaryPath'"
    return
}

$BinPathArg = "`"$BinaryPath`" --service --state-dir `"$StateDir`""
$NativeArgVar = Get-Variable -Name PSNativeCommandArgumentPassing -ErrorAction SilentlyContinue
$ScBinPathArg = if (-not $NativeArgVar -or $NativeArgVar.Value -eq 'Legacy') {
    $BinPathArg.Replace('"', '\"')
} else {
    $BinPathArg
}
$ExistingService = Get-Service -Name $ServiceName -ErrorAction SilentlyContinue
if (-not $ExistingService) {
    $CreateArgs = @('create', $ServiceName, 'binPath=', $ScBinPathArg, 'start=', 'auto', 'DisplayName=', 'NetMonitor Agent')
    if ($ServiceAccount) {
        $CreateArgs += @('obj=', $ServiceAccount)
        if ($ServicePassword) {
            $CreateArgs += @('password=', $ServicePassword)
        }
    }
    & sc.exe @CreateArgs | Out-Null
    if ($LASTEXITCODE -ne 0) {
        throw "Falha ao criar o serviço $ServiceName (sc.exe saiu com $LASTEXITCODE)."
    }
} else {
    $ConfigArgs = @('config', $ServiceName, 'binPath=', $ScBinPathArg, 'start=', 'auto', 'DisplayName=', 'NetMonitor Agent')
    if ($ServiceAccount) {
        $ConfigArgs += @('obj=', $ServiceAccount)
        if ($ServicePassword) {
            $ConfigArgs += @('password=', $ServicePassword)
        }
    }
    & sc.exe @ConfigArgs | Out-Null
    if ($LASTEXITCODE -ne 0) {
        throw "Falha ao reconfigurar o serviço $ServiceName (sc.exe saiu com $LASTEXITCODE)."
    }
}

& sc.exe description $ServiceName 'Agente remoto NetMonitor (runners nativos Windows e monitoramento)' | Out-Null
# Reinício automático em falha e no código 75 de autoatualização (ADR 034).
& sc.exe failure $ServiceName reset= 60 actions= restart/2000/restart/5000/restart/10000 | Out-Null
& sc.exe failureflag $ServiceName 1 | Out-Null

# Restringe $StateDir a SYSTEM (*S-1-5-18) e Administrators (*S-1-5-32-544)
# via SIDs canônicos (independentes do idioma do Windows), removendo herança de Users.
& icacls $StateDir /inheritance:r /grant:r "*S-1-5-18:(OI)(CI)F" "*S-1-5-32-544:(OI)(CI)F" /Q | Out-Null

if ($ServiceAccount) {
    & icacls $StateDir /grant "${ServiceAccount}:(OI)(CI)M" /T /Q | Out-Null
    & icacls $InstallDir /grant "${ServiceAccount}:(OI)(CI)M" /T /Q | Out-Null
}

Start-Service -Name $ServiceName
Write-Host "Serviço $ServiceName instalado e iniciado. Estado: $StateDir"
"#
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_de_instalacao() {
        insta::assert_snapshot!(script());
    }

    #[test]
    fn script_powershell_de_instalacao() {
        insta::assert_snapshot!(powershell_script());
    }

    #[test]
    fn so_arquiteturas_publicadas_tem_binario() {
        assert!(binary_path("x86_64").is_some());
        assert!(binary_path("aarch64").is_some());
        let win = binary_path("windows-x86_64").expect("windows");
        assert!(win
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n == "netmonitor-agent-windows-x86_64.exe"));
        assert!(binary_path("../etc/passwd").is_none());
        assert!(binary_path("windows-x86_64/../../secret").is_none());
        assert!(binary_path("mips").is_none());
    }

    #[test]
    fn target_for_host_distingue_windows_e_linux() {
        assert_eq!(target_for_host("windows", "x86_64"), "windows-x86_64");
        assert_eq!(target_for_host("Windows", "x86_64"), "windows-x86_64");
        assert_eq!(
            target_for_host("Windows Server 2025", "x86_64"),
            "windows-x86_64"
        );
        assert_eq!(
            target_for_host("Debian GNU/Linux 13 (trixie)", "x86_64"),
            "x86_64"
        );
        assert_eq!(target_for_host("linux", "aarch64"), "aarch64");
    }

    #[test]
    fn powershell_preserva_politica_local_e_configura_servico_com_reinicio() {
        let ps = powershell_script();
        assert!(ps.contains("AGENT_SERVER_URL"));
        assert!(ps.contains("'read,runner_native'"));
        assert!(ps.contains("/api/agents/download/windows-x86_64"));
        assert!(ps.contains(r"C:\Program Files\NetMonitorAgent"));
        assert!(ps.contains(r"C:\ProgramData\NetMonitorAgent"));
        let keep = ps.find("$KeepLines = Get-Content").expect("lê agent.env");
        let write = ps.find("WriteAllLines($EnvFile").expect("grava agent.env");
        assert!(keep < write, "lido antes de sobrescrever");
        assert!(ps.contains("AGENT_ENROLL_CODE"));
        assert!(ps.contains("Join-Path $StateDir 'token'"));
        assert!(ps.contains("Join-Path $StateDir 'update'"));
        assert!(ps.contains("--service --state-dir"));
        assert!(ps.contains("sc.exe failure"));
        assert!(ps.contains("sc.exe failureflag"));
        assert!(ps.contains("AGENT_MODE"));
        assert!(ps.contains("AGENT_SERVICE_ACCOUNT"));
    }

    #[test]
    fn powershell_passa_state_dir_e_restringe_acl_sem_heranca_no_modo_servico() {
        let ps = powershell_script();
        assert!(ps.contains(r#"--service --state-dir `"$StateDir`""#));
        let restrict_acl = ps
            .find("/inheritance:r /grant:r")
            .expect("remove herança e restringe ACL em $StateDir");
        assert!(ps.contains(r#""*S-1-5-18:(OI)(CI)F" "*S-1-5-32-544:(OI)(CI)F""#));
        let account_grant = ps
            .find(r#"& icacls $StateDir /grant "${ServiceAccount}:(OI)(CI)M" /T /Q"#)
            .expect("concede permissão à conta dedicada após restringir ACL");
        assert!(
            restrict_acl < account_grant,
            "ACL restritiva precisa rodar antes da concessão à conta do serviço"
        );
    }

    #[test]
    fn reinstalar_preserva_a_politica_local_do_host() {
        let generated = script();
        let keep = generated.find("KEEP=\"$(grep").expect("lê o agent.env");
        let write = generated
            .find("} > /etc/netmonitor-agent/agent.env")
            .expect("grava o agent.env");
        assert!(keep < write, "lido antes de sobrescrever");
        assert!(generated[keep..write].contains("printf '%s\\n' \"$KEEP\""));
    }

    #[test]
    fn host_sem_docker_nao_pede_o_grupo_docker() {
        let generated = script();
        let unit = generated.find("\nUNIT\n").expect("unit gravada");
        assert!(generated[unit..].contains("sed -i '/^SupplementaryGroups=docker$/d'"));
        assert!(SYSTEMD_UNIT.contains("\nSupplementaryGroups=docker\n"));
    }

    #[test]
    fn unit_deixa_executar_o_binario_da_autoatualizacao() {
        assert!(SYSTEMD_UNIT.contains("\nStateDirectory=netmonitor-agent\n"));
        assert!(SYSTEMD_UNIT.contains("\nExecPaths=/var/lib/netmonitor-agent\n"));
    }

    #[test]
    fn codigo_novo_descarta_token_de_instalacao_anterior() {
        let generated = script();
        assert!(generated.contains(
            "if [ -n \"${AGENT_ENROLL_CODE:-}\" ]; then\n  rm -f /var/lib/netmonitor-agent/token /var/lib/private/netmonitor-agent/token\nfi"
        ));
    }
}
