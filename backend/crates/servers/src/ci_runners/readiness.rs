//! A conferência antes de criar um pool de runners (ADR 029).
//!
//! Duas metades: [`gather`] junta os fatos (o agente pelo canal, o GitHub
//! pelo app) e [`assemble`] decide, **pura**, o checklist que a tela mostra
//! e se dá para criar. A criação repete a mesma conferência
//! ([`super::pools`]) — o que a tela mostrou é o que o servidor exige.

use loco_rs::app::AppContext;

use agent_protocol::{
    docker::ci_runners::{
        default_runner_image, parse_memory, RunnerLimits, RunnerReadiness, RunnerRuntime,
        RunnerToolStatus,
    },
    policy::Permission,
};
use netmonitor_core::{
    agents::{hub::AgentHub, identity},
    models::deploy_github_connections,
    shared::errors::{AppError, AppResult},
};

use super::{
    github::{self as gh, ForkApproval, Visibility, REQUIRED_FORK_APPROVAL},
    hosts::{self as runner_hosts, HostLimits},
    pools::{
        agent_os, is_windows_os, resolve_runtime, resolve_scaling_mode, validate_desired_for_mode,
        validate_limits, validate_repository, Draft, NATIVE_PUBLIC_REPO_ERROR, SCALING_ON_DEMAND,
    },
    SCOPE_REPOSITORY,
};
use crate::{
    deploys::{access, connections},
    docker::hosts::{self, HostKey},
    dtos::ci_runners::RunnerPoolInput,
    views::{
        ci_runners::{
            RunnerCheckAction, RunnerCheckActionKind, RunnerCheckStatus, RunnerReadinessCheck,
            RunnerReadinessView,
        },
        deploys::DeployGithubConnectionView,
    },
};

use RunnerCheckStatus::{Error as Bad, Ok as Good, Warning as Warn};

const MIN_NATIVE_MEMORY_BYTES: u64 = 8 * 1024 * 1024 * 1024;
const MIN_NATIVE_DISK_BYTES: u64 = 20 * 1024 * 1024 * 1024;

/// O agente, como a central o vê agora.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentFacts {
    pub name: String,
    pub online: bool,
    pub os: Option<String>,
    pub allows_runner: bool,
    pub allows_runner_native: bool,
    /// O agente local da central (serviço `netmonitor-agent` do compose),
    /// cuja política vem de `LOCAL_AGENT_ALLOW` no `.env` da central.
    pub local: bool,
    /// A linha do `AGENT_ALLOW` (ou `LOCAL_AGENT_ALLOW`) com `runner`
    /// acrescentado, para copiar.
    pub allow_line: String,
    /// A linha do `AGENT_ALLOW` (ou `LOCAL_AGENT_ALLOW`) com `runner_native`
    /// acrescentado, para copiar.
    pub allow_native_line: String,
    pub version: Option<String>,
}

/// A conexão com o GitHub.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionFacts {
    pub id: i64,
    pub installed: bool,
    pub can_manage_runners: bool,
    pub permissions_url: String,
    pub webhook_active: bool,
}

/// O que a conferência descobriu. `None` = não deu para perguntar (o passo
/// anterior falhou); `Err` = perguntou e recebeu erro (em palavras).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Facts {
    pub agent: Option<AgentFacts>,
    pub host: Option<Result<RunnerReadiness, String>>,
    pub host_limits: HostLimits,
    pub connection: Option<ConnectionFacts>,
    pub repository: Option<Result<Visibility, String>>,
    pub fork: Option<Result<ForkApproval, String>>,
}

/// O que o pedido quer, para conferir contra os fatos.
#[derive(Debug, Clone, PartialEq)]
pub struct Wanted {
    pub repository: String,
    pub desired_runners: i32,
    pub limits: RunnerLimits,
    pub tool_cache: bool,
    pub acknowledge_public: bool,
    pub runtime: RunnerRuntime,
    pub scaling_mode: String,
}

impl Wanted {
    #[must_use]
    pub fn of(draft: &Draft, acknowledge_public: bool) -> Self {
        Self {
            repository: draft.repository.clone(),
            desired_runners: draft.desired_runners,
            limits: draft.limits.clone(),
            tool_cache: draft.tool_cache,
            acknowledge_public,
            runtime: draft.runtime,
            scaling_mode: draft.scaling_mode.clone(),
        }
    }

    /// Valida o que a conferência precisa, sem exigir que o nome do pool já
    /// esteja preenchido.
    ///
    /// # Errors
    ///
    /// `Validation` com escopo, repositório, quantidade, limites, runtime ou
    /// modo de escala inválidos.
    pub fn from_input(input: &RunnerPoolInput) -> AppResult<Self> {
        Self::from_input_for_os(input, None)
    }

    /// Como [`Self::from_input`], inferindo `runtime` e `scaling_mode` pelo SO
    /// do agente quando omitidos na entrada.
    ///
    /// # Errors
    ///
    /// `Validation`.
    pub fn from_input_for_os(input: &RunnerPoolInput, host_os: Option<&str>) -> AppResult<Self> {
        if input.scope != SCOPE_REPOSITORY {
            return Err(AppError::validation(
                "Por enquanto só runners de repositório",
            ));
        }
        let runtime = resolve_runtime(input.runtime.as_deref(), host_os)?;
        let scaling_mode = resolve_scaling_mode(input.scaling_mode.as_deref(), runtime)?;
        Ok(Self {
            repository: validate_repository(input.repository.as_deref())?,
            desired_runners: validate_desired_for_mode(input.desired_runners, &scaling_mode)?,
            limits: validate_limits(input.cpus, input.memory.as_deref())?,
            tool_cache: input.tool_cache,
            acknowledge_public: input.acknowledge_public,
            runtime,
            scaling_mode,
        })
    }
}

// ── Montagem (pura) ──────────────────────────────────────────────────────

fn check(
    key: &str,
    status: RunnerCheckStatus,
    title: impl Into<String>,
    detail: impl Into<String>,
) -> RunnerReadinessCheck {
    RunnerReadinessCheck {
        key: key.to_string(),
        status,
        title: title.into(),
        detail: detail.into(),
        action: None,
    }
}

fn with_action(
    mut item: RunnerReadinessCheck,
    kind: RunnerCheckActionKind,
    label: &str,
    value: Option<String>,
) -> RunnerReadinessCheck {
    item.action = Some(RunnerCheckAction {
        kind,
        label: label.to_string(),
        value,
    });
    item
}

fn resolved_host_os(facts: &Facts) -> Option<String> {
    facts
        .host
        .as_ref()
        .and_then(|res| res.as_ref().ok())
        .map(|host| host.os.trim().to_ascii_lowercase())
        .filter(|value| !value.is_empty())
        .or_else(|| {
            facts
                .agent
                .as_ref()
                .and_then(|agent| agent.os.clone())
                .map(|value| value.trim().to_ascii_lowercase())
                .filter(|value| !value.is_empty())
        })
}

fn agent_checks(facts: &Facts, wanted: &Wanted, out: &mut Vec<RunnerReadinessCheck>) {
    let Some(agent) = &facts.agent else {
        out.push(check(
            "agent_online",
            Bad,
            "Servidor não encontrado",
            "Escolha um servidor com o agente do NetMonitor instalado.",
        ));
        return;
    };
    if !agent.online {
        out.push(check(
            "agent_online",
            Bad,
            format!("{} está offline", agent.name),
            "O agente precisa estar conectado à central para receber runners.",
        ));
        return;
    }
    out.push(check(
        "agent_online",
        Good,
        format!("{} conectado", agent.name),
        "O agente está falando com a central.",
    ));

    if wanted.runtime == RunnerRuntime::Native {
        let host_os = resolved_host_os(facts);
        if is_windows_os(host_os.as_deref()) {
            out.push(check(
                "host_os",
                Good,
                "Sistema operacional Windows",
                "O agente roda nativamente no Windows, sem precisar de Docker.",
            ));
        } else {
            let detected = host_os.as_deref().unwrap_or("desconhecido");
            out.push(check(
                "host_os",
                Bad,
                "Servidor não é Windows",
                format!(
                    "Runners nativos exigem um agente Windows (SO detectado: {detected}). \
                     Use o modo Docker para servidores Linux."
                ),
            ));
        }
        if agent.allows_runner_native {
            out.push(check(
                "agent_permission",
                Good,
                "Permissão runner_native liberada",
                "A política local do agente aceita runners nativos do GitHub.",
            ));
        } else {
            let (detail, label) = if agent.local {
                (
                    "Acrescente runner_native ao LOCAL_AGENT_ALLOW no .env da central e recrie o \
                     agente: workflows de repositórios privados vão rodar nele.",
                    "Copiar LOCAL_AGENT_ALLOW",
                )
            } else {
                (
                    "Acrescente runner_native ao AGENT_ALLOW do agente neste servidor Windows e \
                     reinicie-o: workflows de repositórios privados vão rodar nele.",
                    "Copiar AGENT_ALLOW",
                )
            };
            out.push(with_action(
                check(
                    "agent_permission",
                    Bad,
                    "O agente não libera runners nativos",
                    detail,
                ),
                RunnerCheckActionKind::Copy,
                label,
                Some(agent.allow_native_line.clone()),
            ));
        }
        return;
    }

    if agent.allows_runner {
        out.push(check(
            "agent_permission",
            Good,
            "Permissão runner liberada",
            "A política local do agente aceita runners do GitHub.",
        ));
    } else {
        let (detail, label) = if agent.local {
            (
                "Acrescente runner ao LOCAL_AGENT_ALLOW no .env da central e recrie o agente \
                 (docker compose up -d netmonitor-agent): workflows do GitHub vão rodar nele.",
                "Copiar LOCAL_AGENT_ALLOW",
            )
        } else {
            (
                "Acrescente runner ao AGENT_ALLOW do agente neste servidor e reinicie-o: \
                 workflows do GitHub vão rodar nele.",
                "Copiar AGENT_ALLOW",
            )
        };
        out.push(with_action(
            check(
                "agent_permission",
                Bad,
                "O agente não libera runners",
                detail,
            ),
            RunnerCheckActionKind::Copy,
            label,
            Some(agent.allow_line.clone()),
        ));
    }
}

fn memory_detail(limits: &RunnerLimits, host: &RunnerReadiness) -> Option<String> {
    let wanted = limits.memory.as_deref().and_then(parse_memory)?;
    let total = host.host_memory_bytes?;
    (wanted > total).then(|| "A memória pedida passa da memória do servidor.".to_string())
}

fn host_limits_detail(limits: &RunnerLimits, host_limits: &HostLimits) -> Option<String> {
    if let (Some(asked), Some(cap)) = (limits.cpus, host_limits.limits.cpus) {
        if asked > cap {
            return Some(format!(
                "CPU pedida ({asked}) passa do teto deste servidor ({cap} vCPU). Ajuste em Runners do GitHub → Limites por servidor."
            ));
        }
    }
    if let (Some(asked), Some(cap)) = (&limits.memory, &host_limits.limits.memory) {
        if let (Some(asked_bytes), Some(cap_bytes)) = (parse_memory(asked), parse_memory(cap)) {
            if asked_bytes > cap_bytes {
                return Some(format!(
                    "Memória pedida ({asked}) passa do teto deste servidor ({cap}). Ajuste em Runners do GitHub → Limites por servidor."
                ));
            }
        }
    }
    None
}

fn capacity_and_limits_checks(
    facts: &Facts,
    wanted: &Wanted,
    host: &RunnerReadiness,
    out: &mut Vec<RunnerReadinessCheck>,
) {
    let desired = u32::try_from(wanted.desired_runners).unwrap_or(0);
    let server_max = facts.host_limits.max_runners;
    out.push(if desired > server_max {
        check(
            "capacity",
            Bad,
            format!("Até {server_max} runner(s) neste servidor"),
            format!(
                "Pedidos {desired}; o servidor permite {server_max}. Aumente o limite em Runners do GitHub → Limites por servidor."
            ),
        )
    } else if let Some(detail) = host_limits_detail(&wanted.limits, &facts.host_limits) {
        check(
            "capacity",
            Bad,
            "Recursos acima do limite do servidor",
            detail,
        )
    } else if let Some(detail) = memory_detail(&wanted.limits, host) {
        check("capacity", Warn, "Memória acima do servidor", detail)
    } else {
        check(
            "capacity",
            Good,
            "Capacidade suficiente",
            format!(
                "{desired} de até {server_max} runner(s); {} rodando agora.",
                host.running
            ),
        )
    });
    if host.max_runners < server_max {
        out.push(check(
            "agent_limit",
            Warn,
            format!("O agente deste servidor aceita só {}", host.max_runners),
            "Defina AGENT_RUNNER_MAX no agente ou atualize-o (agentes antigos usam 2).",
        ));
    }
    let version = facts.agent.as_ref().and_then(|a| a.version.as_deref());
    if let Some(warning) = runner_hosts::shared_slots_warning(version, server_max) {
        out.push(check(
            "agent_limit",
            Warn,
            "Agente desatualizado para tantos runners",
            warning,
        ));
    }
}

fn find_tool<'a>(tools: &'a [RunnerToolStatus], name: &str) -> Option<&'a RunnerToolStatus> {
    tools
        .iter()
        .find(|tool| tool.name.eq_ignore_ascii_case(name))
}

fn format_tool_label(tool: &RunnerToolStatus) -> String {
    let lower = tool.name.to_ascii_lowercase();
    let pretty = match lower.as_str() {
        "git" => "Git",
        "flutter" => "Flutter",
        "vs_build_tools" => "VS Build Tools",
        "cmake" => "CMake",
        "dotnet" => ".NET",
        other => other,
    };
    match tool
        .version
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        Some(ver) => format!("{pretty} ({ver})"),
        None => pretty.to_string(),
    }
}

fn native_host_checks(facts: &Facts, wanted: &Wanted, out: &mut Vec<RunnerReadinessCheck>) {
    let Some(host) = &facts.host else {
        return;
    };
    let host = match host {
        Ok(host) => host,
        Err(message) => {
            out.push(check(
                "native_host",
                Bad,
                "Não deu para conferir o servidor Windows",
                message.clone(),
            ));
            return;
        }
    };

    // Arquitetura compatível com o pacote actions-runner-win-x64.
    out.push(if host.supported_arch {
        check(
            "arch",
            Good,
            format!("Arquitetura {}", host.arch),
            "O pacote oficial actions-runner-win-x64 suporta esta arquitetura.",
        )
    } else {
        check(
            "arch",
            Bad,
            format!("Arquitetura {} não suportada", host.arch),
            "Runners nativos Windows exigem arquitetura x86_64 (actions-runner-win-x64).",
        )
    });

    // Binário do GitHub Actions Runner.
    if host.runner_binary_ready {
        let version = host
            .runner_binary_version
            .as_deref()
            .filter(|v| !v.is_empty())
            .map(|v| format!(" (v{v})"))
            .unwrap_or_default();
        out.push(check(
            "runner_binary",
            Good,
            format!("Binário do runner pronto{version}"),
            "O pacote oficial actions-runner-win-x64 já está pronto no servidor.",
        ));
    } else {
        out.push(check(
            "runner_binary",
            Warn,
            "Binário do runner será baixado automaticamente",
            "Será baixado e verificado por SHA-256 na primeira execução.",
        ));
    }

    // Git obrigatório no Actions Runner.
    match find_tool(&host.tools, "git") {
        Some(git) if git.available => {
            let detail = match (&git.version, &git.path) {
                (Some(v), Some(p)) => format!("Git {v} encontrado em {p}."),
                (Some(v), None) => format!("Git {v} encontrado no servidor."),
                _ => "Git disponível no servidor Windows.".to_string(),
            };
            out.push(check("tools_git", Good, "Git disponível", detail));
        }
        _ => {
            out.push(check(
                "tools_git",
                Bad,
                "Git ausente no servidor Windows",
                "Git é obrigatório para o GitHub Actions Runner executar checkout e ações. \
                 Instale o Git for Windows e garanta git.exe no PATH do serviço.",
            ));
        }
    }

    // Resumo de ferramentas de build (Flutter, VS Build Tools, CMake, etc.).
    let build_keys = ["flutter", "vs_build_tools", "cmake"];
    let mut present = Vec::new();
    let mut missing = Vec::new();
    for key in build_keys {
        match find_tool(&host.tools, key) {
            Some(tool) if tool.available => present.push(format_tool_label(tool)),
            _ => missing.push(match key {
                "flutter" => "Flutter",
                "vs_build_tools" => "VS Build Tools",
                "cmake" => "CMake",
                other => other,
            }),
        }
    }
    if missing.is_empty() {
        out.push(check(
            "tools_build",
            Good,
            "Ferramentas de build Windows detectadas",
            format!("Disponíveis: {}.", present.join(", ")),
        ));
    } else {
        let present_part = if present.is_empty() {
            "Nenhuma ferramenta de build Flutter/MSVC detectada ainda".to_string()
        } else {
            format!("Detectadas: {}", present.join(", "))
        };
        out.push(check(
            "tools_build",
            Warn,
            "Ferramentas de build parcialmente detectadas",
            format!(
                "{present_part}. Ausentes para builds Flutter Desktop/C++: {}.",
                missing.join(", ")
            ),
        ));
    }

    // Privilégio elevado (aviso, não bloqueia teste local).
    if host.is_elevated == Some(true) {
        out.push(check(
            "is_elevated",
            Warn,
            "Agente rodando como Administrador",
            "Recomenda-se rodar o serviço Windows com uma conta local dedicada sem privilégio \
             de administrador em produção.",
        ));
    }

    // Memória RAM (< 8 GB -> Warning para Flutter/MSVC).
    if let Some(mem) = host.host_memory_bytes {
        if mem < MIN_NATIVE_MEMORY_BYTES {
            let gb = mem as f64 / (1024.0 * 1024.0 * 1024.0);
            out.push(check(
                "host_memory",
                Warn,
                format!("Memória RAM baixa ({gb:.1} GB)"),
                "Builds Flutter Desktop e MSVC no Windows recomendam pelo menos 8 GB de RAM.",
            ));
        }
    }

    // Disco livre (< 20 GB -> Warning).
    if let Some(disk) = host.disk_free_bytes {
        if disk < MIN_NATIVE_DISK_BYTES {
            let gb = disk as f64 / (1024.0 * 1024.0 * 1024.0);
            out.push(check(
                "host_disk",
                Warn,
                format!("Espaço livre em disco baixo ({gb:.1} GB)"),
                "Recomenda-se pelo menos 20 GB livres para SDKs, cache e workspaces efêmeros.",
            ));
        }
    }

    capacity_and_limits_checks(facts, wanted, host, out);

    for warning in &host.warnings {
        out.push(check(
            "native_host",
            Warn,
            "Aviso do servidor",
            warning.clone(),
        ));
    }
}

fn host_checks(facts: &Facts, wanted: &Wanted, out: &mut Vec<RunnerReadinessCheck>) {
    if wanted.runtime == RunnerRuntime::Native {
        native_host_checks(facts, wanted, out);
        return;
    }
    let Some(host) = &facts.host else {
        return;
    };
    let host = match host {
        Ok(host) => host,
        Err(message) => {
            out.push(check(
                "docker",
                Bad,
                "Não deu para conferir o Docker do servidor",
                message.clone(),
            ));
            return;
        }
    };
    out.push(if host.docker_available {
        check(
            "docker",
            Good,
            "Docker disponível",
            "O agente fala com o Docker do host.",
        )
    } else {
        check(
            "docker",
            Bad,
            "Docker indisponível",
            "O agente não alcança o Docker deste servidor.",
        )
    });
    out.push(if host.supported_arch {
        check(
            "arch",
            Good,
            format!("Arquitetura {}", host.arch),
            "A imagem oficial do runner roda nesta arquitetura.",
        )
    } else {
        check(
            "arch",
            Bad,
            format!("Arquitetura {} não suportada", host.arch),
            "A imagem oficial do runner só existe para x86_64 e aarch64.",
        )
    });
    out.push(if !host.image_allowed {
        with_action(
            check(
                "image",
                Bad,
                "Imagem do runner não liberada",
                format!(
                    "O agente só aceita as imagens de AGENT_RUNNER_IMAGES ({}).",
                    host.allowed_images.join(", ")
                ),
            ),
            RunnerCheckActionKind::Copy,
            "Copiar AGENT_RUNNER_IMAGES",
            Some(format!(
                "AGENT_RUNNER_IMAGES={}",
                agent_protocol::docker::ci_runners::DEFAULT_RUNNER_IMAGE
            )),
        )
    } else if host.image_present {
        check(
            "image",
            Good,
            "Imagem do runner pronta",
            "A imagem já está no servidor.",
        )
    } else {
        check(
            "image",
            Warn,
            "A imagem será baixada",
            "O primeiro runner demora um pouco mais: a imagem ainda não está no servidor.",
        )
    });
    capacity_and_limits_checks(facts, wanted, host, out);
    for warning in &host.warnings {
        out.push(check("docker", Warn, "Aviso do servidor", warning.clone()));
    }
}

fn connection_checks(facts: &Facts, out: &mut Vec<RunnerReadinessCheck>) -> bool {
    let Some(connection) = &facts.connection else {
        out.push(check(
            "connection_permission",
            Bad,
            "Conexão com o GitHub não encontrada",
            "Conecte o GitHub App em Deploys → Conexões.",
        ));
        return false;
    };
    if !connection.installed {
        out.push(check(
            "connection_permission",
            Bad,
            "GitHub App não instalado",
            "Instale o app na conta e escolha o repositório.",
        ));
        return false;
    }
    if !connection.can_manage_runners {
        out.push(with_action(
            check(
                "connection_permission",
                Bad,
                "Falta a permissão Administration no GitHub App",
                "Salvar a permissão no app não basta: a instalação já existente só a recebe \
                 depois de aceita. Marque Administration: Read & write nas permissões do app e \
                 salve; depois abra github.com/settings/installations (ou Organização → \
                 Settings → GitHub Apps), clique em Configure no app, em Review request e em \
                 Accept new permissions. Por fim, clique em conferir.",
            ),
            RunnerCheckActionKind::OpenUrl,
            "Abrir permissões do app",
            Some(connection.permissions_url.clone()),
        ));
        out.push(with_action(
            check(
                "connection_permission",
                Warn,
                "Já concedeu?",
                "Confira de novo a instalação para ler as permissões aceitas.",
            ),
            RunnerCheckActionKind::RefreshConnection,
            "Já concedi, conferir",
            Some(connection.id.to_string()),
        ));
        return false;
    }
    out.push(check(
        "connection_permission",
        Good,
        "GitHub App pode registrar runners",
        "A instalação tem Administration: Read & write.",
    ));
    true
}

/// Repositório público? `None` quando não deu para saber.
fn repository_checks(
    facts: &Facts,
    wanted: &Wanted,
    out: &mut Vec<RunnerReadinessCheck>,
) -> Option<bool> {
    let visibility = match facts.repository.as_ref()? {
        Ok(visibility) => visibility,
        Err(message) => {
            out.push(check(
                "repository_access",
                Bad,
                format!("Sem acesso a {}", wanted.repository),
                message.clone(),
            ));
            return None;
        }
    };
    out.push(check(
        "repository_access",
        Good,
        format!("Acesso a {}", wanted.repository),
        "O GitHub App enxerga o repositório.",
    ));
    let public = !visibility.private;
    if !public {
        if wanted.runtime == RunnerRuntime::Native && wanted.tool_cache {
            out.push(check(
                "tool_cache",
                Good,
                "Cache de ferramentas habilitado",
                "Preserva PUB_CACHE e RUNNER_TOOL_CACHE entre execuções para acelerar builds; \
                 a pasta _work continua efêmera a cada job.",
            ));
        }
        return Some(false);
    }
    if wanted.runtime == RunnerRuntime::Native {
        out.push(check(
            "repository_public",
            Bad,
            "Repositório público bloqueado no modo nativo",
            NATIVE_PUBLIC_REPO_ERROR,
        ));
        return Some(true);
    }
    out.push(check(
        "repository_public",
        Warn,
        "Repositório público",
        if wanted.acknowledge_public {
            "Termo aceito: workflows deste repositório vão rodar neste servidor."
        } else {
            "Workflows de um repositório público vão rodar neste servidor: aceite o termo para \
             continuar."
        },
    ));
    out.push(match facts.fork.as_ref() {
        Some(Ok(policy)) if policy.is_strict() => check(
            "fork_approval",
            Good,
            "PR de fork exige aprovação",
            "Todo contribuidor externo precisa de aprovação antes de rodar workflow.",
        ),
        Some(Ok(policy)) => with_action(
            check(
                "fork_approval",
                Bad,
                "PR de fork roda sem aprovação de todos",
                format!(
                    "A política atual é {}; o NetMonitor exige {REQUIRED_FORK_APPROVAL}.",
                    policy.approval_policy
                ),
            ),
            RunnerCheckActionKind::ForkApproval,
            "Exigir aprovação",
            None,
        ),
        Some(Err(message)) => check(
            "fork_approval",
            Bad,
            "Não deu para ler a política de PR de fork",
            message.clone(),
        ),
        None => check(
            "fork_approval",
            Bad,
            "Política de PR de fork não conferida",
            "Confira de novo.",
        ),
    });
    if wanted.tool_cache {
        out.push(check(
            "tool_cache_public",
            Bad,
            "Cache entre jobs recusado",
            "Em repositório público um job não pode deixar nada para o próximo: desligue o cache.",
        ));
    }
    Some(true)
}

fn webhook_checks(facts: &Facts, wanted: &Wanted, out: &mut Vec<RunnerReadinessCheck>) {
    if wanted.scaling_mode != SCALING_ON_DEMAND {
        return;
    }
    let Some(connection) = &facts.connection else {
        return;
    };
    if connection.webhook_active {
        out.push(check(
            "webhook_workflow_job",
            Good,
            "Webhook workflow_job ativo",
            "A central já recebeu eventos workflow_job deste GitHub App para escalar sob demanda.",
        ));
    } else {
        out.push(with_action(
            check(
                "webhook_workflow_job",
                Warn,
                "Nenhum evento workflow_job recebido ainda",
                "Para escalar sob demanda automaticamente, confirme que o evento Workflow job \
                 está marcado em Permissions & events do GitHub App (não bloqueia a criação para \
                 permitir o primeiro disparo).",
            ),
            RunnerCheckActionKind::OpenUrl,
            "Abrir eventos do GitHub App",
            Some(connection.permissions_url.clone()),
        ));
    }
}

/// O checklist e se dá para criar. Criar exige nenhum `error`, bloqueia
/// sempre repositório público em `Native`, e exige o termo aceito em
/// repositório público no modo `Docker`.
#[must_use]
pub fn assemble(facts: &Facts, wanted: &Wanted) -> RunnerReadinessView {
    let mut checks = Vec::new();
    agent_checks(facts, wanted, &mut checks);
    host_checks(facts, wanted, &mut checks);
    let repository_public = if connection_checks(facts, &mut checks) {
        repository_checks(facts, wanted, &mut checks)
    } else {
        None
    };
    webhook_checks(facts, wanted, &mut checks);
    let no_errors = checks.iter().all(|item| item.status != Bad);
    let known = repository_public.is_some();
    let public = repository_public.unwrap_or(false);
    let blocked_public_native = wanted.runtime == RunnerRuntime::Native && public;
    let host_ok = facts.host.as_ref().and_then(|res| res.as_ref().ok());
    let tools = host_ok.map_or_else(Vec::new, |host| host.tools.clone());
    let is_elevated = host_ok.and_then(|host| host.is_elevated);
    let webhook_active = facts
        .connection
        .as_ref()
        .is_some_and(|conn| conn.webhook_active);
    let webhook_settings_url = facts
        .connection
        .as_ref()
        .map(|conn| conn.permissions_url.clone());

    RunnerReadinessView {
        can_create: no_errors
            && known
            && !blocked_public_native
            && (!public || wanted.acknowledge_public),
        repository_public: public,
        runtime: wanted.runtime.as_str().to_string(),
        host_os: resolved_host_os(facts),
        tools,
        is_elevated,
        webhook_active,
        webhook_settings_url,
        checks,
    }
}

// ── Coleta ───────────────────────────────────────────────────────────────

fn allow_line_for(
    allowed: impl Iterator<Item = Permission>,
    local: bool,
    permission: Permission,
) -> String {
    let mut names: Vec<String> = allowed
        .filter(|item| *item != permission)
        .map(|item| item.to_string())
        .collect();
    names.push(permission.to_string());
    let variable = if local {
        "LOCAL_AGENT_ALLOW"
    } else {
        "AGENT_ALLOW"
    };
    format!("{variable}={}", names.join(","))
}

async fn agent_facts(ctx: &AppContext, agent_id: i64) -> Option<AgentFacts> {
    let probe = super::pools::find_agent(&ctx.db, agent_id).await.ok()?;
    let local = identity::is_local(&probe);
    let info = identity::host_info(&probe);
    let session = AgentHub::from_context(ctx)
        .ok()
        .and_then(|hub| hub.get(agent_id));
    Some(match session {
        Some(session) => {
            let os = Some(session.hello.os.trim().to_ascii_lowercase())
                .filter(|v| !v.is_empty())
                .or_else(|| {
                    info.os
                        .map(|v| v.trim().to_ascii_lowercase())
                        .filter(|v| !v.is_empty())
                });
            AgentFacts {
                name: probe.name,
                online: true,
                os,
                allows_runner: session.allows(Permission::Runner),
                allows_runner_native: session.allows(Permission::RunnerNative),
                local,
                allow_line: allow_line_for(
                    Permission::ALL
                        .into_iter()
                        .filter(|permission| session.allows(*permission)),
                    local,
                    Permission::Runner,
                ),
                allow_native_line: allow_line_for(
                    Permission::ALL
                        .into_iter()
                        .filter(|permission| session.allows(*permission)),
                    local,
                    Permission::RunnerNative,
                ),
                version: probe.version,
            }
        }
        None => AgentFacts {
            name: probe.name,
            online: false,
            os: info
                .os
                .map(|v| v.trim().to_ascii_lowercase())
                .filter(|v| !v.is_empty()),
            allows_runner: false,
            allows_runner_native: false,
            local,
            allow_line: allow_line_for(std::iter::empty(), local, Permission::Runner),
            allow_native_line: allow_line_for(std::iter::empty(), local, Permission::RunnerNative),
            version: probe.version,
        },
    })
}

pub(crate) async fn host_facts_for_image(
    ctx: &AppContext,
    agent_id: i64,
    image: &str,
) -> Result<RunnerReadiness, String> {
    let host = hosts::resolve(ctx, HostKey::agent(agent_id)).map_err(|error| error.to_string())?;
    host.runners
        .runner_readiness(image)
        .await
        .map_err(|error| error.to_string())
}

pub(crate) async fn native_host_facts(
    ctx: &AppContext,
    agent_id: i64,
) -> Result<RunnerReadiness, String> {
    let host = hosts::resolve(ctx, HostKey::agent(agent_id)).map_err(|error| error.to_string())?;
    let readiness = host
        .native_runners
        .native_runner_readiness()
        .await
        .map_err(|error| error.to_string())?;
    runner_hosts::cache_native_tools(ctx, agent_id, &readiness.tools);
    Ok(readiness)
}

async fn host_facts(ctx: &AppContext, agent_id: i64) -> Result<RunnerReadiness, String> {
    host_facts_for_image(ctx, agent_id, &default_runner_image()).await
}

fn connection_facts(row: &deploy_github_connections::Model) -> ConnectionFacts {
    ConnectionFacts {
        id: row.id,
        installed: row.installation_id.is_some(),
        can_manage_runners: row.can_manage_runners,
        permissions_url: DeployGithubConnectionView::from(row).permissions_url,
        webhook_active: row.last_workflow_job_at.is_some(),
    }
}

async fn github_facts(
    row: &deploy_github_connections::Model,
    repository: &str,
) -> (
    Option<Result<Visibility, String>>,
    Option<Result<ForkApproval, String>>,
) {
    let client = match access::runners_client(row, repository).await {
        Ok(client) => client,
        Err(error) => return (Some(Err(error.to_string())), None),
    };
    match gh::visibility(&client, repository).await {
        Ok(visibility) if visibility.private => (Some(Ok(visibility)), None),
        Ok(visibility) => {
            let fork = gh::fork_approval(&client, repository)
                .await
                .map_err(|error| error.to_string());
            (Some(Ok(visibility)), Some(fork))
        }
        Err(error) => (Some(Err(error.to_string())), None),
    }
}

/// Junta os fatos. Nunca falha: o que não deu para conferir vira item do
/// checklist.
pub async fn gather(
    ctx: &AppContext,
    agent_id: i64,
    connection_id: i64,
    repository: &str,
    runtime: RunnerRuntime,
) -> Facts {
    let agent = agent_facts(ctx, agent_id).await;
    let host_limits = runner_hosts::find(&ctx.db, agent_id)
        .await
        .unwrap_or_default();
    let host = match (&agent, runtime) {
        (Some(agent), RunnerRuntime::Native) if agent.online && agent.allows_runner_native => {
            Some(native_host_facts(ctx, agent_id).await)
        }
        (Some(agent), RunnerRuntime::Docker) if agent.online && agent.allows_runner => {
            Some(host_facts(ctx, agent_id).await)
        }
        _ => None,
    };
    let row = connections::find(&ctx.db, connection_id).await.ok();
    let connection = row.as_ref().map(connection_facts);
    let (repository, fork) = match (&row, &connection) {
        (Some(row), Some(facts)) if facts.installed && facts.can_manage_runners => {
            github_facts(row, repository).await
        }
        _ => (None, None),
    };
    Facts {
        agent,
        host,
        host_limits,
        connection,
        repository,
        fork,
    }
}

/// A conferência de um pedido já validado.
pub async fn evaluate(
    ctx: &AppContext,
    draft: &Draft,
    acknowledge_public: bool,
) -> RunnerReadinessView {
    let facts = gather(
        ctx,
        draft.agent_id,
        draft.connection_id,
        &draft.repository,
        draft.runtime,
    )
    .await;
    assemble(&facts, &Wanted::of(draft, acknowledge_public))
}

/// A conferência vinda do assistente (não exige nome preenchido).
///
/// # Errors
///
/// `Validation` com escopo, repositório, quantidade, limites, runtime ou modo
/// de escala inválidos.
pub async fn evaluate_input(
    ctx: &AppContext,
    input: &RunnerPoolInput,
) -> AppResult<RunnerReadinessView> {
    let host_os = if input.runtime.is_none() {
        agent_os(ctx, input.agent_id).await
    } else {
        None
    };
    let wanted = Wanted::from_input_for_os(input, host_os.as_deref())?;
    let facts = gather(
        ctx,
        input.agent_id,
        input.connection_id,
        &wanted.repository,
        wanted.runtime,
    )
    .await;
    Ok(assemble(&facts, &wanted))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent() -> AgentFacts {
        AgentFacts {
            name: "central".into(),
            online: true,
            os: Some("linux".into()),
            allows_runner: true,
            allows_runner_native: false,
            local: false,
            allow_line: "AGENT_ALLOW=read,runner".into(),
            allow_native_line: "AGENT_ALLOW=read,runner_native".into(),
            version: Some("v1.0.23".into()),
        }
    }

    fn windows_agent() -> AgentFacts {
        AgentFacts {
            name: "win-build-01".into(),
            online: true,
            os: Some("windows".into()),
            allows_runner: false,
            allows_runner_native: true,
            local: false,
            allow_line: "AGENT_ALLOW=read,runner".into(),
            allow_native_line: "AGENT_ALLOW=read,runner_native".into(),
            version: Some("v1.0.30".into()),
        }
    }

    fn host() -> RunnerReadiness {
        RunnerReadiness {
            docker_available: true,
            arch: "x86_64".into(),
            supported_arch: true,
            image_allowed: true,
            image_present: true,
            allowed_images: vec!["ghcr.io/actions/actions-runner".into()],
            max_runners: agent_protocol::docker::ci_runners::MAX_RUNNERS_PER_HOST,
            running: 0,
            os: "linux".into(),
            runtime: RunnerRuntime::Docker,
            ..Default::default()
        }
    }

    fn windows_host() -> RunnerReadiness {
        RunnerReadiness {
            docker_available: false,
            arch: "x86_64".into(),
            supported_arch: true,
            image_allowed: false,
            image_present: false,
            allowed_images: Vec::new(),
            max_runners: 4,
            running: 0,
            host_cpus: Some(8),
            host_memory_bytes: Some(16 * 1024 * 1024 * 1024),
            disk_free_bytes: Some(80 * 1024 * 1024 * 1024),
            os: "windows".into(),
            runtime: RunnerRuntime::Native,
            tools: vec![
                RunnerToolStatus {
                    name: "git".into(),
                    available: true,
                    version: Some("2.47.1".into()),
                    path: Some("C:\\Program Files\\Git\\cmd\\git.exe".into()),
                },
                RunnerToolStatus {
                    name: "flutter".into(),
                    available: true,
                    version: Some("3.27.0".into()),
                    path: Some("C:\\flutter\\bin\\flutter.bat".into()),
                },
                RunnerToolStatus {
                    name: "vs_build_tools".into(),
                    available: true,
                    version: Some("17.12".into()),
                    path: None,
                },
                RunnerToolStatus {
                    name: "cmake".into(),
                    available: true,
                    version: Some("3.30.0".into()),
                    path: None,
                },
            ],
            is_elevated: Some(false),
            runner_binary_ready: true,
            runner_binary_version: Some("2.338.2".into()),
            ..Default::default()
        }
    }

    fn connection() -> ConnectionFacts {
        ConnectionFacts {
            id: 3,
            installed: true,
            can_manage_runners: true,
            permissions_url: "https://github.com/settings/apps/x/permissions".into(),
            webhook_active: false,
        }
    }

    fn facts(private: bool, policy: &str) -> Facts {
        Facts {
            agent: Some(agent()),
            host: Some(Ok(host())),
            host_limits: HostLimits::default(),
            connection: Some(connection()),
            repository: Some(Ok(Visibility { private })),
            fork: (!private).then(|| {
                Ok(ForkApproval {
                    approval_policy: policy.into(),
                })
            }),
        }
    }

    fn wanted() -> Wanted {
        Wanted {
            repository: "maxupunk/monitor-de-rede".into(),
            desired_runners: 1,
            limits: RunnerLimits::default(),
            tool_cache: false,
            acknowledge_public: false,
            runtime: RunnerRuntime::Docker,
            scaling_mode: "fixed".into(),
        }
    }

    fn native_wanted() -> Wanted {
        Wanted {
            repository: "maxupunk/monitor-de-rede".into(),
            desired_runners: 1,
            limits: RunnerLimits::default(),
            tool_cache: true,
            acknowledge_public: false,
            runtime: RunnerRuntime::Native,
            scaling_mode: SCALING_ON_DEMAND.into(),
        }
    }

    fn status_of(view: &RunnerReadinessView, key: &str) -> Vec<RunnerCheckStatus> {
        view.checks
            .iter()
            .filter(|item| item.key == key)
            .map(|item| item.status)
            .collect()
    }

    #[test]
    fn repositorio_privado_pronto_cria() {
        let view = assemble(&facts(true, ""), &wanted());
        assert!(view.can_create, "{view:?}");
        assert!(!view.repository_public);
        assert!(status_of(&view, "repository_public").is_empty());
    }

    #[test]
    fn repositorio_publico_exige_termo_e_politica_estrita() {
        let strict = facts(false, REQUIRED_FORK_APPROVAL);
        let view = assemble(&strict, &wanted());
        assert!(view.repository_public);
        assert!(!view.can_create, "sem o termo não cria");
        let mut acked = wanted();
        acked.acknowledge_public = true;
        assert!(assemble(&strict, &acked).can_create);

        let loose = assemble(&facts(false, "first_time_contributors"), &acked);
        assert!(!loose.can_create);
        let fork = loose
            .checks
            .iter()
            .find(|item| item.key == "fork_approval")
            .expect("conferência");
        assert_eq!(fork.status, RunnerCheckStatus::Error);
        assert_eq!(
            fork.action.as_ref().map(|action| action.kind),
            Some(RunnerCheckActionKind::ForkApproval)
        );
    }

    #[test]
    fn cache_recusado_em_repositorio_publico() {
        let mut cache = wanted();
        cache.tool_cache = true;
        cache.acknowledge_public = true;
        let view = assemble(&facts(false, REQUIRED_FORK_APPROVAL), &cache);
        assert!(!view.can_create);
        assert_eq!(
            status_of(&view, "tool_cache_public"),
            vec![RunnerCheckStatus::Error]
        );
        assert!(
            assemble(&facts(true, ""), &cache).can_create,
            "privado aceita cache"
        );
    }

    #[test]
    fn agente_sem_permissao_mostra_a_linha_para_copiar() {
        let mut without = facts(true, "");
        without.agent = Some(AgentFacts {
            allows_runner: false,
            ..agent()
        });
        without.host = None;
        let view = assemble(&without, &wanted());
        assert!(!view.can_create);
        let item = view
            .checks
            .iter()
            .find(|item| item.key == "agent_permission")
            .expect("conferência");
        assert_eq!(item.status, RunnerCheckStatus::Error);
        let action = item.action.as_ref().expect("ação");
        assert_eq!(action.kind, RunnerCheckActionKind::Copy);
        assert_eq!(action.value.as_deref(), Some("AGENT_ALLOW=read,runner"));
    }

    #[test]
    fn conexao_sem_administration_pede_permissao_e_conferir() {
        let mut no_admin = facts(true, "");
        no_admin.connection = Some(ConnectionFacts {
            can_manage_runners: false,
            ..connection()
        });
        no_admin.repository = None;
        let view = assemble(&no_admin, &wanted());
        assert!(!view.can_create);
        let kinds: Vec<_> = view
            .checks
            .iter()
            .filter(|item| item.key == "connection_permission")
            .filter_map(|item| item.action.as_ref().map(|action| action.kind))
            .collect();
        assert_eq!(
            kinds,
            vec![
                RunnerCheckActionKind::OpenUrl,
                RunnerCheckActionKind::RefreshConnection
            ]
        );
    }

    #[test]
    fn capacidade_e_agente_offline() {
        let mut many = wanted();
        many.desired_runners = 3;
        let view = assemble(&facts(true, ""), &many);
        assert_eq!(status_of(&view, "capacity"), vec![RunnerCheckStatus::Error]);
        let cap = view
            .checks
            .iter()
            .find(|item| item.key == "capacity")
            .expect("capacity");
        assert!(cap.detail.contains("Limites por servidor"));

        // Recursos acima do teto do servidor viram erro.
        let mut capped = facts(true, "");
        capped.host_limits = HostLimits {
            max_runners: 4,
            limits: RunnerLimits {
                cpus: Some(2.0),
                memory: Some("4g".into()),
            },
        };
        let mut heavy = wanted();
        heavy.limits.cpus = Some(4.0);
        let heavy_view = assemble(&capped, &heavy);
        assert_eq!(
            status_of(&heavy_view, "capacity"),
            vec![RunnerCheckStatus::Error]
        );

        // Agente antigo/limitado abaixo do limite configurado gera aviso.
        let mut older_agent = facts(true, "");
        older_agent.host_limits.max_runners = 6;
        older_agent.host = Some(Ok(RunnerReadiness {
            max_runners: 2,
            ..host()
        }));
        let warn_view = assemble(&older_agent, &wanted());
        assert!(warn_view.can_create);
        assert_eq!(
            status_of(&warn_view, "agent_limit"),
            vec![RunnerCheckStatus::Warning]
        );

        let mut offline = facts(true, "");
        offline.agent = Some(AgentFacts {
            online: false,
            ..agent()
        });
        offline.host = None;
        let view = assemble(&offline, &wanted());
        assert!(!view.can_create);
        assert_eq!(
            status_of(&view, "agent_online"),
            vec![RunnerCheckStatus::Error]
        );
    }

    #[test]
    fn linha_do_agent_allow_acrescenta_runner_uma_vez() {
        assert_eq!(
            allow_line_for(
                [Permission::Read, Permission::Runner].into_iter(),
                false,
                Permission::Runner
            ),
            "AGENT_ALLOW=read,runner"
        );
        assert_eq!(
            allow_line_for(std::iter::empty(), false, Permission::Runner),
            "AGENT_ALLOW=runner"
        );
        assert_eq!(
            allow_line_for([Permission::Read].into_iter(), true, Permission::Runner),
            "LOCAL_AGENT_ALLOW=read,runner"
        );
        assert_eq!(
            allow_line_for(
                [Permission::Read].into_iter(),
                false,
                Permission::RunnerNative
            ),
            "AGENT_ALLOW=read,runner_native"
        );
    }

    #[test]
    fn nativo_windows_privado_pronto_cria_sem_docker_e_avisa_webhook_e_elevacao() {
        let mut win_facts = Facts {
            agent: Some(windows_agent()),
            host: Some(Ok(RunnerReadiness {
                is_elevated: Some(true),
                runner_binary_ready: false,
                host_memory_bytes: Some(4 * 1024 * 1024 * 1024),
                disk_free_bytes: Some(10 * 1024 * 1024 * 1024),
                ..windows_host()
            })),
            host_limits: HostLimits::default(),
            connection: Some(connection()),
            repository: Some(Ok(Visibility { private: true })),
            fork: None,
        };
        let view = assemble(&win_facts, &native_wanted());
        assert!(view.can_create, "{view:?}");
        assert_eq!(view.runtime, "native");
        assert_eq!(view.host_os.as_deref(), Some("windows"));
        assert_eq!(view.is_elevated, Some(true));
        assert!(!view.webhook_active);
        assert_eq!(
            view.webhook_settings_url.as_deref(),
            Some("https://github.com/settings/apps/x/permissions")
        );
        assert_eq!(view.tools.len(), 4);
        assert_eq!(
            status_of(&view, "is_elevated"),
            vec![RunnerCheckStatus::Warning]
        );
        assert_eq!(
            status_of(&view, "runner_binary"),
            vec![RunnerCheckStatus::Warning]
        );
        assert_eq!(
            status_of(&view, "host_memory"),
            vec![RunnerCheckStatus::Warning]
        );
        assert_eq!(
            status_of(&view, "host_disk"),
            vec![RunnerCheckStatus::Warning]
        );
        assert_eq!(status_of(&view, "tool_cache"), vec![RunnerCheckStatus::Ok]);
        let wh = view
            .checks
            .iter()
            .find(|c| c.key == "webhook_workflow_job")
            .expect("webhook");
        assert_eq!(wh.status, RunnerCheckStatus::Warning);
        assert_eq!(
            wh.action.as_ref().map(|a| a.kind),
            Some(RunnerCheckActionKind::OpenUrl)
        );
        assert!(
            status_of(&view, "docker").is_empty(),
            "nativo não exige Docker"
        );

        // Quando webhook já recebeu eventos, fica Ok.
        win_facts.connection.as_mut().unwrap().webhook_active = true;
        let active_view = assemble(&win_facts, &native_wanted());
        assert!(active_view.webhook_active);
        assert_eq!(
            status_of(&active_view, "webhook_workflow_job"),
            vec![RunnerCheckStatus::Ok]
        );
    }

    #[test]
    fn nativo_windows_bloqueia_publico_git_ausente_permissao_e_linux() {
        // Repositório público bloqueado SEMPRE, mesmo com acknowledge_public = true.
        let public_facts = Facts {
            agent: Some(windows_agent()),
            host: Some(Ok(windows_host())),
            host_limits: HostLimits::default(),
            connection: Some(connection()),
            repository: Some(Ok(Visibility { private: false })),
            fork: Some(Ok(ForkApproval {
                approval_policy: REQUIRED_FORK_APPROVAL.into(),
            })),
        };
        let mut acked = native_wanted();
        acked.acknowledge_public = true;
        let view = assemble(&public_facts, &acked);
        assert!(view.repository_public);
        assert!(!view.can_create, "nativo nunca libera repositório público");
        assert_eq!(
            status_of(&view, "repository_public"),
            vec![RunnerCheckStatus::Error]
        );

        // Git ausente bloqueia criação.
        let mut no_git = Facts {
            agent: Some(windows_agent()),
            host: Some(Ok(RunnerReadiness {
                tools: vec![RunnerToolStatus {
                    name: "git".into(),
                    available: false,
                    version: None,
                    path: None,
                }],
                ..windows_host()
            })),
            host_limits: HostLimits::default(),
            connection: Some(connection()),
            repository: Some(Ok(Visibility { private: true })),
            fork: None,
        };
        let no_git_view = assemble(&no_git, &native_wanted());
        assert!(!no_git_view.can_create);
        assert_eq!(
            status_of(&no_git_view, "tools_git"),
            vec![RunnerCheckStatus::Error]
        );

        // Falta runner_native mostra Copy com runner_native.
        no_git.agent = Some(AgentFacts {
            allows_runner_native: false,
            ..windows_agent()
        });
        no_git.host = None;
        let no_perm = assemble(&no_git, &native_wanted());
        assert!(!no_perm.can_create);
        let perm = no_perm
            .checks
            .iter()
            .find(|c| c.key == "agent_permission")
            .expect("perm");
        assert_eq!(perm.status, RunnerCheckStatus::Error);
        assert_eq!(
            perm.action.as_ref().and_then(|a| a.value.as_deref()),
            Some("AGENT_ALLOW=read,runner_native")
        );

        // Agente Linux no modo nativo é recusado.
        let linux_native = Facts {
            agent: Some(agent()),
            host: None,
            host_limits: HostLimits::default(),
            connection: Some(connection()),
            repository: Some(Ok(Visibility { private: true })),
            fork: None,
        };
        let linux_view = assemble(&linux_native, &native_wanted());
        assert!(!linux_view.can_create);
        assert_eq!(
            status_of(&linux_view, "host_os"),
            vec![RunnerCheckStatus::Error]
        );

        // Arquitetura não suportada (ex.: ARM64) bloqueia criação nativa.
        let arm_native = Facts {
            agent: Some(windows_agent()),
            host: Some(Ok(RunnerReadiness {
                arch: "aarch64".into(),
                supported_arch: false,
                ..windows_host()
            })),
            host_limits: HostLimits::default(),
            connection: Some(connection()),
            repository: Some(Ok(Visibility { private: true })),
            fork: None,
        };
        let arm_view = assemble(&arm_native, &native_wanted());
        assert!(!arm_view.can_create);
        assert_eq!(status_of(&arm_view, "arch"), vec![RunnerCheckStatus::Error]);
    }
}
