//! Adapter FDB somente-leitura para OpenWrt / Linux bridge via [`DeviceTransport`].
//!
//! Respeita ADR 012 e ADR 016: toda E/S passa pelo `DeviceTransport` (central
//! ou agente remoto via `Command::DeviceIo`, sem alterar o protocolo do agente)
//! e só opera com credencial SSH já disponível (chave dedicada ou sessão ativa).
//!
//! Coleta em uma única chamada somente-leitura:
//! 1. `/sys/class/net/*/brif/*` (membros de cada bridge e `port_no`);
//! 2. `bridge fdb show` (DSA / `ip-bridge`, com suporte a VLAN e hardware offload);
//! 3. `brctl showmacs <br>` (fallback nativo do BusyBox no OpenWrt mínimo);
//! 4. `iwinfo <iface> assoclist` (estações Wi-Fi associadas em APs OpenWrt).

use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use loco_rs::app::AppContext;
use netmonitor_core::{
    devices::access::DedicatedPlatform,
    models::{_entities::device_interfaces as interfaces_entity, device_interfaces, devices},
    shared::errors::{AppError, AppResult},
};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};

use super::{
    normalize_unicast_mac, FdbCollectorAdapter, FdbObservation, FdbPortRef, FdbSourceKind,
};
use crate::plugins::{
    dedicated_access::suggested_platform,
    transport::{DeviceIoCall, DeviceIoReply, DeviceTransport, Endpoint, Login},
};

pub const OPENWRT_OWNED_SOURCES: &[FdbSourceKind] = &[FdbSourceKind::OpenwrtSsh];

/// Timeout curto para coleta FDB em segundo plano sem travar o ciclo.
const SSH_FDB_TIMEOUT_MS: u64 = 8_000;

/// Comando POSIX estritamente somente-leitura para OpenWrt e hosts Linux com bridge.
pub const OPENWRT_FDB_COMMAND: &str = concat!(
    "printf '===BRIF===\\n'; ",
    "for p in /sys/class/net/*/brif/*; do [ -e \"$p\" ] || continue; ",
    "br=${p#/sys/class/net/}; br=${br%%/brif/*}; dev=${p##*/}; ",
    "no=$(cat \"$p/port_no\" 2>/dev/null); ",
    "printf '%s %s %s\\n' \"$br\" \"$dev\" \"$no\"; done; ",
    "printf '===FDB===\\n'; ",
    "if command -v bridge >/dev/null 2>&1; then bridge fdb show 2>/dev/null; fi; ",
    "printf '===BRCTL===\\n'; ",
    "if command -v brctl >/dev/null 2>&1; then ",
    "for b in /sys/class/net/*/bridge; do [ -d \"$b\" ] || continue; ",
    "br=${b#/sys/class/net/}; br=${br%/bridge}; ",
    "printf 'BRIDGE %s\\n' \"$br\"; brctl showmacs \"$br\" 2>/dev/null; done; fi; ",
    "printf '===IWINFO===\\n'; ",
    "if command -v iwinfo >/dev/null 2>&1; then ",
    "for w in $(iwinfo 2>/dev/null | awk '/ESSID:/{print $1}'); do ",
    "printf 'IFACE %s\\n' \"$w\"; iwinfo \"$w\" assoclist 2>/dev/null; done; fi"
);

/// Indica se o nome representa uma bridge virtual criada por Docker
/// (`br-<8+ hex>`, ex.: `br-0123456789ab`) ou outro runtime de containers/VMs
/// (`docker*`, `virbr*`, `cni*`, `flannel*`, `podman*`).
#[must_use]
pub fn is_container_bridge_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    if lower.starts_with("docker")
        || lower.starts_with("virbr")
        || lower.starts_with("cni")
        || lower.starts_with("flannel")
        || lower.starts_with("podman")
    {
        return true;
    }
    if let Some(suffix) = lower.strip_prefix("br-") {
        return suffix.len() >= 8 && suffix.bytes().all(|b| b.is_ascii_hexdigit());
    }
    false
}

/// Indica se o nome representa uma porta virtual de container (`veth*`) ou
/// bridge de container.
#[must_use]
pub fn is_container_port_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    lower.starts_with("veth") || is_container_bridge_name(&lower)
}

/// Indica se uma interface cadastrada representa uma bridge Linux real
/// (`br-*`, `bridge*`, `br0`… ou `if_type == "bridge"`), excluindo bridges de
/// container/Docker (`docker*`, `virbr*`, `cni*`, `flannel*`, `podman*`,
/// `br-<8+ hex>`) e portas `veth*`.
#[must_use]
pub fn is_bridge_interface(iface: &device_interfaces::Model) -> bool {
    let lower = iface.name.trim().to_ascii_lowercase();
    if is_container_port_name(&lower) {
        return false;
    }
    if iface
        .r#type
        .as_deref()
        .is_some_and(|kind| kind.eq_ignore_ascii_case("bridge"))
    {
        return true;
    }
    lower == "bridge"
        || lower.starts_with("br-")
        || lower.starts_with("bridge")
        || lower
            .strip_prefix("br")
            .and_then(|rest| rest.chars().next())
            .is_some_and(|ch| ch.is_ascii_digit())
}

fn is_network_infra_type(device_type: &str) -> bool {
    matches!(
        device_type.trim().to_ascii_lowercase().as_str(),
        "router" | "switch" | "access_point" | "ap" | "firewall"
    )
}

fn known_platform_text(device: &devices::Model) -> String {
    [
        &device.observed_os,
        &device.operating_system,
        &device.firmware_version,
        &device.vendor,
    ]
    .into_iter()
    .flatten()
    .map(|value| value.to_ascii_lowercase())
    .collect::<Vec<_>>()
    .join(" ")
}

/// Verifica se o equipamento é alvo elegível para coleta FDB OpenWrt/Linux bridge:
///
/// - **OpenWrt**: `openwrt` no OS observado/cadastrado, firmware ou fabricante;
/// - **Linux de infraestrutura de rede**: Linux com tipo `router`, `switch`,
///   `access_point`, `ap` ou `firewall`;
/// - **Linux com bridge cadastrada**: Linux com interface `br-*` / `bridge*` ou
///   `if_type == "bridge"` em `interfaces`.
///
/// Servidores e estações Linux comuns (sem bridge) **não** são alvo automático,
/// e equipamentos MikroTik/RouterOS ficam de fora (têm adapter próprio).
#[must_use]
pub fn is_openwrt_or_linux_bridge_device(
    device: &devices::Model,
    interfaces: &[device_interfaces::Model],
) -> bool {
    if suggested_platform(device) == Some(DedicatedPlatform::Mikrotik) {
        return false;
    }
    if suggested_platform(device) == Some(DedicatedPlatform::Openwrt) {
        return true;
    }
    let known = known_platform_text(device);
    if known.contains("openwrt") {
        return true;
    }
    if !known.contains("linux") {
        return false;
    }
    is_network_infra_type(&device.r#type) || interfaces.iter().any(is_bridge_interface)
}

/// Verifica se o equipamento é OpenWrt ou Linux de infraestrutura de rede
/// compatível com `bridge fdb`/`brctl` (sem inspecionar interfaces do banco).
#[must_use]
pub fn is_openwrt_or_linux_device(device: &devices::Model) -> bool {
    is_openwrt_or_linux_bridge_device(device, &[])
}

/// Interpreta um número de porta sysfs (`0x1`, `0x0a` ou decimal `1`).
fn parse_port_no(raw: &str) -> Option<u32> {
    let trimmed = raw.trim();
    if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        u32::from_str_radix(hex, 16).ok()
    } else {
        trimmed.parse::<u32>().ok()
    }
}

/// Metadados extraídos de `===BRIF===` (`/sys/class/net/<br>/brif/*`).
#[derive(Debug, Default)]
pub struct BrifInfo {
    /// Todas as bridges masters observadas em sysfs.
    pub bridge_masters: BTreeSet<String>,
    /// Bridges de container (nome Docker/CNI/Podman/libvirt ou cujos membros
    /// são exclusivamente `veth*`) que devem ser ignoradas no FDB.
    pub excluded_bridges: BTreeSet<String>,
    /// Mapa `(bridge_lower, port_no) -> nome da interface membro`.
    pub port_map: BTreeMap<(String, u32), String>,
}

/// Interpreta a seção `===BRIF===`: devolve bridges masters, bridges excluídas
/// (container / somente `veth*`) e o mapa `(bridge_name, port_no) -> member_interface`.
#[must_use]
pub fn parse_brif_section(section: &str) -> BrifInfo {
    let mut bridge_masters = BTreeSet::new();
    let mut members_by_bridge = BTreeMap::<String, Vec<String>>::new();
    let mut port_map = BTreeMap::new();
    for line in section.lines() {
        let mut parts = line.split_whitespace();
        let (Some(bridge), Some(member)) = (parts.next(), parts.next()) else {
            continue;
        };
        let bridge_lower = bridge.to_ascii_lowercase();
        let member_lower = member.to_ascii_lowercase();
        bridge_masters.insert(bridge_lower.clone());
        members_by_bridge
            .entry(bridge_lower.clone())
            .or_default()
            .push(member_lower);
        if let Some(port_no) = parts.next().and_then(parse_port_no) {
            port_map.insert((bridge_lower, port_no), member.to_owned());
        }
    }
    let mut excluded_bridges = BTreeSet::new();
    for (bridge, members) in &members_by_bridge {
        if is_container_bridge_name(bridge)
            || (!members.is_empty() && members.iter().all(|member| is_container_port_name(member)))
        {
            excluded_bridges.insert(bridge.clone());
        }
    }
    BrifInfo {
        bridge_masters,
        excluded_bridges,
        port_map,
    }
}

/// Interpreta a saída pura de `bridge fdb show`.
///
/// Descarta entradas locais (`permanent`, `local` ou `self` sem `master`),
/// MACs multicast/broadcast, referências ao próprio master da bridge e portas
/// ou bridges de containers (`veth*`, `docker*`, `br-<hex>`, bridges somente
/// `veth*`).
#[must_use]
pub fn parse_bridge_fdb_show(
    section: &str,
    bridge_masters: &BTreeSet<String>,
    excluded_bridges: &BTreeSet<String>,
    source_device_id: i64,
    observed_at: DateTime<Utc>,
) -> Vec<FdbObservation> {
    let mut out = Vec::new();
    for line in section.lines() {
        let tokens: Vec<&str> = line.split_whitespace().collect();
        if tokens.len() < 3 {
            continue;
        }
        let Some(mac_address) = normalize_unicast_mac(tokens[0]) else {
            continue;
        };
        let has_flag = |flag: &str| {
            tokens[1..]
                .iter()
                .any(|token| token.eq_ignore_ascii_case(flag))
        };
        if has_flag("permanent") || has_flag("local") {
            continue;
        }
        let has_master = has_flag("master");
        if has_flag("self") && !has_master {
            continue;
        }

        let master = tokens
            .windows(2)
            .find(|pair| pair[0].eq_ignore_ascii_case("master"))
            .map(|pair| pair[1]);
        if master.is_some_and(|br| {
            is_container_bridge_name(br) || excluded_bridges.contains(&br.to_ascii_lowercase())
        }) {
            continue;
        }

        let dev = tokens
            .windows(2)
            .find(|pair| pair[0].eq_ignore_ascii_case("dev"))
            .map(|pair| pair[1]);
        let Some(interface_name) = dev else {
            continue;
        };
        if is_container_port_name(interface_name) {
            continue;
        }
        // Entradas aprendidas na própria interface master da bridge não indicam porta física.
        if bridge_masters.contains(&interface_name.to_ascii_lowercase()) {
            continue;
        }
        let vlan_id = tokens
            .windows(2)
            .find(|pair| pair[0].eq_ignore_ascii_case("vlan"))
            .and_then(|pair| pair[1].parse::<i32>().ok())
            .filter(|vlan| *vlan > 0 && *vlan <= 4094);

        out.push(FdbObservation {
            source_device_id,
            mac_address,
            port: FdbPortRef {
                interface_id: None,
                interface_name: Some(interface_name.to_owned()),
                if_index: None,
                bridge_port: None,
            },
            vlan_id,
            source_kind: FdbSourceKind::OpenwrtSsh,
            observed_at,
        });
    }
    out
}

/// Interpreta a saída de `brctl showmacs <bridge>` precedida por linhas `BRIDGE <nome>`.
#[must_use]
pub fn parse_brctl_showmacs(
    section: &str,
    brif: &BrifInfo,
    source_device_id: i64,
    observed_at: DateTime<Utc>,
) -> Vec<FdbObservation> {
    let mut out = Vec::new();
    let mut current_bridge: Option<String> = None;
    for line in section.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("BRIDGE ") {
            let name = rest.trim();
            if !name.is_empty() {
                current_bridge = Some(name.to_ascii_lowercase());
            }
            continue;
        }
        if current_bridge
            .as_deref()
            .is_some_and(|br| is_container_bridge_name(br) || brif.excluded_bridges.contains(br))
        {
            continue;
        }
        let tokens: Vec<&str> = trimmed.split_whitespace().collect();
        if tokens.len() < 3 {
            continue;
        }
        let Ok(port_no) = tokens[0].parse::<u32>() else {
            continue;
        };
        let Some(mac_address) = normalize_unicast_mac(tokens[1]) else {
            continue;
        };
        if tokens[2].eq_ignore_ascii_case("yes") {
            continue;
        }
        let interface_name = current_bridge
            .as_ref()
            .and_then(|bridge| brif.port_map.get(&(bridge.clone(), port_no)).cloned());
        if interface_name
            .as_deref()
            .is_some_and(is_container_port_name)
        {
            continue;
        }
        if interface_name.is_none() && port_no == 0 {
            continue;
        }
        out.push(FdbObservation {
            source_device_id,
            mac_address,
            port: FdbPortRef {
                interface_id: None,
                interface_name,
                if_index: None,
                bridge_port: i32::try_from(port_no).ok(),
            },
            vlan_id: None,
            source_kind: FdbSourceKind::OpenwrtSsh,
            observed_at,
        });
    }
    out
}

/// Interpreta a saída de `iwinfo <iface> assoclist` precedida por `IFACE <nome>`.
#[must_use]
pub fn parse_iwinfo_assoclist(
    section: &str,
    source_device_id: i64,
    observed_at: DateTime<Utc>,
) -> Vec<FdbObservation> {
    let mut out = Vec::new();
    let mut current_iface: Option<String> = None;
    for line in section.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("IFACE ") {
            let name = rest.trim();
            if !name.is_empty() {
                current_iface = Some(name.to_owned());
            }
            continue;
        }
        // Linhas indentadas são estatísticas RX/TX da estação anterior.
        if line.starts_with(' ') || line.starts_with('\t') {
            continue;
        }
        let Some(first) = trimmed.split_whitespace().next() else {
            continue;
        };
        let Some(mac_address) = normalize_unicast_mac(first) else {
            continue;
        };
        let Some(interface_name) = current_iface.clone() else {
            continue;
        };
        if is_container_port_name(&interface_name) {
            continue;
        }
        out.push(FdbObservation {
            source_device_id,
            mac_address,
            port: FdbPortRef {
                interface_id: None,
                interface_name: Some(interface_name),
                if_index: None,
                bridge_port: None,
            },
            vlan_id: None,
            source_kind: FdbSourceKind::OpenwrtSsh,
            observed_at,
        });
    }
    out
}

/// Interpreta a saída combinada do comando [`OPENWRT_FDB_COMMAND`] (ou saída pura
/// de `bridge fdb show` sem marcadores) em observações normalizadas e deduplicadas.
#[must_use]
pub fn parse_openwrt_fdb_output(
    output: &str,
    source_device_id: i64,
    observed_at: DateTime<Utc>,
) -> Vec<FdbObservation> {
    if !output.contains("===BRIF===")
        && !output.contains("===FDB===")
        && !output.contains("===BRCTL===")
        && !output.contains("===IWINFO===")
    {
        return dedup_observations(parse_bridge_fdb_show(
            output,
            &BTreeSet::new(),
            &BTreeSet::new(),
            source_device_id,
            observed_at,
        ));
    }

    let mut brif_buf = String::new();
    let mut fdb_buf = String::new();
    let mut brctl_buf = String::new();
    let mut iwinfo_buf = String::new();
    let mut section = "";

    for line in output.lines() {
        let trimmed = line.trim();
        match trimmed {
            "===BRIF===" => section = "brif",
            "===FDB===" => section = "fdb",
            "===BRCTL===" => section = "brctl",
            "===IWINFO===" => section = "iwinfo",
            _ => match section {
                "brif" => {
                    brif_buf.push_str(line);
                    brif_buf.push('\n');
                }
                "fdb" => {
                    fdb_buf.push_str(line);
                    fdb_buf.push('\n');
                }
                "brctl" => {
                    brctl_buf.push_str(line);
                    brctl_buf.push('\n');
                }
                "iwinfo" => {
                    iwinfo_buf.push_str(line);
                    iwinfo_buf.push('\n');
                }
                _ => {}
            },
        }
    }

    let brif = parse_brif_section(&brif_buf);
    let mut combined = parse_bridge_fdb_show(
        &fdb_buf,
        &brif.bridge_masters,
        &brif.excluded_bridges,
        source_device_id,
        observed_at,
    );
    combined.extend(parse_brctl_showmacs(
        &brctl_buf,
        &brif,
        source_device_id,
        observed_at,
    ));
    combined.extend(parse_iwinfo_assoclist(
        &iwinfo_buf,
        source_device_id,
        observed_at,
    ));
    dedup_observations(combined)
}

/// Deduplica `(mac, interface_name)` mantendo a entrada mais rica (a que traz `vlan_id`).
fn dedup_observations(entries: Vec<FdbObservation>) -> Vec<FdbObservation> {
    let mut best = BTreeMap::<(String, String), FdbObservation>::new();
    for entry in entries {
        let port_key = entry
            .port
            .interface_name
            .as_deref()
            .map(str::to_ascii_lowercase)
            .or_else(|| entry.port.bridge_port.map(|port| format!("port:{port}")))
            .unwrap_or_default();
        if port_key.is_empty() {
            continue;
        }
        let key = (entry.mac_address.clone(), port_key);
        match best.get(&key) {
            Some(existing) if existing.vlan_id.is_some() && entry.vlan_id.is_none() => {}
            _ => {
                best.insert(key, entry);
            }
        }
    }
    best.into_values().collect()
}

/// Executa a coleta OpenWrt FDB usando um [`DeviceTransport`] injetado
/// (permite testes determinísticos com `FakeTransport` e uso real com
/// `LocalTransport` ou `AgentTransport`).
pub async fn collect_with_transport(
    transport: &dyn DeviceTransport,
    endpoint: Endpoint,
    login: Login,
    source_device_id: i64,
    observed_at: DateTime<Utc>,
) -> AppResult<Vec<FdbObservation>> {
    let reply = transport
        .execute(&DeviceIoCall::SshExec {
            endpoint,
            login,
            command: OPENWRT_FDB_COMMAND.to_owned(),
            timeout_ms: SSH_FDB_TIMEOUT_MS,
        })
        .await?;
    let DeviceIoReply::Exec { stdout, .. } = reply else {
        return Err(AppError::Internal(anyhow::anyhow!(
            "resposta inesperada ao coletar FDB OpenWrt via SSH"
        )));
    };
    Ok(parse_openwrt_fdb_output(
        &stdout,
        source_device_id,
        observed_at,
    ))
}

pub struct OpenwrtSshFdbAdapter;

#[async_trait]
impl FdbCollectorAdapter for OpenwrtSshFdbAdapter {
    fn name(&self) -> &'static str {
        "openwrt_ssh"
    }

    fn owned_sources(&self) -> &'static [FdbSourceKind] {
        OPENWRT_OWNED_SOURCES
    }

    fn supports(&self, device: &devices::Model) -> bool {
        is_openwrt_or_linux_device(device)
    }

    fn supports_with_interfaces(
        &self,
        device: &devices::Model,
        interfaces: &[device_interfaces::Model],
    ) -> bool {
        is_openwrt_or_linux_bridge_device(device, interfaces)
    }

    async fn collect(
        &self,
        ctx: &AppContext,
        device: &devices::Model,
    ) -> AppResult<Option<Vec<FdbObservation>>> {
        if !self.supports(device) {
            let known = known_platform_text(device);
            if !known.contains("linux") {
                return Ok(None);
            }
            let interfaces = device_interfaces::Entity::find()
                .filter(interfaces_entity::Column::DeviceId.eq(device.id))
                .all(&ctx.db)
                .await?;
            if !self.supports_with_interfaces(device, &interfaces) {
                return Ok(None);
            }
        }
        let Some((transport, endpoint, login)) =
            super::service::resolve_ssh_access(ctx, device).await?
        else {
            return Ok(None);
        };
        let entries =
            collect_with_transport(transport.as_ref(), endpoint, login, device.id, Utc::now())
                .await?;
        Ok(Some(entries))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_openwrt_combina_bridge_fdb_brctl_e_iwinfo_filtrando_locais_e_masters() {
        let sample = "\
===BRIF===
br-lan lan1 0x1
br-lan lan2 0x2
br-lan phy0-ap0 0x3
===FDB===
aa:bb:cc:dd:ee:01 dev lan1 vlan 1 master br-lan
aa:bb:cc:dd:ee:02 dev lan2 vlan 10 master br-lan offload
77:88:99:aa:bb:cc dev br-lan vlan 1 self permanent
77:88:99:aa:bb:cd dev lan1 vlan 1 master br-lan permanent
77:88:99:aa:bb:ce dev lan1 self
01:00:5e:00:00:fb dev lan1 self permanent
33:33:00:00:00:01 dev lan2 master br-lan
aa:bb:cc:dd:ee:99 dev br-lan master br-lan
===BRCTL===
BRIDGE br-lan
port no\tmac addr\t\tis local?\tageing timer
  1\taa:bb:cc:dd:ee:01\tno\t\t   1.20
  2\t77:88:99:aa:bb:cd\tyes\t\t   0.00
  3\tde:ad:be:ef:00:10\tno\t\t   5.40
===IWINFO===
IFACE phy0-ap0
DE:AD:BE:EF:00:10  -58 dBm / -95 dBm (SNR 37)  120 ms ago
\tRX: 144.4 MBit/s                                1234 Pkts.
\tTX: 144.4 MBit/s                                5678 Pkts.
DE:AD:BE:EF:00:11  -64 dBm / -95 dBm (SNR 31)  240 ms ago
";
        let now = Utc::now();
        let obs = parse_openwrt_fdb_output(sample, 10, now);

        let summary: Vec<(&str, Option<&str>, Option<i32>)> = obs
            .iter()
            .map(|entry| {
                (
                    entry.mac_address.as_str(),
                    entry.port.interface_name.as_deref(),
                    entry.vlan_id,
                )
            })
            .collect();
        assert_eq!(
            summary,
            vec![
                ("aa:bb:cc:dd:ee:01", Some("lan1"), Some(1)),
                ("aa:bb:cc:dd:ee:02", Some("lan2"), Some(10)),
                ("de:ad:be:ef:00:10", Some("phy0-ap0"), None),
                ("de:ad:be:ef:00:11", Some("phy0-ap0"), None),
            ]
        );
        assert!(obs
            .iter()
            .all(|entry| entry.source_kind == FdbSourceKind::OpenwrtSsh));
    }

    #[test]
    fn parse_openwrt_aceita_saida_pura_de_bridge_fdb_show() {
        let sample = "\
00:11:22:33:44:55 dev eth0.20 vlan 20 master br-lan
66:77:88:99:aa:bb dev eth0 self permanent
";
        let obs = parse_openwrt_fdb_output(sample, 3, Utc::now());
        assert_eq!(obs.len(), 1);
        assert_eq!(obs[0].mac_address, "00:11:22:33:44:55");
        assert_eq!(obs[0].port.interface_name.as_deref(), Some("eth0.20"));
        assert_eq!(obs[0].vlan_id, Some(20));
    }

    fn make_device(
        device_type: &str,
        os: Option<&str>,
        observed_os: Option<&str>,
        firmware: Option<&str>,
        vendor: Option<&str>,
    ) -> devices::Model {
        let now = Utc::now().fixed_offset();
        devices::Model {
            id: 1,
            site_id: None,
            network_id: None,
            parent_id: None,
            ip_address: Some("10.0.0.10".into()),
            name: "dev".into(),
            r#type: device_type.into(),
            vendor: vendor.map(Into::into),
            model: None,
            serial_number: None,
            description: None,
            is_monitored: true,
            snmp_enabled: false,
            snmp_profile_id: None,
            snmp_poll_interval_seconds: 60,
            access_mode: None,
            operating_system: os.map(Into::into),
            syslog_server_address: None,
            system_key: None,
            link_interface_id: None,
            link_interface_name: None,
            firmware_version: firmware.map(Into::into),
            observed_os: observed_os.map(Into::into),
            observed_os_source: None,
            observed_os_reason: None,
            status: "online".into(),
            last_seen_at: None,
            created_at: now,
            updated_at: now,
        }
    }

    fn make_iface(name: &str, if_type: Option<&str>) -> device_interfaces::Model {
        let now = Utc::now().fixed_offset();
        device_interfaces::Model {
            id: 1,
            device_id: 1,
            snmp_index: Some(1),
            name: name.into(),
            description: None,
            alias: None,
            mac_address: None,
            r#type: if_type.map(Into::into),
            speed: None,
            admin_status: Some("up".into()),
            oper_status: Some("up".into()),
            last_seen_at: None,
            created_at: now,
            updated_at: now,
            in_octets: None,
            out_octets: None,
            in_errors: None,
            out_errors: None,
            counters_at: None,
            device_admin_status: None,
        }
    }

    #[test]
    fn servidor_linux_comum_nao_e_alvo_automatico_mas_openwrt_infra_e_bridge_sao() {
        // Regressão A2: servidor ou estação Linux comum sem bridge NÃO pode casar!
        let linux_server = make_device("server", Some("Ubuntu 24.04 Linux"), None, None, None);
        let linux_workstation = make_device("workstation", None, Some("Debian Linux"), None, None);
        assert!(!is_openwrt_or_linux_device(&linux_server));
        assert!(!is_openwrt_or_linux_bridge_device(
            &linux_server,
            &[make_iface("eth0", Some("ethernetCsmacd"))]
        ));
        assert!(!is_openwrt_or_linux_device(&linux_workstation));

        // Servidor Linux COM interface de bridge cadastrada (br-* ou if_type == "bridge") casa!
        assert!(is_openwrt_or_linux_bridge_device(
            &linux_server,
            &[make_iface("br-lan", Some("ethernetCsmacd"))]
        ));
        assert!(is_openwrt_or_linux_bridge_device(
            &linux_server,
            &[make_iface("lanbridge", Some("bridge"))]
        ));

        // Linux explicitamente de infraestrutura de rede casa!
        for infra_type in ["router", "switch", "access_point", "ap", "firewall"] {
            let infra = make_device(infra_type, Some("Linux 6.6"), None, None, None);
            assert!(
                is_openwrt_or_linux_device(&infra),
                "infra Linux do tipo {infra_type} deve ser elegível"
            );
        }

        // OpenWrt (em OS, firmware ou vendor) casa independentemente do tipo!
        let openwrt_by_fw = make_device("other", None, None, Some("OpenWrt 23.05.4"), None);
        let openwrt_by_os = make_device("ap", Some("OpenWrt"), None, None, None);
        assert!(is_openwrt_or_linux_device(&openwrt_by_fw));
        assert!(is_openwrt_or_linux_device(&openwrt_by_os));

        // MikroTik/RouterOS NUNCA casa no adapter OpenWrt/Linux!
        let mikrotik = make_device(
            "router",
            Some("RouterOS 7.15"),
            None,
            None,
            Some("MikroTik"),
        );
        assert!(!is_openwrt_or_linux_device(&mikrotik));
    }

    #[test]
    fn servidor_linux_com_docker_e_veth_nao_e_elegivel_para_coleta_fdb() {
        // B4: Docker cria `docker0`, `br-<12 hex>` e `veth*` — um servidor Linux
        // comum rodando Docker NÃO pode casar em `supports_with_interfaces`!
        let docker_host = make_device("server", Some("Ubuntu 24.04 Linux"), None, None, None);
        let docker_ifaces = vec![
            make_iface("eth0", Some("ethernetCsmacd")),
            make_iface("docker0", Some("bridge")),
            make_iface("br-0123456789ab", Some("bridge")),
            make_iface("virbr0", Some("bridge")),
            make_iface("cni0", Some("bridge")),
            make_iface("flannel.1", Some("bridge")),
            make_iface("podman0", Some("bridge")),
            make_iface("veth1a2b3c", Some("ethernetCsmacd")),
        ];
        assert!(
            !OpenwrtSshFdbAdapter.supports_with_interfaces(&docker_host, &docker_ifaces),
            "servidor Linux com apenas bridges Docker/container e veth* deve retornar false"
        );

        // Com uma bridge física real (`br-lan`) ao lado das bridges Docker, casa normalmente.
        let mut with_real_bridge = docker_ifaces;
        with_real_bridge.push(make_iface("br-lan", Some("bridge")));
        assert!(OpenwrtSshFdbAdapter.supports_with_interfaces(&docker_host, &with_real_bridge));
    }

    #[test]
    fn parser_exclui_bridges_docker_e_somente_veth_preservando_bridge_real() {
        // B4: bridge Docker `br-0123456789ab` (membros `veth*`), bridge customizada
        // cujos membros são todos `veth*` e `docker0` são totalmente descartados;
        // apenas a bridge real `br-lan` (`lan1`) entra no FDB!
        let sample = "\
===BRIF===
br-0123456789ab veth1a2b3c 0x1
br-0123456789ab veth4d5e6f 0x2
docker0 veth999999 0x1
br-app-containers veth777777 0x1
br-lan lan1 0x1
===FDB===
02:42:ac:12:00:02 dev veth1a2b3c master br-0123456789ab
02:42:ac:12:00:03 dev veth4d5e6f master br-0123456789ab
02:42:ac:11:00:02 dev veth999999 master docker0
02:42:ac:13:00:02 dev custom0 master br-app-containers
02:42:ac:14:00:02 dev veth888888 master br-lan
02:42:ac:15:00:02 dev br-0123456789ab master br-0123456789ab
aa:bb:cc:dd:ee:01 dev lan1 vlan 1 master br-lan
===BRCTL===
BRIDGE br-0123456789ab
port no\tmac addr\t\tis local?\tageing timer
  1\t02:42:ac:12:00:09\tno\t\t   1.00
BRIDGE br-app-containers
port no\tmac addr\t\tis local?\tageing timer
  1\t02:42:ac:13:00:09\tno\t\t   1.00
BRIDGE br-lan
port no\tmac addr\t\tis local?\tageing timer
  1\taa:bb:cc:dd:ee:02\tno\t\t   2.00
===IWINFO===
";
        let obs = parse_openwrt_fdb_output(sample, 42, Utc::now());
        let summary: Vec<(&str, Option<&str>)> = obs
            .iter()
            .map(|entry| {
                (
                    entry.mac_address.as_str(),
                    entry.port.interface_name.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            summary,
            vec![
                ("aa:bb:cc:dd:ee:01", Some("lan1")),
                ("aa:bb:cc:dd:ee:02", Some("lan1")),
            ],
            "nenhum MAC de container, veth* ou bridge Docker pode entrar no FDB: {summary:?}"
        );
    }
}
