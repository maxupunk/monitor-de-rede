//! Adapter FDB somente-leitura para MikroTik RouterOS via [`DeviceTransport`].
//!
//! Além da `BRIDGE-MIB`/`Q-BRIDGE-MIB` (já coberta por [`super::snmp_adapter`]
//! quando o SNMP da bridge está ativo no RouterOS), este adapter lê diretamente
//! `/interface bridge host print terse without-paging` por SSH (central ou
//! agente remoto via `Command::DeviceIo`), respeitando ADR 012 e ADR 016.

use std::collections::BTreeMap;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use loco_rs::app::AppContext;
use netmonitor_core::{
    devices::access::DedicatedPlatform,
    models::devices,
    shared::errors::{AppError, AppResult},
};

use super::{
    normalize_unicast_mac, FdbCollectorAdapter, FdbObservation, FdbPortRef, FdbSourceKind,
};
use crate::plugins::{
    dedicated_access::suggested_platform,
    transport::{DeviceIoCall, DeviceIoReply, DeviceTransport, Endpoint, Login},
};

pub const MIKROTIK_OWNED_SOURCES: &[FdbSourceKind] = &[FdbSourceKind::MikrotikSsh];

const SSH_FDB_TIMEOUT_MS: u64 = 8_000;

/// Comando estritamente somente-leitura compatível com RouterOS 6 e 7.
pub const MIKROTIK_FDB_COMMAND: &str = "/interface bridge host print terse without-paging";

/// Verifica se o equipamento é MikroTik / RouterOS.
#[must_use]
pub fn is_mikrotik_device(device: &devices::Model) -> bool {
    suggested_platform(device) == Some(DedicatedPlatform::Mikrotik)
}

/// Divide uma linha `terse` do RouterOS preservando valores entre aspas.
fn split_terse_tokens(line: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => in_quotes = !in_quotes,
            '\\' if in_quotes => {
                if let Some(escaped) = chars.next() {
                    current.push(escaped);
                }
            }
            c if c.is_whitespace() && !in_quotes => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            other => current.push(other),
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

/// Interpreta uma linha `terse` (`/interface bridge host print terse without-paging`).
fn parse_terse_line(
    line: &str,
    source_device_id: i64,
    observed_at: DateTime<Utc>,
) -> Option<FdbObservation> {
    let tokens = split_terse_tokens(line);
    if tokens.is_empty() {
        return None;
    }

    let mut flags = String::new();
    let mut fields = BTreeMap::<String, String>::new();
    let mut seen_kv = false;

    for (index, token) in tokens.iter().enumerate() {
        if let Some((key, value)) = token.split_once('=') {
            seen_kv = true;
            fields.insert(key.to_ascii_lowercase(), value.to_owned());
        } else if !seen_kv && index > 0 {
            flags.push_str(token);
        }
    }
    if !seen_kv {
        return None;
    }

    // Descarta entradas locais (`L`), desativadas (`X`) ou inválidas (`I`).
    if flags.contains('L') || flags.contains('X') || flags.contains('I') {
        return None;
    }
    let is_yes = |key: &str| {
        fields
            .get(key)
            .is_some_and(|value| value.eq_ignore_ascii_case("yes") || value == "true")
    };
    if is_yes("local") || is_yes("disabled") || is_yes("invalid") {
        return None;
    }

    let raw_mac = fields.get("mac-address")?;
    let mac_address = normalize_unicast_mac(raw_mac)?;

    // RouterOS 7 usa `on-interface=...`; RouterOS 6 usa `interface=...`.
    let interface_name = fields
        .get("on-interface")
        .or_else(|| fields.get("interface"))
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())?
        .to_owned();

    // Ignora entradas ligadas à própria interface bridge (master local).
    if fields
        .get("bridge")
        .is_some_and(|bridge| bridge.eq_ignore_ascii_case(&interface_name))
    {
        return None;
    }

    let vlan_id = fields
        .get("vid")
        .and_then(|value| value.parse::<i32>().ok())
        .filter(|vlan| *vlan > 0 && *vlan <= 4094);

    Some(FdbObservation {
        source_device_id,
        mac_address,
        port: FdbPortRef {
            interface_id: None,
            interface_name: Some(interface_name),
            if_index: None,
            bridge_port: None,
        },
        vlan_id,
        source_kind: FdbSourceKind::MikrotikSsh,
        observed_at,
    })
}

/// Fallback para saída tabular clássica (`/interface bridge host print without-paging`).
fn parse_tabular_line(
    line: &str,
    source_device_id: i64,
    observed_at: DateTime<Utc>,
) -> Option<FdbObservation> {
    let tokens: Vec<&str> = line.split_whitespace().collect();
    if tokens.len() < 4 || tokens[0].parse::<u32>().is_err() {
        return None;
    }
    // Encontra o token do MAC.
    let mac_pos = tokens
        .iter()
        .position(|token| normalize_unicast_mac(token).is_some())?;
    let flags: String = tokens[1..mac_pos].concat();
    if flags.contains('L') || flags.contains('X') || flags.contains('I') {
        return None;
    }
    let mac_address = normalize_unicast_mac(tokens[mac_pos])?;
    let rest = &tokens[mac_pos + 1..];
    if rest.is_empty() {
        return None;
    }
    // Em RouterOS 7 a coluna VID opcional vem antes de ON-INTERFACE e BRIDGE.
    let (vlan_id, iface_idx) = match rest[0].parse::<i32>() {
        Ok(vid) if (1..=4094).contains(&vid) && rest.len() >= 2 => (Some(vid), 1),
        _ => (None, 0),
    };
    let interface_name = rest.get(iface_idx)?.to_owned();
    let bridge_name = rest.get(iface_idx + 1).copied();
    if bridge_name.is_some_and(|bridge| bridge.eq_ignore_ascii_case(interface_name)) {
        return None;
    }
    Some(FdbObservation {
        source_device_id,
        mac_address,
        port: FdbPortRef {
            interface_id: None,
            interface_name: Some(interface_name.to_owned()),
            if_index: None,
            bridge_port: None,
        },
        vlan_id,
        source_kind: FdbSourceKind::MikrotikSsh,
        observed_at,
    })
}

/// Interpreta a saída de `/interface bridge host print` (terse ou tabular)
/// para RouterOS 6 e 7. Puro: sem transporte.
#[must_use]
pub fn parse_mikrotik_bridge_hosts(
    output: &str,
    source_device_id: i64,
    observed_at: DateTime<Utc>,
) -> Vec<FdbObservation> {
    let mut dedup = BTreeMap::<(String, String), FdbObservation>::new();
    for line in output.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty()
            || trimmed.starts_with("Flags:")
            || trimmed.starts_with('#')
            || trimmed.starts_with("Columns:")
        {
            continue;
        }
        let parsed = if trimmed.contains("mac-address=") {
            parse_terse_line(trimmed, source_device_id, observed_at)
        } else {
            parse_tabular_line(trimmed, source_device_id, observed_at)
        };
        if let Some(entry) = parsed {
            let port_key = entry
                .port
                .interface_name
                .as_deref()
                .unwrap_or_default()
                .to_ascii_lowercase();
            let key = (entry.mac_address.clone(), port_key);
            match dedup.get(&key) {
                Some(existing) if existing.vlan_id.is_some() && entry.vlan_id.is_none() => {}
                _ => {
                    dedup.insert(key, entry);
                }
            }
        }
    }
    dedup.into_values().collect()
}

/// Executa a coleta RouterOS FDB usando um [`DeviceTransport`] injetado.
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
            command: MIKROTIK_FDB_COMMAND.to_owned(),
            timeout_ms: SSH_FDB_TIMEOUT_MS,
        })
        .await?;
    let DeviceIoReply::Exec { stdout, .. } = reply else {
        return Err(AppError::Internal(anyhow::anyhow!(
            "resposta inesperada ao coletar FDB MikroTik via SSH"
        )));
    };
    Ok(parse_mikrotik_bridge_hosts(
        &stdout,
        source_device_id,
        observed_at,
    ))
}

pub struct MikrotikSshFdbAdapter;

#[async_trait]
impl FdbCollectorAdapter for MikrotikSshFdbAdapter {
    fn name(&self) -> &'static str {
        "mikrotik_ssh"
    }

    fn owned_sources(&self) -> &'static [FdbSourceKind] {
        MIKROTIK_OWNED_SOURCES
    }

    fn supports(&self, device: &devices::Model) -> bool {
        is_mikrotik_device(device)
    }

    async fn collect(
        &self,
        ctx: &AppContext,
        device: &devices::Model,
    ) -> AppResult<Option<Vec<FdbObservation>>> {
        if !self.supports(device) {
            return Ok(None);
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
    fn parse_routeros_v7_e_v6_terse_filtra_local_disabled_invalid_e_bridge_master() {
        let sample = "\
 0   D L mac-address=48:8F:5A:11:22:33 vid=1 on-interface=ether1 bridge=bridge1
 1   D   mac-address=AA:BB:CC:DD:EE:01 vid=1 on-interface=ether2 bridge=bridge1 age=5s
 2   D E mac-address=AA:BB:CC:DD:EE:02 vid=20 on-interface=sfp-sfpplus1 bridge=bridge1 external=yes
 3   D H mac-address=AA:BB:CC:DD:EE:03 on-interface=\"ether3 - AP\" bridge=bridge1
 4     L mac-address=48:8F:5A:11:22:34 on-interface=bridge1 bridge=bridge1 local=yes
 5 X D   mac-address=22:33:44:55:66:77 on-interface=ether4 bridge=bridge1 disabled=yes
 6 I D   mac-address=33:44:55:66:77:88 on-interface=ether5 bridge=bridge1 invalid=yes
 7   D   mac-address=01:00:5e:00:00:fb on-interface=ether2 bridge=bridge1
 8   D   mac-address=AA:BB:CC:DD:EE:04 interface=ether6 bridge=bridge1
 9   D   mac-address=AA:BB:CC:DD:EE:05 on-interface=bridge1 bridge=bridge1
";
        let obs = parse_mikrotik_bridge_hosts(sample, 242, Utc::now());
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
                ("aa:bb:cc:dd:ee:01", Some("ether2"), Some(1)),
                ("aa:bb:cc:dd:ee:02", Some("sfp-sfpplus1"), Some(20)),
                ("aa:bb:cc:dd:ee:03", Some("ether3 - AP"), None),
                ("aa:bb:cc:dd:ee:04", Some("ether6"), None),
            ]
        );
        assert!(obs
            .iter()
            .all(|entry| entry.source_kind == FdbSourceKind::MikrotikSsh));
    }

    #[test]
    fn parse_routeros_tabular_fallback() {
        let sample = "\
Flags: X - disabled, I - invalid, D - dynamic, L - local, E - external
 #       MAC-ADDRESS        VID ON-INTERFACE   BRIDGE
 0   DL  48:8F:5A:11:22:33      bridge1        bridge1
 1   D   AA:BB:CC:DD:EE:10   10 ether2         bridge1
 2   DE  AA:BB:CC:DD:EE:11      sfp1           bridge1
";
        let obs = parse_mikrotik_bridge_hosts(sample, 242, Utc::now());
        assert_eq!(obs.len(), 2);
        assert_eq!(obs[0].mac_address, "aa:bb:cc:dd:ee:10");
        assert_eq!(obs[0].port.interface_name.as_deref(), Some("ether2"));
        assert_eq!(obs[0].vlan_id, Some(10));
        assert_eq!(obs[1].mac_address, "aa:bb:cc:dd:ee:11");
        assert_eq!(obs[1].port.interface_name.as_deref(), Some("sfp1"));
        assert_eq!(obs[1].vlan_id, None);
    }
}
