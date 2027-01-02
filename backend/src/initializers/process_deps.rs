//! Dependências que existem **uma vez por processo**, em qualquer modo.
//!
//! Chamado de [`crate::app::App::after_context`], que é o único gancho do Loco
//! executado tanto no `start` quanto no `task`, no `scheduler` e no
//! `db migrate` — `loco_rs::boot::create_context` o invoca antes de tudo.
//!
//! **Por que não um `Initializer`.** O `run_task` do Loco não roda initializers
//! (`loco_rs::boot::run_task` só registra e executa a tarefa; quem chama
//! `H::before_run` e `initializer.before_run` é o `run_app`). Enquanto estas
//! dependências viveram num initializer, os processos `scheduler` e `probe`
//! subiam com o `shared_store` vazio: todo monitor de ping gravava `unknown`
//! com "Cliente ICMP não inicializado", e o relay de eventos reclamava a cada
//! ciclo. Aqui, não há modo que escape.

use loco_rs::app::AppContext;
use netmonitor_core::cluster::{leadership::Leadership, Coordination};

use netmonitor_nucleo::{
    services::agents::hub::AgentHub,
    services::auth::stream_ticket::StreamTickets,
    services::events::{EventBus, Interests, Presence},
    services::monitoring::checkers::ping::PingClientCell,
};

use netmonitor_assistant::{approvals::ApprovalDesk, decider::runtime::DeciderRuntime};

use netmonitor_network::{
    discovery::service::ScanSessionService, topology::fdb::coordinator::FdbCoordinator,
};

use netmonitor_servers::{
    ci_runners::supervisor::RunnerSupervisor,
    docker::log_stream::LogStreams,
    image_updates::{dispatcher::ImageUpdateDispatcher, governor::RegistryGovernor},
};

/// Popula o `shared_store` do contexto.
///
/// Não devolve `Result` de propósito: um erro aqui abortaria **todo** comando,
/// inclusive `db migrate` e `doctor`. Ver a nota sobre o ICMP abaixo.
pub fn install(ctx: &AppContext) {
    // Puramente em memória, não falham.
    // O dialeto do banco decide, uma vez, como os processos da central se
    // coordenam (ADR 024): no PostgreSQL o barramento já nasce avisando e
    // escutando os outros processos, e a liderança das rotinas é disputada.
    let coordination = Coordination::for_database(&ctx.db);
    let bus: EventBus = coordination.start_event_bus();
    ctx.shared_store.insert(bus.clone());
    Leadership::install(ctx, coordination);
    ctx.shared_store
        .insert(ScanSessionService::create(bus.clone()));
    // Coordenador único de coleta FDB em segundo plano (cooldown de tentativas +
    // worker com debounce para resolução global da topologia MAC/FDB, ADR 027).
    FdbCoordinator::install(ctx);
    // Registro das conexões de agentes e dos logs em follow. Só o processo da
    // API os povoa, mas existir vazio em todo processo evita um "não
    // inicializado" em quem apenas consulta (ADR 011).
    AgentHub::install(ctx);
    LogStreams::install(ctx);
    RunnerSupervisor::install(ctx);
    RegistryGovernor::install(ctx);
    ImageUpdateDispatcher::install(ctx);
    // Quem está com o NetMonitor aberto (stream SSE): decide se um pedido de
    // aprovação da IA vira notificação no celular.
    Presence::install(ctx);
    // Os bilhetes que já abriram um stream neste processo.
    StreamTickets::install(ctx);
    // O que as abas estão olhando: decide se os agentes mandam o estado ao
    // vivo do Docker (ARQ-05) e o tráfego ao vivo do Firewall (ADR 036).
    Interests::install(ctx);
    bus.attach_interests(Interests::from_context(ctx));
    // Memória composta do módulo Firewall (ADR 028) instalada ANTES de
    // `DetectionEngine::install` e `FirewallTrafficService::install` para que
    // ambos anexem suas sub-memórias na mesma instância registrada em
    // `IdKeyedMemories` (evita instância temporária descartada).
    netmonitor_firewall::memory::FirewallMemory::install(
        ctx,
        netmonitor_firewall::memory::FirewallMemory::new(),
    );
    netmonitor_firewall::services::apply::TargetApplyLocks::install(ctx);
    // Observadores síncronos do pipeline de syslog (instalado antes de
    // `syslog::build` em `after_context`, ADR 036).
    let detection_engine = netmonitor_firewall::detection::DetectionEngine::install(ctx);
    let firewall_traffic = netmonitor_firewall::traffic::FirewallTrafficService::new();
    // Base GeoIP local (~11 MiB `.csv.gz`) só é lida fora dos testes: nos testes
    // de integração `after_context` roda centenas de vezes no mesmo processo e
    // reler/descomprimir ~1M faixas em debug por teste multiplicava a suíte.
    if ctx.environment != loco_rs::environment::Environment::Test {
        let _ = firewall_traffic.geoip.load_from_disk();
    }
    firewall_traffic.consumers.register(std::sync::Arc::new(
        netmonitor_firewall::detection::DetectionTrafficConsumer::new(
            ctx.clone(),
            detection_engine.clone(),
        ),
    ));
    netmonitor_firewall::traffic::FirewallTrafficService::install(ctx, firewall_traffic.clone());
    let mut syslog_observers: Vec<std::sync::Arc<dyn netmonitor_core::syslog::SyslogObserver>> =
        vec![firewall_traffic.syslog_observer()];
    if tokio::runtime::Handle::try_current().is_ok() {
        syslog_observers.push(std::sync::Arc::new(
            netmonitor_firewall::detection::DetectionSyslogObserver::spawn(
                ctx.clone(),
                detection_engine,
            ),
        ));
    }
    netmonitor_core::syslog::SyslogObservers::install(ctx, syslog_observers);
    // O que a central lembra entre ciclos por id do banco — a tolerância e a
    // baseline dos alertas, a telemetria dos túneis, o roaming Wi-Fi, a
    // cadência SNMP — e o `invalidate` único que as esquece (ADR 028). Depois
    // do barramento (o aviso entre processos) e do coordenador FDB.
    crate::registries::install_id_keyed_memories(ctx);
    ApprovalDesk::install(ctx);
    DeciderRuntime::install(ctx);
    // Os tipos de monitor das áreas (ADR 017, `MonitorChecker`). Na central
    // não há Docker Engine (ADR 014): o monitor de container responde que o
    // Docker daqui é do agente local quando a execução local de reserva o roda.
    ctx.shared_store
        .insert(crate::registries::monitor_checkers(None));
    // O que a área VPN pede ao resto da central (motor de alertas,
    // apresentação de dispositivo, endereços): o scheduler avalia os túneis.
    ctx.shared_store.insert(crate::registries::vpn_central());
    // O que a área Rede pede ao resto da central (motor de alertas): o
    // scheduler coleta o SNMP e avalia as interfaces.
    ctx.shared_store
        .insert(crate::registries::network_central());
    // O que a área Servidores pede ao resto da central (canais de
    // notificação e Web Push): os avisos do deploy contínuo.
    ctx.shared_store
        .insert(crate::registries::servers_central());
    // O que o módulo Firewall pede ao resto da central (alertas, templates,
    // notificações — ADR 036).
    ctx.shared_store
        .insert(crate::registries::firewall_central());
    // O que as áreas fazem no ciclo do scheduler e na purga (registro de
    // rotinas) e os monitores que elas executam em grupo (o SNMP).
    ctx.shared_store
        .insert(crate::registries::area_routines(&ctx.shared_store));
    ctx.shared_store.insert(crate::registries::image_stores());
    ctx.shared_store.insert(crate::registries::monitor_groups());
    // As políticas das áreas opcionais (o que desligar cada uma implica).
    ctx.shared_store
        .insert(netmonitor_core::areas::AreaPolicies::new(
            crate::registries::area_policies(),
        ));
    // O acesso ao equipamento que a Rede oferece ao núcleo (identidade SNMP,
    // Wi-Fi, credencial e shell da ativação do log).
    netmonitor_core::devices::access::install(ctx, crate::registries::device_access());
    // O lado central dos comandos das áreas aos agentes (varredura + firewall).
    ctx.shared_store
        .insert(crate::registries::agent_command_dispatchers(ctx));
    // A IA (ADR 017, Fase 8): o classificador do núcleo pelo Decisor, o que o
    // assistente pede ao resto da central e o catálogo de ferramentas que as
    // áreas contribuem. Aqui, e não num initializer: o scheduler classifica
    // logs e roda tarefas agendadas com essas ferramentas.
    netmonitor_core::classifier::install(ctx, crate::registries::classifier());
    ctx.shared_store
        .insert(crate::registries::assistant_central());
    crate::registries::install_dashboard_widgets();
    crate::registries::install_ai_tools();
    netmonitor_core::mcp::install_deploy_app_catalog(ctx, crate::registries::deploy_app_catalog());

    // O socket ICMP é a única peça que pode falhar, e falha por configuração do
    // ambiente, não por bug: sem `net.ipv4.ping_group_range` liberado, o
    // `SOCK_DGRAM` volta `EPERM` (ADR 003). Derrubar o `db migrate` por causa
    // disso travaria a stack inteira, então aqui o erro vira aviso — e a célula
    // tenta de novo a cada uso, para o ping voltar sozinho quando o sysctl for
    // liberado, sem reiniciar o processo.
    //
    // Quem realmente precisa do cliente descobre no lugar certo: o
    // `PingClient::from_context` devolve erro nomeado, que vira a mensagem do
    // `monitor_results` e da descoberta.
    ctx.shared_store.insert(PingClientCell::open());
}
