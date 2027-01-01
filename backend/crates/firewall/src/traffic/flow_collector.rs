//! Receptor nativo NetFlow v5, NetFlow v9 e IPFIX (RFC 7011) na central.
//!
//! - Roda **exclusivamente na central**, em portas UDP não-privilegiadas
//!   (`> 1024`, padrão `4739` para IPFIX/NetFlow v9/v5), preservando `CapEff`
//!   zerado e **nunca** abrindo porta no `netmonitor-agent` (`AGENTS.md §7`).
//! - Exportadores desconhecidos (IP não vinculado a nenhum `firewall_targets`)
//!   são descartados antes do parse completo, com limite de taxa por origem.
//! - Converte diretamente para [`NormalizedFlowDelta`], alimentando o mesmo
//!   pipeline de enriquecimento, SSE e detecção (SOLID/OCP).

use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::{Arc, RwLock},
};

use chrono::{DateTime, Utc};
use tokio::net::UdpSocket;
use tokio_util::sync::CancellationToken;

use super::model::{NormalizedFlowDelta, TrafficVerdict};

/// Porta padrão não-privilegiada (RFC 7011 IPFIX — também aceita NetFlow v5/v9
/// no mesmo socket pela inspeção dos 2 primeiros bytes da versão).
pub const DEFAULT_FLOW_COLLECTOR_PORT: u16 = 4739;

/// Teto de templates memorizados por exportador (proteção contra flood de templates).
const MAX_TEMPLATES_PER_EXPORTER: usize = 64;
/// Teto de campos por template NetFlow v9 / IPFIX.
const MAX_TEMPLATE_FIELDS: usize = 64;
/// Teto de registros decodificados por datagrama UDP.
const MAX_RECORDS_PER_PACKET: usize = 512;
/// Taxa sustentada (pacotes/s) por IP exportador no listener UDP.
const EXPORTER_RATE_LIMIT_PPS: f64 = 200.0;
/// Rajada máxima (pacotes) por IP exportador.
const EXPORTER_RATE_LIMIT_BURST: f64 = 800.0;
/// Teto de origens rastreadas simultaneamente no rate limiter.
const MAX_TRACKED_EXPORTERS: usize = 1_024;

/// Token-bucket por IP exportador para impedir exaustão de CPU/lock no listener UDP.
#[derive(Debug)]
pub struct ExporterRateLimiter {
    rate_per_sec: f64,
    burst: f64,
    buckets: HashMap<IpAddr, (f64, DateTime<Utc>)>,
}

impl Default for ExporterRateLimiter {
    fn default() -> Self {
        Self::new(EXPORTER_RATE_LIMIT_PPS, EXPORTER_RATE_LIMIT_BURST)
    }
}

impl ExporterRateLimiter {
    #[must_use]
    pub fn new(rate_per_sec: f64, burst: f64) -> Self {
        Self {
            rate_per_sec: rate_per_sec.max(1.0),
            burst: burst.max(1.0),
            buckets: HashMap::new(),
        }
    }

    pub fn allow(&mut self, ip: IpAddr, now: DateTime<Utc>) -> bool {
        if self.buckets.len() >= MAX_TRACKED_EXPORTERS && !self.buckets.contains_key(&ip) {
            let cutoff = now - chrono::Duration::seconds(60);
            self.buckets.retain(|_, (_, last)| *last >= cutoff);
            if self.buckets.len() >= MAX_TRACKED_EXPORTERS {
                return false;
            }
        }
        let (tokens, last) = self.buckets.entry(ip).or_insert_with(|| (self.burst, now));
        let elapsed_secs = (now - *last).num_milliseconds().max(0) as f64 / 1000.0;
        *tokens = (*tokens + elapsed_secs * self.rate_per_sec).min(self.burst);
        *last = now;
        if *tokens >= 1.0 {
            *tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

/// Descrição de um campo de template NetFlow v9 / IPFIX.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FieldSpec {
    pub field_type: u16,
    pub length: u16,
    /// `true` quando o bit enterprise IPFIX (`0x8000`) está ligado (IE vendor-specific, nunca IANA).
    pub enterprise: bool,
}

/// Template decodificado para interpretar Data FlowSets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlowTemplate {
    pub template_id: u16,
    pub fields: Vec<FieldSpec>,
    pub record_len: usize,
}

/// Cache de templates NetFlow v9 / IPFIX indexado por `(exporter_ip, domain_id, template_id)`.
#[derive(Debug, Default)]
pub struct FlowTemplateCache {
    templates: HashMap<(IpAddr, u32, u16), FlowTemplate>,
}

impl FlowTemplateCache {
    pub fn insert(&mut self, exporter: IpAddr, domain_id: u32, template: FlowTemplate) {
        let count_for_exporter = self
            .templates
            .keys()
            .filter(|(ip, _, _)| *ip == exporter)
            .count();
        if count_for_exporter >= MAX_TEMPLATES_PER_EXPORTER
            && !self
                .templates
                .contains_key(&(exporter, domain_id, template.template_id))
        {
            return;
        }
        self.templates
            .insert((exporter, domain_id, template.template_id), template);
    }

    #[must_use]
    pub fn get(&self, exporter: IpAddr, domain_id: u32, template_id: u16) -> Option<&FlowTemplate> {
        self.templates.get(&(exporter, domain_id, template_id))
    }

    pub fn clear(&mut self) {
        self.templates.clear();
    }
}

/// Decodifica um datagrama NetFlow v5, NetFlow v9 ou IPFIX (v10) em
/// [`NormalizedFlowDelta`]s. Função pura (sem rede).
pub fn decode_flow_packet(
    packet: &[u8],
    exporter: IpAddr,
    target_id: i64,
    observed_at: DateTime<Utc>,
    cache: &mut FlowTemplateCache,
) -> Vec<NormalizedFlowDelta> {
    if packet.len() < 2 {
        return Vec::new();
    }
    let version = u16::from_be_bytes([packet[0], packet[1]]);
    match version {
        5 => decode_netflow_v5(packet, target_id, observed_at),
        9 => decode_netflow_v9(packet, exporter, target_id, observed_at, cache),
        10 => decode_ipfix(packet, exporter, target_id, observed_at, cache),
        _ => Vec::new(),
    }
}

/// NetFlow v5: cabeçalho fixo de 24 bytes + `count` registros de 48 bytes.
fn decode_netflow_v5(
    packet: &[u8],
    target_id: i64,
    observed_at: DateTime<Utc>,
) -> Vec<NormalizedFlowDelta> {
    if packet.len() < 24 {
        return Vec::new();
    }
    let count = usize::from(u16::from_be_bytes([packet[2], packet[3]])).min(MAX_RECORDS_PER_PACKET);
    let mut out = Vec::with_capacity(count.min(64));

    for i in 0..count {
        let off = 24 + i * 48;
        let Some(rec) = packet.get(off..off + 48) else {
            break;
        };
        let src_ip = IpAddr::V4(Ipv4Addr::new(rec[0], rec[1], rec[2], rec[3]));
        let dst_ip = IpAddr::V4(Ipv4Addr::new(rec[4], rec[5], rec[6], rec[7]));
        let packets = u64::from(u32::from_be_bytes([rec[16], rec[17], rec[18], rec[19]]));
        let bytes = u64::from(u32::from_be_bytes([rec[20], rec[21], rec[22], rec[23]]));
        let src_port = u16::from_be_bytes([rec[32], rec[33]]);
        let dst_port = u16::from_be_bytes([rec[34], rec[35]]);
        let proto_num = rec[38];

        out.push(NormalizedFlowDelta {
            target_id,
            observed_at,
            src_ip,
            dst_ip,
            src_port: (src_port > 0).then_some(src_port),
            dst_port: (dst_port > 0).then_some(dst_port),
            proto: proto_name(proto_num),
            in_iface: None,
            out_iface: None,
            verdict: TrafficVerdict::Allow,
            nat_target: None,
            rule_id: None,
            delta_bytes_out: bytes,
            delta_bytes_in: 0,
            delta_packets_out: packets,
            delta_packets_in: 0,
            conns: 1,
            is_new: true,
            is_short: packets <= 4 && bytes < 2048,
            blocked_hits: 0,
            tcp_state: None,
        });
    }
    out
}

/// NetFlow v9 (RFC 3954): cabeçalho de 20 bytes + FlowSets (Template ID 0, Data >= 256).
fn decode_netflow_v9(
    packet: &[u8],
    exporter: IpAddr,
    target_id: i64,
    observed_at: DateTime<Utc>,
    cache: &mut FlowTemplateCache,
) -> Vec<NormalizedFlowDelta> {
    if packet.len() < 20 {
        return Vec::new();
    }
    let source_id = u32::from_be_bytes([packet[16], packet[17], packet[18], packet[19]]);
    let mut offset = 20usize;
    let mut out = Vec::new();

    while offset + 4 <= packet.len() {
        let set_id = u16::from_be_bytes([packet[offset], packet[offset + 1]]);
        let set_len = usize::from(u16::from_be_bytes([packet[offset + 2], packet[offset + 3]]));
        if set_len < 4 || offset + set_len > packet.len() {
            break;
        }
        let body = &packet[offset + 4..offset + set_len];
        if set_id == 0 {
            parse_template_set(body, exporter, source_id, false, cache);
        } else if set_id >= 256 {
            if let Some(tpl) = cache.get(exporter, source_id, set_id).cloned() {
                parse_data_set(body, &tpl, target_id, observed_at, &mut out);
            }
        }
        offset += set_len;
    }
    out
}

/// IPFIX (RFC 7011, versão 10): cabeçalho de 16 bytes + Sets (Template ID 2, Data >= 256).
fn decode_ipfix(
    packet: &[u8],
    exporter: IpAddr,
    target_id: i64,
    observed_at: DateTime<Utc>,
    cache: &mut FlowTemplateCache,
) -> Vec<NormalizedFlowDelta> {
    if packet.len() < 16 {
        return Vec::new();
    }
    let total_len = usize::from(u16::from_be_bytes([packet[2], packet[3]])).min(packet.len());
    let domain_id = u32::from_be_bytes([packet[12], packet[13], packet[14], packet[15]]);
    let mut offset = 16usize;
    let mut out = Vec::new();

    while offset + 4 <= total_len {
        let set_id = u16::from_be_bytes([packet[offset], packet[offset + 1]]);
        let set_len = usize::from(u16::from_be_bytes([packet[offset + 2], packet[offset + 3]]));
        if set_len < 4 || offset + set_len > total_len {
            break;
        }
        let body = &packet[offset + 4..offset + set_len];
        if set_id == 2 {
            parse_template_set(body, exporter, domain_id, true, cache);
        } else if set_id >= 256 {
            if let Some(tpl) = cache.get(exporter, domain_id, set_id).cloned() {
                parse_data_set(body, &tpl, target_id, observed_at, &mut out);
            }
        }
        offset += set_len;
    }
    out
}

fn parse_template_set(
    body: &[u8],
    exporter: IpAddr,
    domain_id: u32,
    is_ipfix: bool,
    cache: &mut FlowTemplateCache,
) {
    let mut off = 0usize;
    while off + 4 <= body.len() {
        let template_id = u16::from_be_bytes([body[off], body[off + 1]]);
        let field_count = usize::from(u16::from_be_bytes([body[off + 2], body[off + 3]]));
        off += 4;
        if template_id < 256 || field_count == 0 || field_count > MAX_TEMPLATE_FIELDS {
            break;
        }
        let mut fields = Vec::with_capacity(field_count);
        let mut record_len = 0usize;
        let mut ok = true;
        let mut truncated = false;
        for _ in 0..field_count {
            if off + 4 > body.len() {
                ok = false;
                truncated = true;
                break;
            }
            let raw_type = u16::from_be_bytes([body[off], body[off + 1]]);
            let length = u16::from_be_bytes([body[off + 2], body[off + 3]]);
            off += 4;
            // IPFIX enterprise bit (0x8000) carrega 4 bytes adicionais de Enterprise Number.
            let enterprise = is_ipfix && (raw_type & 0x8000) != 0;
            if enterprise {
                if off + 4 > body.len() {
                    ok = false;
                    truncated = true;
                    break;
                }
                off += 4;
            }
            if length == 0 || length == 0xFFFF {
                // T-04a: campos de comprimento variável não são suportados, mas
                // continuamos avançando `off` pelos demais campos deste template
                // para nunca dessincronizar nem envenenar o cache com templates forjados.
                ok = false;
                continue;
            }
            if ok {
                record_len = record_len.saturating_add(usize::from(length));
                fields.push(FieldSpec {
                    field_type: raw_type & 0x7FFF,
                    length,
                    enterprise,
                });
            }
        }
        if truncated {
            break;
        }
        if ok && record_len > 0 {
            cache.insert(
                exporter,
                domain_id,
                FlowTemplate {
                    template_id,
                    fields,
                    record_len,
                },
            );
        }
    }
}

fn parse_data_set(
    body: &[u8],
    tpl: &FlowTemplate,
    target_id: i64,
    observed_at: DateTime<Utc>,
    out: &mut Vec<NormalizedFlowDelta>,
) {
    if tpl.record_len == 0 {
        return;
    }
    let mut off = 0usize;
    while off + tpl.record_len <= body.len() && out.len() < MAX_RECORDS_PER_PACKET {
        let rec = &body[off..off + tpl.record_len];
        off += tpl.record_len;

        let mut foff = 0usize;
        let mut src_ip: Option<IpAddr> = None;
        let mut dst_ip: Option<IpAddr> = None;
        let mut src_port: Option<u16> = None;
        let mut dst_port: Option<u16> = None;
        let mut nat_ip: Option<IpAddr> = None;
        let mut nat_port: Option<u16> = None;
        let mut proto_num: Option<u8> = None;
        let mut bytes_out: u64 = 0;
        let mut packets_out: u64 = 0;

        for field in &tpl.fields {
            let len = usize::from(field.length);
            let slice = &rec[foff..foff + len];
            foff += len;

            // T-04b: ignora campos Enterprise-Specific IPFIX (bit 0x8000) para nunca
            // colidir com IDs IANA padronizados (ex.: 8=sourceIPv4Address, 1=bytes).
            if field.enterprise {
                continue;
            }

            // IDs padronizados IANA IPFIX / NetFlow v9 (RFC 5102 / 7011).
            match field.field_type {
                1 | 23 => bytes_out = bytes_out.saturating_add(read_be_u64(slice)), // IN_BYTES / OUT_BYTES
                2 | 24 => packets_out = packets_out.saturating_add(read_be_u64(slice)), // IN_PKTS / OUT_PKTS
                4 => proto_num = slice.last().copied(),                                 // PROTOCOL
                7 => src_port = read_be_u16(slice), // L4_SRC_PORT
                8 if len == 4 => {
                    src_ip = Some(IpAddr::V4(Ipv4Addr::new(
                        slice[0], slice[1], slice[2], slice[3],
                    )))
                }
                11 => dst_port = read_be_u16(slice), // L4_DST_PORT
                12 if len == 4 => {
                    dst_ip = Some(IpAddr::V4(Ipv4Addr::new(
                        slice[0], slice[1], slice[2], slice[3],
                    )))
                }
                27 if len == 16 => {
                    if let Ok(arr) = <[u8; 16]>::try_from(slice) {
                        src_ip = Some(IpAddr::V6(Ipv6Addr::from(arr)));
                    }
                }
                28 if len == 16 => {
                    if let Ok(arr) = <[u8; 16]>::try_from(slice) {
                        dst_ip = Some(IpAddr::V6(Ipv6Addr::from(arr)));
                    }
                }
                226 if len == 4 => {
                    nat_ip = Some(IpAddr::V4(Ipv4Addr::new(
                        slice[0], slice[1], slice[2], slice[3],
                    )))
                } // postNATDestinationIPv4Address
                228 => nat_port = read_be_u16(slice), // postNAPTDestinationTransportPort
                _ => {}
            }
        }

        let (Some(src_ip), Some(dst_ip)) = (src_ip, dst_ip) else {
            continue;
        };
        let nat_target = nat_ip.and_then(|nip| {
            let changed = nip != dst_ip || (nat_port.is_some() && nat_port != dst_port);
            changed.then(|| match nat_port {
                Some(p) => format!("{nip}:{p}"),
                None => nip.to_string(),
            })
        });
        let verdict = if nat_target.is_some() {
            TrafficVerdict::Nat
        } else {
            TrafficVerdict::Allow
        };

        out.push(NormalizedFlowDelta {
            target_id,
            observed_at,
            src_ip,
            dst_ip,
            src_port: src_port.filter(|p| *p > 0),
            dst_port: dst_port.filter(|p| *p > 0),
            proto: proto_name(proto_num.unwrap_or(0)),
            in_iface: None,
            out_iface: None,
            verdict,
            nat_target,
            rule_id: None,
            delta_bytes_out: bytes_out,
            delta_bytes_in: 0,
            delta_packets_out: packets_out,
            delta_packets_in: 0,
            conns: 1,
            is_new: true,
            is_short: packets_out <= 4 && bytes_out < 2048,
            blocked_hits: 0,
            tcp_state: None,
        });
    }
}

fn read_be_u16(slice: &[u8]) -> Option<u16> {
    if slice.len() == 2 {
        Some(u16::from_be_bytes([slice[0], slice[1]]))
    } else {
        None
    }
}

fn read_be_u64(slice: &[u8]) -> u64 {
    let mut acc = 0_u64;
    for &b in slice.iter().take(8) {
        acc = (acc << 8) | u64::from(b);
    }
    acc
}

fn proto_name(proto: u8) -> String {
    match proto {
        1 => "icmp".to_string(),
        6 => "tcp".to_string(),
        17 => "udp".to_string(),
        58 => "icmpv6".to_string(),
        other => format!("proto-{other}"),
    }
}

/// Mapa `exporter_ip -> target_id` consultado pelo listener UDP antes do parse.
pub type ExporterResolver = Arc<dyn Fn(IpAddr) -> Option<i64> + Send + Sync>;

/// Callback de ingestão dos deltas decodificados.
pub type FlowBatchSink = Arc<dyn Fn(i64, Vec<NormalizedFlowDelta>) + Send + Sync>;

/// Configuração lida do ambiente (`FLOW_COLLECTOR_ENABLED`, `FLOW_COLLECTOR_PORT`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlowCollectorConfig {
    pub enabled: bool,
    pub port: u16,
}

impl Default for FlowCollectorConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            port: DEFAULT_FLOW_COLLECTOR_PORT,
        }
    }
}

impl FlowCollectorConfig {
    #[must_use]
    pub fn from_env() -> Self {
        let enabled = matches!(
            std::env::var("FLOW_COLLECTOR_ENABLED")
                .ok()
                .as_deref()
                .map(|v| v.trim().to_ascii_lowercase())
                .as_deref(),
            Some("true" | "1" | "yes" | "on")
        );
        let port = std::env::var("FLOW_COLLECTOR_PORT")
            .ok()
            .and_then(|v| v.trim().parse::<u16>().ok())
            .filter(|p| *p > 1024)
            .unwrap_or(DEFAULT_FLOW_COLLECTOR_PORT);
        Self { enabled, port }
    }
}

/// Sobe o listener UDP de NetFlow v5/v9 + IPFIX na central (porta > 1024,
/// `CapEff` zerado). Retorna a porta efetivamente vinculada (útil com porta `0`
/// em testes).
pub async fn spawn_udp_collector(
    bind_addr: SocketAddr,
    resolver: ExporterResolver,
    sink: FlowBatchSink,
    shutdown: CancellationToken,
) -> std::io::Result<SocketAddr> {
    let socket = UdpSocket::bind(bind_addr).await?;
    let local_addr = socket.local_addr()?;
    let cache = Arc::new(RwLock::new(FlowTemplateCache::default()));

    tokio::spawn(async move {
        let mut buf = vec![0_u8; 65_535];
        let mut rate_limiter = ExporterRateLimiter::default();
        loop {
            let recv = tokio::select! {
                () = shutdown.cancelled() => break,
                res = socket.recv_from(&mut buf) => res,
            };
            let Ok((len, peer)) = recv else {
                continue;
            };
            let Some(target_id) = resolver(peer.ip()) else {
                // Exportador desconhecido: descarte silencioso (mesma regra do syslog ADR 008).
                continue;
            };
            let now = Utc::now();
            if !rate_limiter.allow(peer.ip(), now) {
                continue;
            }
            let flows = {
                let Ok(mut guard) = cache.write() else {
                    continue;
                };
                decode_flow_packet(&buf[..len], peer.ip(), target_id, now, &mut guard)
            };
            if !flows.is_empty() {
                sink(target_id, flows);
            }
        }
    });

    Ok(local_addr)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_netflow_v5_packet() -> Vec<u8> {
        let mut pkt = vec![0_u8; 24 + 48];
        pkt[0..2].copy_from_slice(&5_u16.to_be_bytes()); // version 5
        pkt[2..4].copy_from_slice(&1_u16.to_be_bytes()); // 1 record
        let rec = &mut pkt[24..72];
        rec[0..4].copy_from_slice(&[192, 168, 88, 10]); // src
        rec[4..8].copy_from_slice(&[1, 1, 1, 1]); // dst
        rec[16..20].copy_from_slice(&25_u32.to_be_bytes()); // packets
        rec[20..24].copy_from_slice(&18_000_u32.to_be_bytes()); // bytes
        rec[32..34].copy_from_slice(&51234_u16.to_be_bytes()); // sport
        rec[34..36].copy_from_slice(&443_u16.to_be_bytes()); // dport
        rec[38] = 6; // TCP
        pkt
    }

    fn build_ipfix_template_and_data() -> Vec<u8> {
        // Template Set (ID 2): template 256 com 6 campos (srcv4, dstv4, sport, dport, proto, bytes64)
        let mut tpl_set = Vec::new();
        tpl_set.extend_from_slice(&2_u16.to_be_bytes()); // Set ID = 2 (Template)
        let tpl_len: u16 = 4 + 4 + 6 * 4;
        tpl_set.extend_from_slice(&tpl_len.to_be_bytes());
        tpl_set.extend_from_slice(&256_u16.to_be_bytes()); // Template ID 256
        tpl_set.extend_from_slice(&6_u16.to_be_bytes()); // 6 fields
        for (ft, fl) in [(8_u16, 4_u16), (12, 4), (7, 2), (11, 2), (4, 1), (1, 8)] {
            tpl_set.extend_from_slice(&ft.to_be_bytes());
            tpl_set.extend_from_slice(&fl.to_be_bytes());
        }

        // Data Set (ID 256): 1 registro (21 bytes)
        let mut data_set = Vec::new();
        data_set.extend_from_slice(&256_u16.to_be_bytes());
        let data_len: u16 = 4 + 21;
        data_set.extend_from_slice(&data_len.to_be_bytes());
        data_set.extend_from_slice(&[10, 0, 0, 50]); // src
        data_set.extend_from_slice(&[8, 8, 8, 8]); // dst
        data_set.extend_from_slice(&49152_u16.to_be_bytes()); // sport
        data_set.extend_from_slice(&53_u16.to_be_bytes()); // dport
        data_set.push(17); // UDP
        data_set.extend_from_slice(&5_000_000_000_u64.to_be_bytes()); // 64-bit counter!

        let total_len = (16 + tpl_set.len() + data_set.len()) as u16;
        let mut pkt = Vec::new();
        pkt.extend_from_slice(&10_u16.to_be_bytes()); // IPFIX version 10
        pkt.extend_from_slice(&total_len.to_be_bytes());
        pkt.extend_from_slice(&0_u32.to_be_bytes()); // export time
        pkt.extend_from_slice(&1_u32.to_be_bytes()); // seq
        pkt.extend_from_slice(&99_u32.to_be_bytes()); // observation domain ID
        pkt.extend_from_slice(&tpl_set);
        pkt.extend_from_slice(&data_set);
        pkt
    }

    #[test]
    fn decodifica_netflow_v5_e_ipfix_64bit() {
        let mut cache = FlowTemplateCache::default();
        let exporter: IpAddr = "192.168.88.1".parse().unwrap();
        let now = Utc::now();

        let v5 = decode_flow_packet(&build_netflow_v5_packet(), exporter, 12, now, &mut cache);
        assert_eq!(v5.len(), 1);
        assert_eq!(v5[0].src_ip, "192.168.88.10".parse::<IpAddr>().unwrap());
        assert_eq!(v5[0].dst_ip, "1.1.1.1".parse::<IpAddr>().unwrap());
        assert_eq!(v5[0].dst_port, Some(443));
        assert_eq!(v5[0].proto, "tcp");
        assert_eq!(v5[0].delta_bytes_out, 18_000);

        let ipfix = decode_flow_packet(
            &build_ipfix_template_and_data(),
            exporter,
            12,
            now,
            &mut cache,
        );
        assert_eq!(ipfix.len(), 1);
        assert_eq!(ipfix[0].proto, "udp");
        assert_eq!(ipfix[0].dst_port, Some(53));
        assert_eq!(ipfix[0].delta_bytes_out, 5_000_000_000);
    }

    #[tokio::test]
    async fn listener_udp_recebe_ipfix_e_descarta_origem_desconhecida() {
        use std::sync::Mutex;
        type ReceivedBatches = Arc<Mutex<Vec<(i64, Vec<NormalizedFlowDelta>)>>>;

        let received: ReceivedBatches = Arc::new(Mutex::new(Vec::new()));
        let recv_clone = Arc::clone(&received);
        let cancel = CancellationToken::new();

        let addr = spawn_udp_collector(
            "127.0.0.1:0".parse().unwrap(),
            Arc::new(|ip| (ip == IpAddr::V4(Ipv4Addr::LOCALHOST)).then_some(42)),
            Arc::new(move |tid, flows| {
                recv_clone.lock().unwrap().push((tid, flows));
            }),
            cancel.clone(),
        )
        .await
        .expect("bind");

        let sender = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        sender
            .send_to(&build_ipfix_template_and_data(), addr)
            .await
            .unwrap();

        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                if !received.lock().unwrap().is_empty() {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("recebeu pacote IPFIX");

        cancel.cancel();
        let guard = received.lock().unwrap();
        assert_eq!(guard[0].0, 42);
        assert_eq!(guard[0].1[0].delta_bytes_out, 5_000_000_000);
    }

    #[test]
    fn rate_limiter_e_tetos_de_template_e_registros_protegem_coletor() {
        use chrono::{Duration, TimeZone};

        let mut limiter = ExporterRateLimiter::new(2.0, 3.0);
        let ip: IpAddr = "192.168.88.1".parse().unwrap();
        let t0 = Utc.with_ymd_and_hms(2026, 12, 30, 21, 0, 0).unwrap();
        assert!(limiter.allow(ip, t0));
        assert!(limiter.allow(ip, t0));
        assert!(limiter.allow(ip, t0));
        assert!(!limiter.allow(ip, t0), "excedeu rajada");
        assert!(
            limiter.allow(ip, t0 + Duration::seconds(1)),
            "reabasteceu tokens apos 1s"
        );

        // Template com field_count acima de MAX_TEMPLATE_FIELDS e ignorado.
        let mut cache = FlowTemplateCache::default();
        let mut bad_tpl = Vec::new();
        bad_tpl.extend_from_slice(&256_u16.to_be_bytes());
        bad_tpl.extend_from_slice(&((MAX_TEMPLATE_FIELDS as u16) + 1).to_be_bytes());
        parse_template_set(&bad_tpl, ip, 1, true, &mut cache);
        assert!(cache.get(ip, 1, 256).is_none());
    }
}
