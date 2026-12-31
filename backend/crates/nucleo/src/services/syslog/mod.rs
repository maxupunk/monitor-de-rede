//! Servidor de syslog nativo — recebe log de roteador e vincula ao inventário.
//!
//! ```text
//! udp/tcp:5514 → parser → resolvedor → fila(10k) → escritor em lote
//!                            │                          ↓            ╲ padrão inédito
//!                       fontes vistas              logs.sqlite        ↘ (try_send)
//!                                                       ↑         categorizador → Decisor
//!                                                  log_templates ←──────┘
//! ```
//!
//! Roteiro completo em `docs/roadmap_syslog_nativo.md`; as decisões medidas, na
//! [ADR 008](../../../../docs/adr/008-syslog-parser.md).
//!
//! **Onde cada peça é registrada, e por quê.** O `run_task` do Loco não executa
//! `Initializer` (ADR 007): a conexão com o banco de logs vai em
//! `Hooks::after_context`, porque a purga de retenção roda no ciclo do
//! `scheduler`, que pode ser invocado como `task`. Os listeners vão num
//! `Initializer`, porque abrir porta é coisa de servidor — um comando de CLI
//! não deve fazê-lo.

pub mod app_layer;
pub mod bus;
pub mod categorizer;
pub mod config;
pub mod db;
pub mod destination;
pub mod hints;
pub mod ingest;
pub mod listener;
pub mod login;
pub mod matcher;
/// A detecção de NAT do container é um primitivo de rede do núcleo.
pub use netmonitor_core::network_tools::nat;
pub mod parser;
pub mod provision;
pub mod queue;
pub mod repository;
pub mod resolver;
pub mod retention;
pub mod search;
pub mod snippets;
pub mod sources;
pub mod tail;
pub mod template;
pub mod template_retention;
pub mod templates;
pub mod writer;

use std::sync::{Arc, Weak};

use loco_rs::app::{AppContext, SharedStore};
use netmonitor_core::memory::IdKeyedMemory;

pub use bus::LogBus;
pub use config::SyslogConfig;
pub use db::LogsDb;
pub use ingest::Ingestor;
pub use matcher::PatternMatcher;
pub use nat::NatDetector;
pub use queue::{IngestMetrics, IngestSnapshot, LogQueue, LogSource};
pub use sources::SourceRegistry;

use crate::services::shared::errors::AppResult;

/// O serviço montado, guardado no `shared_store` para a API alcançar.
#[derive(Clone)]
pub struct SyslogService {
    pub ingestor: Ingestor,
    pub sources: Arc<SourceRegistry>,
    /// Barramento do live tail. Separado do `EventBus` de dominio de proposito
    /// -- ver `bus`.
    pub bus: LogBus,
    /// Casamento de padrões de log contra as regras de alerta (Fase 6).
    pub matcher: Arc<PatternMatcher>,
    /// Os padrões já vistos, para a retenção fazer esquecer os que apaga. Fraca:
    /// o dono é o escritor, e a fila dele fecha quando ele sai.
    pub templates: Weak<categorizer::TemplateCatalog>,
}

impl SyslogService {
    /// Recupera o serviço do contexto, se a ingestão estiver de pé.
    #[must_use]
    pub fn from_context(ctx: &AppContext) -> Option<Self> {
        ctx.shared_store.get::<Self>()
    }
}

/// A memória do syslog chaveada por id do banco: o vínculo origem →
/// dispositivo, as origens vistas e as janelas das regras de log.
///
/// Guarda onde achar o serviço, e não o serviço, porque o registro das
/// memórias é montado antes do pipeline de log (`after_context`). A referência
/// é fraca: esta memória mora no próprio `shared_store`, e uma forte fecharia
/// um ciclo que nunca solta o contexto nem as conexões do banco.
pub struct SyslogMemory(Weak<SharedStore>);

impl SyslogMemory {
    #[must_use]
    pub fn new(ctx: &AppContext) -> Self {
        Self(Arc::downgrade(&ctx.shared_store))
    }
}

impl IdKeyedMemory for SyslogMemory {
    fn name(&self) -> &'static str {
        "origens e janelas de syslog"
    }

    fn reset(&self) {
        let servico = self
            .0
            .upgrade()
            .and_then(|store| store.get::<SyslogService>());
        if let Some(servico) = servico {
            servico.ingestor.resolver().invalidate();
            servico.sources.reset();
            servico.matcher.reset();
        }
    }
}

/// Monta o pipeline — fila, escritor, barramento — **sem abrir porta**.
///
/// Separado de [`spawn_listeners`] porque as duas coisas têm pré-requisitos
/// diferentes: a API de logs (`/sources`, `/stream`) precisa do serviço, não de
/// socket. Juntando os dois, o ambiente de teste — que não pode bindar porta —
/// ficaria sem serviço nenhum e os endpoints responderiam 400; e, em produção,
/// uma porta ocupada derrubaria junto a tela de diagnóstico, que é justamente
/// onde o operador iria procurar o motivo.
///
/// # Errors
///
/// Banco de logs indisponível.
pub fn build(ctx: &AppContext, config: &SyslogConfig) -> AppResult<SyslogService> {
    let logs = LogsDb::from_context(ctx)?;
    let metrics = Arc::new(IngestMetrics::default());
    let (queue, receiver) = LogQueue::create(config.queue_capacity, metrics);
    let sources = Arc::new(SourceRegistry::create());
    let bus = LogBus::create();
    let matcher = Arc::new(PatternMatcher::create());

    let ingestor = Ingestor::new(
        ctx.db.clone(),
        config.clone(),
        queue.clone(),
        Arc::clone(&sources),
        Arc::clone(&matcher),
    )
    .with_observers(netmonitor_core::syslog::SyslogObservers::from_context(ctx));

    // A camada de `tracing` grava pela **mesma** fila. É o ponto em que a
    // Fase 4 do roadmap do servidor como dispositivo se resolve sem construir
    // nada: publicada a fila, todo `tracing::info!` do processo vira linha de
    // `device_logs`, com live tail, busca, FTS e retenção de graça.
    app_layer::install_queue(queue.clone());

    // Categoria dos padrões novos: o escritor só enfileira, o worker grava e
    // pergunta ao Decisor (que decide sozinho se a frente está ligada).
    let (catalog, jobs) = categorizer::TemplateCatalog::create();
    tokio::spawn(categorizer::run_worker(
        logs.connection().clone(),
        Arc::clone(&catalog),
        jobs,
        Arc::new(categorizer::ProcessTemplateClassifier::new(ctx.clone())),
        crate::services::events::EventBus::from_context(ctx).ok(),
    ));

    let templates = Arc::downgrade(&catalog);
    tokio::spawn(writer::run(
        logs.connection().clone(),
        receiver,
        Arc::clone(queue.metrics()),
        bus.clone(),
        catalog,
    ));

    let servico = SyslogService {
        ingestor,
        sources,
        bus,
        matcher,
        templates,
    };
    ctx.shared_store.insert(servico.clone());
    Ok(servico)
}

/// Abre os sockets. Devolve as portas efetivas — no teste elas vêm de `porta 0`,
/// e é assim que dois testes de rede não colidem.
///
/// # Errors
///
/// Falha ao abrir um dos sockets.
pub async fn spawn_listeners(
    servico: &SyslogService,
    config: &SyslogConfig,
) -> AppResult<(u16, u16)> {
    let udp = listener::spawn_udp(config.udp_port, servico.ingestor.clone()).await?;
    let tcp = listener::spawn_tcp(config.tcp_port, servico.ingestor.clone()).await?;
    Ok((udp, tcp))
}
