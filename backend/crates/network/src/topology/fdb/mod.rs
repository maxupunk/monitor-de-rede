//! Coleta e resolução de topologia por tabela MAC/FDB (ADR 027).
//!
//! Arquitetura aberta a extensão e fechada a modificação (OCP):
//! - cada fonte implementa [`FdbCollectorAdapter`] e devolve observações no
//!   mesmo formato normalizado ([`FdbObservation`]);
//! - o armazenamento ([`store`]) persiste o último retrato por equipamento em
//!   `device_fdb_entries` para cruzar tabelas coletadas em momentos distintos;
//! - o resolvedor puro ([`resolver`]) separa portas de borda das portas de
//!   tronco/uplink, monta enlaces bidirecionais switch↔switch / roteador↔AP
//!   com ambas as portas e entrega [`NetworkLink`] ao `link_resolver`.

pub mod coordinator;
pub mod mikrotik_adapter;
pub mod openwrt_adapter;
pub mod resolver;
pub mod service;
pub mod snmp_adapter;
pub mod store;

use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};
use loco_rs::app::AppContext;
use netmonitor_core::{
    models::{device_interfaces, devices},
    network_tools::neighbor_cache::normalize_mac,
    shared::errors::AppResult,
};

/// Método de descoberta gravado em `device_links.discovery_method`.
pub const FDB_METHOD: &str = "mac_fdb";

/// Confiança dos enlaces descobertos por FDB/MAC:
/// acima de `subnet_inference` (60), abaixo de `cdp` (90), `lldp` (95) e `manual` (100).
pub const FDB_CONFIDENCE: i32 = 80;

/// Validade de uma observação FDB persistida para fins de cruzamento global.
pub const FDB_MAX_AGE: Duration = Duration::hours(24);

/// Origem técnica de uma observação FDB.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum FdbSourceKind {
    /// SNMP BRIDGE-MIB (RFC 1493, `dot1dTpFdbTable`).
    SnmpBridge,
    /// SNMP Q-BRIDGE-MIB (RFC 4363, `dot1qTpFdbTable`, com VLAN).
    SnmpQbridge,
    /// OpenWrt / Linux bridge via SSH (`DeviceTransport`, somente leitura).
    OpenwrtSsh,
    /// MikroTik RouterOS via SSH (`/interface bridge host print`, somente leitura).
    MikrotikSsh,
}

impl FdbSourceKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SnmpBridge => "snmp_bridge",
            Self::SnmpQbridge => "snmp_qbridge",
            Self::OpenwrtSsh => "openwrt_ssh",
            Self::MikrotikSsh => "mikrotik_ssh",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "snmp_bridge" => Some(Self::SnmpBridge),
            "snmp_qbridge" => Some(Self::SnmpQbridge),
            "openwrt_ssh" => Some(Self::OpenwrtSsh),
            "mikrotik_ssh" => Some(Self::MikrotikSsh),
            _ => None,
        }
    }
}

/// Referência normalizada da porta em que o MAC foi observado no equipamento.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FdbPortRef {
    /// Linha já conhecida em `device_interfaces`, quando resolvida.
    pub interface_id: Option<i64>,
    /// Nome da interface (`lan1`, `ether2`, `sfp-sfpplus1`, `phy0-ap0`...).
    pub interface_name: Option<String>,
    /// `ifIndex` (RFC 1213 / 2863), quando mapeado por `dot1dBasePortIfIndex`.
    pub if_index: Option<i32>,
    /// Número da porta lógica da bridge (`dot1dBasePort` ou `brctl port no`).
    pub bridge_port: Option<i32>,
}

/// Uma entrada normalizada da tabela FDB/bridge entregue por qualquer adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FdbObservation {
    pub source_device_id: i64,
    pub mac_address: String,
    pub port: FdbPortRef,
    pub vlan_id: Option<i32>,
    pub source_kind: FdbSourceKind,
    pub observed_at: DateTime<Utc>,
}

/// Normaliza um endereço MAC e garante que é unicast válido (descarta
/// zerado `00:00:00:00:00:00`, broadcast `ff:ff:ff:ff:ff:ff` e multicast
/// com bit I/G `0x01` ligado, como `01:00:5e:...` e `33:33:...`).
#[must_use]
pub fn normalize_unicast_mac(raw: &str) -> Option<String> {
    let normalized = normalize_mac(raw)?;
    let first_octet = u8::from_str_radix(normalized.get(..2)?, 16).ok()?;
    if (first_octet & 0x01) != 0 {
        return None;
    }
    Some(normalized)
}

/// Contrato único para fontes de tabela FDB/MAC (SNMP, OpenWrt SSH, RouterOS SSH, ...).
#[async_trait]
pub trait FdbCollectorAdapter: Send + Sync {
    /// Identificador curto para diagnóstico e log.
    fn name(&self) -> &'static str;

    /// Fontes que este adapter administra ao substituir o retrato de um dispositivo.
    fn owned_sources(&self) -> &'static [FdbSourceKind];

    /// Este adapter aplica-se ao equipamento?
    fn supports(&self, device: &devices::Model) -> bool;

    /// Versão que também considera as interfaces cadastradas do equipamento
    /// (ex.: identificar servidor Linux que atua como bridge `br-*`).
    fn supports_with_interfaces(
        &self,
        device: &devices::Model,
        _interfaces: &[device_interfaces::Model],
    ) -> bool {
        self.supports(device)
    }

    /// Coleta o retrato FDB do equipamento.
    ///
    /// - `Ok(None)`: pré-requisito ausente (ex.: sem credencial SSH ativa),
    ///   portanto não substitui observações anteriores.
    /// - `Ok(Some(entries))`: coleta concluída com sucesso (pode ser vazia).
    /// - `Err(_)`: falha transitória de rede/protocolo; preservam-se os dados
    ///   anteriores.
    async fn collect(
        &self,
        ctx: &AppContext,
        device: &devices::Model,
    ) -> AppResult<Option<Vec<FdbObservation>>>;
}

/// Registro ordenado de adapters FDB disponíveis na área Rede.
#[derive(Clone, Default)]
pub struct FdbCollectorRegistry {
    adapters: Vec<Arc<dyn FdbCollectorAdapter>>,
}

impl FdbCollectorRegistry {
    #[must_use]
    pub fn new(adapters: Vec<Arc<dyn FdbCollectorAdapter>>) -> Self {
        Self { adapters }
    }

    /// Registro padrão: SNMP BRIDGE/Q-BRIDGE-MIB, OpenWrt/Linux SSH e MikroTik RouterOS SSH.
    #[must_use]
    pub fn default_registry() -> Self {
        Self::new(vec![
            Arc::new(snmp_adapter::SnmpFdbAdapter),
            Arc::new(openwrt_adapter::OpenwrtSshFdbAdapter),
            Arc::new(mikrotik_adapter::MikrotikSshFdbAdapter),
        ])
    }

    /// Somente os adapters SSH (úteis como complemento quando o SNMP do equipamento
    /// não expõe `BRIDGE-MIB`, como em roteadores OpenWrt).
    #[must_use]
    pub fn ssh_registry() -> Self {
        Self::new(vec![
            Arc::new(openwrt_adapter::OpenwrtSshFdbAdapter),
            Arc::new(mikrotik_adapter::MikrotikSshFdbAdapter),
        ])
    }

    #[must_use]
    pub fn adapters(&self) -> &[Arc<dyn FdbCollectorAdapter>] {
        &self.adapters
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normaliza_apenas_macs_unicast_validos() {
        assert_eq!(
            normalize_unicast_mac("48-8F-5A-12-34-56"),
            Some("48:8f:5a:12:34:56".into())
        );
        // Localmente administrado, mas unicast (bit 0 = 0, bit 1 = 1): válido!
        assert_eq!(
            normalize_unicast_mac("02:42:ac:11:00:02"),
            Some("02:42:ac:11:00:02".into())
        );
        // Multicast IPv4, IPv6, STP e broadcast: descartados.
        assert_eq!(normalize_unicast_mac("01:00:5e:00:00:fb"), None);
        assert_eq!(normalize_unicast_mac("33:33:00:00:00:01"), None);
        assert_eq!(normalize_unicast_mac("01:80:c2:00:00:00"), None);
        assert_eq!(normalize_unicast_mac("ff:ff:ff:ff:ff:ff"), None);
        assert_eq!(normalize_unicast_mac("00:00:00:00:00:00"), None);
    }

    #[test]
    fn parse_e_serializacao_de_source_kind() {
        for kind in [
            FdbSourceKind::SnmpBridge,
            FdbSourceKind::SnmpQbridge,
            FdbSourceKind::OpenwrtSsh,
            FdbSourceKind::MikrotikSsh,
        ] {
            assert_eq!(FdbSourceKind::parse(kind.as_str()), Some(kind));
        }
        assert_eq!(FdbSourceKind::parse("desconhecida"), None);
    }
}
