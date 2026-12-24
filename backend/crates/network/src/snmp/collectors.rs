//! Coletores puros sobre o cliente SNMP. A interpretação de OIDs não mistura
//! transporte UDP nem persistência de banco.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};

use super::client::{SnmpClient, SnmpError, SnmpValue};

pub const OID_SYS_DESCR: &str = "1.3.6.1.2.1.1.1.0";
pub const OID_SYS_OBJECT_ID: &str = "1.3.6.1.2.1.1.2.0";
pub const OID_SYS_UPTIME: &str = "1.3.6.1.2.1.1.3.0";
pub const OID_SYS_CONTACT: &str = "1.3.6.1.2.1.1.4.0";
pub const OID_SYS_NAME: &str = "1.3.6.1.2.1.1.5.0";
pub const OID_SYS_LOCATION: &str = "1.3.6.1.2.1.1.6.0";
pub const OID_ENT_PHYSICAL_MFG_NAME: &str = "1.3.6.1.2.1.47.1.1.1.1.12.1";
pub const OID_ENT_PHYSICAL_MODEL_NAME: &str = "1.3.6.1.2.1.47.1.1.1.1.13.1";

/// A identidade SNMP é dado do núcleo (o assistente do log e a identificação
/// de dispositivo a leem); o caminho da área continua valendo.
pub use netmonitor_core::devices::access::SnmpSystemInfo;

pub async fn collect_system(client: &SnmpClient) -> Result<SnmpSystemInfo, SnmpError> {
    let values = client
        .get(&[
            OID_SYS_DESCR,
            OID_SYS_OBJECT_ID,
            OID_SYS_UPTIME,
            OID_SYS_CONTACT,
            OID_SYS_NAME,
            OID_SYS_LOCATION,
        ])
        .await?;
    Ok(SnmpSystemInfo {
        sys_descr: text(&values, OID_SYS_DESCR),
        sys_object_id: text(&values, OID_SYS_OBJECT_ID),
        sys_up_time: number(&values, OID_SYS_UPTIME),
        sys_contact: text(&values, OID_SYS_CONTACT),
        sys_name: text(&values, OID_SYS_NAME),
        sys_location: text(&values, OID_SYS_LOCATION),
        hardware_vendor: None,
        hardware_model: None,
    })
}

/// Tenta enriquecer a identidade com o chassi sem comprometer o `system`.
///
/// ENTITY-MIB é opcional. A consulta fica separada porque agentes SNMPv1 podem
/// rejeitar o pacote inteiro quando recebem um OID que não conhecem; nesse caso
/// ainda preservamos `sysDescr`, `sysObjectID` e o restante da identificação.
pub async fn collect_hardware(
    client: &SnmpClient,
) -> Result<(Option<String>, Option<String>), SnmpError> {
    let values = client
        .get(&[OID_ENT_PHYSICAL_MFG_NAME, OID_ENT_PHYSICAL_MODEL_NAME])
        .await?;
    Ok((
        text(&values, OID_ENT_PHYSICAL_MFG_NAME),
        text(&values, OID_ENT_PHYSICAL_MODEL_NAME),
    ))
}

/// `ifTable` — RFC 1213.
pub const OID_IF_TABLE: &str = "1.3.6.1.2.1.2.2.1";
/// `ifXTable` — RFC 2863, contadores de 64 bits e nomes longos.
pub const OID_IF_X_TABLE: &str = "1.3.6.1.2.1.31.1.1.1";
/// `ipNetToMediaPhysAddress` — RFC 1213 / IP-MIB (tabela ARP do agente).
pub const OID_IP_NET_TO_MEDIA_PHYS_ADDRESS: &str = "1.3.6.1.2.1.4.22.1.2";
/// `ipNetToPhysicalPhysAddress` — RFC 4293 (IP-MIB moderno).
pub const OID_IP_NET_TO_PHYSICAL_PHYS_ADDRESS: &str = "1.3.6.1.2.1.4.35.1.4";
/// `ifPhysAddress` — RFC 1213 (endereço MAC de cada interface).
pub const OID_IF_PHYS_ADDRESS: &str = "1.3.6.1.2.1.2.2.1.6";

/// Entrada resolvida na tabela ARP de um agente SNMP (ex: roteador).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnmpArpEntry {
    pub ip_address: String,
    pub mac_address: String,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SnmpInterface {
    pub if_index: i32,
    pub if_name: String,
    pub if_descr: Option<String>,
    pub if_alias: Option<String>,
    pub if_type: Option<u64>,
    pub if_speed: Option<u64>,
    // A UI lê "up"/"down", não o inteiro da MIB; a conversão fica na
    // serialização para o campo continuar comparável dentro do backend.
    #[serde(serialize_with = "serialize_status")]
    pub if_admin_status: Option<u64>,
    #[serde(serialize_with = "serialize_status")]
    pub if_oper_status: Option<u64>,
    pub mac_address: Option<String>,
    /// Já existe monitor habilitado para esta interface? Preenchido por quem
    /// tem banco à mão (`service::scan_device`) — a coleta pura não sabe.
    pub is_monitored: bool,
}

/// O rótulo de um `ifType` mora no núcleo (o classificador também o lê).
pub use netmonitor_core::classifier::interfaces::if_type_label;

pub async fn collect_interfaces(client: &SnmpClient) -> Result<Vec<SnmpInterface>, SnmpError> {
    let (base, extended) = walk_interface_tables(client).await?;
    Ok(parse_interfaces(base, extended))
}

/// Lê a `ifTable` e a `ifXTable`.
///
/// Agente antigo não tem a `ifXTable`, e a falha dela é tolerada. Num
/// equipamento que **já** a respondeu, porém, ela é erro: seguir só com a
/// `ifTable` trocaria os contadores de 64 bits pelos de 32 e a coleta seguinte
/// leria a diferença como um pico de tráfego.
async fn walk_interface_tables(
    client: &SnmpClient,
) -> Result<
    (
        Vec<super::client::SnmpWalkEntry>,
        Vec<super::client::SnmpWalkEntry>,
    ),
    SnmpError,
> {
    let (base, extended) = tokio::join!(client.walk(OID_IF_TABLE), client.walk(OID_IF_X_TABLE));
    let extended = match extended {
        Ok(entries) => {
            if !entries.is_empty() {
                client.note_high_capacity();
            }
            entries
        }
        Err(error) if client.has_high_capacity() => return Err(error),
        Err(_) => Vec::new(),
    };
    Ok((base?, extended))
}

/// As interfaces e seus contadores pertencem às mesmas tabelas SNMP. Uma coleta
/// consolidada lê cada tabela só uma vez e então deriva as duas visões locais.
pub async fn collect_interfaces_and_traffic(
    client: &SnmpClient,
) -> Result<(Vec<SnmpInterface>, Vec<InterfaceTraffic>), SnmpError> {
    let (base, extended) = walk_interface_tables(client).await?;
    let interfaces = parse_interfaces(base.clone(), extended.clone());
    let traffic = parse_traffic(base, extended);
    Ok((interfaces, traffic))
}

/// Monta as interfaces a partir das linhas cruas das duas tabelas, sem
/// transporte no meio.
///
/// As tabelas entram separadas de propósito: elas numeram colunas do zero cada
/// uma, então juntá-las num mapa só fazia `ifHCInUcastPkts` (col. 7 da
/// `ifXTable`) sobrescrever `ifAdminStatus` (col. 7 da `ifTable`) e
/// `ifHCInOctets` (col. 6) sobrescrever o MAC — era daí que saíam os status e
/// endereços com valores de contador.
///
/// Separado do `collect_interfaces` também porque é aqui que vive a regra da
/// matriz de paridade #17 — `ifHighSpeed` prevalece sobre `ifSpeed` — e provar
/// isso pede linhas montadas à mão, não um agente SNMP de verdade.
#[must_use]
pub fn parse_interfaces(
    base: impl IntoIterator<Item = super::client::SnmpWalkEntry>,
    extended: impl IntoIterator<Item = super::client::SnmpWalkEntry>,
) -> Vec<SnmpInterface> {
    let base = table_rows(base);
    let extended = table_rows(extended);
    base.keys()
        .chain(extended.keys())
        .copied()
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .map(|index| {
            let row = base.get(&index);
            let extra = extended.get(&index);
            let column = |row: Option<&BTreeMap<u32, SnmpValue>>, column: u32| {
                row.and_then(|fields| fields.get(&column)).cloned()
            };
            // `ifHighSpeed` (col. 15 da ifXTable) vem em Mbps e é a única leitura
            // confiável acima de ~4,29 Gbps, onde o `ifSpeed` de 32 bits satura.
            // O filtro `> 0` importa: agente que não implementa a coluna devolve
            // 0, e aceitá-lo apagaria a velocidade real vinda do `ifSpeed`.
            let high_speed = column(extra, 15)
                .and_then(|value| value.number())
                .filter(|value| *value > 0)
                .map(|value| value * 1_000_000);
            SnmpInterface {
                if_index: index,
                if_name: column(extra, 1)
                    .or_else(|| column(row, 2))
                    .map(|value| value.text())
                    .filter(|name| !name.is_empty())
                    .unwrap_or_else(|| format!("eth{index}")),
                if_descr: non_empty_text(column(row, 2)),
                if_alias: non_empty_text(column(extra, 18)),
                if_type: column(row, 3).and_then(|value| value.number()),
                if_speed: high_speed.or_else(|| column(row, 5).and_then(|value| value.number())),
                // Idem: quem não informa fica desconhecido, e não "ligada".
                if_admin_status: column(row, 7).and_then(|value| value.number()),
                // Sem a coluna, o estado é desconhecido — nunca "no ar".
                if_oper_status: column(row, 8).and_then(|value| value.number()),
                mac_address: column(row, 6).and_then(|value| value.mac()),
                is_monitored: false,
            }
        })
        .collect()
}

pub async fn collect_arp_table(client: &SnmpClient) -> Result<Vec<SnmpArpEntry>, SnmpError> {
    let entries = match client.walk(OID_IP_NET_TO_MEDIA_PHYS_ADDRESS).await {
        Ok(entries) if !entries.is_empty() => entries,
        _ => client
            .walk(OID_IP_NET_TO_PHYSICAL_PHYS_ADDRESS)
            .await
            .unwrap_or_default(),
    };
    Ok(parse_arp_table(entries))
}

pub async fn collect_interface_macs(client: &SnmpClient) -> Result<Vec<String>, SnmpError> {
    let entries = client.walk(OID_IF_PHYS_ADDRESS).await.unwrap_or_default();
    Ok(parse_interface_macs(entries))
}

#[must_use]
pub fn parse_arp_table(
    entries: impl IntoIterator<Item = super::client::SnmpWalkEntry>,
) -> Vec<SnmpArpEntry> {
    let mut result = Vec::new();
    for entry in entries {
        let Some(mac) = entry
            .value
            .mac()
            .and_then(|m| netmonitor_core::network_tools::neighbor_cache::normalize_mac(&m))
        else {
            continue;
        };
        let oid = entry.oid.trim_start_matches('.');
        let ip = if let Some(suffix) = oid
            .strip_prefix(OID_IP_NET_TO_PHYSICAL_PHYS_ADDRESS)
            .and_then(|rest| rest.strip_prefix('.'))
        {
            // RFC 4293: <ifIndex>.<addrType>.<addrLen>.<octets...>
            // Apenas IPv4 (addrType == 1, addrLen == 4).
            let parts: Vec<&str> = suffix.split('.').collect();
            if parts.len() == 7 && parts[1] == "1" && parts[2] == "4" {
                format!("{}.{}.{}.{}", parts[3], parts[4], parts[5], parts[6])
                    .parse::<std::net::Ipv4Addr>()
                    .ok()
            } else {
                None
            }
        } else {
            let parts: Vec<&str> = oid.split('.').collect();
            if parts.len() >= 4 {
                let len = parts.len();
                format!(
                    "{}.{}.{}.{}",
                    parts[len - 4],
                    parts[len - 3],
                    parts[len - 2],
                    parts[len - 1]
                )
                .parse::<std::net::Ipv4Addr>()
                .ok()
            } else {
                None
            }
        };
        if let Some(ip) = ip {
            let s = ip.to_string();
            if !ip.is_multicast()
                && !ip.is_broadcast()
                && !ip.is_unspecified()
                && !s.ends_with(".255")
            {
                result.push(SnmpArpEntry {
                    ip_address: s,
                    mac_address: mac,
                });
            }
        }
    }
    result
}

#[must_use]
pub fn parse_interface_macs(
    entries: impl IntoIterator<Item = super::client::SnmpWalkEntry>,
) -> Vec<String> {
    entries
        .into_iter()
        .filter_map(|entry| entry.value.mac())
        .filter_map(|mac| netmonitor_core::network_tools::neighbor_cache::normalize_mac(&mac))
        .collect()
}

/// Indexa as linhas de uma tabela SNMP por `índice` e depois por `coluna`.
fn table_rows(
    entries: impl IntoIterator<Item = super::client::SnmpWalkEntry>,
) -> BTreeMap<i32, BTreeMap<u32, SnmpValue>> {
    let mut rows = BTreeMap::<i32, BTreeMap<u32, SnmpValue>>::new();
    for entry in entries {
        if let Some((column, index)) = oid_column_and_index(&entry.oid) {
            rows.entry(index).or_default().insert(column, entry.value);
        }
    }
    rows
}

fn non_empty_text(value: Option<SnmpValue>) -> Option<String> {
    value
        .map(|value| value.text())
        .filter(|text| !text.is_empty())
}

/// Mapeia `ifAdminStatus`/`ifOperStatus` (RFC 2863) para o estado do monitor.
#[must_use]
pub const fn interface_monitor_status(
    admin: u64,
    oper: u64,
) -> agent_protocol::monitoring::MonitorStatus {
    use agent_protocol::monitoring::MonitorStatus;
    if admin == 2 {
        MonitorStatus::Disabled
    } else if oper == 1 {
        MonitorStatus::Up
    } else if oper == 2 {
        MonitorStatus::Down
    } else {
        MonitorStatus::Warning
    }
}

/// Rótulo textual de `ifAdminStatus`/`ifOperStatus` (RFC 2863).
#[must_use]
pub const fn status_label(value: u64) -> &'static str {
    match value {
        1 => "up",
        2 => "down",
        3 => "testing",
        5 => "dormant",
        6 => "notPresent",
        7 => "lowerLayerDown",
        _ => "unknown",
    }
}

fn serialize_status<S: serde::Serializer>(
    value: &Option<u64>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    match value {
        Some(value) => serializer.serialize_str(status_label(*value)),
        None => serializer.serialize_none(),
    }
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InterfaceTraffic {
    pub if_index: i32,
    pub in_octets: u64,
    pub out_octets: u64,
    pub in_errors: u64,
    pub out_errors: u64,
    pub counter_bits: u8,
    pub recorded_at: DateTime<Utc>,
}
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrafficRates {
    /// `None` quando os contadores não permitem afirmar uma taxa.
    pub in_bps: Option<f64>,
    pub out_bps: Option<f64>,
    pub reboot_detected: bool,
}

pub async fn collect_traffic(client: &SnmpClient) -> Result<Vec<InterfaceTraffic>, SnmpError> {
    let (base, high_capacity) =
        tokio::join!(client.walk(OID_IF_TABLE), client.walk(OID_IF_X_TABLE));
    Ok(parse_traffic(base?, high_capacity?))
}

/// Extrai contadores de tráfego das linhas já lidas de `ifTable` e `ifXTable`.
/// Separar o parser do transporte permite reaproveitar as mesmas respostas na
/// coleta consolidada do dispositivo.
#[must_use]
pub fn parse_traffic(
    base: impl IntoIterator<Item = super::client::SnmpWalkEntry>,
    high_capacity: impl IntoIterator<Item = super::client::SnmpWalkEntry>,
) -> Vec<InterfaceTraffic> {
    let mut counters = BTreeMap::<i32, BTreeMap<u32, u64>>::new();
    for entry in base {
        if let (Some((column, index)), Some(value)) =
            (oid_column_and_index(&entry.oid), entry.value.number())
        {
            counters.entry(index).or_default().insert(column, value);
        }
    }
    let mut high = BTreeMap::<i32, BTreeMap<u32, u64>>::new();
    for entry in high_capacity {
        if let (Some((column, index)), Some(value)) =
            (oid_column_and_index(&entry.oid), entry.value.number())
        {
            high.entry(index).or_default().insert(column, value);
        }
    }
    let recorded_at = Utc::now();
    let all_indexes = counters
        .keys()
        .chain(high.keys())
        .copied()
        .collect::<std::collections::BTreeSet<_>>();
    all_indexes
        .into_iter()
        .filter_map(|if_index| {
            let hc = high.get(&if_index);
            let fields = counters.get(&if_index);
            let in_octets = hc
                .and_then(|values| values.get(&6))
                .copied()
                .or_else(|| fields.and_then(|f| f.get(&10)).copied())?;
            let out_octets = hc
                .and_then(|values| values.get(&10))
                .copied()
                .or_else(|| fields.and_then(|f| f.get(&16)).copied())?;
            Some(InterfaceTraffic {
                if_index,
                in_octets,
                out_octets,
                in_errors: fields.and_then(|f| f.get(&14)).copied().unwrap_or_default(),
                out_errors: fields.and_then(|f| f.get(&20)).copied().unwrap_or_default(),
                counter_bits: if hc
                    .map(|values| values.contains_key(&6) || values.contains_key(&10))
                    .unwrap_or(false)
                {
                    64
                } else {
                    32
                },
                recorded_at,
            })
        })
        .collect()
}
#[must_use]
pub fn calculate_rates(previous: &InterfaceTraffic, current: &InterfaceTraffic) -> (f64, f64) {
    let rates = calculate_rates_detailed(previous, current, None, None);
    (
        rates.in_bps.unwrap_or_default(),
        rates.out_bps.unwrap_or_default(),
    )
}

/// Só depois de uma ausência deste tamanho o uptime é conferido contra a
/// leitura anterior: no ciclo normal basta ele ter diminuído, e há agente que
/// reporta o uptime em segundos.
const LONG_GAP_SECONDS: f64 = 600.0;

#[must_use]
pub fn calculate_rates_detailed(
    previous: &InterfaceTraffic,
    current: &InterfaceTraffic,
    previous_uptime: Option<u64>,
    current_uptime: Option<u64>,
) -> TrafficRates {
    let seconds = (current.recorded_at - previous.recorded_at).num_milliseconds() as f64 / 1_000.0;
    let reboot_detected = previous_uptime
        .zip(current_uptime)
        .is_some_and(|(previous, current)| {
            // Fora do ar por horas, o uptime novo pode já ter passado do
            // antigo: o que denuncia é ele não cobrir o intervalo.
            #[allow(clippy::cast_precision_loss)]
            let uptime_seconds = current as f64 / 100.0;
            current < previous || (seconds > LONG_GAP_SECONDS && uptime_seconds < seconds)
        });
    if seconds <= 0.0 || reboot_detected || previous.counter_bits != current.counter_bits {
        return TrafficRates {
            in_bps: None,
            out_bps: None,
            reboot_detected,
        };
    }
    let counter_bits = current.counter_bits;
    #[allow(clippy::cast_precision_loss)]
    let rate = |previous: u64, current: u64| {
        counter_diff(previous, current, counter_bits).map(|octets| octets as f64 * 8.0 / seconds)
    };
    TrafficRates {
        in_bps: rate(previous.in_octets, current.in_octets),
        out_bps: rate(previous.out_octets, current.out_octets),
        reboot_detected,
    }
}

/// Octetos entre duas leituras; `None` quando a diferença não é tráfego
/// (contador zerado, ou troca de largura entre as leituras).
fn counter_diff(previous: u64, current: u64, counter_bits: u8) -> Option<u64> {
    const U32_MAX: u64 = u32::MAX as u64;
    if current >= previous {
        let diff = current - previous;
        // Leitura anterior de 32 bits (a `ifXTable` falhou naquela coleta) e a
        // atual de 64: a parte alta do contador apareceria como tráfego.
        (counter_bits < 64 || previous > U32_MAX || diff <= U32_MAX).then_some(diff)
    } else if counter_bits >= 64 {
        // Um contador de 64 bits só faz wrap legítimo perto de u64::MAX
        // (~1.15e18 bytes = 1 EiB); uma queda de valores menores é reset de
        // contador sem reboot (ex.: interface resetada), não wrap.
        (previous >= (1_u64 << 60)).then(|| current.wrapping_sub(previous))
    } else {
        (previous <= U32_MAX).then(|| current + (U32_MAX + 1) - previous)
    }
}

pub(crate) fn oid_column_and_index(oid: &str) -> Option<(u32, i32)> {
    let mut parts = oid.rsplit('.');
    let index = parts.next()?.parse().ok()?;
    let column = parts.next()?.parse().ok()?;
    Some((column, index))
}

#[derive(Debug, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SnmpCpuInfo {
    pub usage_percent: Option<f64>,
}
pub async fn collect_cpu(client: &SnmpClient) -> Result<SnmpCpuInfo, SnmpError> {
    let entries = client.walk("1.3.6.1.2.1.25.3.3.1.2").await?;
    let cores: Vec<_> = entries
        .iter()
        .filter_map(|entry| entry.value.number())
        .collect();
    Ok(SnmpCpuInfo {
        usage_percent: (!cores.is_empty())
            .then(|| cores.iter().sum::<u64>() as f64 / cores.len() as f64),
    })
}

#[derive(Debug, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SnmpMemoryInfo {
    pub total_kb: Option<u64>,
    pub avail_kb: Option<u64>,
    pub free_kb: Option<u64>,
    pub used_kb: Option<u64>,
    pub used_percent: Option<f64>,
}

pub const OID_MEM_TOTAL_REAL: &str = "1.3.6.1.4.1.2021.4.5.0";
pub const OID_MEM_AVAIL_REAL: &str = "1.3.6.1.4.1.2021.4.6.0";
pub const OID_MEM_BUFFER: &str = "1.3.6.1.4.1.2021.4.14.0";
pub const OID_MEM_CACHED: &str = "1.3.6.1.4.1.2021.4.15.0";
pub const OID_MEM_SYS_AVAILABLE: &str = "1.3.6.1.4.1.2021.4.27.0";

pub async fn collect_memory(client: &SnmpClient) -> Result<SnmpMemoryInfo, SnmpError> {
    let values = client
        .get(&[
            OID_MEM_TOTAL_REAL,
            OID_MEM_AVAIL_REAL,
            OID_MEM_BUFFER,
            OID_MEM_CACHED,
            OID_MEM_SYS_AVAILABLE,
        ])
        .await?;
    Ok(memory_info(
        number(&values, OID_MEM_TOTAL_REAL),
        number(&values, OID_MEM_SYS_AVAILABLE),
        number(&values, OID_MEM_AVAIL_REAL),
        number(&values, OID_MEM_BUFFER),
        number(&values, OID_MEM_CACHED),
    ))
}

pub fn memory_info(
    total: Option<u64>,
    system_available: Option<u64>,
    free: Option<u64>,
    buffers: Option<u64>,
    cached: Option<u64>,
) -> SnmpMemoryInfo {
    // Net-SNMP moderno expõe diretamente o equivalente a `MemAvailable`.
    // Em agentes antigos, aproxima com RAM livre + buffers + page cache, sem
    // misturar swap (`memTotalFree`) à capacidade física.
    let available = system_available.or_else(|| {
        free.map(|free| {
            free.saturating_add(buffers.unwrap_or_default())
                .saturating_add(cached.unwrap_or_default())
        })
    });
    let available = total
        .zip(available)
        .map(|(total, available)| available.min(total));
    let used = total
        .zip(available)
        .map(|(total, available)| total.saturating_sub(available));
    SnmpMemoryInfo {
        total_kb: total,
        avail_kb: available,
        free_kb: free,
        used_kb: used,
        used_percent: used
            .zip(total.filter(|total| *total > 0))
            .map(|(used, total)| {
                #[allow(clippy::cast_precision_loss)]
                {
                    used as f64 * 100.0 / total as f64
                }
            }),
    }
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LldpNeighbor {
    pub local_port: String,
    pub remote_port: Option<String>,
    pub remote_sys_name: Option<String>,
    pub remote_mgmt_address: Option<String>,
    pub protocol: String,
}
/// `lldpRemTable` (LLDP-MIB): índice `timeMark.localPortNum.remIndex`.
/// Colunas: 4 = `lldpRemChassisIdSubtype`, 5 = `lldpRemChassisId`,
/// 7 = `lldpRemPortId`, 8 = `lldpRemPortDesc`, 9 = `lldpRemSysName`.
pub const OID_LLDP_REM_TABLE: &str = "1.0.8802.1.1.2.1.4.1.1";
/// `lldpRemManAddrTable`: o endereço de gerência mora **no índice**
/// (`timeMark.localPortNum.remIndex.addrSubtype.addrLen.addr…`); as colunas
/// acessíveis (3 = `lldpRemManAddrIfSubtype`, ...) só servem para o walk achar a linha.
pub const OID_LLDP_REM_MAN_ADDR_TABLE: &str = "1.0.8802.1.1.2.1.4.2.1";
/// `cdpCacheTable` (CISCO-CDP-MIB): índice `ifIndex.deviceIndex`.
/// Colunas: 3 = `cdpCacheAddressType`, 4 = `cdpCacheAddress`,
/// 6 = `cdpCacheDeviceId`, 7 = `cdpCacheDevicePort`.
pub const OID_CDP_CACHE_TABLE: &str = "1.3.6.1.4.1.9.9.23.1.2.1.1";

pub async fn collect_lldp(client: &SnmpClient) -> Result<Vec<LldpNeighbor>, SnmpError> {
    let (remote, management, cdp) = tokio::join!(
        client.walk(OID_LLDP_REM_TABLE),
        client.walk(OID_LLDP_REM_MAN_ADDR_TABLE),
        client.walk(OID_CDP_CACHE_TABLE)
    );
    Ok(parse_neighbors(
        &remote.unwrap_or_default(),
        &management.unwrap_or_default(),
        &cdp.unwrap_or_default(),
    ))
}

/// IPv4 de gerência codificado no índice da `lldpRemManAddrTable`, a partir
/// do `addrSubtype`. O `lldpRemManAddr` é `OCTET STRING` não-`IMPLIED`, então
/// vem prefixado pelo tamanho (`1.4.a.b.c.d`); alguns agentes omitem o
/// tamanho (`1.a.b.c.d`) e os dois formatos são aceitos. Só IPv4 (subtipo 1).
fn lldp_management_ipv4(address_index: &[u32]) -> Option<String> {
    let octets = match address_index {
        [1, 4, a, b, c, d] | [1, a, b, c, d] => [*a, *b, *c, *d],
        _ => return None,
    };
    let [a, b, c, d] = octets.map(|octet| u8::try_from(octet).ok());
    Some(std::net::Ipv4Addr::new(a?, b?, c?, d?).to_string())
}

/// IPv4 do `cdpCacheAddress` (tipo 1 = IP): 4 bytes crus, nunca texto — o
/// `text()` de `0a 30 41 42` daria "0AB".
fn cdp_address_ipv4(value: &SnmpValue) -> Option<String> {
    match value {
        SnmpValue::Bytes(bytes) if bytes.len() == 4 => {
            Some(std::net::Ipv4Addr::new(bytes[0], bytes[1], bytes[2], bytes[3]).to_string())
        }
        SnmpValue::Text(text) => text
            .parse::<std::net::Ipv4Addr>()
            .ok()
            .map(|ip| ip.to_string()),
        _ => None,
    }
}

/// Interpreta os walks de LLDP e CDP em vizinhos. Puro: sem transporte.
#[must_use]
pub fn parse_neighbors(
    lldp_remote: &[super::client::SnmpWalkEntry],
    lldp_management: &[super::client::SnmpWalkEntry],
    cdp: &[super::client::SnmpWalkEntry],
) -> Vec<LldpNeighbor> {
    let mut neighbors = Vec::new();

    // Chave (localPortNum, remIndex): o timeMark muda a cada alteração do
    // vizinho e não identifica a linha.
    let mut lldp_fields = BTreeMap::<(u32, u32), BTreeMap<u32, String>>::new();
    for entry in lldp_remote {
        if let Some((column, index)) = table_column_and_index(&entry.oid, OID_LLDP_REM_TABLE) {
            if index.len() >= 3 {
                lldp_fields
                    .entry((index[1], index[2]))
                    .or_default()
                    .insert(column, entry.value.text());
            }
        }
    }
    let mut lldp_addresses = BTreeMap::<(u32, u32), String>::new();
    for entry in lldp_management {
        if let Some((_column, index)) =
            table_column_and_index(&entry.oid, OID_LLDP_REM_MAN_ADDR_TABLE)
        {
            if index.len() > 3 {
                if let Some(address) = lldp_management_ipv4(&index[3..]) {
                    // Primeiro IPv4 da linha vence; as várias colunas repetem o índice.
                    lldp_addresses
                        .entry((index[1], index[2]))
                        .or_insert(address);
                }
            }
        }
    }
    neighbors.extend(lldp_fields.into_iter().filter_map(|(key, fields)| {
        let non_empty = |column: u32| fields.get(&column).filter(|v| !v.is_empty()).cloned();
        let remote_sys_name = non_empty(9);
        let remote_port = non_empty(7).or_else(|| non_empty(8));
        (remote_sys_name.is_some() || remote_port.is_some()).then(|| LldpNeighbor {
            local_port: key.0.to_string(),
            remote_port,
            remote_sys_name,
            remote_mgmt_address: lldp_addresses.get(&key).cloned(),
            protocol: "lldp".into(),
        })
    }));

    let mut cdp_fields = BTreeMap::<(u32, u32), BTreeMap<u32, &SnmpValue>>::new();
    for entry in cdp {
        if let Some((column, index)) = table_column_and_index(&entry.oid, OID_CDP_CACHE_TABLE) {
            if index.len() >= 2 {
                cdp_fields
                    .entry((index[0], index[1]))
                    .or_default()
                    .insert(column, &entry.value);
            }
        }
    }
    neighbors.extend(
        cdp_fields
            .into_iter()
            .filter_map(|((local_port, _remote_index), fields)| {
                let text = |column: u32| {
                    fields
                        .get(&column)
                        .map(|value| value.text())
                        .filter(|value| !value.is_empty())
                };
                let remote_sys_name = text(6);
                let remote_port = text(7);
                let is_ip = fields.get(&3).is_none_or(|kind| kind.number() == Some(1));
                let remote_mgmt_address = fields
                    .get(&4)
                    .filter(|_| is_ip)
                    .and_then(|value| cdp_address_ipv4(value));
                (remote_sys_name.is_some() || remote_port.is_some()).then(|| LldpNeighbor {
                    local_port: local_port.to_string(),
                    remote_port,
                    remote_sys_name,
                    remote_mgmt_address,
                    protocol: "cdp".into(),
                })
            }),
    );
    neighbors
}

/// `dot1dBasePortIfIndex` — BRIDGE-MIB (RFC 1493): mapeia `dot1dBasePort` → `ifIndex`.
pub const OID_DOT1D_BASE_PORT_IF_INDEX: &str = "1.3.6.1.2.1.17.1.4.1.2";
/// `dot1dTpFdbTable` — BRIDGE-MIB (RFC 1493): tabela FDB transparente.
/// Colunas: 1 = `dot1dTpFdbAddress`, 2 = `dot1dTpFdbPort`, 3 = `dot1dTpFdbStatus`.
pub const OID_DOT1D_TP_FDB_TABLE: &str = "1.3.6.1.2.1.17.4.3.1";
/// `dot1qTpFdbTable` — Q-BRIDGE-MIB (RFC 4363): tabela FDB por FDB ID.
/// Colunas: 2 = `dot1qTpFdbPort`, 3 = `dot1qTpFdbStatus`.
pub const OID_DOT1Q_TP_FDB_TABLE: &str = "1.3.6.1.2.1.17.7.1.2.2.1";
/// `dot1qVlanFdbId` — Q-BRIDGE-MIB (RFC 4363): mapeia `(timeMark, vlanIndex)` → `dot1qFdbId`.
pub const OID_DOT1Q_VLAN_FDB_ID: &str = "1.3.6.1.2.1.17.7.1.4.2.1.3";

/// Entrada normalizada da tabela FDB/bridge obtida por SNMP (BRIDGE-MIB ou Q-BRIDGE-MIB).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SnmpFdbEntry {
    pub mac_address: String,
    pub bridge_port: i32,
    pub if_index: Option<i32>,
    pub vlan_id: Option<i32>,
    /// `"snmp_bridge"` (RFC 1493) ou `"snmp_qbridge"` (RFC 4363).
    pub source: &'static str,
}

/// Coleta a tabela FDB/bridge via SNMP (BRIDGE-MIB e Q-BRIDGE-MIB).
///
/// Um vazio só é confiável quando **todas** as tabelas FDB responderam: se uma
/// delas falhou (ex.: a `dot1qTpFdbTable` grande deu timeout enquanto a
/// `dot1dTpFdbTable` respondeu vazia, como num switch Q-BRIDGE), o resultado
/// vazio é erro — o retrato anterior fica, em vez de o switch "esvaziar" e os
/// enlaces dele sumirem e voltarem. Uma tabela que falhou ao lado de outra com
/// dados vale como retrato parcial (o que se viu está certo).
pub async fn collect_fdb(client: &SnmpClient) -> Result<Vec<SnmpFdbEntry>, SnmpError> {
    let (port_map, dot1d, dot1q, vlan_fdb) = tokio::join!(
        client.walk(OID_DOT1D_BASE_PORT_IF_INDEX),
        client.walk(OID_DOT1D_TP_FDB_TABLE),
        client.walk(OID_DOT1Q_TP_FDB_TABLE),
        client.walk(OID_DOT1Q_VLAN_FDB_ID),
    );
    let mut failed = None;
    let dot1d = dot1d.unwrap_or_else(|error| {
        failed.get_or_insert(error);
        Vec::new()
    });
    let dot1q = dot1q.unwrap_or_else(|error| {
        failed.get_or_insert(error);
        Vec::new()
    });
    let entries = parse_snmp_fdb(
        &port_map.unwrap_or_default(),
        &dot1d,
        &dot1q,
        &vlan_fdb.unwrap_or_default(),
    );
    trusted_fdb(entries, failed)
}

/// O retrato só vale se nenhuma tabela falhou ou se, mesmo com uma falha, ele
/// trouxe dados.
fn trusted_fdb<E: std::fmt::Display>(
    entries: Vec<SnmpFdbEntry>,
    failed: Option<E>,
) -> Result<Vec<SnmpFdbEntry>, E> {
    match failed {
        Some(error) if entries.is_empty() => {
            // Se repetir a cada coleta (tabela grande demais, MIB que o
            // equipamento recusa), o retrato envelhece e sai em 24 h.
            tracing::warn!(
                %error,
                "tabela FDB do SNMP falhou e a outra veio vazia: retrato anterior mantido"
            );
            Err(error)
        }
        _ => Ok(entries),
    }
}

/// Interpreta `dot1qVlanFdbId` (`1.3.6.1.2.1.17.7.1.4.2.1.3.<timeMark>.<vlanIndex> = fdbId`)
/// devolvendo o mapa inverso `fdbId -> vlanId` apenas para associações 1-para-1
/// inequívocas (quando várias VLANs compartilham o mesmo `fdbId` em SVL, o
/// `fdbId` fica ausente do mapa e `vlan_id` permanece `None`).
#[must_use]
pub fn parse_dot1q_vlan_fdb_id(entries: &[super::client::SnmpWalkEntry]) -> BTreeMap<u32, i32> {
    let mut vlans_per_fdb = BTreeMap::<u32, std::collections::BTreeSet<i32>>::new();
    for entry in entries {
        let oid = entry.oid.trim_start_matches('.');
        let Some(suffix) = oid
            .strip_prefix(OID_DOT1Q_VLAN_FDB_ID)
            .and_then(|rest| rest.strip_prefix('.'))
        else {
            continue;
        };
        let Ok(parts) = suffix
            .split('.')
            .map(str::parse::<u32>)
            .collect::<Result<Vec<_>, _>>()
        else {
            continue;
        };
        let vlan_raw = match parts.as_slice() {
            [_time_mark, vlan_index] => *vlan_index,
            [vlan_index] => *vlan_index,
            _ => continue,
        };
        let Ok(vlan_id) = i32::try_from(vlan_raw) else {
            continue;
        };
        if !(1..=4094).contains(&vlan_id) {
            continue;
        }
        let Some(fdb_id) = entry
            .value
            .number()
            .and_then(|value| u32::try_from(value).ok())
        else {
            continue;
        };
        vlans_per_fdb.entry(fdb_id).or_default().insert(vlan_id);
    }
    vlans_per_fdb
        .into_iter()
        .filter_map(|(fdb_id, vlans)| {
            let mut iter = vlans.into_iter();
            match (iter.next(), iter.next()) {
                (Some(only_vlan), None) => Some((fdb_id, only_vlan)),
                _ => None,
            }
        })
        .collect()
}

/// Interpreta `dot1dBasePortIfIndex` (`1.3.6.1.2.1.17.1.4.1.2.<bridgePort> = ifIndex`).
#[must_use]
pub fn parse_bridge_port_if_index(entries: &[super::client::SnmpWalkEntry]) -> BTreeMap<i32, i32> {
    let mut map = BTreeMap::new();
    for entry in entries {
        let oid = entry.oid.trim_start_matches('.');
        let Some(suffix) = oid
            .strip_prefix(OID_DOT1D_BASE_PORT_IF_INDEX)
            .and_then(|rest| rest.strip_prefix('.'))
        else {
            continue;
        };
        let Ok(bridge_port) = suffix.parse::<i32>() else {
            continue;
        };
        if bridge_port <= 0 {
            continue;
        }
        let Some(if_index) = entry
            .value
            .number()
            .and_then(|value| i32::try_from(value).ok())
            .filter(|value| *value > 0)
        else {
            continue;
        };
        map.insert(bridge_port, if_index);
    }
    map
}

/// Converte 6 sub-identificadores decimais do índice OID em MAC unicast normalizado.
fn mac_from_oid_octets(octets: &[u32]) -> Option<String> {
    if octets.len() != 6 {
        return None;
    }
    let mut bytes = [0_u8; 6];
    for (slot, octet) in bytes.iter_mut().zip(octets.iter()) {
        *slot = u8::try_from(*octet).ok()?;
    }
    if bytes == [0; 6] || (bytes[0] & 0x01) != 0 {
        return None;
    }
    Some(format!(
        "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5]
    ))
}

fn is_unicast_normalized_mac(mac: &str) -> bool {
    let Some(first_hex) = mac.get(..2) else {
        return false;
    };
    u8::from_str_radix(first_hex, 16).is_ok_and(|first| (first & 0x01) == 0)
        && mac != "00:00:00:00:00:00"
}

/// Filtra `dot1dTpFdbStatus` / `dot1qTpFdbStatus`:
/// 2 = invalid, 4 = self, 5 = mgmt são descartados.
fn fdb_status_allowed(status: Option<u64>) -> bool {
    !matches!(status, Some(2 | 4 | 5))
}

/// Interpreta `dot1dTpFdbTable` (BRIDGE-MIB, RFC 1493). Puro: sem transporte.
#[must_use]
pub fn parse_dot1d_fdb(
    entries: &[super::client::SnmpWalkEntry],
    port_map: &BTreeMap<i32, i32>,
) -> Vec<SnmpFdbEntry> {
    let mut rows = BTreeMap::<Vec<u32>, BTreeMap<u32, &SnmpValue>>::new();
    for entry in entries {
        if let Some((column, index)) = table_column_and_index(&entry.oid, OID_DOT1D_TP_FDB_TABLE) {
            if index.len() == 6 {
                rows.entry(index).or_default().insert(column, &entry.value);
            }
        }
    }
    rows.into_iter()
        .filter_map(|(index, fields)| {
            let status = fields.get(&3).and_then(|value| value.number());
            if !fdb_status_allowed(status) {
                return None;
            }
            let bridge_port = fields
                .get(&2)
                .and_then(|value| value.number())
                .and_then(|value| i32::try_from(value).ok())
                .filter(|port| *port > 0)?;
            let mac_address = mac_from_oid_octets(&index).or_else(|| {
                fields
                    .get(&1)
                    .and_then(|value| value.mac())
                    .and_then(|raw| {
                        netmonitor_core::network_tools::neighbor_cache::normalize_mac(&raw)
                    })
                    .filter(|mac| is_unicast_normalized_mac(mac))
            })?;
            Some(SnmpFdbEntry {
                mac_address,
                bridge_port,
                if_index: port_map.get(&bridge_port).copied(),
                vlan_id: None,
                source: "snmp_bridge",
            })
        })
        .collect()
}

/// Interpreta `dot1qTpFdbTable` (Q-BRIDGE-MIB, RFC 4363). Puro: sem transporte.
///
/// `index[0]` na `dot1qTpFdbTable` é `dot1qFdbId` — **nunca** é gravado como
/// `vlan_id` diretamente. Só preenche `vlan_id` quando `fdb_vlan_map`
/// (obtido de `dot1qVlanFdbId`) mapeia `fdb_id` de forma inequívoca para uma
/// VLAN válida (`1..=4094`).
#[must_use]
pub fn parse_dot1q_fdb(
    entries: &[super::client::SnmpWalkEntry],
    port_map: &BTreeMap<i32, i32>,
    fdb_vlan_map: &BTreeMap<u32, i32>,
) -> Vec<SnmpFdbEntry> {
    let mut rows = BTreeMap::<(u32, Vec<u32>), BTreeMap<u32, &SnmpValue>>::new();
    for entry in entries {
        if let Some((column, index)) = table_column_and_index(&entry.oid, OID_DOT1Q_TP_FDB_TABLE) {
            if index.len() == 7 {
                let fdb_id = index[0];
                rows.entry((fdb_id, index[1..].to_vec()))
                    .or_default()
                    .insert(column, &entry.value);
            }
        }
    }
    rows.into_iter()
        .filter_map(|((fdb_id, mac_octets), fields)| {
            let status = fields.get(&3).and_then(|value| value.number());
            if !fdb_status_allowed(status) {
                return None;
            }
            let bridge_port = fields
                .get(&2)
                .and_then(|value| value.number())
                .and_then(|value| i32::try_from(value).ok())
                .filter(|port| *port > 0)?;
            let mac_address = mac_from_oid_octets(&mac_octets)?;
            let vlan_id = fdb_vlan_map
                .get(&fdb_id)
                .copied()
                .filter(|vlan| *vlan > 0 && *vlan <= 4094);
            Some(SnmpFdbEntry {
                mac_address,
                bridge_port,
                if_index: port_map.get(&bridge_port).copied(),
                vlan_id,
                source: "snmp_qbridge",
            })
        })
        .collect()
}

/// Combina `dot1dBasePortIfIndex`, `dot1dTpFdbTable`, `dot1qTpFdbTable` e
/// `dot1qVlanFdbId`.
///
/// Quando o agente expõe as duas MIBs, as entradas de `Q-BRIDGE-MIB` têm
/// precedência sobre a mesma dupla `(mac, bridge_port)` vinda de `BRIDGE-MIB`.
#[must_use]
pub fn parse_snmp_fdb(
    port_entries: &[super::client::SnmpWalkEntry],
    dot1d_entries: &[super::client::SnmpWalkEntry],
    dot1q_entries: &[super::client::SnmpWalkEntry],
    vlan_fdb_entries: &[super::client::SnmpWalkEntry],
) -> Vec<SnmpFdbEntry> {
    let port_map = parse_bridge_port_if_index(port_entries);
    let fdb_vlan_map = parse_dot1q_vlan_fdb_id(vlan_fdb_entries);
    let mut merged = parse_dot1q_fdb(dot1q_entries, &port_map, &fdb_vlan_map);
    let seen: std::collections::BTreeSet<(String, i32)> = merged
        .iter()
        .map(|entry| (entry.mac_address.clone(), entry.bridge_port))
        .collect();
    for entry in parse_dot1d_fdb(dot1d_entries, &port_map) {
        if !seen.contains(&(entry.mac_address.clone(), entry.bridge_port)) {
            merged.push(entry);
        }
    }
    merged
}

fn table_column_and_index(oid: &str, base: &str) -> Option<(u32, Vec<u32>)> {
    let oid = oid
        .trim_start_matches('.')
        .split('.')
        .map(str::parse)
        .collect::<Result<Vec<u32>, _>>()
        .ok()?;
    let base = base
        .trim_start_matches('.')
        .split('.')
        .map(str::parse)
        .collect::<Result<Vec<u32>, _>>()
        .ok()?;
    oid.starts_with(&base).then_some(()).and_then(|_| {
        oid.get(base.len())
            .copied()
            .map(|column| (column, oid[base.len() + 1..].to_vec()))
    })
}

fn number(values: &BTreeMap<String, Option<SnmpValue>>, oid: &str) -> Option<u64> {
    values
        .get(oid)
        .and_then(Option::as_ref)
        .and_then(SnmpValue::number)
}
fn text(values: &BTreeMap<String, Option<SnmpValue>>, oid: &str) -> Option<String> {
    values
        .get(oid)
        .and_then(Option::as_ref)
        .map(SnmpValue::text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vazio_com_tabela_que_falhou_e_erro_e_parcial_com_dados_vale() {
        let entry = SnmpFdbEntry {
            mac_address: "aa:bb:cc:dd:ee:01".into(),
            bridge_port: 3,
            if_index: Some(3),
            vlan_id: None,
            source: "snmp_bridge",
        };
        assert!(trusted_fdb::<&str>(Vec::new(), None).unwrap().is_empty());
        assert_eq!(
            trusted_fdb(Vec::new(), Some("timeout na dot1q")),
            Err("timeout na dot1q"),
            "o vazio não é confiável se uma tabela falhou"
        );
        assert_eq!(
            trusted_fdb(vec![entry.clone()], Some("timeout na dot1q")).unwrap(),
            vec![entry],
            "o que se viu vale mesmo com a outra tabela fora"
        );
    }
    use crate::snmp::client::SnmpWalkEntry;

    #[test]
    fn memoria_prefere_disponivel_do_sistema() {
        let memory = memory_info(Some(1_000), Some(600), Some(100), Some(100), Some(200));
        assert_eq!(memory.avail_kb, Some(600));
        assert_eq!(memory.free_kb, Some(100));
        assert_eq!(memory.used_kb, Some(400));
        assert_eq!(memory.used_percent, Some(40.0));
    }

    #[test]
    fn memoria_antiga_soma_livre_buffers_e_cache_sem_ultrapassar_total() {
        let memory = memory_info(Some(1_000), None, Some(100), Some(200), Some(300));
        assert_eq!(memory.avail_kb, Some(600));
        assert_eq!(memory.used_kb, Some(400));

        let clamped = memory_info(Some(1_000), None, Some(800), Some(300), Some(200));
        assert_eq!(clamped.avail_kb, Some(1_000));
        assert_eq!(clamped.used_percent, Some(0.0));
    }

    #[test]
    fn memoria_sem_total_utilizavel_nao_inventa_percentual() {
        let memory = memory_info(Some(0), Some(0), Some(0), None, None);
        assert_eq!(memory.used_percent, None);
    }

    #[test]
    fn calcula_rollover_de_32_bits() {
        let previous = InterfaceTraffic {
            if_index: 1,
            in_octets: u32::MAX as u64 - 3,
            out_octets: u32::MAX as u64 - 3,
            in_errors: 0,
            out_errors: 0,
            counter_bits: 32,
            recorded_at: Utc::now(),
        };
        let current = InterfaceTraffic {
            if_index: 1,
            in_octets: 4,
            out_octets: 4,
            in_errors: 0,
            out_errors: 0,
            counter_bits: 32,
            recorded_at: previous.recorded_at + chrono::Duration::seconds(1),
        };
        assert_eq!(calculate_rates(&previous, &current), (64.0, 64.0));
    }

    #[test]
    fn calcula_rollover_de_64_bits() {
        let previous = InterfaceTraffic {
            if_index: 1,
            in_octets: u64::MAX - 3,
            out_octets: u64::MAX - 3,
            in_errors: 0,
            out_errors: 0,
            counter_bits: 64,
            recorded_at: Utc::now(),
        };
        let current = InterfaceTraffic {
            in_octets: 4,
            out_octets: 4,
            recorded_at: previous.recorded_at + chrono::Duration::seconds(1),
            ..previous.clone()
        };

        assert_eq!(calculate_rates(&previous, &current), (64.0, 64.0));
    }

    #[test]
    fn nao_interpreta_reboot_como_rollover() {
        let previous = InterfaceTraffic {
            if_index: 1,
            in_octets: 1_000,
            out_octets: 1_000,
            in_errors: 0,
            out_errors: 0,
            counter_bits: 64,
            recorded_at: Utc::now(),
        };
        let current = InterfaceTraffic {
            in_octets: 10,
            out_octets: 10,
            recorded_at: previous.recorded_at + chrono::Duration::seconds(1),
            ..previous.clone()
        };

        assert_eq!(
            calculate_rates_detailed(&previous, &current, Some(10_000), Some(20)),
            TrafficRates {
                in_bps: None,
                out_bps: None,
                reboot_detected: true,
            }
        );
    }

    #[test]
    fn identifica_coluna_e_indices_de_tabela_snmp() {
        assert_eq!(
            table_column_and_index("1.0.8802.1.1.2.1.4.1.1.9.10.4.2", "1.0.8802.1.1.2.1.4.1.1"),
            Some((9, vec![10, 4, 2]))
        );
    }

    fn linha(coluna: u32, indice: i32, value: SnmpValue) -> super::super::client::SnmpWalkEntry {
        super::super::client::SnmpWalkEntry {
            oid: format!("{OID_IF_TABLE}.{coluna}.{indice}"),
            value,
        }
    }
    fn linha_x(coluna: u32, indice: i32, value: SnmpValue) -> super::super::client::SnmpWalkEntry {
        super::super::client::SnmpWalkEntry {
            oid: format!("{OID_IF_X_TABLE}.{coluna}.{indice}"),
            value,
        }
    }

    #[test]
    fn mesmos_walks_geram_interfaces_e_contadores_de_trafego() {
        let base = [
            linha(2, 4, SnmpValue::Bytes(b"uplink".to_vec())),
            linha(10, 4, SnmpValue::Number(12)),
            linha(16, 4, SnmpValue::Number(34)),
        ];
        let extended = [
            linha_x(1, 4, SnmpValue::Bytes(b"uplink".to_vec())),
            linha_x(6, 4, SnmpValue::Number(56)),
            linha_x(10, 4, SnmpValue::Number(78)),
        ];
        let interfaces = parse_interfaces(base.clone(), extended.clone());
        let traffic = parse_traffic(base, extended);

        assert_eq!(interfaces[0].if_name, "uplink");
        assert_eq!(traffic.len(), 1);
        assert_eq!(traffic[0].if_index, 4);
        assert_eq!(traffic[0].in_octets, 56);
        assert_eq!(traffic[0].out_octets, 78);
        assert_eq!(traffic[0].counter_bits, 64);
    }

    #[test]
    fn parse_traffic_suporta_interfaces_apenas_em_if_x_table() {
        let extended = [
            linha_x(1, 19, SnmpValue::Bytes(b"pppoe-wan".to_vec())),
            linha_x(6, 19, SnmpValue::Number(1024)),
            linha_x(10, 19, SnmpValue::Number(2048)),
        ];
        let traffic = parse_traffic([], extended);
        assert_eq!(traffic.len(), 1);
        assert_eq!(traffic[0].if_index, 19);
        assert_eq!(traffic[0].in_octets, 1024);
        assert_eq!(traffic[0].out_octets, 2048);
        assert_eq!(traffic[0].counter_bits, 64);
    }

    /// `ifSpeed` saturado (col. 5 = 4294967295) com `ifHighSpeed` (col. 15) real.
    #[test]
    fn if_high_speed_prevalece_sobre_if_speed_saturado() {
        let interfaces = parse_interfaces(
            [
                linha(2, 1, SnmpValue::Bytes(b"Gi0/1".to_vec())),
                linha(5, 1, SnmpValue::Number(4_294_967_295)),
            ],
            // 10 Gbps expressos em Mbps, como manda a MIB.
            [linha_x(15, 1, SnmpValue::Number(10_000))],
        );
        assert_eq!(interfaces.len(), 1);
        assert_eq!(interfaces[0].if_speed, Some(10_000_000_000));
    }

    #[test]
    fn sem_if_high_speed_a_leitura_cai_para_if_speed() {
        let interfaces = parse_interfaces(
            [
                linha(2, 1, SnmpValue::Bytes(b"Fa0/1".to_vec())),
                linha(5, 1, SnmpValue::Number(100_000_000)),
            ],
            [],
        );
        assert_eq!(interfaces[0].if_speed, Some(100_000_000));
    }

    #[test]
    fn if_high_speed_zerado_nao_apaga_a_velocidade_real() {
        // Agente que não implementa a coluna devolve 0: aceitá-lo faria uma
        // interface de 1 Gbps aparecer como velocidade desconhecida.
        let interfaces = parse_interfaces(
            [
                linha(2, 1, SnmpValue::Bytes(b"Gi0/2".to_vec())),
                linha(5, 1, SnmpValue::Number(1_000_000_000)),
            ],
            [linha_x(15, 1, SnmpValue::Number(0))],
        );
        assert_eq!(interfaces[0].if_speed, Some(1_000_000_000));
    }

    #[test]
    fn interface_sem_nome_recebe_rotulo_derivado_do_indice() {
        let interfaces = parse_interfaces([linha(5, 7, SnmpValue::Number(1_000))], []);
        assert_eq!(interfaces[0].if_name, "eth7");
        // Sem a coluna, o estado é desconhecido: supor "up" esconderia a
        // queda, supor "down" inventaria uma.
        assert_eq!(interfaces[0].if_admin_status, None);
        assert_eq!(interfaces[0].if_oper_status, None);
    }

    /// As duas tabelas numeram colunas do zero cada uma: juntá-las num mapa só
    /// fazia os contadores de 64 bits da `ifXTable` sobrescreverem status e MAC.
    #[test]
    fn contadores_da_if_x_table_nao_sobrescrevem_status_nem_mac() {
        let interfaces = parse_interfaces(
            [
                linha(2, 2, SnmpValue::Bytes(b"eth0".to_vec())),
                linha(3, 2, SnmpValue::Number(6)),
                linha(
                    6,
                    2,
                    SnmpValue::Bytes(vec![0x00, 0x1a, 0x2b, 0x3c, 0x4d, 0x5e]),
                ),
                linha(7, 2, SnmpValue::Number(1)),
                linha(8, 2, SnmpValue::Number(2)),
            ],
            [
                linha_x(1, 2, SnmpValue::Bytes(b"br-lan".to_vec())),
                // ifHCInOctets (col. 6) e ifHCInUcastPkts (col. 7).
                linha_x(6, 2, SnmpValue::Number(8_382_243_847_261)),
                linha_x(7, 2, SnmpValue::Number(1_874_150)),
            ],
        );

        assert_eq!(interfaces[0].if_name, "br-lan");
        assert_eq!(interfaces[0].if_descr.as_deref(), Some("eth0"));
        assert_eq!(interfaces[0].if_type, Some(6));
        assert_eq!(
            interfaces[0].mac_address.as_deref(),
            Some("00:1a:2b:3c:4d:5e")
        );
        assert_eq!(interfaces[0].if_admin_status, Some(1));
        assert_eq!(interfaces[0].if_oper_status, Some(2));
    }

    #[test]
    fn status_da_interface_sai_serializado_como_rotulo() {
        let interfaces = parse_interfaces(
            [
                linha(7, 1, SnmpValue::Number(1)),
                linha(8, 1, SnmpValue::Number(2)),
            ],
            [],
        );
        let json = serde_json::to_value(&interfaces[0]).unwrap();

        assert_eq!(json["ifOperStatus"], "down");
        assert_eq!(json["ifAdminStatus"], "up");
    }

    #[test]
    fn so_oid_de_identidade_prova_contato_com_o_agente() {
        // Matriz de paridade #19: sem isso o poll marcaria "online" no escuro e
        // o ping seguinte derrubaria o dispositivo, publicando transição a cada
        // ciclo.
        let mudo = SnmpSystemInfo::default();
        assert!(!mudo.responded());

        for info in [
            SnmpSystemInfo {
                sys_descr: Some("Cisco IOS".into()),
                ..Default::default()
            },
            SnmpSystemInfo {
                sys_name: Some("sw-core".into()),
                ..Default::default()
            },
            SnmpSystemInfo {
                sys_up_time: Some(0),
                ..Default::default()
            },
        ] {
            assert!(info.responded(), "OID de identidade ignorado: {info:?}");
        }

        // Texto livre nao conta como prova de vida.
        let so_texto_livre = SnmpSystemInfo {
            sys_contact: Some("noc@exemplo".into()),
            sys_location: Some("Rack 3".into()),
            ..Default::default()
        };
        assert!(!so_texto_livre.responded());
    }

    #[test]
    fn parse_arp_table_extrai_ip_e_mac() {
        let entries = vec![
            SnmpWalkEntry {
                oid: "1.3.6.1.2.1.4.22.1.2.1.10.0.0.10".into(),
                value: SnmpValue::Bytes(vec![0x00, 0x12, 0x42, 0x51, 0x2b, 0xb0]),
            },
            SnmpWalkEntry {
                oid: "1.3.6.1.2.1.4.22.1.2.1.10.0.0.255".into(),
                value: SnmpValue::Bytes(vec![0xff, 0xff, 0xff, 0xff, 0xff, 0xff]),
            },
            SnmpWalkEntry {
                oid: "1.3.6.1.2.1.4.35.1.4.2.1.4.10.0.0.106".into(),
                value: SnmpValue::Bytes(vec![0xbc, 0xdd, 0xc2, 0x4c, 0x93, 0x95]),
            },
        ];
        let parsed = parse_arp_table(entries);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].ip_address, "10.0.0.10");
        assert_eq!(parsed[0].mac_address, "00:12:42:51:2b:b0");

        assert_eq!(parsed[1].ip_address, "10.0.0.106");
        assert_eq!(parsed[1].mac_address, "bc:dd:c2:4c:93:95");
    }

    #[test]
    fn parse_interface_macs_ignora_vazios_e_broadcast() {
        let entries = vec![
            SnmpWalkEntry {
                oid: "1.3.6.1.2.1.2.2.1.6.1".into(),
                value: SnmpValue::Bytes(vec![0x00, 0x00, 0x00, 0x00, 0x00, 0x00]),
            },
            SnmpWalkEntry {
                oid: "1.3.6.1.2.1.2.2.1.6.2".into(),
                value: SnmpValue::Bytes(vec![0xd6, 0x8c, 0x72, 0x59, 0x65, 0xfc]),
            },
        ];
        let macs = parse_interface_macs(entries);
        assert_eq!(macs.len(), 1);
        assert_eq!(macs[0], "d6:8c:72:59:65:fc");
    }
    fn entrada(oid: String, value: SnmpValue) -> super::super::client::SnmpWalkEntry {
        super::super::client::SnmpWalkEntry { oid, value }
    }

    #[test]
    fn lldp_le_o_endereco_de_gerencia_do_indice_da_man_addr_table() {
        // Vizinho na porta local 5, remIndex 2. A coluna 4 da lldpRemTable é o
        // subtipo do chassis (4 = macAddress), não um endereço.
        let remoto = vec![
            entrada(
                format!("{OID_LLDP_REM_TABLE}.4.0.5.2"),
                SnmpValue::Text("4".into()),
            ),
            entrada(
                format!("{OID_LLDP_REM_TABLE}.7.0.5.2"),
                SnmpValue::Bytes(b"Gi0/1".to_vec()),
            ),
            entrada(
                format!("{OID_LLDP_REM_TABLE}.9.0.5.2"),
                SnmpValue::Bytes(b"core-sw".to_vec()),
            ),
        ];
        let gerencia = vec![
            entrada(
                format!("{OID_LLDP_REM_MAN_ADDR_TABLE}.3.0.5.2.1.4.10.0.0.1"),
                SnmpValue::Text("2".into()),
            ),
            entrada(
                format!("{OID_LLDP_REM_MAN_ADDR_TABLE}.4.0.5.2.1.4.10.0.0.1"),
                SnmpValue::Text("1".into()),
            ),
        ];
        let vizinhos = parse_neighbors(&remoto, &gerencia, &[]);
        assert_eq!(vizinhos.len(), 1);
        let vizinho = &vizinhos[0];
        assert_eq!(vizinho.local_port, "5");
        assert_eq!(vizinho.remote_port.as_deref(), Some("Gi0/1"));
        assert_eq!(vizinho.remote_sys_name.as_deref(), Some("core-sw"));
        assert_eq!(vizinho.remote_mgmt_address.as_deref(), Some("10.0.0.1"));
        assert_eq!(vizinho.protocol, "lldp");
    }

    #[test]
    fn lldp_aceita_indice_sem_prefixo_de_tamanho_e_ignora_ipv6() {
        assert_eq!(
            lldp_management_ipv4(&[1, 192, 168, 0, 9]).as_deref(),
            Some("192.168.0.9")
        );
        assert_eq!(
            lldp_management_ipv4(&[1, 4, 192, 168, 0, 9]).as_deref(),
            Some("192.168.0.9")
        );
        // Subtipo 2 = IPv6.
        assert_eq!(lldp_management_ipv4(&[2, 16, 254, 128, 0, 0]), None);
        assert_eq!(lldp_management_ipv4(&[1, 4, 300, 0, 0, 1]), None);
    }

    #[test]
    fn lldp_sem_man_addr_fica_sem_endereco() {
        let remoto = vec![entrada(
            format!("{OID_LLDP_REM_TABLE}.9.100.3.1"),
            SnmpValue::Text("ap-01".into()),
        )];
        let vizinhos = parse_neighbors(&remoto, &[], &[]);
        assert_eq!(vizinhos.len(), 1);
        assert_eq!(vizinhos[0].remote_mgmt_address, None);
        assert_eq!(vizinhos[0].local_port, "3");
    }

    #[test]
    fn cdp_le_o_endereco_cru_da_coluna_4() {
        // 10.48.65.66 em bytes é "\n0AB": o texto daria lixo.
        let cdp = vec![
            entrada(
                format!("{OID_CDP_CACHE_TABLE}.3.12.1"),
                SnmpValue::Text("1".into()),
            ),
            entrada(
                format!("{OID_CDP_CACHE_TABLE}.4.12.1"),
                SnmpValue::Bytes(vec![10, 48, 65, 66]),
            ),
            entrada(
                format!("{OID_CDP_CACHE_TABLE}.6.12.1"),
                SnmpValue::Bytes(b"dist-sw".to_vec()),
            ),
            entrada(
                format!("{OID_CDP_CACHE_TABLE}.7.12.1"),
                SnmpValue::Bytes(b"Te1/0/1".to_vec()),
            ),
        ];
        let vizinhos = parse_neighbors(&[], &[], &cdp);
        assert_eq!(vizinhos.len(), 1);
        assert_eq!(vizinhos[0].local_port, "12");
        assert_eq!(vizinhos[0].remote_sys_name.as_deref(), Some("dist-sw"));
        assert_eq!(vizinhos[0].remote_port.as_deref(), Some("Te1/0/1"));
        assert_eq!(
            vizinhos[0].remote_mgmt_address.as_deref(),
            Some("10.48.65.66")
        );
        assert_eq!(vizinhos[0].protocol, "cdp");
    }

    #[test]
    fn counter_diff_trata_reset_64bits_mismatch_e_wrap_legitimo() {
        // Reset de contador 64-bit sem reboot (ex.: interface zerada) não vira 2^64 bytes.
        assert_eq!(counter_diff(5_000_000, 1_000, 64), None);
        // Wrap legítimo próximo a u64::MAX funciona.
        assert_eq!(counter_diff(u64::MAX - 99, 50, 64), Some(150));
        // 32-bit com valor anterior maior que u32::MAX não causa underflow.
        assert_eq!(counter_diff(u64::from(u32::MAX) + 500, 10, 32), None);
        // Wrap legítimo de 32-bit funciona.
        assert_eq!(counter_diff(u64::from(u32::MAX) - 9, 5, 32), Some(15));

        // Mistura de 64-bit com 32-bit não tem taxa a afirmar.
        let now = Utc::now();
        let prev = InterfaceTraffic {
            if_index: 1,
            in_octets: u64::from(u32::MAX) + 10_000,
            out_octets: u64::from(u32::MAX) + 10_000,
            in_errors: 0,
            out_errors: 0,
            counter_bits: 64,
            recorded_at: now - chrono::Duration::seconds(10),
        };
        let curr = InterfaceTraffic {
            if_index: 1,
            in_octets: 1_000,
            out_octets: 1_000,
            in_errors: 0,
            out_errors: 0,
            counter_bits: 32,
            recorded_at: now,
        };
        let rates = calculate_rates_detailed(&prev, &curr, None, None);
        assert_eq!((rates.in_bps, rates.out_bps), (None, None));
    }

    #[test]
    fn parse_arp_table_ignora_entradas_ipv6_de_ip_net_to_physical() {
        let entries = vec![
            SnmpWalkEntry {
                // IPv6 (addrType=2, addrLen=16)
                oid: "1.3.6.1.2.1.4.35.1.4.2.2.16.254.128.0.0.0.0.0.0.0.0.0.0.10.0.0.1".into(),
                value: SnmpValue::Bytes(vec![0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff]),
            },
            SnmpWalkEntry {
                // IPv4 (addrType=1, addrLen=4)
                oid: "1.3.6.1.2.1.4.35.1.4.2.1.4.192.168.1.50".into(),
                value: SnmpValue::Bytes(vec![0x00, 0x11, 0x22, 0x33, 0x44, 0x55]),
            },
        ];
        let parsed = parse_arp_table(entries);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].ip_address, "192.168.1.50");
    }

    #[test]
    fn parse_bridge_port_if_index_mapeia_porta_bridge_para_if_index() {
        let entries = vec![
            entrada(
                format!("{OID_DOT1D_BASE_PORT_IF_INDEX}.1"),
                SnmpValue::Number(10),
            ),
            entrada(
                format!(".{OID_DOT1D_BASE_PORT_IF_INDEX}.2"),
                SnmpValue::Number(14),
            ),
            entrada(
                format!("{OID_DOT1D_BASE_PORT_IF_INDEX}.3"),
                SnmpValue::Number(0),
            ),
            entrada("1.3.6.1.2.1.17.99.1".into(), SnmpValue::Number(99)),
        ];
        let map = parse_bridge_port_if_index(&entries);
        assert_eq!(map.get(&1), Some(&10));
        assert_eq!(map.get(&2), Some(&14));
        assert_eq!(map.get(&3), None);
        assert_eq!(map.len(), 2);
    }

    #[test]
    fn parse_dot1d_fdb_filtra_self_invalid_mgmt_porta_zero_e_multicast() {
        let port_map = BTreeMap::from([(2, 12), (5, 25)]);
        let dot1d = vec![
            // Aprendido normal (status 3): 00:11:22:33:44:55 na bridge_port 2 -> ifIndex 12
            entrada(
                format!("{OID_DOT1D_TP_FDB_TABLE}.1.0.17.34.51.68.85"),
                SnmpValue::Bytes(vec![0x00, 0x11, 0x22, 0x33, 0x44, 0x55]),
            ),
            entrada(
                format!("{OID_DOT1D_TP_FDB_TABLE}.2.0.17.34.51.68.85"),
                SnmpValue::Number(2),
            ),
            entrada(
                format!("{OID_DOT1D_TP_FDB_TABLE}.3.0.17.34.51.68.85"),
                SnmpValue::Number(3),
            ),
            // Self (status 4) -> descartado
            entrada(
                format!("{OID_DOT1D_TP_FDB_TABLE}.2.0.17.34.51.68.86"),
                SnmpValue::Number(5),
            ),
            entrada(
                format!("{OID_DOT1D_TP_FDB_TABLE}.3.0.17.34.51.68.86"),
                SnmpValue::Number(4),
            ),
            // Invalid (status 2) -> descartado
            entrada(
                format!("{OID_DOT1D_TP_FDB_TABLE}.2.0.17.34.51.68.87"),
                SnmpValue::Number(5),
            ),
            entrada(
                format!("{OID_DOT1D_TP_FDB_TABLE}.3.0.17.34.51.68.87"),
                SnmpValue::Number(2),
            ),
            // Mgmt (status 5) -> descartado
            entrada(
                format!("{OID_DOT1D_TP_FDB_TABLE}.2.0.17.34.51.68.88"),
                SnmpValue::Number(5),
            ),
            entrada(
                format!("{OID_DOT1D_TP_FDB_TABLE}.3.0.17.34.51.68.88"),
                SnmpValue::Number(5),
            ),
            // Porta 0 -> descartado
            entrada(
                format!("{OID_DOT1D_TP_FDB_TABLE}.2.0.17.34.51.68.89"),
                SnmpValue::Number(0),
            ),
            entrada(
                format!("{OID_DOT1D_TP_FDB_TABLE}.3.0.17.34.51.68.89"),
                SnmpValue::Number(3),
            ),
            // Multicast (01:00:5e:...) -> descartado
            entrada(
                format!("{OID_DOT1D_TP_FDB_TABLE}.2.1.0.94.0.0.251"),
                SnmpValue::Number(2),
            ),
            entrada(
                format!("{OID_DOT1D_TP_FDB_TABLE}.3.1.0.94.0.0.251"),
                SnmpValue::Number(3),
            ),
            // Sem coluna status explícita, porta 5 -> mantido
            entrada(
                format!("{OID_DOT1D_TP_FDB_TABLE}.2.72.143.90.1.2.3"),
                SnmpValue::Number(5),
            ),
        ];

        let parsed = parse_dot1d_fdb(&dot1d, &port_map);
        assert_eq!(parsed.len(), 2);
        assert_eq!(
            parsed[0],
            SnmpFdbEntry {
                mac_address: "00:11:22:33:44:55".into(),
                bridge_port: 2,
                if_index: Some(12),
                vlan_id: None,
                source: "snmp_bridge",
            }
        );
        assert_eq!(
            parsed[1],
            SnmpFdbEntry {
                mac_address: "48:8f:5a:01:02:03".into(),
                bridge_port: 5,
                if_index: Some(25),
                vlan_id: None,
                source: "snmp_bridge",
            }
        );
    }

    #[test]
    fn parse_dot1q_e_merge_prefere_qbridge_com_vlan_sobre_dot1d() {
        let ports = vec![
            entrada(
                format!("{OID_DOT1D_BASE_PORT_IF_INDEX}.1"),
                SnmpValue::Number(101),
            ),
            entrada(
                format!("{OID_DOT1D_BASE_PORT_IF_INDEX}.2"),
                SnmpValue::Number(102),
            ),
        ];
        // dot1qVlanFdbId: timeMark=0, vlanIndex=20 -> fdbId=5 (diferente do vlanId!)
        let vlan_fdb = vec![entrada(
            format!("{OID_DOT1Q_VLAN_FDB_ID}.0.20"),
            SnmpValue::Number(5),
        )];
        // Mesmo MAC aparece em Q-BRIDGE (fdbId 5 -> VLAN 20) e em BRIDGE (sem VLAN); outro só em BRIDGE.
        let dot1q = vec![
            entrada(
                format!("{OID_DOT1Q_TP_FDB_TABLE}.2.5.170.187.204.221.238.255"),
                SnmpValue::Number(1),
            ),
            entrada(
                format!("{OID_DOT1Q_TP_FDB_TABLE}.3.5.170.187.204.221.238.255"),
                SnmpValue::Number(3),
            ),
            // Self em Q-BRIDGE -> filtrado
            entrada(
                format!("{OID_DOT1Q_TP_FDB_TABLE}.2.5.16.32.48.64.80.96"),
                SnmpValue::Number(1),
            ),
            entrada(
                format!("{OID_DOT1Q_TP_FDB_TABLE}.3.5.16.32.48.64.80.96"),
                SnmpValue::Number(4),
            ),
        ];
        let dot1d = vec![
            entrada(
                format!("{OID_DOT1D_TP_FDB_TABLE}.2.170.187.204.221.238.255"),
                SnmpValue::Number(1),
            ),
            entrada(
                format!("{OID_DOT1D_TP_FDB_TABLE}.3.170.187.204.221.238.255"),
                SnmpValue::Number(3),
            ),
            entrada(
                format!("{OID_DOT1D_TP_FDB_TABLE}.2.20.204.32.10.20.30"),
                SnmpValue::Number(2),
            ),
            entrada(
                format!("{OID_DOT1D_TP_FDB_TABLE}.3.20.204.32.10.20.30"),
                SnmpValue::Number(3),
            ),
        ];

        let merged = parse_snmp_fdb(&ports, &dot1d, &dot1q, &vlan_fdb);
        assert_eq!(merged.len(), 2);
        assert_eq!(
            merged[0],
            SnmpFdbEntry {
                mac_address: "aa:bb:cc:dd:ee:ff".into(),
                bridge_port: 1,
                if_index: Some(101),
                vlan_id: Some(20),
                source: "snmp_qbridge",
            }
        );
        assert_eq!(
            merged[1],
            SnmpFdbEntry {
                mac_address: "14:cc:20:0a:14:1e".into(),
                bridge_port: 2,
                if_index: Some(102),
                vlan_id: None,
                source: "snmp_bridge",
            }
        );
    }

    #[test]
    fn parse_dot1q_nunca_grava_fdb_id_bruto_sem_mapa_ou_em_svl_ambiguo() {
        // Regressão B4: index[0] de dot1qTpFdbTable é dot1qFdbId, NÃO vlan_id.
        let port_map = BTreeMap::from([(1, 10)]);
        let dot1q = vec![
            // fdbId=7 sem mapeamento em dot1qVlanFdbId -> vlan_id DEVE ser None!
            entrada(
                format!("{OID_DOT1Q_TP_FDB_TABLE}.2.7.170.187.204.221.238.1"),
                SnmpValue::Number(1),
            ),
            entrada(
                format!("{OID_DOT1Q_TP_FDB_TABLE}.3.7.170.187.204.221.238.1"),
                SnmpValue::Number(3),
            ),
            // fdbId=2 compartilhado entre VLAN 10 e VLAN 20 (SVL) -> ambíguo -> None!
            entrada(
                format!("{OID_DOT1Q_TP_FDB_TABLE}.2.2.170.187.204.221.238.2"),
                SnmpValue::Number(1),
            ),
            entrada(
                format!("{OID_DOT1Q_TP_FDB_TABLE}.3.2.170.187.204.221.238.2"),
                SnmpValue::Number(3),
            ),
            // fdbId=9 mapeado exclusivamente para VLAN 300 -> Some(300)!
            entrada(
                format!("{OID_DOT1Q_TP_FDB_TABLE}.2.9.170.187.204.221.238.3"),
                SnmpValue::Number(1),
            ),
            entrada(
                format!("{OID_DOT1Q_TP_FDB_TABLE}.3.9.170.187.204.221.238.3"),
                SnmpValue::Number(3),
            ),
        ];

        // 1. Sem dot1qVlanFdbId: nenhum fdbId vira vlan_id.
        let without_map = parse_dot1q_fdb(&dot1q, &port_map, &BTreeMap::new());
        assert_eq!(without_map.len(), 3);
        assert!(without_map.iter().all(|entry| entry.vlan_id.is_none()));

        // 2. Com dot1qVlanFdbId: fdbId 2 é ambíguo (SVL), fdbId 7 não está mapeado, fdbId 9 -> VLAN 300.
        let vlan_fdb_entries = vec![
            entrada(
                format!("{OID_DOT1Q_VLAN_FDB_ID}.0.10"),
                SnmpValue::Number(2),
            ),
            entrada(
                format!("{OID_DOT1Q_VLAN_FDB_ID}.0.20"),
                SnmpValue::Number(2),
            ),
            entrada(
                format!("{OID_DOT1Q_VLAN_FDB_ID}.0.300"),
                SnmpValue::Number(9),
            ),
        ];
        let fdb_vlan_map = parse_dot1q_vlan_fdb_id(&vlan_fdb_entries);
        let with_map = parse_dot1q_fdb(&dot1q, &port_map, &fdb_vlan_map);
        let by_mac: BTreeMap<&str, Option<i32>> = with_map
            .iter()
            .map(|e| (e.mac_address.as_str(), e.vlan_id))
            .collect();
        assert_eq!(by_mac.get("aa:bb:cc:dd:ee:01"), Some(&None));
        assert_eq!(by_mac.get("aa:bb:cc:dd:ee:02"), Some(&None));
        assert_eq!(by_mac.get("aa:bb:cc:dd:ee:03"), Some(&Some(300)));
    }

    /// Uma falha pontual da `ifXTable` trocava os contadores de 64 bits pelos
    /// de 32 e a coleta seguinte virava um pico de vários Gbps.
    #[tokio::test]
    async fn if_x_table_que_ja_respondeu_e_falha_nao_rebaixa_para_32_bits() {
        use crate::snmp::test_agent::{text, TestAgent};
        use async_snmp::Value;
        let agent = TestAgent::start(&[
            ("1.3.6.1.2.1.2.2.1.2.1", text("ether1")),
            ("1.3.6.1.2.1.2.2.1.10.1", Value::Counter32(100)),
            ("1.3.6.1.2.1.2.2.1.16.1", Value::Counter32(100)),
            ("1.3.6.1.2.1.31.1.1.1.6.1", Value::Counter64(9_000_000_100)),
            ("1.3.6.1.2.1.31.1.1.1.10.1", Value::Counter64(9_000_000_100)),
        ])
        .await;
        let client = agent.client(crate::snmp::client::SnmpVersion::V2c);
        let (_, traffic) = collect_interfaces_and_traffic(&client).await.unwrap();
        assert_eq!(traffic[0].counter_bits, 64);

        agent.break_branch(OID_IF_X_TABLE);
        let client = agent.client(crate::snmp::client::SnmpVersion::V2c);
        assert!(collect_interfaces_and_traffic(&client).await.is_err());
    }

    /// Agente que nunca teve a `ifXTable` continua servindo pela `ifTable`.
    #[tokio::test]
    async fn agente_que_sempre_recusou_a_if_x_table_continua_sendo_coletado() {
        use crate::snmp::test_agent::{text, TestAgent};
        let agent = TestAgent::start(&[("1.3.6.1.2.1.2.2.1.2.1", text("ether1"))]).await;
        agent.break_branch(OID_IF_X_TABLE);
        let client = agent.client(crate::snmp::client::SnmpVersion::V2c);
        let (interfaces, _) = collect_interfaces_and_traffic(&client).await.unwrap();
        assert_eq!(interfaces[0].if_name, "ether1");
    }

    /// A `ifXTable` falhou numa coleta e voltou na seguinte: a parte alta do
    /// contador de 64 bits não é tráfego.
    #[test]
    fn leitura_de_32_bits_nao_vira_pico_na_volta_dos_64() {
        let agora = Utc::now();
        let leitura = |octets: u64, seconds: i64| InterfaceTraffic {
            if_index: 1,
            in_octets: octets,
            out_octets: octets,
            in_errors: 0,
            out_errors: 0,
            counter_bits: 64,
            recorded_at: agora + chrono::Duration::seconds(seconds),
        };
        let anterior = leitura(9_000_000_000 % (1 << 32), 0);
        assert_eq!(
            calculate_rates(&anterior, &leitura(9_000_001_000, 10)),
            (0.0, 0.0)
        );
    }

    /// Estado que o agente não informou é desconhecido, não "no ar".
    #[test]
    fn estado_ausente_nao_vira_up() {
        let interfaces = parse_interfaces([linha(2, 1, SnmpValue::Text("e1".into()))], []);
        assert_eq!(interfaces[0].if_oper_status, None);
    }
}
