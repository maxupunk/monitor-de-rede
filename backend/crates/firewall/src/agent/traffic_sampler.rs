//! Amostrador leve de tráfego do firewall no `netmonitor-agent`:
//! lê `/proc/net/nf_conntrack` + contadores `nft -j list table inet netmonitor_fw`
//! para alimentar os eventos ao vivo (`SetFirewallLive`) e rollups de 1 minuto.

use std::collections::HashMap;

use agent_protocol::firewall::{AgentFlowSample, AgentRuleCounterSample};
use serde::{Deserialize, Serialize};

use crate::{
    driver::RuleCounter,
    drivers::nftables::parser::{
        extract_rule_counters, extract_verdict_counters, parse_nft_json, VerdictCounters,
    },
};

/// Entrada de conexão parseada de `/proc/net/nf_conntrack`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConntrackEntrySample {
    pub proto: String,
    pub state: Option<String>,
    pub src_ip: String,
    pub dst_ip: String,
    pub src_port: Option<u16>,
    pub dst_port: Option<u16>,
    pub reply_src_ip: Option<String>,
    pub reply_src_port: Option<u16>,
    pub bytes_orig: Option<u64>,
    pub packets_orig: Option<u64>,
    pub bytes_reply: Option<u64>,
    pub packets_reply: Option<u64>,
}

/// Amostra bruta coletada no host do agente (conntrack + contadores de regras).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentFirewallTrafficSample {
    pub conntrack_accounting: bool,
    pub active_conns: u32,
    pub conntrack_max: Option<u32>,
    pub entries: Vec<ConntrackEntrySample>,
    pub rule_counters: Vec<RuleCounter>,
    #[serde(default)]
    pub verdict_counters: VerdictCounters,
}

/// Delta real por intervalo calculado a partir de duas amostras cumulativas consecutivas.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrafficSampleDelta {
    pub flows: Vec<AgentFlowSample>,
    pub rule_counters: Vec<AgentRuleCounterSample>,
    pub allowed_bytes: u64,
    pub allowed_packets: u64,
    pub dropped_packets: u64,
    pub rejected_packets: u64,
    pub invalid_packets: u64,
    pub syn_packets: u64,
    pub udp_packets: u64,
    pub icmp_packets: u64,
    pub new_conns: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct FlowKey {
    proto: String,
    src_ip: String,
    dst_ip: String,
    src_port: u16,
    dst_port: u16,
    reply_src_ip: Option<String>,
    reply_src_port: Option<u16>,
}

#[derive(Debug, Clone, Copy, Default)]
struct FlowCounters {
    bytes_orig: u64,
    packets_orig: u64,
    bytes_reply: u64,
    packets_reply: u64,
}

/// Rastreador de deltas de conntrack + contadores `nft` (uma instância por cadência:
/// `live` 2s e `rollup` 60s, evitando interferência mútua entre os dois pipelines).
#[derive(Debug, Default)]
pub struct TrafficDeltaTracker {
    initialized: bool,
    prev_flows: HashMap<FlowKey, FlowCounters>,
    prev_rules: HashMap<String, (u64, u64)>,
    prev_verdicts: VerdictCounters,
}

impl TrafficDeltaTracker {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Calcula o delta real desde a amostra anterior e atualiza o estado de referência.
    ///
    /// No 1º tick (`!initialized`), estabelece o baseline com deltas zerados para não
    /// injetar semanas de contadores cumulativos num único bucket de 2 s / 60 s.
    /// Quando um contador reinicia (`curr < prev`, ex.: reload de tabela), usa `curr`.
    pub fn compute_delta(
        &mut self,
        sample: &AgentFirewallTrafficSample,
        max_flows: usize,
    ) -> TrafficSampleDelta {
        let is_baseline = !self.initialized;
        let mut next_flows = HashMap::with_capacity(sample.entries.len());
        let mut flows = Vec::new();

        let mut allowed_bytes = 0u64;
        let mut allowed_packets = 0u64;
        let mut syn_packets = 0u64;
        let mut udp_packets = 0u64;
        let mut icmp_packets = 0u64;
        let mut new_conns = 0u32;

        for e in &sample.entries {
            let src_port = e.src_port.unwrap_or(0);
            let dst_port = e.dst_port.unwrap_or(0);
            let key = FlowKey {
                proto: e.proto.clone(),
                src_ip: e.src_ip.clone(),
                dst_ip: e.dst_ip.clone(),
                src_port,
                dst_port,
                reply_src_ip: e.reply_src_ip.clone(),
                reply_src_port: e.reply_src_port,
            };
            let curr = FlowCounters {
                bytes_orig: e.bytes_orig.unwrap_or(0),
                packets_orig: e.packets_orig.unwrap_or(0),
                bytes_reply: e.bytes_reply.unwrap_or(0),
                packets_reply: e.packets_reply.unwrap_or(0),
            };
            // Acumula no snapshot atual caso existam entradas duplicadas de mesma tupla.
            let agg = next_flows
                .entry(key.clone())
                .or_insert(FlowCounters::default());
            agg.bytes_orig = agg.bytes_orig.saturating_add(curr.bytes_orig);
            agg.packets_orig = agg.packets_orig.saturating_add(curr.packets_orig);
            agg.bytes_reply = agg.bytes_reply.saturating_add(curr.bytes_reply);
            agg.packets_reply = agg.packets_reply.saturating_add(curr.packets_reply);

            let (is_new, d_bytes_out, d_bytes_in, d_pkts_out, d_pkts_in) = if is_baseline {
                (false, 0, 0, 0, 0)
            } else if let Some(prev) = self.prev_flows.get(&key) {
                (
                    false,
                    monotonic_delta(curr.bytes_orig, prev.bytes_orig),
                    monotonic_delta(curr.bytes_reply, prev.bytes_reply),
                    monotonic_delta(curr.packets_orig, prev.packets_orig),
                    monotonic_delta(curr.packets_reply, prev.packets_reply),
                )
            } else {
                new_conns = new_conns.saturating_add(1);
                (
                    true,
                    curr.bytes_orig,
                    curr.bytes_reply,
                    curr.packets_orig,
                    curr.packets_reply,
                )
            };

            let d_pkts_total = d_pkts_out.saturating_add(d_pkts_in);
            let d_bytes_total = d_bytes_out.saturating_add(d_bytes_in);
            allowed_bytes = allowed_bytes.saturating_add(d_bytes_total);
            allowed_packets = allowed_packets.saturating_add(d_pkts_total);

            let is_syn = matches!(e.state.as_deref(), Some("SYN_SENT" | "SYN_RECV"));
            let proto_pkts = if sample.conntrack_accounting {
                if d_pkts_total > 0 {
                    d_pkts_total
                } else if is_new && is_syn {
                    1
                } else {
                    0
                }
            } else if is_new {
                1
            } else {
                0
            };

            if is_syn {
                syn_packets = syn_packets.saturating_add(proto_pkts);
            }
            if e.proto.eq_ignore_ascii_case("udp") {
                udp_packets = udp_packets.saturating_add(proto_pkts);
            } else if e.proto.eq_ignore_ascii_case("icmp") || e.proto.eq_ignore_ascii_case("icmpv6")
            {
                icmp_packets = icmp_packets.saturating_add(proto_pkts);
            }

            let keep_flow = is_baseline
                || is_new
                || d_bytes_total > 0
                || d_pkts_total > 0
                || !sample.conntrack_accounting;
            if keep_flow {
                let nat_target = match (&e.reply_src_ip, e.reply_src_port) {
                    (Some(rip), Some(rport)) if rip != &e.dst_ip || Some(rport) != e.dst_port => {
                        Some(format!("{rip}:{rport}"))
                    }
                    _ => None,
                };
                flows.push(AgentFlowSample {
                    src_ip: e.src_ip.clone(),
                    dst_ip: e.dst_ip.clone(),
                    src_port,
                    dst_port,
                    proto: e.proto.clone(),
                    tcp_state: e.state.clone(),
                    nat_target,
                    bytes_out: d_bytes_out,
                    bytes_in: d_bytes_in,
                    packets_out: d_pkts_out,
                    packets_in: d_pkts_in,
                    conns: 1,
                });
            }
        }

        flows.sort_by(|a, b| {
            (b.bytes_in + b.bytes_out)
                .cmp(&(a.bytes_in + a.bytes_out))
                .then_with(|| (b.packets_in + b.packets_out).cmp(&(a.packets_in + a.packets_out)))
        });
        flows.truncate(max_flows);

        // Deltas de contadores de regras `nft` (soma regras com mesmo `rule_id`, ex.: dual-stack).
        let mut curr_rules: HashMap<String, (u64, u64)> =
            HashMap::with_capacity(sample.rule_counters.len());
        for c in &sample.rule_counters {
            let entry = curr_rules.entry(c.rule_id.clone()).or_insert((0, 0));
            entry.0 = entry.0.saturating_add(c.packets);
            entry.1 = entry.1.saturating_add(c.bytes);
        }

        let mut rule_counters = Vec::new();
        if !is_baseline {
            for (rule_id, &(pkts, bytes)) in &curr_rules {
                let (d_pkts, d_bytes) = match self.prev_rules.get(rule_id) {
                    Some(&(prev_p, prev_b)) => (
                        monotonic_delta(pkts, prev_p),
                        monotonic_delta(bytes, prev_b),
                    ),
                    None => (pkts, bytes),
                };
                if d_pkts > 0 || d_bytes > 0 {
                    rule_counters.push(AgentRuleCounterSample {
                        rule_id: rule_id.clone(),
                        packets: d_pkts,
                        bytes: d_bytes,
                    });
                }
            }
            rule_counters.sort_by(|a, b| a.rule_id.cmp(&b.rule_id));
        }

        let (dropped_packets, rejected_packets, invalid_packets) = if is_baseline {
            (0, 0, 0)
        } else {
            (
                monotonic_delta(
                    sample.verdict_counters.dropped_packets,
                    self.prev_verdicts.dropped_packets,
                ),
                monotonic_delta(
                    sample.verdict_counters.rejected_packets,
                    self.prev_verdicts.rejected_packets,
                ),
                monotonic_delta(
                    sample.verdict_counters.invalid_packets,
                    self.prev_verdicts.invalid_packets,
                ),
            )
        };

        self.initialized = true;
        self.prev_flows = next_flows;
        self.prev_rules = curr_rules;
        self.prev_verdicts = sample.verdict_counters;

        TrafficSampleDelta {
            flows,
            rule_counters,
            allowed_bytes,
            allowed_packets,
            dropped_packets,
            rejected_packets,
            invalid_packets,
            syn_packets,
            udp_packets,
            icmp_packets,
            new_conns,
        }
    }
}

fn monotonic_delta(curr: u64, prev: u64) -> u64 {
    if curr >= prev {
        curr - prev
    } else {
        // Contador foi zerado (ex.: flush/reload da tabela ou reuso de tupla).
        curr
    }
}

/// Limite máximo de linhas lidas por amostra para proteger CPU/memória do host.
pub const MAX_CONNTRACK_SAMPLE_LINES: usize = 4_000;

/// Parser puro de `/proc/net/nf_conntrack` (IPv4 e IPv6, com e sem `nf_conntrack_acct`).
#[must_use]
pub fn parse_proc_nf_conntrack(raw: &str, max_entries: usize) -> (Vec<ConntrackEntrySample>, bool) {
    let mut entries = Vec::new();
    let mut has_accounting = false;

    for line in raw.lines().take(max_entries) {
        let tokens: Vec<&str> = line.split_whitespace().collect();
        if tokens.len() < 6 {
            continue;
        }
        // Formato padrão Linux:
        // ipv4 2 tcp 6 431999 ESTABLISHED src=10.0.0.2 dst=1.1.1.1 sport=51234 dport=443 packets=10 bytes=1500 src=1.1.1.1 dst=10.0.0.2 sport=443 dport=51234 packets=12 bytes=8400 [ASSURED] ...
        let proto = tokens[2].to_ascii_lowercase();
        let mut state = None;
        let mut src_ips = Vec::new();
        let mut dst_ips = Vec::new();
        let mut sports = Vec::new();
        let mut dports = Vec::new();
        let mut bytes = Vec::new();
        let mut packets = Vec::new();

        for &tok in &tokens[4..] {
            if let Some((k, v)) = tok.split_once('=') {
                match k {
                    "src" => src_ips.push(v.to_string()),
                    "dst" => dst_ips.push(v.to_string()),
                    "sport" => {
                        if let Ok(p) = v.parse::<u16>() {
                            sports.push(p);
                        }
                    }
                    "dport" => {
                        if let Ok(p) = v.parse::<u16>() {
                            dports.push(p);
                        }
                    }
                    "bytes" => {
                        if let Ok(b) = v.parse::<u64>() {
                            has_accounting = true;
                            bytes.push(b);
                        }
                    }
                    "packets" => {
                        if let Ok(p) = v.parse::<u64>() {
                            packets.push(p);
                        }
                    }
                    _ => {}
                }
            } else if state.is_none()
                && !tok.starts_with('[')
                && tok.chars().all(|c| c.is_ascii_uppercase() || c == '_')
            {
                state = Some(tok.to_string());
            }
        }

        let (Some(src_ip), Some(dst_ip)) = (src_ips.first().cloned(), dst_ips.first().cloned())
        else {
            continue;
        };

        entries.push(ConntrackEntrySample {
            proto,
            state,
            src_ip,
            dst_ip,
            src_port: sports.first().copied(),
            dst_port: dports.first().copied(),
            reply_src_ip: src_ips.get(1).cloned(),
            reply_src_port: sports.get(1).copied(),
            bytes_orig: bytes.first().copied(),
            packets_orig: packets.first().copied(),
            bytes_reply: bytes.get(1).copied(),
            packets_reply: packets.get(1).copied(),
        });
    }

    (entries, has_accounting)
}

/// Coleta uma amostra ao vivo do host (conntrack local + contadores `nft`).
pub async fn collect_local_sample(
    runner: &dyn crate::agent::nft_runner::NftRunner,
) -> AgentFirewallTrafficSample {
    let (entries, conntrack_accounting, conntrack_max) = tokio::task::spawn_blocking(|| {
        #[cfg(target_os = "linux")]
        {
            let raw = std::fs::read_to_string("/proc/net/nf_conntrack").unwrap_or_default();
            let (entries, acct) = parse_proc_nf_conntrack(&raw, MAX_CONNTRACK_SAMPLE_LINES);
            let max = std::fs::read_to_string("/proc/sys/net/netfilter/nf_conntrack_max")
                .ok()
                .and_then(|s| s.trim().parse::<u32>().ok());
            (entries, acct, max)
        }
        #[cfg(not(target_os = "linux"))]
        {
            (Vec::new(), false, None)
        }
    })
    .await
    .unwrap_or_default();

    let (rule_counters, verdict_counters) = runner
        .list_managed_table_json()
        .await
        .ok()
        .and_then(|j| parse_nft_json(&j).ok())
        .map(|d| (extract_rule_counters(&d), extract_verdict_counters(&d)))
        .unwrap_or_default();

    let active_conns = u32::try_from(entries.len()).unwrap_or(u32::MAX);
    AgentFirewallTrafficSample {
        conntrack_accounting,
        active_conns,
        conntrack_max,
        entries,
        rule_counters,
        verdict_counters,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parseia_conntrack_com_accounting_e_nat_reply() {
        let sample = "ipv4     2 tcp      6 431999 ESTABLISHED src=198.51.100.5 dst=203.0.113.10 sport=54321 dport=8443 packets=15 bytes=2400 src=10.20.0.50 dst=198.51.100.5 sport=443 dport=54321 packets=20 bytes=18000 [ASSURED] mark=0 use=1\n";
        let (entries, acct) = parse_proc_nf_conntrack(sample, 100);
        assert!(acct);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].proto, "tcp");
        assert_eq!(entries[0].state.as_deref(), Some("ESTABLISHED"));
        assert_eq!(entries[0].dst_port, Some(8443));
        assert_eq!(entries[0].reply_src_ip.as_deref(), Some("10.20.0.50"));
        assert_eq!(entries[0].reply_src_port, Some(443));
        assert_eq!(entries[0].bytes_orig, Some(2400));
        assert_eq!(entries[0].bytes_reply, Some(18000));
    }

    #[test]
    fn detecta_ausencia_de_accounting() {
        let sample = "ipv4     2 udp      17 29 src=10.0.0.5 dst=1.1.1.1 sport=51000 dport=53 src=1.1.1.1 dst=10.0.0.5 sport=53 dport=51000 [ASSURED] mark=0 use=1\n";
        let (entries, acct) = parse_proc_nf_conntrack(sample, 100);
        assert!(!acct);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].bytes_orig, None);
    }

    #[test]
    fn delta_tracker_emite_deltas_reais_e_trata_reset_de_contadores() {
        let mut tracker = TrafficDeltaTracker::new();
        let flow_a = ConntrackEntrySample {
            proto: "udp".into(),
            state: None,
            src_ip: "10.0.0.5".into(),
            dst_ip: "1.1.1.1".into(),
            src_port: Some(50000),
            dst_port: Some(53),
            reply_src_ip: Some("1.1.1.1".into()),
            reply_src_port: Some(53),
            bytes_orig: Some(10_000),
            packets_orig: Some(100),
            bytes_reply: Some(20_000),
            packets_reply: Some(120),
        };
        let s1 = AgentFirewallTrafficSample {
            conntrack_accounting: true,
            active_conns: 1,
            conntrack_max: Some(65_536),
            entries: vec![flow_a.clone()],
            rule_counters: vec![RuleCounter {
                rule_id: "r1".into(),
                packets: 500,
                bytes: 50_000,
            }],
            verdict_counters: VerdictCounters {
                dropped_packets: 200,
                rejected_packets: 10,
                invalid_packets: 5,
            },
        };

        // Tick 1: baseline não despeja histórico acumulado.
        let d1 = tracker.compute_delta(&s1, 50);
        assert_eq!(d1.allowed_bytes, 0);
        assert_eq!(d1.allowed_packets, 0);
        assert_eq!(d1.dropped_packets, 0);
        assert!(d1.rule_counters.is_empty());

        // Tick 2: fluxo existente cresce + novo fluxo SYN aparece + contadores avançam.
        let mut flow_a2 = flow_a;
        flow_a2.bytes_orig = Some(10_400);
        flow_a2.packets_orig = Some(104);
        flow_a2.bytes_reply = Some(20_600);
        flow_a2.packets_reply = Some(126);
        let flow_syn = ConntrackEntrySample {
            proto: "tcp".into(),
            state: Some("SYN_SENT".into()),
            src_ip: "198.51.100.9".into(),
            dst_ip: "10.0.0.2".into(),
            src_port: Some(44444),
            dst_port: Some(22),
            reply_src_ip: None,
            reply_src_port: None,
            bytes_orig: Some(180),
            packets_orig: Some(3),
            bytes_reply: Some(0),
            packets_reply: Some(0),
        };
        let s2 = AgentFirewallTrafficSample {
            conntrack_accounting: true,
            active_conns: 2,
            conntrack_max: Some(65_536),
            entries: vec![flow_a2, flow_syn],
            rule_counters: vec![RuleCounter {
                rule_id: "r1".into(),
                packets: 507,
                bytes: 50_900,
            }],
            verdict_counters: VerdictCounters {
                dropped_packets: 204,
                rejected_packets: 12,
                invalid_packets: 6,
            },
        };
        let d2 = tracker.compute_delta(&s2, 50);
        assert_eq!(d2.allowed_bytes, 400 + 600 + 180);
        assert_eq!(d2.allowed_packets, 4 + 6 + 3);
        assert_eq!(d2.udp_packets, 10);
        assert_eq!(d2.syn_packets, 3);
        assert_eq!(d2.new_conns, 1);
        assert_eq!(d2.dropped_packets, 4);
        assert_eq!(d2.rejected_packets, 2);
        assert_eq!(d2.invalid_packets, 1);
        assert_eq!(d2.rule_counters.len(), 1);
        assert_eq!(d2.rule_counters[0].packets, 7);
        assert_eq!(d2.rule_counters[0].bytes, 900);

        // Tick 3: contadores zeram após reload da tabela (`curr < prev`) → usa `curr`.
        let s3 = AgentFirewallTrafficSample {
            conntrack_accounting: true,
            active_conns: 0,
            conntrack_max: Some(65_536),
            entries: Vec::new(),
            rule_counters: vec![RuleCounter {
                rule_id: "r1".into(),
                packets: 2,
                bytes: 160,
            }],
            verdict_counters: VerdictCounters {
                dropped_packets: 1,
                rejected_packets: 0,
                invalid_packets: 0,
            },
        };
        let d3 = tracker.compute_delta(&s3, 50);
        assert_eq!(d3.rule_counters[0].packets, 2);
        assert_eq!(d3.dropped_packets, 1);
    }
}
