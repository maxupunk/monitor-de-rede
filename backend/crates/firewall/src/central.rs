//! O que o crate `firewall` pede ao núcleo central (ADR 017).
//!
//! Implementado em `backend/src/registries.rs` (`FirewallCentral`) e instalado
//! no `shared_store` via [`Central::install`]. Assim `netmonitor-firewall`
//! nunca depende de `netmonitor-nucleo`.

use std::sync::Arc;

use async_trait::async_trait;
use loco_rs::app::AppContext;
use netmonitor_core::{
    alerts::contracts::AlertEvaluationContext,
    notifications::NotificationMessage,
    shared::errors::{AppError, AppResult},
};
use sea_orm::DatabaseConnection;

#[async_trait]
pub trait CentralServices: Send + Sync {
    /// Entrega um fato normalizado (`AlertDataset`) ao motor de alertas existente.
    async fn evaluate_alert(
        &self,
        ctx: &AppContext,
        context: &AlertEvaluationContext,
    ) -> AppResult<()>;

    /// Fecha alertas abertos de um escopo de firewall (ex.: alvo removido ou drift resolvido).
    async fn close_alert_scope(
        &self,
        ctx: &AppContext,
        scope_key: &str,
        reason: &str,
    ) -> AppResult<usize>;

    /// Garante a criação única dos 8 templates padrão de alerta de firewall.
    async fn ensure_firewall_alert_defaults(&self, db: &DatabaseConnection) -> AppResult<()>;

    /// Envia uma notificação pelos canais configurados (quando aplicável).
    async fn notify(&self, ctx: &AppContext, message: &NotificationMessage);
}

#[derive(Clone)]
pub struct Central(Arc<dyn CentralServices>);

impl Central {
    #[must_use]
    pub fn new(services: Arc<dyn CentralServices>) -> Self {
        Self(services)
    }

    pub fn install(ctx: &AppContext, services: Arc<dyn CentralServices>) {
        ctx.shared_store.insert(Self::new(services));
    }

    #[must_use]
    pub fn from_context(ctx: &AppContext) -> Option<Self> {
        ctx.shared_store.get::<Self>()
    }

    /// # Errors
    ///
    /// `ServiceUnavailable` se `FirewallCentral` não foi instalado no processo.
    pub fn required(ctx: &AppContext) -> AppResult<Self> {
        Self::from_context(ctx).ok_or_else(|| {
            AppError::ServiceUnavailable(
                "Serviços centrais do módulo Firewall não foram montados neste processo".into(),
            )
        })
    }

    #[must_use]
    pub fn services(&self) -> &dyn CentralServices {
        self.0.as_ref()
    }
}
