//! Parser puro de `/proc/net/nf_conntrack` e cálculo diferencial de fluxos
//! (Debian/Linux e OpenWrt `fw4`).
//!
//! Detecta automaticamente se `net.netfilter.nf_conntrack_acct=1` (presença de
//! `packets=` e `bytes=` nas tuplas) e extrai DNAT (`natTarget`) e SNAT a
//! partir da tupla *reply* sem consultas adicionais.

use std::{collections::HashMap, net::IpAddr};

use chrono::{DateTime, Utc};

use super::model::{NormalizedFlowDelta, TrafficVerdict};

/// Metadados lidos de `/proc/sys/net/netfilter/nf_conntrack_{count,max,acct}`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ConntrackMeta {
    pub active_conns: u32,
    pub max_conns: u32,
    pub accounting_enabled: bool,
}

impl ConntrackMeta {
    #[must_use]
    pub fn usage_pct(self) -> f32 {
        if self.max_conns == 0 {
            0.0
        } else {
            ((f64::from(self.active_conns) / f64::from(self.max_conns)) * 100.0) as f32
        }
    }
}

/// Interpreta as 3 linhas emitidas por `cat nf_conntrack_count nf_conntrack_max nf_conntrack_acct`.
#[must_use]
pub fn parse_conntrack_meta(section: &str) -> ConntrackMeta {
    let mut lines = section
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty());
    let active_conns = lines.next().and_then(|v| v.parse().ok()).unwrap_or(0);
    let max_conns = lines.next().and_then(|v| v.parse().ok()).unwrap_or(0);
    let accounting_enabled = lines
        .next()
        .and_then(|v| v.parse::<u8>().ok())
        .is_some_and(|v| v == 1);
    ConntrackMeta {
        active_conns,
        max_conns,
        accounting_enabled,
    }
}

/// Uma entrada crua de `/proc/net/nf_conntrack`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConntrackEntry {
    pub proto: String,
    pub tcp_state: Option<String>,
    pub orig_src: IpAddr,
    pub orig_dst: IpAddr,
    pub orig_sport: Option<u16>,
    pub orig_dport: Option<u16>,
    pub orig_packets: Option<u64>,
    pub orig_bytes: Option<u64>,
    pub reply_src: Option<IpAddr>,
    pub reply_dst: Option<IpAddr>,
    pub reply_sport: Option<u16>,
    pub reply_dport: Option<u16>,
    pub reply_packets: Option<u64>,
    pub reply_bytes: Option<u64>,
}

impl ConntrackEntry {
    /// Chave estável da conexão para cálculo de delta entre snapshots.
    #[must_use]
    pub fn flow_key(&self) -> ConntrackKey {
        ConntrackKey {
            proto: self.proto.clone(),
            orig_src: self.orig_src,
            orig_dst: self.orig_dst,
            orig_sport: self.orig_sport,
            orig_dport: self.orig_dport,
        }
    }

    /// Detecta DNAT (Port Forward): a tupla *reply* responde a partir de outro
    /// IP ou porta que não o destino original.
    #[must_use]
    pub fn nat_target(&self) -> Option<String> {
        let reply_src = self.reply_src?;
        let dnat_ip = reply_src != self.orig_dst;
        let dnat_port = self.reply_sport.is_some() && self.reply_sport != self.orig_dport;
        if dnat_ip || dnat_port {
            Some(match self.reply_sport {
                Some(port) => format!("{reply_src}:{port}"),
                None => reply_src.to_string(),
            })
        } else {
            None
        }
    }

    #[must_use]
    pub const fn has_accounting(&self) -> bool {
        self.orig_bytes.is_some() || self.reply_bytes.is_some()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ConntrackKey {
    pub proto: String,
    pub orig_src: IpAddr,
    pub orig_dst: IpAddr,
    pub orig_sport: Option<u16>,
    pub orig_dport: Option<u16>,
}

/// Parseia uma linha de `/proc/net/nf_conntrack`.
#[must_use]
pub fn parse_conntrack_line(line: &str) -> Option<ConntrackEntry> {
    let tokens: Vec<&str> = line.split_whitespace().collect();
    // Formato mínimo: `ipv4 2 tcp 6 432 ESTABLISHED src=... dst=...`
    if tokens.len() < 7 {
        return None;
    }
    let proto = tokens[2].to_ascii_lowercase();
    let mut idx = 5;
    let tcp_state = if proto == "tcp" && !tokens[idx].contains('=') && !tokens[idx].starts_with('[')
    {
        let state = tokens[idx].to_string();
        idx += 1;
        Some(state)
    } else {
        None
    };

    let mut orig_src: Option<IpAddr> = None;
    let mut orig_dst: Option<IpAddr> = None;
    let mut orig_sport: Option<u16> = None;
    let mut orig_dport: Option<u16> = None;
    let mut orig_packets: Option<u64> = None;
    let mut orig_bytes: Option<u64> = None;

    let mut reply_src: Option<IpAddr> = None;
    let mut reply_dst: Option<IpAddr> = None;
    let mut reply_sport: Option<u16> = None;
    let mut reply_dport: Option<u16> = None;
    let mut reply_packets: Option<u64> = None;
    let mut reply_bytes: Option<u64> = None;

    let mut in_reply = false;

    for token in &tokens[idx..] {
        let Some((key, val)) = token.split_once('=') else {
            continue;
        };
        match key {
            "src" => {
                if orig_src.is_none() {
                    orig_src = val.parse().ok();
                } else {
                    in_reply = true;
                    reply_src = val.parse().ok();
                }
            }
            "dst" => {
                if !in_reply {
                    orig_dst = val.parse().ok();
                } else {
                    reply_dst = val.parse().ok();
                }
            }
            "sport" => {
                if !in_reply {
                    orig_sport = val.parse().ok();
                } else {
                    reply_sport = val.parse().ok();
                }
            }
            "dport" => {
                if !in_reply {
                    orig_dport = val.parse().ok();
                } else {
                    reply_dport = val.parse().ok();
                }
            }
            "packets" => {
                if !in_reply {
                    orig_packets = val.parse().ok();
                } else {
                    reply_packets = val.parse().ok();
                }
            }
            "bytes" => {
                if !in_reply {
                    orig_bytes = val.parse().ok();
                } else {
                    reply_bytes = val.parse().ok();
                }
            }
            _ => {}
        }
    }

    Some(ConntrackEntry {
        proto,
        tcp_state,
        orig_src: orig_src?,
        orig_dst: orig_dst?,
        orig_sport,
        orig_dport,
        orig_packets,
        orig_bytes,
        reply_src,
        reply_dst,
        reply_sport,
        reply_dport,
        reply_packets,
        reply_bytes,
    })
}

/// Parseia múltiplas linhas de `/proc/net/nf_conntrack` até o teto `max_entries`.
#[must_use]
pub fn parse_conntrack_table(raw: &str, max_entries: usize) -> Vec<ConntrackEntry> {
    raw.lines()
        .filter_map(parse_conntrack_line)
        .take(max_entries)
        .collect()
}

/// Estado anterior das contagens de conntrack de um alvo para cálculo diferencial.
#[derive(Debug, Default, Clone)]
pub struct ConntrackPrevState {
    entries: HashMap<ConntrackKey, (u64, u64, u64, u64)>,
}

impl ConntrackPrevState {
    /// Compara o snapshot atual com o anterior e produz [`NormalizedFlowDelta`]
    /// apenas para conexões novas ou com tráfego no intervalo.
    pub fn diff(
        &mut self,
        target_id: i64,
        observed_at: DateTime<Utc>,
        current: &[ConntrackEntry],
    ) -> (Vec<NormalizedFlowDelta>, bool) {
        let mut next = HashMap::with_capacity(current.len());
        let mut deltas = Vec::new();
        let mut any_accounting = false;

        for entry in current {
            if entry.has_accounting() {
                any_accounting = true;
            }
            let key = entry.flow_key();
            let cur_bo = entry.orig_bytes.unwrap_or(0);
            let cur_bi = entry.reply_bytes.unwrap_or(0);
            let cur_po = entry.orig_packets.unwrap_or(0);
            let cur_pi = entry.reply_packets.unwrap_or(0);

            let (is_new, dbo, dbi, dpo, dpi) = match self.entries.get(&key) {
                Some(&(pbo, pbi, ppo, ppi)) => (
                    false,
                    delta_counter(pbo, cur_bo),
                    delta_counter(pbi, cur_bi),
                    delta_counter(ppo, cur_po),
                    delta_counter(ppi, cur_pi),
                ),
                None => (true, cur_bo, cur_bi, cur_po, cur_pi),
            };
            next.insert(key, (cur_bo, cur_bi, cur_po, cur_pi));

            // Conexões sem `nf_conntrack_acct` entram quando novas ou ativas
            // (para aparecerem no mapa com `conns` mesmo com `estimatedBytes=true`).
            let has_traffic = dbo > 0 || dbi > 0 || dpo > 0 || dpi > 0;
            if !is_new && !has_traffic && any_accounting {
                continue;
            }

            let nat_target = entry.nat_target();
            let verdict = if nat_target.is_some() {
                TrafficVerdict::Nat
            } else {
                TrafficVerdict::Allow
            };
            let is_short = is_new
                && entry.tcp_state.as_deref().is_some_and(|s| {
                    matches!(s, "TIME_WAIT" | "CLOSE" | "CLOSE_WAIT" | "SYN_SENT")
                })
                && cur_bo.saturating_add(cur_bi) < 4096;

            deltas.push(NormalizedFlowDelta {
                target_id,
                observed_at,
                src_ip: entry.orig_src,
                dst_ip: entry.orig_dst,
                src_port: entry.orig_sport,
                dst_port: entry.orig_dport,
                proto: entry.proto.clone(),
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
                tcp_state: entry.tcp_state.clone(),
            });
        }

        self.entries = next;
        (deltas, any_accounting)
    }
}

#[must_use]
const fn delta_counter(prev: u64, cur: u64) -> u64 {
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
    fn parseia_conntrack_com_accounting_e_dnat() {
        let line = "ipv4 2 tcp 6 431999 ESTABLISHED src=203.0.113.50 dst=198.51.100.10 \
                    sport=51234 dport=8443 packets=12 bytes=2340 \
                    src=192.168.10.20 dst=203.0.113.50 sport=443 dport=51234 \
                    packets=18 bytes=15420 [ASSURED] mark=0 use=2";
        let entry = parse_conntrack_line(line).expect("parseia");
        assert_eq!(entry.proto, "tcp");
        assert_eq!(entry.tcp_state.as_deref(), Some("ESTABLISHED"));
        assert_eq!(entry.orig_bytes, Some(2340));
        assert_eq!(entry.reply_bytes, Some(15420));
        assert!(entry.has_accounting());
        assert_eq!(entry.nat_target().as_deref(), Some("192.168.10.20:443"));
    }

    #[test]
    fn parseia_conntrack_sem_accounting_e_calcula_delta() {
        let l1 = "ipv4 2 udp 17 29 src=192.168.1.50 dst=1.1.1.1 sport=55123 dport=53 \
                  src=1.1.1.1 dst=198.51.100.10 sport=53 dport=55123 [ASSURED]";
        let e1 = parse_conntrack_line(l1).expect("parseia");
        assert!(!e1.has_accounting());
        assert_eq!(e1.nat_target(), None, "SNAT não é DNAT");

        let mut state = ConntrackPrevState::default();
        let now = Utc::now();
        let (deltas, acct) = state.diff(7, now, &[e1]);
        assert!(!acct);
        assert_eq!(deltas.len(), 1);
        assert!(deltas[0].is_new);
        assert_eq!(deltas[0].verdict, TrafficVerdict::Allow);
    }

    #[test]
    fn diff_descarta_conexoes_ociosas_quando_accounting_ativo() {
        let make = |bytes: u64| {
            let line = format!(
                "ipv4 2 tcp 6 300 ESTABLISHED src=10.0.0.2 dst=1.1.1.1 sport=40000 dport=443 \
                 packets=10 bytes={bytes} src=1.1.1.1 dst=10.0.0.2 sport=443 dport=40000 \
                 packets=10 bytes={bytes}"
            );
            parse_conntrack_line(&line).unwrap()
        };

        let mut state = ConntrackPrevState::default();
        let now = Utc::now();
        let (d1, acct1) = state.diff(1, now, &[make(1000)]);
        assert!(acct1);
        assert_eq!(d1.len(), 1);
        assert_eq!(d1[0].delta_bytes_out, 1000);

        // Sem avanço de bytes -> ociosa -> descartada.
        let (d2, _) = state.diff(1, now, &[make(1000)]);
        assert!(d2.is_empty());

        // Avanço de +500 bytes -> só o delta.
        let (d3, _) = state.diff(1, now, &[make(1500)]);
        assert_eq!(d3.len(), 1);
        assert!(!d3[0].is_new);
        assert_eq!(d3[0].delta_bytes_out, 500);
        assert_eq!(d3[0].delta_bytes_in, 500);
    }

    #[test]
    fn parseia_meta_e_calcula_uso_percentual() {
        let meta = parse_conntrack_meta("1638\n16384\n1\n");
        assert_eq!(meta.active_conns, 1638);
        assert_eq!(meta.max_conns, 16384);
        assert!(meta.accounting_enabled);
        assert!((meta.usage_pct() - 9.997).abs() < 0.05);
    }
}
