//! A conferência antes de criar um pool de runners (ADR 029).
//!
//! Duas metades: [`gather`] junta os fatos (o agente pelo canal, o GitHub
//! pelo app) e [`assemble`] decide, **pura**, o checklist que a tela mostra
//! e se dá para criar. A criação repete a mesma conferência
//! ([`super::pools`]) — o que a tela mostrou é o que o servidor exige.

use loco_rs::app::AppContext;

use agent_protocol::{
    docker::ci_runners::{default_runner_image, parse_memory, RunnerLimits, RunnerReadiness},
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
    pools::{validate_desired, validate_limits, validate_repository, Draft},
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

/// O agente, como a central o vê agora.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentFacts {
    pub name: String,
    pub online: bool,
    pub allows_runner: bool,
    /// O agente local da central (serviço `netmonitor-agent` do compose),
    /// cuja política vem de `LOCAL_AGENT_ALLOW` no `.env` da central.
    pub local: bool,
    /// A linha do `AGENT_ALLOW` (ou `LOCAL_AGENT_ALLOW`) com `runner`
    /// acrescentado, para copiar.
    pub allow_line: String,
    pub version: Option<String>,
}

/// A conexão com o GitHub.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionFacts {
    pub id: i64,
    pub installed: bool,
    pub can_manage_runners: bool,
    pub permissions_url: String,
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
        }
    }

    /// Valida o que a conferência precisa, sem exigir que o nome do pool já
    /// esteja preenchido.
    ///
    /// # Errors
    ///
    /// `Validation` com escopo, repositório, quantidade ou limites inválidos.
    pub fn from_input(input: &RunnerPoolInput) -> AppResult<Self> {
        if input.scope != SCOPE_REPOSITORY {
            return Err(AppError::validation(
                "Por enquanto só runners de repositório",
            ));
        }
        Ok(Self {
            repository: validate_repository(input.repository.as_deref())?,
            desired_runners: validate_desired(input.desired_runners)?,
            limits: validate_limits(input.cpus, input.memory.as_deref())?,
            tool_cache: input.tool_cache,
            acknowledge_public: input.acknowledge_public,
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

fn agent_checks(facts: &Facts, out: &mut Vec<RunnerReadinessCheck>) {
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

fn host_checks(facts: &Facts, wanted: &Wanted, out: &mut Vec<RunnerReadinessCheck>) {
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
        return Some(false);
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

/// O checklist e se dá para criar. Criar exige nenhum `error` e, em
/// repositório público, o termo aceito.
#[must_use]
pub fn assemble(facts: &Facts, wanted: &Wanted) -> RunnerReadinessView {
    let mut checks = Vec::new();
    agent_checks(facts, &mut checks);
    host_checks(facts, wanted, &mut checks);
    let repository_public = if connection_checks(facts, &mut checks) {
        repository_checks(facts, wanted, &mut checks)
    } else {
        None
    };
    let no_errors = checks.iter().all(|item| item.status != Bad);
    let known = repository_public.is_some();
    let public = repository_public.unwrap_or(false);
    RunnerReadinessView {
        can_create: no_errors && known && (!public || wanted.acknowledge_public),
        repository_public: public,
        checks,
    }
}

// ── Coleta ───────────────────────────────────────────────────────────────

fn allow_line(allowed: impl Iterator<Item = Permission>, local: bool) -> String {
    let mut names: Vec<String> = allowed
        .filter(|permission| *permission != Permission::Runner)
        .map(|permission| permission.to_string())
        .collect();
    names.push(Permission::Runner.to_string());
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
    let session = AgentHub::from_context(ctx)
        .ok()
        .and_then(|hub| hub.get(agent_id));
    Some(match session {
        Some(session) => AgentFacts {
            name: probe.name,
            online: true,
            allows_runner: session.allows(Permission::Runner),
            local,
            allow_line: allow_line(
                Permission::ALL
                    .into_iter()
                    .filter(|permission| session.allows(*permission)),
                local,
            ),
            version: probe.version,
        },
        None => AgentFacts {
            name: probe.name,
            online: false,
            allows_runner: false,
            local,
            allow_line: allow_line(std::iter::empty(), local),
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

async fn host_facts(ctx: &AppContext, agent_id: i64) -> Result<RunnerReadiness, String> {
    host_facts_for_image(ctx, agent_id, &default_runner_image()).await
}

fn connection_facts(row: &deploy_github_connections::Model) -> ConnectionFacts {
    ConnectionFacts {
        id: row.id,
        installed: row.installation_id.is_some(),
        can_manage_runners: row.can_manage_runners,
        permissions_url: DeployGithubConnectionView::from(row).permissions_url,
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
) -> Facts {
    let agent = agent_facts(ctx, agent_id).await;
    let host_limits = runner_hosts::find(&ctx.db, agent_id)
        .await
        .unwrap_or_default();
    let host = match &agent {
        Some(agent) if agent.online && agent.allows_runner => Some(host_facts(ctx, agent_id).await),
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
    let facts = gather(ctx, draft.agent_id, draft.connection_id, &draft.repository).await;
    assemble(&facts, &Wanted::of(draft, acknowledge_public))
}

/// A conferência vinda do assistente (não exige nome preenchido).
///
/// # Errors
///
/// `Validation` com escopo, repositório, quantidade ou limites inválidos.
pub async fn evaluate_input(
    ctx: &AppContext,
    input: &RunnerPoolInput,
) -> AppResult<RunnerReadinessView> {
    let wanted = Wanted::from_input(input)?;
    let facts = gather(ctx, input.agent_id, input.connection_id, &wanted.repository).await;
    Ok(assemble(&facts, &wanted))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent() -> AgentFacts {
        AgentFacts {
            name: "central".into(),
            online: true,
            allows_runner: true,
            local: false,
            allow_line: "AGENT_ALLOW=read,runner".into(),
            version: Some("v1.0.23".into()),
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
            ..Default::default()
        }
    }

    fn connection() -> ConnectionFacts {
        ConnectionFacts {
            id: 3,
            installed: true,
            can_manage_runners: true,
            permissions_url: "https://github.com/settings/apps/x/permissions".into(),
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
            allow_line([Permission::Read, Permission::Runner].into_iter(), false),
            "AGENT_ALLOW=read,runner"
        );
        assert_eq!(allow_line(std::iter::empty(), false), "AGENT_ALLOW=runner");
        assert_eq!(
            allow_line([Permission::Read].into_iter(), true),
            "LOCAL_AGENT_ALLOW=read,runner"
        );
    }
}
