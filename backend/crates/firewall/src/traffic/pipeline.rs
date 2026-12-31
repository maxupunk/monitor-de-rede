//! Contrato de entrega de sinais de tráfego aos detectores (`deteccao_ameacas.md`).
//!
//! Desacopla a coleta/agregação (`traffic/`) da detecção (`detection/`):
//! qualquer consumidor implementa [`FirewallTrafficConsumer`] e se registra em
//! [`FirewallTrafficConsumers`] (guardado no `shared_store` ou no serviço de
//! tráfego).

use std::sync::{Arc, RwLock};

use async_trait::async_trait;

use super::model::{FirewallDropEvent, FlowWindowSummary};

/// Consumidor interno de sinais normalizados de tráfego (ex.: `DetectionEngine`).
#[async_trait]
pub trait FirewallTrafficConsumer: Send + Sync {
    /// Chamado em tempo real (24/7) para cada drop/reject extraído do syslog.
    fn on_drop_event(&self, event: &FirewallDropEvent);

    /// Chamado ao fechar uma janela live (2 s/5 s) ou rollup 24/7 (60 s).
    async fn on_flow_window(&self, summary: &FlowWindowSummary);
}

/// Fan-out thread-safe de consumidores registrados.
#[derive(Clone, Default)]
pub struct FirewallTrafficConsumers {
    inner: Arc<RwLock<Vec<Arc<dyn FirewallTrafficConsumer>>>>,
}

impl FirewallTrafficConsumers {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&self, consumer: Arc<dyn FirewallTrafficConsumer>) {
        if let Ok(mut list) = self.inner.write() {
            list.push(consumer);
        }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.inner.read().map_or(0, |list| list.len())
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn dispatch_drop(&self, event: &FirewallDropEvent) {
        let snapshot: Vec<Arc<dyn FirewallTrafficConsumer>> = self
            .inner
            .read()
            .map(|list| list.clone())
            .unwrap_or_default();
        for consumer in snapshot {
            consumer.on_drop_event(event);
        }
    }

    pub async fn dispatch_window(&self, summary: &FlowWindowSummary) {
        let snapshot: Vec<Arc<dyn FirewallTrafficConsumer>> = self
            .inner
            .read()
            .map(|list| list.clone())
            .unwrap_or_default();
        for consumer in snapshot {
            consumer.on_flow_window(summary).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use chrono::Utc;

    use super::*;
    use crate::traffic::model::{TrafficSourceKind, TrafficVerdict};

    struct CountingConsumer {
        drops: AtomicUsize,
        windows: AtomicUsize,
    }

    #[async_trait]
    impl FirewallTrafficConsumer for CountingConsumer {
        fn on_drop_event(&self, _event: &FirewallDropEvent) {
            self.drops.fetch_add(1, Ordering::Relaxed);
        }

        async fn on_flow_window(&self, _summary: &FlowWindowSummary) {
            self.windows.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[tokio::test]
    async fn fanout_entrega_drop_e_janela_a_todos_consumidores() {
        let consumers = FirewallTrafficConsumers::new();
        let c1 = Arc::new(CountingConsumer {
            drops: AtomicUsize::new(0),
            windows: AtomicUsize::new(0),
        });
        let c2 = Arc::new(CountingConsumer {
            drops: AtomicUsize::new(0),
            windows: AtomicUsize::new(0),
        });
        consumers.register(c1.clone());
        consumers.register(c2.clone());

        let now = Utc::now();
        let drop_ev = FirewallDropEvent {
            target_id: 1,
            device_id: Some(10),
            occurred_at: now,
            src_ip: "203.0.113.5".parse().unwrap(),
            dst_ip: "198.51.100.1".parse().unwrap(),
            src_port: Some(54321),
            dst_port: Some(22),
            proto: "tcp".into(),
            in_iface: Some("eth0".into()),
            out_iface: None,
            verdict: TrafficVerdict::Drop,
            rule_short_id: Some("a1b2c3d4".into()),
            tcp_flags: None,
            packet_len: 60,
        };
        consumers.dispatch_drop(&drop_ev);

        let summary = FlowWindowSummary {
            target_id: 1,
            window_start: now,
            window_end: now,
            window_secs: 2,
            source_kind: TrafficSourceKind::Live,
            zone_counters: Vec::new(),
            top_drop_sources: Vec::new(),
            auth_port_bursts: Vec::new(),
            egress_flows: Vec::new(),
            inbound_accepted_ports: Vec::new(),
            dynamic_address_list_hits: Vec::new(),
            rule_hits: Vec::new(),
        };
        consumers.dispatch_window(&summary).await;

        assert_eq!(c1.drops.load(Ordering::Relaxed), 1);
        assert_eq!(c2.drops.load(Ordering::Relaxed), 1);
        assert_eq!(c1.windows.load(Ordering::Relaxed), 1);
        assert_eq!(c2.windows.load(Ordering::Relaxed), 1);
    }
}
