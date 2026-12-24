//! Cadastro de dispositivos e recursos dependentes.

use std::collections::{HashMap, HashSet};

use axum::{
    extract::Query,
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
};
use loco_rs::prelude::*;
use sea_orm::{
    sea_query::Expr, ActiveModelTrait, ColumnTrait, EntityTrait, ExprTrait, QueryFilter,
    QueryOrder, QuerySelect, Set,
};

use netmonitor_core::devices::snmp_cadence::{
    sync_monitor_intervals, DEFAULT_SNMP_POLL_INTERVAL_SECONDS,
};
use netmonitor_core::devices::snmp_credentials;
use netmonitor_core::network_tools::neighbor_cache::normalize_mac;

use crate::{
    dtos::{
        devices::{
            DeviceEventItem, DeviceMetricItem, DevicePresenterItem, NetworkRef, ParentRef, SiteRef,
        },
        resources::{BatchParentInput, DeviceInput, DeviceMetricsQuery, PaginationQuery},
    },
    models::{
        _entities::{
            alert_events, device_interfaces, discovery_results, metrics as metrics_entity,
            vpn_peers,
        },
        devices, monitors, networks, sites,
    },
    services::{
        alerts::recovery::{close_for_removal, Removal},
        audit::{
            AuditAction, AuditActor, AuditChanges, AuditEntryInput, AuditService, ResourceType,
        },
        devices::{
            access::{AccessContext, AccessMode},
            capabilities, identify as identify_service,
            system_device::{self, ProposedIdentity},
            systems, tunnel_address,
        },
        events::EventBus,
        maintenance::resource_cleanup::ResourceCleanupService,
        monitoring::{
            ip_reconciliation,
            presenter::{present_monitors, RECENT_RESULTS_LIMIT},
            reachability,
        },
        shared::{
            cidr::Ipv4Cidr,
            errors::{AppError, AppResult},
            pagination::{paginate, MaybePaged},
        },
    },
};
use netmonitor_core::devices::vpn_peer::VpnPeerResponse;

/// Serialização canônica de um dispositivo para a API.
///
/// É `pub(crate)` porque as telas de VPN devolvem o mesmo objeto dentro de
/// `{peer, device}` (§7.13). Duplicar a lista de campos lá faria as duas
/// versões divergirem no primeiro campo novo — e o `Model` do `sea-orm`
/// serializa em `snake_case`, o que quebraria o contrato camelCase da §5.1.
pub(crate) async fn present(
    db: &sea_orm::DatabaseConnection,
    device: devices::Model,
) -> AppResult<DevicePresenterItem> {
    present_many(db, vec![device], VpnLink::Include)
        .await?
        .pop()
        .ok_or_else(|| AppError::not_found("Dispositivo não encontrado"))
}

/// Serializa um dispositivo **sem** o vínculo de VPN.
///
/// É o que as telas de VPN usam: lá o peer já é o contexto que envolve o
/// dispositivo, e repeti-lo dentro dele seria devolver a mesma informação duas
/// vezes em profundidades diferentes — além de custar uma consulta por linha
/// para produzir o que a tela não lê. O `VpnPeerDeviceView` dos bindings nunca
/// declarou este campo; até aqui ele viajava como um `null` que ninguém pediu.
pub async fn present_for_vpn(
    db: &sea_orm::DatabaseConnection,
    device: devices::Model,
) -> AppResult<DevicePresenterItem> {
    present_many(db, vec![device], VpnLink::Omit)
        .await?
        .pop()
        .ok_or_else(|| AppError::not_found("Dispositivo não encontrado"))
}

/// Se o objeto devolvido carrega o peer de VPN do dispositivo.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum VpnLink {
    Include,
    Omit,
}

/// Serializa vários dispositivos com um número **fixo** de consultas.
///
/// A versão anterior chamava `present` dentro de um `for`, e cada chamada abria
/// até duas consultas pontuais (site e pai). Com 300 dispositivos isso era mais
/// de 600 idas ao banco, em série, para montar uma lista. Aqui são três, com
/// `IN (…)`: sites, pais e peers.
pub(crate) async fn present_many(
    db: &sea_orm::DatabaseConnection,
    rows: Vec<devices::Model>,
    vpn: VpnLink,
) -> AppResult<Vec<DevicePresenterItem>> {
    let site_ids: HashSet<i64> = rows.iter().filter_map(|row| row.site_id).collect();
    let parent_ids: HashSet<i64> = rows.iter().filter_map(|row| row.parent_id).collect();
    let device_ids: Vec<i64> = rows.iter().map(|row| row.id).collect();

    let sites: HashMap<i64, String> = if site_ids.is_empty() {
        HashMap::new()
    } else {
        sites::Entity::find()
            .filter(sites::Column::Id.is_in(site_ids))
            .all(db)
            .await?
            .into_iter()
            .map(|row| (row.id, row.name))
            .collect()
    };
    let parents: HashMap<i64, String> = if parent_ids.is_empty() {
        HashMap::new()
    } else {
        devices::Entity::find()
            .filter(devices::Column::Id.is_in(parent_ids))
            .all(db)
            .await?
            .into_iter()
            .map(|row| (row.id, row.name))
            .collect()
    };
    let peers: HashMap<i64, vpn_peers::Model> = if vpn == VpnLink::Omit || device_ids.is_empty() {
        HashMap::new()
    } else {
        vpn_peers::Entity::find()
            .filter(vpn_peers::Column::DeviceId.is_in(device_ids))
            .all(db)
            .await?
            .into_iter()
            .map(|row| (row.device_id, row))
            .collect()
    };
    let tunnel_ranges = if peers.is_empty() {
        HashMap::new()
    } else {
        tunnel_address::server_ranges(db).await?
    };
    let network_ids: HashSet<i64> = rows.iter().filter_map(|row| row.network_id).collect();
    let network_names: HashMap<i64, String> = if network_ids.is_empty() {
        HashMap::new()
    } else {
        networks::Entity::find()
            .filter(networks::Column::Id.is_in(network_ids))
            .all(db)
            .await?
            .into_iter()
            .map(|row| (row.id, row.name))
            .collect()
    };
    let macs = mac_addresses(db, rows.iter().map(|row| row.id).collect()).await?;
    // Três consultas fixas, independentes do tamanho da lista — pelo mesmo
    // motivo das de cima. A forma de acesso deduzida acompanha todo dispositivo
    // porque é ela que a tela mostra na opção "Automático": esconder a conclusão
    // do sistema faria o operador declarar no escuro.
    let acessos = AccessContext::load(db).await?;

    Ok(rows
        .into_iter()
        .map(|device| {
            let mut item = corpo(
                &device,
                device.site_id.and_then(|id| sites.get(&id)),
                device.parent_id.and_then(|id| parents.get(&id)),
                &acessos,
            );
            item.network = device
                .network_id
                .and_then(|id| Some((id, network_names.get(&id)?)))
                .map(|(id, name)| NetworkRef {
                    id: Some(id),
                    name: name.clone(),
                });
            item.mac_address = macs.get(&device.id).cloned();
            if vpn == VpnLink::Include {
                let peer_val = peers
                    .get(&device.id)
                    .map_or(serde_json::Value::Null, |row| {
                        let mut peer = serde_json::to_value(VpnPeerResponse::from(row))
                            .unwrap_or(serde_json::Value::Null);
                        if let (Some(fields), Some(range)) =
                            (peer.as_object_mut(), tunnel_ranges.get(&row.vpn_server_id))
                        {
                            fields.insert("networkCidr".into(), serde_json::json!(range));
                        }
                        peer
                    });
                item.vpn_peer = Some(peer_val);
            }
            item
        })
        .collect())
}

/// O MAC de cada dispositivo: o do cadastro (linha sem índice SNMP) ou, sem
/// ele, o da porta de menor índice.
async fn mac_addresses(
    db: &sea_orm::DatabaseConnection,
    device_ids: Vec<i64>,
) -> AppResult<HashMap<i64, String>> {
    if device_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let mut rows = device_interfaces::Entity::find()
        .select_only()
        .column(device_interfaces::Column::DeviceId)
        .column(device_interfaces::Column::SnmpIndex)
        .column(device_interfaces::Column::MacAddress)
        .filter(device_interfaces::Column::DeviceId.is_in(device_ids))
        .filter(device_interfaces::Column::MacAddress.is_not_null())
        .into_tuple::<(i64, Option<i32>, Option<String>)>()
        .all(db)
        .await?;
    // `None` ordena antes de qualquer índice.
    rows.sort_by_key(|(device_id, index, _)| (*device_id, *index));
    let mut macs = HashMap::new();
    for (device_id, _, mac) in rows {
        if let Some(mac) = mac.as_deref().and_then(normalize_mac) {
            macs.entry(device_id).or_insert(mac);
        }
    }
    Ok(macs)
}

fn corpo(
    device: &devices::Model,
    site_name: Option<&String>,
    parent_name: Option<&String>,
    acessos: &AccessContext,
) -> DevicePresenterItem {
    let site = site_name.cloned().map(|name| SiteRef {
        id: device.site_id,
        name,
    });
    let parent = parent_name.cloned().map(|name| ParentRef {
        id: device.parent_id,
        name,
    });
    // Três campos, e os três precisam existir separados: `accessMode` é o que o
    // operador declarou (nulo quando ele escolheu "automático"), o `effective` é
    // o que o sistema vai usar de fato, e o `reason` é por quê. Devolver só o
    // efetivo faria a tela mostrar uma dedução no lugar onde o operador espera
    // ver a própria escolha — e ele nunca conseguiria voltar para o automático,
    // porque não teria como saber que já não estava nele.
    let acesso = acessos.resolve(device);
    // Mesma separação do acesso: `operatingSystem` é o que o operador declarou
    // (nulo no automático) e `effectiveOperatingSystem` é o que vale hoje. A
    // dedução aqui é a barata — do texto livre do cadastro, sem rede: consultar
    // o `sysDescr` por SNMP de cada linha transformaria listar dispositivos numa
    // varredura. Quem precisa da versão com SNMP é a tela de ativação de log, e
    // ela pede um dispositivo de cada vez.
    let sistema = systems::detect(&systems::Evidence::from_device(device));
    DevicePresenterItem {
        id: device.id,
        site_id: device.site_id,
        network_id: device.network_id,
        parent_id: device.parent_id,
        ip_address: device.ip_address.clone(),
        name: device.name.clone(),
        device_type: device.r#type.clone(),
        vendor: device.vendor.clone(),
        model: device.model.clone(),
        serial_number: device.serial_number.clone(),
        description: device.description.clone(),
        is_monitored: device.is_monitored,
        snmp_enabled: device.snmp_enabled,
        snmp_profile_id: device.snmp_profile_id,
        snmp_poll_interval_seconds: device.snmp_poll_interval_seconds,
        status: device.status.clone(),
        access_mode: device.access_mode.clone(),
        effective_access_mode: acesso.mode.id().to_string(),
        access_mode_reason: acesso.reason,
        access_mode_declared: acesso.declared,
        operating_system: device.operating_system.clone(),
        effective_operating_system: sistema.system.id.to_string(),
        operating_system_source: sistema.source.to_string(),
        operating_system_reason: sistema.reason,
        last_seen_at: device.last_seen_at.map(|v| v.to_rfc3339()),
        created_at: device.created_at.to_rfc3339(),
        updated_at: device.updated_at.to_rfc3339(),
        site,
        parent,
        network: None,
        mac_address: None,
        system_key: device.system_key.clone(),
        is_system: system_device::is_protected(device),
        link_interface_id: device.link_interface_id,
        link_interface_name: device.link_interface_name.clone(),
        vpn_peer: None,
    }
}

/// Lê a forma de acesso vinda da tela.
fn access_mode_declarado(bruto: Option<&str>, atual: Option<String>) -> AppResult<Option<String>> {
    let Some(texto) = bruto else {
        return Ok(atual);
    };
    Ok(AccessMode::parse(texto)
        .map_err(AppError::validation)?
        .map(|modo| modo.id().to_owned()))
}

/// Mesma semântica de [`access_mode_declarado`], para o sistema do equipamento.
fn sistema_declarado(bruto: Option<&str>, atual: Option<String>) -> AppResult<Option<String>> {
    let Some(texto) = bruto else {
        return Ok(atual);
    };
    Ok(systems::parse(texto)
        .map_err(AppError::validation)?
        .map(|sistema| sistema.id.to_owned()))
}

fn require_name_type(input: &DeviceInput) -> AppResult<(&str, &str)> {
    let name = input
        .name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .ok_or_else(|| AppError::validation("Nome do dispositivo é obrigatório"))?;
    if name.contains('\n') || name.contains('\r') {
        return Err(AppError::validation(
            "Nome do dispositivo não pode conter quebra de linha",
        ));
    }
    let kind = input
        .device_type
        .as_deref()
        .map(str::trim)
        .filter(|kind| !kind.is_empty())
        .ok_or_else(|| AppError::validation("Tipo do dispositivo é obrigatório"))?;
    if kind.contains('\n') || kind.contains('\r') {
        return Err(AppError::validation(
            "Tipo do dispositivo não pode conter quebra de linha",
        ));
    }
    if let Some(ip) = input
        .ip_address
        .as_deref()
        .map(str::trim)
        .filter(|ip| !ip.is_empty())
    {
        if ip.parse::<std::net::IpAddr>().is_err() {
            return Err(AppError::validation(format!(
                "Endereço IP inválido: '{ip}'"
            )));
        }
    }
    Ok((name, kind))
}

/// Mantém o ping do dispositivo coerente com o cadastro.
///
/// Na edição (`previous`), só o que **mudou** é levado ao monitor: ligar ou
/// desligar o monitoramento, o endereço e o nome. O que o operador ajustou no
/// próprio monitor não é desfeito por salvar uma descrição.
async fn sync_device_monitor(
    db: &sea_orm::DatabaseConnection,
    device: &devices::Model,
    previous: Option<&devices::Model>,
) -> AppResult<()> {
    let address_changed = previous.is_some_and(|old| old.ip_address != device.ip_address);
    if let (true, Some(old_ip), Some(new_ip)) = (
        address_changed,
        previous.and_then(|old| old.ip_address.as_deref()),
        device.ip_address.as_deref(),
    ) {
        ip_reconciliation::retarget_monitors(db, device.id, old_ip, new_ip).await?;
    }
    let existing = monitors::Entity::find()
        .filter(monitors::Column::DeviceId.eq(device.id))
        .filter(monitors::Column::Type.eq("ping"))
        .order_by_asc(monitors::Column::Id)
        .one(db)
        .await?;
    // Quem decide é o domínio, não este controller: o dispositivo do sistema
    // não é alcançado pela rede, e um dispositivo sem endereço não tem alvo a
    // checar. Nos dois casos, um ping provisionado aqui só poderia falhar —
    // era daqui que nascia o monitor com o **nome exibido** como host.
    let host = reachability::auto_target(device)
        .filter(|_| reachability::ensure_allowed_for_device(device, "ping").is_ok());

    let toggled = previous.is_none_or(|old| old.is_monitored != device.is_monitored);
    let Some(row) = existing else {
        // Na edição, só ligar o monitoramento ou mudar o endereço cria o ping:
        // o que o operador excluiu não volta por salvar uma descrição.
        if let Some(host) = host.filter(|_| device.is_monitored && (toggled || address_changed)) {
            monitors::ActiveModel {
                device_id: Set(Some(device.id)),
                r#type: Set("ping".into()),
                name: Set(format!("Ping {}", device.name)),
                configuration: Set(serde_json::json!({ "host": host })),
                interval_seconds: Set(60),
                timeout_seconds: Set(10),
                retry_count: Set(3),
                enabled: Set(true),
                status: Set("unknown".into()),
                ..Default::default()
            }
            .insert(db)
            .await?;
        }
        return Ok(());
    };

    // Ganhou um endereço que não tinha: o ping parado por falta de alvo volta.
    // O que está ligado mede um alvo que o operador escolheu, e fica com ele.
    let gained_address = address_changed
        && !row.enabled
        && host.is_some()
        && previous.and_then(reachability::auto_target).is_none();
    let mut configuration = row.configuration.clone();
    if let (true, Some(host), Some(fields)) = (gained_address, &host, configuration.as_object_mut())
    {
        fields.insert("host".into(), serde_json::json!(host));
    }
    let blocked = reachability::ensure_allowed_for_device(device, "ping").is_err();
    // Perdeu o endereço que o ping media. Um ping de alvo próprio (o nome de um
    // site, num dispositivo que nunca teve IP) continua valendo.
    let lost_target = address_changed
        && host.is_none()
        && row.configuration.get("host").and_then(|host| host.as_str())
            == previous.and_then(|old| old.ip_address.as_deref());
    let enabled = if blocked || lost_target {
        false
    } else if host.is_none() {
        // Sem endereço não há alvo automático a ligar; desligar vale sempre.
        row.enabled && (device.is_monitored || !toggled)
    } else if toggled || (gained_address && device.is_monitored) {
        device.is_monitored
    } else {
        row.enabled
    };
    let name = match previous {
        Some(old) if row.name == format!("Ping {}", old.name) => format!("Ping {}", device.name),
        _ => row.name.clone(),
    };
    // Desligar o monitoramento é uma escolha mesmo com o ping já parado: o
    // horário nulo a registra, e quem o tinha pausado não o religa. O mesmo
    // para o ping que ficou sem o que medir.
    let turned_off =
        (blocked || lost_target || (toggled && !device.is_monitored)) && row.next_run_at.is_some();
    if enabled == row.enabled
        && name == row.name
        && configuration == row.configuration
        && !turned_off
    {
        return Ok(());
    }
    let mut active: monitors::ActiveModel = row.into();
    active.enabled = Set(enabled);
    active.name = Set(name);
    active.configuration = Set(configuration);
    if turned_off {
        active.next_run_at = Set(None);
    }
    active.update(db).await?;
    Ok(())
}

/// O MAC que veio da tela: `None` não mexe, `Some(None)` apaga.
fn declared_mac(input: Option<&str>) -> AppResult<Option<Option<String>>> {
    match input.map(str::trim) {
        None => Ok(None),
        Some("") => Ok(Some(None)),
        Some(text) => normalize_mac(text)
            .map(|mac| Some(Some(mac)))
            .ok_or_else(|| {
                AppError::validation(format!(
                    "Endereço MAC inválido: '{text}'. Use o formato aa:bb:cc:dd:ee:ff"
                ))
            }),
    }
}

/// Grava, troca ou apaga o MAC do cadastro. As portas lidas por SNMP (com
/// índice) têm o MAC delas e não são tocadas.
async fn save_device_mac(
    db: &sea_orm::DatabaseConnection,
    device_id: i64,
    mac: Option<String>,
) -> AppResult<()> {
    let rows = device_interfaces::Entity::find()
        .filter(device_interfaces::Column::DeviceId.eq(device_id))
        .filter(device_interfaces::Column::MacAddress.is_not_null())
        .order_by_asc(device_interfaces::Column::Id)
        .all(db)
        .await?;
    // O de uma porta já lida (o que a tela mostra e devolve igual) não vira um
    // segundo registro.
    let mut pending = mac.filter(|mac| {
        !rows.iter().any(|row| {
            row.snmp_index.is_some()
                && row.mac_address.as_deref().and_then(normalize_mac).as_ref() == Some(mac)
        })
    });
    for row in rows.into_iter().filter(|row| row.snmp_index.is_none()) {
        let next = pending.take();
        if row.mac_address != next {
            let mut active: device_interfaces::ActiveModel = row.into();
            active.mac_address = Set(next);
            active.update(db).await?;
        }
    }
    if let Some(mac) = pending {
        crate::services::monitoring::ip_reconciliation::associate_device_mac(db, device_id, &mac)
            .await?;
    }
    Ok(())
}

/// O endereço gravado a partir do que veio da tela: ausente mantém o atual,
/// vazio limpa.
fn declared_ip(input: Option<&str>, current: Option<String>) -> Option<String> {
    match input.map(str::trim) {
        None => current,
        Some("") => None,
        Some(ip) => Some(ip.to_owned()),
    }
}

/// Dois dispositivos não dividem o mesmo IP na mesma rede. O índice único do
/// banco já impede; aqui a recusa diz quem está com o endereço.
async fn ensure_ip_is_free(
    db: &sea_orm::DatabaseConnection,
    network_id: Option<i64>,
    ip: Option<&str>,
    except: Option<i64>,
) -> AppResult<()> {
    let (Some(network_id), Some(ip)) = (network_id, ip) else {
        return Ok(());
    };
    let mut query = devices::Entity::find()
        .filter(devices::Column::NetworkId.eq(network_id))
        .filter(devices::Column::IpAddress.eq(ip));
    if let Some(id) = except {
        query = query.filter(devices::Column::Id.ne(id));
    }
    match query.one(db).await? {
        Some(owner) => Err(AppError::conflict(format!(
            "Já existe um dispositivo com o IP {ip} nesta rede: '{}'",
            owner.name
        ))),
        None => Ok(()),
    }
}

fn same_port(a: Option<&str>, b: Option<&str>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
        (a, b) => a == b,
    }
}

async fn interface_by_name(
    db: &sea_orm::DatabaseConnection,
    device_id: i64,
    name: Option<&str>,
) -> AppResult<Option<i64>> {
    let Some(name) = name else {
        return Ok(None);
    };
    Ok(device_interfaces::Entity::find()
        .filter(device_interfaces::Column::DeviceId.eq(device_id))
        .order_by_asc(device_interfaces::Column::Id)
        .all(db)
        .await?
        .into_iter()
        .find(|interface| interface.name.eq_ignore_ascii_case(name))
        .map(|interface| interface.id))
}

/// O pai existe e não descende de nenhum dos dispositivos que o receberiam.
async fn ensure_no_cycle<C: sea_orm::ConnectionTrait>(
    db: &C,
    children: &HashSet<i64>,
    parent_id: i64,
) -> AppResult<()> {
    let mut visited = HashSet::new();
    let mut cursor = Some(parent_id);
    while let Some(ancestor_id) = cursor {
        if children.contains(&ancestor_id) {
            return Err(AppError::validation(
                "A atribuição criaria um ciclo na hierarquia de dispositivos",
            ));
        }
        if !visited.insert(ancestor_id) {
            break;
        }
        let ancestor = devices::Entity::find_by_id(ancestor_id).one(db).await?;
        if ancestor.is_none() && ancestor_id == parent_id {
            return Err(AppError::not_found("Dispositivo pai não encontrado"));
        }
        cursor = ancestor.and_then(|device| device.parent_id);
    }
    Ok(())
}

async fn index(State(ctx): State<AppContext>) -> AppResult<Response> {
    let rows = devices::Entity::find()
        .order_by_asc(devices::Column::Name)
        .all(&ctx.db)
        .await?;
    Ok(format::json(
        present_many(&ctx.db, rows, VpnLink::Include).await?,
    )?)
}

async fn infer_network_and_site(
    db: &sea_orm::DatabaseConnection,
    ip_str: Option<&str>,
    declared_network: Option<i64>,
    declared_site: Option<i64>,
) -> (Option<i64>, Option<i64>) {
    if declared_network.is_some() {
        return (declared_network, declared_site);
    }
    let Some(ip_text) = ip_str.map(str::trim).filter(|s| !s.is_empty()) else {
        return (declared_network, declared_site);
    };
    let Ok(ip) = ip_text.parse::<std::net::Ipv4Addr>() else {
        return (declared_network, declared_site);
    };

    let all_networks = match networks::Entity::find().all(db).await {
        Ok(nets) => nets,
        Err(_) => return (declared_network, declared_site),
    };

    // Faixas podem se sobrepor: primeiro a do site escolhido, depois a mais
    // específica; no empate, a mais antiga.
    let best = all_networks
        .into_iter()
        .filter_map(|net| {
            let range = crate::services::shared::cidr::parse_discovery_cidr(&net.cidr).ok()?;
            let address = range.network_address.parse::<std::net::Ipv4Addr>().ok()?;
            Ipv4Cidr::new(address, range.prefix)
                .contains(ip)
                .then_some((net, range.prefix))
        })
        .max_by_key(|(net, prefix)| {
            let same_site = declared_site.is_some() && net.site_id == declared_site;
            (same_site, *prefix, std::cmp::Reverse(net.id))
        });
    match best {
        Some((net, _)) => (Some(net.id), declared_site.or(net.site_id)),
        None => (declared_network, declared_site),
    }
}

async fn store(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Json(input): Json<DeviceInput>,
) -> AppResult<Response> {
    let (name, kind) = require_name_type(&input)?;
    let name = name.to_string();
    let kind = kind.to_string();
    // A credencial padrão é gravada **no dispositivo**, e não aplicada só na
    // hora de coletar — ver `snmp_credentials::profile_for_device`.
    let snmp_enabled = input.snmp_enabled.unwrap_or(false);
    let snmp_profile_id = snmp_credentials::profile_for_device(
        &ctx.db,
        input.snmp_profile_id.flatten(),
        snmp_enabled,
    )
    .await?;
    let ip_address = declared_ip(input.ip_address.as_deref(), None);
    let (network_id, site_id) = infer_network_and_site(
        &ctx.db,
        ip_address.as_deref(),
        input.network_id.flatten(),
        input.site_id.flatten(),
    )
    .await;
    ensure_ip_is_free(&ctx.db, network_id, ip_address.as_deref(), None).await?;
    let mac_address = declared_mac(input.mac_address.as_deref())?.flatten();
    let row = devices::ActiveModel {
        site_id: Set(site_id),
        network_id: Set(network_id),
        parent_id: Set(input.parent_id.flatten()),
        ip_address: Set(ip_address),
        name: Set(name),
        r#type: Set(kind),
        vendor: Set(input.vendor),
        model: Set(input.model),
        serial_number: Set(input.serial_number),
        description: Set(input.description),
        is_monitored: Set(input.is_monitored.unwrap_or(false)),
        snmp_enabled: Set(snmp_enabled),
        snmp_profile_id: Set(snmp_profile_id),
        snmp_poll_interval_seconds: Set(std::cmp::max(
            input
                .snmp_poll_interval_seconds
                .unwrap_or(DEFAULT_SNMP_POLL_INTERVAL_SECONDS),
            1,
        )),
        access_mode: Set(access_mode_declarado(input.access_mode.as_deref(), None)?),
        operating_system: Set(sistema_declarado(input.operating_system.as_deref(), None)?),
        link_interface_id: Set(if snmp_enabled {
            input.link_interface_id
        } else {
            None
        }),
        link_interface_name: Set(if snmp_enabled {
            input
                .link_interface_name
                .as_deref()
                .map(str::trim)
                .filter(|valor| !valor.is_empty())
                .map(str::to_owned)
        } else {
            None
        }),
        status: Set(input.status.unwrap_or_else(|| "unknown".into())),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await?;
    activate_plugins(&ctx, &row).await;

    if let Some(mac) = mac_address {
        save_device_mac(&ctx.db, row.id, Some(mac)).await?;
    } else if let Some(ip) = &row.ip_address {
        // O mais novo primeiro: o endereço pode ter passado por outro aparelho.
        if let Ok(Some(disc)) = discovery_results::Entity::find()
            .filter(crate::services::monitoring::ip_reconciliation::seen_at(
                ip,
                row.network_id,
            ))
            .filter(discovery_results::Column::MacAddress.is_not_null())
            .order_by_desc(discovery_results::Column::Id)
            .one(&ctx.db)
            .await
        {
            if let Some(mac) = disc.mac_address.as_deref() {
                let _ = crate::services::monitoring::ip_reconciliation::associate_device_mac(
                    &ctx.db, row.id, mac,
                )
                .await;
            }
        }
    }

    sync_device_monitor(&ctx.db, &row, None).await?;
    if let Some(ip) = &row.ip_address {
        discovery_results::Entity::delete_many()
            .filter(crate::services::monitoring::ip_reconciliation::seen_at(
                ip,
                row.network_id,
            ))
            .exec(&ctx.db)
            .await?;
    }

    let _ = AuditService::new(&ctx.db)
        .log(
            AuditActor::from_headers(&headers, &ctx.db)
                .await
                .unwrap_or_default(),
            AuditEntryInput {
                action: AuditAction::Create,
                resource_type: ResourceType::Device,
                resource_id: Some(row.id),
                resource_label: Some(row.name.clone()),
                description: Some(format!(
                    "Dispositivo '{}' ({}) criado",
                    row.name, row.r#type
                )),
                changes: None,
            },
        )
        .await;

    Ok((StatusCode::CREATED, Json(present(&ctx.db, row).await?)).into_response())
}

async fn show(State(ctx): State<AppContext>, Path(id): Path<i64>) -> AppResult<Response> {
    let row = devices::Entity::find_by_id(id)
        .one(&ctx.db)
        .await?
        .ok_or_else(|| AppError::not_found("Dispositivo não encontrado"))?;
    Ok(format::json(present(&ctx.db, row).await?)?)
}

/// Cadastro (ou troca de sistema) liga os plugins que dizem servir a este
/// equipamento. Falhar aqui não desfaz o cadastro.
/// Os plugins são da área Rede: quem os liga é o acesso registrado.
async fn activate_plugins(ctx: &AppContext, device: &devices::Model) {
    if let Some(access) = netmonitor_core::devices::access::from_context(ctx) {
        access.device_saved(ctx, device).await;
    }
}

async fn update(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(input): Json<DeviceInput>,
) -> AppResult<Response> {
    let current = devices::Entity::find_by_id(id)
        .one(&ctx.db)
        .await?
        .ok_or_else(|| AppError::not_found("Dispositivo não encontrado"))?;
    let old_presented = present(&ctx.db, current.clone()).await?;
    let name = input
        .name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or(&current.name)
        .to_string();
    if name.contains('\n') || name.contains('\r') {
        return Err(AppError::validation(
            "Nome do dispositivo não pode conter quebra de linha",
        ));
    }
    let kind = input
        .device_type
        .as_deref()
        .map(str::trim)
        .filter(|kind| !kind.is_empty())
        .unwrap_or(&current.r#type)
        .to_string();
    if kind.contains('\n') || kind.contains('\r') {
        return Err(AppError::validation(
            "Tipo do dispositivo não pode conter quebra de linha",
        ));
    }
    if let Some(ip) = input
        .ip_address
        .as_deref()
        .map(str::trim)
        .filter(|ip| !ip.is_empty())
    {
        if ip.parse::<std::net::IpAddr>().is_err() {
            return Err(AppError::validation(format!(
                "Endereço IP inválido: '{ip}'"
            )));
        }
    }
    let snmp_poll_interval_seconds = std::cmp::max(
        input
            .snmp_poll_interval_seconds
            .unwrap_or(current.snmp_poll_interval_seconds),
        1,
    );
    let site_id = match input.site_id {
        Some(opt) => opt,
        None => current.site_id,
    };
    let network_id = match input.network_id {
        Some(opt) => opt,
        None => current.network_id,
    };
    let ip_address = declared_ip(input.ip_address.as_deref(), current.ip_address.clone());
    let (network_id, site_id) =
        infer_network_and_site(&ctx.db, ip_address.as_deref(), network_id, site_id).await;
    let parent_id = match input.parent_id {
        Some(opt) => opt,
        None => current.parent_id,
    };
    // Regra de negócio, não perfil de acesso: o dispositivo que representa
    // esta instalação não aceita mudança do que sustenta sua identidade.
    system_device::ensure_identity_preserved(
        &current,
        &ProposedIdentity {
            device_type: input
                .device_type
                .as_deref()
                .map(str::trim)
                .filter(|k| !k.is_empty()),
            ip_address: input
                .ip_address
                .as_deref()
                .map(str::trim)
                .filter(|ip| !ip.is_empty()),
            snmp_enabled: input.snmp_enabled,
            network_id,
        },
    )?;
    let mac_address = declared_mac(input.mac_address.as_deref())?;
    let shown_mac = old_presented.mac_address.clone();
    if ip_address != current.ip_address {
        tunnel_address::ensure_new_address_fits(&ctx.db, id, ip_address.as_deref()).await?;
    }
    if ip_address != current.ip_address || network_id != current.network_id {
        ensure_ip_is_free(&ctx.db, network_id, ip_address.as_deref(), Some(id)).await?;
    }
    if let Some(parent_id) = parent_id.filter(|_| parent_id != current.parent_id) {
        ensure_no_cycle(&ctx.db, &HashSet::from([id]), parent_id).await?;
    }
    let access_mode =
        access_mode_declarado(input.access_mode.as_deref(), current.access_mode.clone())?;
    let operating_system = sistema_declarado(
        input.operating_system.as_deref(),
        current.operating_system.clone(),
    )?;
    let snmp_enabled = input.snmp_enabled.unwrap_or(current.snmp_enabled);
    let snmp_profile_id = snmp_credentials::profile_for_device(
        &ctx.db,
        input.snmp_profile_id.unwrap_or(current.snmp_profile_id),
        snmp_enabled,
    )
    .await?;
    let link_interface_name = if !snmp_enabled {
        None
    } else if let Some(ref name) = input.link_interface_name {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    } else {
        current.link_interface_name.clone()
    };
    let link_interface_id = if !snmp_enabled {
        None
    } else if input.link_interface_id.is_some() {
        input.link_interface_id
    } else if input.link_interface_name.is_some()
        && !same_port(
            link_interface_name.as_deref(),
            current.link_interface_name.as_deref(),
        )
    {
        // Só o nome mudou: o id é o da porta com esse nome, ou nenhum até a
        // coleta encontrá-la — nunca o da porta anterior.
        interface_by_name(&ctx.db, id, link_interface_name.as_deref()).await?
    } else {
        current.link_interface_id
    };
    let row = devices::ActiveModel {
        id: Set(current.id),
        site_id: Set(site_id),
        network_id: Set(network_id),
        parent_id: Set(parent_id),
        ip_address: Set(ip_address),
        name: Set(name),
        r#type: Set(kind),
        vendor: Set(input.vendor.or(current.vendor.clone())),
        model: Set(input.model.or(current.model.clone())),
        serial_number: Set(input.serial_number.or(current.serial_number.clone())),
        description: Set(input.description.or(current.description.clone())),
        is_monitored: Set(input.is_monitored.unwrap_or(current.is_monitored)),
        snmp_enabled: Set(snmp_enabled),
        snmp_profile_id: Set(snmp_profile_id),
        snmp_poll_interval_seconds: Set(snmp_poll_interval_seconds),
        access_mode: Set(access_mode),
        operating_system: Set(operating_system),
        link_interface_id: Set(link_interface_id),
        link_interface_name: Set(link_interface_name),
        // Quem escreve o estado é o monitoramento: regravar o lido desfaria uma
        // transição ocorrida no meio da edição.
        status: input.status.map(Set).unwrap_or_default(),
        ..Default::default()
    }
    .update(&ctx.db)
    .await?;

    // O formulário devolve o MAC que recebeu: igual não é edição.
    if let Some(mac) = mac_address.filter(|mac| *mac != shown_mac) {
        save_device_mac(&ctx.db, row.id, mac).await?;
    }

    sync_device_monitor(&ctx.db, &row, Some(&current)).await?;
    if row.operating_system != current.operating_system || row.ip_address != current.ip_address {
        activate_plugins(&ctx, &row).await;
    }
    if row.parent_id != current.parent_id {
        emit_topology_updated(&ctx).await;
    }
    if input.clear_history == Some(true) {
        let logs_db = crate::services::syslog::LogsDb::from_context(&ctx).ok();
        ResourceCleanupService::clear_device_history(
            &ctx.db,
            logs_db.as_ref().map(|l| l.connection()),
            row.id,
        )
        .await?;
    }
    if row.snmp_poll_interval_seconds != current.snmp_poll_interval_seconds {
        sync_monitor_intervals(&ctx.db, row.id, row.snmp_poll_interval_seconds).await?;
    }

    let new_presented = present(&ctx.db, row.clone()).await?;
    let _ = AuditService::new(&ctx.db)
        .log(
            AuditActor::from_headers(&headers, &ctx.db)
                .await
                .unwrap_or_default(),
            AuditEntryInput {
                action: AuditAction::Update,
                resource_type: ResourceType::Device,
                resource_id: Some(row.id),
                resource_label: Some(row.name.clone()),
                description: Some(format!(
                    "Dispositivo '{}' ({}) atualizado",
                    row.name, row.r#type
                )),
                changes: Some(AuditChanges {
                    old: serde_json::to_value(old_presented).ok(),
                    new: serde_json::to_value(new_presented.clone()).ok(),
                }),
            },
        )
        .await;

    Ok(format::json(new_presented)?)
}

async fn destroy(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> AppResult<Response> {
    let row = devices::Entity::find_by_id(id)
        .one(&ctx.db)
        .await?
        .ok_or_else(|| AppError::not_found("Dispositivo não encontrado"))?;
    let old_presented = present(&ctx.db, row.clone()).await?;
    let old_name = row.name.clone();
    let old_type = row.r#type.clone();
    system_device::ensure_deletable(&row)?;
    close_for_removal(&ctx, Removal::Device(id), "Dispositivo removido").await?;
    ResourceCleanupService::delete_device(&ctx.db, id).await?;
    netmonitor_core::routines::cadence::DeviceCadence::from_context(&ctx).forget(id);
    emit_topology_updated(&ctx).await;

    let _ = AuditService::new(&ctx.db)
        .log(
            AuditActor::from_headers(&headers, &ctx.db)
                .await
                .unwrap_or_default(),
            AuditEntryInput {
                action: AuditAction::Delete,
                resource_type: ResourceType::Device,
                resource_id: Some(id),
                resource_label: Some(old_name.clone()),
                description: Some(format!(
                    "Dispositivo '{}' ({}) excluído",
                    old_name, old_type
                )),
                changes: Some(AuditChanges {
                    old: serde_json::to_value(old_presented).ok(),
                    new: None,
                }),
            },
        )
        .await;

    Ok(StatusCode::NO_CONTENT.into_response())
}

/// `GET /api/devices/{id}/capabilities` — o que esta página pode mostrar.
///
/// Uma rota, e não um campo dentro de `GET /devices/{id}`: as capacidades
/// custam algumas contagens e a lista de dispositivos não precisa delas. A
/// página de detalhe pede uma vez, e com a resposta decide **abas e botões** —
/// as duas coisas, pela mesma projeção.
async fn device_capabilities(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
) -> AppResult<Response> {
    let device = devices::Entity::find_by_id(id)
        .one(&ctx.db)
        .await?
        .ok_or_else(|| AppError::not_found("Dispositivo não encontrado"))?;
    Ok(format::json(
        capabilities::for_device(
            &ctx.db,
            netmonitor_core::devices::access::from_context(&ctx).as_deref(),
            &device,
        )
        .await?,
    )?)
}

async fn device_monitors(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
) -> AppResult<Response> {
    devices::Entity::find_by_id(id)
        .one(&ctx.db)
        .await?
        .ok_or_else(|| AppError::not_found("Dispositivo não encontrado"))?;
    let rows = monitors::Entity::find()
        .filter(monitors::Column::DeviceId.eq(id))
        .order_by_asc(monitors::Column::Name)
        .all(&ctx.db)
        .await?;
    Ok(format::json(
        present_monitors(&ctx.db, rows, RECENT_RESULTS_LIMIT).await?,
    )?)
}

fn metric_json(
    row: metrics_entity::Model,
    interface_names: &HashMap<i64, String>,
) -> DeviceMetricItem {
    let interface_name = row
        .interface_id
        .and_then(|interface_id| interface_names.get(&interface_id))
        .cloned();
    DeviceMetricItem {
        id: row.id,
        device_id: row.device_id,
        interface_id: row.interface_id,
        interface_name,
        metric_name: row.name,
        metric_value: row.value,
        unit: row.unit,
        created_at: row.recorded_at.format("%d/%m/%Y %H:%M:%S").to_string(),
        recorded_at: row.recorded_at.to_rfc3339(),
    }
}

async fn metrics(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
    Query(query): Query<DeviceMetricsQuery>,
) -> AppResult<Response> {
    let device = devices::Entity::find_by_id(id)
        .one(&ctx.db)
        .await?
        .ok_or_else(|| AppError::not_found("Dispositivo não encontrado"))?;
    let link_interface_id = device.link_interface_id;
    let link_interface_name = device.link_interface_name.as_deref();

    let interfaces = device_interfaces::Entity::find()
        .filter(device_interfaces::Column::DeviceId.eq(id))
        .all(&ctx.db)
        .await?;
    let interface_names: HashMap<i64, String> = interfaces
        .iter()
        .filter(|interface| {
            interface.admin_status.as_deref() == Some("up")
                || link_interface_id == Some(interface.id)
                || link_interface_name
                    .is_some_and(|name| name.eq_ignore_ascii_case(&interface.name))
        })
        .map(|interface| (interface.id, interface.name.clone()))
        .collect();
    let visible_interface_ids: Vec<i64> = interface_names.keys().copied().collect();
    // Na consulta, antes do limite: filtradas depois, as taxas de um switch
    // com muitas portas tomariam as linhas todas e sobrariam poucos pontos.
    let names: Vec<&str> = query
        .name
        .as_deref()
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .collect();
    let by_name = (!names.is_empty()).then(|| metrics_entity::Column::Name.is_in(names));
    let base = metrics_entity::Entity::find()
        .filter(metrics_entity::Column::DeviceId.eq(id))
        .filter(sea_orm::Condition::all().add_option(by_name))
        .filter(if visible_interface_ids.is_empty() {
            metrics_entity::Column::InterfaceId.is_null()
        } else {
            metrics_entity::Column::InterfaceId
                .is_null()
                .or(metrics_entity::Column::InterfaceId.is_in(visible_interface_ids))
        })
        .order_by_desc(metrics_entity::Column::RecordedAt);
    let body = if let Some(page) = query.page {
        MaybePaged::Page(
            paginate(&ctx.db, base, page, query.limit.unwrap_or(20), |metric| {
                metric_json(metric, &interface_names)
            })
            .await?,
        )
    } else {
        MaybePaged::List(
            base.limit(1000)
                .all(&ctx.db)
                .await?
                .into_iter()
                .map(|metric| metric_json(metric, &interface_names))
                .collect(),
        )
    };
    Ok(format::json(body)?)
}

fn event_json(row: alert_events::Model) -> DeviceEventItem {
    DeviceEventItem {
        id: row.id,
        device_id: row.device_id.unwrap_or_default(),
        event_type: row.status,
        severity: row.severity,
        message: row
            .message
            .unwrap_or_else(|| "Sem mensagem de detalhes".into()),
        created_at: row.created_at.format("%d/%m/%Y %H:%M:%S").to_string(),
        occurred_at: row.created_at.to_rfc3339(),
    }
}

async fn events(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
    Query(query): Query<PaginationQuery>,
) -> AppResult<Response> {
    devices::Entity::find_by_id(id)
        .one(&ctx.db)
        .await?
        .ok_or_else(|| AppError::not_found("Dispositivo não encontrado"))?;
    let base = alert_events::Entity::find()
        .filter(alert_events::Column::DeviceId.eq(id))
        .order_by_desc(alert_events::Column::CreatedAt);
    let body = if let Some(page) = query.page {
        MaybePaged::Page(
            paginate(&ctx.db, base, page, query.limit.unwrap_or(20), event_json).await?,
        )
    } else {
        MaybePaged::List(
            base.limit(50)
                .all(&ctx.db)
                .await?
                .into_iter()
                .map(event_json)
                .collect(),
        )
    };
    Ok(format::json(body)?)
}

/// `POST /api/devices/identify` — descobre o sistema **agora**, e diz como.
///
/// Consulta o SNMP (quando há comunidade) e lê a identificação do servidor SSH,
/// as duas em paralelo. Devolve a evidência crua junto da conclusão: o campo que
/// só afirma "Linux" não tem como ser conferido, e foi exatamente assim que um
/// OpenWrt ficou identificado errado sem ninguém perceber.
///
/// **Não grava nada.** É consulta — quem decide o que fica é o formulário.
async fn identify(
    State(ctx): State<AppContext>,
    Json(entrada): Json<identify_service::IdentifyInput>,
) -> AppResult<Response> {
    Ok(format::json(
        identify_service::identify(&ctx, &entrada).await?,
    )?)
}

/// `GET /api/devices/systems` — o catálogo de sistemas.
///
/// Vem do servidor em vez de ser uma constante duplicada no frontend: são as
/// mesmas entradas que decidem a receita de syslog, o meio de acesso e o perfil
/// da VPN, e uma segunda cópia divergiria na primeira adição.
async fn operating_systems() -> AppResult<Response> {
    Ok(format::json(systems::options())?)
}

/// `GET /api/devices/bandwidth-latency-series` — correlação temporal de banda e latência de ping.
async fn bandwidth_latency_series(
    State(ctx): State<AppContext>,
    Query(query): Query<crate::dtos::devices::BandwidthLatencyQuery>,
) -> AppResult<Response> {
    let res = crate::services::monitoring::bandwidth_latency::calculate_bandwidth_latency_series(
        &ctx.db, query,
    )
    .await?;
    Ok(format::json(res)?)
}

/// `POST /api/devices/batch-parent` — define o dispositivo pai de múltiplos equipamentos em lote.
async fn batch_parent(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Json(input): Json<BatchParentInput>,
) -> AppResult<Response> {
    let mut target_set = HashSet::new();
    let target_ids: Vec<i64> = input
        .device_ids
        .into_iter()
        .filter(|id| input.parent_id != Some(*id) && target_set.insert(*id))
        .collect();
    if target_ids.is_empty() {
        return Ok(format::json(serde_json::json!({ "updatedCount": 0 }))?);
    }

    let txn = crate::services::shared::transaction::begin_write(&ctx.db).await?;

    if let Some(parent_id) = input.parent_id {
        ensure_no_cycle(&txn, &target_set, parent_id).await?;
    }

    let updated_count = devices::Entity::update_many()
        .col_expr(devices::Column::ParentId, Expr::value(input.parent_id))
        .col_expr(devices::Column::UpdatedAt, Expr::value(chrono::Utc::now()))
        .filter(devices::Column::Id.is_in(target_ids))
        .exec(&txn)
        .await?
        .rows_affected;
    txn.commit().await?;

    if updated_count > 0 {
        emit_topology_updated(&ctx).await;
    }

    let _ = AuditService::new(&ctx.db)
        .log(
            AuditActor::from_headers(&headers, &ctx.db)
                .await
                .unwrap_or_default(),
            AuditEntryInput {
                action: AuditAction::Update,
                resource_type: ResourceType::Device,
                resource_id: None,
                resource_label: Some("Lote de Dispositivos".into()),
                description: Some(format!(
                    "Atualizado dispositivo pai de {updated_count} dispositivo(s)"
                )),
                changes: None,
            },
        )
        .await;

    Ok(format::json(
        serde_json::json!({ "updatedCount": updated_count }),
    )?)
}

async fn emit_topology_updated(ctx: &AppContext) {
    if let Ok(bus) = EventBus::from_context(ctx) {
        if let Err(error) = bus
            .publish(&ctx.db, "topology:updated", serde_json::json!({}))
            .await
        {
            tracing::warn!(%error, "falha ao publicar topology:updated");
        }
    }
}

pub fn routes() -> Routes {
    Routes::new()
        .prefix("/devices")
        .add("/", get(index).post(store))
        // Antes de `/{id}`: o `matchit` do axum prioriza segmento literal sobre
        // parâmetro, e um teste garante que a rota não seja engolida.
        .add("/systems", get(operating_systems))
        .add("/identify", post(identify))
        .add("/batch-parent", post(batch_parent))
        .add("/bandwidth-latency-series", get(bandwidth_latency_series))
        .add("/{id}", get(show).put(update).delete(destroy))
        .add("/{id}/capabilities", get(device_capabilities))
        .add("/{id}/monitors", get(device_monitors))
        .add("/{id}/metrics", get(metrics))
        .add("/{id}/events", get(events))
}
