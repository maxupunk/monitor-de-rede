//! Amostrador leve de tráfego do firewall no `netmonitor-agent`:
//! lê `/proc/net/nf_conntrack` + contadores `nft -j list table inet netmonitor_fw`
//! para alimentar os eventos ao vivo (`SetFirewallLive`) e rollups de 1 minuto.

use serde::{Deserialize, Serialize};

use crate::{
    driver::RuleCounter,
    drivers::nftables::parser::{extract_rule_counters, parse_nft_json},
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

    let rule_counters = runner
        .list_managed_table_json()
        .await
        .ok()
        .and_then(|j| parse_nft_json(&j).ok())
        .map(|d| extract_rule_counters(&d))
        .unwrap_or_default();

    let active_conns = u32::try_from(entries.len()).unwrap_or(u32::MAX);
    AgentFirewallTrafficSample {
        conntrack_accounting,
        active_conns,
        conntrack_max,
        entries,
        rule_counters,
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
}
