//! Diz ao painel qual versão da central está no ar.
//!
//! O snapshot fica no barramento: toda aba que abre ou reabre o SSE recebe
//! `system:version` logo depois de `stream:connected`. Atualizar a central
//! derruba o stream, então a aba que ficou aberta descobre a versão nova ao
//! reconectar — sem consultar nada (AGENTS §9) — e oferece recarregar.

use async_trait::async_trait;
use loco_rs::{
    app::{AppContext, Initializer},
    Result,
};
use serde_json::json;

use netmonitor_core::{build, events::EventBus};

pub const EVENT: &str = "system:version";

pub struct VersionInitializer;

#[async_trait]
impl Initializer for VersionInitializer {
    fn name(&self) -> String {
        "version".to_string()
    }

    async fn before_run(&self, ctx: &AppContext) -> Result<()> {
        match EventBus::from_context(ctx) {
            Ok(bus) => {
                bus.publish_snapshot(EVENT, "central", json!({ "version": build::app_version() }));
            }
            Err(error) => tracing::warn!(%error, "versão da central não anunciada ao painel"),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use loco_rs::tests_cfg;

    use super::*;

    #[tokio::test]
    async fn quem_abre_o_stream_recebe_a_versao() {
        let ctx = tests_cfg::app::get_app_context().await;
        let bus = EventBus::create();
        ctx.shared_store.insert(bus.clone());
        VersionInitializer.before_run(&ctx).await.expect("boot");
        let snapshots = bus.current_encoded_snapshots();
        assert_eq!(snapshots.len(), 1);
        assert_eq!(snapshots[0].event.event_type, EVENT);
        assert_eq!(
            snapshots[0].event.payload["version"],
            json!(build::app_version())
        );
    }
}
