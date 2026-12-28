//! Auditoria de Camada 2: Detecção de IPs clonados, MACs duplicados e divergências de rede.

use chrono::Utc;
use loco_rs::app::AppContext;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, QuerySelect, Set,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};

use super::scanners::{arp, snmp};
use crate::vendors;
use netmonitor_core::{
    alerts::contracts::AlertStatus,
    events::EventBus,
    models::_entities::{
        alert_events, device_interfaces, devices, discovery_results, discovery_runs, networks,
    },
    network_tools::{
        nat::can_inspect_l2,
        neighbor_cache::{self, NeighborEntry},
    },
    shared::{cidr::is_ip_in_cidr, errors::AppResult, transaction::begin_write},
};

/// Tipo de anomalia identificada na camada de rede.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ConflictType {
    /// O mesmo endereço IP está associado a múltiplos endereços MAC diferentes (colisão/ARP spoofing)
    IpCollision,
    /// O mesmo endereço MAC está ativo em mais de um IP simultaneamente
    MacDuplicated,
    /// O IP de um dispositivo cadastrado está respondendo com um MAC diferente do cadastrado
    DeviceMacMismatch,
}

/// Representa um conflito ou anomalia de endereçamento detectado na rede.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NetworkConflict {
    pub id: String,
    pub conflict_type: ConflictType,
    pub ip_address: String,
    pub mac_addresses: Vec<String>,
    pub affected_device_id: Option<i64>,
    pub affected_device_name: Option<String>,
    pub vendors: Vec<String>,
    pub severity: String,
    pub description: String,
    pub detected_at: String,
}

/// Identifica conflitos de IP e clonagem de MAC na rede local.
///
/// `current_run` é a varredura que acabou de gravar os resultados e ainda não
/// foi marcada `completed`: ela substitui a anterior da mesma rede. Sem isso a
/// auditoria do fim da varredura comparava a tabela ARP de agora com a run de
/// uma hora atrás, e todo lease DHCP trocado no intervalo virava conflito.
pub async fn analyze_network_conflicts(
    db: &DatabaseConnection,
    current_run: Option<i64>,
) -> AppResult<Vec<NetworkConflict>> {
    if !can_inspect_l2() {
        return Ok(Vec::new());
    }
    vendors::service::ensure_loaded(db).await;

    // Só o que o kernel confirmou há pouco: entrada STALE é lembrança.
    let fresh: Vec<NeighborEntry> = neighbor_cache::read_system_neighbors()
        .await
        .into_iter()
        .filter(NeighborEntry::is_fresh)
        .collect();

    conflicts_between(db, fresh, current_run).await
}

/// A avaliação sem o kernel: a tabela ARP de agora (`fresh`) e as varreduras
/// gravadas.
async fn conflicts_between(
    db: &DatabaseConnection,
    fresh: Vec<NeighborEntry>,
    current_run: Option<i64>,
) -> AppResult<Vec<NetworkConflict>> {
    // Complementa com a última varredura de cada rede (não um corte de 24h:
    // uma rede varrida menos de uma vez por dia não alterna o alerta entre
    // resolvido e recriado). A varredura é mais antiga que a tabela ARP: onde
    // as duas divergem, vale a tabela.
    let mut by_run = BTreeMap::<i64, Vec<discovery_results::Model>>::new();
    for result in latest_run_results_with_mac(db, current_run).await? {
        by_run
            .entry(result.discovery_run_id)
            .or_default()
            .push(result);
    }
    let network_of_run: HashMap<i64, i64> = discovery_runs::Entity::find()
        .filter(discovery_runs::Column::Id.is_in(by_run.keys().copied()))
        .all(db)
        .await?
        .into_iter()
        .map(|run| (run.id, run.network_id))
        .collect();
    let networks: HashMap<i64, networks::Model> = networks::Entity::find()
        .all(db)
        .await?
        .into_iter()
        .map(|network| (network.id, network))
        .collect();
    let remote: HashSet<i64> = networks
        .values()
        .filter(|network| network.probe_id.is_some())
        .map(|network| network.id)
        .collect();

    let mut local = fresh.clone();
    let mut conflicts = Vec::new();
    // Da varredura mais nova para a mais antiga: em redes que se sobrepõem, a
    // observação velha não contradiz a nova.
    for (run_id, results) in by_run.into_iter().rev() {
        let Some(network) = network_of_run.get(&run_id).and_then(|id| networks.get(id)) else {
            continue;
        };
        // O segmento físico: a interface por onde a central vê essa rede, ou a
        // própria rede quando nenhum vizinho dela está na tabela.
        let interface = fresh
            .iter()
            .find(|neighbor| in_network(&neighbor.ip_address, &network.cidr))
            .and_then(|neighbor| neighbor.interface.clone())
            .unwrap_or_else(|| format!("rede {}", network.id));
        let entries = results.into_iter().filter(is_firsthand).filter_map(|disc| {
            let mac = disc
                .mac_address
                .as_deref()
                .and_then(neighbor_cache::normalize_mac)?;
            Some(NeighborEntry {
                ip_address: disc.ip_address,
                mac_address: mac,
                interface: Some(interface.clone()),
                state: Some("DISCOVERED".into()),
            })
        });
        if remote.contains(&network.id) {
            // Rede vista só pelo agente dela: outra camada 2, com os seus
            // próprios IPs. Nunca se cruza com a da central.
            let entries = neighbor_cache::dedup_neighbors(entries.collect());
            for mut conflict in
                evaluate_segment(db, &entries, |device| device.network_id == Some(network.id))
                    .await?
            {
                conflict.id = format!("{}_rede_{}", conflict.id, network.id);
                conflicts.push(conflict);
            }
        } else {
            local = neighbor_cache::overlay_newer(local, entries);
        }
    }
    let local = neighbor_cache::dedup_neighbors(local);
    conflicts.extend(
        evaluate_segment(db, &local, |device| {
            device.network_id.is_none_or(|id| !remote.contains(&id))
        })
        .await?,
    );
    Ok(conflicts)
}

/// O par (IP, MAC) foi visto por quem varreu? O que só a tabela ARP de um
/// roteador conta (`snmp_arp`) pode ser de um aparelho que já saiu ou trocou de
/// IP: serve para descobrir, não para acusar conflito.
fn is_firsthand(result: &discovery_results::Model) -> bool {
    let Some(sources) = result
        .data
        .as_ref()
        .and_then(|data| data["details"]["sources"].as_array())
    else {
        return true;
    };
    let seen_by = |scanner: &str| sources.iter().any(|source| source == scanner);
    seen_by(arp::SCANNER) || !seen_by(snmp::ROUTER_ARP_SCANNER)
}

fn in_network(ip: &str, cidr: &str) -> bool {
    ip.parse()
        .is_ok_and(|ip| is_ip_in_cidr(ip, cidr).unwrap_or(false))
}

/// O mesmo MAC em mais de um IPv4 do **mesmo** segmento. IPv6 fica de fora
/// (todo aparelho tem vários endereços por interface) e o roteador que atende
/// cada VLAN com o mesmo MAC não é clone.
fn duplicates_by_segment(neighbors: &[NeighborEntry]) -> BTreeMap<String, Vec<String>> {
    let mut segments = BTreeMap::<Option<&str>, Vec<NeighborEntry>>::new();
    for neighbor in neighbors {
        if neighbor.ip_address.parse::<std::net::Ipv4Addr>().is_ok() {
            segments
                .entry(neighbor.interface.as_deref())
                .or_default()
                .push(neighbor.clone());
        }
    }
    let mut duplicates = BTreeMap::new();
    for entries in segments.values() {
        for (mac, ips) in neighbor_cache::find_mac_duplicates(entries) {
            duplicates.entry(mac).or_insert(ips);
        }
    }
    duplicates
}

/// Os resultados com MAC da última run concluída de cada rede — ou de
/// `current_run`, na rede dela.
async fn latest_run_results_with_mac(
    db: &DatabaseConnection,
    current_run: Option<i64>,
) -> AppResult<Vec<discovery_results::Model>> {
    let mut runs: Vec<(i64, Option<i64>)> = discovery_runs::Entity::find()
        .select_only()
        .column(discovery_runs::Column::NetworkId)
        .column_as(discovery_runs::Column::Id.max(), "id")
        .filter(discovery_runs::Column::Status.eq("completed"))
        .group_by(discovery_runs::Column::NetworkId)
        .into_tuple::<(i64, Option<i64>)>()
        .all(db)
        .await?;
    if let Some(current) = current_run {
        if let Some(run) = discovery_runs::Entity::find_by_id(current).one(db).await? {
            runs.retain(|(network_id, _)| *network_id != run.network_id);
            runs.push((run.network_id, Some(run.id)));
        }
    }
    let latest_runs: Vec<i64> = runs.into_iter().filter_map(|(_, id)| id).collect();
    if latest_runs.is_empty() {
        return Ok(Vec::new());
    }
    Ok(discovery_results::Entity::find()
        .filter(discovery_results::Column::MacAddress.is_not_null())
        .filter(discovery_results::Column::DiscoveryRunId.is_in(latest_runs))
        .all(db)
        .await?)
}

/// Avalia os vizinhos de uma camada 2 contra os dispositivos cadastrados nela
/// (`in_segment`).
async fn evaluate_segment(
    db: &DatabaseConnection,
    neighbors: &[NeighborEntry],
    in_segment: impl Fn(&devices::Model) -> bool,
) -> AppResult<Vec<NetworkConflict>> {
    let mut conflicts = Vec::new();
    let now_str = Utc::now().to_rfc3339();

    // 1. Carrega os dispositivos e interfaces cadastrados
    let all_devices = devices::Entity::find().all(db).await?;
    let all_interfaces = device_interfaces::Entity::find()
        .filter(device_interfaces::Column::MacAddress.is_not_null())
        .all(db)
        .await?;

    let mut device_by_ip: HashMap<String, devices::Model> = HashMap::new();
    let mut device_by_id: HashMap<i64, devices::Model> = HashMap::new();
    for dev in all_devices.into_iter().filter(|dev| in_segment(dev)) {
        if let Some(ref ip) = dev.ip_address {
            if !ip.is_empty() {
                device_by_ip.insert(ip.clone(), dev.clone());
            }
        }
        device_by_id.insert(dev.id, dev);
    }

    let mut macs_by_device: HashMap<i64, Vec<String>> = HashMap::new();
    let mut device_by_mac: HashMap<String, i64> = HashMap::new();
    for intf in all_interfaces
        .into_iter()
        .filter(|intf| device_by_id.contains_key(&intf.device_id))
    {
        if let Some(ref raw_mac) = intf.mac_address {
            if let Some(mac) = neighbor_cache::normalize_mac(raw_mac) {
                macs_by_device
                    .entry(intf.device_id)
                    .or_default()
                    .push(mac.clone());
                device_by_mac.insert(mac, intf.device_id);
            }
        }
    }

    // 2. DETECÇÃO DE IP COLONADO / COLISÃO DE IP (Múltiplos MACs no mesmo IP)
    let ip_collisions = neighbor_cache::find_ip_collisions(neighbors);
    for (ip, macs) in ip_collisions {
        let dev = device_by_ip.get(&ip);
        let vendors: Vec<String> = macs
            .iter()
            .map(|m| vendors::vendor_name(m).unwrap_or_else(|| "Desconhecido".into()))
            .collect();

        let dev_name = dev.map(|d| d.name.clone());
        let dev_id = dev.map(|d| d.id);

        let vendor_summary = macs
            .iter()
            .zip(vendors.iter())
            .map(|(m, v)| format!("{m} ({v})"))
            .collect::<Vec<_>>()
            .join(", ");

        let description = format!(
            "Conflito de IP: O endereço {ip} está respondendo para múltiplos MACs distintos: {vendor_summary}."
        );

        conflicts.push(NetworkConflict {
            id: format!("ip_collision_{ip}"),
            conflict_type: ConflictType::IpCollision,
            ip_address: ip,
            mac_addresses: macs,
            affected_device_id: dev_id,
            affected_device_name: dev_name,
            vendors,
            severity: "critical".into(),
            description,
            detected_at: now_str.clone(),
        });
    }

    // 3. DETECÇÃO DE MAC DUPLICADO / CLONE DE MAC (Mesmo MAC ativo em múltiplos IPs)
    let mac_duplicates = duplicates_by_segment(neighbors);
    for (mac, ips) in mac_duplicates {
        let dev_id = device_by_mac.get(&mac).copied();
        let dev = dev_id.and_then(|id| device_by_id.get(&id));
        let vendor = vendors::vendor_name(&mac).unwrap_or_else(|| "Desconhecido".into());

        let description = format!(
            "MAC Duplicado/Clonado: O endereço MAC {mac} ({vendor}) está ativo simultaneamente em múltiplos IPs: {}.",
            ips.join(", ")
        );

        conflicts.push(NetworkConflict {
            id: format!("mac_duplicate_{mac}"),
            conflict_type: ConflictType::MacDuplicated,
            ip_address: ips.first().cloned().unwrap_or_default(),
            mac_addresses: vec![mac],
            affected_device_id: dev_id,
            affected_device_name: dev.map(|d| d.name.clone()),
            vendors: vec![vendor],
            severity: "warning".into(),
            description,
            detected_at: now_str.clone(),
        });
    }

    // 4. DETECÇÃO DE DIVERGÊNCIA DE CADASTRO (IP do dispositivo assumido por outro MAC)
    let neighbor_by_ip: BTreeMap<String, String> = neighbors
        .iter()
        .map(|n| (n.ip_address.clone(), n.mac_address.clone()))
        .collect();

    for (dev_id, registered_macs) in &macs_by_device {
        if let Some(dev) = device_by_id.get(dev_id) {
            if let Some(ref ip) = dev.ip_address {
                if let Some(observed_mac) = neighbor_by_ip.get(ip) {
                    if !registered_macs.contains(observed_mac) {
                        let observed_vendor = vendors::vendor_name(observed_mac)
                            .unwrap_or_else(|| "Desconhecido".into());

                        let desc = format!(
                            "Divergência de Equipamento: O dispositivo '{}' (IP {ip}) está cadastrado com MAC {}, mas na rede física está respondendo com MAC {observed_mac} ({observed_vendor}).",
                            dev.name,
                            registered_macs.join(", ")
                        );

                        conflicts.push(NetworkConflict {
                            id: format!("mismatch_{}_{ip}", dev.id),
                            conflict_type: ConflictType::DeviceMacMismatch,
                            ip_address: ip.clone(),
                            mac_addresses: vec![observed_mac.clone()],
                            affected_device_id: Some(dev.id),
                            affected_device_name: Some(dev.name.clone()),
                            vendors: vec![observed_vendor],
                            severity: "critical".into(),
                            description: desc,
                            detected_at: now_str.clone(),
                        });
                    }
                }
            }
        }
    }

    Ok(conflicts)
}

/// Alerta o sistema gravando eventos e publicando via SSE quando conflitos são detectados.
pub async fn alert_on_conflicts(ctx: &AppContext, conflicts: &[NetworkConflict]) -> AppResult<()> {
    let now = Utc::now();
    let current_ids: std::collections::HashSet<&str> =
        conflicts.iter().map(|c| c.id.as_str()).collect();

    // 1. Auto-resolve alertas anteriores e registra novos conflitos numa
    // única transação de escrita.
    let txn = begin_write(&ctx.db).await?;
    // Todo alerta aberto, não só o `active`: um conflito reconhecido também
    // precisa fechar quando some, e não pode ganhar um duplicado se persistir.
    let active_events = alert_events::Entity::find()
        .filter(alert_events::Column::ScopeKey.is_not_null())
        .filter(alert_events::Column::Status.is_in(AlertStatus::OPEN))
        .all(&txn)
        .await?;
    let mut existing_scopes: std::collections::HashSet<String> = std::collections::HashSet::new();
    for evt in active_events {
        if let Some(ref scope) = evt.scope_key {
            if scope.starts_with("ip_collision_")
                || scope.starts_with("mac_duplicate_")
                || scope.starts_with("mismatch_")
            {
                if current_ids.contains(scope.as_str()) {
                    existing_scopes.insert(scope.clone());
                } else {
                    let mut act: alert_events::ActiveModel = evt.into();
                    act.status = Set("resolved".into());
                    act.resolved_at = Set(Some(now.into()));
                    act.updated_at = Set(now.into());
                    // Um erro aborta a transação no PostgreSQL: o COMMIT
                    // viraria rollback silencioso.
                    act.update(&txn).await?;
                }
            }
        }
    }

    // 2. Registra novos alertas para os conflitos atuais
    for conflict in conflicts {
        if !existing_scopes.contains(&conflict.id) {
            alert_events::ActiveModel {
                device_id: Set(conflict.affected_device_id),
                scope_key: Set(Some(conflict.id.clone())),
                status: Set("active".into()),
                severity: Set(conflict.severity.clone()),
                started_at: Set(now.into()),
                message: Set(Some(conflict.description.clone())),
                data: Set(Some(serde_json::to_value(conflict).unwrap_or_default())),
                created_at: Set(now.into()),
                updated_at: Set(now.into()),
                ..Default::default()
            }
            .insert(&txn)
            .await?;
        }
    }
    txn.commit().await?;

    // 3. Notifica a aplicação em tempo real via SSE
    if let Ok(events) = EventBus::from_context(ctx) {
        let _ = events
            .publish(
                &ctx.db,
                "discovery:conflicts_detected",
                serde_json::json!({
                    "count": conflicts.len(),
                    "conflicts": conflicts
                }),
            )
            .await;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::migrations::{MigratorTrait, TestMigrator};

    async fn db() -> DatabaseConnection {
        let mut options = sea_orm::ConnectOptions::new("sqlite::memory:".to_owned());
        options.max_connections(1).min_connections(1);
        let db = sea_orm::Database::connect(options).await.unwrap();
        TestMigrator::up(&db, None).await.unwrap();
        db
    }

    async fn network(db: &DatabaseConnection, cidr: &str) -> i64 {
        let now = Utc::now().fixed_offset();
        networks::ActiveModel {
            name: Set(cidr.into()),
            cidr: Set(cidr.into()),
            scan_enabled: Set(true),
            scan_interval: Set(7 * 24 * 3600),
            active: Set(true),
            created_at: Set(now),
            updated_at: Set(now),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap()
        .id
    }

    async fn run_with(db: &DatabaseConnection, network_id: i64, status: &str, mac: &str) -> i64 {
        // Varredura antiga: o corte absoluto de 24h a descartaria.
        let seen = (Utc::now() - chrono::Duration::days(6)).fixed_offset();
        let run = discovery_runs::ActiveModel {
            network_id: Set(network_id),
            status: Set(status.into()),
            started_at: Set(seen),
            created_at: Set(seen),
            updated_at: Set(seen),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap();
        discovery_results::ActiveModel {
            discovery_run_id: Set(run.id),
            ip_address: Set("192.168.0.10".into()),
            mac_address: Set(Some(mac.into())),
            confidence: Set(50),
            first_seen_at: Set(seen),
            last_seen_at: Set(seen),
            created_at: Set(seen),
            updated_at: Set(seen),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap();
        run.id
    }

    #[tokio::test]
    async fn conflitos_usam_a_ultima_run_concluida_de_cada_rede() {
        let db = db().await;
        let semanal = network(&db, "192.168.0.0/24").await;
        let outra = network(&db, "10.0.0.0/24").await;
        run_with(&db, semanal, "completed", "aa:aa:aa:aa:aa:01").await;
        run_with(&db, semanal, "completed", "aa:aa:aa:aa:aa:02").await;
        run_with(&db, semanal, "failed", "aa:aa:aa:aa:aa:03").await;
        run_with(&db, outra, "completed", "aa:aa:aa:aa:aa:04").await;

        let mut macs: Vec<String> = latest_run_results_with_mac(&db, None)
            .await
            .unwrap()
            .into_iter()
            .filter_map(|result| result.mac_address)
            .collect();
        macs.sort();
        assert_eq!(macs, ["aa:aa:aa:aa:aa:02", "aa:aa:aa:aa:aa:04"]);
    }

    #[tokio::test]
    async fn a_run_em_andamento_substitui_a_anterior_da_mesma_rede() {
        let db = db().await;
        let rede = network(&db, "192.168.0.0/24").await;
        let outra = network(&db, "10.0.0.0/24").await;
        run_with(&db, rede, "completed", "aa:aa:aa:aa:aa:01").await;
        run_with(&db, outra, "completed", "aa:aa:aa:aa:aa:04").await;
        // A auditoria roda antes de a run ser marcada `completed`.
        let current = run_with(&db, rede, "running", "aa:aa:aa:aa:aa:02").await;

        let mut macs: Vec<String> = latest_run_results_with_mac(&db, Some(current))
            .await
            .unwrap()
            .into_iter()
            .filter_map(|result| result.mac_address)
            .collect();
        macs.sort();
        assert_eq!(macs, ["aa:aa:aa:aa:aa:02", "aa:aa:aa:aa:aa:04"]);
    }

    /// O roteador guarda os IPs que o aparelho já teve: não é MAC duplicado. Dois
    /// IPs vistos pela própria varredura continuam sendo.
    #[tokio::test]
    async fn memoria_do_roteador_nao_vira_mac_duplicado() {
        for (sources, expected) in [
            (serde_json::json!(["snmp_arp"]), 0),
            (serde_json::json!(["arp", "snmp_arp"]), 1),
        ] {
            let db = db().await;
            let rede = network(&db, "192.168.0.0/24").await;
            let mac = "40:ca:63:7d:2b:58";
            let run = run_with(&db, rede, "completed", mac).await;
            let now = Utc::now().fixed_offset();
            for ip in ["192.168.0.244", "192.168.0.245"] {
                discovery_results::ActiveModel {
                    discovery_run_id: Set(run),
                    ip_address: Set(ip.into()),
                    mac_address: Set(Some(mac.into())),
                    confidence: Set(80),
                    data: Set(Some(
                        serde_json::json!({ "details": { "sources": sources.clone() } }),
                    )),
                    first_seen_at: Set(now),
                    last_seen_at: Set(now),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(&db)
                .await
                .unwrap();
            }
            let conflicts = conflicts_between(&db, Vec::new(), None).await.unwrap();
            assert_eq!(conflicts.len(), expected, "{conflicts:?}");
        }
    }

    fn vizinho(ip: &str, mac: &str, interface: &str) -> NeighborEntry {
        NeighborEntry {
            ip_address: ip.into(),
            mac_address: mac.into(),
            interface: Some(interface.into()),
            state: Some("REACHABLE".into()),
        }
    }

    async fn na_rede_do_probe(db: &DatabaseConnection, network_id: i64) {
        let probe = netmonitor_core::models::_entities::probes::ActiveModel {
            name: Set("Filial".into()),
            token_hash: Set("hash".into()),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap();
        networks::ActiveModel {
            id: Set(network_id),
            probe_id: Set(Some(probe.id)),
            ..Default::default()
        }
        .update(db)
        .await
        .unwrap();
    }

    /// Duas filiais usam 192.168.0.0/24: o .10 de uma não colide com o da outra.
    #[tokio::test]
    async fn mesma_faixa_em_sites_diferentes_nao_e_colisao() {
        let db = db().await;
        let matriz = network(&db, "192.168.0.0/24").await;
        let filial = network(&db, "192.168.0.0/24").await;
        na_rede_do_probe(&db, filial).await;
        run_with(&db, matriz, "completed", "aa:aa:aa:aa:aa:01").await;
        run_with(&db, filial, "completed", "aa:aa:aa:aa:aa:02").await;
        let device = devices::ActiveModel {
            name: Set("Servidor".into()),
            r#type: Set("server".into()),
            ip_address: Set(Some("192.168.0.10".into())),
            network_id: Set(Some(matriz)),
            status: Set("online".into()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();
        device_interfaces::ActiveModel {
            device_id: Set(device.id),
            name: Set("eth0".into()),
            mac_address: Set(Some("aa:aa:aa:aa:aa:01".into())),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();

        let conflicts = conflicts_between(&db, Vec::new(), None).await.unwrap();
        assert!(conflicts.is_empty(), "{conflicts:?}");
    }

    /// Faixas sobrepostas varridas em dias diferentes: vale a mais nova.
    #[tokio::test]
    async fn redes_sobrepostas_usam_a_varredura_mais_nova() {
        let db = db().await;
        let larga = network(&db, "192.168.0.0/16").await;
        let estreita = network(&db, "192.168.0.0/24").await;
        run_with(&db, larga, "completed", "aa:aa:aa:aa:aa:01").await;
        run_with(&db, estreita, "completed", "aa:aa:aa:aa:aa:02").await;
        let conflicts = conflicts_between(&db, Vec::new(), None).await.unwrap();
        assert!(conflicts.is_empty(), "{conflicts:?}");
    }

    /// Todo aparelho com IPv6 tem ao menos dois endereços no mesmo MAC, e um
    /// roteador responde com o mesmo MAC em cada VLAN.
    #[tokio::test]
    async fn ipv6_e_vlans_nao_sao_mac_clonado() {
        let db = db().await;
        let mac = "aa:aa:aa:aa:aa:01";
        let conflicts = conflicts_between(
            &db,
            vec![
                vizinho("192.168.0.10", mac, "eth0"),
                vizinho("fe80::a8aa:aaff:feaa:aa01", mac, "eth0"),
                vizinho("2001:db8::10", mac, "eth0"),
                vizinho("192.168.20.1", mac, "eth0.20"),
            ],
            None,
        )
        .await
        .unwrap();
        assert!(conflicts.is_empty(), "{conflicts:?}");

        // Dois IPv4 no mesmo segmento continuam sendo avisados.
        let conflicts = conflicts_between(
            &db,
            vec![
                vizinho("192.168.0.10", mac, "eth0"),
                vizinho("192.168.0.11", mac, "eth0"),
            ],
            None,
        )
        .await
        .unwrap();
        assert_eq!(conflicts.len(), 1);
    }

    #[test]
    fn serializacao_de_conflict_type() {
        let json = serde_json::to_string(&ConflictType::IpCollision).unwrap();
        assert_eq!(json, "\"ipCollision\"");
        let json_mac = serde_json::to_string(&ConflictType::MacDuplicated).unwrap();
        assert_eq!(json_mac, "\"macDuplicated\"");
    }
}
