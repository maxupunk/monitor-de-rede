//! Implementação de [`netmonitor_core::syslog::SyslogObserver`] para o Firewall.
//!
//! Conectado no `shared_store` pelo ponto de montagem (`registries.rs`) e
//! chamado em O(1) na ingestão do syslog (`crates/nucleo/src/services/syslog/ingest.rs`),
//! preservando o isolamento de crates do ADR 017 (`nucleo` nunca depende de `firewall`).

use netmonitor_core::syslog::{SyslogObservation, SyslogObserver};

use super::{
    geoip::GeoIpEnricher,
    memory::FirewallTrafficMemory,
    pipeline::FirewallTrafficConsumers,
    syslog_parser::{looks_like_firewall_log, parse_firewall_syslog},
};

/// Observador de syslog do subsistema de tráfego do Firewall (24/7).
#[derive(Clone)]
pub struct FirewallTrafficSyslogObserver {
    memory: FirewallTrafficMemory,
    geoip: GeoIpEnricher,
    consumers: FirewallTrafficConsumers,
}

impl FirewallTrafficSyslogObserver {
    #[must_use]
    pub const fn new(
        memory: FirewallTrafficMemory,
        geoip: GeoIpEnricher,
        consumers: FirewallTrafficConsumers,
    ) -> Self {
        Self {
            memory,
            geoip,
            consumers,
        }
    }
}

impl SyslogObserver for FirewallTrafficSyslogObserver {
    fn name(&self) -> &'static str {
        "firewall_traffic"
    }

    fn observe(&self, obs: &SyslogObservation<'_>) {
        // Fast-path ~20 ns: sai imediatamente se a linha não parece log de firewall.
        if !looks_like_firewall_log(obs.message, obs.topics) {
            return;
        }

        // Resolve target_id pelo device_id ou pelo source_ip do remetente.
        let target_id = obs
            .device_id
            .and_then(|did| self.memory.target_for_device(did))
            .or_else(|| self.memory.target_for_exporter_ip(obs.source_ip));
        let Some(target_id) = target_id else {
            return;
        };

        let Some(parsed) = parse_firewall_syslog(obs.message, obs.topics) else {
            return;
        };

        let event = parsed.into_drop_event(target_id, obs.device_id, obs.received_at);
        self.memory.record_drop(&event, &self.geoip);
        self.consumers.dispatch_drop(&event);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    use async_trait::async_trait;
    use chrono::Utc;

    use super::*;
    use crate::{
        model::{CanonicalRuleset, DriverKind},
        traffic::{
            model::{FirewallDropEvent, FlowWindowSummary},
            pipeline::FirewallTrafficConsumer,
        },
    };

    struct SpyConsumer(AtomicUsize);

    #[async_trait]
    impl FirewallTrafficConsumer for SpyConsumer {
        fn on_drop_event(&self, _event: &FirewallDropEvent) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }

        async fn on_flow_window(&self, _summary: &FlowWindowSummary) {}
    }

    #[test]
    fn observador_resolve_alvo_registra_drop_e_notifica_consumidor() {
        let mem = FirewallTrafficMemory::new();
        mem.upsert_target(
            7,
            "gw-openwrt".into(),
            DriverKind::OpenwrtFw4,
            Some(42),
            None,
            vec!["192.168.1.1".parse().unwrap()],
            &CanonicalRuleset::default(),
        );
        let geo = GeoIpEnricher::new(std::env::temp_dir(), false);
        let consumers = FirewallTrafficConsumers::new();
        let spy = Arc::new(SpyConsumer(AtomicUsize::new(0)));
        consumers.register(spy.clone());

        let observer = FirewallTrafficSyslogObserver::new(mem.clone(), geo, consumers);
        observer.observe(&SyslogObservation {
            device_id: Some(42),
            source_ip: "192.168.1.1".parse().unwrap(),
            received_at: Utc::now(),
            hostname: Some("OpenWrt"),
            app_name: Some("kernel"),
            severity: Some(4),
            topics: None,
            message: "NM_FW:a1b2c3d4:drop IN=wan0 OUT= SRC=185.220.101.4 DST=192.168.1.1 LEN=60 PROTO=TCP SPT=55555 DPT=22 SYN",
        });

        assert_eq!(spy.0.load(Ordering::Relaxed), 1);
        let conns = mem.list_connections(7);
        assert_eq!(conns.len(), 1);
        assert_eq!(conns[0].dst_port, Some(22));
        assert_eq!(conns[0].blocked_hits, 1);
    }
}
