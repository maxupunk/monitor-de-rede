//! Bancos que rodam em contêineres dos agentes: o atalho do "Nova conexão".
//!
//! Todo host Docker é um agente (ADR 014). Aqui a central lista os contêineres
//! de cada um ([`list`], só o resumo — uma chamada por host) e reconhece os de
//! PostgreSQL, MySQL e MariaDB. Ao escolher um, [`resolve`] inspeciona só
//! aquele e monta os endereços pelos quais ele **pode** ser alcançado — na
//! ordem em que vale tentar:
//!
//! 1. o **nome na rede Docker** (`projetox_postgres`, o serviço do compose) —
//!    estável, sobrevive à recriação do contêiner;
//! 2. o **IP do contêiner** em cada rede;
//! 3. a **porta publicada** no host (o gateway da rede, ou o IP em que ela foi
//!    publicada);
//! 4. o **loopback**, para contêiner em `network_mode: host`.
//!
//! [`resolve`] testa pela rota de verdade — direto da central no agente local
//! (todos ao mesmo tempo), pela ponte do agente nos remotos (um por vez, com a
//! mesma política local, ADR 013) — e escolhe o primeiro da lista que
//! respondeu.
//!
//! Senha nunca sai daqui: só o usuário e o banco que as variáveis do
//! contêiner sugerem.

use std::{net::IpAddr, time::Duration};

use futures::future::join_all;
use loco_rs::app::AppContext;
use serde::Serialize;
use ts_rs::TS;

use agent_protocol::{
    docker::views::{
        DockerContainerDetail, DockerContainerPort, DockerContainerSummary, DockerNetworkEndpoint,
    },
    policy::Permission,
};
use netmonitor_core::{
    agents::{bridge::LocalBridge, hub::AgentHub},
    models::database_connections,
    network_tools::tcp_probe::{probe_tcp, TcpProbeState},
    shared::errors::{AppError, AppResult},
};

use super::{service as db_service, DatabaseEngine};
use crate::docker::{
    engine::{container_detail, list_containers_with_networks},
    hosts::{self, HostKey},
};
use crate::views::docker::DockerHostView;
use serde_json::Value;

/// Teto de uma tentativa direta: um endereço que não responde em 3 s não
/// serve para backup de qualquer jeito.
const DIRECT_TIMEOUT: Duration = Duration::from_secs(3);

/// Teto de uma tentativa pela ponte. Fica abaixo do `OPEN_TIMEOUT` (20 s) da
/// ponte: largar a abertura no meio derruba o `OpenTunnel`, cujo `Drop` já
/// manda `Cancel` ao agente — o túnel fecha limpo sem esperar o teto dela.
const BRIDGE_TIMEOUT: Duration = Duration::from_secs(15);

/// Teto da descoberta inteira pela ponte: os endereços são tentados em série,
/// e N candidatos mudos não podem prender a tela por N × [`BRIDGE_TIMEOUT`].
const BRIDGE_BUDGET: Duration = Duration::from_secs(40);

/// Quanto [`connected_host`] espera um agente offline reconectar antes de
/// falhar: tolera flaps breves de WebSocket em ações sob demanda como
/// "Reencontrar endereço" e vinculação de contêiner.
const RECONNECT_WAIT: Duration = Duration::from_secs(10);

/// Por onde um endereço chega ao contêiner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum AddressKind {
    /// Nome do contêiner ou do serviço na rede Docker.
    Dns,
    /// IP do contêiner numa rede.
    ContainerIp,
    /// Porta publicada no host.
    PublishedPort,
    /// `127.0.0.1` — contêiner na rede do host.
    Loopback,
}

/// Um endereço candidato.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct CandidateAddress {
    pub kind: AddressKind,
    pub host: String,
    pub port: u16,
    /// A rede Docker do endereço, quando ele é de uma.
    pub network: Option<String>,
}

/// Um contêiner de banco num host Docker, como a lista mostra. Sai só do
/// resumo da Engine (uma chamada por host); endereços e usuário vêm na
/// [`DatabaseContainerResolution`], que inspeciona um contêiner só.
#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct DatabaseContainer {
    /// `agent-<id>`.
    pub host_key: String,
    pub host_name: String,
    /// Host da própria central: a conexão sai direto daqui.
    pub local: bool,
    /// A rota da conexão: `None` no host da central, o agente nos demais.
    #[ts(type = "number | null")]
    pub via_probe_id: Option<i64>,
    /// O agente libera a ponte de banco (`database` no `AGENT_ALLOW`).
    pub route_allowed: bool,
    pub container_id: String,
    pub container_name: String,
    pub project: Option<String>,
    pub service: Option<String>,
    pub image: String,
    pub engine: DatabaseEngine,
    pub running: bool,
    pub status: String,
    pub port: u16,
    /// Conexão já cadastrada em `/backup` que aponta para este contêiner.
    #[ts(type = "number | null")]
    pub protected_connection_id: Option<i64>,
    pub protected_connection_name: Option<String>,
}

/// Host que não pôde ser consultado.
#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct DatabaseContainerHostIssue {
    pub host_name: String,
    pub reason: String,
}

/// O que a tela recebe.
#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct DatabaseContainersResponse {
    pub containers: Vec<DatabaseContainer>,
    pub issues: Vec<DatabaseContainerHostIssue>,
}

/// Uma tentativa de alcançar um endereço.
#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct AddressAttempt {
    pub address: CandidateAddress,
    pub reachable: bool,
    /// Por que não alcançou.
    pub message: Option<String>,
}

/// O contêiner com o endereço escolhido.
#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct DatabaseContainerResolution {
    pub container: DatabaseContainer,
    /// Usuário sugerido pelas variáveis do contêiner (nunca a senha).
    pub username: Option<String>,
    /// Banco criado pelas variáveis do contêiner.
    pub database: Option<String>,
    /// Do mais recomendado ao último recurso.
    pub addresses: Vec<CandidateAddress>,
    /// O primeiro endereço, na ordem recomendada, que respondeu.
    pub chosen: Option<CandidateAddress>,
    /// As tentativas, na ordem dos endereços (pela ponte, até a primeira
    /// que respondeu).
    pub attempts: Vec<AddressAttempt>,
}

// ---------------------------------------------------------------------------
// Regras puras
// ---------------------------------------------------------------------------

/// O SGBD de um contêiner: pela imagem e, sem pista nela, pela porta exposta.
#[must_use]
pub fn detect_engine(image: &str, private_ports: &[u16]) -> Option<DatabaseEngine> {
    let image = image.to_ascii_lowercase();
    // O nome sem o registro e sem a tag: `docker.io/bitnami/postgresql:16`.
    let name = image.rsplit('/').next().unwrap_or(&image);
    let name = name.split([':', '@']).next().unwrap_or(name);
    let path = image.split([':', '@']).next().unwrap_or(&image);
    if name.contains("mariadb") {
        return Some(DatabaseEngine::Mariadb);
    }
    if ["postgres", "postgis", "timescale", "pgvector"]
        .iter()
        .any(|hint| name.contains(hint) || path.contains(hint))
    {
        return Some(DatabaseEngine::Postgres);
    }
    if ["mysql", "percona"].iter().any(|hint| name.contains(hint)) {
        return Some(DatabaseEngine::Mysql);
    }
    if private_ports.contains(&5432) {
        return Some(DatabaseEngine::Postgres);
    }
    if private_ports.contains(&3306) {
        return Some(DatabaseEngine::Mysql);
    }
    None
}

/// A porta em que o banco escuta dentro do contêiner.
fn listening_port(engine: DatabaseEngine, ports: &[DockerContainerPort]) -> u16 {
    let default = engine.default_port();
    if ports.iter().any(|port| port.private_port == default) {
        return default;
    }
    ports
        .iter()
        .find(|port| port.protocol.is_empty() || port.protocol == "tcp")
        .map_or(default, |port| port.private_port)
}

fn env_value<'a>(environment: &'a [String], names: &[&str]) -> Option<&'a str> {
    names.iter().find_map(|wanted| {
        environment.iter().find_map(|entry| {
            let (name, value) = entry.split_once('=')?;
            (name == *wanted && !value.is_empty() && value != "********").then_some(value)
        })
    })
}

/// Usuário e banco que as variáveis da imagem oficial (e da Bitnami)
/// sugerem. Para backup de tudo, o superusuário é o melhor ponto de partida.
#[must_use]
pub fn credentials_hint(
    engine: DatabaseEngine,
    environment: &[String],
) -> (Option<String>, Option<String>) {
    match engine.family() {
        super::EngineFamily::Postgres => (
            Some(
                env_value(environment, &["POSTGRES_USER", "POSTGRESQL_USERNAME"])
                    .unwrap_or("postgres")
                    .to_string(),
            ),
            env_value(environment, &["POSTGRES_DB", "POSTGRESQL_DATABASE"]).map(str::to_string),
        ),
        super::EngineFamily::Mysql => {
            let has_root = environment.iter().any(|entry| {
                entry.starts_with("MYSQL_ROOT_PASSWORD=")
                    || entry.starts_with("MARIADB_ROOT_PASSWORD=")
            });
            let user = if has_root {
                None
            } else {
                env_value(environment, &["MYSQL_USER", "MARIADB_USER"])
            };
            (
                Some(user.unwrap_or("root").to_string()),
                env_value(environment, &["MYSQL_DATABASE", "MARIADB_DATABASE"]).map(str::to_string),
            )
        }
    }
}

/// O id curto que o Docker põe nos aliases: não é nome que alguém digitaria.
fn is_container_id(alias: &str, container_id: &str) -> bool {
    !alias.is_empty() && container_id.starts_with(alias) && alias.len() >= 12
}

fn unspecified(ip: &str) -> bool {
    ip.is_empty() || ip == "0.0.0.0" || ip == "::"
}

/// Os endereços do contêiner, do mais recomendado ao último recurso, sem
/// repetição.
#[must_use]
pub fn candidate_addresses(
    detail: &DockerContainerDetail,
    ports: &[DockerContainerPort],
    port: u16,
    local: bool,
) -> Vec<CandidateAddress> {
    candidate_addresses_from_parts(
        &detail.id,
        &detail.name,
        &detail.networks,
        &detail.host_config.network_mode,
        ports,
        port,
        local,
    )
}

#[must_use]
pub fn candidate_addresses_from_parts(
    container_id: &str,
    container_name: &str,
    endpoint_networks: &[DockerNetworkEndpoint],
    network_mode: &str,
    ports: &[DockerContainerPort],
    port: u16,
    local: bool,
) -> Vec<CandidateAddress> {
    let mut out: Vec<CandidateAddress> = Vec::new();
    let mut push = |kind, host: &str, port, network: Option<&str>| {
        let host = host.trim();
        if host.is_empty() || out.iter().any(|a| a.host == host && a.port == port) {
            return;
        }
        out.push(CandidateAddress {
            kind,
            host: host.to_string(),
            port,
            network: network.map(str::to_string),
        });
    };
    let networks: Vec<_> = endpoint_networks
        .iter()
        .filter(|network| !matches!(network.network_name.as_str(), "host" | "none"))
        .collect();

    // 1. Nomes: o do contêiner vale em toda rede definida pelo usuário; os
    //    aliases (o serviço do compose), na rede de cada um. A `bridge`
    //    padrão do Docker não tem DNS — nome ali nunca responde.
    let named: Vec<_> = networks
        .iter()
        .filter(|network| network.network_name != "bridge")
        .collect();
    if let Some(first) = named.first() {
        push(
            AddressKind::Dns,
            container_name,
            port,
            Some(&first.network_name),
        );
    }
    for network in &named {
        for alias in &network.aliases {
            if !is_container_id(alias, container_id) {
                push(AddressKind::Dns, alias, port, Some(&network.network_name));
            }
        }
    }
    // 2. IP do contêiner em cada rede.
    for network in &networks {
        push(
            AddressKind::ContainerIp,
            &network.ip_address,
            port,
            Some(&network.network_name),
        );
    }
    // 3. Porta publicada: no IP em que foi publicada, ou no gateway das redes
    //    (o próprio host visto de dentro de um contêiner). No host da central,
    //    também pelo nome do host no Docker Desktop e pelo loopback — o caso
    //    da central instalada fora de contêiner.
    for published in ports
        .iter()
        .filter(|p| p.private_port == port && p.public_port.is_some() && p.protocol != "udp")
    {
        let public = published.public_port.unwrap_or(port);
        match published.ip.as_deref() {
            Some(ip) if !unspecified(ip) => push(AddressKind::PublishedPort, ip, public, None),
            _ => {
                for network in &networks {
                    push(
                        AddressKind::PublishedPort,
                        &network.gateway,
                        public,
                        Some(&network.network_name),
                    );
                }
                if local {
                    push(
                        AddressKind::PublishedPort,
                        "host.docker.internal",
                        public,
                        None,
                    );
                    push(AddressKind::PublishedPort, "127.0.0.1", public, None);
                }
            }
        }
    }
    // 4. Rede do host: o banco escuta no próprio host.
    if network_mode == "host" {
        push(AddressKind::Loopback, "127.0.0.1", port, None);
    }
    out
}

/// O item da lista, a partir do resumo da Engine.
#[must_use]
pub fn summarize(
    host: &DockerHostView,
    summary: &DockerContainerSummary,
    engine: DatabaseEngine,
) -> DatabaseContainer {
    let local = host.kind == "local";
    DatabaseContainer {
        host_key: host.key.clone(),
        host_name: host.name.clone(),
        local,
        via_probe_id: (!local).then_some(host.agent_id),
        route_allowed: local || host.policy.contains(&Permission::Database),
        container_id: summary.id.clone(),
        container_name: summary
            .names
            .first()
            .map(|name| name.trim_start_matches('/').to_string())
            .unwrap_or_else(|| summary.id.chars().take(12).collect()),
        project: summary.project_name.clone(),
        service: summary.labels.get("com.docker.compose.service").cloned(),
        image: summary.image.clone(),
        engine,
        running: summary.state == "running",
        status: summary.status.clone(),
        port: listening_port(engine, &summary.ports),
        protected_connection_id: None,
        protected_connection_name: None,
    }
}

/// Cruza um contêiner descoberto com as conexões já cadastradas em `/backup`:
/// pelo vínculo da conexão com o contêiner ou, sem vínculo, mesmo SGBD, mesma rota (`via_probe_id`) e endereço/porta candidato (nome na
/// rede Docker, alias, IP do contêiner, porta publicada ou loopback).
#[must_use]
pub fn find_matching_connection<'a>(
    container: &DatabaseContainer,
    candidates: &[CandidateAddress],
    connections: &'a [database_connections::Model],
) -> Option<&'a database_connections::Model> {
    connections.iter().find(|conn| {
        // Vinculada ao contêiner: casa mesmo que o IP salvo já seja outro.
        if super::follow::ContainerLink::of(conn).is_some_and(|link| link.matches(container)) {
            return true;
        }
        if !conn.engine.eq_ignore_ascii_case(container.engine.as_str()) {
            return false;
        }
        if conn.via_probe_id != container.via_probe_id {
            return false;
        }
        let target_host = conn.host.trim();
        let by_candidate = candidates.iter().any(|candidate| {
            candidate.host.eq_ignore_ascii_case(target_host)
                && i32::from(candidate.port) == conn.port
        });
        let by_name = target_host.eq_ignore_ascii_case(&container.container_name)
            && i32::from(container.port) == conn.port;
        by_candidate || by_name
    })
}

/// O primeiro endereço, na ordem recomendada, que respondeu.
#[must_use]
pub fn choose(attempts: &[AddressAttempt]) -> Option<CandidateAddress> {
    attempts
        .iter()
        .find(|attempt| attempt.reachable)
        .map(|attempt| attempt.address.clone())
}

// ---------------------------------------------------------------------------
// Consulta aos hosts e teste de alcance
// ---------------------------------------------------------------------------

/// Os contêineres de banco de um host, já cruzados com as conexões salvas.
async fn host_containers(
    ctx: &AppContext,
    host: &DockerHostView,
    connections: &[database_connections::Model],
) -> Result<Vec<DatabaseContainer>, String> {
    let key: HostKey = host
        .key
        .parse()
        .map_err(|error: AppError| error.to_string())?;
    let docker = hosts::resolve(ctx, key).map_err(|error| error.to_string())?;
    let summaries = list_containers_with_networks(docker.engine.as_ref())
        .await
        .map_err(|error| error.to_string())?;
    let mut out = Vec::new();
    for (summary, networks, network_mode) in summaries {
        let ports: Vec<u16> = summary.ports.iter().map(|p| p.private_port).collect();
        let Some(engine) = detect_engine(&summary.image, &ports) else {
            continue;
        };
        let mut item = summarize(host, &summary, engine);
        let candidates = candidate_addresses_from_parts(
            &item.container_id,
            &item.container_name,
            &networks,
            &network_mode,
            &summary.ports,
            item.port,
            item.local,
        );
        if let Some(matched) = find_matching_connection(&item, &candidates, connections) {
            item.protected_connection_id = Some(matched.id);
            item.protected_connection_name = Some(matched.name.clone());
        }
        out.push(item);
    }
    Ok(out)
}

/// Os hosts que podem ter contêineres agora: conectados e com Docker.
async fn docker_hosts(ctx: &AppContext) -> AppResult<Vec<DockerHostView>> {
    Ok(hosts::list(ctx)
        .await?
        .into_iter()
        .filter(|host| host.online && host.docker_available)
        .collect())
}

/// Os contêineres de banco de todos os hosts Docker conectados. Host que
/// falha vai para `issues`, sem derrubar a lista.
///
/// # Errors
///
/// Erro do banco ao listar os hosts.
pub async fn list(ctx: &AppContext) -> AppResult<DatabaseContainersResponse> {
    let (hosts, connections) = tokio::try_join!(docker_hosts(ctx), db_service::list(&ctx.db))?;
    let results = join_all(
        hosts
            .iter()
            .map(|host| host_containers(ctx, host, &connections)),
    )
    .await;
    let mut response = DatabaseContainersResponse {
        containers: Vec::new(),
        issues: Vec::new(),
    };
    for (host, result) in hosts.iter().zip(results) {
        match result {
            Ok(mut containers) => response.containers.append(&mut containers),
            Err(reason) => response.issues.push(DatabaseContainerHostIssue {
                host_name: host.name.clone(),
                reason,
            }),
        }
    }
    // Rodando primeiro; depois o host da central; depois pelo nome.
    response.containers.sort_by(|a, b| {
        (
            !a.running,
            !a.local,
            a.host_name.as_str(),
            a.container_name.as_str(),
        )
            .cmp(&(
                !b.running,
                !b.local,
                b.host_name.as_str(),
                b.container_name.as_str(),
            ))
    });
    Ok(response)
}

fn tcp_message(state: TcpProbeState, error: Option<String>) -> String {
    match state {
        TcpProbeState::Closed => "A porta recusou a conexão".to_string(),
        TcpProbeState::Filtered => "Não respondeu a tempo".to_string(),
        _ => error.unwrap_or_else(|| "Não foi possível conectar".to_string()),
    }
}

/// Tenta um endereço pela rota da conexão.
async fn attempt(
    hub: Option<&AgentHub>,
    via_probe_id: Option<i64>,
    address: CandidateAddress,
    bridge_timeout: Duration,
) -> AddressAttempt {
    let outcome: Result<(), String> = match via_probe_id {
        None => {
            let observed = probe_tcp((address.host.as_str(), address.port), DIRECT_TIMEOUT).await;
            if observed.state == TcpProbeState::Open {
                Ok(())
            } else {
                Err(tcp_message(observed.state, observed.error))
            }
        }
        Some(probe_id) => match hub {
            None => Err("O agente não está conectado".to_string()),
            Some(hub) => tokio::time::timeout(
                bridge_timeout,
                LocalBridge::start(hub.clone(), probe_id, address.host.clone(), address.port),
            )
            .await
            .map_err(|_| "O agente não respondeu a tempo".to_string())
            .and_then(|opened| opened.map(drop).map_err(|error| error.message)),
        },
    };
    AddressAttempt {
        reachable: outcome.is_ok(),
        message: outcome.err(),
        address,
    }
}

/// Testa os endereços pela rota da conexão.
///
/// Direto, todos ao mesmo tempo — uma tentativa TCP não custa nada. Pela
/// ponte, um por vez, na ordem, parando no primeiro que responde: o agente
/// abre no máximo duas pontes simultâneas (ADR 013), e testar todos juntos
/// faria ele recusar endereços bons.
async fn attempt_all(
    hub: Option<&AgentHub>,
    via_probe_id: Option<i64>,
    addresses: &[CandidateAddress],
) -> Vec<AddressAttempt> {
    if via_probe_id.is_none() {
        return join_all(addresses.iter().map(|address| async move {
            if let Some(refused) = name_of_another(address, addresses).await {
                return refused;
            }
            attempt(hub, None, address.clone(), BRIDGE_TIMEOUT).await
        }))
        .await;
    }
    let deadline = tokio::time::Instant::now() + BRIDGE_BUDGET;
    let mut attempts = Vec::new();
    for address in addresses {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            attempts.push(AddressAttempt {
                reachable: false,
                message: Some("Não testado: o tempo da descoberta pelo agente acabou".to_string()),
                address: address.clone(),
            });
            continue;
        }
        let tried = attempt(hub, via_probe_id, address.clone(), left.min(BRIDGE_TIMEOUT)).await;
        let reached = tried.reachable;
        attempts.push(tried);
        if reached {
            break;
        }
    }
    attempts
}

/// Extrai portas expostas e publicadas do JSON cru de `inspect`
/// (`NetworkSettings.Ports`), evitando um `list_containers` extra no host.
fn ports_from_inspect(raw: &Value) -> Vec<DockerContainerPort> {
    let mut out = Vec::new();
    let Some(ports) = raw
        .get("NetworkSettings")
        .or_else(|| raw.get("networkSettings"))
        .and_then(|ns| ns.get("Ports").or_else(|| ns.get("ports")))
        .and_then(Value::as_object)
    else {
        return out;
    };
    for (spec, bindings) in ports {
        let (port_str, protocol) = spec.split_once('/').unwrap_or((spec.as_str(), "tcp"));
        let Ok(private_port) = port_str.parse::<u16>() else {
            continue;
        };
        let protocol = protocol.to_string();
        if let Some(items) = bindings.as_array().filter(|items| !items.is_empty()) {
            for binding in items {
                let ip = binding
                    .get("HostIp")
                    .or_else(|| binding.get("hostIp"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let public_port = binding
                    .get("HostPort")
                    .or_else(|| binding.get("hostPort"))
                    .and_then(Value::as_str)
                    .and_then(|s| s.parse::<u16>().ok());
                out.push(DockerContainerPort {
                    ip,
                    private_port,
                    public_port,
                    protocol: protocol.clone(),
                });
            }
        } else {
            out.push(DockerContainerPort {
                ip: None,
                private_port,
                public_port: None,
                protocol,
            });
        }
    }
    out
}

/// Um contêiner de banco lido agora no host dele.
pub struct Inspected {
    pub container: DatabaseContainer,
    /// Do mais recomendado ao último recurso.
    pub addresses: Vec<CandidateAddress>,
    environment: Vec<String>,
}

/// O host conectado, pela chave. Quando o agente existe mas aparece offline no
/// instante da consulta, aguarda até [`RECONNECT_WAIT`] por reconexão antes de
/// devolver `503`.
async fn connected_host(ctx: &AppContext, key: &HostKey) -> AppResult<DockerHostView> {
    connected_host_within(ctx, key, RECONNECT_WAIT).await
}

async fn connected_host_within(
    ctx: &AppContext,
    key: &HostKey,
    wait: Duration,
) -> AppResult<DockerHostView> {
    let key_str = key.to_string();
    let Some(host) = hosts::list(ctx)
        .await?
        .into_iter()
        .find(|host| host.key == key_str)
    else {
        return Err(AppError::service_unavailable(
            "O agente deste host não está conectado à central",
        ));
    };
    if host.online {
        return if host.docker_available {
            Ok(host)
        } else {
            Err(AppError::service_unavailable(format!(
                "O Docker não está disponível no agente {}",
                host.name
            )))
        };
    }

    let name = host.name;
    if let Ok(hub) = AgentHub::from_context(ctx) {
        if hub.wait_for(key.probe_id(), wait).await.is_some() {
            if let Some(reconnected) = hosts::list(ctx)
                .await?
                .into_iter()
                .find(|candidate| candidate.key == key_str)
            {
                if reconnected.online {
                    return if reconnected.docker_available {
                        Ok(reconnected)
                    } else {
                        Err(AppError::service_unavailable(format!(
                            "O Docker não está disponível no agente {}",
                            reconnected.name
                        )))
                    };
                }
            }
        }
    }

    Err(AppError::service_unavailable(format!(
        "O agente {name} está reconectando — tente de novo em instantes"
    )))
}

/// Inspeciona um contêiner (pelo id **ou pelo nome** — a Engine aceita os
/// dois) e monta os endereços dele. Não testa nenhum.
///
/// # Errors
///
/// Host desconectado, contêiner que não existe (`404`) ou que não é de banco.
pub async fn inspect(
    ctx: &AppContext,
    host_key: &str,
    container_ref: &str,
) -> AppResult<Inspected> {
    let key: HostKey = host_key.parse()?;
    let host = connected_host(ctx, &key).await?;
    let docker = hosts::resolve(ctx, key)?;
    inspect_on(&host, docker.engine.as_ref(), container_ref).await
}

async fn inspect_on(
    host: &DockerHostView,
    engine: &dyn crate::docker::source::DockerEngine,
    container_ref: &str,
) -> AppResult<Inspected> {
    // Uma única chamada `inspect` traz portas, redes, labels e variáveis.
    let raw = engine
        .inspect_container_raw(container_ref)
        .await
        .map_err(|error| match error {
            crate::docker::DockerError::NotFound => {
                AppError::not_found("O contêiner não existe mais neste host")
            }
            other => AppError::business_rule(other.to_string()),
        })?;
    let detail = container_detail(&raw);
    let container_ports = ports_from_inspect(&raw);
    let private_ports: Vec<u16> = container_ports.iter().map(|p| p.private_port).collect();
    let engine = detect_engine(&detail.image, &private_ports)
        .ok_or_else(|| AppError::validation("Este contêiner não parece ser um banco de dados"))?;
    let summary = DockerContainerSummary {
        id: detail.id.clone(),
        names: vec![format!("/{}", detail.name)],
        image: detail.image.clone(),
        image_id: detail.image_id.clone(),
        state: detail.state.status.clone(),
        status: detail.state.status.clone(),
        project_name: [
            "com.docker.compose.project",
            "io.podman.compose.project",
            "project.name",
        ]
        .iter()
        .find_map(|k| detail.config.labels.get(*k))
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty()),
        protected: crate::docker::protection::is_protected(&detail.config.labels),
        labels: detail.config.labels.clone(),
        ports: container_ports,
        created: 0,
    };
    let container = summarize(host, &summary, engine);
    let addresses = candidate_addresses(&detail, &summary.ports, container.port, container.local);
    Ok(Inspected {
        container,
        addresses,
        environment: detail.config.environment,
    })
}

/// Reencontra o contêiner de um vínculo no host dele: pelo nome e, quando o
/// nome não existe mais (o compose recriou com outro), pelo projeto e serviço
/// do compose. É o que deixa o backup acompanhar um banco reiniciado ou
/// recriado com outro IP.
///
/// # Errors
///
/// Host desconectado; nenhum contêiner com aquele nome nem com aquele
/// projeto/serviço (`404`).
pub async fn locate(ctx: &AppContext, link: &super::follow::ContainerLink) -> AppResult<Inspected> {
    let key: HostKey = link.host_key.parse()?;
    let host = connected_host(ctx, &key).await?;
    let docker = hosts::resolve(ctx, key)?;
    let engine = docker.engine.as_ref();
    let by_name = inspect_on(&host, engine, &link.name).await;
    let Err(error) = by_name else {
        return by_name;
    };
    let Some(service) = link.service.as_deref() else {
        return Err(error);
    };
    let summaries = list_containers_with_networks(engine)
        .await
        .map_err(|error| AppError::business_rule(error.to_string()))?;
    let found = summaries
        .iter()
        .map(|(summary, _, _)| summary)
        .filter(|summary| {
            summary
                .labels
                .get("com.docker.compose.service")
                .map(String::as_str)
                == Some(service)
                && summary.project_name.as_deref() == link.project.as_deref()
        })
        // Rodando primeiro: numa troca, o novo sobe antes do velho sumir.
        .min_by_key(|summary| summary.state != "running");
    match found {
        Some(summary) => inspect_on(&host, engine, &summary.id).await,
        None => Err(error),
    }
}

/// Testa os endereços pela rota da conexão e devolve o primeiro, na ordem
/// recomendada, que respondeu — com as tentativas, para a tela explicar.
pub async fn reachable(
    ctx: &AppContext,
    via_probe_id: Option<i64>,
    addresses: &[CandidateAddress],
) -> (Option<CandidateAddress>, Vec<AddressAttempt>) {
    let hub = AgentHub::from_context(ctx).ok();
    let attempts = attempt_all(hub.as_ref(), via_probe_id, addresses).await;
    (choose(&attempts), attempts)
}

/// Lê o contêiner de novo e testa os endereços dele pela rota que a conexão
/// vai usar ([`attempt_all`]).
///
/// # Errors
///
/// Host inválido ou desconectado, contêiner que não existe mais ou que não é
/// de banco.
pub async fn resolve(
    ctx: &AppContext,
    host_key: &str,
    container_id: &str,
) -> AppResult<DatabaseContainerResolution> {
    let Inspected {
        container,
        addresses,
        environment,
    } = inspect(ctx, host_key, container_id).await?;
    let (username, database) = credentials_hint(container.engine, &environment);
    let (chosen, attempts) = reachable(ctx, container.via_probe_id, &addresses).await;
    Ok(DatabaseContainerResolution {
        container,
        username,
        database,
        chosen,
        addresses,
        attempts,
    })
}

/// O nome responde, mas por outro contêiner.
///
/// Alias de compose se repete: `postgres` resolvido **aqui** pode ser o banco
/// da própria central, se o contêiner procurado não divide rede com ela. A
/// porta abriria, e o backup (ou a restauração) iria para o banco errado.
async fn name_of_another(
    address: &CandidateAddress,
    addresses: &[CandidateAddress],
) -> Option<AddressAttempt> {
    if address.kind != AddressKind::Dns {
        return None;
    }
    let resolved: Vec<IpAddr> = tokio::time::timeout(
        DIRECT_TIMEOUT,
        tokio::net::lookup_host((address.host.as_str(), address.port)),
    )
    .await
    .ok()?
    .ok()?
    .map(|socket| socket.ip())
    .collect();
    belongs_to_another(&resolved, addresses).then(|| AddressAttempt {
        address: address.clone(),
        reachable: false,
        message: Some("Este nome aponta para outro contêiner na rede da central".to_string()),
    })
}

/// Nenhum dos IPs resolvidos é do contêiner (cujos IPs são conhecidos)?
fn belongs_to_another(resolved: &[IpAddr], addresses: &[CandidateAddress]) -> bool {
    let own: Vec<IpAddr> = addresses
        .iter()
        .filter(|address| address.kind == AddressKind::ContainerIp)
        .filter_map(|address| address.host.parse().ok())
        .collect();
    !own.is_empty() && !resolved.is_empty() && !resolved.iter().any(|ip| own.contains(ip))
}

#[cfg(test)]
mod tests {
    use agent_protocol::docker::views::{
        DockerContainerConfig, DockerContainerHostConfig, DockerContainerState,
        DockerNetworkEndpoint, DockerRestartPolicy,
    };

    use std::collections::HashMap;

    use super::*;

    #[test]
    fn alias_que_resolve_para_outro_conteiner_nao_serve() {
        let ip = CandidateAddress {
            kind: AddressKind::ContainerIp,
            host: "172.20.0.5".into(),
            port: 5432,
            network: None,
        };
        let own: IpAddr = "172.20.0.5".parse().unwrap();
        let other: IpAddr = "172.18.0.2".parse().unwrap();
        let known = std::slice::from_ref(&ip);
        assert!(belongs_to_another(&[other], known));
        assert!(!belongs_to_another(&[other, own], known));
        assert!(
            !belongs_to_another(&[], known),
            "não resolveu: o teste TCP decide"
        );
        assert!(!belongs_to_another(&[other], &[]), "sem IP para comparar");
    }

    fn port(private: u16, public: Option<u16>, ip: Option<&str>) -> DockerContainerPort {
        DockerContainerPort {
            ip: ip.map(str::to_string),
            private_port: private,
            public_port: public,
            protocol: "tcp".into(),
        }
    }

    fn network(name: &str, ip: &str, gateway: &str, aliases: &[&str]) -> DockerNetworkEndpoint {
        DockerNetworkEndpoint {
            network_id: format!("{name}-id"),
            network_name: name.into(),
            ip_address: ip.into(),
            gateway: gateway.into(),
            aliases: aliases.iter().map(|alias| (*alias).to_string()).collect(),
        }
    }

    fn detail(networks: Vec<DockerNetworkEndpoint>, mode: &str) -> DockerContainerDetail {
        DockerContainerDetail {
            id: "a1b2c3d4e5f6a7b8".into(),
            name: "projetox_postgres".into(),
            image: "postgres:16".into(),
            image_id: String::new(),
            created: String::new(),
            state: DockerContainerState {
                status: "running".into(),
                running: true,
                paused: false,
                restarting: false,
                pid: 1,
                started_at: String::new(),
                finished_at: String::new(),
                exit_code: 0,
            },
            config: DockerContainerConfig {
                hostname: String::new(),
                environment: Vec::new(),
                command: Vec::new(),
                entrypoint: Vec::new(),
                labels: HashMap::new(),
                working_dir: String::new(),
                user: String::new(),
            },
            host_config: DockerContainerHostConfig {
                restart_policy: DockerRestartPolicy {
                    name: String::new(),
                    maximum_retry_count: 0,
                },
                network_mode: mode.into(),
            },
            mounts: Vec::new(),
            networks,
        }
    }

    #[test]
    fn reconhece_o_sgbd_pela_imagem_e_pela_porta() {
        let cases = [
            ("postgres:16-alpine", vec![], Some(DatabaseEngine::Postgres)),
            (
                "docker.io/bitnami/postgresql:16",
                vec![],
                Some(DatabaseEngine::Postgres),
            ),
            (
                "postgis/postgis:15-3.4",
                vec![],
                Some(DatabaseEngine::Postgres),
            ),
            (
                "timescale/timescaledb:latest-pg16",
                vec![],
                Some(DatabaseEngine::Postgres),
            ),
            ("mariadb:11", vec![], Some(DatabaseEngine::Mariadb)),
            ("bitnami/mariadb", vec![], Some(DatabaseEngine::Mariadb)),
            ("mysql:8.4", vec![], Some(DatabaseEngine::Mysql)),
            (
                "percona/percona-server:8.0",
                vec![],
                Some(DatabaseEngine::Mysql),
            ),
            (
                "empresa/erp-db:2",
                vec![5432],
                Some(DatabaseEngine::Postgres),
            ),
            ("empresa/legado:1", vec![3306], Some(DatabaseEngine::Mysql)),
            ("nginx:latest", vec![80], None),
            ("redis:7", vec![6379], None),
        ];
        for (image, ports, expected) in cases {
            assert_eq!(detect_engine(image, &ports), expected, "{image}");
        }
    }

    #[test]
    fn rota_e_permissao_vem_do_host() {
        let host = |kind: &str, policy: Vec<Permission>| DockerHostView {
            key: "agent-7".into(),
            name: "filial".into(),
            kind: kind.into(),
            online: true,
            agent_id: 7,
            docker_available: true,
            compose_available: false,
            policy,
        };
        let summary = DockerContainerSummary {
            id: "abc".into(),
            names: vec!["/erp_db".into()],
            image: "postgres:16".into(),
            image_id: String::new(),
            state: "running".into(),
            status: "Up".into(),
            labels: HashMap::from([("com.docker.compose.service".into(), "db".into())]),
            ports: vec![port(5432, None, None)],
            created: 0,
            project_name: Some("erp".into()),
            protected: false,
        };
        let local = summarize(&host("local", vec![]), &summary, DatabaseEngine::Postgres);
        assert_eq!((local.via_probe_id, local.route_allowed), (None, true));
        assert_eq!(local.container_name, "erp_db");
        assert_eq!(local.service.as_deref(), Some("db"));

        let closed = summarize(&host("agent", vec![]), &summary, DatabaseEngine::Postgres);
        assert_eq!(
            (closed.via_probe_id, closed.route_allowed),
            (Some(7), false)
        );
        let open = summarize(
            &host("agent", vec![Permission::Database]),
            &summary,
            DatabaseEngine::Postgres,
        );
        assert!(open.route_allowed);
    }

    #[test]
    fn usuario_sugerido_vem_das_variaveis_sem_senha() {
        let env = |items: &[&str]| items.iter().map(|i| (*i).to_string()).collect::<Vec<_>>();
        assert_eq!(
            credentials_hint(
                DatabaseEngine::Postgres,
                &env(&[
                    "POSTGRES_USER=erp",
                    "POSTGRES_DB=vendas",
                    "POSTGRES_PASSWORD=********"
                ])
            ),
            (Some("erp".into()), Some("vendas".into()))
        );
        assert_eq!(
            credentials_hint(DatabaseEngine::Postgres, &[]),
            (Some("postgres".into()), None)
        );
        // Com a senha de root definida, o root copia tudo.
        assert_eq!(
            credentials_hint(
                DatabaseEngine::Mysql,
                &env(&[
                    "MYSQL_ROOT_PASSWORD=********",
                    "MYSQL_USER=app",
                    "MYSQL_DATABASE=loja"
                ])
            ),
            (Some("root".into()), Some("loja".into()))
        );
        assert_eq!(
            credentials_hint(DatabaseEngine::Mariadb, &env(&["MARIADB_USER=app"])),
            (Some("app".into()), None)
        );
    }

    #[test]
    fn enderecos_vao_do_nome_ao_ip_e_a_porta_publicada() {
        let detail = detail(
            vec![network(
                "projetox_default",
                "172.20.0.5",
                "172.20.0.1",
                &["postgres", "a1b2c3d4e5f6", "projetox_postgres"],
            )],
            "projetox_default",
        );
        let addresses = candidate_addresses(
            &detail,
            &[
                port(5432, Some(15432), Some("0.0.0.0")),
                port(5432, Some(15432), Some("::")),
            ],
            5432,
            false,
        );
        let flat: Vec<_> = addresses
            .iter()
            .map(|a| (a.kind, a.host.as_str(), a.port))
            .collect();
        assert_eq!(
            flat,
            vec![
                (AddressKind::Dns, "projetox_postgres", 5432),
                (AddressKind::Dns, "postgres", 5432),
                (AddressKind::ContainerIp, "172.20.0.5", 5432),
                (AddressKind::PublishedPort, "172.20.0.1", 15432),
            ]
        );
        assert_eq!(addresses[0].network.as_deref(), Some("projetox_default"));
    }

    #[test]
    fn porta_publicada_num_ip_especifico_usa_esse_ip() {
        let detail = detail(
            vec![network("bridge", "172.17.0.3", "172.17.0.1", &[])],
            "default",
        );
        let addresses = candidate_addresses(
            &detail,
            &[port(3306, Some(3306), Some("10.0.0.20"))],
            3306,
            true,
        );
        assert!(addresses
            .iter()
            .any(|a| a.kind == AddressKind::PublishedPort
                && a.host == "10.0.0.20"
                && a.port == 3306));
        assert!(!addresses
            .iter()
            .any(|a| a.kind == AddressKind::PublishedPort && a.host == "172.17.0.1"));
    }

    #[test]
    fn bridge_padrao_nao_tem_nome_e_o_host_da_central_tenta_o_loopback() {
        let detail = detail(
            vec![network("bridge", "172.17.0.4", "172.17.0.1", &[])],
            "default",
        );
        let published = [port(5432, Some(5491), Some("0.0.0.0"))];
        let hosts = |local| {
            candidate_addresses(&detail, &published, 5432, local)
                .into_iter()
                .map(|a| (a.kind, a.host))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            hosts(true),
            vec![
                (AddressKind::ContainerIp, "172.17.0.4".to_string()),
                (AddressKind::PublishedPort, "172.17.0.1".to_string()),
                (
                    AddressKind::PublishedPort,
                    "host.docker.internal".to_string()
                ),
                (AddressKind::PublishedPort, "127.0.0.1".to_string()),
            ]
        );
        // Num agente remoto o loopback seria o do agente, não o do host.
        assert_eq!(hosts(false).len(), 2);
    }

    #[test]
    fn rede_do_host_usa_o_loopback() {
        let detail = detail(vec![network("host", "", "", &[])], "host");
        let addresses = candidate_addresses(&detail, &[], 5432, false);
        assert_eq!(
            addresses,
            vec![CandidateAddress {
                kind: AddressKind::Loopback,
                host: "127.0.0.1".into(),
                port: 5432,
                network: None,
            }]
        );
    }

    #[test]
    fn escolhe_o_primeiro_da_ordem_que_respondeu() {
        let address = |host: &str| CandidateAddress {
            kind: AddressKind::Dns,
            host: host.into(),
            port: 5432,
            network: None,
        };
        let attempts = vec![
            AddressAttempt {
                address: address("projetox_postgres"),
                reachable: false,
                message: Some("Não respondeu a tempo".into()),
            },
            AddressAttempt {
                address: address("172.20.0.5"),
                reachable: true,
                message: None,
            },
            AddressAttempt {
                address: address("172.20.0.1"),
                reachable: true,
                message: None,
            },
        ];
        assert_eq!(choose(&attempts).map(|a| a.host), Some("172.20.0.5".into()));
        assert_eq!(choose(&attempts[..1]), None);
    }

    #[tokio::test]
    async fn direto_testa_todos_e_pela_ponte_para_no_primeiro() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("listener");
        let open = listener.local_addr().expect("addr").port();
        let address = |port| CandidateAddress {
            kind: AddressKind::Loopback,
            host: "127.0.0.1".into(),
            port,
            network: None,
        };
        // Porta fechada antes da aberta: direto, as duas são tentadas.
        let closed = {
            let probe = std::net::TcpListener::bind("127.0.0.1:0").expect("porta livre");
            probe.local_addr().expect("addr").port()
        };
        let direct = attempt_all(None, None, &[address(closed), address(open)]).await;
        assert_eq!(
            direct.iter().map(|a| a.reachable).collect::<Vec<_>>(),
            vec![false, true]
        );
        assert_eq!(choose(&direct).map(|a| a.port), Some(open));

        // Pela ponte de um agente que não está conectado: tenta cada um, na
        // ordem, e diz por quê.
        let bridged = attempt_all(None, Some(7), &[address(open), address(closed)]).await;
        assert_eq!(bridged.len(), 2);
        assert!(bridged
            .iter()
            .all(|a| !a.reachable && a.message.as_deref() == Some("O agente não está conectado")));
    }

    #[test]
    fn a_tentativa_pela_ponte_desiste_antes_da_ponte_e_o_total_tem_teto() {
        // Abaixo do `OPEN_TIMEOUT` (20 s) da ponte, e o total cabe em poucas
        // tentativas — N candidatos mudos não somam N × 20 s.
        assert!(BRIDGE_TIMEOUT < Duration::from_secs(20));
        assert!(BRIDGE_BUDGET >= BRIDGE_TIMEOUT);
        assert!(BRIDGE_BUDGET <= BRIDGE_TIMEOUT * 3);
    }

    #[tokio::test]
    async fn tentativa_direta_numa_porta_aberta_alcanca() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("listener");
        let port = listener.local_addr().expect("addr").port();
        let address = CandidateAddress {
            kind: AddressKind::Loopback,
            host: "127.0.0.1".into(),
            port,
            network: None,
        };
        let reached = attempt(None, None, address.clone(), BRIDGE_TIMEOUT).await;
        assert!(reached.reachable, "{:?}", reached.message);
        drop(listener);
        let refused = attempt(None, None, address, BRIDGE_TIMEOUT).await;
        assert!(!refused.reachable);
    }

    #[test]
    fn identifica_conteiner_ja_protegido_por_nome_ip_ou_porta_publicada() {
        let host = DockerHostView {
            key: "agent-7".into(),
            name: "hostinger-srv-1".into(),
            kind: "agent".into(),
            online: true,
            agent_id: 7,
            docker_available: true,
            compose_available: true,
            policy: vec![Permission::Database],
        };
        let summary = DockerContainerSummary {
            id: "a1b2c3d4e5f6a7b8".into(),
            names: vec!["/erp_postgres".into()],
            image: "postgres:16".into(),
            image_id: String::new(),
            state: "running".into(),
            status: "Up".into(),
            labels: HashMap::new(),
            ports: vec![port(5432, Some(15432), Some("0.0.0.0"))],
            created: 0,
            project_name: Some("erp".into()),
            protected: false,
        };
        let item = summarize(&host, &summary, DatabaseEngine::Postgres);
        let candidates = candidate_addresses_from_parts(
            &item.container_id,
            &item.container_name,
            &[network("erp_default", "172.20.0.5", "172.20.0.1", &["db"])],
            "erp_default",
            &summary.ports,
            item.port,
            item.local,
        );
        let now = chrono::Utc::now().into();
        let conn =
            |id: i64, name: &str, h: &str, p: i32, via: Option<i64>| database_connections::Model {
                id,
                name: name.into(),
                engine: "postgres".into(),
                host: h.into(),
                port: p,
                username: "postgres".into(),
                password_encrypted: String::new(),
                ssl_mode: "prefer".into(),
                databases: serde_json::json!([]),
                storage_destination_id: Some(1),
                via_probe_id: via,
                backup_enabled: true,
                backup_interval_hours: 24,
                backup_retention: 7,
                last_backup_at: None,
                last_backup_status: None,
                last_backup_error: None,
                created_at: now,
                updated_at: now,
                container_host_key: None,
                container_name: None,
                container_project: None,
                container_service: None,
                address_verified_at: None,
            };

        // Pelo IP do contêiner naquele agente: casa mesmo com outro nome de conexão.
        let by_ip = [conn(11, "ERP Produção", "172.20.0.5", 5432, Some(7))];
        assert_eq!(
            find_matching_connection(&item, &candidates, &by_ip).map(|c| c.id),
            Some(11)
        );

        // Pela porta publicada no gateway da rede daquele agente: também casa.
        let by_pub = [conn(12, "ERP Externo", "172.20.0.1", 15432, Some(7))];
        assert_eq!(
            find_matching_connection(&item, &candidates, &by_pub).map(|c| c.id),
            Some(12)
        );

        // Mesmo IP em outro agente (`via_probe_id = None` ou `Some(9)`): não mistura!
        let other_host = [
            conn(13, "Central", "172.20.0.5", 5432, None),
            conn(14, "Outra Filial", "172.20.0.5", 5432, Some(9)),
        ];
        assert!(find_matching_connection(&item, &candidates, &other_host).is_none());
    }

    #[test]
    fn extrai_portas_do_inspect_sem_precisar_listar_containers() {
        let raw = serde_json::json!({
            "NetworkSettings": {
                "Ports": {
                    "5432/tcp": [
                        { "HostIp": "0.0.0.0", "HostPort": "15432" },
                        { "HostIp": "::", "HostPort": "15432" }
                    ],
                    "8080/tcp": null
                }
            }
        });
        let ports = ports_from_inspect(&raw);
        assert_eq!(ports.len(), 3);
        assert!(ports.iter().any(|p| p.private_port == 5432
            && p.public_port == Some(15432)
            && p.ip.as_deref() == Some("0.0.0.0")));
        assert!(ports
            .iter()
            .any(|p| p.private_port == 8080 && p.public_port.is_none()));
    }

    #[tokio::test]
    async fn connected_host_espera_reconexao_e_devolve_503_amigavel_no_timeout() {
        use std::sync::Arc;

        use agent_protocol::protocol::Capability;
        use axum::http::StatusCode;
        use netmonitor_core::{
            agents::session::{testing::hello, AgentSession},
            models::probes,
        };
        use sea_orm::{ActiveModelTrait, ConnectOptions, Database, Set};
        use tokio::sync::mpsc;

        use crate::migrations::{MigratorTrait, TestMigrator};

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
        AgentHub::install(&ctx);

        let probe = probes::ActiveModel {
            name: Set("srv-filial".into()),
            token_hash: Set("hash-srv-filial".into()),
            status: Set("offline".into()),
            configuration: Set(Some(serde_json::json!({ "role": "agent" }))),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .expect("probe");
        let key = HostKey::agent(probe.id);

        // Sem reconectar dentro da janela: 503 com mensagem amigável citando o nome.
        let err = connected_host_within(&ctx, &key, Duration::from_millis(40))
            .await
            .expect_err("agente offline");
        assert_eq!(err.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            err.to_string(),
            "O agente srv-filial está reconectando — tente de novo em instantes"
        );

        // Quando o agente reconecta durante a espera, a chamada retorna sucesso.
        let hub = AgentHub::from_context(&ctx).expect("hub");
        let probe_id = probe.id;
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(25)).await;
            let (tx, _rx) = mpsc::channel(1);
            let mut agent_hello = hello(vec![Permission::Read, Permission::Database]);
            agent_hello.docker = Capability {
                available: true,
                version: Some("27.0.0".into()),
                reason: None,
            };
            hub.register(Arc::new(AgentSession::new(
                probe_id,
                "srv-filial",
                agent_hello,
                tx,
            )));
        });

        let host = connected_host_within(&ctx, &key, Duration::from_secs(2))
            .await
            .expect("reconectou dentro da janela");
        assert_eq!(host.key, key.to_string());
        assert_eq!(host.name, "srv-filial");
        assert!(host.online);
        assert!(host.docker_available);
    }
}
