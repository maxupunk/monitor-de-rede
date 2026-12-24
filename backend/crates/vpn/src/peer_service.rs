//! Regras de negócio dos peers (§8.10.4).
//!
//! Criação com provisionamento completo, rotação de chaves, revogação e geração
//! dos artefatos por perfil. A chave privada do cliente fica **apenas** em
//! memória, entregue uma única vez.

use std::{collections::HashMap, net::Ipv4Addr};

use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, DbErr, EntityTrait, QueryFilter, QueryOrder,
    Set,
};

use netmonitor_core::agents::install_policy::{InstallPolicy, InstallPolicyView};
use netmonitor_core::devices::snmp_credentials;
use netmonitor_core::shared::db_errors::is_unique_violation;
use netmonitor_core::shared::transaction::begin_write;
use netmonitor_core::{
    agents::{
        enrollment,
        identity::is_agent,
        registration::{self, tunnel_server_url},
    },
    maintenance::resource_cleanup::ResourceCleanupService,
    models::{devices, monitors, networks, probes, vpn_peers, vpn_servers},
    shared::errors::{AppError, AppResult},
};

use crate::{
    ip_allocator,
    key_generator::{generate_key_pair, generate_preshared_key},
    monitor_provisioner::{self, MonitorProvisioningOptions},
    peer_hints::{compute_peer_hints, PeerHints},
    profiles::{
        contract::{AgentInstall, ArtifactAgentInstall, ArtifactVariant, PeerConfigContext},
        registry,
        variants::linux_bash_variant,
        GeneratedArtifact, PERSISTENT_KEEPALIVE_SECONDS, PRIVATE_KEY_UNAVAILABLE,
    },
    secret_store::{client_key_store, secret_key},
    server_service,
};

/// Endpoint exibido quando o operador ainda não configurou o endereço público.
const ENDPOINT_PLACEHOLDER: &str = "ENDERECO-PUBLICO-NAO-CONFIGURADO";

#[derive(Debug, Clone, Default)]
pub struct CreatePeerPayload {
    pub name: String,
    pub profile: String,
    pub ip_address: Option<String>,
    pub site_id: Option<i64>,
    pub snmp_enabled: bool,
    /// A credencial SNMP do dispositivo; `None` é a padrão.
    pub snmp_profile_id: Option<i64>,
    pub description: Option<String>,
    /// O agente NetMonitor que o script instala (perfis com script Linux,
    /// ADR 011).
    pub agent: PeerAgent,
    /// O que o agente vai liberar no host; sem ela, a sugestão.
    pub agent_policy: Option<InstallPolicyView>,
}

/// Qual agente acompanha o peer: nenhum, um novo, ou um servidor já conectado
/// por outro caminho que passa a falar só pelo túnel.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PeerAgent {
    #[default]
    None,
    New,
    Existing(i64),
}

impl PeerAgent {
    /// Um agente existente informado vence o pedido de um novo: mover um
    /// servidor para a VPN nunca cria um segundo cadastro dele.
    #[must_use]
    pub const fn from_input(install_agent: bool, agent_id: Option<i64>) -> Self {
        match (agent_id, install_agent) {
            (Some(id), _) => Self::Existing(id),
            (None, true) => Self::New,
            (None, false) => Self::None,
        }
    }
}

pub struct PeerListItem {
    pub peer: vpn_peers::Model,
    pub device: Option<devices::Model>,
    pub hints: PeerHints,
    /// O IP do cadastro não serve para o túnel ([`ip_allocator::is_misplaced`]).
    pub address_misplaced: bool,
    /// Nome do agente ativo instalado no dispositivo, se houver.
    pub agent_name: Option<String>,
}

/// Carrega peer + servidor + rede + dispositivo de uma vez.
struct PeerBundle {
    peer: vpn_peers::Model,
    device: Option<devices::Model>,
    server: vpn_servers::Model,
    network: networks::Model,
    /// Agente remoto vinculado ao dispositivo deste peer, se houver.
    agent: Option<probes::Model>,
    /// A credencial SNMP do dispositivo — comunidade ou usuário v3 — que o
    /// script grava no equipamento. `None` sem SNMP.
    snmp_credentials: Option<snmp_credentials::SnmpCredentials>,
}

async fn load_peer(db: &DatabaseConnection, peer_id: i64) -> AppResult<PeerBundle> {
    let peer = vpn_peers::Entity::find_by_id(peer_id)
        .one(db)
        .await?
        .ok_or_else(|| AppError::not_found("Peer da VPN não encontrado"))?;
    let server = vpn_servers::Entity::find_by_id(peer.vpn_server_id)
        .one(db)
        .await?
        .ok_or_else(|| AppError::business_rule("Servidor VPN ainda não foi configurado"))?;
    let network = server_service::network_of(db, &server).await?;
    let device = devices::Entity::find_by_id(peer.device_id).one(db).await?;
    let agent = registration::for_device(db, peer.device_id).await?;
    let snmp_credentials = match device.as_ref().filter(|device| device.snmp_enabled) {
        Some(device) => Some(snmp_credentials::for_device(db, device).await?),
        None => None,
    };
    Ok(PeerBundle {
        peer,
        device,
        server,
        network,
        agent,
        snmp_credentials,
    })
}

/// Teto defensivo do `.conf` reembutido ao reestampar a política do agente.
const MAX_CONF_BYTES: usize = 8_192;

/// Monta o contexto consumido pelos geradores por perfil.
fn build_context(
    bundle: &PeerBundle,
    client_private_key: Option<&str>,
) -> AppResult<PeerConfigContext> {
    let server_vpn_address = server_service::server_address(&bundle.network)?.to_string();
    // O código só vale junto com a chave privada: artefato sem chave não sobe
    // o túnel, e um código emitido ali seria um segredo desperdiçado.
    let agent = bundle
        .agent
        .as_ref()
        .filter(|_| client_private_key.is_some())
        .map(|agent| {
            let policy = InstallPolicy::of(agent);
            AgentInstall {
                server_url: tunnel_server_url(&server_vpn_address),
                enroll_code: enrollment::issue(agent.id),
                allow: policy.allow_env(),
                database_targets: policy.database_targets_env(),
                policy: policy.view(),
            }
        });
    build_context_with_agent(bundle, server_vpn_address, client_private_key, agent)
}

fn build_context_with_agent(
    bundle: &PeerBundle,
    server_vpn_address: String,
    client_private_key: Option<&str>,
    agent: Option<AgentInstall>,
) -> AppResult<PeerConfigContext> {
    let device = bundle.device.as_ref();
    Ok(PeerConfigContext {
        peer_name: device.map_or_else(
            || format!("peer-{}", bundle.peer.id),
            |device| device.name.clone(),
        ),
        peer_ip_address: device
            .and_then(|device| device.ip_address.clone())
            .unwrap_or_default(),
        vpn_cidr: bundle.network.cidr.clone(),
        server_vpn_address,
        client_private_key: client_private_key
            .unwrap_or(PRIVATE_KEY_UNAVAILABLE)
            .to_string(),
        server_public_key: bundle.server.public_key.clone(),
        preshared_key: bundle.peer.preshared_key()?,
        endpoint_host: bundle
            .server
            .public_endpoint
            .clone()
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| ENDPOINT_PLACEHOLDER.to_string()),
        endpoint_port: bundle.server.listen_port,
        mtu: bundle.server.mtu,
        dns_servers: bundle.server.dns_servers.clone(),
        snmp_enabled: bundle.snmp_credentials.is_some(),
        snmp_credentials: bundle.snmp_credentials.clone(),
        agent,
    })
}

fn generate_artifact(
    bundle: &PeerBundle,
    client_private_key: Option<&str>,
) -> AppResult<GeneratedArtifact> {
    let generator = registry::resolve(&bundle.peer.device_profile)?;
    Ok(generator.generate(&build_context(bundle, client_private_key)?))
}

/// Lista os peers com telemetria fresca e os avisos de diagnóstico.
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn list(db: &DatabaseConnection) -> AppResult<Vec<PeerListItem>> {
    list_with_sync(db, true).await
}

/// Lista os peers, permitindo pular a releitura do `.status` quando o chamador
/// acabou de sincronizar no mesmo fluxo.
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn list_with_sync(db: &DatabaseConnection, sync: bool) -> AppResult<Vec<PeerListItem>> {
    // Sem isto a lista mostra o que o scheduler gravou no ciclo anterior: o
    // operador que acabou de conectar o túnel precisaria recarregar a tela até
    // o background alcançá-lo.
    if sync {
        server_service::sync_telemetry(db).await;
    }

    let peers = vpn_peers::Entity::find()
        .order_by_asc(vpn_peers::Column::Id)
        .all(db)
        .await?;
    if peers.is_empty() {
        return Ok(Vec::new());
    }

    let device_ids: Vec<i64> = peers.iter().map(|peer| peer.device_id).collect();
    let mut devices_by_id: HashMap<i64, devices::Model> = devices::Entity::find()
        .filter(devices::Column::Id.is_in(device_ids.clone()))
        .all(db)
        .await?
        .into_iter()
        .map(|device| (device.id, device))
        .collect();
    let ping_monitors: HashMap<i64, monitors::Model> = monitors::Entity::find()
        .filter(monitors::Column::DeviceId.is_in(device_ids))
        .filter(monitors::Column::Type.eq("ping"))
        .all(db)
        .await?
        .into_iter()
        .filter_map(|monitor| monitor.device_id.map(|id| (id, monitor)))
        .collect();

    let mut agents: HashMap<i64, String> = probes::Entity::find()
        .filter(probes::Column::DeviceId.is_in(devices_by_id.keys().copied()))
        .filter(probes::Column::Status.ne(probes::STATUS_REVOKED))
        .all(db)
        .await?
        .into_iter()
        .filter(is_agent)
        .filter_map(|agent| agent.device_id.map(|id| (id, agent.name)))
        .collect();

    // Sem a rede não há faixa a conferir, e a lista precisa abrir mesmo assim.
    let cidr = match server_service::find(db).await? {
        Some(server) => server_service::network_of(db, &server)
            .await
            .ok()
            .map(|network| network.cidr),
        None => None,
    };

    // Uma leitura só da topologia para a lista inteira.
    let probe_external = super::probe_is_external();
    Ok(peers
        .into_iter()
        .map(|peer| {
            let device = devices_by_id.remove(&peer.device_id);
            let monitor = ping_monitors.get(&peer.device_id);
            let hints = compute_peer_hints(&peer, monitor, probe_external);
            let address_misplaced = cidr.as_deref().is_some_and(|cidr| {
                let ip = device
                    .as_ref()
                    .and_then(|device| device.ip_address.as_deref());
                ip_allocator::is_misplaced(cidr, ip)
            });
            PeerListItem {
                agent_name: agents.remove(&peer.device_id),
                peer,
                device,
                hints,
                address_misplaced,
            }
        })
        .collect())
}

/// Resultado da criação de um peer: peer gravado, dispositivo provisionado e
/// artefato com a chave privada (uso único).
pub struct CreatedPeer {
    pub peer: vpn_peers::Model,
    pub device: Option<devices::Model>,
    pub artifact: GeneratedArtifact,
}

/// Resultado de uma operação que altera o peer e precisa devolver o estado
/// anterior para auditoria sem nova consulta no controller.
pub struct RotatedPeer {
    pub previous: vpn_peers::Model,
    pub peer: vpn_peers::Model,
    pub artifact: GeneratedArtifact,
}

/// Resultado do `rename` com o estado anterior para auditoria.
pub struct RenamedPeer {
    pub previous: vpn_peers::Model,
    pub peer: vpn_peers::Model,
    pub device: Option<devices::Model>,
}

/// Cria dispositivo, peer, monitores e agente em uma única transação e só então
/// reescreve o `wg0.conf`.
///
/// # Errors
///
/// Propaga validação de perfil/IP e erro do banco.
pub async fn create(
    db: &DatabaseConnection,
    payload: &CreatePeerPayload,
) -> AppResult<(vpn_peers::Model, GeneratedArtifact)> {
    let created = create_with_device(db, payload).await?;
    Ok((created.peer, created.artifact))
}

/// Como [`create`], devolvendo também o dispositivo já carregado (evita uma
/// segunda consulta no controller).
///
/// # Errors
///
/// Propaga validação de perfil/IP e erro do banco.
pub async fn create_with_device(
    db: &DatabaseConnection,
    payload: &CreatePeerPayload,
) -> AppResult<CreatedPeer> {
    if !registry::has(&payload.profile) {
        return Err(AppError::business_rule(format!(
            "Perfil de equipamento não suportado: {}",
            payload.profile
        )));
    }
    let device_adapter = netmonitor_core::devices::adapters::registry::by_vpn_profile(
        &payload.profile,
    )
    .ok_or_else(|| {
        AppError::business_rule(format!(
            "Perfil {} não está associado a um adapter de dispositivo",
            payload.profile
        ))
    })?;
    let server = server_service::find_or_fail(db).await?;
    let network = server_service::network_of(db, &server).await?;
    // Antes de criar qualquer coisa: um agente que não pode ser movido não
    // deixa um peer órfão para trás.
    let agent_policy = InstallPolicy::chosen_or_suggested(payload.agent_policy.as_ref())?;
    if let PeerAgent::Existing(agent_id) = payload.agent {
        registration::attachable(db, agent_id).await?;
    }

    let requested_ip = match payload.ip_address.as_deref().filter(|v| !v.is_empty()) {
        Some(raw) => {
            let ip: Ipv4Addr = raw
                .parse()
                .map_err(|_| AppError::business_rule(format!("Endereço IPv4 inválido: {raw}")))?;
            ip_allocator::validate_manual_ip(&network.cidr, ip)?;
            Some(ip)
        }
        None => None,
    };

    let key_pair = generate_key_pair();
    let preshared_key = generate_preshared_key();

    let provision = |ip_address: Ipv4Addr, check_manual: bool| {
        let payload = payload.clone();
        let server = server.clone();
        let network = network.clone();
        let key_pair = key_pair.clone();
        let preshared_key = preshared_key.clone();
        let agent_policy = agent_policy.clone();
        async move {
            let txn = begin_write(db).await?;
            if check_manual {
                ip_allocator::assert_available(&txn, server.network_id, &network.cidr, ip_address)
                    .await?;
            }
            let device = devices::ActiveModel {
                site_id: Set(payload.site_id.or(network.site_id)),
                network_id: Set(Some(server.network_id)),
                ip_address: Set(Some(ip_address.to_string())),
                name: Set(payload.name.clone()),
                r#type: Set(device_adapter.default_device_type().to_owned()),
                description: Set(Some(payload.description.clone().unwrap_or_else(|| {
                    "Dispositivo conectado via VPN WireGuard".to_string()
                }))),
                status: Set("unknown".into()),
                is_monitored: Set(true),
                // Aqui a forma de acesso não é dedução: o dispositivo está
                // nascendo **por causa** do túnel. Declará-la agora poupa a
                // pergunta em toda tela que depois precisar do endereço deste
                // servidor — a ativação de log, principalmente.
                access_mode: Set(Some("vpn".into())),
                // O sistema também já está respondido: é o perfil que o
                // operador escolheu para gerar a configuração. A tradução do
                // nome do gerador (`mikrotik`) para o do sistema (`routeros`)
                // mora no catálogo, e não numa segunda tabela aqui.
                operating_system: Set(Some(device_adapter.platform().id.to_owned())),
                snmp_enabled: Set(payload.snmp_enabled),
                snmp_profile_id: Set(snmp_credentials::profile_for_device(
                    &txn,
                    payload.snmp_profile_id,
                    payload.snmp_enabled,
                )
                .await?),
                ..Default::default()
            }
            .insert(&txn)
            .await?;

            let mut peer = vpn_peers::ActiveModel {
                vpn_server_id: Set(server.id),
                device_id: Set(device.id),
                public_key: Set(key_pair.public_key.clone()),
                device_profile: Set(payload.profile.clone()),
                persistent_keepalive: Set(PERSISTENT_KEEPALIVE_SECONDS),
                enabled: Set(true),
                bytes_rx: Set(0),
                bytes_tx: Set(0),
                ..Default::default()
            };
            peer.set_preshared_key(Some(&preshared_key))?;
            let peer = peer.insert(&txn).await?;

            monitor_provisioner::provision(
                &txn,
                &device,
                &MonitorProvisioningOptions {
                    snmp_enabled: payload.snmp_enabled,
                    interval_seconds: None,
                },
            )
            .await?;

            match payload.agent {
                PeerAgent::Existing(agent_id) => {
                    let agent = registration::attachable(&txn, agent_id).await?;
                    registration::attach_to_device(&txn, agent, device.id, &agent_policy).await?;
                }
                PeerAgent::New => {
                    registration::create_for_device(
                        &txn,
                        &payload.name,
                        payload.site_id,
                        device.id,
                        &agent_policy,
                    )
                    .await?;
                }
                PeerAgent::None => {}
            }

            txn.commit().await?;
            Ok(peer)
        }
    };

    let peer = match requested_ip {
        Some(ip) => match provision(ip, true).await {
            Ok(peer) => peer,
            Err(AppError::Internal(error))
                if error
                    .downcast_ref::<DbErr>()
                    .is_some_and(is_unique_violation) =>
            {
                return Err(AppError::conflict(format!(
                    "O endereço {ip} já está em uso nesta rede"
                )));
            }
            Err(other) => return Err(other),
        },
        None => {
            ip_allocator::allocate(db, server.network_id, &network.cidr, &[], |ip| {
                provision(ip, false)
            })
            .await?
        }
    };

    server_service::apply_configuration(db, server.id).await?;

    client_key_store().put(secret_key(peer.id), key_pair.private_key.clone());
    let bundle = load_peer(db, peer.id).await?;
    let artifact = generate_artifact(&bundle, Some(&key_pair.private_key))?;

    Ok(CreatedPeer {
        peer: bundle.peer,
        device: bundle.device,
        artifact,
    })
}

/// Renomeia o dispositivo do peer.
///
/// Existe separado do `PUT /api/devices/:id` de propósito: aquele endpoint
/// sincroniza "o primeiro monitor" do dispositivo, e um peer da VPN tem dois
/// (ping e SNMP) — o SNMP perderia community e versão se caísse ali.
///
/// # Errors
///
/// Propaga validação de nome e erro do banco.
pub async fn rename(
    db: &DatabaseConnection,
    peer_id: i64,
    name: &str,
) -> AppResult<(vpn_peers::Model, Option<devices::Model>)> {
    let renamed = rename_with_previous(db, peer_id, name).await?;
    Ok((renamed.peer, renamed.device))
}

/// Como [`rename`], devolvendo o estado anterior do peer para auditoria.
///
/// # Errors
///
/// Propaga validação de nome e erro do banco.
pub async fn rename_with_previous(
    db: &DatabaseConnection,
    peer_id: i64,
    name: &str,
) -> AppResult<RenamedPeer> {
    let new_name = name.trim();
    if new_name.is_empty() {
        return Err(AppError::business_rule("Informe o nome do dispositivo"));
    }

    let bundle = load_peer(db, peer_id).await?;
    let previous = bundle.peer.clone();
    let Some(device) = bundle.device.clone() else {
        return Ok(RenamedPeer {
            previous,
            peer: bundle.peer,
            device: None,
        });
    };
    let previous_name = device.name.clone();
    if previous_name == new_name {
        return Ok(RenamedPeer {
            previous,
            peer: bundle.peer,
            device: Some(device),
        });
    }

    let txn = begin_write(db).await?;
    let mut active: devices::ActiveModel = device.into();
    active.name = Set(new_name.to_string());
    let device = active.update(&txn).await?;

    // Só acompanha os monitores que ainda usam o nome gerado no
    // provisionamento — um monitor renomeado à mão continua como está.
    let monitors_of_device = monitors::Entity::find()
        .filter(monitors::Column::DeviceId.eq(device.id))
        .all(&txn)
        .await?;
    for monitor in monitors_of_device {
        let Some(prefix) = monitor_provisioner::generated_name_prefix(&monitor.r#type) else {
            continue;
        };
        if monitor.name != format!("{prefix} {previous_name}") {
            continue;
        }
        let mut active: monitors::ActiveModel = monitor.into();
        active.name = Set(format!("{prefix} {new_name}"));
        active.update(&txn).await?;
    }
    txn.commit().await?;

    // O `wg0.conf` traz o nome como comentário de cada peer.
    server_service::apply_configuration(db, bundle.server.id).await?;

    Ok(RenamedPeer {
        previous,
        peer: bundle.peer,
        device: Some(device),
    })
}

/// Gera novo par de chaves e PSK, invalidando imediatamente os anteriores.
///
/// Quando uma `agent_policy` é informada, atualiza antes a política gravada no
/// agente vinculado para que o novo script já saia com ela.
///
/// # Errors
///
/// Propaga erro de cifra, validação de política e de banco.
pub async fn rotate_keys(
    db: &DatabaseConnection,
    peer_id: i64,
    agent_policy: Option<&InstallPolicyView>,
) -> AppResult<(vpn_peers::Model, GeneratedArtifact)> {
    let rotated = rotate_keys_with_previous(db, peer_id, agent_policy).await?;
    Ok((rotated.peer, rotated.artifact))
}

/// Como [`rotate_keys`], devolvendo o estado anterior do peer para auditoria.
///
/// # Errors
///
/// Propaga erro de cifra, validação de política e de banco.
pub async fn rotate_keys_with_previous(
    db: &DatabaseConnection,
    peer_id: i64,
    agent_policy: Option<&InstallPolicyView>,
) -> AppResult<RotatedPeer> {
    let bundle = load_peer(db, peer_id).await?;
    let previous = bundle.peer.clone();
    let policy = match (agent_policy, bundle.agent.as_ref()) {
        (Some(view), Some(_)) => Some(InstallPolicy::from_view(view)?),
        _ => None,
    };
    let key_pair = generate_key_pair();

    let peer = {
        let txn = begin_write(db).await?;
        if let (Some(policy), Some(agent)) = (policy.as_ref(), bundle.agent.as_ref()) {
            registration::save_policy(&txn, agent.id, policy).await?;
        }
        let mut active: vpn_peers::ActiveModel = bundle.peer.clone().into();
        active.public_key = Set(key_pair.public_key.clone());
        active.set_preshared_key(Some(&generate_preshared_key()))?;
        // A telemetria era da chave anterior: mantida, o túnel que acabou de
        // cair seguiria "conectado" por minutos e depois alertaria uma queda.
        active.last_handshake_at = Set(None);
        active.last_seen_at = Set(None);
        active.bytes_rx = Set(0);
        active.bytes_tx = Set(0);
        let peer = active.update(&txn).await?;
        txn.commit().await?;
        peer
    };

    server_service::apply_configuration(db, bundle.server.id).await?;

    client_key_store().put(secret_key(peer.id), key_pair.private_key.clone());
    let bundle = load_peer(db, peer.id).await?;
    let artifact = generate_artifact(&bundle, Some(&key_pair.private_key))?;

    Ok(RotatedPeer {
        previous,
        peer: bundle.peer,
        artifact,
    })
}

/// Atualiza a política de `AGENT_ALLOW` gravada no agente do peer e reestampa
/// o script Bash usando o mesmo código e o `.conf` já entregues à tela — sem
/// tocar no cofre de chaves privadas nem emitir código novo.
///
/// # Errors
///
/// Propaga validação do código/política/configuração, conflito de chave já
/// consumida ou ausência de agente no peer.
pub async fn restamp_agent_policy(
    db: &DatabaseConnection,
    peer_id: i64,
    enroll_code: &str,
    policy_view: &InstallPolicyView,
    conf_content: &str,
) -> AppResult<(ArtifactAgentInstall, Vec<ArtifactVariant>)> {
    let enroll_code = enrollment::validate_code(enroll_code)?.to_string();
    let trimmed_conf = conf_content.trim();
    if trimmed_conf.is_empty() || conf_content.len() > MAX_CONF_BYTES {
        return Err(AppError::validation("Configuração WireGuard inválida"));
    }
    if conf_content.contains(PRIVATE_KEY_UNAVAILABLE) {
        return Err(AppError::conflict(
            "A chave privada deste dispositivo já foi entregue. Rotacione as chaves para gerar um novo script.",
        ));
    }
    let policy = InstallPolicy::from_view(policy_view)?;
    let bundle = load_peer(db, peer_id).await?;
    if bundle.peer.device_profile != "linux" {
        return Err(AppError::business_rule(
            "Apenas o perfil Linux possui instalação automática do agente",
        ));
    }
    let Some(agent) = bundle.agent.as_ref() else {
        return Err(AppError::business_rule(
            "Este dispositivo VPN não possui agente remoto vinculado",
        ));
    };
    registration::save_policy(db, agent.id, &policy).await?;

    let server_vpn_address = server_service::server_address(&bundle.network)?.to_string();
    let policy_out = policy.view();
    let agent_install = AgentInstall {
        server_url: tunnel_server_url(&server_vpn_address),
        enroll_code: enroll_code.clone(),
        allow: policy.allow_env(),
        database_targets: policy.database_targets_env(),
        policy: policy_out.clone(),
    };
    let context = build_context_with_agent(
        &bundle,
        server_vpn_address,
        Some("PRESENT_IN_CONF"),
        Some(agent_install),
    )?;
    let variant = linux_bash_variant(&context, conf_content);
    Ok((
        ArtifactAgentInstall {
            enroll_code,
            policy: policy_out,
        },
        vec![variant],
    ))
}

/// Artefato de configuração do peer.
///
/// A chave privada só aparece na primeira leitura após criação/rotação; depois
/// vem o placeholder (matriz de paridade #33).
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn build_artifact(db: &DatabaseConnection, peer_id: i64) -> AppResult<GeneratedArtifact> {
    let bundle = load_peer(db, peer_id).await?;
    let private_key = client_key_store().consume(&secret_key(peer_id));
    generate_artifact(&bundle, private_key.as_deref())
}

/// Artefato exclusivo para QR Code: valida o suporte do perfil **antes** de
/// consumir a chave privada do cofre, para que uma chamada acidental a
/// `/qrcode` num perfil Linux/MikroTik nunca queime a chave de uso único.
///
/// # Errors
///
/// `BusinessRule` (400) para perfis sem QR Code; erro do banco.
pub async fn build_qr_artifact(
    db: &DatabaseConnection,
    peer_id: i64,
) -> AppResult<GeneratedArtifact> {
    let bundle = load_peer(db, peer_id).await?;
    let generator = registry::resolve(&bundle.peer.device_profile)?;
    if !generator.supports_qr_code() {
        return Err(AppError::business_rule(format!(
            "O perfil {} não utiliza QR Code — copie o script gerado.",
            generator.label()
        )));
    }
    let private_key = client_key_store().consume(&secret_key(peer_id));
    Ok(generator.generate(&build_context(&bundle, private_key.as_deref())?))
}

/// Regras de firewall do perfil — usadas no diagnóstico "não responde ao ping".
///
/// # Errors
///
/// Propaga erro do banco e perfil desconhecido.
pub async fn firewall_hints(
    db: &DatabaseConnection,
    peer_id: i64,
) -> AppResult<(String, &'static str, String)> {
    let bundle = load_peer(db, peer_id).await?;
    let generator = registry::resolve(&bundle.peer.device_profile)?;
    let context = build_context(&bundle, None)?;
    Ok((
        bundle.peer.device_profile.clone(),
        generator.label(),
        generator.firewall_hints(&context),
    ))
}

/// O dispositivo de um peer.
///
/// # Errors
///
/// `NotFound` para um peer que não existe, ou erro do banco.
pub async fn device_id_of(db: &DatabaseConnection, peer_id: i64) -> AppResult<i64> {
    vpn_peers::Entity::find_by_id(peer_id)
        .one(db)
        .await?
        .map(|peer| peer.device_id)
        .ok_or_else(|| AppError::not_found("Peer da VPN não encontrado"))
}

/// Revoga o peer, remove o dispositivo (liberando o IP) e reescreve o
/// `wg0.conf`. Devolve o peer revogado para auditoria.
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn revoke(db: &DatabaseConnection, peer_id: i64) -> AppResult<vpn_peers::Model> {
    let bundle = load_peer(db, peer_id).await?;
    let device_id = bundle.peer.device_id;

    // Remove o dispositivo antes do peer: se a limpeza do dispositivo falhar,
    // o peer continua visível para nova tentativa em vez de deixar o IP preso
    // para sempre em `devices` (matriz de paridade #41). Com FK `ON DELETE
    // CASCADE`, o peer cai junto; o `delete_by_id` abaixo cobre SQLite sem
    // `foreign_keys=ON`.
    ResourceCleanupService::delete_device(db, device_id).await?;
    vpn_peers::Entity::delete_by_id(peer_id).exec(db).await?;

    client_key_store().consume(&secret_key(peer_id));
    server_service::apply_configuration(db, bundle.server.id).await?;
    Ok(bundle.peer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    fn bundle(endpoint: Option<&str>, device: Option<devices::Model>) -> PeerBundle {
        let now = Utc::now();
        PeerBundle {
            snmp_credentials: device
                .as_ref()
                .filter(|device| device.snmp_enabled)
                .map(|_| {
                    snmp_credentials::SnmpCredentials::community(
                        snmp_credentials::SnmpVersion::V2c,
                        "netmon",
                    )
                }),
            peer: vpn_peers::Model {
                id: 1,
                vpn_server_id: 1,
                device_id: 1,
                public_key: "PUB".into(),
                preshared_key_encrypted: None,
                device_profile: "linux".into(),
                persistent_keepalive: 25,
                last_handshake_at: None,
                last_seen_at: None,
                bytes_rx: 0,
                bytes_tx: 0,
                enabled: true,
                last_connection_status: None,
                created_at: now.into(),
                updated_at: now.into(),
                expires_at: None,
                suspended_at: None,
                paused_monitor_ids: None,
                resumed_at: None,
            },
            device,
            agent: None,
            server: vpn_servers::Model {
                id: 1,
                network_id: 1,
                interface_name: "wg0".into(),
                listen_port: 51_820,
                public_endpoint: endpoint.map(ToString::to_string),
                public_key: "SERVER-PUB".into(),
                private_key_encrypted: String::new(),
                allow_peer_to_peer: false,
                mtu: 1_420,
                dns_servers: None,
                active: true,
                last_synced_at: None,
                created_at: now.into(),
                updated_at: now.into(),
            },
            network: networks::Model {
                id: 1,
                site_id: None,
                probe_id: None,
                name: "VPN WireGuard".into(),
                cidr: "10.8.0.0/24".into(),
                gateway: Some("10.8.0.1".into()),
                vlan: None,
                dns_servers: None,
                scan_enabled: false,
                scan_interval: 3_600,
                active: true,
                last_scan_at: None,
                next_scan_at: None,
                created_at: now.into(),
                updated_at: now.into(),
            },
        }
    }

    fn device(name: &str, snmp: bool) -> devices::Model {
        let now = Utc::now();
        devices::Model {
            id: 1,
            site_id: None,
            network_id: Some(1),
            parent_id: None,
            ip_address: Some("10.8.0.11".into()),
            name: name.into(),
            r#type: "host".into(),
            vendor: None,
            model: None,
            serial_number: None,
            description: None,
            is_monitored: true,
            snmp_enabled: snmp,
            snmp_profile_id: None,
            snmp_poll_interval_seconds: 60,
            access_mode: Some("vpn".into()),
            operating_system: Some("routeros".into()),
            syslog_server_address: None,
            system_key: None,
            link_interface_id: None,
            link_interface_name: None,
            firmware_version: None,
            observed_os: None,
            observed_os_source: None,
            observed_os_reason: None,
            status: "unknown".into(),
            last_seen_at: None,
            created_at: now.into(),
            updated_at: now.into(),
        }
    }

    #[test]
    fn sem_chave_em_memoria_o_contexto_traz_o_placeholder() {
        let context = build_context(
            &bundle(Some("vpn.exemplo"), Some(device("filial", false))),
            None,
        )
        .unwrap();
        assert_eq!(context.client_private_key, PRIVATE_KEY_UNAVAILABLE);
        assert!(context.private_key_consumed());
    }

    #[test]
    fn endpoint_ausente_vira_placebo_legivel_e_nao_string_vazia() {
        // Um `Endpoint = :51820` no `.conf` faz o cliente falhar sem explicar.
        let context = build_context(&bundle(None, Some(device("filial", false))), None).unwrap();
        assert_eq!(context.endpoint_host, ENDPOINT_PLACEHOLDER);
        let vazio = build_context(&bundle(Some(""), Some(device("filial", false))), None).unwrap();
        assert_eq!(vazio.endpoint_host, ENDPOINT_PLACEHOLDER);
    }

    #[test]
    fn o_contexto_carrega_o_snmp_do_dispositivo() {
        let context = build_context(
            &bundle(Some("vpn.exemplo"), Some(device("filial", true))),
            None,
        )
        .unwrap();
        assert!(context.snmp_enabled);
        assert_eq!(context.community(), "netmon");
    }

    #[test]
    fn peer_sem_dispositivo_ainda_gera_contexto_utilizavel() {
        // O device pode ter sumido por uma limpeza manual: o artefato precisa
        // continuar montável para o operador conseguir revogar o peer.
        let context = build_context(&bundle(Some("vpn.exemplo"), None), None).unwrap();
        assert_eq!(context.peer_name, "peer-1");
        assert_eq!(context.peer_ip_address, "");
        assert!(!context.snmp_enabled);
    }
}
