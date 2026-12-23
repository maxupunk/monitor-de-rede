//! Scripts de terminal que instalam o cliente WireGuard e sobem o túnel sem
//! que o usuário precise abrir a interface gráfica (§8.10.5).
//!
//! O `.conf` gerado pelo perfil continua sendo a fonte da verdade: estes
//! scripts apenas o embutem — nada é redigitado aqui, então rotação de chaves e
//! mudança de endpoint se propagam sozinhas.

use super::contract::{artifact_header, ArtifactVariant, PeerConfigContext, WG_TUNNEL_NAME};
use super::snmp_v3::purge_persisted_users;
use crate::shell_escape::{escape_uci, strip_controls};

/// Detecção de gerenciador de pacotes: primeira família encontrada vence.
struct PackageManager {
    /// Comando testado com `command -v`.
    probe: &'static str,
    /// Distribuições cobertas — vira comentário no script.
    distros: &'static str,
    install: &'static [&'static str],
    /// Pacote SNMP correspondente, quando o nome difere.
    snmp_install: &'static [&'static str],
}

const LINUX_PACKAGE_MANAGERS: [PackageManager; 6] = [
    PackageManager {
        probe: "apt-get",
        distros: "Debian, Ubuntu, Mint, Raspberry Pi OS",
        install: &[
            "export DEBIAN_FRONTEND=noninteractive",
            "apt-get update -qq",
            "apt-get install -y",
        ],
        snmp_install: &["apt-get install -y snmpd"],
    },
    PackageManager {
        probe: "dnf",
        distros: "Fedora, RHEL 8+, Rocky, AlmaLinux",
        install: &["dnf install -y"],
        snmp_install: &["dnf install -y net-snmp"],
    },
    PackageManager {
        probe: "yum",
        distros: "CentOS 7, RHEL 7",
        install: &["yum install -y epel-release || true", "yum install -y"],
        snmp_install: &["yum install -y net-snmp"],
    },
    PackageManager {
        probe: "zypper",
        distros: "openSUSE, SLES",
        install: &["zypper --non-interactive install"],
        snmp_install: &["zypper --non-interactive install net-snmp"],
    },
    PackageManager {
        probe: "pacman",
        distros: "Arch, Manjaro",
        install: &["pacman -Sy --noconfirm"],
        snmp_install: &["pacman -Sy --noconfirm net-snmp"],
    },
    PackageManager {
        probe: "apk",
        distros: "Alpine",
        install: &["apk add --no-cache"],
        snmp_install: &["apk add --no-cache net-snmp"],
    },
];

/// `if command -v apt-get; then ... elif command -v dnf; then ...`
fn package_manager_branch(command: impl Fn(&PackageManager) -> Vec<String>) -> Vec<String> {
    let mut lines = Vec::new();
    for (index, manager) in LINUX_PACKAGE_MANAGERS.iter().enumerate() {
        let keyword = if index == 0 { "if" } else { "elif" };
        lines.push(format!(
            "{keyword} command -v {} >/dev/null 2>&1; then   # {}",
            manager.probe, manager.distros
        ));
        lines.extend(command(manager).into_iter().map(|line| format!("  {line}")));
    }
    lines
}

fn linux_snmp_section(
    context: &PeerConfigContext,
    step: &mut impl FnMut(&str) -> String,
) -> Vec<String> {
    if !context.snmp_enabled {
        return Vec::new();
    }
    let community = context.sanitized_community();
    // Com perfil v3, o snmpd ganha o usuário no lugar da community; um perfil
    // que a plataforma não aceita vira aviso e o SNMP fica sem configurar.
    let access = match context.snmp_v3_user().map(|user| {
        user.net_snmp_directives()
            .map(|lines| (user.username.to_string(), lines))
    }) {
        Some(Err(reason)) => {
            return vec![
                String::new(),
                format!(
                    "echo 'SNMPv3 nao configurado: {}.' >&2",
                    escape_uci(&reason)
                ),
            ];
        }
        Some(Ok(v3)) => Some(v3),
        None => None,
    };
    let title = match &access {
        Some((username, _)) => format!("SNMPv3 para o NetMonitor (usuário \"{username}\")"),
        None => {
            format!("SNMP para o NetMonitor (community \"{community}\", restrita à faixa da VPN)")
        }
    };
    let mut lines = vec![String::new(), step(&title)];
    lines.extend(package_manager_branch(|manager| {
        manager
            .snmp_install
            .iter()
            .map(ToString::to_string)
            .collect()
    }));
    lines.extend([
        "else".to_string(),
        "  echo 'SNMP: instale o pacote snmpd manualmente.' >&2".to_string(),
        "fi".to_string(),
        String::new(),
        "# O snmpd padrão escuta apenas em 127.0.0.1 — a cópia original fica salva ao lado."
            .to_string(),
        "install -d -m 755 /etc/snmp".to_string(),
        "cp -n /etc/snmp/snmpd.conf /etc/snmp/snmpd.conf.netmonitor.bak 2>/dev/null || true"
            .to_string(),
        "systemctl stop snmpd 2>/dev/null || rc-service snmpd stop 2>/dev/null || true".to_string(),
        "cat > /etc/snmp/snmpd.conf <<'EOF'".to_string(),
        "# Gerado pelo NetMonitor".to_string(),
        "agentaddress udp:161".to_string(),
    ]);
    match &access {
        Some((_, directives)) => lines.extend(directives.iter().cloned()),
        None => lines.push(format!(
            "rocommunity {community} {}",
            strip_controls(&context.vpn_cidr)
        )),
    }
    lines.extend([
        "sysLocation NetMonitor".to_string(),
        "sysServices 72".to_string(),
        "EOF".to_string(),
    ]);
    if access.is_some() {
        // A senha do usuário fica no arquivo: só o root lê.
        lines.extend([
            "chmod 600 /etc/snmp/snmpd.conf".to_string(),
            purge_persisted_users(),
        ]);
    }
    lines.extend([
        String::new(),
        "systemctl start snmpd 2>/dev/null || rc-service snmpd start 2>/dev/null || true"
            .to_string(),
        "systemctl enable snmpd 2>/dev/null || true".to_string(),
    ]);
    lines
}

/// Instala o agente NetMonitor pelo túnel que acabou de subir (ADR 011). O
/// script de instalação vem da própria central; o código de enrollment é de
/// uso único e expira junto com a chave privada deste artefato.
fn linux_agent_section(
    context: &PeerConfigContext,
    step: &mut impl FnMut(&str) -> String,
) -> Vec<String> {
    let Some(agent) = &context.agent else {
        return Vec::new();
    };
    let url = escape_uci(&agent.server_url);
    let code = escape_uci(&agent.enroll_code);
    let allow = escape_uci(&agent.allow);
    let endpoint_port = context.endpoint_port;
    let targets = if agent.database_targets.is_empty() {
        String::new()
    } else {
        format!(
            " AGENT_DATABASE_TARGETS='{}'",
            escape_uci(&agent.database_targets)
        )
    };
    vec![
        String::new(),
        step("Instala o agente NetMonitor (Docker, métricas e monitores deste servidor)"),
        "# O túnel acabou de subir: dá alguns segundos para o handshake.".to_string(),
        "AGENT_READY=0".to_string(),
        "for _ in 1 2 3 4 5 6 7 8 9 10; do".to_string(),
        format!(
            "  if curl -fsS --max-time 3 '{url}/api/agents/install.sh' >/dev/null 2>&1; then AGENT_READY=1; break; fi"
        ),
        "  sleep 3".to_string(),
        "done".to_string(),
        "if [ \"$AGENT_READY\" -ne 1 ]; then".to_string(),
        format!(
            "  echo 'O túnel WireGuard foi configurado localmente, mas a central não respondeu em {url}.' >&2"
        ),
        format!(
            "  echo 'Verifique o encaminhamento da porta UDP {endpoint_port} no roteador/firewall da central.' >&2"
        ),
        "  echo 'Depois que o túnel conectar, rotacione as chaves no NetMonitor ou instale o agente após a conexão.' >&2"
            .to_string(),
        "  exit 1".to_string(),
        "fi".to_string(),
        format!(
            "curl -fsSL --connect-timeout 5 --max-time 60 '{url}/api/agents/install.sh' | AGENT_SERVER_URL='{url}' AGENT_ENROLL_CODE='{code}' AGENT_ALLOW='{allow}'{targets} sh"
        ),
    ]
}

/// Bash único para todas as distribuições: descobre o gerenciador de pacotes,
/// instala o `wireguard-tools`, grava o perfil com permissão 600 e habilita o
/// túnel no boot.
#[must_use]
pub fn linux_bash_variant(context: &PeerConfigContext, conf_content: &str) -> ArtifactVariant {
    let iface = WG_TUNNEL_NAME;
    let server_vpn_ip = escape_uci(&context.server_vpn_address);
    // SNMP e agente são opcionais, então a numeração dos passos acompanha o total.
    let total_steps = 4 + usize::from(context.snmp_enabled) + usize::from(context.agent.is_some());
    let mut current_step = 0;
    let mut step = move |title: &str| {
        current_step += 1;
        format!("# {current_step}/{total_steps} · {title}")
    };

    let mut lines = vec!["#!/usr/bin/env bash".to_string()];
    lines.extend(artifact_header(context));
    lines.extend([
        "# Salve como netmonitor-vpn.sh e execute:  sudo bash netmonitor-vpn.sh".to_string(),
        "(".to_string(),
        "set -euo pipefail".to_string(),
        String::new(),
        format!("IFACE='{iface}'"),
        "CONF=\"/etc/wireguard/${IFACE}.conf\"".to_string(),
        String::new(),
        "if [ \"$(id -u)\" -ne 0 ]; then".to_string(),
        "  echo 'Execute como root: sudo bash netmonitor-vpn.sh' >&2".to_string(),
        "  exit 1".to_string(),
        "fi".to_string(),
        String::new(),
        step("Instala o wireguard-tools pelo gerenciador de pacotes da distribuição"),
    ]);
    lines.extend(package_manager_branch(|manager| {
        let mut commands: Vec<String> = manager.install[..manager.install.len() - 1]
            .iter()
            .map(ToString::to_string)
            .collect();
        commands.push(format!(
            "{} wireguard-tools",
            manager.install[manager.install.len() - 1]
        ));
        commands
    }));
    lines.extend([
        "else".to_string(),
        "  echo 'Gerenciador de pacotes não reconhecido — instale o wireguard-tools manualmente.' >&2"
            .to_string(),
        "  exit 1".to_string(),
        "fi".to_string(),
        String::new(),
        step("Grava o perfil (a chave privada fica legível apenas pelo root)"),
        "install -d -m 700 /etc/wireguard".to_string(),
        "umask 077".to_string(),
        "cat > \"$CONF\" <<'EOF'".to_string(),
        conf_content.trim_end().to_string(),
        "EOF".to_string(),
        "chmod 600 \"$CONF\"".to_string(),
        String::new(),
        "# Sem a chave privada o tunel nunca fecha — melhor parar aqui do que deixar".to_string(),
        "# um wg-quick habilitado no boot tentando subir uma configuracao invalida.".to_string(),
        "if grep -q CHAVE-PRIVADA-INDISPONIVEL \"$CONF\"; then".to_string(),
        "  rm -f \"$CONF\"".to_string(),
        "  echo 'A chave privada deste dispositivo ja foi entregue. No NetMonitor, use \"Rotacionar chaves\" e copie o script novo.' >&2"
            .to_string(),
        "  exit 1".to_string(),
        "fi".to_string(),
    ]);
    if context
        .dns_servers
        .as_deref()
        .is_some_and(|dns| !dns.trim().is_empty())
    {
        // Com `DNS =` no perfil o `wg-quick` chama o `resolvconf`, que nem toda
        // distribuição traz: sem ele o túnel inteiro é desfeito.
        lines.extend([
            String::new(),
            "# Sem resolvconf o wg-quick derruba o tunel ao aplicar o DNS: melhor subir sem ele."
                .to_string(),
            "if ! command -v resolvconf >/dev/null 2>&1; then".to_string(),
            "  sed -i '/^DNS *=/d' \"$CONF\"".to_string(),
            "  echo 'Aviso: resolvconf nao encontrado; o tunel sobe sem trocar o DNS desta maquina.' >&2"
                .to_string(),
            "fi".to_string(),
        ]);
    }
    lines.extend([
        String::new(),
        step("Sobe o túnel agora e a cada reinício"),
        "if command -v systemctl >/dev/null 2>&1; then".to_string(),
        "  systemctl enable \"wg-quick@${IFACE}\"".to_string(),
        "  systemctl restart \"wg-quick@${IFACE}\"".to_string(),
        "else".to_string(),
        "  wg-quick down \"$IFACE\" 2>/dev/null || true".to_string(),
        "  wg-quick up \"$IFACE\"   # sem systemd (OpenRC): rc-update add wg-quick.${IFACE}"
            .to_string(),
        "fi".to_string(),
        String::new(),
        step("Conferência — \"latest handshake\" deve aparecer em poucos segundos"),
        format!("ping -c 1 -W 2 '{server_vpn_ip}' >/dev/null 2>&1 || true"),
        "wg show \"$IFACE\"".to_string(),
    ]);
    lines.extend(linux_snmp_section(context, &mut step));
    lines.extend(linux_agent_section(context, &mut step));
    lines.extend([
        String::new(),
        format!("echo 'Túnel {iface} ativo. O dispositivo aparece como conectado no NetMonitor.'"),
        ")".to_string(),
    ]);

    ArtifactVariant {
        id: "bash".to_string(),
        label: "Script Bash (apt / dnf / yum / zypper / pacman / apk)".to_string(),
        hint: "Detecta a distribuição automaticamente — Debian, Ubuntu, Fedora, RHEL, SUSE, Arch e Alpine"
            .to_string(),
        icon: "mdi-console".to_string(),
        file_name: "netmonitor-vpn.sh".to_string(),
        language: "shell".to_string(),
        content: format!("{}\n", lines.join("\n")),
        instructions: vec![
            "Copie o script e salve no servidor como netmonitor-vpn.sh.".to_string(),
            "Execute com: sudo bash netmonitor-vpn.sh.".to_string(),
            "O túnel sobe na hora e volta sozinho a cada reinício da máquina.".to_string(),
        ],
    }
}

/// Passo a passo para abrir um PowerShell elevado — vale em qualquer versão e
/// idioma do Windows.
const OPEN_AS_ADMIN: &str = "menu Iniciar > digite \"powershell\" > botao direito em \"Windows PowerShell\" > \"Executar como administrador\"";

/// PowerShell de ponta a ponta: instala o cliente oficial via winget, grava o
/// perfil, registra o túnel no cofre do WireGuard e abre a janela já com o
/// túnel na lista — o usuário não digita nada além do bloco.
///
/// Todo o corpo vive dentro de `& { ... }` por um motivo específico: colado no
/// console, cada linha de nível superior é um comando independente, e
/// `$ErrorActionPreference = 'Stop'` não impede a linha seguinte de rodar. Sem
/// o bloco, uma falha no meio (permissão negada ao gravar o perfil, por
/// exemplo) deixava o script seguir até o fim e produzir meia-instalação
/// silenciosa. Como scriptblock, é um único comando: o primeiro `throw` aborta
/// tudo.
///
/// O texto é ASCII puro — o console do PowerShell 5.1 roda em codepage antiga e
/// embaralha acentos colados, inclusive dentro das mensagens de erro.
#[must_use]
pub fn windows_winget_variant(context: &PeerConfigContext, conf_content: &str) -> ArtifactVariant {
    let tunnel = WG_TUNNEL_NAME;
    let mut lines = artifact_header(context);
    lines.extend([
        format!("# 1) Abra o PowerShell como ADMINISTRADOR: {OPEN_AS_ADMIN}."),
        "# 2) Cole este bloco inteiro e pressione Enter.".to_string(),
        String::new(),
        "& {".to_string(),
        "  $ErrorActionPreference = 'Stop'".to_string(),
        String::new(),
        format!("  $Tunnel = '{tunnel}'"),
        "  $WgHome = Join-Path $env:ProgramFiles 'WireGuard'".to_string(),
        "  $WgExe  = Join-Path $WgHome 'wireguard.exe'".to_string(),
        "  $ServiceName = \"WireGuardTunnel`$$Tunnel\"".to_string(),
        String::new(),
        "  $Conf = @'".to_string(),
        conf_content.trim_end().to_string(),
        "'@".to_string(),
        String::new(),
        "  # 1/4 - Confere o terreno antes de mexer em qualquer coisa".to_string(),
        "  $identity = [Security.Principal.WindowsIdentity]::GetCurrent()".to_string(),
        "  $isAdmin = ([Security.Principal.WindowsPrincipal]$identity).IsInRole(".to_string(),
        "    [Security.Principal.WindowsBuiltInRole]::Administrator)".to_string(),
        "  if (-not $isAdmin) {".to_string(),
        format!("    throw 'Este bloco precisa de um PowerShell ADMINISTRADOR: {OPEN_AS_ADMIN}.'"),
        "  }".to_string(),
        "  if ($Conf -match 'CHAVE-PRIVADA-INDISPONIVEL') {".to_string(),
        "    throw 'A chave privada deste dispositivo ja foi entregue e nao pode ser exibida outra vez. No NetMonitor, use \"Rotacionar chaves\" e copie o script novo.'"
            .to_string(),
        "  }".to_string(),
        "  if (-not (Get-Command winget -ErrorAction SilentlyContinue)) {".to_string(),
        "    throw 'winget nao encontrado. Instale o \"Instalador de Aplicativo\" pela Microsoft Store ou baixe o cliente em https://www.wireguard.com/install/'"
            .to_string(),
        "  }".to_string(),
        String::new(),
        "  # 2/4 - Instala o cliente oficial WireGuard".to_string(),
        "  winget install --exact --id WireGuard.WireGuard --silent `".to_string(),
        "    --accept-source-agreements --accept-package-agreements".to_string(),
        "  # winget termina em erro quando o pacote ja esta instalado: o que importa e o executavel existir."
            .to_string(),
        "  if (-not (Test-Path $WgExe)) {".to_string(),
        "    throw \"WireGuard nao encontrado em $WgHome. Verifique se a instalacao foi concluida.\""
            .to_string(),
        "  }".to_string(),
        String::new(),
        "  # 3/4 - Desfaz instalacoes anteriores feitas por este script".to_string(),
        "  # Um servico proprio (/installtunnelservice) e o tunel gerenciado pela".to_string(),
        "  # janela do WireGuard disputam o mesmo adaptador: os dois nao coexistem.".to_string(),
        "  # Espera o servico sumir de verdade: o adaptador so e liberado depois.".to_string(),
        "  $WasActive = $false".to_string(),
        "  if (Get-Service -Name $ServiceName -ErrorAction SilentlyContinue) {".to_string(),
        "    $WasActive = $true".to_string(),
        "    & $WgExe /uninstalltunnelservice $Tunnel".to_string(),
        "    for ($i = 0; $i -lt 30 -and (Get-Service -Name $ServiceName -ErrorAction SilentlyContinue); $i++) {"
            .to_string(),
        "      Start-Sleep -Milliseconds 500".to_string(),
        "    }".to_string(),
        "    if (Get-Service -Name $ServiceName -ErrorAction SilentlyContinue) {".to_string(),
        "      throw \"O servico $ServiceName nao saiu em 15 s. Feche a janela do WireGuard e cole o bloco de novo.\""
            .to_string(),
        "    }".to_string(),
        "  }".to_string(),
        "  # 4/4 - Grava o perfil no cofre do proprio WireGuard".to_string(),
        "  # O gerenciador monitora essa pasta e lista o tunel na hora, sem reiniciar.".to_string(),
        "  # Ao ativar, ele cria o servico (que sobe no boot) e cifra o perfil como".to_string(),
        "  # .conf.dpapi - por isso o arquivo nao pode ser dono de servico nenhum aqui.".to_string(),
        "  $Store = Join-Path $WgHome 'Data\\Configurations'".to_string(),
        "  if (-not (Test-Path $Store)) {".to_string(),
        "    New-Item -ItemType Directory -Path $Store -Force | Out-Null".to_string(),
        "    icacls $Store /inheritance:r /grant:r \"*S-1-5-18:(F)\" \"*S-1-5-32-544:(F)\" | Out-Null"
            .to_string(),
        "  }".to_string(),
        String::new(),
        "  # O nome do arquivo vira o nome do tunel: precisa ser <tunel>.conf".to_string(),
        "  $File = Join-Path $Store \"$Tunnel.conf\"".to_string(),
        "  # O perfil nasce num nome que o gerenciador ignora, ja com a permissao".to_string(),
        "  # restrita (so SYSTEM e Administradores; SIDs para valer em qualquer idioma),".to_string(),
        "  # e so vira <tunel>.conf pronto: o gerenciador nunca le um arquivo pela".to_string(),
        "  # metade nem com a chave privada aberta a outros usuarios.".to_string(),
        "  $Tmp = Join-Path $Store \"$Tunnel.netmonitor-tmp\"".to_string(),
        "  Remove-Item -Path $Tmp -Force -ErrorAction SilentlyContinue".to_string(),
        "  New-Item -ItemType File -Path $Tmp -Force | Out-Null".to_string(),
        "  icacls $Tmp /inheritance:r /grant:r \"*S-1-5-18:(F)\" \"*S-1-5-32-544:(F)\" | Out-Null"
            .to_string(),
        "  if ($LASTEXITCODE -ne 0) {".to_string(),
        "    Remove-Item -Path $Tmp -Force -ErrorAction SilentlyContinue".to_string(),
        "    throw 'Nao foi possivel restringir a permissao do perfil. Nada foi alterado.'".to_string(),
        "  }".to_string(),
        "  Set-Content -Path $Tmp -Value $Conf -Encoding ascii".to_string(),
        "  # Um .conf.dpapi de importacao anterior tem prioridade sobre o .conf e".to_string(),
        "  # manteria o perfil velho no lugar do novo.".to_string(),
        "  Remove-Item -Path \"$File.dpapi\" -Force -ErrorAction SilentlyContinue".to_string(),
        "  Remove-Item -Path $File -Force -ErrorAction SilentlyContinue".to_string(),
        "  Move-Item -Path $Tmp -Destination $File -Force".to_string(),
        String::new(),
        "  # Abre a janela do WireGuard com o tunel ja na lista".to_string(),
        "  Start-Process -FilePath $WgExe".to_string(),
        "  Write-Host ''".to_string(),
        format!("  Write-Host 'Perfil \"{tunnel}\" instalado no WireGuard.'"),
        "  # Tunel que estava ativo volta ativo: o gerenciador cifra o perfil em".to_string(),
        "  # .conf.dpapi e o servico sobe a partir dele, como na ativacao pela janela.".to_string(),
        "  if ($WasActive) {".to_string(),
        "    for ($i = 0; $i -lt 20 -and -not (Test-Path \"$File.dpapi\"); $i++) {".to_string(),
        "      Start-Sleep -Milliseconds 500".to_string(),
        "    }".to_string(),
        "    if (Test-Path \"$File.dpapi\") {".to_string(),
        "      & $WgExe /installtunnelservice \"$File.dpapi\"".to_string(),
        format!("      Write-Host 'Tunel \"{tunnel}\" reativado com a configuracao nova.'"),
        "      return".to_string(),
        "    }".to_string(),
        "  }".to_string(),
        format!("  Write-Host 'Na janela que abriu, selecione \"{tunnel}\" e clique em Ativar.'"),
        "  Write-Host 'Dai em diante o WireGuard gerencia o tunel e ele volta sozinho a cada boot.'"
            .to_string(),
        "}".to_string(),
        String::new(),
        format!("# Para remover depois: basta excluir o tunel \"{tunnel}\" na janela do WireGuard."),
    ]);

    ArtifactVariant {
        id: "winget".to_string(),
        label: "PowerShell + winget".to_string(),
        hint: "Windows 10/11 e Server 2022+ — instala o cliente e deixa o túnel pronto na janela do WireGuard"
            .to_string(),
        icon: "mdi-powershell".to_string(),
        file_name: "netmonitor-vpn.ps1".to_string(),
        language: "powershell".to_string(),
        content: format!("{}\n", lines.join("\n")),
        instructions: vec![
            "Abra o PowerShell como Administrador: menu Iniciar, digite \"powershell\", clique com o botão direito e escolha \"Executar como administrador\"."
                .to_string(),
            "Cole o bloco completo e pressione Enter — ele para sozinho se algo der errado."
                .to_string(),
            "Na janela do WireGuard que abrir, selecione o túnel e clique em \"Ativar\" — daí em diante ele volta sozinho a cada boot."
                .to_string(),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::super::contract::{tests::contexto, PRIVATE_KEY_UNAVAILABLE};
    use super::*;

    const CONF: &str = "[Interface]\nPrivateKey = CHAVE\nAddress = 10.8.0.11/24\n";

    #[test]
    fn o_bash_bate_com_o_esperado() {
        insta::assert_snapshot!(linux_bash_variant(&contexto(), CONF).content);
    }

    #[test]
    fn o_powershell_bate_com_o_esperado() {
        insta::assert_snapshot!(windows_winget_variant(&contexto(), CONF).content);
    }

    #[test]
    fn dns_sem_resolvconf_nao_impede_o_tunel_de_subir() {
        let sem_dns = linux_bash_variant(&contexto(), CONF).content;
        assert!(!sem_dns.contains("resolvconf"));

        let mut context = contexto();
        context.dns_servers = Some("1.1.1.1".into());
        let content = linux_bash_variant(&context, CONF).content;
        let ajuste = content.find("sed -i '/^DNS *=/d'").expect("tira o DNS");
        let subida = content.find("systemctl restart").expect("sobe o túnel");
        assert!(ajuste < subida);
    }

    #[test]
    fn o_conf_e_embutido_sem_ser_redigitado() {
        let bash = linux_bash_variant(&contexto(), CONF);
        assert!(bash.content.contains("PrivateKey = CHAVE"));
        let ps = windows_winget_variant(&contexto(), CONF);
        assert!(ps.content.contains("PrivateKey = CHAVE"));
    }

    #[test]
    fn linux_com_perfil_v3_troca_a_community_pelo_usuario() {
        use super::super::contract::tests::contexto_v3;
        let script = linux_bash_variant(&contexto_v3("sha256", "aes128"), CONF).content;
        assert!(script.contains("createUser netmonitor SHA-256 \"senha-auth\" AES \"senha-priv\""));
        assert!(script.contains("rouser netmonitor priv"));
        assert!(!script.contains("rocommunity"));
        assert!(script.contains("chmod 600 /etc/snmp/snmpd.conf"));
        assert!(script.contains("sed -i '/^usmUser /d'"));

        let recusado = linux_bash_variant(&contexto_v3("sha", "aes256"), CONF).content;
        assert!(recusado.contains("SNMPv3 nao configurado"));
        assert!(!recusado.contains("createUser"));
    }

    #[test]
    fn a_numeracao_dos_passos_acompanha_o_snmp() {
        let sem = linux_bash_variant(&contexto(), CONF);
        assert!(sem.content.contains("# 1/4 ·"));
        assert!(!sem.content.contains("/5 ·"));

        let mut context = contexto();
        context.snmp_enabled = true;
        let com = linux_bash_variant(&context, CONF);
        assert!(com.content.contains("# 1/5 ·"));
        assert!(com.content.contains("# 5/5 ·"));
        assert!(com.content.contains("rocommunity public 10.8.0.0/24"));
    }

    #[test]
    fn o_bash_instala_o_agente_quando_ha_um_cadastrado() {
        let mut context = contexto();
        context.agent = Some(super::super::contract::AgentInstall {
            server_url: "http://10.8.0.1:3333".into(),
            enroll_code: "nma_codigo".into(),
            allow: "read,lifecycle,database".into(),
            database_targets: "172.16.0.0/12:5432".into(),
            policy: netmonitor_core::agents::install_policy::InstallPolicy::suggested().view(),
        });
        let content = linux_bash_variant(&context, CONF).content;
        assert!(content.contains("# 5/5 · Instala o agente NetMonitor"));
        insta::assert_snapshot!(content);
    }

    #[test]
    fn o_bash_aborta_quando_a_chave_ja_foi_consumida() {
        let mut context = contexto();
        context.client_private_key = PRIVATE_KEY_UNAVAILABLE.into();
        let variant = linux_bash_variant(
            &context,
            "[Interface]\nPrivateKey = <CHAVE-PRIVADA-INDISPONIVEL-ROTACIONE-AS-CHAVES>\n",
        );
        // O guarda em runtime existe justamente para não deixar um wg-quick
        // habilitado no boot com configuração inválida.
        assert!(variant
            .content
            .contains("grep -q CHAVE-PRIVADA-INDISPONIVEL"));
        assert!(variant.content.contains("exit 1"));
    }

    #[test]
    fn o_powershell_e_ascii_puro() {
        // O console do PowerShell 5.1 embaralha acento colado — inclusive nas
        // mensagens de erro, que é justamente quando o texto precisa ser lido.
        let content = windows_winget_variant(&contexto(), CONF).content;
        assert!(content.is_ascii(), "o script do Windows precisa ser ASCII");
    }

    #[test]
    fn o_bash_roda_dentro_de_um_subshell() {
        // Colado direto no SSH, `set -euo pipefail` e `exit 1` no nível
        // superior encerravam a sessão interativa e fechavam o terminal.
        let content = linux_bash_variant(&contexto(), CONF).content;
        assert!(content.contains("\n(\nset -euo pipefail\n"));
        assert!(content.ends_with("\n)\n"));
    }

    #[test]
    fn o_bash_recarrega_o_tunel_ao_reexecutar_e_dispara_handshake() {
        let mut context = contexto();
        context.server_vpn_address = "10.8.0.1".into();
        let content = linux_bash_variant(&context, CONF).content;
        assert!(!content.contains("systemctl enable --now"));
        assert!(content.contains("systemctl enable \"wg-quick@${IFACE}\""));
        assert!(content.contains("systemctl restart \"wg-quick@${IFACE}\""));
        assert!(content
            .contains("wg-quick down \"$IFACE\" 2>/dev/null || true\n  wg-quick up \"$IFACE\""));
        assert!(content
            .contains("ping -c 1 -W 2 '10.8.0.1' >/dev/null 2>&1 || true\nwg show \"$IFACE\""));
    }

    #[test]
    fn o_bash_valida_alcance_da_central_antes_de_instalar_o_agente() {
        let mut context = contexto();
        context.endpoint_port = 51_821;
        context.agent = Some(super::super::contract::AgentInstall {
            server_url: "http://10.8.0.1:3333".into(),
            enroll_code: "nma_codigo".into(),
            allow: "read".into(),
            database_targets: String::new(),
            policy: netmonitor_core::agents::install_policy::InstallPolicy::suggested().view(),
        });
        let content = linux_bash_variant(&context, CONF).content;
        assert!(content.contains("AGENT_READY=0"));
        assert!(content.contains("then AGENT_READY=1; break; fi"));
        assert!(content.contains("if [ \"$AGENT_READY\" -ne 1 ]; then"));
        assert!(content.contains("http://10.8.0.1:3333"));
        assert!(content.contains("UDP 51821"));
        assert!(content.contains(">&2\n  exit 1\nfi"));
        assert!(content.contains("curl -fsSL --connect-timeout 5 --max-time 60 'http://10.8.0.1:3333/api/agents/install.sh'"));
    }

    #[test]
    fn o_powershell_e_repetivel_sem_espera_fixa_nem_perfil_aberto() {
        let content = windows_winget_variant(&contexto(), CONF).content;
        // Espera o serviço sair de verdade, em vez de dormir 3 s e torcer.
        assert!(!content.contains("Start-Sleep -Seconds 3"));
        assert!(content.contains("nao saiu em 15 s"));
        // O perfil só vira <tunel>.conf depois de restrito e completo.
        let restringe = content.find("icacls $Tmp").expect("icacls no temporário");
        let grava = content.find("Set-Content -Path $Tmp").expect("gravação");
        let publica = content.find("Move-Item -Path $Tmp").expect("publicação");
        assert!(restringe < grava && grava < publica);
        assert!(!content.contains("Set-Content -Path $File"));
        // Túnel que estava ativo volta ativo.
        assert!(content.contains("if ($WasActive)"));
        assert!(content.contains("/installtunnelservice \"$File.dpapi\""));
    }

    #[test]
    fn o_powershell_roda_dentro_de_um_scriptblock() {
        let content = windows_winget_variant(&contexto(), CONF).content;
        assert!(content.contains("& {"));
        assert!(content.contains("$ErrorActionPreference = 'Stop'"));
    }
}
