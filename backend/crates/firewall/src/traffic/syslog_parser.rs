//! Parsers puros de logs de firewall recebidos via syslog (ADR 008).
//!
//! Suporta os três dialetos sem regex pesada no caminho quente:
//! - **Netfilter / Debian `nftables` / OpenWrt `fw4` / UFW**:
//!   `NM_FW:<rule8>:<verdict> IN=... OUT=... SRC=... DST=... LEN=... PROTO=... SPT=... DPT=... SYN`
//!   e formatos nativos (`@wan[0] (drop):`, `rejected wan in:`, `UFW BLOCK`).
//! - **MikroTik RouterOS** (`topics` contendo `firewall` ou prefixo `NM_FW:`):
//!   `NM_FW:<rule8>:<verdict> forward: in:ether1 out:bridge, src-mac ..., proto TCP (SYN), 1.2.3.4:1234->5.6.7.8:22, NAT (...), len 60`

use std::net::IpAddr;

use chrono::{DateTime, Utc};

use super::model::{FirewallDropEvent, TcpFlags, TrafficVerdict};

/// Prefixo canônico emitido pelos três drivers (`drivers.md`).
pub const CANONICAL_LOG_PREFIX: &str = "NM_FW:";

/// Resultado intermediário antes de resolver `target_id` / `device_id`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedFirewallLog {
    pub src_ip: IpAddr,
    pub dst_ip: IpAddr,
    pub src_port: Option<u16>,
    pub dst_port: Option<u16>,
    pub proto: String,
    pub in_iface: Option<String>,
    pub out_iface: Option<String>,
    pub verdict: TrafficVerdict,
    pub rule_short_id: Option<String>,
    pub tcp_flags: Option<TcpFlags>,
    pub packet_len: u32,
}

impl ParsedFirewallLog {
    #[must_use]
    pub fn into_drop_event(
        self,
        target_id: i64,
        device_id: Option<i64>,
        occurred_at: DateTime<Utc>,
    ) -> FirewallDropEvent {
        FirewallDropEvent {
            target_id,
            device_id,
            occurred_at,
            src_ip: self.src_ip,
            dst_ip: self.dst_ip,
            src_port: self.src_port,
            dst_port: self.dst_port,
            proto: self.proto,
            in_iface: self.in_iface,
            out_iface: self.out_iface,
            verdict: self.verdict,
            rule_short_id: self.rule_short_id,
            tcp_flags: self.tcp_flags,
            packet_len: self.packet_len,
        }
    }
}

/// Fast-path O(1) antes de qualquer alocação: descarta rapidamente linhas que
/// claramente não são logs de pacotes de firewall.
#[must_use]
pub fn looks_like_firewall_log(message: &str, topics: Option<&str>) -> bool {
    if message.contains(CANONICAL_LOG_PREFIX) {
        return true;
    }
    if message.contains("SRC=") && message.contains("DST=") {
        return true;
    }
    if topics.is_some_and(|t| t.contains("firewall")) && message.contains("in:") {
        return true;
    }
    message.contains("in:") && message.contains("proto ") && message.contains("->")
}

/// Ponto de entrada unificado para qualquer linha de syslog.
#[must_use]
pub fn parse_firewall_syslog(message: &str, topics: Option<&str>) -> Option<ParsedFirewallLog> {
    if !looks_like_firewall_log(message, topics) {
        return None;
    }
    if message.contains("SRC=") && message.contains("DST=") {
        parse_netfilter_log(message)
    } else {
        parse_routeros_firewall_log(message)
    }
}

/// Extrai `(rule_short_id, verdict)` do prefixo canônico `NM_FW:<rule8>:<verdict>`.
fn parse_canonical_prefix(text: &str) -> Option<(Option<String>, TrafficVerdict)> {
    let start = text.find(CANONICAL_LOG_PREFIX)?;
    let rest = &text[start + CANONICAL_LOG_PREFIX.len()..];
    let token = rest.split_whitespace().next()?;
    let mut parts = token.split(':');
    let rule_raw = parts.next().unwrap_or_default().trim();
    let verdict_raw = parts.next().unwrap_or_default().trim();
    let verdict = match verdict_raw.to_ascii_lowercase().as_str() {
        "drop" => TrafficVerdict::Drop,
        "reject" => TrafficVerdict::Reject,
        "accept" | "allow" => TrafficVerdict::Allow,
        "nat" => TrafficVerdict::Nat,
        _ => return None,
    };
    let rule_short_id = (!rule_raw.is_empty() && rule_raw != "-").then(|| rule_raw.to_string());
    Some((rule_short_id, verdict))
}

fn infer_verdict_from_text(prefix: &str) -> TrafficVerdict {
    let lower = prefix.to_ascii_lowercase();
    if lower.contains("reject") {
        TrafficVerdict::Reject
    } else if lower.contains("accept") || lower.contains("allow") {
        TrafficVerdict::Allow
    } else if lower.contains("nat") {
        TrafficVerdict::Nat
    } else {
        TrafficVerdict::Drop
    }
}

/// Parser puro para logs do kernel Linux `nf_log_packet` (Debian `nftables`,
/// OpenWrt `fw4`, `iptables`/`ufw`).
#[must_use]
pub fn parse_netfilter_log(message: &str) -> Option<ParsedFirewallLog> {
    // Em erros ICMP aninhados, o pacote interno fica entre `[...]`.
    // Ignoramos o bloco interno para não sobrescrever SRC/DST/PROTO externos.
    let outer = message
        .find(" [SRC=")
        .map_or(message, |idx| &message[..idx]);

    let (rule_short_id, verdict) = parse_canonical_prefix(outer).unwrap_or_else(|| {
        let prefix_part = outer.find("IN=").map_or(outer, |idx| &outer[..idx]);
        (None, infer_verdict_from_text(prefix_part))
    });

    let mut src_ip: Option<IpAddr> = None;
    let mut dst_ip: Option<IpAddr> = None;
    let mut src_port: Option<u16> = None;
    let mut dst_port: Option<u16> = None;
    let mut proto = String::new();
    let mut in_iface: Option<String> = None;
    let mut out_iface: Option<String> = None;
    let mut packet_len: u32 = 0;
    let mut flags = TcpFlags::default();
    let mut saw_tcp_flag_context = false;

    for token in outer.split_whitespace() {
        if let Some((key, val)) = token.split_once('=') {
            match key {
                "IN" if !val.is_empty() => in_iface = Some(val.to_string()),
                "OUT" if !val.is_empty() => out_iface = Some(val.to_string()),
                "SRC" => src_ip = val.parse().ok(),
                "DST" => dst_ip = val.parse().ok(),
                "LEN" => packet_len = val.parse().unwrap_or(0),
                "PROTO" => proto = val.to_ascii_lowercase(),
                "SPT" => src_port = val.parse().ok(),
                "DPT" => dst_port = val.parse().ok(),
                "WINDOW" | "RES" | "URGP" => saw_tcp_flag_context = true,
                _ => {}
            }
        } else {
            match token {
                "SYN" => {
                    flags.syn = true;
                    saw_tcp_flag_context = true;
                }
                "ACK" => {
                    flags.ack = true;
                    saw_tcp_flag_context = true;
                }
                "RST" => {
                    flags.rst = true;
                    saw_tcp_flag_context = true;
                }
                "FIN" => {
                    flags.fin = true;
                    saw_tcp_flag_context = true;
                }
                "PSH" => {
                    flags.psh = true;
                    saw_tcp_flag_context = true;
                }
                "URG" => {
                    flags.urg = true;
                    saw_tcp_flag_context = true;
                }
                _ => {}
            }
        }
    }

    let src_ip = src_ip?;
    let dst_ip = dst_ip?;
    if proto.is_empty() {
        proto = "unknown".to_string();
    }
    let tcp_flags = (proto == "tcp" && saw_tcp_flag_context).then_some(flags);

    Some(ParsedFirewallLog {
        src_ip,
        dst_ip,
        src_port,
        dst_port,
        proto,
        in_iface,
        out_iface,
        verdict,
        rule_short_id,
        tcp_flags,
        packet_len,
    })
}

/// Parser puro para logs de firewall do MikroTik RouterOS.
///
/// Exemplo:
/// `NM_FW:a1b2c3d4:drop forward: in:ether1 out:bridge, src-mac 00:0c:29:58:2d:aa, proto TCP (SYN), 185.220.101.4:54321->192.168.88.10:22, len 60`
#[must_use]
pub fn parse_routeros_firewall_log(message: &str) -> Option<ParsedFirewallLog> {
    let (rule_short_id, verdict) = parse_canonical_prefix(message).unwrap_or_else(|| {
        let prefix = message.find("in:").map_or(message, |idx| &message[..idx]);
        (None, infer_verdict_from_text(prefix))
    });

    let in_iface = extract_routeros_iface(message, "in:");
    let out_iface = extract_routeros_iface(message, "out:");

    // Extrai protocolo e flags TCP opcionais: `proto TCP (SYN,ACK),` ou `proto UDP,` ou `proto ICMP (type 8, code 0),`
    let (proto, tcp_flags) = extract_routeros_proto(message)?;

    // Localiza o par `src->dst` fora do bloco `NAT (...)`.
    let before_nat = message
        .find(", NAT ")
        .map_or(message, |idx| &message[..idx]);
    let (src_ip, src_port, dst_ip, dst_port) = extract_routeros_endpoints(before_nat)?;

    let packet_len = message
        .rsplit("len ")
        .next()
        .and_then(|tail| tail.split_whitespace().next())
        .and_then(|num| num.trim_end_matches(',').parse::<u32>().ok())
        .unwrap_or(0);

    Some(ParsedFirewallLog {
        src_ip,
        dst_ip,
        src_port,
        dst_port,
        proto,
        in_iface,
        out_iface,
        verdict,
        rule_short_id,
        tcp_flags,
        packet_len,
    })
}

fn extract_routeros_iface(message: &str, key: &str) -> Option<String> {
    let start = message.find(key)? + key.len();
    let rest = &message[start..];
    let end = rest
        .find(|c: char| c.is_whitespace() || c == ',')
        .unwrap_or(rest.len());
    let iface = rest[..end].trim();
    if iface.is_empty()
        || iface.eq_ignore_ascii_case("(none)")
        || iface.eq_ignore_ascii_case("(unknown")
    {
        None
    } else {
        Some(iface.to_string())
    }
}

fn extract_routeros_proto(message: &str) -> Option<(String, Option<TcpFlags>)> {
    let start = message.find("proto ")? + "proto ".len();
    let rest = &message[start..];
    let proto_end = rest
        .find(|c: char| c.is_whitespace() || c == ',' || c == '(')
        .unwrap_or(rest.len());
    let proto = rest[..proto_end].trim().to_ascii_lowercase();
    if proto.is_empty() {
        return None;
    }

    let mut tcp_flags = None;
    if proto == "tcp" {
        let after = rest[proto_end..].trim_start();
        if let Some(after_open) = after.strip_prefix('(') {
            if let Some(close_idx) = after_open.find(')') {
                let raw_flags = &after_open[..close_idx];
                let mut parsed = TcpFlags::default();
                for flag in raw_flags.split([',', ' ']).filter(|s| !s.is_empty()) {
                    match flag.to_ascii_uppercase().as_str() {
                        "SYN" => parsed.syn = true,
                        "ACK" => parsed.ack = true,
                        "RST" => parsed.rst = true,
                        "FIN" => parsed.fin = true,
                        "PSH" => parsed.psh = true,
                        "URG" => parsed.urg = true,
                        _ => {}
                    }
                }
                tcp_flags = Some(parsed);
            }
        }
    }
    Some((proto, tcp_flags))
}

fn extract_routeros_endpoints(segment: &str) -> Option<(IpAddr, Option<u16>, IpAddr, Option<u16>)> {
    // Procura um trecho contendo `->` separado por vírgula/espaço.
    for part in segment.split(',') {
        let trimmed = part.trim();
        if let Some((lhs, rhs)) = trimmed.split_once("->") {
            let lhs = lhs.trim();
            let rhs = rhs.trim();
            if let (Some((src_ip, src_port)), Some((dst_ip, dst_port))) =
                (parse_ip_opt_port(lhs), parse_ip_opt_port(rhs))
            {
                return Some((src_ip, src_port, dst_ip, dst_port));
            }
        }
    }
    None
}

/// Parseia `1.2.3.4:443`, `1.2.3.4`, `[2001:db8::1]:443` ou `2001:db8::1`.
pub(crate) fn parse_ip_opt_port(raw: &str) -> Option<(IpAddr, Option<u16>)> {
    let trimmed = raw.trim();
    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        return Some((ip, None));
    }
    if let Some(rest) = trimmed.strip_prefix('[') {
        let (ip_str, after) = rest.split_once(']')?;
        let ip: IpAddr = ip_str.parse().ok()?;
        let port = after.strip_prefix(':').and_then(|p| p.parse::<u16>().ok());
        return Some((ip, port));
    }
    // IPv4:port ou IPv6 sem colchetes com porta no fim (raro, só aceita IPv4 aqui)
    let (ip_str, port_str) = trimmed.rsplit_once(':')?;
    let ip: IpAddr = ip_str.parse().ok()?;
    let port: u16 = port_str.parse().ok()?;
    Some((ip, Some(port)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parseia_netfilter_canonico_debian_e_openwrt() {
        let line = "[ 120.445] NM_FW:a1b2c3d4:drop IN=eth0 OUT= MAC=00:11 SRC=185.220.101.4 \
                    DST=198.51.100.10 LEN=60 TOS=0x00 TTL=52 PROTO=TCP SPT=54321 DPT=22 \
                    WINDOW=64240 RES=0x00 SYN URGP=0";
        let parsed = parse_firewall_syslog(line, None).expect("parseia");
        assert_eq!(parsed.rule_short_id.as_deref(), Some("a1b2c3d4"));
        assert_eq!(parsed.verdict, TrafficVerdict::Drop);
        assert_eq!(parsed.in_iface.as_deref(), Some("eth0"));
        assert_eq!(parsed.out_iface, None);
        assert_eq!(parsed.src_ip, "185.220.101.4".parse::<IpAddr>().unwrap());
        assert_eq!(parsed.dst_ip, "198.51.100.10".parse::<IpAddr>().unwrap());
        assert_eq!(parsed.src_port, Some(54321));
        assert_eq!(parsed.dst_port, Some(22));
        assert_eq!(parsed.proto, "tcp");
        assert_eq!(parsed.packet_len, 60);
        assert!(parsed.tcp_flags.expect("flags").is_syn_only());
    }

    #[test]
    fn parseia_openwrt_nativo_e_icmp_aninhado() {
        let openwrt = "@wan[0] (reject): IN=wan0 OUT= SRC=203.0.113.50 DST=192.168.1.1 \
                       LEN=84 PROTO=ICMP TYPE=3 CODE=1 [SRC=192.168.1.2 DST=8.8.8.8 PROTO=UDP SPT=1234 DPT=53]";
        let parsed = parse_firewall_syslog(openwrt, None).expect("parseia");
        assert_eq!(parsed.verdict, TrafficVerdict::Reject);
        assert_eq!(parsed.rule_short_id, None);
        assert_eq!(parsed.src_ip, "203.0.113.50".parse::<IpAddr>().unwrap());
        assert_eq!(parsed.dst_ip, "192.168.1.1".parse::<IpAddr>().unwrap());
        assert_eq!(parsed.proto, "icmp");
        assert_eq!(parsed.packet_len, 84);
    }

    #[test]
    fn parseia_mikrotik_routeros_com_nat_e_flags() {
        let line = "NM_FW:deadbeef:drop forward: in:ether1 out:bridge, src-mac 00:0c:29:58:2d:aa, \
                    proto TCP (SYN), 185.220.101.4:54321->192.168.88.10:8291, \
                    NAT (185.220.101.4:54321->198.51.100.10:8291)->192.168.88.10:8291, len 60";
        let parsed = parse_firewall_syslog(line, Some("firewall,info")).expect("parseia");
        assert_eq!(parsed.rule_short_id.as_deref(), Some("deadbeef"));
        assert_eq!(parsed.verdict, TrafficVerdict::Drop);
        assert_eq!(parsed.in_iface.as_deref(), Some("ether1"));
        assert_eq!(parsed.out_iface.as_deref(), Some("bridge"));
        assert_eq!(parsed.src_ip, "185.220.101.4".parse::<IpAddr>().unwrap());
        assert_eq!(parsed.dst_ip, "192.168.88.10".parse::<IpAddr>().unwrap());
        assert_eq!(parsed.src_port, Some(54321));
        assert_eq!(parsed.dst_port, Some(8291));
        assert_eq!(parsed.proto, "tcp");
        assert_eq!(parsed.packet_len, 60);
        assert!(parsed.tcp_flags.expect("flags").is_syn_only());
    }

    #[test]
    fn fast_path_descarta_linhas_comuns_de_syslog() {
        assert!(!looks_like_firewall_log(
            "DHCPACK(br-lan) 192.168.1.140",
            None
        ));
        assert_eq!(
            parse_firewall_syslog("Accepted publickey for root from 10.0.0.5", None),
            None
        );
    }

    #[test]
    fn detecta_flags_stealth_scan() {
        let null = TcpFlags::default();
        assert!(null.is_stealth_scan());
        let xmas = TcpFlags {
            fin: true,
            psh: true,
            urg: true,
            ..Default::default()
        };
        assert!(xmas.is_stealth_scan());
        let normal = TcpFlags {
            syn: true,
            ack: true,
            ..Default::default()
        };
        assert!(!normal.is_stealth_scan());
    }
}
