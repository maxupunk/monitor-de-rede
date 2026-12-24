//! Adapter FDB baseado em SNMP (`BRIDGE-MIB` e `Q-BRIDGE-MIB`).
//!
//! Reaproveita os coletores puros de [`crate::snmp::collectors::collect_fdb`] e a
//! resolução canônica de credencial SNMP de [`crate::snmp::service::device_config`].

use std::collections::BTreeMap;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use loco_rs::app::AppContext;
use netmonitor_core::{
    models::{device_interfaces, devices},
    shared::errors::{AppError, AppResult},
};

use super::{
    normalize_unicast_mac, FdbCollectorAdapter, FdbObservation, FdbPortRef, FdbSourceKind,
};
use crate::snmp::{
    client::SnmpClient,
    collectors::{collect_fdb, SnmpFdbEntry},
    service::device_config,
};

pub const SNMP_OWNED_SOURCES: &[FdbSourceKind] =
    &[FdbSourceKind::SnmpBridge, FdbSourceKind::SnmpQbridge];

/// Converte as entradas cruas coletadas por SNMP em [`FdbObservation`].
///
/// Quando o chamador já tem o mapa `ifIndex -> device_interfaces::Model` do
/// equipamento (caso do `snmp::service::poll_device`), preenche `interface_id`
/// e `interface_name` imediatamente.
#[must_use]
pub fn observations_from_snmp(
    source_device_id: i64,
    entries: &[SnmpFdbEntry],
    interfaces_by_index: Option<&BTreeMap<i32, device_interfaces::Model>>,
    observed_at: DateTime<Utc>,
) -> Vec<FdbObservation> {
    entries
        .iter()
        .filter_map(|entry| {
            let mac_address = normalize_unicast_mac(&entry.mac_address)?;
            let iface = entry
                .if_index
                .and_then(|idx| interfaces_by_index.and_then(|map| map.get(&idx)));
            let source_kind = match entry.source {
                "snmp_qbridge" => FdbSourceKind::SnmpQbridge,
                _ => FdbSourceKind::SnmpBridge,
            };
            Some(FdbObservation {
                source_device_id,
                mac_address,
                port: FdbPortRef {
                    interface_id: iface.map(|row| row.id),
                    interface_name: iface.map(|row| row.name.clone()),
                    if_index: entry.if_index,
                    bridge_port: Some(entry.bridge_port),
                },
                vlan_id: entry.vlan_id,
                source_kind,
                observed_at,
            })
        })
        .collect()
}

pub struct SnmpFdbAdapter;

#[async_trait]
impl FdbCollectorAdapter for SnmpFdbAdapter {
    fn name(&self) -> &'static str {
        "snmp_bridge"
    }

    fn owned_sources(&self) -> &'static [FdbSourceKind] {
        SNMP_OWNED_SOURCES
    }

    fn supports(&self, device: &devices::Model) -> bool {
        device.snmp_enabled
            && device
                .ip_address
                .as_deref()
                .is_some_and(|ip| !ip.trim().is_empty())
    }

    async fn collect(
        &self,
        ctx: &AppContext,
        device: &devices::Model,
    ) -> AppResult<Option<Vec<FdbObservation>>> {
        if !self.supports(device) {
            return Ok(None);
        }
        let config = device_config(&ctx.db, device).await?;
        let client = SnmpClient::new(config);
        let entries = collect_fdb(&client)
            .await
            .map_err(|error| AppError::Internal(anyhow::anyhow!("SNMP FDB: {error}")))?;
        Ok(Some(observations_from_snmp(
            device.id,
            &entries,
            None,
            Utc::now(),
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converte_entradas_snmp_com_interface_resolvida() {
        let now = Utc::now();
        let iface = device_interfaces::Model {
            id: 42,
            device_id: 7,
            snmp_index: Some(12),
            name: "ether2".into(),
            description: None,
            alias: None,
            mac_address: None,
            r#type: Some("ethernetCsmacd".into()),
            speed: Some(1_000_000_000),
            admin_status: Some("up".into()),
            oper_status: Some("up".into()),
            last_seen_at: None,
            created_at: now.into(),
            updated_at: now.into(),
            in_octets: None,
            out_octets: None,
            in_errors: None,
            out_errors: None,
            counters_at: None,
            device_admin_status: None,
        };
        let by_index = BTreeMap::from([(12, iface)]);
        let raw = vec![
            SnmpFdbEntry {
                mac_address: "aa:bb:cc:dd:ee:ff".into(),
                bridge_port: 2,
                if_index: Some(12),
                vlan_id: Some(10),
                source: "snmp_qbridge",
            },
            // Multicast é rejeitado na conversão também.
            SnmpFdbEntry {
                mac_address: "01:00:5e:00:00:01".into(),
                bridge_port: 2,
                if_index: Some(12),
                vlan_id: None,
                source: "snmp_bridge",
            },
        ];

        let obs = observations_from_snmp(7, &raw, Some(&by_index), now);
        assert_eq!(obs.len(), 1);
        assert_eq!(obs[0].source_device_id, 7);
        assert_eq!(obs[0].mac_address, "aa:bb:cc:dd:ee:ff");
        assert_eq!(obs[0].port.interface_id, Some(42));
        assert_eq!(obs[0].port.interface_name.as_deref(), Some("ether2"));
        assert_eq!(obs[0].port.if_index, Some(12));
        assert_eq!(obs[0].port.bridge_port, Some(2));
        assert_eq!(obs[0].vlan_id, Some(10));
        assert_eq!(obs[0].source_kind, FdbSourceKind::SnmpQbridge);
    }
}
