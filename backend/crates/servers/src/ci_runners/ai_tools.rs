//! Ferramentas de diagnóstico e configuração dos runners do GitHub para a IA
//! e o servidor MCP (ADR 024 / ADR 029).
//!
//! * [`CiRunnerStatus`] (`get_ci_runners`, `deploys:read`) — lista pools,
//!   limites por servidor, versão da central, teto local ao vivo dos agentes
//!   e achados de diagnóstico acionáveis ([`super::diagnosis`]).
//! * [`CiRunnerAction`] (`ci_runner_action`, `deploys:write`, admin-only) —
//!   ajusta limites por servidor, edita ou retoma pools e pede parada de
//!   runners, sempre auditado e publicando no SSE.

use std::collections::{HashMap, HashSet};

use async_trait::async_trait;
use loco_rs::prelude::AppContext;
use sea_orm::EntityTrait;
use serde_json::{json, Value};

use agent_protocol::{
    docker::ci_runners::{default_runner_image, RunnerLimits, RunnerReadiness},
    policy::Permission,
};
use netmonitor_core::{
    agents::{hub::AgentHub, identity},
    ai::{
        access::require_area_admin,
        args::ToolArgs,
        risk::RiskAssessment,
        tools::{audit, via_label, AiToolHandler, McpExposure, ToolGroup, ToolKind, ToolOutput},
    },
    areas::Area,
    audit::{AuditAction, AuditEntryInput, ResourceType},
    build::app_version,
    models::{ci_runner_pools, probes},
    shared::errors::AppResult,
};

use super::{
    diagnosis::{self, HostFacts, PoolFacts},
    events, hosts, pools, readiness,
};
use crate::{
    deploys::ai_tools::actor_name,
    dtos::ci_runners::{RunnerHostInput, RunnerPoolPatch},
    views::ci_runners::RunnerPoolView,
};

const SCREEN_HINT: &str = "Servidores → Runners do GitHub: card Limites por servidor no topo \
    (botão Ajustar), cada pool com Quantidade, Pausar/Retomar; também em Configurações → Servidores";

fn opt_bool(args: &ToolArgs, key: &str) -> Option<bool> {
    match args.raw(key)? {
        Value::Bool(value) => Some(*value),
        Value::String(text) => match text.trim().to_ascii_lowercase().as_str() {
            "true" | "1" => Some(true),
            "false" | "0" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

fn opt_float(args: &ToolArgs, key: &str) -> Option<f64> {
    match args.raw(key)? {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().replace(',', ".").parse::<f64>().ok(),
        _ => None,
    }
}

fn readiness_json(readiness: &RunnerReadiness) -> Value {
    json!({
        "runtime": readiness.runtime,
        "os": readiness.os,
        "maxRunners": readiness.max_runners,
        "running": readiness.running,
        "cpus": readiness.limits.cpus,
        "memory": readiness.limits.memory,
        "imageAllowed": readiness.image_allowed,
        "dockerAvailable": readiness.docker_available,
        "tools": readiness.tools,
        "isElevated": readiness.is_elevated,
        "runnerBinaryReady": readiness.runner_binary_ready,
        "runnerBinaryVersion": readiness.runner_binary_version,
        "warnings": readiness.warnings,
    })
}

fn pool_summary_json(pool: &RunnerPoolView) -> Value {
    json!({
        "id": pool.id,
        "name": pool.name,
        "agentId": pool.agent_id,
        "repository": pool.repository,
        "runtime": pool.runtime,
        "scalingMode": pool.scaling_mode,
        "queuedJobs": pool.queued_jobs,
        "hostOs": pool.host_os,
        "fullLabels": pool.full_labels,
        "status": pool.status,
        "enabled": pool.enabled,
        "desiredRunners": pool.desired_runners,
        "cpus": pool.cpus,
        "memory": pool.memory,
        "lastError": pool.last_error,
        "counts": pool.counts,
        "runners": pool.runners.iter().map(|runner| json!({
            "id": runner.id,
            "name": runner.name,
            "status": runner.status,
            "job": runner.job_name,
        })).collect::<Vec<_>>(),
    })
}

/// Consulta pools, limites por servidor e diagnóstico de runners do GitHub.
pub struct CiRunnerStatus;

#[async_trait]
impl AiToolHandler for CiRunnerStatus {
    fn area(&self) -> Area {
        Area::Servers
    }

    fn name(&self) -> &'static str {
        "get_ci_runners"
    }

    fn mcp_exposure(&self) -> McpExposure {
        McpExposure::DeploysRead
    }

    fn group(&self) -> ToolGroup {
        ToolGroup::Docker
    }

    fn description(&self) -> &'static str {
        "Runners do GitHub Actions: lista pools, limites por servidor, versão da central e diagnóstico de por que runners não sobem (teto do agente local/remoto, limite da central, pool em erro, permissão ou versão)."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "agentId": { "type": "integer", "description": "Filtrar por servidor/agente (opcional)" },
                "poolId": { "type": "integer", "description": "Filtrar por pool específico (opcional)" },
                "live": { "type": "boolean", "description": "Consultar prontidão ao vivo nos agentes conectados (padrão true)" }
            }
        })
    }

    async fn execute(&self, ctx: &AppContext, args: &ToolArgs) -> AppResult<ToolOutput> {
        let agent_filter = args.integer("agentId");
        let pool_filter = args.integer("poolId");
        let live = opt_bool(args, "live").unwrap_or(true);

        let all_pools = pools::views(ctx).await?;
        let all_hosts = hosts::views(ctx).await?;
        let probes_by_id: HashMap<i64, probes::Model> = identity::list(&ctx.db)
            .await?
            .into_iter()
            .map(|probe| (probe.id, probe))
            .collect();
        let pool_rows = ci_runner_pools::Entity::find().all(&ctx.db).await?;
        let image_by_agent: HashMap<i64, String> = pool_rows
            .iter()
            .map(|row| (row.probe_id, row.image.clone()))
            .collect();

        let filtered_pools: Vec<RunnerPoolView> = all_pools
            .into_iter()
            .filter(|pool| pool_filter.is_none_or(|id| pool.id == id))
            .filter(|pool| agent_filter.is_none_or(|id| pool.agent_id == id))
            .collect();
        if let Some(id) = pool_filter {
            if filtered_pools.is_empty() {
                return Ok(ToolOutput::not_found(format!(
                    "Pool de runners #{id} não encontrado"
                )));
            }
        }

        let target_agent_id = agent_filter
            .or_else(|| pool_filter.and_then(|_| filtered_pools.first().map(|pool| pool.agent_id)));
        let filtered_hosts: Vec<_> = all_hosts
            .into_iter()
            .filter(|host| target_agent_id.is_none_or(|id| host.agent_id == id))
            .collect();
        if let Some(id) = agent_filter {
            if filtered_hosts.is_empty() {
                return Ok(ToolOutput::not_found(format!(
                    "Servidor (agente) #{id} não encontrado"
                )));
            }
        }

        let agents_with_pools: HashSet<i64> =
            filtered_pools.iter().map(|pool| pool.agent_id).collect();
        let hub = AgentHub::from_context(ctx).ok();
        let default_image = default_runner_image();

        let mut host_facts = Vec::with_capacity(filtered_hosts.len());
        let mut hosts_json = Vec::with_capacity(filtered_hosts.len());

        for host in &filtered_hosts {
            let probe = probes_by_id.get(&host.agent_id);
            let local = probe.is_some_and(identity::is_local);
            let agent_version = probe.and_then(|item| item.version.clone());
            let refused_protocol = probe.and_then(|item| item.refused_protocol);
            let session = hub.as_ref().and_then(|hub| hub.get(host.agent_id));
            let online = session.is_some() || host.agent_online;
            let allows_runner = session
                .as_ref()
                .is_some_and(|session| session.allows(Permission::Runner));
            let allows_runner_native = session
                .as_ref()
                .is_some_and(|session| session.allows(Permission::RunnerNative));
            let is_windows = pools::is_windows_os(host.os.as_deref());
            let should_probe_native = live && online && is_windows && allows_runner_native;
            let should_probe_docker = live
                && online
                && !is_windows
                && allows_runner
                && (target_agent_id.is_some()
                    || agents_with_pools.contains(&host.agent_id)
                    || allows_runner);

            let live_readiness = if should_probe_native {
                Some(readiness::native_host_facts(ctx, host.agent_id).await)
            } else if should_probe_docker {
                let image = image_by_agent
                    .get(&host.agent_id)
                    .map_or(default_image.as_str(), String::as_str);
                Some(readiness::host_facts_for_image(ctx, host.agent_id, image).await)
            } else {
                None
            };

            let (agent_ceiling, agent_error, live_tools) = match &live_readiness {
                Some(Ok(report)) => (Some(readiness_json(report)), None, report.tools.clone()),
                Some(Err(err)) => (None, Some(err.clone()), host.tools.clone()),
                None => (None, None, host.tools.clone()),
            };

            let mut entry = json!({
                "agentId": host.agent_id,
                "name": host.agent_name,
                "local": local,
                "online": online,
                "os": host.os,
                "supportsDocker": host.supports_docker,
                "supportsNative": host.supports_native,
                "tools": live_tools,
                "agentVersion": agent_version,
                "refusedProtocol": refused_protocol,
                "limits": {
                    "maxRunners": host.max_runners,
                    "cpus": host.cpus,
                    "memory": host.memory,
                },
                "liveRunners": host.live_runners,
                "desiredRunners": host.desired_runners,
            });
            if let Some(ceiling) = agent_ceiling {
                entry["agentCeiling"] = ceiling;
            }
            if let Some(error) = agent_error {
                entry["agentError"] = json!(error);
            }
            hosts_json.push(entry);

            // Só diagnostica hosts relevantes (com pools, filtrados ou com problema de protocolo).
            let relevant = target_agent_id.is_some()
                || agents_with_pools.contains(&host.agent_id)
                || allows_runner
                || allows_runner_native
                || refused_protocol.is_some();
            if relevant {
                host_facts.push(HostFacts {
                    agent_id: host.agent_id,
                    agent_name: host.agent_name.clone(),
                    local,
                    online,
                    os: host.os.clone(),
                    allows_runner,
                    allows_runner_native,
                    refused_protocol,
                    agent_version: probe.and_then(|item| item.version.clone()),
                    limits: hosts::HostLimits {
                        max_runners: u32::try_from(host.max_runners.max(0)).unwrap_or(0),
                        limits: RunnerLimits {
                            cpus: host.cpus,
                            memory: host.memory.clone(),
                        },
                    },
                    live: host.live_runners,
                    desired: host.desired_runners,
                    agent: live_readiness,
                });
            }
        }

        let pool_facts: Vec<PoolFacts> = filtered_pools
            .iter()
            .map(|pool| PoolFacts {
                id: pool.id,
                name: pool.name.clone(),
                agent_id: pool.agent_id,
                status: pool.status.clone(),
                enabled: pool.enabled,
                desired: pool.desired_runners,
                last_error: pool.last_error.clone(),
            })
            .collect();
        let findings = diagnosis::diagnose(&host_facts, &pool_facts);
        let pools_json: Vec<Value> = filtered_pools.iter().map(pool_summary_json).collect();

        Ok(ToolOutput::data(json!({
            "centralVersion": app_version(),
            "hosts": hosts_json,
            "pools": pools_json,
            "findings": findings,
            "screen": SCREEN_HINT,
        })))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    SetHostLimits,
    UpdatePool,
    ResumePool,
    StopRunner,
}

impl Action {
    const NAMES: [&'static str; 4] = [
        "set_host_limits",
        "update_pool",
        "resume_pool",
        "stop_runner",
    ];

    fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "set_host_limits" => Some(Self::SetHostLimits),
            "update_pool" => Some(Self::UpdatePool),
            "resume_pool" => Some(Self::ResumePool),
            "stop_runner" => Some(Self::StopRunner),
            _ => None,
        }
    }
}

/// Ações administrativas sobre limites por servidor e pools de runners.
pub struct CiRunnerAction;

async fn host_label(ctx: &AppContext, agent_id: i64) -> String {
    probes::Entity::find_by_id(agent_id)
        .one(&ctx.db)
        .await
        .ok()
        .flatten()
        .map_or_else(|| format!("servidor #{agent_id}"), |probe| probe.name)
}

async fn pool_label(ctx: &AppContext, pool_id: i64) -> String {
    pools::find(&ctx.db, pool_id)
        .await
        .map_or_else(|_| format!("pool #{pool_id}"), |pool| pool.name)
}

#[async_trait]
impl AiToolHandler for CiRunnerAction {
    fn area(&self) -> Area {
        Area::Servers
    }

    fn name(&self) -> &'static str {
        "ci_runner_action"
    }

    fn mcp_exposure(&self) -> McpExposure {
        McpExposure::DeploysWrite
    }

    fn kind(&self) -> ToolKind {
        ToolKind::Action
    }

    fn admin_only(&self) -> bool {
        true
    }

    fn schedulable(&self) -> bool {
        false
    }

    fn group(&self) -> ToolGroup {
        ToolGroup::Docker
    }

    async fn risk(&self, _ctx: &AppContext, args: &ToolArgs) -> RiskAssessment {
        match args.text("action").as_deref().and_then(Action::parse) {
            Some(Action::StopRunner) => {
                RiskAssessment::high("Interrompe um runner e pode cancelar o job em andamento")
            }
            _ => RiskAssessment::medium("Altera limites ou configuração de runners do GitHub"),
        }
    }

    fn description(&self) -> &'static str {
        "Configura runners do GitHub (admin): 'set_host_limits' (agentId, maxRunners 0-32, cpus?, memory?), 'update_pool' (poolId, desiredRunners?, cpus?, memory?, enabled?, scalingMode?), 'resume_pool' (poolId, limpa erro e retoma) ou 'stop_runner' (poolId, runnerId)."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "action": { "type": "string", "enum": Action::NAMES },
                "agentId": { "type": "integer", "description": "Id do servidor/agente (set_host_limits)" },
                "maxRunners": { "type": "integer", "description": "Limite geral de runners simultâneos no servidor, 0 a 32 (set_host_limits)" },
                "poolId": { "type": "integer", "description": "Id do pool (update_pool, resume_pool, stop_runner)" },
                "runnerId": { "type": "integer", "description": "Id do runner vivo a parar (stop_runner)" },
                "desiredRunners": { "type": "integer", "description": "Quantidade desejada de runners no pool (update_pool)" },
                "cpus": { "type": "number", "description": "vCPUs por runner (set_host_limits, update_pool)" },
                "memory": { "type": "string", "description": "Memória Docker, ex.: 4g, 2048m (set_host_limits, update_pool)" },
                "enabled": { "type": "boolean", "description": "Ativar ou pausar o pool (update_pool)" },
                "scalingMode": { "type": "string", "enum": ["fixed", "on_demand"], "description": "Modo de escala do pool: 'fixed' ou 'on_demand' (update_pool)" }
            },
            "required": ["action"]
        })
    }

    async fn preview(&self, ctx: &AppContext, args: &ToolArgs) -> AppResult<String> {
        let Some(action) = args.text("action").as_deref().and_then(Action::parse) else {
            return Ok("Ação de runner desconhecida".to_string());
        };
        Ok(match action {
            Action::SetHostLimits => {
                let host = match args.integer("agentId") {
                    Some(id) => host_label(ctx, id).await,
                    None => "servidor não informado".to_string(),
                };
                let max = args
                    .integer("maxRunners")
                    .map_or_else(|| "?".to_string(), |v| v.to_string());
                format!("Ajustar limites de runners de {host} para até {max} runner(s)")
            }
            Action::UpdatePool => {
                let pool = match args.integer("poolId") {
                    Some(id) => pool_label(ctx, id).await,
                    None => "pool não informado".to_string(),
                };
                format!("Atualizar configuração do pool de runners '{pool}'")
            }
            Action::ResumePool => {
                let pool = match args.integer("poolId") {
                    Some(id) => pool_label(ctx, id).await,
                    None => "pool não informado".to_string(),
                };
                format!("Retomar o pool de runners '{pool}' e zerar falhas acumuladas")
            }
            Action::StopRunner => {
                let pool = match args.integer("poolId") {
                    Some(id) => pool_label(ctx, id).await,
                    None => "pool não informado".to_string(),
                };
                let runner = args
                    .integer("runnerId")
                    .map_or_else(|| "?".to_string(), |v| format!("#{v}"));
                format!("Parar o runner {runner} do pool '{pool}'")
            }
        })
    }

    async fn execute(&self, ctx: &AppContext, args: &ToolArgs) -> AppResult<ToolOutput> {
        require_area_admin(
            ctx,
            args,
            Area::Servers,
            "Apenas administradores da área Servidores podem configurar runners do GitHub",
        )
        .await?;
        let Some(action) = args.text("action").as_deref().and_then(Action::parse) else {
            return Ok(ToolOutput::not_found(format!(
                "Ação inválida; use uma de: {}",
                Action::NAMES.join(", ")
            )));
        };
        let by = actor_name(ctx, args).await;
        let origin = via_label(args);

        match action {
            Action::SetHostLimits => {
                let Some(agent_id) = args.integer("agentId") else {
                    return Ok(ToolOutput::not_found(
                        "Informe 'agentId' (veja get_ci_runners)",
                    ));
                };
                let Some(max_raw) = args.integer("maxRunners") else {
                    return Ok(ToolOutput::not_found("Informe 'maxRunners' (0 a 32)"));
                };
                let input = RunnerHostInput {
                    max_runners: i32::try_from(max_raw).unwrap_or(i32::MAX),
                    cpus: opt_float(args, "cpus"),
                    memory: args.text("memory"),
                };
                let limits = hosts::validate(&input)?;
                let view = hosts::apply(ctx, agent_id, &limits, &by).await?;
                audit(
                    ctx,
                    args,
                    AuditEntryInput {
                        action: AuditAction::Update,
                        resource_type: ResourceType::Deploy,
                        resource_id: Some(agent_id),
                        resource_label: Some(view.agent_name.clone()),
                        description: Some(format!(
                            "Limites de runners de {} ajustados para até {} ({origin})",
                            view.agent_name, view.max_runners
                        )),
                        changes: None,
                    },
                )
                .await;
                Ok(ToolOutput::data(json!(view)))
            }
            Action::UpdatePool => {
                let Some(pool_id) = args.integer("poolId") else {
                    return Ok(ToolOutput::not_found(
                        "Informe 'poolId' (veja get_ci_runners)",
                    ));
                };
                let patch = RunnerPoolPatch {
                    desired_runners: args
                        .integer("desiredRunners")
                        .map(|v| i32::try_from(v).unwrap_or(i32::MAX)),
                    cpus: opt_float(args, "cpus"),
                    memory: args.text("memory"),
                    enabled: opt_bool(args, "enabled"),
                    scaling_mode: args.text("scalingMode"),
                    ..Default::default()
                };
                let row = pools::update(&ctx.db, pool_id, &patch).await?;
                events::notify_pool_change(ctx, row.id).await;
                audit(
                    ctx,
                    args,
                    AuditEntryInput {
                        action: AuditAction::Update,
                        resource_type: ResourceType::Deploy,
                        resource_id: Some(row.id),
                        resource_label: Some(row.name.clone()),
                        description: Some(format!(
                            "Pool de runners '{}' atualizado: {} runner(s), {} ({origin})",
                            row.name,
                            row.desired_runners,
                            if row.enabled { "ativo" } else { "pausado" }
                        )),
                        changes: None,
                    },
                )
                .await;
                let view = pools::view(ctx, row.id).await?;
                Ok(ToolOutput::data(json!(view)))
            }
            Action::ResumePool => {
                let Some(pool_id) = args.integer("poolId") else {
                    return Ok(ToolOutput::not_found(
                        "Informe 'poolId' (veja get_ci_runners)",
                    ));
                };
                let patch = RunnerPoolPatch {
                    enabled: Some(true),
                    ..Default::default()
                };
                let row = pools::update(&ctx.db, pool_id, &patch).await?;
                events::notify_pool_change(ctx, row.id).await;
                audit(
                    ctx,
                    args,
                    AuditEntryInput {
                        action: AuditAction::Update,
                        resource_type: ResourceType::Deploy,
                        resource_id: Some(row.id),
                        resource_label: Some(row.name.clone()),
                        description: Some(format!(
                            "Pool de runners '{}' retomado ({origin})",
                            row.name
                        )),
                        changes: None,
                    },
                )
                .await;
                let view = pools::view(ctx, row.id).await?;
                Ok(ToolOutput::data(json!(view)))
            }
            Action::StopRunner => {
                let Some(pool_id) = args.integer("poolId") else {
                    return Ok(ToolOutput::not_found(
                        "Informe 'poolId' (veja get_ci_runners)",
                    ));
                };
                let Some(runner_id) = args.integer("runnerId") else {
                    return Ok(ToolOutput::not_found(
                        "Informe 'runnerId' (veja get_ci_runners)",
                    ));
                };
                let runner = pools::request_stop(&ctx.db, pool_id, runner_id).await?;
                events::notify_pool_change(ctx, pool_id).await;
                audit(
                    ctx,
                    args,
                    AuditEntryInput {
                        action: AuditAction::Update,
                        resource_type: ResourceType::Deploy,
                        resource_id: Some(pool_id),
                        resource_label: Some(runner.name.clone()),
                        description: Some(format!(
                            "Parada do runner '{}' pedida ({origin})",
                            runner.name
                        )),
                        changes: None,
                    },
                )
                .await;
                Ok(ToolOutput::data(json!({
                    "poolId": pool_id,
                    "runnerId": runner.id,
                    "runnerName": runner.name,
                    "stopRequested": true,
                })))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use sea_orm::{ActiveModelTrait, ConnectOptions, Database, Set};
    use uuid::Uuid;

    use netmonitor_core::{
        audit::AuditActor,
        models::{deploy_github_connections, users},
        shared::errors::AppError,
    };

    use super::*;
    use crate::{
        ci_runners::pools::Draft,
        dtos::ci_runners::RunnerPoolInput,
        migrations::{MigratorTrait, TestMigrator},
    };

    async fn test_ctx() -> AppContext {
        let db = Database::connect(
            ConnectOptions::new("sqlite::memory:")
                .max_connections(1)
                .min_connections(1)
                .to_owned(),
        )
        .await
        .expect("sqlite");
        TestMigrator::up(&db, None).await.expect("migrations");
        let mut ctx = loco_rs::tests_cfg::app::get_app_context().await;
        ctx.db = db;
        ctx
    }

    async fn insert_user(ctx: &AppContext, role: &str) -> users::Model {
        let pid = Uuid::new_v4();
        users::ActiveModel {
            pid: Set(pid),
            email: Set(format!("{role}-{pid}@test.local")),
            password: Set("hash".into()),
            api_key: Set(format!("key-{pid}")),
            name: Set(format!("User {role}")),
            active: Set(true),
            role: Set(role.into()),
            area_roles: Set(Some(json!({ "servers": role }))),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .expect("usuário")
    }

    async fn insert_agent(ctx: &AppContext, name: &str) -> probes::Model {
        probes::ActiveModel {
            name: Set(name.into()),
            token_hash: Set(format!("hash-{name}")),
            status: Set("online".into()),
            configuration: Set(Some(json!({ "role": "agent" }))),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .expect("agente")
    }

    async fn insert_connection(ctx: &AppContext) -> deploy_github_connections::Model {
        deploy_github_connections::ActiveModel {
            account_login: Set("maxupunk".into()),
            account_type: Set("User".into()),
            app_id: Set(4242),
            app_slug: Set("netmonitor-ci".into()),
            client_id: Set("Iv1.abc".into()),
            private_key_encrypted: Set("pem".into()),
            installation_id: Set(Some(77)),
            can_write: Set(false),
            can_manage_runners: Set(true),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .expect("conexão")
    }

    async fn insert_pool(
        ctx: &AppContext,
        agent_id: i64,
        conn_id: i64,
        name: &str,
        desired: i32,
    ) -> ci_runner_pools::Model {
        let draft = Draft::validate(&RunnerPoolInput {
            name: name.into(),
            agent_id,
            connection_id: conn_id,
            scope: "repository".into(),
            repository: Some("maxupunk/monitor-de-rede".into()),
            labels: vec!["linux-x64".into()],
            desired_runners: desired,
            cpus: Some(2.0),
            memory: Some("4g".into()),
            tool_cache: false,
            acknowledge_public: true,
            runtime: None,
            scaling_mode: None,
        })
        .expect("rascunho");
        pools::create(&ctx.db, &draft, false, None, Some("Max"))
            .await
            .expect("pool")
    }

    fn actor(user_id: i64) -> AuditActor {
        AuditActor {
            user_id: Some(user_id),
            ip: Some("127.0.0.1".into()),
            user_agent: Some("test".into()),
        }
    }

    #[tokio::test]
    async fn ci_runner_action_ajusta_limites_valida_pool_e_retoma_erro() {
        let ctx = test_ctx().await;
        let admin = insert_user(&ctx, "admin").await;
        let operator = insert_user(&ctx, "operator").await;
        let agent = insert_agent(&ctx, "srv-2-mini-dell").await;
        let conn = insert_connection(&ctx).await;

        // Não-admin é recusado.
        let denied = CiRunnerAction
            .execute(
                &ctx,
                &ToolArgs::from_value(json!({
                    "action": "set_host_limits",
                    "agentId": agent.id,
                    "maxRunners": 6
                }))
                .with_actor(actor(operator.id)),
            )
            .await
            .unwrap_err();
        assert!(matches!(denied, AppError::Forbidden(_)));

        // Admin ajusta limites do servidor.
        let set_out = CiRunnerAction
            .execute(
                &ctx,
                &ToolArgs::from_value(json!({
                    "action": "set_host_limits",
                    "agentId": agent.id,
                    "maxRunners": 6,
                    "cpus": 2.5,
                    "memory": "8g"
                }))
                .with_actor(actor(admin.id)),
            )
            .await
            .expect("set_host_limits");
        assert_eq!(set_out.data["maxRunners"], 6);
        assert_eq!(set_out.data["cpus"], 2.5);
        assert_eq!(set_out.data["memory"], "8g");

        // Cria pool e tenta escalar acima do limite → Validation com "Limites por servidor".
        let pool = insert_pool(&ctx, agent.id, conn.id, "sgcv4", 2).await;
        let over = CiRunnerAction
            .execute(
                &ctx,
                &ToolArgs::from_value(json!({
                    "action": "update_pool",
                    "poolId": pool.id,
                    "desiredRunners": 7
                }))
                .with_actor(actor(admin.id)),
            )
            .await
            .unwrap_err();
        assert!(over.to_string().contains("Limites por servidor"), "{over}");

        // Coloca pool em erro e retoma com resume_pool.
        let mut active: ci_runner_pools::ActiveModel = pool.clone().into();
        active.status = Set("error".into());
        active.failures = Set(5);
        active.last_error = Set(Some(
            "Este host já roda 2 runner(s), o teto de AGENT_RUNNER_MAX".into(),
        ));
        active.update(&ctx.db).await.expect("erro");

        let resumed = CiRunnerAction
            .execute(
                &ctx,
                &ToolArgs::from_value(json!({
                    "action": "resume_pool",
                    "poolId": pool.id
                }))
                .with_actor(actor(admin.id)),
            )
            .await
            .expect("resume_pool");
        assert_eq!(resumed.data["status"], "starting");
        assert_eq!(resumed.data["enabled"], true);
        assert!(resumed.data["lastError"].is_null());

        // Alterna scalingMode via ci_runner_action.
        let switched = CiRunnerAction
            .execute(
                &ctx,
                &ToolArgs::from_value(json!({
                    "action": "update_pool",
                    "poolId": pool.id,
                    "scalingMode": "on_demand"
                }))
                .with_actor(actor(admin.id)),
            )
            .await
            .expect("scalingMode");
        assert_eq!(switched.data["scalingMode"], "on_demand");
    }

    #[tokio::test]
    async fn get_ci_runners_offline_retorna_hosts_pools_e_achado_de_soma() {
        let ctx = test_ctx().await;
        let agent = insert_agent(&ctx, "srv-2-mini-dell").await;
        let conn = insert_connection(&ctx).await;
        // Limite padrão é 2; dois pools com 2 cada somam 4 > 2.
        let _p1 = insert_pool(&ctx, agent.id, conn.id, "pool-a", 2).await;
        let _p2 = insert_pool(&ctx, agent.id, conn.id, "pool-b", 2).await;

        let out = CiRunnerStatus
            .execute(&ctx, &ToolArgs::from_value(json!({ "live": false })))
            .await
            .expect("get_ci_runners");
        assert!(out.data["centralVersion"].is_string());
        assert_eq!(out.data["hosts"].as_array().unwrap().len(), 1);
        assert_eq!(out.data["pools"].as_array().unwrap().len(), 2);
        assert_eq!(out.data["pools"][0]["runtime"], "docker");
        assert_eq!(out.data["pools"][0]["scalingMode"], "fixed");
        assert_eq!(out.data["pools"][0]["queuedJobs"], 0);
        assert!(out.data["hosts"][0]["tools"].is_array());
        let findings = out.data["findings"].as_array().expect("findings");
        assert!(
            findings.iter().any(|f| f["title"]
                .as_str()
                .unwrap_or("")
                .contains("limite da central")),
            "findings: {findings:?}"
        );
    }
}
