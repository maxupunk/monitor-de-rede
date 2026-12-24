//! Ciclo de vida do servidor WireGuard (§8.10.4).
//!
//! Configuração, chaves e sincronização do `wg0.conf`. A v1 opera com um único
//! servidor (uma interface) — a tabela aceita mais de uma linha para não travar
//! uma evolução futura, mas todo o §7.13 fala no singular.

use std::{
    collections::HashMap,
    net::{Ipv4Addr, Ipv6Addr},
    sync::OnceLock,
};

use chrono::{DateTime, Utc};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, EntityTrait, PaginatorTrait, QueryFilter,
    QueryOrder, Set,
};
use tokio::sync::Mutex;

use netmonitor_core::{
    models::{devices, networks, sites, vpn_peers, vpn_servers},
    shared::{
        errors::{AppError, AppResult},
        text::count_noun,
        transaction::begin_write,
    },
};

use crate::{
    cidr::{first_usable_address, parse_cidr, parse_server_cidr},
    config_builder::{self, PeerEntryInput, ServerInterfaceInput},
    config_writer::{config_file_name, FileConfigSink, VpnConfigSink},
    ip_allocator::is_misplaced,
    key_generator::generate_key_pair,
    peer_status::{self, status_file_name},
};

pub const DEFAULT_VPN_CIDR: &str = "10.8.0.0/24";
pub const DEFAULT_LISTEN_PORT: i32 = 51_820;
pub const DEFAULT_MTU: i32 = 1_420;
pub const DEFAULT_INTERFACE: &str = "wg0";

/// Porta padrão de escuta para o servidor WireGuard.
///
/// Lê `WG_LISTEN_PORT` ou `WG_PORT` do ambiente (permitindo resolver conflitos
/// no modo host do Docker); se não definida ou inválida, cai no padrão 51820.
#[must_use]
pub fn default_listen_port() -> i32 {
    std::env::var("WG_LISTEN_PORT")
        .or_else(|_| std::env::var("WG_PORT"))
        .ok()
        .and_then(|val| val.trim().parse::<i32>().ok())
        .filter(|&p| (1..=65535).contains(&p))
        .unwrap_or(DEFAULT_LISTEN_PORT)
}

/// Payload de `PUT /api/vpn/server`.
#[derive(Debug, Clone, Default)]
pub struct VpnServerPayload {
    pub cidr: Option<String>,
    pub site_id: Option<i64>,
    pub network_id: Option<i64>,
    pub listen_port: Option<i32>,
    pub public_endpoint: Option<String>,
    pub mtu: Option<i32>,
    pub dns_servers: Option<String>,
    pub allow_peer_to_peer: Option<bool>,
    pub active: Option<bool>,
}

/// Estado agregado exibido no painel.
#[derive(Debug, Clone)]
pub struct VpnServerState {
    pub server: Option<vpn_servers::Model>,
    pub cidr: Option<String>,
    pub server_address: Option<String>,
    pub peers_total: usize,
    pub peers_connected: usize,
    pub bytes_rx: i64,
    pub bytes_tx: i64,
    /// A interface WireGuard está no ar? `None` enquanto não dá para afirmar
    /// (ver [`interface_up`]).
    pub interface_up: Option<bool>,
}

/// Idade máxima do `<iface>.status` para a interface contar como no ar. O
/// watcher o republica a cada 5 s e o apaga quando não consegue subi-la.
const STATUS_FRESH_SECONDS: i64 = 60;

/// Tempo que o watcher tem para aplicar uma configuração recém-gravada antes de
/// a tela afirmar que a interface não subiu.
const APPLY_GRACE_SECONDS: i64 = 30;

/// A interface está no ar, pelo sinal que o watcher deixa no volume?
///
/// Sem esta resposta, um watcher parado (ou um host sem `/dev/net/tun`) só
/// aparece como "aguardando conexões", para sempre. `None` com o servidor
/// desativado e logo depois de aplicar uma configuração.
#[must_use]
pub fn interface_up(
    server: &vpn_servers::Model,
    status_at: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> Option<bool> {
    if !server.active {
        return None;
    }
    if status_at.is_some_and(|at| (now - at).num_seconds() <= STATUS_FRESH_SECONDS) {
        return Some(true);
    }
    let just_applied = server
        .last_synced_at
        .is_some_and(|at| (now - at.to_utc()).num_seconds() <= APPLY_GRACE_SECONDS);
    (!just_applied).then_some(false)
}

/// Trava de processo que serializa criações do servidor e reescritas do
/// `wg0.conf`, impedindo que duas mutações concorrentes gravem estado obsoleto
/// ou dupliquem a linha única de `vpn_servers`.
fn config_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

/// Servidor VPN configurado (v1: instância única).
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn find<C: ConnectionTrait>(db: &C) -> AppResult<Option<vpn_servers::Model>> {
    Ok(vpn_servers::Entity::find()
        .order_by_asc(vpn_servers::Column::Id)
        .one(db)
        .await?)
}

/// # Errors
///
/// Devolve 400 quando a VPN ainda não foi configurada — é o que o wizard exibe.
pub async fn find_or_fail<C: ConnectionTrait>(db: &C) -> AppResult<vpn_servers::Model> {
    find(db)
        .await?
        .ok_or_else(|| AppError::business_rule("Servidor VPN ainda não foi configurado"))
}

/// Rede (e portanto CIDR) do servidor.
///
/// # Errors
///
/// Propaga erro do banco; 400 se a rede sumiu.
pub async fn network_of<C: ConnectionTrait>(
    db: &C,
    server: &vpn_servers::Model,
) -> AppResult<networks::Model> {
    networks::Entity::find_by_id(server.network_id)
        .one(db)
        .await?
        .ok_or_else(|| AppError::business_rule("A rede da VPN não existe mais"))
}

/// Endereço do NetMonitor dentro do túnel (primeiro IP utilizável do CIDR).
///
/// # Errors
///
/// Falha quando o CIDR da rede é inválido.
pub fn server_address(network: &networks::Model) -> AppResult<Ipv4Addr> {
    first_usable_address(&network.cidr)
}

fn sink() -> FileConfigSink {
    FileConfigSink::default()
}

/// Traz o `wg show dump` publicado pelo container para dentro do banco.
///
/// Precisa acontecer **antes** de qualquer leitura que exiba status ao
/// operador: o scheduler sincroniza em background, mas quem acabou de abrir a
/// tela não pode depender do próximo ciclo dele para ver o túnel que subiu
/// agora. Falha na leitura do arquivo não derruba a resposta — os dados
/// persistidos seguem válidos, só ficam um ciclo atrasados.
pub async fn sync_telemetry(db: &sea_orm::DatabaseConnection) {
    let Ok(Some(server)) = find(db).await else {
        return;
    };
    if let Err(error) =
        peer_status::sync_peers(db, &sink(), &server.interface_name, server.id).await
    {
        tracing::warn!(%error, "falha ao sincronizar a telemetria dos túneis");
    }
}

/// Cria a rede da VPN quando ainda não existe.
///
/// `networks.site_id` é opcional: usamos o Site informado ou o primeiro
/// cadastrado, e seguimos sem vínculo quando não há nenhum — inventar um Site
/// "Matriz" só para satisfazer a FK poluía a lista de locais de quem nunca
/// cadastrou um.
async fn resolve_network<C: ConnectionTrait>(
    db: &C,
    payload: &VpnServerPayload,
) -> AppResult<networks::Model> {
    let cidr = payload
        .cidr
        .clone()
        .unwrap_or_else(|| DEFAULT_VPN_CIDR.to_string());
    // Valida cedo, antes de qualquer escrita.
    parse_server_cidr(&cidr)?;

    if let Some(network_id) = payload.network_id {
        let existing = networks::Entity::find_by_id(network_id)
            .one(db)
            .await?
            .ok_or_else(|| AppError::not_found("Rede não encontrada"))?;
        let mut active: networks::ActiveModel = existing.into();
        active.cidr = Set(cidr);
        return Ok(active.update(db).await?);
    }

    let site_id = match payload.site_id {
        Some(site_id) => Some(site_id),
        None => sites::Entity::find()
            .order_by_asc(sites::Column::Id)
            .one(db)
            .await?
            .map(|site| site.id),
    };

    Ok(networks::ActiveModel {
        site_id: Set(site_id),
        name: Set("VPN WireGuard".into()),
        cidr: Set(cidr.clone()),
        gateway: Set(Some(first_usable_address(&cidr)?.to_string())),
        scan_enabled: Set(false),
        scan_interval: Set(3_600),
        active: Set(true),
        ..Default::default()
    }
    .insert(db)
    .await?)
}

/// O endereço público vai para o `Endpoint = <host>:<porta>` de todo cliente:
/// uma URL ou uma porta repetida ali gera um script que nenhum aparelho aceita.
fn validate_endpoint_host(host: &str) -> AppResult<()> {
    if host.contains('/') {
        return Err(AppError::validation(
            "Informe só o endereço público, sem http:// nem caminho (ex.: vpn.empresa.com.br).",
        ));
    }
    if let Some(ipv6) = host
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
    {
        if ipv6.parse::<Ipv6Addr>().is_ok() {
            return Ok(());
        }
    }
    if host.parse::<Ipv6Addr>().is_ok() {
        return Err(AppError::validation(format!(
            "Escreva o IPv6 do endereço público entre colchetes: [{host}]."
        )));
    }
    if host.contains(':') {
        return Err(AppError::validation(
            "Informe o endereço público sem a porta: ela vai no campo Porta UDP.",
        ));
    }
    let valid = host.split('.').all(|label| {
        !label.is_empty()
            && label
                .chars()
                .all(|c| c.is_alphanumeric() || c == '-' || c == '_')
    });
    if !valid {
        return Err(AppError::validation(
            "O endpoint público contém caracteres inválidos.",
        ));
    }
    Ok(())
}

/// O valor de um campo de texto opcional depois do `PUT`: ausente mantém o
/// gravado; em branco apaga.
fn merge_text(sent: Option<&str>, current: Option<String>) -> Option<String> {
    match sent {
        None => current,
        Some(value) => Some(value.trim().to_string()).filter(|value| !value.is_empty()),
    }
}

/// Recusa trocar a faixa com dispositivos na VPN: o IP de cada um ficaria fora
/// da rede nova e todos os túneis parariam sem aviso.
async fn ensure_range_can_change<C: ConnectionTrait>(
    db: &C,
    server: &vpn_servers::Model,
) -> AppResult<()> {
    let peers = vpn_peers::Entity::find()
        .filter(vpn_peers::Column::VpnServerId.eq(server.id))
        .count(db)
        .await?;
    if peers == 0 {
        return Ok(());
    }
    Err(AppError::conflict(format!(
        "A faixa da VPN não pode mudar com {} em uso. Revogue o acesso deles antes de trocar a faixa.",
        count_noun(peers, "dispositivo", "dispositivos")
    )))
}

fn validate_vpn_server_payload(payload: &VpnServerPayload) -> AppResult<()> {
    if let Some(port) = payload.listen_port {
        if !(1..=65535).contains(&port) {
            return Err(AppError::validation(
                "A porta de escuta deve estar entre 1 e 65535.",
            ));
        }
    }
    if let Some(mtu) = payload.mtu {
        if !(576..=9000).contains(&mtu) {
            return Err(AppError::validation(
                "O MTU deve estar entre 576 e 9000 bytes.",
            ));
        }
    }
    if let Some(endpoint) = payload
        .public_endpoint
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        validate_endpoint_host(endpoint.trim())?;
    }
    if let Some(dns) = payload
        .dns_servers
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        for ip_str in dns.split(',') {
            let ip_str = ip_str.trim();
            if !ip_str.is_empty() && ip_str.parse::<std::net::IpAddr>().is_err() {
                return Err(AppError::validation(format!(
                    "Endereço DNS inválido: '{ip_str}'."
                )));
            }
        }
    }
    Ok(())
}

/// Cria (com par de chaves novo) ou atualiza o servidor e reescreve o
/// `wg0.conf` — o watcher aplica com `syncconf`, sem derrubar túneis.
///
/// # Errors
///
/// Campo inválido, faixa em uso, ou erro de banco, cifra e escrita no volume.
pub async fn create_or_update(
    db: &sea_orm::DatabaseConnection,
    payload: &VpnServerPayload,
) -> AppResult<(vpn_servers::Model, networks::Model)> {
    validate_vpn_server_payload(payload)?;
    let _guard = config_lock().lock().await;
    let (server, network) = {
        let txn = begin_write(db).await?;
        let server = match find(&txn).await? {
            None => {
                let network = resolve_network(&txn, payload).await?;
                let key_pair = generate_key_pair();
                let mut active = vpn_servers::ActiveModel {
                    network_id: Set(network.id),
                    interface_name: Set(DEFAULT_INTERFACE.into()),
                    listen_port: Set(payload.listen_port.unwrap_or_else(default_listen_port)),
                    public_endpoint: Set(merge_text(payload.public_endpoint.as_deref(), None)),
                    public_key: Set(key_pair.public_key),
                    allow_peer_to_peer: Set(payload.allow_peer_to_peer.unwrap_or(false)),
                    mtu: Set(payload.mtu.unwrap_or(DEFAULT_MTU)),
                    dns_servers: Set(merge_text(payload.dns_servers.as_deref(), None)),
                    active: Set(payload.active.unwrap_or(true)),
                    ..Default::default()
                };
                active.set_private_key(&key_pair.private_key)?;
                active.insert(&txn).await?
            }
            Some(current) => {
                // Trocar o CIDR mexe na rede, não no servidor: é a rede que carrega
                // a faixa, e o gateway precisa acompanhar.
                if let Some(cidr) = payload.cidr.as_deref() {
                    let network = network_of(&txn, &current).await?;
                    if parse_cidr(&network.cidr).ok() != Some(parse_server_cidr(cidr)?) {
                        ensure_range_can_change(&txn, &current).await?;
                        let mut active: networks::ActiveModel = network.into();
                        active.cidr = Set(cidr.to_string());
                        active.gateway = Set(Some(first_usable_address(cidr)?.to_string()));
                        active.update(&txn).await?;
                    }
                }
                let mut active: vpn_servers::ActiveModel = current.clone().into();
                active.listen_port = Set(payload.listen_port.unwrap_or(current.listen_port));
                active.public_endpoint = Set(merge_text(
                    payload.public_endpoint.as_deref(),
                    current.public_endpoint,
                ));
                active.mtu = Set(payload.mtu.unwrap_or(current.mtu));
                active.dns_servers = Set(merge_text(
                    payload.dns_servers.as_deref(),
                    current.dns_servers,
                ));
                active.allow_peer_to_peer = Set(payload
                    .allow_peer_to_peer
                    .unwrap_or(current.allow_peer_to_peer));
                active.active = Set(payload.active.unwrap_or(current.active));
                active.update(&txn).await?
            }
        };
        let network = network_of(&txn, &server).await?;
        txn.commit().await?;
        (server, network)
    };

    apply_configuration_locked(db, server.id).await?;
    Ok((server, network))
}

/// Reescreve o arquivo de configuração com os peers que têm acesso (habilitados e
/// dentro do prazo).
///
/// Serializada por [`config_lock`] para evitar sobrescrita fora de ordem entre
/// mutações concorrentes. O servidor é relido dentro da trava: quem chama o
/// carregou antes dela, e gravar aquela cópia desfaria no arquivo uma mudança
/// de porta ou de faixa feita no meio.
///
/// # Errors
///
/// Propaga erro de cifra, de banco e de escrita no volume.
pub async fn apply_configuration(
    db: &sea_orm::DatabaseConnection,
    server_id: i64,
) -> AppResult<String> {
    let _guard = config_lock().lock().await;
    apply_configuration_locked(db, server_id).await
}

async fn apply_configuration_locked(
    db: &sea_orm::DatabaseConnection,
    server_id: i64,
) -> AppResult<String> {
    let server = vpn_servers::Entity::find_by_id(server_id)
        .one(db)
        .await?
        .ok_or_else(|| AppError::business_rule("Servidor VPN ainda não foi configurado"))?;
    let rendered = render_configuration(db, &server, Utc::now()).await?;
    write_configuration(db, &sink(), server, &rendered).await?;
    Ok(rendered.contents)
}

/// O arquivo montado e os peers cujo IP do cadastro não serve para o túnel.
struct RenderedConfiguration {
    contents: String,
    misplaced: Vec<String>,
}

/// Grava o arquivo. O aviso dos peers com IP errado sai daqui, e não de quem
/// monta: a conferência monta a cada 10 s e só grava quando algo mudou.
async fn write_configuration(
    db: &sea_orm::DatabaseConnection,
    sink: &dyn VpnConfigSink,
    server: vpn_servers::Model,
    rendered: &RenderedConfiguration,
) -> AppResult<()> {
    sink.write(
        &config_file_name(&server.interface_name),
        &rendered.contents,
    )
    .await?;
    if !rendered.misplaced.is_empty() {
        tracing::warn!(
            peers = ?rendered.misplaced,
            "dispositivos da VPN com IP de cadastro ausente ou fora da faixa: o túnel deles não \
             funciona até o IP ser corrigido no dispositivo"
        );
    }
    let mut active: vpn_servers::ActiveModel = server.into();
    active.last_synced_at = Set(Some(Utc::now().into()));
    active.update(db).await?;
    Ok(())
}

/// Põe o `<iface>.conf` de acordo com o banco quando os dois divergem, e
/// devolve se algo foi reescrito.
///
/// Nem toda mudança passa por este módulo: excluir o dispositivo pela tela de
/// Dispositivos, trocar o IP dele, restaurar um backup e apagar todos os itens
/// mexem só no banco. Sem esta conferência o dispositivo excluído continuaria
/// entrando na VPN até a próxima alteração feita por aqui — o mesmo vale para
/// uma revogação cuja escrita no volume falhou. É também aqui que a validade
/// de um peer age sozinha: passado o prazo em `now`, ele sai do arquivo.
///
/// # Errors
///
/// Propaga erro de cifra, de banco e de escrita no volume.
pub async fn reconcile_configuration(
    db: &sea_orm::DatabaseConnection,
    sink: &FileConfigSink,
    now: DateTime<Utc>,
) -> AppResult<bool> {
    // Processo sem o volume do WireGuard não tem o que conferir — e criar o
    // diretório gravaria a chave do servidor num lugar que ninguém lê.
    if !sink.is_mounted().await {
        return Ok(false);
    }
    let _guard = config_lock().lock().await;
    let Some(server) = find(db).await? else {
        return remove_orphan_peers(sink).await;
    };
    let expected = render_configuration(db, &server, now).await?;
    let current = sink.read(&config_file_name(&server.interface_name)).await;
    if current.as_deref() == Some(expected.contents.as_str()) {
        return Ok(false);
    }
    write_configuration(db, sink, server, &expected).await?;
    Ok(true)
}

/// Sem servidor no banco (todos os itens apagados), tira do arquivo gerado os
/// peers que sobraram: a interface fica, sem ninguém que possa entrar.
async fn remove_orphan_peers(sink: &FileConfigSink) -> AppResult<bool> {
    let file_name = config_file_name(DEFAULT_INTERFACE);
    let Some(current) = sink.read(&file_name).await else {
        return Ok(false);
    };
    let Some(without_peers) = config_builder::strip_peers(&current) else {
        return Ok(false);
    };
    sink.write(&file_name, &without_peers).await?;
    Ok(true)
}

/// O `<iface>.conf` que o banco descreve agora.
async fn render_configuration(
    db: &sea_orm::DatabaseConnection,
    server: &vpn_servers::Model,
    now: DateTime<Utc>,
) -> AppResult<RenderedConfiguration> {
    let network = network_of(db, server).await?;
    // Servidor desativado: a interface fica sem peer nenhum, que é o que corta
    // o acesso — o watcher só aplica o arquivo, não sabe derrubá-la.
    let peers = if server.active {
        vpn_peers::Entity::allowed_for_server(db, server.id, now).await?
    } else {
        Vec::new()
    };

    let device_ids: Vec<i64> = peers.iter().map(|peer| peer.device_id).collect();
    let devices_by_id: HashMap<i64, devices::Model> = if device_ids.is_empty() {
        HashMap::new()
    } else {
        devices::Entity::find()
            .filter(devices::Column::Id.is_in(device_ids))
            .all(db)
            .await?
            .into_iter()
            .map(|device| (device.id, device))
            .collect()
    };

    let mut entries = Vec::with_capacity(peers.len());
    for peer in peers {
        let device = devices_by_id.get(&peer.device_id);
        entries.push(PeerEntryInput {
            name: device.map_or_else(|| format!("peer-{}", peer.id), |device| device.name.clone()),
            public_key: peer.public_key.clone(),
            preshared_key: peer.preshared_key()?,
            ip_address: device
                .and_then(|device| device.ip_address.clone())
                .unwrap_or_default(),
            enabled: peer.enabled,
        });
    }

    let misplaced = entries
        .iter()
        .filter(|entry| is_misplaced(&network.cidr, Some(&entry.ip_address)))
        .map(|entry| entry.name.clone())
        .collect();
    let contents = config_builder::build(
        &ServerInterfaceInput {
            interface_name: server.interface_name.clone(),
            address: server_address(&network)?.to_string(),
            cidr: network.cidr.clone(),
            listen_port: server.listen_port,
            private_key: server.private_key()?,
            mtu: server.mtu,
            allow_peer_to_peer: server.allow_peer_to_peer,
        },
        &entries,
    )?;
    Ok(RenderedConfiguration {
        contents,
        misplaced,
    })
}

/// Estado agregado do painel, sincronizando a telemetria antes de contar.
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn get_state(db: &sea_orm::DatabaseConnection) -> AppResult<VpnServerState> {
    get_state_with_sync(db, true).await
}

/// Estado agregado do painel, permitindo pular a releitura do `.status` quando
/// o chamador acabou de sincronizar no mesmo fluxo.
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn get_state_with_sync(
    db: &sea_orm::DatabaseConnection,
    sync: bool,
) -> AppResult<VpnServerState> {
    let Some(server) = find(db).await? else {
        return Ok(VpnServerState {
            server: None,
            cidr: None,
            server_address: None,
            peers_total: 0,
            peers_connected: 0,
            bytes_rx: 0,
            bytes_tx: 0,
            interface_up: None,
        });
    };

    if sync {
        sync_telemetry(db).await;
    }

    let network = network_of(db, &server).await?;
    let peers = vpn_peers::Entity::find()
        .filter(vpn_peers::Column::VpnServerId.eq(server.id))
        .all(db)
        .await?;

    let status_at = sink()
        .modified_at(&status_file_name(&server.interface_name))
        .await;

    let now = Utc::now();
    Ok(VpnServerState {
        interface_up: interface_up(&server, status_at, now),
        cidr: Some(network.cidr.clone()),
        server_address: Some(server_address(&network)?.to_string()),
        peers_total: peers.len(),
        peers_connected: peers
            .iter()
            .filter(|peer| {
                peer.is_allowed(now)
                    && peer.connection_status()
                        == netmonitor_core::models::vpn_peers::VpnPeerConnectionStatus::Connected
            })
            .count(),
        bytes_rx: peers.iter().map(|peer| peer.bytes_rx).sum(),
        bytes_tx: peers.iter().map(|peer| peer.bytes_tx).sum(),
        server: Some(server),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serial_test::serial;

    fn server(active: bool, applied: Option<DateTime<Utc>>) -> vpn_servers::Model {
        let now = Utc::now();
        vpn_servers::Model {
            id: 1,
            network_id: 1,
            interface_name: DEFAULT_INTERFACE.into(),
            listen_port: DEFAULT_LISTEN_PORT,
            public_endpoint: None,
            public_key: "PUB".into(),
            private_key_encrypted: String::new(),
            allow_peer_to_peer: false,
            mtu: DEFAULT_MTU,
            dns_servers: None,
            active,
            last_synced_at: applied.map(Into::into),
            created_at: now.into(),
            updated_at: now.into(),
        }
    }

    #[test]
    fn status_velho_ou_ausente_denuncia_o_watcher_parado() {
        let now = Utc::now();
        let ago = |seconds| Some(now - chrono::Duration::seconds(seconds));
        let antigo = server(true, ago(3_600));

        assert_eq!(interface_up(&antigo, ago(5), now), Some(true));
        assert_eq!(interface_up(&antigo, ago(300), now), Some(false));
        assert_eq!(interface_up(&antigo, None, now), Some(false));
        // Acabou de aplicar: o watcher ainda não teve a vez dele.
        assert_eq!(interface_up(&server(true, ago(3)), None, now), None);
        // Desativado de propósito não é falha.
        assert_eq!(interface_up(&server(false, ago(3_600)), None, now), None);
    }

    #[test]
    fn o_endpoint_e_so_o_endereco() {
        for aceito in [
            "vpn.exemplo.com.br",
            "203.0.113.7",
            "casa_01.ddns.net",
            "[2001:db8::1]",
        ] {
            assert!(validate_endpoint_host(aceito).is_ok(), "{aceito}");
        }
        for recusado in [
            "https://vpn.exemplo.com.br",
            "vpn.exemplo.com.br:51820",
            "vpn.exemplo.com.br/",
            "2001:db8::1",
            "vpn exemplo",
            "vpn..com",
        ] {
            assert!(validate_endpoint_host(recusado).is_err(), "{recusado}");
        }
    }

    #[test]
    fn campo_ausente_mantem_e_campo_em_branco_apaga() {
        let gravado = || Some("1.1.1.1".to_string());
        assert_eq!(merge_text(None, gravado()), gravado());
        assert_eq!(merge_text(Some("  "), gravado()), None);
        assert_eq!(
            merge_text(Some(" 8.8.8.8 "), gravado()).as_deref(),
            Some("8.8.8.8")
        );
    }

    #[test]
    #[serial]
    fn default_listen_port_usa_padrao_quando_variaveis_ausentes() {
        std::env::remove_var("WG_LISTEN_PORT");
        std::env::remove_var("WG_PORT");
        assert_eq!(default_listen_port(), DEFAULT_LISTEN_PORT);
    }

    #[test]
    #[serial]
    fn default_listen_port_respeita_wg_listen_port() {
        std::env::set_var("WG_LISTEN_PORT", "51825");
        std::env::remove_var("WG_PORT");
        assert_eq!(default_listen_port(), 51825);
        std::env::remove_var("WG_LISTEN_PORT");
    }

    #[test]
    #[serial]
    fn default_listen_port_ignora_valores_invalidos() {
        for invalido in ["0", "-1", "70000", "texto", ""] {
            std::env::set_var("WG_LISTEN_PORT", invalido);
            assert_eq!(default_listen_port(), DEFAULT_LISTEN_PORT);
        }
        std::env::remove_var("WG_LISTEN_PORT");
    }
}
