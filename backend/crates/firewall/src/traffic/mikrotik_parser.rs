//! Parsers puros para coleta de tráfego no MikroTik RouterOS (v6 e v7) via SSH
//! `print stats terse without-paging`.
//!
//! Coleta:
//! - `/ip/firewall/connection/tracking print terse` (`total-entries`, `max-entries`)
//! - `/ip/firewall/connection print stats terse` (fluxos ativos + DNAT + bytes/packets)
//! - `/ip/firewall/filter|nat print stats terse` (contadores de regras `comment=nm:...` + FastTrack)
//! - `/ip/firewall/address-list print terse` (listas dinâmicas de segurança)

use std::{
    collections::{BTreeMap, HashMap},
    net::IpAddr,
};

use chrono::{DateTime, Utc};

use super::{
    conntrack_parser::ConntrackMeta,
    model::{DynamicAddressListHit, NormalizedFlowDelta, TrafficVerdict},
    nft_counters::{extract_nm_rule_id, NftRuleCounter},
    syslog_parser::parse_ip_opt_port,
};

/// Teto de conexões simultâneas para leitura de `/ip/firewall/connection` via SSH.
/// Acima disso, o coletor pula o dump de conexões via SSH e recomenda `/ip/traffic-flow`.
pub const MIKROTIK_SSH_CT_LIMIT: u32 = 2_000;

/// Comando composto leve (sem conexões): contadores de regras + metadados de tracking + listas dinâmicas.
pub const MIKROTIK_COUNTERS_COMMAND: &str = concat!(
    ":put \"===CT_META===\"; ",
    "/ip/firewall/connection/tracking print terse without-paging; ",
    ":put \"===FILTER===\"; ",
    "/ip/firewall/filter print stats terse without-paging; ",
    ":put \"===NAT===\"; ",
    "/ip/firewall/nat print stats terse without-paging; ",
    ":put \"===ADDRLIST===\"; ",
    "/ip/firewall/address-list print terse without-paging where dynamic=yes"
);

/// Comando de leitura de conexões ativas (usado no modo live quando `total-entries <= MIKROTIK_SSH_CT_LIMIT`
/// e Traffic Flow não está ativo).
pub const MIKROTIK_CONNECTIONS_COMMAND: &str =
    "/ip/firewall/connection print stats terse without-paging";

/// Reexporta o tokenizador `terse` canônico promovido para `netmonitor-core` (DRY).
pub use netmonitor_core::shared::shell_escape::split_terse_tokens;

fn parse_terse_kv(line: &str) -> (String, BTreeMap<String, String>) {
    let tokens = split_terse_tokens(line);
    let mut flags = String::new();
    let mut fields = BTreeMap::new();
    let mut seen_kv = false;

    for (idx, token) in tokens.iter().enumerate() {
        if let Some((k, v)) = token.split_once('=') {
            seen_kv = true;
            fields.insert(k.to_ascii_lowercase(), v.to_string());
        } else if !seen_kv && idx > 0 {
            flags.push_str(token);
        }
    }
    (flags, fields)
}

/// Extrai `total-entries` e `max-entries` de `/ip/firewall/connection/tracking print terse`.
#[must_use]
pub fn parse_routeros_ct_meta(section: &str) -> ConntrackMeta {
    let mut active_conns = 0_u32;
    let mut max_conns = 0_u32;
    for line in section.lines() {
        let (_, fields) = parse_terse_kv(line);
        if let Some(v) = fields
            .get("total-entries")
            .and_then(|s| s.replace(' ', "").parse::<u32>().ok())
        {
            active_conns = v;
        }
        if let Some(v) = fields
            .get("max-entries")
            .and_then(|s| s.replace(' ', "").parse::<u32>().ok())
        {
            max_conns = v;
        }
    }
    ConntrackMeta {
        active_conns,
        max_conns,
        accounting_enabled: true,
    }
}

/// Interpreta saída `print stats terse` de `/ip/firewall/filter` ou `/ip/firewall/nat`.
/// Retorna `(contadores, fasttrack_detectado)`.
#[must_use]
pub fn parse_routeros_rule_counters(section: &str) -> (Vec<NftRuleCounter>, bool) {
    let mut out = Vec::new();
    let mut fasttrack_active = false;

    for (idx, line) in section.lines().enumerate() {
        let (flags, fields) = parse_terse_kv(line);
        if fields.is_empty() || flags.contains('X') {
            continue;
        }
        if fields
            .get("action")
            .is_some_and(|a| a.eq_ignore_ascii_case("fasttrack-connection"))
            || fields
                .get("comment")
                .is_some_and(|c| c.to_ascii_lowercase().contains("fasttrack"))
        {
            fasttrack_active = true;
        }

        let packets = fields
            .get("packets")
            .and_then(|v| v.replace(' ', "").parse::<u64>().ok())
            .unwrap_or(0);
        let bytes = fields
            .get("bytes")
            .and_then(|v| v.replace(' ', "").parse::<u64>().ok())
            .unwrap_or(0);

        let rule_id = fields
            .get("comment")
            .and_then(|c| extract_nm_rule_id(c))
            .unwrap_or_else(|| {
                let chain = fields.get("chain").map_or("rule", String::as_str);
                format!("ros:{chain}:{idx}")
            });

        let verdict_hint = fields.get("action").cloned();
        out.push(NftRuleCounter {
            rule_id,
            packets,
            bytes,
            verdict_hint,
        });
    }

    (out, fasttrack_active)
}

/// Conexão crua lida de `/ip/firewall/connection print stats terse`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouterOsConnection {
    pub proto: String,
    pub src_ip: IpAddr,
    pub src_port: Option<u16>,
    pub dst_ip: IpAddr,
    pub dst_port: Option<u16>,
    pub reply_src_ip: Option<IpAddr>,
    pub reply_src_port: Option<u16>,
    pub tcp_state: Option<String>,
    pub orig_bytes: u64,
    pub repl_bytes: u64,
    pub orig_packets: u64,
    pub repl_packets: u64,
    pub fasttrack: bool,
}

impl RouterOsConnection {
    #[must_use]
    pub fn nat_target(&self) -> Option<String> {
        let reply_src = self.reply_src_ip?;
        let dnat_ip = reply_src != self.dst_ip;
        let dnat_port = self.reply_src_port.is_some() && self.reply_src_port != self.dst_port;
        if dnat_ip || dnat_port {
            Some(match self.reply_src_port {
                Some(port) => format!("{reply_src}:{port}"),
                None => reply_src.to_string(),
            })
        } else {
            None
        }
    }
}

/// Parseia saída `terse` de `/ip/firewall/connection print stats terse without-paging`.
#[must_use]
pub fn parse_routeros_connections(section: &str, max_entries: usize) -> Vec<RouterOsConnection> {
    let mut out = Vec::new();
    for line in section.lines() {
        if out.len() >= max_entries {
            break;
        }
        let (flags, fields) = parse_terse_kv(line);
        if fields.is_empty() {
            continue;
        }
        let Some((src_ip, src_port)) = fields.get("src-address").and_then(|s| parse_ip_opt_port(s))
        else {
            continue;
        };
        let Some((dst_ip, dst_port)) = fields.get("dst-address").and_then(|s| parse_ip_opt_port(s))
        else {
            continue;
        };
        let (reply_src_ip, reply_src_port) = fields
            .get("reply-src-address")
            .and_then(|s| parse_ip_opt_port(s))
            .map_or((None, None), |(ip, port)| (Some(ip), port));

        let proto = fields
            .get("protocol")
            .map(|p| p.to_ascii_lowercase())
            .unwrap_or_else(|| "unknown".to_string());
        let tcp_state = fields.get("tcp-state").cloned();
        let orig_bytes = fields
            .get("orig-bytes")
            .and_then(|v| v.replace(' ', "").parse().ok())
            .unwrap_or(0);
        let repl_bytes = fields
            .get("repl-bytes")
            .and_then(|v| v.replace(' ', "").parse().ok())
            .unwrap_or(0);
        let orig_packets = fields
            .get("orig-packets")
            .and_then(|v| v.replace(' ', "").parse().ok())
            .unwrap_or(0);
        let repl_packets = fields
            .get("repl-packets")
            .and_then(|v| v.replace(' ', "").parse().ok())
            .unwrap_or(0);
        let fasttrack = flags.contains('F')
            || fields
                .get("fasttrack")
                .is_some_and(|v| v.eq_ignore_ascii_case("yes") || v == "true");

        out.push(RouterOsConnection {
            proto,
            src_ip,
            src_port,
            dst_ip,
            dst_port,
            reply_src_ip,
            reply_src_port,
            tcp_state,
            orig_bytes,
            repl_bytes,
            orig_packets,
            repl_packets,
            fasttrack,
        });
    }
    out
}

type RouterOsConnKey = (String, IpAddr, IpAddr, Option<u16>, Option<u16>);
type RouterOsConnCounters = (u64, u64, u64, u64);

/// Estado diferencial de conexões MikroTik entre leituras.
#[derive(Debug, Default, Clone)]
pub struct RouterOsConnPrevState {
    entries: HashMap<RouterOsConnKey, RouterOsConnCounters>,
}

impl RouterOsConnPrevState {
    pub fn diff(
        &mut self,
        target_id: i64,
        observed_at: DateTime<Utc>,
        current: &[RouterOsConnection],
    ) -> Vec<NormalizedFlowDelta> {
        let mut next = HashMap::with_capacity(current.len());
        let mut deltas = Vec::new();
        for conn in current {
            let key = (
                conn.proto.clone(),
                conn.src_ip,
                conn.dst_ip,
                conn.src_port,
                conn.dst_port,
            );
            let (is_new, dbo, dbi, dpo, dpi) = match self.entries.get(&key) {
                Some(&(pbo, pbi, ppo, ppi)) => (
                    false,
                    delta(pbo, conn.orig_bytes),
                    delta(pbi, conn.repl_bytes),
                    delta(ppo, conn.orig_packets),
                    delta(ppi, conn.repl_packets),
                ),
                None => (
                    true,
                    conn.orig_bytes,
                    conn.repl_bytes,
                    conn.orig_packets,
                    conn.repl_packets,
                ),
            };
            next.insert(
                key,
                (
                    conn.orig_bytes,
                    conn.repl_bytes,
                    conn.orig_packets,
                    conn.repl_packets,
                ),
            );
            if !is_new && dbo == 0 && dbi == 0 && dpo == 0 && dpi == 0 {
                continue;
            }
            let nat_target = conn.nat_target();
            let verdict = if nat_target.is_some() {
                TrafficVerdict::Nat
            } else {
                TrafficVerdict::Allow
            };
            let is_short = is_new
                && conn
                    .tcp_state
                    .as_deref()
                    .is_some_and(|s| matches!(s, "time-wait" | "close" | "syn-sent"))
                && conn.orig_bytes.saturating_add(conn.repl_bytes) < 4096;

            deltas.push(NormalizedFlowDelta {
                target_id,
                observed_at,
                src_ip: conn.src_ip,
                dst_ip: conn.dst_ip,
                src_port: conn.src_port,
                dst_port: conn.dst_port,
                proto: conn.proto.clone(),
                in_iface: None,
                out_iface: None,
                verdict,
                nat_target,
                rule_id: None,
                delta_bytes_out: dbo,
                delta_bytes_in: dbi,
                delta_packets_out: dpo,
                delta_packets_in: dpi,
                conns: 1,
                is_new,
                is_short,
                blocked_hits: 0,
                tcp_state: conn.tcp_state.clone(),
            });
        }
        self.entries = next;
        deltas
    }
}

/// Parseia entradas dinâmicas de `/ip/firewall/address-list print terse`.
#[must_use]
pub fn parse_routeros_dynamic_address_list(section: &str) -> Vec<DynamicAddressListHit> {
    let mut out = Vec::new();
    for line in section.lines() {
        let (flags, fields) = parse_terse_kv(line);
        if fields.is_empty() || flags.contains('X') {
            continue;
        }
        let Some(list_name) = fields.get("list").cloned() else {
            continue;
        };
        let Some(address) = fields.get("address").cloned() else {
            continue;
        };
        let timeout_remaining_secs = fields
            .get("timeout")
            .and_then(|raw| parse_routeros_duration_secs(raw));
        let comment = fields.get("comment").cloned();
        let lower_list = list_name.to_ascii_lowercase();
        let already_blocked_by_rule = lower_list.contains("block")
            || lower_list.contains("drop")
            || lower_list.contains("blacklist");
        out.push(DynamicAddressListHit {
            list_name,
            address,
            timeout_remaining_secs,
            comment,
            already_blocked_by_rule,
        });
    }
    out
}

/// Converte durações do RouterOS (`1d2h3m4s`, `00:15:30`, `5m`, `30s`) em segundos.
#[must_use]
pub fn parse_routeros_duration_secs(raw: &str) -> Option<u64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if s.contains(':') {
        let parts: Vec<&str> = s.split(':').collect();
        if parts.len() == 3 {
            let h: u64 = parts[0].parse().ok()?;
            let m: u64 = parts[1].parse().ok()?;
            let sec: u64 = parts[2].split('.').next()?.parse().ok()?;
            return Some(h * 3600 + m * 60 + sec);
        }
    }
    let mut total = 0_u64;
    let mut num = 0_u64;
    let mut any = false;
    for ch in s.chars() {
        if let Some(d) = ch.to_digit(10) {
            num = num.saturating_mul(10).saturating_add(u64::from(d));
            any = true;
        } else {
            let mult = match ch {
                'w' => 7 * 86_400,
                'd' => 86_400,
                'h' => 3_600,
                'm' => 60,
                's' => 1,
                _ => return None,
            };
            total = total.saturating_add(num.saturating_mul(mult));
            num = 0;
        }
    }
    any.then_some(total.saturating_add(num))
}

#[must_use]
const fn delta(prev: u64, cur: u64) -> u64 {
    if cur >= prev {
        cur - prev
    } else {
        cur
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parseia_tracking_e_regras_com_fasttrack() {
        let meta = parse_routeros_ct_meta("enabled=auto total-entries=420 max-entries=16384\n");
        assert_eq!(meta.active_conns, 420);
        assert_eq!(meta.max_conns, 16384);

        let filter = "0 D ;;; special dummy rule to show fasttrack counters\n\
                      1 chain=forward action=fasttrack-connection bytes=990000 packets=800\n\
                      2 chain=input action=drop comment=\"nm:rule-drop-wan\" bytes=4500 packets=75\n";
        let (counters, fasttrack) = parse_routeros_rule_counters(filter);
        assert!(fasttrack);
        assert!(counters
            .iter()
            .any(|c| c.rule_id == "rule-drop-wan" && c.packets == 75 && c.bytes == 4500));
    }

    #[test]
    fn parseia_conexoes_mikrotik_com_dnat_e_fasttrack() {
        let section = "0 SAC F protocol=tcp src-address=203.0.113.50:50123 dst-address=198.51.100.10:8443 \
                       reply-src-address=192.168.88.20:443 reply-dst-address=203.0.113.50:50123 \
                       tcp-state=established orig-bytes=1200 repl-bytes=9800 orig-packets=10 repl-packets=15\n";
        let conns = parse_routeros_connections(section, 100);
        assert_eq!(conns.len(), 1);
        assert!(conns[0].fasttrack);
        assert_eq!(conns[0].nat_target().as_deref(), Some("192.168.88.20:443"));

        let mut prev = RouterOsConnPrevState::default();
        let deltas = prev.diff(5, Utc::now(), &conns);
        assert_eq!(deltas.len(), 1);
        assert_eq!(deltas[0].verdict, TrafficVerdict::Nat);
        assert_eq!(deltas[0].delta_bytes_out, 1200);
        assert_eq!(deltas[0].delta_bytes_in, 9800);
    }

    #[test]
    fn parseia_address_list_dinamica_e_duracoes() {
        let section = "0 D list=nm-detect-scan address=185.220.101.4 timeout=23h59m10s comment=\"port scan\"\n\
                       1 D list=nm-quick-block address=198.51.100.77 timeout=00:45:00\n";
        let hits = parse_routeros_dynamic_address_list(section);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].list_name, "nm-detect-scan");
        assert_eq!(
            hits[0].timeout_remaining_secs,
            Some(23 * 3600 + 59 * 60 + 10)
        );
        assert!(!hits[0].already_blocked_by_rule);
        assert!(hits[1].already_blocked_by_rule);
        assert_eq!(hits[1].timeout_remaining_secs, Some(45 * 60));
    }
}
