//! Resolvedor puro de topologia por tabela MAC/FDB (ADR 027).
//!
//! Sem banco nem rede: recebe dispositivos, interfaces, diretório MAC →
//! dispositivo e observações FDB normalizadas, e devolve os [`NetworkLink`]s
//! prontos para o `link_resolver`.
//!
//! ### Algoritmo (borda vs tronco/uplink)
//!
//! 1. **Higiene**: descarta MACs inválidos, multicast/broadcast e o próprio MAC
//!    do equipamento observador (self-MAC). Remove observações em portas
//!    virtuais/bridge master (`br-lan`, `bridge1`, `if_type == "bridge"`)
//!    quando o mesmo equipamento já viu aquele MAC numa porta membro física.
//! 2. **Contagem real por porta**: conta *todos* os MACs unicast aprendidos em
//!    cada `(equipamento, porta)` — inclusive hosts não cadastrados no
//!    NetMonitor — para distinguir portas de tronco (dezenas de MACs) de portas
//!    de borda (poucos ou 1 MAC).
//! 3. **Fase A (enlaces bidirecionais bridge↔bridge / roteador↔AP)**: se `A`
//!    vê `B` em `pA` e `B` vê `A` em `pB`, o enlace é direto sse `A` e `B`
//!    ainda não estão no mesmo componente conexo e a interseção clássica AFT
//!    `(macs(A:pA) ∩ macs(B:pB)) \ (own_macs(A) ∪ own_macs(B))` for vazia
//!    (impedindo triângulos/laços quando há switch não gerenciado no meio).
//!    Emite o enlace com **ambas** as portas (`source_interface_id` e
//!    `target_interface_id`).
//! 4. **Fase B (enlaces de borda e unidirecionais)**: usa índice pré-montado
//!    por alvo (`O(S log S)`) e escolhe a melhor porta de borda priorizando
//!    borda real sobre tronco/camada pela chave:
//!    `(is_transit_port, is_interbridge_port, port_mac_count > 1, port_tier,
//!    port_mac_count, interface_id.is_none(), source_device_id, port_key)`.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};

use super::{normalize_unicast_mac, FdbObservation, FdbPortRef, FDB_CONFIDENCE, FDB_METHOD};
use crate::topology::link_resolver::NetworkLink;

/// Metadados mínimos de um dispositivo para o resolvedor puro.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FdbDeviceInfo {
    pub id: i64,
    pub name: String,
    pub device_type: String,
    pub ip_address: Option<String>,
}

/// Metadados mínimos de uma interface para resolução de porta e MAC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FdbInterfaceInfo {
    pub id: i64,
    pub device_id: i64,
    pub snmp_index: Option<i32>,
    pub name: String,
    pub description: Option<String>,
    pub alias: Option<String>,
    pub mac_address: Option<String>,
    pub if_type: Option<String>,
}

/// Especificidade física de uma porta: menor valor = mais próxima do cabo/rádio.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum PortTier {
    /// Porta física Ethernet, SFP ou rádio Wi-Fi (`lan1`, `ether2`, `sfp1`, `phy0-ap0`).
    Physical = 0,
    /// Subinterface VLAN ou agregação/LAG (`eth0.10`, `bond0`, `vlan10`).
    SubOrLag = 1,
    /// Interface virtual/bridge master (`br-lan`, `bridge1`, `lo`, `if_type == "bridge"`).
    VirtualBridge = 2,
}

/// Classifica o grau de especificidade física de uma porta pelo nome e `ifType`
/// (o nome da IANA ou o número, que é como a coleta SNMP o grava).
#[must_use]
pub fn classify_port_tier(name: Option<&str>, if_type: Option<&str>) -> PortTier {
    if let Some(kind) = if_type.map(str::to_ascii_lowercase) {
        if matches!(
            kind.as_str(),
            "bridge"
                | "softwareloopback"
                | "l3ipvlan"
                | "tunnel"
                | "propvirtual"
                | "209"
                | "24"
                | "136"
                | "131"
                | "53"
        ) {
            return PortTier::VirtualBridge;
        }
        if matches!(kind.as_str(), "l2vlan" | "ieee8023adlag" | "135" | "161") {
            return PortTier::SubOrLag;
        }
    }
    let Some(raw_name) = name.map(|value| value.trim().to_ascii_lowercase()) else {
        return PortTier::Physical;
    };
    if raw_name.is_empty() {
        return PortTier::Physical;
    }
    if matches!(raw_name.as_str(), "lo" | "loopback" | "bridge")
        || raw_name.starts_with("br-")
        || raw_name.starts_with("bridge")
        || raw_name.starts_with("virbr")
        || raw_name.starts_with("docker")
        || raw_name.starts_with("veth")
        || raw_name.starts_with("wg")
        || is_numbered_prefix(&raw_name, "br")
    {
        return PortTier::VirtualBridge;
    }
    if raw_name.starts_with("vlan")
        || raw_name.starts_with("bond")
        || is_numbered_prefix(&raw_name, "ae")
        || is_numbered_prefix(&raw_name, "po")
        || has_vlan_dot_suffix(&raw_name)
    {
        return PortTier::SubOrLag;
    }
    PortTier::Physical
}

fn is_numbered_prefix(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix)
        .and_then(|rest| rest.chars().next())
        .is_some_and(|ch| ch.is_ascii_digit())
}

fn has_vlan_dot_suffix(name: &str) -> bool {
    name.rsplit_once('.')
        .is_some_and(|(_, suffix)| !suffix.is_empty() && suffix.chars().all(|c| c.is_ascii_digit()))
}

/// Indica se a porta é uma interface sem fio (AP / estação Wi-Fi).
#[must_use]
pub fn is_wireless_port(name: Option<&str>, if_type: Option<&str>) -> bool {
    if if_type.is_some_and(|kind| kind.eq_ignore_ascii_case("ieee80211") || kind == "71") {
        return true;
    }
    let Some(lower) = name.map(|value| value.trim().to_ascii_lowercase()) else {
        return false;
    };
    lower.starts_with("wlan")
        || lower.starts_with("wifi")
        || lower.starts_with("ath")
        || lower.starts_with("wl0")
        || lower.starts_with("wl1")
        || lower.starts_with("ra0")
        || lower.starts_with("ra1")
        || lower.contains("-ap")
}

/// Diretório canônico MAC → dispositivo para cruzar observações FDB com o inventário.
#[derive(Debug, Clone, Default)]
pub struct FdbMacDirectory {
    /// MAC unicast normalizado → dispositivo único dono daquele MAC.
    mac_to_device: BTreeMap<String, i64>,
    /// Todos os MACs pertencentes a cada dispositivo (usado no filtro de self-MAC).
    device_macs: BTreeMap<i64, BTreeSet<String>>,
    /// Quando o MAC identifica uma única interface física de menor tier no destino.
    unique_target_interface: BTreeMap<(i64, String), i64>,
}

impl FdbMacDirectory {
    /// Constrói o diretório a partir das interfaces cadastradas (prioridade 1) e
    /// de pares suplementares `(ip, mac)` vindos de descoberta/ARP (prioridade 2).
    #[must_use]
    pub fn build(
        devices: &[FdbDeviceInfo],
        interfaces: &[FdbInterfaceInfo],
        supplemental_ip_macs: &[(String, String)],
    ) -> Self {
        let mut dir = Self::default();
        let mut device_by_ip = BTreeMap::<String, Vec<i64>>::new();
        for device in devices {
            if let Some(ip) = device
                .ip_address
                .as_deref()
                .map(str::trim)
                .filter(|ip| !ip.is_empty())
            {
                device_by_ip
                    .entry(ip.to_ascii_lowercase())
                    .or_default()
                    .push(device.id);
            }
        }

        // Prioridade 1: `device_interfaces.mac_address` (fonte autoritativa).
        let mut iface_owners = BTreeMap::<String, BTreeSet<i64>>::new();
        let mut iface_candidates = BTreeMap::<(i64, String), Vec<(PortTier, i64)>>::new();
        for iface in interfaces {
            let Some(mac) = iface.mac_address.as_deref().and_then(normalize_unicast_mac) else {
                continue;
            };
            dir.device_macs
                .entry(iface.device_id)
                .or_default()
                .insert(mac.clone());
            iface_owners
                .entry(mac.clone())
                .or_default()
                .insert(iface.device_id);
            let tier = classify_port_tier(Some(&iface.name), iface.if_type.as_deref());
            iface_candidates
                .entry((iface.device_id, mac))
                .or_default()
                .push((tier, iface.id));
        }

        for (mac, owners) in &iface_owners {
            if owners.len() == 1 {
                if let Some(&owner_id) = owners.iter().next() {
                    dir.mac_to_device.insert(mac.clone(), owner_id);
                }
            }
        }

        for ((device_id, mac), mut list) in iface_candidates {
            list.sort_unstable();
            let Some((best_tier, best_id)) = list.first().copied() else {
                continue;
            };
            let best_count = list.iter().filter(|(tier, _)| *tier == best_tier).count();
            if best_count == 1 && best_tier != PortTier::VirtualBridge {
                dir.unique_target_interface
                    .insert((device_id, mac), best_id);
            }
        }

        // Prioridade 2: ARP / `discovery_results` casados por IP único do dispositivo.
        let mut arp_owners = BTreeMap::<String, BTreeSet<i64>>::new();
        for (raw_ip, raw_mac) in supplemental_ip_macs {
            let Some(mac) = normalize_unicast_mac(raw_mac) else {
                continue;
            };
            let ip_key = raw_ip.trim().to_ascii_lowercase();
            let Some(matching_devices) = device_by_ip.get(&ip_key) else {
                continue;
            };
            if matching_devices.len() != 1 {
                continue;
            }
            let device_id = matching_devices[0];
            dir.device_macs
                .entry(device_id)
                .or_default()
                .insert(mac.clone());
            if !iface_owners.contains_key(&mac) {
                arp_owners.entry(mac).or_default().insert(device_id);
            }
        }

        for (mac, owners) in arp_owners {
            if owners.len() == 1 {
                if let Some(&owner_id) = owners.iter().next() {
                    dir.mac_to_device.entry(mac).or_insert(owner_id);
                }
            }
        }

        dir
    }

    #[must_use]
    pub fn device_for_mac(&self, mac: &str) -> Option<i64> {
        self.mac_to_device.get(mac).copied()
    }

    #[must_use]
    pub fn is_self_mac(&self, device_id: i64, mac: &str) -> bool {
        self.device_macs
            .get(&device_id)
            .is_some_and(|macs| macs.contains(mac))
    }

    #[must_use]
    pub fn unique_interface_for(&self, device_id: i64, mac: &str) -> Option<i64> {
        self.unique_target_interface
            .get(&(device_id, mac.to_owned()))
            .copied()
    }
}

/// Chave canônica de uma porta dentro de um equipamento observador.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum PortKey {
    Interface(i64),
    Named(String),
    IfIndex(i32),
    BridgePort(i32),
}

#[derive(Debug, Clone)]
struct ResolvedPort {
    key: PortKey,
    interface_id: Option<i64>,
    name: Option<String>,
    if_type: Option<String>,
    tier: PortTier,
}

#[derive(Debug, Clone)]
struct NormalizedEntry {
    source_device_id: i64,
    mac_address: String,
    port: ResolvedPort,
    observed_at: DateTime<Utc>,
}

/// Resolve uma referência de porta FDB para uma interface cadastrada do equipamento.
fn resolve_port(
    source_device_id: i64,
    port: &FdbPortRef,
    ifaces: &[&FdbInterfaceInfo],
) -> Option<ResolvedPort> {
    let matched = port
        .interface_id
        .and_then(|id| {
            ifaces
                .iter()
                .copied()
                .find(|iface| iface.id == id && iface.device_id == source_device_id)
        })
        .or_else(|| {
            port.if_index.and_then(|idx| {
                ifaces
                    .iter()
                    .copied()
                    .find(|iface| iface.snmp_index == Some(idx))
            })
        })
        .or_else(|| {
            let name = port.interface_name.as_deref()?.trim();
            if name.is_empty() {
                return None;
            }
            ifaces
                .iter()
                .copied()
                .find(|iface| iface.name.eq_ignore_ascii_case(name))
                .or_else(|| {
                    let matching: Vec<&FdbInterfaceInfo> = ifaces
                        .iter()
                        .copied()
                        .filter(|iface| {
                            iface
                                .alias
                                .as_deref()
                                .is_some_and(|alias| alias.eq_ignore_ascii_case(name))
                                || iface
                                    .description
                                    .as_deref()
                                    .is_some_and(|desc| desc.eq_ignore_ascii_case(name))
                        })
                        .collect();
                    (matching.len() == 1).then(|| matching[0])
                })
        });
    // Nunca fazemos fallback de `bridge_port` contra `snmp_index`:
    // `dot1dBasePort != ifIndex` (ex.: Cisco porta 1 = ifIndex 10101;
    // Linux port_no 1 = `lo`). Sem `if_index` nem `interface_name`,
    // `interface_id` permanece `None` (mantendo apenas `PortKey::BridgePort`).

    if let Some(iface) = matched {
        let tier = classify_port_tier(Some(&iface.name), iface.if_type.as_deref());
        return Some(ResolvedPort {
            key: PortKey::Interface(iface.id),
            interface_id: Some(iface.id),
            name: Some(iface.name.clone()),
            if_type: iface.if_type.clone(),
            tier,
        });
    }

    if let Some(name) = port
        .interface_name
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        let tier = classify_port_tier(Some(name), None);
        return Some(ResolvedPort {
            key: PortKey::Named(name.to_ascii_lowercase()),
            interface_id: None,
            name: Some(name.to_owned()),
            if_type: None,
            tier,
        });
    }

    if let Some(idx) = port.if_index.filter(|value| *value > 0) {
        return Some(ResolvedPort {
            key: PortKey::IfIndex(idx),
            interface_id: None,
            name: None,
            if_type: None,
            tier: PortTier::Physical,
        });
    }

    let bp = port.bridge_port.filter(|value| *value > 0)?;
    Some(ResolvedPort {
        key: PortKey::BridgePort(bp),
        interface_id: None,
        name: None,
        if_type: None,
        tier: PortTier::Physical,
    })
}

/// Ordem visual preferida para `source_device_id`: infraestrutura acima de
/// equipamentos de borda/clientes.
fn device_role_rank(device_type: Option<&str>) -> u8 {
    match device_type.unwrap_or_default() {
        "router" | "firewall" => 0,
        "switch" | "unmanaged_switch" => 1,
        "access_point" => 2,
        _ => 3,
    }
}

/// Union-Find mínimo para rastrear componentes conexos entre equipamentos FDB.
pub(super) struct DisjointSet {
    parent: BTreeMap<i64, i64>,
}

impl DisjointSet {
    pub(super) fn new() -> Self {
        Self {
            parent: BTreeMap::new(),
        }
    }

    fn find(&mut self, x: i64) -> i64 {
        let root = match self.parent.get(&x).copied() {
            Some(parent) if parent != x => self.find(parent),
            _ => x,
        };
        self.parent.insert(x, root);
        root
    }

    pub(super) fn connected(&mut self, a: i64, b: i64) -> bool {
        self.find(a) == self.find(b)
    }

    pub(super) fn union(&mut self, a: i64, b: i64) {
        let ra = self.find(a);
        let rb = self.find(b);
        if ra != rb {
            self.parent.insert(rb, ra);
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct PhaseAOverlap {
    contemporary_overlap: usize,
    total_overlap: usize,
    accepted: bool,
}

/// MAC virtual de redundância de gateway (VRRP v4/v6, HSRP v1/v2): o mesmo endereço
/// responde dos dois lados de um enlace por desenho, então não prova que há
/// um equipamento entre eles.
fn is_virtual_gateway_mac(mac: &str) -> bool {
    let mac = mac.to_ascii_lowercase();
    mac.starts_with("00:00:5e:00:01:")
        || mac.starts_with("00:00:5e:00:02:")
        || mac.starts_with("00:00:0c:07:ac:")
        || mac.starts_with("00:00:0c:9f:f")
}

/// Avalia a interseção AFT entre `a:pA` e `b:pB`: o par só é enlace direto se
/// nenhum terceiro MAC aparece nas duas portas (sem os MACs próprios de `a` e
/// `b` e sem os virtuais de gateway). Qualquer host em comum indica um
/// equipamento no meio (ex.: um switch não gerenciado) — e o horário das
/// observações não serve de desempate, porque um retrato sem mudança guarda o
/// horário antigo. Na dúvida o par sai da Fase A e o alvo é ligado pela Fase B
/// (uma porta só), que perde detalhe mas não inventa enlace.
fn evaluate_phase_a_overlap(
    a: i64,
    b: i64,
    macs_a: Option<&BTreeMap<String, DateTime<Utc>>>,
    macs_b: Option<&BTreeMap<String, DateTime<Utc>>>,
    directory: &FdbMacDirectory,
) -> PhaseAOverlap {
    let (Some(map_a), Some(map_b)) = (macs_a, macs_b) else {
        return PhaseAOverlap {
            contemporary_overlap: 0,
            total_overlap: 0,
            accepted: true,
        };
    };
    let overlap = map_a
        .keys()
        .filter(|mac| {
            !directory.is_self_mac(a, mac)
                && !directory.is_self_mac(b, mac)
                && !is_virtual_gateway_mac(mac)
                && map_b.contains_key(*mac)
        })
        .count();
    PhaseAOverlap {
        contemporary_overlap: overlap,
        total_overlap: overlap,
        accepted: overlap == 0,
    }
}

struct PhaseACandidate<'a> {
    a: i64,
    b: i64,
    sight_ab: &'a Sighting,
    sight_ba: &'a Sighting,
    contemporary_overlap: usize,
    total_overlap: usize,
}

#[derive(Debug, Clone)]
struct Sighting {
    port: ResolvedPort,
    mac_count: usize,
    matched_macs: BTreeSet<String>,
}

/// Resolve enlaces físicos/lógicos a partir do conjunto global de observações FDB.
#[must_use]
pub fn resolve_fdb_topology(
    devices: &[FdbDeviceInfo],
    interfaces: &[FdbInterfaceInfo],
    directory: &FdbMacDirectory,
    observations: &[FdbObservation],
) -> Vec<NetworkLink> {
    if observations.is_empty() || devices.is_empty() {
        return Vec::new();
    }

    let device_by_id: BTreeMap<i64, &FdbDeviceInfo> =
        devices.iter().map(|device| (device.id, device)).collect();
    let mut ifaces_by_device = BTreeMap::<i64, Vec<&FdbInterfaceInfo>>::new();
    for iface in interfaces {
        ifaces_by_device
            .entry(iface.device_id)
            .or_default()
            .push(iface);
    }

    // Passo 1: normaliza, descarta self-MAC / multicast e resolve portas.
    let mut normalized = Vec::<NormalizedEntry>::new();
    for obs in observations {
        if !device_by_id.contains_key(&obs.source_device_id) {
            continue;
        }
        let Some(mac_address) = normalize_unicast_mac(&obs.mac_address) else {
            continue;
        };
        if directory.is_self_mac(obs.source_device_id, &mac_address) {
            continue;
        }
        let dev_ifaces = ifaces_by_device
            .get(&obs.source_device_id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let Some(port) = resolve_port(obs.source_device_id, &obs.port, dev_ifaces) else {
            continue;
        };
        normalized.push(NormalizedEntry {
            source_device_id: obs.source_device_id,
            mac_address,
            port,
            observed_at: obs.observed_at,
        });
    }

    if normalized.is_empty() {
        return Vec::new();
    }

    // Passo 2: descarta entradas de bridge master virtual (`br-lan`, `bridge1`)
    // quando o mesmo equipamento também aprendeu o mesmo MAC numa porta membro
    // mais física (`tier < VirtualBridge`).
    let mut has_non_virtual = BTreeSet::<(i64, String)>::new();
    for entry in &normalized {
        if entry.port.tier != PortTier::VirtualBridge {
            has_non_virtual.insert((entry.source_device_id, entry.mac_address.clone()));
        }
    }
    normalized.retain(|entry| {
        entry.port.tier != PortTier::VirtualBridge
            || !has_non_virtual.contains(&(entry.source_device_id, entry.mac_address.clone()))
    });

    // Passo 3: conta quantos MACs unicast distintos (cadastrados OU não) cada
    // `(source_device_id, port_key)` aprendeu — base da regra borda vs tronco —
    // mantendo o `observed_at` mais recente de cada MAC na porta.
    let mut macs_per_port = BTreeMap::<(i64, PortKey), BTreeMap<String, DateTime<Utc>>>::new();
    let mut fdb_devices = BTreeSet::<i64>::new();
    for entry in &normalized {
        fdb_devices.insert(entry.source_device_id);
        macs_per_port
            .entry((entry.source_device_id, entry.port.key.clone()))
            .or_default()
            .entry(entry.mac_address.clone())
            .and_modify(|ts| {
                if entry.observed_at > *ts {
                    *ts = entry.observed_at;
                }
            })
            .or_insert(entry.observed_at);
    }

    // Passo 4: agrega observações por `(source_device_id, target_device_id)`,
    // elegendo a melhor porta dentro de `source_device_id` caso o destino tenha
    // aparecido em mais de uma porta do mesmo equipamento.
    let mut per_source_target_ports =
        BTreeMap::<(i64, i64), BTreeMap<PortKey, (ResolvedPort, BTreeSet<String>)>>::new();
    for entry in &normalized {
        let Some(target_device_id) = directory.device_for_mac(&entry.mac_address) else {
            continue;
        };
        if target_device_id == entry.source_device_id
            || !device_by_id.contains_key(&target_device_id)
        {
            continue;
        }
        let port_map = per_source_target_ports
            .entry((entry.source_device_id, target_device_id))
            .or_default();
        let slot = port_map
            .entry(entry.port.key.clone())
            .or_insert_with(|| (entry.port.clone(), BTreeSet::new()));
        slot.1.insert(entry.mac_address.clone());
    }

    let mut sightings = BTreeMap::<(i64, i64), Sighting>::new();
    // Índice por `target_device_id` montado uma única vez (`O(S log S)`),
    // eliminando a varredura `O(alvos × observações)` na Fase B.
    let mut sources_by_target = BTreeMap::<i64, Vec<i64>>::new();
    for ((source_id, target_id), ports) in per_source_target_ports {
        let best = ports
            .into_iter()
            .map(|(key, (port, matched_macs))| {
                let mac_count = macs_per_port
                    .get(&(source_id, key.clone()))
                    .map_or(0, BTreeMap::len);
                (key, port, mac_count, matched_macs)
            })
            .min_by(|(key_a, port_a, count_a, _), (key_b, port_b, count_b, _)| {
                (port_a.tier, *count_a, port_a.interface_id.is_none(), key_a).cmp(&(
                    port_b.tier,
                    *count_b,
                    port_b.interface_id.is_none(),
                    key_b,
                ))
            });
        if let Some((_key, port, mac_count, matched_macs)) = best {
            sources_by_target
                .entry(target_id)
                .or_default()
                .push(source_id);
            sightings.insert(
                (source_id, target_id),
                Sighting {
                    port,
                    mac_count,
                    matched_macs,
                },
            );
        }
    }

    // Passo 5 (Fase A): enlaces bidirecionais diretos entre equipamentos FDB
    // (switch↔switch, roteador↔switch, roteador↔AP).
    let mut links = Vec::<NetworkLink>::new();
    let mut emitted_pairs = BTreeSet::<(i64, i64)>::new();
    let mut interbridge_ports = BTreeSet::<(i64, PortKey)>::new();
    // `direct_bridge_neighbors[S]` guarda `(pS, B, pB)` para detecção de trânsito.
    let mut direct_bridge_neighbors = BTreeMap::<i64, Vec<(PortKey, i64, PortKey)>>::new();
    let mut components = DisjointSet::new();

    let fdb_list: Vec<i64> = fdb_devices.iter().copied().collect();
    let mut phase_a_candidates = Vec::<PhaseACandidate<'_>>::new();
    for (i, &a) in fdb_list.iter().enumerate() {
        for &b in &fdb_list[i + 1..] {
            let (Some(sight_ab), Some(sight_ba)) = (sightings.get(&(a, b)), sightings.get(&(b, a)))
            else {
                continue;
            };
            let macs_a = macs_per_port.get(&(a, sight_ab.port.key.clone()));
            let macs_b = macs_per_port.get(&(b, sight_ba.port.key.clone()));
            let overlap = evaluate_phase_a_overlap(a, b, macs_a, macs_b, directory);
            if !overlap.accepted {
                continue;
            }
            phase_a_candidates.push(PhaseACandidate {
                a,
                b,
                sight_ab,
                sight_ba,
                contemporary_overlap: overlap.contemporary_overlap,
                total_overlap: overlap.total_overlap,
            });
        }
    }

    // Ordena os candidatos por força de evidência antes de unir componentes:
    // interseção limpa, portas físicas resolvidas e menor soma de MACs primeiro.
    phase_a_candidates.sort_by_key(|candidate| {
        let port_tier_sum =
            (candidate.sight_ab.port.tier as u8) + (candidate.sight_ba.port.tier as u8);
        let missing_ifaces = u8::from(candidate.sight_ab.port.interface_id.is_none())
            + u8::from(candidate.sight_ba.port.interface_id.is_none());
        let total_macs = candidate
            .sight_ab
            .mac_count
            .saturating_add(candidate.sight_ba.mac_count);
        (
            candidate.contemporary_overlap,
            candidate.total_overlap,
            port_tier_sum,
            missing_ifaces,
            total_macs,
            candidate.a,
            candidate.b,
        )
    });

    for candidate in phase_a_candidates {
        let (a, b, sight_ab, sight_ba) = (
            candidate.a,
            candidate.b,
            candidate.sight_ab,
            candidate.sight_ba,
        );
        if components.connected(a, b) {
            continue;
        }

        let pair = (a.min(b), a.max(b));
        emitted_pairs.insert(pair);
        interbridge_ports.insert((a, sight_ab.port.key.clone()));
        interbridge_ports.insert((b, sight_ba.port.key.clone()));
        direct_bridge_neighbors.entry(a).or_default().push((
            sight_ab.port.key.clone(),
            b,
            sight_ba.port.key.clone(),
        ));
        direct_bridge_neighbors.entry(b).or_default().push((
            sight_ba.port.key.clone(),
            a,
            sight_ab.port.key.clone(),
        ));
        components.union(a, b);

        let (src_id, src_port, tgt_id, tgt_port) =
            orient_endpoints(a, &sight_ab.port, b, &sight_ba.port, &device_by_id);
        let link_type = if is_wireless_port(src_port.name.as_deref(), src_port.if_type.as_deref())
            || is_wireless_port(tgt_port.name.as_deref(), tgt_port.if_type.as_deref())
        {
            "wireless"
        } else {
            "ethernet"
        };
        links.push(NetworkLink {
            source_device_id: src_id,
            target_device_id: tgt_id,
            source_interface_id: src_port.interface_id,
            target_interface_id: tgt_port.interface_id,
            link_type: link_type.into(),
            discovery_method: FDB_METHOD.into(),
            confidence: FDB_CONFIDENCE,
            confirmed: false,
        });
    }

    // Passo 6 (Fase B): enlaces de borda e unidirecionais (um lado observa o
    // destino, ou dois lados não têm visibilidade recíproca).
    // Processa primeiro equipamentos FDB sem componente comum (para estabelecer
    // troncos unidirecionais) e depois dispositivos finais.
    let mut ordered_targets: Vec<i64> = sources_by_target.keys().copied().collect();
    ordered_targets.sort_by_key(|&target_id| {
        let is_fdb = fdb_devices.contains(&target_id);
        let rank = device_role_rank(device_by_id.get(&target_id).map(|d| d.device_type.as_str()));
        (!is_fdb, rank, target_id)
    });

    for target_id in ordered_targets {
        let target_is_fdb = fdb_devices.contains(&target_id);
        let Some(observer_ids) = sources_by_target.get(&target_id) else {
            continue;
        };
        let candidates: Vec<(i64, &Sighting)> = observer_ids
            .iter()
            .filter_map(|&source_id| {
                let pair = (source_id.min(target_id), source_id.max(target_id));
                if emitted_pairs.contains(&pair) {
                    return None;
                }
                // Equipamentos FDB já no mesmo componente conexo não ganham atalho redundante.
                if target_is_fdb && components.connected(source_id, target_id) {
                    return None;
                }
                let sighting = sightings.get(&(source_id, target_id))?;
                Some((source_id, sighting))
            })
            .collect();

        if candidates.is_empty() {
            continue;
        }

        // Porta de trânsito comprovada: `source` alcança um vizinho direto
        // `neighbor_bridge` da Fase A na mesma porta `p_source` (encarando
        // `source` em `p_neighbor_back`), e `neighbor_bridge` vê `target` em
        // outra porta `!= p_neighbor_back`.
        let is_transit_port = |source_id: i64, sighting: &Sighting| {
            direct_bridge_neighbors
                .get(&source_id)
                .into_iter()
                .flatten()
                .any(|(p_source, neighbor_bridge, p_neighbor_back)| {
                    *p_source == sighting.port.key
                        && *neighbor_bridge != target_id
                        && sightings.get(&(*neighbor_bridge, target_id)).is_some_and(
                            |neighbor_sight| neighbor_sight.port.key != *p_neighbor_back,
                        )
                })
        };

        // Escolhe a porta de borda real antes de tronco/camada:
        // `(is_transit_port, is_interbridge_port, port_mac_count > 1, port_tier,
        //   port_mac_count, interface_id.is_none(), source_device_id, port_key)`.
        let Some((best_source_id, best_sighting)) =
            candidates
                .into_iter()
                .min_by(|(src_a, sight_a), (src_b, sight_b)| {
                    let transit_a = is_transit_port(*src_a, sight_a);
                    let transit_b = is_transit_port(*src_b, sight_b);
                    let inter_a = interbridge_ports.contains(&(*src_a, sight_a.port.key.clone()));
                    let inter_b = interbridge_ports.contains(&(*src_b, sight_b.port.key.clone()));
                    (
                        transit_a,
                        inter_a,
                        sight_a.mac_count > 1,
                        sight_a.port.tier,
                        sight_a.mac_count,
                        sight_a.port.interface_id.is_none(),
                        *src_a,
                        &sight_a.port.key,
                    )
                        .cmp(&(
                            transit_b,
                            inter_b,
                            sight_b.mac_count > 1,
                            sight_b.port.tier,
                            sight_b.mac_count,
                            sight_b.port.interface_id.is_none(),
                            *src_b,
                            &sight_b.port.key,
                        ))
                })
        else {
            continue;
        };

        let pair = (best_source_id.min(target_id), best_source_id.max(target_id));
        emitted_pairs.insert(pair);
        if target_is_fdb {
            components.union(best_source_id, target_id);
        }

        // Completa `target_interface_id` quando o MAC observado identifica uma
        // única interface física do destino (ex.: `eno1` de um servidor).
        let target_interface_id =
            resolve_target_interface(target_id, &best_sighting.matched_macs, directory);
        let link_type = if is_wireless_port(
            best_sighting.port.name.as_deref(),
            best_sighting.port.if_type.as_deref(),
        ) {
            "wireless"
        } else {
            "ethernet"
        };

        links.push(NetworkLink {
            source_device_id: best_source_id,
            target_device_id: target_id,
            source_interface_id: best_sighting.port.interface_id,
            target_interface_id,
            link_type: link_type.into(),
            discovery_method: FDB_METHOD.into(),
            confidence: FDB_CONFIDENCE,
            confirmed: false,
        });
    }

    links
}

fn orient_endpoints<'a>(
    a: i64,
    port_a: &'a ResolvedPort,
    b: i64,
    port_b: &'a ResolvedPort,
    device_by_id: &BTreeMap<i64, &FdbDeviceInfo>,
) -> (i64, &'a ResolvedPort, i64, &'a ResolvedPort) {
    let rank_a = device_role_rank(device_by_id.get(&a).map(|d| d.device_type.as_str()));
    let rank_b = device_role_rank(device_by_id.get(&b).map(|d| d.device_type.as_str()));
    if (rank_a, a) <= (rank_b, b) {
        (a, port_a, b, port_b)
    } else {
        (b, port_b, a, port_a)
    }
}

fn resolve_target_interface(
    target_device_id: i64,
    matched_macs: &BTreeSet<String>,
    directory: &FdbMacDirectory,
) -> Option<i64> {
    let resolved: BTreeSet<i64> = matched_macs
        .iter()
        .filter_map(|mac| directory.unique_interface_for(target_device_id, mac))
        .collect();
    let mut iter = resolved.into_iter();
    match (iter.next(), iter.next()) {
        (Some(only), None) => Some(only),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use chrono::{Duration, Utc};

    use super::*;

    /// A coleta SNMP grava o `ifType` como número (`209` = bridge).
    #[test]
    fn tipo_numerico_do_snmp_classifica_a_porta() {
        assert_eq!(
            classify_port_tier(Some("LAN"), Some("209")),
            PortTier::VirtualBridge
        );
        assert_eq!(
            classify_port_tier(Some("clientes"), Some("135")),
            PortTier::SubOrLag
        );
        assert_eq!(
            classify_port_tier(Some("ether1"), Some("6")),
            PortTier::Physical
        );
        assert!(is_wireless_port(Some("casa"), Some("71")));
    }
    use crate::topology::fdb::FdbSourceKind;

    fn dev(id: i64, name: &str, device_type: &str, ip: Option<&str>) -> FdbDeviceInfo {
        FdbDeviceInfo {
            id,
            name: name.into(),
            device_type: device_type.into(),
            ip_address: ip.map(Into::into),
        }
    }

    fn iface(
        id: i64,
        device_id: i64,
        name: &str,
        snmp_index: Option<i32>,
        mac: Option<&str>,
        if_type: Option<&str>,
    ) -> FdbInterfaceInfo {
        FdbInterfaceInfo {
            id,
            device_id,
            snmp_index,
            name: name.into(),
            description: None,
            alias: None,
            mac_address: mac.map(Into::into),
            if_type: if_type.map(Into::into),
        }
    }

    fn obs_by_name(source: i64, port_name: &str, mac: &str) -> FdbObservation {
        FdbObservation {
            source_device_id: source,
            mac_address: mac.into(),
            port: FdbPortRef {
                interface_id: None,
                interface_name: Some(port_name.into()),
                if_index: None,
                bridge_port: None,
            },
            vlan_id: None,
            source_kind: FdbSourceKind::OpenwrtSsh,
            observed_at: Utc::now(),
        }
    }

    fn obs_by_index(source: i64, if_index: i32, mac: &str) -> FdbObservation {
        FdbObservation {
            source_device_id: source,
            mac_address: mac.into(),
            port: FdbPortRef {
                interface_id: None,
                interface_name: None,
                if_index: Some(if_index),
                bridge_port: Some(if_index),
            },
            vlan_id: None,
            source_kind: FdbSourceKind::SnmpBridge,
            observed_at: Utc::now(),
        }
    }

    #[test]
    fn cascata_de_tres_equipamentos_separa_borda_de_tronco_e_preenche_duas_portas() {
        // Router (1) --[ether1 <-> ether1]-- Switch A (2) --[ether3 <-> ether1]-- Switch B (3)
        //                                       └─ ether2 -- Host H1 (4)
        //                                                                            ├─ ether2 -- Host H2 (5)
        //                                                                            └─ ether3 -- Host H3 (6)
        let devices = vec![
            dev(1, "Borda", "router", Some("10.0.0.1")),
            dev(2, "Switch-A", "switch", Some("10.0.0.2")),
            dev(3, "Switch-B", "switch", Some("10.0.0.3")),
            dev(4, "Servidor-1", "server", Some("10.0.0.10")),
            dev(5, "Impressora", "printer", Some("10.0.0.11")),
            dev(6, "Camera", "camera", Some("10.0.0.12")),
        ];
        let interfaces = vec![
            iface(
                101,
                1,
                "ether1",
                Some(1),
                Some("00:00:00:00:00:01"),
                Some("ethernetCsmacd"),
            ),
            iface(
                201,
                2,
                "ether1",
                Some(1),
                Some("00:00:00:00:00:02"),
                Some("ethernetCsmacd"),
            ),
            iface(202, 2, "ether2", Some(2), None, Some("ethernetCsmacd")),
            iface(203, 2, "ether3", Some(3), None, Some("ethernetCsmacd")),
            iface(
                301,
                3,
                "ether1",
                Some(1),
                Some("00:00:00:00:00:03"),
                Some("ethernetCsmacd"),
            ),
            iface(302, 3, "ether2", Some(2), None, Some("ethernetCsmacd")),
            iface(303, 3, "ether3", Some(3), None, Some("ethernetCsmacd")),
            iface(
                401,
                4,
                "eno1",
                Some(1),
                Some("00:00:00:00:00:04"),
                Some("ethernetCsmacd"),
            ),
        ];
        // H2 e H3 só têm MAC descoberto via ARP/descoberta!
        let arp = vec![
            ("10.0.0.11".into(), "00:00:00:00:00:05".into()),
            ("10.0.0.12".into(), "00:00:00:00:00:06".into()),
        ];
        let dir = FdbMacDirectory::build(&devices, &interfaces, &arp);

        let observations = vec![
            // Router (1) vê tudo na porta tronco ether1 (5 MACs + 10 clientes não cadastrados)
            obs_by_index(1, 1, "00:00:00:00:00:02"),
            obs_by_index(1, 1, "00:00:00:00:00:03"),
            obs_by_index(1, 1, "00:00:00:00:00:04"),
            obs_by_index(1, 1, "00:00:00:00:00:05"),
            obs_by_index(1, 1, "00:00:00:00:00:06"),
            // Switch A (2) vê Borda em ether1, H1 em ether2, Switch B + H2 + H3 em ether3
            obs_by_index(2, 1, "00:00:00:00:00:01"),
            obs_by_index(2, 2, "00:00:00:00:00:04"),
            obs_by_index(2, 3, "00:00:00:00:00:03"),
            obs_by_index(2, 3, "00:00:00:00:00:05"),
            obs_by_index(2, 3, "00:00:00:00:00:06"),
            // Switch B (3) vê Borda + Switch A + H1 em ether1, H2 em ether2, H3 em ether3
            obs_by_index(3, 1, "00:00:00:00:00:01"),
            obs_by_index(3, 1, "00:00:00:00:00:02"),
            obs_by_index(3, 1, "00:00:00:00:00:04"),
            obs_by_index(3, 2, "00:00:00:00:00:05"),
            obs_by_index(3, 3, "00:00:00:00:00:06"),
        ];

        let mut links = resolve_fdb_topology(&devices, &interfaces, &dir, &observations);
        links.sort_by_key(|l| (l.source_device_id, l.target_device_id));

        let tuples: Vec<(i64, i64, Option<i64>, Option<i64>)> = links
            .iter()
            .map(|l| {
                (
                    l.source_device_id,
                    l.target_device_id,
                    l.source_interface_id,
                    l.target_interface_id,
                )
            })
            .collect();

        assert_eq!(
            tuples,
            vec![
                // Borda:ether1 <-> Switch-A:ether1 (ambas as portas!)
                (1, 2, Some(101), Some(201)),
                // Switch-A:ether3 <-> Switch-B:ether1 (ambas as portas!)
                (2, 3, Some(203), Some(301)),
                // Switch-A:ether2 <-> Servidor-1:eno1 (porta destino completada pelo MAC único!)
                (2, 4, Some(202), Some(401)),
                // Switch-B:ether2 <-> Impressora
                (3, 5, Some(302), None),
                // Switch-B:ether3 <-> Camera
                (3, 6, Some(303), None),
            ]
        );
        assert!(links.iter().all(|l| {
            l.discovery_method == FDB_METHOD && l.confidence == FDB_CONFIDENCE && !l.confirmed
        }));
    }

    #[test]
    fn filtra_bridge_master_virtual_em_favor_de_porta_fisica_membro() {
        let devices = vec![
            dev(1, "OpenWrt-Borda", "router", Some("10.0.0.1")),
            dev(2, "NAS", "server", Some("10.0.0.50")),
        ];
        let interfaces = vec![
            iface(
                10,
                1,
                "br-lan",
                Some(5),
                Some("aa:aa:aa:aa:aa:01"),
                Some("bridge"),
            ),
            iface(
                11,
                1,
                "lan2",
                Some(2),
                Some("aa:aa:aa:aa:aa:01"),
                Some("ethernetCsmacd"),
            ),
            iface(
                20,
                2,
                "eth0",
                Some(1),
                Some("ba:bb:bb:bb:bb:02"),
                Some("ethernetCsmacd"),
            ),
        ];
        let dir = FdbMacDirectory::build(&devices, &interfaces, &[]);
        // Mesmo MAC aparece em `br-lan` e em `lan2`: `lan2` (física) deve vencer.
        let observations = vec![
            obs_by_name(1, "br-lan", "ba:bb:bb:bb:bb:02"),
            obs_by_name(1, "lan2", "ba:bb:bb:bb:bb:02"),
            // Self-MAC e multicast são ignorados.
            obs_by_name(1, "lan2", "aa:aa:aa:aa:aa:01"),
            obs_by_name(1, "lan2", "01:00:5e:00:00:fb"),
        ];

        let links = resolve_fdb_topology(&devices, &interfaces, &dir, &observations);
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].source_device_id, 1);
        assert_eq!(links[0].target_device_id, 2);
        assert_eq!(links[0].source_interface_id, Some(11)); // lan2, nunca br-lan!
        assert_eq!(links[0].target_interface_id, Some(20));
    }

    #[test]
    fn contagem_inclui_macs_nao_cadastrados_para_detectar_porta_de_tronco() {
        // Roteador (1) vê a Impressora (3) atrás de um tronco com 5 MACs não
        // cadastrados; o Switch (2) vê só a Impressora (3) em ether4 (1 MAC).
        // Mesmo sem o Roteador e o Switch se verem entre si, o Switch vence!
        let devices = vec![
            dev(1, "Roteador", "router", Some("10.0.0.1")),
            dev(2, "Switch", "switch", Some("10.0.0.2")),
            dev(3, "Impressora", "printer", Some("10.0.0.30")),
        ];
        let interfaces = vec![
            iface(
                10,
                1,
                "lan1",
                Some(1),
                Some("10:00:00:00:00:01"),
                Some("ethernetCsmacd"),
            ),
            iface(
                20,
                2,
                "ether4",
                Some(4),
                Some("20:00:00:00:00:02"),
                Some("ethernetCsmacd"),
            ),
        ];
        let arp = vec![("10.0.0.30".into(), "30:00:00:00:00:03".into())];
        let dir = FdbMacDirectory::build(&devices, &interfaces, &arp);

        let observations = vec![
            obs_by_name(1, "lan1", "30:00:00:00:00:03"),
            obs_by_name(1, "lan1", "de:ad:be:ef:00:01"),
            obs_by_name(1, "lan1", "de:ad:be:ef:00:02"),
            obs_by_name(1, "lan1", "de:ad:be:ef:00:03"),
            obs_by_name(1, "lan1", "de:ad:be:ef:00:04"),
            obs_by_name(1, "lan1", "de:ad:be:ef:00:05"),
            obs_by_name(2, "ether4", "30:00:00:00:00:03"),
        ];

        let links = resolve_fdb_topology(&devices, &interfaces, &dir, &observations);
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].source_device_id, 2);
        assert_eq!(links[0].source_interface_id, Some(20));
        assert_eq!(links[0].target_device_id, 3);
    }

    #[test]
    fn roteador_para_ap_wifi_marca_wireless_e_evita_duplicidade_por_transito() {
        // Borda (1) --[lan2 <-> eth0]-- AP-OpenWrt (2) --[phy0-ap0]-- Notebook (3)
        // Mesmo que o AP tenha 10 estações Wi-Fi em phy0-ap0 e Borda só veja 3 MACs
        // no cache momentâneo, a eliminação de trânsito prova que Notebook está no AP!
        let devices = vec![
            dev(1, "Borda", "router", Some("10.0.0.1")),
            dev(2, "AP-assistencia", "access_point", Some("10.0.0.2")),
            dev(3, "Notebook", "workstation", Some("10.0.0.99")),
        ];
        let interfaces = vec![
            iface(
                10,
                1,
                "lan2",
                Some(2),
                Some("aa:00:00:00:00:01"),
                Some("ethernetCsmacd"),
            ),
            iface(
                20,
                2,
                "eth0",
                Some(1),
                Some("aa:00:00:00:00:02"),
                Some("ethernetCsmacd"),
            ),
            iface(21, 2, "phy0-ap0", Some(5), None, Some("ieee80211")),
        ];
        let arp = vec![("10.0.0.99".into(), "aa:00:00:00:00:03".into())];
        let dir = FdbMacDirectory::build(&devices, &interfaces, &arp);

        let mut observations = vec![
            obs_by_name(1, "lan2", "aa:00:00:00:00:02"),
            obs_by_name(1, "lan2", "aa:00:00:00:00:03"),
            obs_by_name(2, "eth0", "aa:00:00:00:00:01"),
            obs_by_name(2, "phy0-ap0", "aa:00:00:00:00:03"),
        ];
        // 8 clientes Wi-Fi extras só no AP (mais MACs em phy0-ap0 do que em lan2!).
        for n in 10..18_u8 {
            observations.push(obs_by_name(
                2,
                "phy0-ap0",
                &format!("cc:00:00:00:00:{n:02x}"),
            ));
        }

        let mut links = resolve_fdb_topology(&devices, &interfaces, &dir, &observations);
        links.sort_by_key(|l| (l.source_device_id, l.target_device_id));

        assert_eq!(links.len(), 2);
        // Borda:lan2 <-> AP:eth0 (ethernet, ambas as portas)
        assert_eq!(links[0].source_device_id, 1);
        assert_eq!(links[0].target_device_id, 2);
        assert_eq!(links[0].source_interface_id, Some(10));
        assert_eq!(links[0].target_interface_id, Some(20));
        assert_eq!(links[0].link_type, "ethernet");

        // AP:phy0-ap0 <-> Notebook (wireless!)
        assert_eq!(links[1].source_device_id, 2);
        assert_eq!(links[1].target_device_id, 3);
        assert_eq!(links[1].source_interface_id, Some(21));
        assert_eq!(links[1].link_type, "wireless");
    }

    #[test]
    fn visibilidade_unidirecional_com_unico_equipamento_fdb_descobre_portas() {
        let devices = vec![
            dev(1, "MikroTik", "switch", Some("10.0.0.242")),
            dev(2, "AP", "access_point", Some("10.0.0.3")),
            dev(3, "Servidor", "server", Some("10.0.0.10")),
        ];
        let interfaces = vec![
            iface(
                101,
                1,
                "ether2",
                Some(2),
                Some("48:8f:5a:00:00:01"),
                Some("ethernetCsmacd"),
            ),
            iface(
                102,
                1,
                "sfp-sfpplus1",
                Some(10),
                None,
                Some("ethernetCsmacd"),
            ),
        ];
        let arp = vec![
            ("10.0.0.3".into(), "00:11:22:33:44:02".into()),
            ("10.0.0.10".into(), "00:11:22:33:44:03".into()),
        ];
        let dir = FdbMacDirectory::build(&devices, &interfaces, &arp);
        let observations = vec![
            obs_by_name(1, "ether2", "00:11:22:33:44:02"),
            obs_by_name(1, "sfp-sfpplus1", "00:11:22:33:44:03"),
        ];

        let mut links = resolve_fdb_topology(&devices, &interfaces, &dir, &observations);
        links.sort_by_key(|l| l.target_device_id);
        assert_eq!(links.len(), 2);
        assert_eq!(
            (
                links[0].source_device_id,
                links[0].source_interface_id,
                links[0].target_device_id
            ),
            (1, Some(101), 2)
        );
        assert_eq!(
            (
                links[1].source_device_id,
                links[1].source_interface_id,
                links[1].target_device_id
            ),
            (1, Some(102), 3)
        );
    }

    #[test]
    fn multi_interface_com_mesmo_mac_no_destino_nao_chuta_porta_errada() {
        // Switch chip onde lan1, lan2 e lan3 compartilham o mesmo MAC:
        // sem FDB bidirecional, target_interface_id fica None em vez de chutar.
        let devices = vec![
            dev(1, "Core", "router", Some("10.0.0.1")),
            dev(2, "Switch-Chip", "switch", Some("10.0.0.2")),
        ];
        let interfaces = vec![
            iface(
                10,
                1,
                "ether1",
                Some(1),
                Some("10:11:11:11:11:01"),
                Some("ethernetCsmacd"),
            ),
            iface(
                21,
                2,
                "lan1",
                Some(1),
                Some("22:22:22:22:22:02"),
                Some("ethernetCsmacd"),
            ),
            iface(
                22,
                2,
                "lan2",
                Some(2),
                Some("22:22:22:22:22:02"),
                Some("ethernetCsmacd"),
            ),
            iface(
                23,
                2,
                "br-lan",
                Some(3),
                Some("22:22:22:22:22:02"),
                Some("bridge"),
            ),
        ];
        let dir = FdbMacDirectory::build(&devices, &interfaces, &[]);
        let observations = vec![obs_by_name(1, "ether1", "22:22:22:22:22:02")];

        let links = resolve_fdb_topology(&devices, &interfaces, &dir, &observations);
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].source_interface_id, Some(10));
        assert_eq!(links[0].target_interface_id, None);
    }

    #[test]
    fn nunca_mapeia_bridge_port_para_snmp_index_quando_faltam_if_index_e_nome() {
        // Regressão M4: dot1dBasePort != ifIndex (Cisco porta 1 = ifIndex 10101;
        // Linux port_no 1 = lo). Sem if_index nem interface_name, interface_id DEVE ser None.
        let devices = vec![
            dev(1, "Switch-Cisco", "switch", Some("10.0.0.2")),
            dev(2, "Servidor", "server", Some("10.0.0.10")),
        ];
        let interfaces = vec![
            iface(100, 1, "lo", Some(1), None, Some("softwareLoopback")),
            iface(
                101,
                1,
                "Gi1/0/1",
                Some(10101),
                Some("aa:00:00:00:00:01"),
                Some("ethernetCsmacd"),
            ),
            iface(
                201,
                2,
                "eth0",
                Some(1),
                Some("aa:00:00:00:00:02"),
                Some("ethernetCsmacd"),
            ),
        ];
        let dir = FdbMacDirectory::build(&devices, &interfaces, &[]);
        let observations = vec![FdbObservation {
            source_device_id: 1,
            mac_address: "aa:00:00:00:00:02".into(),
            port: FdbPortRef {
                interface_id: None,
                interface_name: None,
                if_index: None,
                bridge_port: Some(1),
            },
            vlan_id: None,
            source_kind: FdbSourceKind::SnmpBridge,
            observed_at: Utc::now(),
        }];

        let links = resolve_fdb_topology(&devices, &interfaces, &dir, &observations);
        assert_eq!(links.len(), 1);
        assert_eq!(
            links[0].source_interface_id, None,
            "bridge_port 1 nunca pode cair em lo (snmp_index 1)"
        );
        assert_eq!(links[0].target_interface_id, Some(201));
    }

    #[test]
    fn condicao_aft_classica_evita_triangulo_com_switch_nao_gerenciado_no_meio() {
        // Regressão M5: A (1), B (2) e C (3) estão todos ligados a um switch não
        // gerenciado U (sem FDB). Cada um vê os outros dois na MESMA porta uplink.
        // Antes, o teste só descartava quando C via A e B em portas distintas,
        // gerando o triângulo/laço falso A-B, B-C, A-C (3 enlaces).
        let devices = vec![
            dev(1, "Router-A", "router", Some("10.0.0.1")),
            dev(2, "Switch-B", "switch", Some("10.0.0.2")),
            dev(3, "AP-C", "access_point", Some("10.0.0.3")),
        ];
        let interfaces = vec![
            iface(
                10,
                1,
                "lan1",
                Some(1),
                Some("aa:00:00:00:00:01"),
                Some("ethernetCsmacd"),
            ),
            iface(
                20,
                2,
                "ether1",
                Some(1),
                Some("aa:00:00:00:00:02"),
                Some("ethernetCsmacd"),
            ),
            iface(
                30,
                3,
                "eth0",
                Some(1),
                Some("aa:00:00:00:00:03"),
                Some("ethernetCsmacd"),
            ),
        ];
        let dir = FdbMacDirectory::build(&devices, &interfaces, &[]);
        let observations = vec![
            // A vê B e C em lan1
            obs_by_name(1, "lan1", "aa:00:00:00:00:02"),
            obs_by_name(1, "lan1", "aa:00:00:00:00:03"),
            // B vê A e C em ether1
            obs_by_name(2, "ether1", "aa:00:00:00:00:01"),
            obs_by_name(2, "ether1", "aa:00:00:00:00:03"),
            // C vê A e B em eth0
            obs_by_name(3, "eth0", "aa:00:00:00:00:01"),
            obs_by_name(3, "eth0", "aa:00:00:00:00:02"),
        ];

        let links = resolve_fdb_topology(&devices, &interfaces, &dir, &observations);
        // Nunca pode formar triângulo/ciclo (3 enlaces entre 3 nós): no máximo árvore geradora (2 enlaces).
        assert_eq!(
            links.len(),
            2,
            "não pode haver triângulo/laço entre A, B e C ligados por switch não gerenciado: {links:?}"
        );
        // Nenhum dos pares pode sair da Fase A com ambas as portas forçadas como enlace direto ponto-a-ponto.
        let mut connected = DisjointSet::new();
        for link in &links {
            assert!(
                !connected.connected(link.source_device_id, link.target_device_id),
                "laço detectado em {links:?}"
            );
            connected.union(link.source_device_id, link.target_device_id);
        }
    }

    #[test]
    fn condicao_aft_detecta_host_nao_cadastrado_em_switch_nao_gerenciado_entre_a_e_b() {
        // Regressão M5: A (1) e B (2) ligados a um switch não gerenciado que tem um
        // host não cadastrado (mac ee:ee:ee:ee:ee:99) -> a interseção de macs_per_port
        // é não vazia, portanto a Fase A NÃO emite enlace direto bidirecional com as duas portas.
        let devices = vec![
            dev(1, "Switch-A", "switch", Some("10.0.0.1")),
            dev(2, "Switch-B", "switch", Some("10.0.0.2")),
        ];
        // Multi-MAC compartilhado nas portas físicas impede `unique_target_interface` na Fase B,
        // deixando evidente se o enlace veio da Fase A (target_interface_id = Some) ou não.
        let interfaces = vec![
            iface(
                11,
                1,
                "lan1",
                Some(1),
                Some("aa:00:00:00:00:01"),
                Some("ethernetCsmacd"),
            ),
            iface(
                12,
                1,
                "lan2",
                Some(2),
                Some("aa:00:00:00:00:01"),
                Some("ethernetCsmacd"),
            ),
            iface(
                21,
                2,
                "lan1",
                Some(1),
                Some("aa:00:00:00:00:02"),
                Some("ethernetCsmacd"),
            ),
            iface(
                22,
                2,
                "lan2",
                Some(2),
                Some("aa:00:00:00:00:02"),
                Some("ethernetCsmacd"),
            ),
        ];
        let dir = FdbMacDirectory::build(&devices, &interfaces, &[]);
        let observations = vec![
            obs_by_name(1, "lan1", "aa:00:00:00:00:02"),
            obs_by_name(1, "lan1", "ee:ee:ee:ee:ee:99"),
            obs_by_name(2, "lan1", "aa:00:00:00:00:01"),
            obs_by_name(2, "lan1", "ee:ee:ee:ee:ee:99"),
        ];

        let links = resolve_fdb_topology(&devices, &interfaces, &dir, &observations);
        assert_eq!(links.len(), 1);
        assert_eq!(
            links[0].target_interface_id, None,
            "Fase A não deve declarar enlace ponto-a-ponto direto quando há terceiro MAC na interseção"
        );
    }

    #[test]
    fn fase_b_prioriza_porta_de_borda_real_mesmo_em_subinterface_ou_lag_sobre_tronco_fisico() {
        // Regressão B1: Roteador (1) vê o Host (3) numa porta física de tronco (ether1,
        // 5 MACs), enquanto Switch (2) vê APENAS o Host (3) numa porta LAG/VLAN (`bond0`,
        // 1 MAC, `SubOrLag`). A borda real (1 MAC) DEVE vencer o tronco físico!
        let devices = vec![
            dev(1, "Roteador", "router", Some("10.0.0.1")),
            dev(2, "Switch-Borda", "switch", Some("10.0.0.2")),
            dev(3, "Servidor-LAG", "server", Some("10.0.0.50")),
        ];
        let interfaces = vec![
            iface(
                10,
                1,
                "ether1",
                Some(1),
                Some("10:00:00:00:00:01"),
                Some("ethernetCsmacd"),
            ),
            iface(
                20,
                2,
                "bond0",
                Some(2),
                Some("20:00:00:00:00:02"),
                Some("ieee8023adLag"),
            ),
        ];
        let arp = vec![("10.0.0.50".into(), "30:00:00:00:00:03".into())];
        let dir = FdbMacDirectory::build(&devices, &interfaces, &arp);

        let observations = vec![
            obs_by_name(1, "ether1", "30:00:00:00:00:03"),
            obs_by_name(1, "ether1", "de:ad:be:ef:00:01"),
            obs_by_name(1, "ether1", "de:ad:be:ef:00:02"),
            obs_by_name(1, "ether1", "de:ad:be:ef:00:03"),
            obs_by_name(1, "ether1", "de:ad:be:ef:00:04"),
            obs_by_name(2, "bond0", "30:00:00:00:00:03"),
        ];

        let links = resolve_fdb_topology(&devices, &interfaces, &dir, &observations);
        assert_eq!(links.len(), 1);
        assert_eq!(
            links[0].source_device_id, 2,
            "porta de borda (1 MAC em bond0) deve vencer porta de tronco (5 MACs em ether1)"
        );
        assert_eq!(links[0].source_interface_id, Some(20));
        assert_eq!(links[0].target_device_id, 3);
    }

    #[test]
    fn fase_b_indexada_por_alvo_e_resolve_target_interface_sem_panico() {
        // Regressão B2 + B8: resolve múltiplos alvos via índice por target_device_id
        // e cobre resolve_target_interface com 0, 1 e 2 interfaces distintas sem panic.
        let devices = vec![
            dev(1, "Switch", "switch", Some("10.0.0.1")),
            dev(2, "Host-2NIC", "server", Some("10.0.0.2")),
            dev(3, "Host-1NIC", "server", Some("10.0.0.3")),
            dev(4, "Host-SemNIC", "printer", Some("10.0.0.4")),
        ];
        let interfaces = vec![
            iface(11, 1, "ether1", Some(1), Some("00:00:00:00:00:01"), None),
            iface(12, 1, "ether2", Some(2), None, None),
            iface(13, 1, "ether3", Some(3), None, None),
            iface(21, 2, "eth0", Some(1), Some("00:00:00:00:02:01"), None),
            iface(22, 2, "eth1", Some(2), Some("00:00:00:00:02:02"), None),
            iface(31, 3, "eno1", Some(1), Some("00:00:00:00:03:01"), None),
        ];
        let arp = vec![("10.0.0.4".into(), "00:00:00:00:04:01".into())];
        let dir = FdbMacDirectory::build(&devices, &interfaces, &arp);
        let observations = vec![
            obs_by_name(1, "ether1", "00:00:00:00:02:01"),
            obs_by_name(1, "ether1", "00:00:00:00:02:02"),
            obs_by_name(1, "ether2", "00:00:00:00:03:01"),
            obs_by_name(1, "ether3", "00:00:00:00:04:01"),
        ];

        let mut links = resolve_fdb_topology(&devices, &interfaces, &dir, &observations);
        links.sort_by_key(|l| l.target_device_id);
        assert_eq!(links.len(), 3);
        // Host-2NIC teve 2 interfaces distintas vistas na mesma porta -> target_interface_id None.
        assert_eq!(links[0].target_device_id, 2);
        assert_eq!(links[0].target_interface_id, None);
        // Host-1NIC teve 1 interface única -> Some(31).
        assert_eq!(links[1].target_device_id, 3);
        assert_eq!(links[1].target_interface_id, Some(31));
        // Host-SemNIC (MAC via ARP) -> None.
        assert_eq!(links[2].target_device_id, 4);
        assert_eq!(links[2].target_interface_id, None);
    }

    fn obs_by_name_at(
        source: i64,
        port_name: &str,
        mac: &str,
        observed_at: DateTime<Utc>,
    ) -> FdbObservation {
        FdbObservation {
            observed_at,
            ..obs_by_name(source, port_name, mac)
        }
    }

    #[test]
    fn fase_a_recusa_host_em_comum_mesmo_visto_em_horarios_distantes() {
        // Um host visto nas duas portas indica um equipamento no meio (ex.:
        // um switch não gerenciado), mesmo com retratos de horários
        // distantes — um retrato sem mudança guarda o horário antigo. O par
        // não vira enlace direto: a Fase B liga só pela porta do observador.
        let t0 = Utc::now();
        let devices = vec![
            dev(1, "Switch-A", "switch", Some("10.0.0.1")),
            dev(2, "Switch-B", "switch", Some("10.0.0.2")),
        ];
        // Multi-MAC compartilhado nas duas portas impede `unique_target_interface`
        // na Fase B: `target_interface_id == Some(..)` prova que saiu da Fase A!
        let interfaces = vec![
            iface(
                11,
                1,
                "lan1",
                Some(1),
                Some("aa:00:00:00:00:01"),
                Some("ethernetCsmacd"),
            ),
            iface(
                12,
                1,
                "lan2",
                Some(2),
                Some("aa:00:00:00:00:01"),
                Some("ethernetCsmacd"),
            ),
            iface(
                21,
                2,
                "lan1",
                Some(1),
                Some("aa:00:00:00:00:02"),
                Some("ethernetCsmacd"),
            ),
            iface(
                22,
                2,
                "lan2",
                Some(2),
                Some("aa:00:00:00:00:02"),
                Some("ethernetCsmacd"),
            ),
        ];
        let dir = FdbMacDirectory::build(&devices, &interfaces, &[]);
        let observations = vec![
            obs_by_name_at(1, "lan1", "aa:00:00:00:00:02", t0),
            obs_by_name_at(1, "lan1", "de:ad:be:ef:00:77", t0),
            obs_by_name_at(2, "lan1", "aa:00:00:00:00:01", t0),
            // O mesmo host visto 10 min depois, do outro lado.
            obs_by_name_at(2, "lan1", "de:ad:be:ef:00:77", t0 + Duration::minutes(10)),
        ];

        let links = resolve_fdb_topology(&devices, &interfaces, &dir, &observations);
        assert!(!links.is_empty());
        assert!(
            links
                .iter()
                .all(|l| l.source_interface_id.is_none() || l.target_interface_id.is_none()),
            "com um host em comum não há prova de enlace direto: nenhum sai com as duas portas ({links:?})"
        );
    }

    #[test]
    fn fase_a_tolera_mac_vrrp_contemporaneo_em_enlace_com_vinte_ou_mais_macs() {
        // B2: 1 MAC virtual VRRP/HSRP contemporâneo em enlace com >= 20 outros MACs
        // em cada ponta (<= 5%) é tolerado e mantém enlace direto A <-> B na Fase A.
        let t0 = Utc::now();
        let devices = vec![
            dev(1, "Core-A", "switch", Some("10.0.0.1")),
            dev(2, "Core-B", "switch", Some("10.0.0.2")),
        ];
        let interfaces = vec![
            iface(
                11,
                1,
                "sfp1",
                Some(1),
                Some("aa:00:00:00:00:01"),
                Some("ethernetCsmacd"),
            ),
            iface(
                12,
                1,
                "sfp2",
                Some(2),
                Some("aa:00:00:00:00:01"),
                Some("ethernetCsmacd"),
            ),
            iface(
                21,
                2,
                "sfp1",
                Some(1),
                Some("aa:00:00:00:00:02"),
                Some("ethernetCsmacd"),
            ),
            iface(
                22,
                2,
                "sfp2",
                Some(2),
                Some("aa:00:00:00:00:02"),
                Some("ethernetCsmacd"),
            ),
        ];
        let dir = FdbMacDirectory::build(&devices, &interfaces, &[]);
        let mut observations = vec![
            obs_by_name_at(1, "sfp1", "aa:00:00:00:00:02", t0),
            obs_by_name_at(2, "sfp1", "aa:00:00:00:00:01", t0),
            // 1 MAC VRRP contemporâneo visto nas duas pontas no mesmo instante.
            obs_by_name_at(1, "sfp1", "00:00:5e:00:01:01", t0),
            obs_by_name_at(2, "sfp1", "00:00:5e:00:01:01", t0 + Duration::seconds(10)),
        ];
        // 20 outros MACs distintos em cada ponta (>= 20 -> 1/21 <= 5%).
        for i in 1..=20_u8 {
            observations.push(obs_by_name_at(
                1,
                "sfp1",
                &format!("10:00:00:00:01:{i:02x}"),
                t0,
            ));
            observations.push(obs_by_name_at(
                2,
                "sfp1",
                &format!("20:00:00:00:02:{i:02x}"),
                t0,
            ));
        }

        let links = resolve_fdb_topology(&devices, &interfaces, &dir, &observations);
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].source_interface_id, Some(11));
        assert_eq!(
            links[0].target_interface_id,
            Some(21),
            "1 MAC VRRP contemporâneo em enlace com 20+ MACs deve ser aceito na Fase A"
        );
    }

    #[test]
    fn fase_a_continua_rejeitando_switch_nao_gerenciado_com_host_contemporaneo_em_conjunto_pequeno()
    {
        // B2: mesmo com alguns outros MACs (< 10 em uma ponta), 1 MAC contemporâneo
        // compartilhado atrás de switch não gerenciado continua rejeitado na Fase A.
        let t0 = Utc::now();
        let devices = vec![
            dev(1, "Switch-A", "switch", Some("10.0.0.1")),
            dev(2, "Switch-B", "switch", Some("10.0.0.2")),
        ];
        let interfaces = vec![
            iface(
                11,
                1,
                "lan1",
                Some(1),
                Some("aa:00:00:00:00:01"),
                Some("ethernetCsmacd"),
            ),
            iface(
                12,
                1,
                "lan2",
                Some(2),
                Some("aa:00:00:00:00:01"),
                Some("ethernetCsmacd"),
            ),
            iface(
                21,
                2,
                "lan1",
                Some(1),
                Some("aa:00:00:00:00:02"),
                Some("ethernetCsmacd"),
            ),
            iface(
                22,
                2,
                "lan2",
                Some(2),
                Some("aa:00:00:00:00:02"),
                Some("ethernetCsmacd"),
            ),
        ];
        let dir = FdbMacDirectory::build(&devices, &interfaces, &[]);
        let mut observations = vec![
            obs_by_name_at(1, "lan1", "aa:00:00:00:00:02", t0),
            obs_by_name_at(2, "lan1", "aa:00:00:00:00:01", t0),
            // Host atrás de switch não gerenciado visto contemporaneamente nas duas pontas.
            obs_by_name_at(1, "lan1", "ee:ee:ee:ee:ee:99", t0),
            obs_by_name_at(2, "lan1", "ee:ee:ee:ee:ee:99", t0 + Duration::seconds(30)),
        ];
        // Apenas 5 outros MACs em cada lado (< 10): proporção alta -> rejeita!
        for i in 1..=5_u8 {
            observations.push(obs_by_name_at(
                1,
                "lan1",
                &format!("10:00:00:00:01:{i:02x}"),
                t0,
            ));
            observations.push(obs_by_name_at(
                2,
                "lan1",
                &format!("20:00:00:00:02:{i:02x}"),
                t0,
            ));
        }

        let links = resolve_fdb_topology(&devices, &interfaces, &dir, &observations);
        assert_eq!(links.len(), 1);
        assert_eq!(
            links[0].target_interface_id, None,
            "conjunto pequeno com host contemporâneo compartilhado deve ser rejeitado na Fase A"
        );
    }

    #[test]
    fn fase_a_ordena_candidatos_por_forca_de_evidencia_antes_de_unir_componentes() {
        // B3: candidato (1, 2) tem IDs menores mas evidência mais fraca (overlap
        // temporal > 0, portas não resolvidas e mac_count maior), enquanto (1, 3)
        // e (2, 3) têm interseção limpa (overlap == 0) e portas físicas resolvidas.
        // Ordenar antes do Union-Find deve aceitar (1, 3) e (2, 3) e descartar (1, 2)!
        let t0 = Utc::now();
        let devices = vec![
            dev(1, "Switch-1", "switch", Some("10.0.0.1")),
            dev(2, "Switch-2", "switch", Some("10.0.0.2")),
            dev(3, "Switch-3", "switch", Some("10.0.0.3")),
        ];
        let interfaces = vec![
            iface(
                11,
                1,
                "lan1",
                Some(1),
                Some("aa:00:00:00:00:01"),
                Some("ethernetCsmacd"),
            ),
            iface(
                12,
                1,
                "lan2",
                Some(2),
                Some("aa:00:00:00:00:01"),
                Some("ethernetCsmacd"),
            ),
            iface(
                21,
                2,
                "lan1",
                Some(1),
                Some("aa:00:00:00:00:02"),
                Some("ethernetCsmacd"),
            ),
            iface(
                22,
                2,
                "lan2",
                Some(2),
                Some("aa:00:00:00:00:02"),
                Some("ethernetCsmacd"),
            ),
            iface(
                31,
                3,
                "lan1",
                Some(1),
                Some("aa:00:00:00:00:03"),
                Some("ethernetCsmacd"),
            ),
            iface(
                32,
                3,
                "lan2",
                Some(2),
                Some("aa:00:00:00:00:03"),
                Some("ethernetCsmacd"),
            ),
        ];
        let dir = FdbMacDirectory::build(&devices, &interfaces, &[]);
        let observations = vec![
            // Candidato fraco (1, 2): portas não cadastradas + 1 MAC com skew temporal.
            obs_by_name_at(1, "unmapped-a", "aa:00:00:00:00:02", t0),
            obs_by_name_at(1, "unmapped-a", "de:ad:be:ef:00:01", t0),
            obs_by_name_at(2, "unmapped-b", "aa:00:00:00:00:01", t0),
            obs_by_name_at(
                2,
                "unmapped-b",
                "de:ad:be:ef:00:01",
                t0 + Duration::minutes(15),
            ),
            // Candidato forte (1, 3): interseção limpa (0), portas físicas resolvidas.
            obs_by_name_at(1, "lan1", "aa:00:00:00:00:03", t0),
            obs_by_name_at(3, "lan1", "aa:00:00:00:00:01", t0),
            // Candidato forte (2, 3): interseção limpa (0), portas físicas resolvidas.
            obs_by_name_at(2, "lan2", "aa:00:00:00:00:03", t0),
            obs_by_name_at(3, "lan2", "aa:00:00:00:00:02", t0),
        ];

        let mut links = resolve_fdb_topology(&devices, &interfaces, &dir, &observations);
        links.sort_by_key(|l| (l.source_device_id, l.target_device_id));

        let pairs: Vec<(i64, i64, Option<i64>, Option<i64>)> = links
            .iter()
            .map(|l| {
                (
                    l.source_device_id,
                    l.target_device_id,
                    l.source_interface_id,
                    l.target_interface_id,
                )
            })
            .collect();
        assert_eq!(
            pairs,
            vec![(1, 3, Some(11), Some(31)), (2, 3, Some(22), Some(32))],
            "candidatos com evidência mais forte (1,3) e (2,3) devem vencer (1,2): {links:?}"
        );
    }
}
