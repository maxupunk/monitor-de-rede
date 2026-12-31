//! Executor nativo de `nft` no `netmonitor-agent` (**zero shell**).
//!
//! Toda interação com o kernel passa por `tokio::process::Command::new("nft")`
//! com argumentos estruturados fixos ou script validado via `stdin`.

use std::{net::IpAddr, process::Stdio};

use async_trait::async_trait;
use tokio::io::AsyncWriteExt;

use crate::{
    driver::TargetEnvironmentMeta,
    model::{IpFamily, QuickBlockDirection},
};

/// Mapeia `(family, direction)` exclusivamente aos 4 sets fixos da tabela
/// `inet netmonitor_fw` (enum fechado — a central nunca envia `set_name` livre).
#[must_use]
pub const fn quick_block_set_name(
    family: IpFamily,
    direction: QuickBlockDirection,
) -> Option<&'static str> {
    match (family, direction) {
        (IpFamily::Ipv4, QuickBlockDirection::Ingress) => Some("nm_quick_block_in_v4"),
        (IpFamily::Ipv6, QuickBlockDirection::Ingress) => Some("nm_quick_block_in_v6"),
        (IpFamily::Ipv4, QuickBlockDirection::Egress) => Some("nm_quick_block_out_v4"),
        (IpFamily::Ipv6, QuickBlockDirection::Egress) => Some("nm_quick_block_out_v6"),
        (IpFamily::Any, _) => None,
    }
}

/// Valida e normaliza um IP ou CIDR antes de passá-lo para `nft add/delete element`.
///
/// # Errors
///
/// Endereço inválido ou incompatível com `family`.
pub fn validate_quick_block_element(family: IpFamily, raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if let Ok(net) = trimmed.parse::<ipnet::IpNet>() {
        let matches = matches!(
            (family, net),
            (IpFamily::Ipv4, ipnet::IpNet::V4(_)) | (IpFamily::Ipv6, ipnet::IpNet::V6(_))
        );
        if !matches {
            return Err(format!(
                "CIDR '{trimmed}' incompatível com a família {family:?}"
            ));
        }
        return Ok(net.to_string());
    }
    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        let matches = matches!(
            (family, ip),
            (IpFamily::Ipv4, IpAddr::V4(_)) | (IpFamily::Ipv6, IpAddr::V6(_))
        );
        if !matches {
            return Err(format!(
                "IP '{trimmed}' incompatível com a família {family:?}"
            ));
        }
        return Ok(ip.to_string());
    }
    Err(format!("elemento de bloqueio inválido: '{trimmed}'"))
}

/// Porta testável do binário `nft` e inspeção do host no agente.
#[async_trait]
pub trait NftRunner: Send + Sync {
    async fn probe_environment(&self) -> TargetEnvironmentMeta;
    async fn list_ruleset_json(&self) -> Result<String, String>;
    async fn list_managed_table_json(&self) -> Result<String, String>;
    async fn list_managed_table_text(&self) -> Result<Option<String>, String>;
    async fn check_script(&self, script: &str) -> Result<(), String>;
    async fn apply_script(&self, script: &str) -> Result<(), String>;
    async fn mutate_quick_block(
        &self,
        family: IpFamily,
        direction: QuickBlockDirection,
        element: &str,
        timeout_secs: Option<u32>,
        remove: bool,
    ) -> Result<(), String>;
}

/// Implementação real que invoca o binário `nft` diretamente (sem `sh -c`).
#[derive(Debug, Clone, Default)]
pub struct SystemNftRunner {
    nft_bin: String,
}

impl SystemNftRunner {
    #[must_use]
    pub fn new() -> Self {
        Self {
            nft_bin: std::env::var("AGENT_NFT_BIN").unwrap_or_else(|_| "nft".into()),
        }
    }

    async fn run_args(&self, args: &[&str], stdin_data: Option<&str>) -> Result<String, String> {
        let mut cmd = tokio::process::Command::new(&self.nft_bin);
        cmd.args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .stdin(if stdin_data.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            });

        let mut child = cmd
            .spawn()
            .map_err(|error| format!("falha ao executar '{}': {error}", self.nft_bin))?;

        if let Some(data) = stdin_data {
            if let Some(mut stdin) = child.stdin.take() {
                stdin
                    .write_all(data.as_bytes())
                    .await
                    .map_err(|error| format!("falha ao escrever stdin para nft: {error}"))?;
            }
        }

        let output = child
            .wait_with_output()
            .await
            .map_err(|error| format!("falha aguardando nft: {error}"))?;

        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout).into_owned())
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
            Err(if stderr.is_empty() { stdout } else { stderr })
        }
    }
}

#[async_trait]
impl NftRunner for SystemNftRunner {
    async fn probe_environment(&self) -> TargetEnvironmentMeta {
        let nft_version = self
            .run_args(&["--version"], None)
            .await
            .ok()
            .map(|s| s.trim().to_string());
        let in_container = detect_in_container();
        let has_cap_net_admin = detect_cap_net_admin();
        let interfaces = detect_interfaces();
        let wireguard_interfaces = interfaces
            .iter()
            .filter(|i| i.starts_with("wg"))
            .cloned()
            .collect();
        let isolated_netns = in_container && detect_isolated_netns(&interfaces);
        let active_managers = detect_active_managers();
        let docker_detected = interfaces
            .iter()
            .any(|i| crate::drivers::nftables::coexistence::is_container_interface(i));

        TargetEnvironmentMeta {
            firewall_backend_version: nft_version,
            interfaces,
            docker_detected,
            wireguard_interfaces,
            active_managers,
            in_container,
            isolated_netns,
            has_cap_net_admin,
            ipv6_enabled: detect_ipv6_enabled(),
            ..Default::default()
        }
    }

    async fn list_ruleset_json(&self) -> Result<String, String> {
        self.run_args(&["-j", "list", "ruleset"], None).await
    }

    async fn list_managed_table_json(&self) -> Result<String, String> {
        match self
            .run_args(&["-j", "list", "table", "inet", "netmonitor_fw"], None)
            .await
        {
            Ok(out) => Ok(out),
            Err(err) if err.contains("No such file or directory") => Ok("{\"nftables\":[]}".into()),
            Err(err) => Err(err),
        }
    }

    async fn list_managed_table_text(&self) -> Result<Option<String>, String> {
        match self
            .run_args(&["list", "table", "inet", "netmonitor_fw"], None)
            .await
        {
            Ok(out) => Ok(Some(out)),
            Err(err) if err.contains("No such file or directory") => Ok(None),
            Err(err) => Err(err),
        }
    }

    async fn check_script(&self, script: &str) -> Result<(), String> {
        self.run_args(&["-c", "-f", "-"], Some(script))
            .await
            .map(|_| ())
    }

    async fn apply_script(&self, script: &str) -> Result<(), String> {
        self.run_args(&["-f", "-"], Some(script)).await.map(|_| ())
    }

    async fn mutate_quick_block(
        &self,
        family: IpFamily,
        direction: QuickBlockDirection,
        element: &str,
        timeout_secs: Option<u32>,
        remove: bool,
    ) -> Result<(), String> {
        let set_name = quick_block_set_name(family, direction)
            .ok_or_else(|| format!("família inválida para quick_block: {family:?}"))?;
        let normalized = validate_quick_block_element(family, element)?;
        let op = if remove { "delete" } else { "add" };
        let elem_expr = if !remove {
            match timeout_secs {
                Some(secs) if secs > 0 => format!("{{ {normalized} timeout {secs}s }}"),
                _ => format!("{{ {normalized} }}"),
            }
        } else {
            format!("{{ {normalized} }}")
        };

        self.run_args(
            &[op, "element", "inet", "netmonitor_fw", set_name, &elem_expr],
            None,
        )
        .await
        .map(|_| ())
    }
}

/// Detecta `CAP_NET_ADMIN` (bit 12) no `CapEff` de `/proc/self/status` no Linux.
#[must_use]
pub fn parse_cap_net_admin_from_proc_status(status: &str) -> bool {
    const CAP_NET_ADMIN_BIT: u64 = 12;
    for line in status.lines() {
        if let Some(hex_val) = line.strip_prefix("CapEff:") {
            if let Ok(mask) = u64::from_str_radix(hex_val.trim(), 16) {
                return (mask & (1u64 << CAP_NET_ADMIN_BIT)) != 0;
            }
        }
    }
    false
}

fn detect_cap_net_admin() -> bool {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string("/proc/self/status")
            .map(|s| parse_cap_net_admin_from_proc_status(&s))
            .unwrap_or(false)
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

fn detect_in_container() -> bool {
    #[cfg(target_os = "linux")]
    {
        std::path::Path::new("/.dockerenv").exists()
            || std::path::Path::new("/run/.containerenv").exists()
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

/// Heurística segura: em container, se só há `lo` e 1 `eth0` virtual sem `network_mode: host`
/// (ou variável `AGENT_NETNS_MODE!=host` / sem `/run/systemd/system`), considera netns isolado.
fn detect_isolated_netns(interfaces: &[String]) -> bool {
    if std::env::var("AGENT_HOST_NETNS").is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true")) {
        return false;
    }
    // Se estamos em container e não enxergamos systemd do host nem múltiplas interfaces físicas,
    // assumimos netns isolado por segurança (fail-closed contra alterar netns do container).
    let has_host_markers = std::path::Path::new("/run/systemd/system").exists();
    let non_lo_count = interfaces.iter().filter(|i| i.as_str() != "lo").count();
    !has_host_markers && non_lo_count <= 2
}

fn detect_interfaces() -> Vec<String> {
    #[cfg(target_os = "linux")]
    {
        let mut out = Vec::new();
        if let Ok(entries) = std::fs::read_dir("/sys/class/net") {
            for entry in entries.flatten() {
                if let Some(name) = entry.file_name().to_str() {
                    out.push(name.to_string());
                }
            }
        }
        out.sort();
        out
    }
    #[cfg(not(target_os = "linux"))]
    {
        Vec::new()
    }
}

fn detect_ipv6_enabled() -> bool {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string("/proc/sys/net/ipv6/conf/all/disable_ipv6")
            .map(|s| s.trim() == "0")
            .unwrap_or(true)
    }
    #[cfg(not(target_os = "linux"))]
    {
        true
    }
}

fn detect_active_managers() -> Vec<String> {
    #[cfg(target_os = "linux")]
    {
        let mut out = Vec::new();
        if std::path::Path::new("/run/firewalld.pid").exists() {
            out.push("firewalld".into());
        }
        if std::fs::read_to_string("/etc/ufw/ufw.conf")
            .is_ok_and(|c| c.lines().any(|l| l.trim() == "ENABLED=yes"))
        {
            out.push("ufw".into());
        }
        if std::fs::read_to_string("/proc/net/ip_tables_names").is_ok_and(|c| !c.trim().is_empty())
        {
            out.push("iptables-legacy".into());
        }
        out
    }
    #[cfg(not(target_os = "linux"))]
    {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quick_block_set_name_e_enum_fechado() {
        assert_eq!(
            quick_block_set_name(IpFamily::Ipv4, QuickBlockDirection::Ingress),
            Some("nm_quick_block_in_v4")
        );
        assert_eq!(
            quick_block_set_name(IpFamily::Ipv6, QuickBlockDirection::Egress),
            Some("nm_quick_block_out_v6")
        );
        assert_eq!(
            quick_block_set_name(IpFamily::Any, QuickBlockDirection::Ingress),
            None
        );
    }

    #[test]
    fn valida_elemento_quick_block_contra_injecao_e_familia_trocada() {
        assert_eq!(
            validate_quick_block_element(IpFamily::Ipv4, "203.0.113.5/32").as_deref(),
            Ok("203.0.113.5/32")
        );
        assert!(validate_quick_block_element(IpFamily::Ipv4, "2001:db8::1").is_err());
        assert!(
            validate_quick_block_element(IpFamily::Ipv4, "1.2.3.4 }; flush ruleset; #").is_err()
        );
    }

    #[test]
    fn parse_cap_net_admin_bit_12() {
        // Bit 12 = 0x1000
        assert!(parse_cap_net_admin_from_proc_status(
            "Name:\tnetmonitor-agent\nCapEff:\t0000000000001000\n"
        ));
        assert!(!parse_cap_net_admin_from_proc_status(
            "Name:\tnetmonitor-agent\nCapEff:\t0000000000000000\n"
        ));
    }
}
