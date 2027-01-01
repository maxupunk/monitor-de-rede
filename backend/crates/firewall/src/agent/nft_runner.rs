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
        let iface_meta = detect_interfaces_meta();
        let interfaces: Vec<String> = iface_meta.iter().map(|m| m.name.clone()).collect();
        let wireguard_interfaces = interfaces
            .iter()
            .filter(|i| i.starts_with("wg"))
            .cloned()
            .collect();
        let isolated_netns = in_container && detect_isolated_netns(&iface_meta);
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

        match self
            .run_args(
                &[op, "element", "inet", "netmonitor_fw", set_name, &elem_expr],
                None,
            )
            .await
        {
            Ok(_) => Ok(()),
            Err(err) if remove && is_nft_missing_element_error(&err) => Ok(()),
            Err(err) => Err(err),
        }
    }
}

/// Reconhece erro idempotente do `nft delete element` quando o elemento já expirou
/// por TTL ou foi limpo em um `flush table` anterior.
#[must_use]
pub fn is_nft_missing_element_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("no such file or directory") || lower.contains("does not exist")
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

/// Metadados sysfs de uma interface de rede Linux para detecção confiável de netns isolado.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetIfaceMeta {
    pub name: String,
    pub ifindex: Option<u32>,
    pub iflink: Option<u32>,
    pub has_device_dir: bool,
}

/// Determina de forma pura e fail-closed se um container está em namespace de rede isolado.
///
/// - `AGENT_HOST_NETNS=1|true` libera explicitamente (`false`);
/// - `AGENT_HOST_NETNS=0|false` força isolado (`true`);
/// - Em `network_mode: host` (mesmo em VPS com 1–2 NICs), pelo menos uma interface não-`lo`
///   expõe `/sys/class/net/<iface>/device` (NIC física/virtio) ou possui `ifindex == iflink`
///   (não é `veth` apontando para outro namespace);
/// - Em container com netns isolado (mesmo ligado a 3+ redes Docker), todas as interfaces
///   não-`lo` são `veth` cujo `iflink` aponta para fora do netns local (`iflink != ifindex`
///   e ausente dos `ifindex` locais) e sem diretório `device` -> retorna `true`.
#[must_use]
pub fn is_isolated_netns_from_meta(
    host_netns_env: Option<&str>,
    has_systemd_host: bool,
    ifaces: &[NetIfaceMeta],
) -> bool {
    if let Some(val) = host_netns_env {
        let trimmed = val.trim();
        if trimmed == "1" || trimmed.eq_ignore_ascii_case("true") {
            return false;
        }
        if trimmed == "0" || trimmed.eq_ignore_ascii_case("false") {
            return true;
        }
    }
    if has_systemd_host {
        return false;
    }

    let non_lo: Vec<&NetIfaceMeta> = ifaces.iter().filter(|i| i.name != "lo").collect();
    if non_lo.is_empty() {
        return true;
    }

    let local_ifindexes: std::collections::HashSet<u32> =
        ifaces.iter().filter_map(|i| i.ifindex).collect();

    let has_host_level_iface = non_lo.iter().any(|iface| {
        if iface.has_device_dir {
            return true;
        }
        match (iface.ifindex, iface.iflink) {
            // NIC/bridge/tunnel local ao próprio namespace (não-veth cruzando netns).
            (Some(idx), Some(link)) if idx == link => true,
            // Subinterface (VLAN/macvlan) vinculada a uma interface existente neste mesmo netns.
            (Some(_), Some(link)) => local_ifindexes.contains(&link),
            _ => false,
        }
    });

    !has_host_level_iface
}

fn detect_isolated_netns(ifaces: &[NetIfaceMeta]) -> bool {
    let env_val = std::env::var("AGENT_HOST_NETNS").ok();
    let has_systemd_host = std::path::Path::new("/run/systemd/system").exists();
    is_isolated_netns_from_meta(env_val.as_deref(), has_systemd_host, ifaces)
}

fn detect_interfaces_meta() -> Vec<NetIfaceMeta> {
    #[cfg(target_os = "linux")]
    {
        let mut out = Vec::new();
        if let Ok(entries) = std::fs::read_dir("/sys/class/net") {
            for entry in entries.flatten() {
                let Some(name) = entry.file_name().to_str().map(String::from) else {
                    continue;
                };
                let base = entry.path();
                let ifindex = std::fs::read_to_string(base.join("ifindex"))
                    .ok()
                    .and_then(|s| s.trim().parse::<u32>().ok());
                let iflink = std::fs::read_to_string(base.join("iflink"))
                    .ok()
                    .and_then(|s| s.trim().parse::<u32>().ok());
                let has_device_dir = base.join("device").exists();
                out.push(NetIfaceMeta {
                    name,
                    ifindex,
                    iflink,
                    has_device_dir,
                });
            }
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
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

    #[test]
    fn quick_block_remove_identifica_erro_idempotente_de_elemento_ausente() {
        assert!(is_nft_missing_element_error(
            "Error: Could not process rule: No such file or directory"
        ));
        assert!(is_nft_missing_element_error(
            "Error: Element 203.0.113.5 does not exist"
        ));
        assert!(!is_nft_missing_element_error(
            "Error: Operation not permitted"
        ));
    }

    #[test]
    fn detecta_netns_isolado_sem_falso_positivo_em_vps_nem_falso_negativo_multi_bridge() {
        let lo = NetIfaceMeta {
            name: "lo".into(),
            ifindex: Some(1),
            iflink: Some(1),
            has_device_dir: false,
        };
        // VPS com 1 NIC física em `network_mode: host` (sem /run/systemd/system): NÃO isolado.
        let vps_host = vec![
            lo.clone(),
            NetIfaceMeta {
                name: "eth0".into(),
                ifindex: Some(2),
                iflink: Some(2),
                has_device_dir: true,
            },
        ];
        assert!(!is_isolated_netns_from_meta(None, false, &vps_host));

        // Container isolado conectado a 3 redes Docker (3 veths apontando para host netns): ISOLADO.
        let multi_bridge_container = vec![
            lo.clone(),
            NetIfaceMeta {
                name: "eth0".into(),
                ifindex: Some(14),
                iflink: Some(15),
                has_device_dir: false,
            },
            NetIfaceMeta {
                name: "eth1".into(),
                ifindex: Some(16),
                iflink: Some(17),
                has_device_dir: false,
            },
            NetIfaceMeta {
                name: "eth2".into(),
                ifindex: Some(18),
                iflink: Some(19),
                has_device_dir: false,
            },
        ];
        assert!(is_isolated_netns_from_meta(
            None,
            false,
            &multi_bridge_container
        ));

        // Container `--network=none` (só `lo`): ISOLADO.
        assert!(is_isolated_netns_from_meta(None, false, &[lo]));

        // Override explícito por variável de ambiente.
        assert!(!is_isolated_netns_from_meta(
            Some("true"),
            false,
            &multi_bridge_container
        ));
        assert!(is_isolated_netns_from_meta(Some("false"), true, &vps_host));
    }
}
