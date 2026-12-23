//! Reconciliação automática de endereço IP por endereço MAC.
//!
//! Quando o monitor de ping de um equipamento falha e o sistema está rodando com
//! acesso à Camada 2 (modo `host`), inspeciona a tabela ARP para verificar se o
//! MAC do dispositivo migrou para outro endereço IP. Se o novo IP responder ao
//! ping, atualiza o cadastro, registra no histórico de eventos do dispositivo e
//! suprime o alarme de queda.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

use chrono::Utc;
use loco_rs::app::AppContext;
use netmonitor_core::memory::IdKeyedMemory;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder,
    QuerySelect, QueryTrait, Set,
};

use crate::{
    models::_entities::{
        alert_events, device_interfaces, devices, discovery_results, discovery_runs, monitors,
    },
    services::{
        events::EventBus,
        monitoring::{
            contracts::{CheckResult, MonitorStatus},
            runner::{run_monitor, RunOptions},
        },
        network_tools::neighbor_cache::{self, normalize_mac, NeighborEntry},
        shared::{errors::AppResult, transaction::begin_write},
    },
};

const MAC_LEARN_COOLDOWN: Duration = Duration::from_secs(600);
const MAC_LEARN_CACHE_CAP: usize = 4_096;

/// Quando cada dispositivo teve o MAC procurado na tabela ARP pela última vez.
///
/// Evita reler a tabela ARP a cada ping bem-sucedido de quem já foi conferido
/// há menos de [`MAC_LEARN_COOLDOWN`]. Chaveado por id do banco: mora no
/// `shared_store` e esquece tudo quando os ids deixam de valer (ADR 028).
#[derive(Clone, Default)]
pub struct MacLearnCooldown {
    checked: Arc<Mutex<HashMap<i64, Instant>>>,
}

impl MacLearnCooldown {
    /// Registra o cooldown do processo no `shared_store`.
    pub fn install(ctx: &AppContext) -> Self {
        let cooldown = Self::default();
        ctx.shared_store.insert(cooldown.clone());
        cooldown
    }

    /// O cooldown do processo (instalado no boot por `process_deps`).
    #[must_use]
    pub fn from_context(ctx: &AppContext) -> Self {
        ctx.shared_store
            .get::<Self>()
            .unwrap_or_else(|| Self::install(ctx))
    }

    /// `true` enquanto o dispositivo foi conferido há menos do cooldown.
    fn is_cooling(&self, device_id: i64, now: Instant) -> bool {
        self.lock().get(&device_id).is_some_and(|checked_at| {
            now.saturating_duration_since(*checked_at) < MAC_LEARN_COOLDOWN
        })
    }

    /// Carimba a conferência do dispositivo em `now`.
    ///
    /// Cheio, primeiro descarta o que já esfriou e, se ainda assim não couber,
    /// recomeça — nunca cresce além de [`MAC_LEARN_CACHE_CAP`].
    fn mark(&self, device_id: i64, now: Instant) {
        let mut checked = self.lock();
        if checked.len() >= MAC_LEARN_CACHE_CAP && !checked.contains_key(&device_id) {
            checked.retain(|_, at| now.saturating_duration_since(*at) < MAC_LEARN_COOLDOWN);
            if checked.len() >= MAC_LEARN_CACHE_CAP {
                checked.clear();
            }
        }
        checked.insert(device_id, now);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<i64, Instant>> {
        self.checked.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl IdKeyedMemory for MacLearnCooldown {
    fn name(&self) -> &'static str {
        "aprendizado de MAC"
    }

    fn reset(&self) {
        self.lock().clear();
    }
}

pub use netmonitor_core::network_tools::nat::can_inspect_l2;

/// Os achados da descoberta neste endereço — só os da rede do dispositivo,
/// quando ela é conhecida: filiais repetem a mesma faixa.
#[must_use]
pub fn seen_at(ip: &str, network_id: Option<i64>) -> sea_orm::Condition {
    sea_orm::Condition::all()
        .add(discovery_results::Column::IpAddress.eq(ip))
        .add_option(network_id.map(|network_id| {
            discovery_results::Column::DiscoveryRunId.in_subquery(
                discovery_runs::Entity::find()
                    .select_only()
                    .column(discovery_runs::Column::Id)
                    .filter(discovery_runs::Column::NetworkId.eq(network_id))
                    .into_query(),
            )
        }))
}

/// Recupera todos os endereços MAC conhecidos associados a um dispositivo.
pub async fn get_device_mac_addresses(
    db: &sea_orm::DatabaseConnection,
    device_id: i64,
) -> AppResult<Vec<String>> {
    let mut macs = Vec::new();

    // 1. Interfaces cadastradas do dispositivo
    let interfaces = device_interfaces::Entity::find()
        .filter(device_interfaces::Column::DeviceId.eq(device_id))
        .all(db)
        .await?;

    for intf in interfaces {
        if let Some(raw_mac) = intf.mac_address {
            if let Some(mac) = normalize_mac(&raw_mac) {
                if !macs.contains(&mac) {
                    macs.push(mac);
                }
            }
        }
    }

    // 2. Se não houver MAC nas interfaces, tenta descobrir por cache de discovery pelo IP cadastrado
    if macs.is_empty() {
        if let Some(device) = devices::Entity::find_by_id(device_id).one(db).await? {
            if let Some(ip) = device.ip_address.as_deref().filter(|s| !s.is_empty()) {
                let discovery = discovery_results::Entity::find()
                    .filter(seen_at(ip, device.network_id))
                    .filter(discovery_results::Column::MacAddress.is_not_null())
                    .order_by_desc(discovery_results::Column::Id)
                    .one(db)
                    .await?;

                if let Some(disc) = discovery {
                    if let Some(raw_mac) = disc.mac_address {
                        if let Some(mac) = normalize_mac(&raw_mac) {
                            macs.push(mac.clone());
                            // Registra uma interface padrão para guardar o MAC de forma persistente
                            let now = Utc::now();
                            let _ = device_interfaces::ActiveModel {
                                device_id: Set(device_id),
                                name: Set("eth0".into()),
                                mac_address: Set(Some(mac)),
                                created_at: Set(now.into()),
                                updated_at: Set(now.into()),
                                ..Default::default()
                            }
                            .insert(db)
                            .await;
                        }
                    }
                }
            }
        }
    }

    Ok(macs)
}

/// Garante que um MAC conhecido seja gravado como interface de um dispositivo.
pub async fn associate_device_mac(
    db: &sea_orm::DatabaseConnection,
    device_id: i64,
    mac: &str,
) -> AppResult<()> {
    let Some(normalized) = normalize_mac(mac) else {
        return Ok(());
    };

    let existing = device_interfaces::Entity::find()
        .filter(device_interfaces::Column::DeviceId.eq(device_id))
        .filter(device_interfaces::Column::MacAddress.eq(&normalized))
        .one(db)
        .await?;

    if existing.is_none() {
        let now = Utc::now();
        let _ = device_interfaces::ActiveModel {
            device_id: Set(device_id),
            name: Set("eth0".into()),
            mac_address: Set(Some(normalized)),
            created_at: Set(now.into()),
            updated_at: Set(now.into()),
            ..Default::default()
        }
        .insert(db)
        .await?;
    }

    Ok(())
}

/// `true` quando o monitor mede o próprio endereço cadastrado do dispositivo.
///
/// Um ping de fora (o 8.8.8.8 ligado ao roteador, ou um segundo IP dele) cair
/// não diz que o equipamento trocou de endereço.
fn watches_device_address(monitor: &monitors::Model, device_ip: &str) -> bool {
    monitor
        .configuration
        .get("host")
        .and_then(|host| host.as_str())
        == Some(device_ip)
}

/// `true` quando a tabela ARP, lida depois do ping, diz que quem responde em
/// `ip` tem um dos MACs do dispositivo.
///
/// Responder ao ping não basta: o candidato vindo de uma descoberta antiga pode
/// ser hoje o endereço de outro equipamento, e o cadastro passaria a apontar
/// para ele com a queda verdadeira escondida.
fn answers_with_known_mac(neighbors: &[NeighborEntry], ip: &str, known_macs: &[String]) -> bool {
    let mut seen = neighbors
        .iter()
        .filter(|entry| entry.ip_address == ip)
        .peekable();
    seen.peek().is_some()
        && seen.all(|entry| {
            normalize_mac(&entry.mac_address).is_some_and(|mac| known_macs.contains(&mac))
        })
}

/// Tenta reconciliar o endereço IP de um dispositivo quando a checagem de alcance falha.
///
/// Se o container estiver em modo `host` e o MAC do dispositivo for encontrado respondendo
/// em outro IP que esteja online, o IP do dispositivo e o monitor são atualizados, um evento é
/// adicionado ao histórico do dispositivo e o resultado é retornado como sucesso (`Up`).
pub async fn try_reconcile_device_ip_on_failure(
    ctx: &AppContext,
    monitor: &monitors::Model,
    _failure_result: &CheckResult,
) -> AppResult<Option<CheckResult>> {
    // 1. Apenas aplicável se houver dispositivo associado e o monitor for de alcance
    let Some(device_id) = monitor.device_id else {
        return Ok(None);
    };

    if !monitor.r#type.eq_ignore_ascii_case("ping") {
        return Ok(None);
    }

    // 2. Apenas se tiver visão de camada 2 (modo host)
    if !can_inspect_l2() {
        tracing::debug!(
            device_id,
            "reconciliação de IP ignorada: processo sem acesso L2 (modo bridge)"
        );
        return Ok(None);
    }

    // 3. Carrega o dispositivo
    let Some(device) = devices::Entity::find_by_id(device_id).one(&ctx.db).await? else {
        return Ok(None);
    };

    let current_ip = match device.ip_address.as_deref().filter(|s| !s.is_empty()) {
        Some(ip) => ip.to_string(),
        None => return Ok(None),
    };

    if !watches_device_address(monitor, &current_ip) {
        return Ok(None);
    }

    // 4. Carrega os MACs conhecidos do dispositivo
    let known_macs = get_device_mac_addresses(&ctx.db, device_id).await?;
    if known_macs.is_empty() {
        tracing::debug!(
            device_id,
            device_name = %device.name,
            "dispositivo sem MAC cadastrado; reconciliação impossibilitada"
        );
        return Ok(None);
    }

    // 5. Inspeciona a tabela de vizinhos ARP
    let neighbors = neighbor_cache::read_system_neighbors().await;
    let mut candidate_ip = None;
    let mut matched_mac = None;

    for mac in &known_macs {
        let ips = neighbor_cache::find_ips_for_mac(&neighbors, mac);
        for ip in ips {
            if ip != current_ip {
                candidate_ip = Some(ip);
                matched_mac = Some(mac.clone());
                break;
            }
        }
        if candidate_ip.is_some() {
            break;
        }
    }

    // Fallback: se não estiver na tabela ARP ativa, verifica se a última descoberta registrou o MAC
    if candidate_ip.is_none() {
        for mac in &known_macs {
            if let Ok(Some(disc)) = discovery_results::Entity::find()
                .filter(discovery_results::Column::MacAddress.eq(mac))
                .filter(discovery_results::Column::IpAddress.ne(&current_ip))
                .order_by_desc(discovery_results::Column::UpdatedAt)
                .one(&ctx.db)
                .await
            {
                candidate_ip = Some(disc.ip_address);
                matched_mac = Some(mac.clone());
                break;
            }
        }
    }

    let Some(new_ip) = candidate_ip else {
        return Ok(None);
    };

    tracing::info!(
        device_id = device.id,
        device_name = %device.name,
        old_ip = %current_ip,
        new_ip = %new_ip,
        mac = ?matched_mac,
        "potencial alteração de IP detectada via ARP; testando alcance do novo IP"
    );

    let taken = devices::Entity::find()
        .filter(devices::Column::IpAddress.eq(&new_ip))
        .filter(devices::Column::Id.ne(device.id))
        .count(&ctx.db)
        .await?;
    if taken > 0 {
        tracing::warn!(
            device_id = device.id,
            new_ip = %new_ip,
            "o novo IP já é de outro dispositivo cadastrado; mantendo falha"
        );
        return Ok(None);
    }

    // 6. Testa alcance (ping) no novo IP antes de confirmar a alteração
    let ping_config = serde_json::json!({
        "host": new_ip,
        "packetCount": 2,
        "timeoutMs": 3000
    });

    let ping_test = run_monitor(
        ctx,
        "ping",
        &ping_config,
        RunOptions {
            timeout_ms: Some(3000),
        },
    )
    .await;

    let Ok(new_result) = ping_test else {
        return Ok(None);
    };

    if new_result.status != MonitorStatus::Up {
        tracing::warn!(
            device_id = device.id,
            new_ip = %new_ip,
            "novo IP detectado via ARP não respondeu ao ping; mantendo falha"
        );
        return Ok(None);
    }

    let neighbors = neighbor_cache::read_system_neighbors().await;
    if !answers_with_known_mac(&neighbors, &new_ip, &known_macs) {
        tracing::warn!(
            device_id = device.id,
            new_ip = %new_ip,
            "quem responde no novo IP não tem o MAC do dispositivo; mantendo falha"
        );
        return Ok(None);
    }

    // 7-9. SUCESSO: atualiza dispositivo, evento e monitores atomicamente em `begin_write`.
    let mac_label = matched_mac.as_deref().unwrap_or("N/A");
    let event_message = format!(
        "Endereço IP alterado automaticamente de {current_ip} para {new_ip} (detectado via MAC {mac_label})"
    );
    let now = Utc::now();
    let txn = begin_write(&ctx.db).await?;

    let mut dev_active: devices::ActiveModel = device.clone().into();
    dev_active.ip_address = Set(Some(new_ip.clone()));
    dev_active.updated_at = Set(now.into());
    dev_active.update(&txn).await?;

    alert_events::ActiveModel {
        device_id: Set(Some(device.id)),
        monitor_id: Set(Some(monitor.id)),
        status: Set("resolved".into()),
        severity: Set("info".into()),
        started_at: Set(now.into()),
        resolved_at: Set(Some(now.into())),
        message: Set(Some(event_message.clone())),
        data: Set(Some(serde_json::json!({
            "oldIp": current_ip,
            "newIp": new_ip,
            "macAddress": matched_mac,
            "reconciliation": "auto_ip_change"
        }))),
        created_at: Set(now.into()),
        updated_at: Set(now.into()),
        ..Default::default()
    }
    .insert(&txn)
    .await?;

    // Sincroniza a configuração do monitor atual com o novo IP
    let mut mon_active: monitors::ActiveModel = monitor.clone().into();
    let mut new_config = monitor.configuration.clone();
    if let serde_json::Value::Object(ref mut map) = new_config {
        map.insert("host".into(), serde_json::Value::String(new_ip.clone()));
    }
    mon_active.configuration = Set(new_config);
    mon_active.updated_at = Set(now.into());
    mon_active.update(&txn).await?;

    // Sincroniza outros monitores associados a este dispositivo
    let other_monitors = monitors::Entity::find()
        .filter(monitors::Column::DeviceId.eq(device.id))
        .all(&txn)
        .await?;
    for mon in other_monitors {
        if mon.id == monitor.id {
            continue;
        }
        let mut mon_config = mon.configuration.clone();
        let mut modified = false;
        if let serde_json::Value::Object(ref mut map) = mon_config {
            if let Some(host_val) = map.get_mut("host") {
                if host_val.as_str() == Some(&current_ip) {
                    *host_val = serde_json::Value::String(new_ip.clone());
                    modified = true;
                }
            }
            if let Some(ip_val) = map.get_mut("ip") {
                if ip_val.as_str() == Some(&current_ip) {
                    *ip_val = serde_json::Value::String(new_ip.clone());
                    modified = true;
                }
            }
        }
        if modified {
            let mut act: monitors::ActiveModel = mon.into();
            act.configuration = Set(mon_config);
            act.updated_at = Set(now.into());
            act.update(&txn).await?;
        }
    }
    txn.commit().await?;

    // 10. Notifica a aplicação em tempo real via SSE
    if let Ok(events) = EventBus::from_context(ctx) {
        let _ = events
            .publish(
                &ctx.db,
                "device:updated",
                serde_json::json!({
                    "deviceId": device.id,
                    "ipAddress": new_ip,
                    "previousIpAddress": current_ip,
                    "reconciliation": "ip_changed"
                }),
            )
            .await;
    }

    tracing::info!(
        device_id = device.id,
        device_name = %device.name,
        old_ip = %current_ip,
        new_ip = %new_ip,
        "IP do dispositivo reconciliado com sucesso; alerta de queda suprimido"
    );

    Ok(Some(new_result))
}

/// Aprende e grava o endereço MAC automaticamente a partir da tabela ARP
/// quando o dispositivo responde com sucesso ao ping e ainda não possui MAC cadastrado.
pub async fn auto_learn_device_mac_if_missing(
    db: &sea_orm::DatabaseConnection,
    cooldown: &MacLearnCooldown,
    device_id: i64,
    ip: &str,
) -> AppResult<()> {
    if !can_inspect_l2() || cooldown.is_cooling(device_id, Instant::now()) {
        return Ok(());
    }

    let count = device_interfaces::Entity::find()
        .filter(device_interfaces::Column::DeviceId.eq(device_id))
        .filter(device_interfaces::Column::MacAddress.is_not_null())
        .count(db)
        .await?;

    if count == 0 {
        let neighbors = neighbor_cache::read_system_neighbors().await;
        let Some(entry) = neighbors.into_iter().find(|entry| entry.ip_address == ip) else {
            // ARP ainda sem o vizinho (vazio ou não resolvido): sem carimbo,
            // para a próxima resposta do ping tentar de novo em vez de
            // esperar o cooldown inteiro.
            return Ok(());
        };
        associate_device_mac(db, device_id, &entry.mac_address).await?;
    }

    cooldown.mark(device_id, Instant::now());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deteccao_de_modo_host_funciona() {
        // can_inspect_l2 deve retornar boolean determinístico
        let _ = can_inspect_l2();
    }

    fn vizinho(ip: &str, mac: &str) -> NeighborEntry {
        NeighborEntry {
            ip_address: ip.into(),
            mac_address: mac.into(),
            interface: None,
            state: None,
        }
    }

    #[test]
    fn so_troca_o_ip_quando_quem_responde_e_o_mesmo_equipamento() {
        let dele = "aa:bb:cc:00:00:01";
        let conhecidos = [dele.to_string()];
        let responde =
            |tabela: &[NeighborEntry]| answers_with_known_mac(tabela, "192.0.2.9", &conhecidos);
        assert!(responde(&[vizinho("192.0.2.9", "AA-BB-CC-00-00-01")]));
        assert!(!responde(&[vizinho("192.0.2.9", "aa:bb:cc:00:00:99")]));
        assert!(!responde(&[vizinho("192.0.2.8", dele)]), "sem entrada ARP");
        assert!(!responde(&[
            vizinho("192.0.2.9", dele),
            vizinho("192.0.2.9", "aa:bb:cc:00:00:99")
        ]));
    }

    #[test]
    fn monitor_de_outro_alvo_nao_troca_o_ip_do_dispositivo() {
        let agora = Utc::now();
        let monitor = |host: &str| monitors::Model {
            id: 1,
            device_id: Some(1),
            interface_id: None,
            probe_id: None,
            r#type: "ping".into(),
            name: "ping".into(),
            configuration: serde_json::json!({ "host": host }),
            interval_seconds: 60,
            timeout_seconds: 5,
            retry_count: 0,
            enabled: true,
            next_run_at: None,
            last_run_at: None,
            status: "up".into(),
            created_at: agora.into(),
            updated_at: agora.into(),
        };
        assert!(watches_device_address(&monitor("192.0.2.1"), "192.0.2.1"));
        assert!(!watches_device_address(&monitor("192.0.2.53"), "192.0.2.1"));
    }

    #[test]
    fn o_dispositivo_conferido_esfria_pelo_cooldown_e_nao_depois() {
        let cooldown = MacLearnCooldown::default();
        let agora = Instant::now();
        assert!(!cooldown.is_cooling(1, agora));

        cooldown.mark(1, agora);
        assert!(cooldown.is_cooling(1, agora + MAC_LEARN_COOLDOWN - Duration::from_secs(1)));
        assert!(!cooldown.is_cooling(1, agora + MAC_LEARN_COOLDOWN));
        assert!(
            !cooldown.is_cooling(2, agora),
            "o cooldown é por dispositivo"
        );
    }

    #[test]
    fn cheio_o_cooldown_descarta_o_que_esfriou_antes_de_crescer() {
        let cooldown = MacLearnCooldown::default();
        let agora = Instant::now();
        let total = i64::try_from(MAC_LEARN_CACHE_CAP).unwrap();
        for device_id in 0..total {
            cooldown.mark(device_id, agora);
        }
        let depois = agora + MAC_LEARN_COOLDOWN;
        cooldown.mark(total, depois);
        assert_eq!(cooldown.lock().len(), 1, "só o novo continua quente");
    }

    #[test]
    fn zerar_esquece_os_dispositivos_de_antes() {
        let cooldown = MacLearnCooldown::default();
        let do_executor = cooldown.clone();
        let agora = Instant::now();
        cooldown.mark(1, agora);

        cooldown.reset();

        assert!(!do_executor.is_cooling(1, agora));
    }
}
