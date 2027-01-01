//! Inicialização **exclusiva do processo servidor** do módulo Firewall (ADR 036).
//!
//! - Carrega estado inicial de GeoIP (`init_geoip_setting`) e feeds de
//!   reputação em memória (`ensure_builtin_feeds` + `reload_index_from_db`).
//! - Sobe o coordenador de interesse SSE (`Interests::FIREWALL_TRAFFIC`) para
//!   ligar/desligar `Command::SetFirewallLive` nos agentes Debian conectados
//!   a esta instância e anunciar via PostgreSQL `NOTIFY` (ADR 025).
//! - Sobe a coleta ao vivo de alvos remotos (OpenWrt/MikroTik) **apenas no
//!   líder** (`LeaderRole::Scheduler`, ADR 025).
//! - Sobe o receptor UDP nativo NetFlow v5/v9 + IPFIX (porta > 1024, `CapEff`
//!   zerado) quando `FLOW_COLLECTOR_ENABLED=true`.
//!
//! Em `Environment::Test` nada disso sobe automaticamente (evita sockets UDP
//! colidindo e laços de fundo interferindo nos testes de integração).

use async_trait::async_trait;
use loco_rs::{
    app::{AppContext, Initializer},
    environment::Environment,
    Result,
};
use netmonitor_core::cluster::leadership::{spawn_while_leader, LeaderRole};
use netmonitor_firewall::{
    reputation::{self, ReputationStore},
    traffic::{self, FirewallTrafficService},
};
use tokio_util::sync::CancellationToken;

pub struct FirewallInitializer;

struct CancelOnDrop(CancellationToken);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

#[async_trait]
impl Initializer for FirewallInitializer {
    fn name(&self) -> String {
        "firewall".to_string()
    }

    async fn before_run(&self, ctx: &AppContext) -> Result<()> {
        if ctx.environment == Environment::Test {
            return Ok(());
        }

        // Semear feeds embutidos e carregar o índice em memória (fail-open no boot).
        let rep_store = ReputationStore::from_context(ctx);
        if let Err(error) = reputation::ensure_builtin_feeds(&ctx.db).await {
            tracing::warn!(%error, "não foi possível semear feeds padrão de reputação do firewall");
        }
        if let Err(error) = reputation::reload_index_from_db(&ctx.db, &rep_store).await {
            tracing::warn!(%error, "não foi possível carregar índice de reputação do firewall");
        } else if let Ok(bus) = netmonitor_core::events::EventBus::from_context(ctx) {
            rep_store.mark_loaded(bus.reputation_generation());
        }

        // Em qualquer instância (inclusive não-líderes), recarrega o índice de
        // reputação assim que o líder anunciar `Notice::ReputationReloaded` (ADR 025/036).
        if let Ok(bus) = netmonitor_core::events::EventBus::from_context(ctx) {
            let db = ctx.db.clone();
            let store = rep_store.clone();
            let notifier = bus.reputation_notifier();
            tokio::spawn(async move {
                loop {
                    let notified = notifier.notified();
                    tokio::pin!(notified);
                    notified.as_mut().enable();

                    let current_gen = bus.reputation_generation();
                    if store.needs_reload(current_gen) {
                        match reputation::reload_index_from_db(&db, &store).await {
                            Ok(loaded) => {
                                store.mark_loaded(current_gen);
                                tracing::debug!(
                                    loaded,
                                    generation = current_gen,
                                    "índice de reputação recarregado após aviso remoto"
                                );
                            }
                            Err(error) => {
                                tracing::warn!(
                                    %error,
                                    "falha ao recarregar índice de reputação após aviso remoto"
                                );
                                // Backoff para evitar spin-loop de CPU/banco sob falha transitória.
                                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                            }
                        }
                        continue;
                    }

                    notified.await;
                }
            });
        }

        // Publica o snapshot inicial dos alvos no barramento global (AGENTS.md §9)
        // para que novas conexões SSE já recebam `firewall:snapshot` sem depender
        // de uma mutação prévia.
        match netmonitor_firewall::services::targets::list_targets(ctx, true, chrono::Utc::now())
            .await
        {
            Ok(all) => netmonitor_firewall::services::sse::publish_snapshot(ctx, all),
            Err(error) => {
                tracing::warn!(%error, "não foi possível publicar snapshot inicial do firewall");
            }
        }

        let Some(traffic_service) = FirewallTrafficService::from_context(ctx) else {
            tracing::warn!(
                "FirewallTrafficService não instalado; inicialização de tráfego ignorada"
            );
            return Ok(());
        };

        // Hidrata `FirewallTrafficMemory` (alvos, dispositivos, probes, exportadores
        // NetFlow/syslog e ruleset efetivo) antes de ligar coletores e live SSE.
        match traffic_service.sync_targets_from_db(&ctx.db).await {
            Ok(synced) => {
                tracing::debug!(
                    targets = synced,
                    "memória de tráfego do firewall hidratada no boot"
                );
            }
            Err(error) => {
                tracing::warn!(%error, "não foi possível hidratar alvos de tráfego do firewall no boot");
            }
        }

        // Carrega preferência de GeoIP do banco (ligado por padrão, ADR 036 / #45).
        traffic::init_geoip_setting(ctx, &traffic_service).await;

        // Coordenador SSE por instância: liga/desliga `SetFirewallLive` nos agentes
        // Debian conectados aqui e anuncia `Notice::InterestActive` via PG NOTIFY.
        traffic_service.spawn_live_coordinator(ctx.clone(), CancellationToken::new());

        // Coleta ao vivo de alvos remotos (OpenWrt/MikroTik) apenas no líder.
        let leader_traffic = traffic_service.clone();
        spawn_while_leader(
            ctx,
            LeaderRole::Scheduler,
            "firewall_remote_live",
            move |leader_ctx| {
                let svc = leader_traffic.clone();
                async move {
                    let cancel = CancellationToken::new();
                    let _guard = CancelOnDrop(cancel.clone());
                    svc.spawn_leader_remote_live(leader_ctx, cancel);
                    std::future::pending::<()>().await;
                }
            },
        );

        // Receptor UDP NetFlow v5/v9 + IPFIX na central (porta > 1024, opt-in via env).
        match traffic_service
            .spawn_flow_collector_if_enabled(ctx.clone(), CancellationToken::new())
            .await
        {
            Ok(Some(addr)) => {
                tracing::info!(%addr, "receptor NetFlow/IPFIX do firewall no ar");
            }
            Ok(None) => {}
            Err(error) => {
                tracing::error!(%error, "não foi possível abrir o receptor UDP NetFlow/IPFIX");
            }
        }

        Ok(())
    }
}
