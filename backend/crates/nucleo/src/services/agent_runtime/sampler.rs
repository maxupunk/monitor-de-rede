//! Laço de amostragem: host + containers a cada 10 s, minuto fechado para um
//! destino.
//!
//! Roda no agente — o remoto e o local, ao lado da central (ADR 014). O
//! destino é uma abstração (inversão de dependência): o agente manda o minuto
//! pelo canal e, sem conexão, para o buffer offline; a central grava com a
//! chave do host ([`crate::services::agents::inbound`]).

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use tokio_util::sync::CancellationToken;

use agent_protocol::firewall::FirewallTrafficRollupPayload;
use netmonitor_core::agents::host::{HostDocker, HostFirewall, NoHostFirewall};

use crate::services::telemetry::{
    host_metrics::HostMetricsReader,
    rollup::{ContainerSample, MetricsRollup, RollupAccumulator},
};

pub const SAMPLE_INTERVAL: Duration = Duration::from_secs(10);

#[async_trait]
pub trait RollupSink: Send + Sync {
    async fn accept(&self, rollup: MetricsRollup);

    /// Rollup de 1 minuto de tráfego/hits de firewall (ADR 036).
    async fn accept_firewall(&self, _rollup: FirewallTrafficRollupPayload) {}
}

pub struct Sampler {
    reader: Arc<Mutex<HostMetricsReader>>,
    docker: Arc<dyn HostDocker>,
    firewall: Arc<dyn HostFirewall>,
    last_fw_minute: Option<i64>,
    accumulator: RollupAccumulator,
}

impl Sampler {
    #[must_use]
    pub fn new(reader: HostMetricsReader, docker: Arc<dyn HostDocker>) -> Self {
        Self {
            reader: Arc::new(Mutex::new(reader)),
            docker,
            firewall: Arc::new(NoHostFirewall),
            last_fw_minute: None,
            accumulator: RollupAccumulator::default(),
        }
    }

    #[must_use]
    pub fn with_firewall(mut self, firewall: Arc<dyn HostFirewall>) -> Self {
        self.firewall = firewall;
        self
    }

    /// Emite no máximo 1 rollup de firewall por virada de minuto (não a cada
    /// tick de 10 s), mantendo a mesma cadência do [`RollupAccumulator`].
    pub async fn tick_firewall(&mut self) -> Option<FirewallTrafficRollupPayload> {
        self.tick_firewall_at(Utc::now()).await
    }

    /// Versão determinística de [`Self::tick_firewall`] com `now` injetado.
    pub async fn tick_firewall_at(
        &mut self,
        now: DateTime<Utc>,
    ) -> Option<FirewallTrafficRollupPayload> {
        let minute = now.timestamp().div_euclid(60);
        match self.last_fw_minute {
            None => {
                self.last_fw_minute = Some(minute);
                None
            }
            Some(prev) if prev == minute => None,
            Some(_) => {
                self.last_fw_minute = Some(minute);
                self.firewall.traffic_rollup().await
            }
        }
    }

    /// Uma amostra; devolve o minuto anterior quando esta abre um novo.
    pub async fn tick(&mut self) -> Option<MetricsRollup> {
        // `/proc` e `statvfs` fazem I/O síncrono (um ponto de montagem NFS/FUSE
        // travado não pode segurar a thread do Tokio).
        let reader = self.reader.clone();
        let host = tokio::task::spawn_blocking(move || {
            reader
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .sample()
        })
        .await
        .ok()
        .flatten();
        let metrics = self.docker.metrics().await;
        let containers = if metrics.docker_available {
            ContainerSample::from_metrics(&metrics)
        } else {
            Vec::new()
        };
        if host.is_none() && containers.is_empty() {
            return None;
        }
        self.accumulator.push(Utc::now(), host, containers)
    }
}

/// Roda o amostrador para sempre.
pub fn spawn(sampler: Sampler, sink: Arc<dyn RollupSink>) -> tokio::task::JoinHandle<()> {
    spawn_with_shutdown(sampler, sink, CancellationToken::new())
}

/// Roda o amostrador até `shutdown` ser cancelado.
pub fn spawn_with_shutdown(
    mut sampler: Sampler,
    sink: Arc<dyn RollupSink>,
    shutdown: CancellationToken,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(SAMPLE_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                biased;
                () = shutdown.cancelled() => break,
                _ = ticker.tick() => {
                    if let Some(rollup) = sampler.tick().await {
                        sink.accept(rollup).await;
                    }
                    if let Some(fw_rollup) = sampler.tick_firewall().await {
                        sink.accept_firewall(fw_rollup).await;
                    }
                }
            }
        }
    })
}

/// `TELEMETRY_ENABLED=false` no ambiente do agente desliga o histórico do
/// host dele.
#[must_use]
pub fn enabled() -> bool {
    std::env::var("TELEMETRY_ENABLED").map_or(true, |value| {
        !matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "false" | "0" | "no" | "off"
        )
    })
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use chrono::TimeZone;
    use netmonitor_core::agents::host::NoHostDocker;

    use super::*;

    struct CountingHostFirewall(Arc<AtomicUsize>);

    #[async_trait]
    impl HostFirewall for CountingHostFirewall {
        async fn traffic_rollup(&self) -> Option<FirewallTrafficRollupPayload> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Some(FirewallTrafficRollupPayload {
                bucket_at: Utc::now(),
                conntrack_accounting: true,
                allowed_bytes: 100,
                allowed_packets: 1,
                blocked_packets: 0,
                rejected_packets: 0,
                syn_packets: 0,
                udp_packets: 0,
                icmp_packets: 0,
                invalid_packets: 0,
                new_conns: 1,
                active_conns_max: 1,
                conntrack_usage_pct: 0.1,
                rule_counters: Vec::new(),
                top_flows: Vec::new(),
            })
        }
    }

    #[tokio::test]
    async fn firewall_rollup_dispara_apenas_uma_vez_por_virada_de_minuto() {
        let calls = Arc::new(AtomicUsize::new(0));
        let mut sampler = Sampler::new(HostMetricsReader::from_env(), Arc::new(NoHostDocker))
            .with_firewall(Arc::new(CountingHostFirewall(calls.clone())));

        let base = Utc.with_ymd_and_hms(2026, 12, 30, 10, 0, 0).unwrap();
        // 6 ticks dentro do minuto 10:00 (00s..50s): nenhum rollup ainda.
        for sec in [0, 10, 20, 30, 40, 50] {
            assert!(sampler
                .tick_firewall_at(base + chrono::Duration::seconds(sec))
                .await
                .is_none());
        }
        assert_eq!(calls.load(Ordering::SeqCst), 0);

        // Virada para 10:01: exatamente 1 chamada; ticks seguintes em 10:01 não repetem.
        assert!(sampler
            .tick_firewall_at(base + chrono::Duration::seconds(60))
            .await
            .is_some());
        for sec in [70, 80, 90, 100, 110] {
            assert!(sampler
                .tick_firewall_at(base + chrono::Duration::seconds(sec))
                .await
                .is_none());
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Virada para 10:02: segunda chamada.
        assert!(sampler
            .tick_firewall_at(base + chrono::Duration::seconds(120))
            .await
            .is_some());
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }
}
