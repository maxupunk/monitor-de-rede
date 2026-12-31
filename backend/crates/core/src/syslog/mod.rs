//! Ponto de extensão para observar linhas de syslog na ingestão (ADR 017 / ADR 036).
//!
//! Mantém `netmonitor-nucleo` sem dependência de `netmonitor-firewall`: a
//! ingestão de syslog (`nucleo::services::syslog::ingest`) notifica os
//! observadores registrados no `shared_store` em O(1), sem I/O bloqueante.

use std::{
    net::IpAddr,
    sync::{Arc, RwLock},
};

use chrono::{DateTime, Utc};
use loco_rs::app::AppContext;

/// Linha de syslog recém-parseada e resolvida na ingestão.
#[derive(Debug, Clone)]
pub struct SyslogObservation<'a> {
    pub device_id: Option<i64>,
    pub source_ip: IpAddr,
    pub received_at: DateTime<Utc>,
    pub hostname: Option<&'a str>,
    pub app_name: Option<&'a str>,
    pub severity: Option<i16>,
    /// Tópicos do dialeto (ex.: `firewall,info` ou `system,error,critical` no RouterOS).
    pub topics: Option<&'a str>,
    pub message: &'a str,
}

/// Observador síncrono e não-bloqueante chamado durante a ingestão de syslog.
pub trait SyslogObserver: Send + Sync {
    fn name(&self) -> &'static str;
    fn observe(&self, observation: &SyslogObservation<'_>);
}

/// Registro de observadores no `shared_store`.
#[derive(Clone, Default)]
pub struct SyslogObservers {
    observers: Arc<RwLock<Vec<Arc<dyn SyslogObserver>>>>,
}

impl SyslogObservers {
    #[must_use]
    pub fn new(observers: Vec<Arc<dyn SyslogObserver>>) -> Self {
        Self {
            observers: Arc::new(RwLock::new(observers)),
        }
    }

    pub fn install(ctx: &AppContext, observers: Vec<Arc<dyn SyslogObserver>>) {
        ctx.shared_store.insert(Self::new(observers));
    }

    #[must_use]
    pub fn from_context(ctx: &AppContext) -> Self {
        ctx.shared_store.get::<Self>().unwrap_or_default()
    }

    pub fn register(&self, observer: Arc<dyn SyslogObserver>) {
        if let Ok(mut list) = self.observers.write() {
            if !list
                .iter()
                .any(|existing| existing.name() == observer.name())
            {
                list.push(observer);
            }
        }
    }

    pub fn notify_all(&self, observation: &SyslogObservation<'_>) {
        if let Ok(list) = self.observers.read() {
            for observer in list.iter() {
                observer.observe(observation);
            }
        }
    }
}
