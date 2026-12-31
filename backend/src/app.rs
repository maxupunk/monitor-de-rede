use crate::migrator::Migrator;
use async_trait::async_trait;
use axum::Router as AxumRouter;
use loco_rs::{
    app::{serve_router, AppContext, Hooks, Initializer},
    bgworker::Queue,
    boot::{create_app, BootResult, ServeParams, StartMode},
    config::Config,
    controller::AppRoutes,
    db,
    environment::Environment,
    logger,
    task::Tasks,
    Result,
};
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};
use std::{future::Future, path::Path, time::Duration};
use tokio_util::sync::CancellationToken;
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};

use crate::{
    initializers::ai::AiInitializer,
    initializers::areas::AreasInitializer,
    initializers::btest::BtestInitializer,
    initializers::firewall::FirewallInitializer,
    initializers::link_tests::LinkTestsInitializer,
    initializers::monitoring::MonitoringInitializer,
    initializers::process_deps,
    initializers::secrets::SecretsInitializer,
    initializers::setup::SetupInitializer,
    initializers::syslog::SyslogInitializer,
    initializers::system_device::SystemDeviceInitializer,
    initializers::version::VersionInitializer,
    spa, tasks,
    tasks::scheduler_run::{SchedulerLoop, SchedulerRun},
};
use netmonitor_core::{models::_entities::users, models::tables};
#[allow(unused_imports)]
use netmonitor_nucleo::{controllers, services::syslog};

/// Os crates do workspace cujo log o filtro padrão precisa liberar.
const WORKSPACE_CRATES: &[&str] = &[
    "netmonitor_core",
    "netmonitor_nucleo",
    "netmonitor_network",
    "netmonitor_network_wifi",
    "netmonitor_network_link_tests",
    "netmonitor_servers",
    "netmonitor_servers_registry",
    "netmonitor_vpn",
    "netmonitor_assistant",
    "netmonitor_mcp",
    "netmonitor_firewall",
    "agent_protocol",
];

/// Quanto o encerramento espera as requisições em andamento. Abaixo dos 10 s
/// que o `docker stop` dá antes do `SIGKILL`.
const DRAIN_GRACE: Duration = Duration::from_secs(5);

pub struct App;
#[async_trait]
impl Hooks for App {
    fn app_name() -> &'static str {
        env!("CARGO_CRATE_NAME")
    }

    fn app_version() -> String {
        netmonitor_nucleo::app_version()
    }

    async fn boot(
        mode: StartMode,
        environment: &Environment,
        config: Config,
    ) -> Result<BootResult> {
        create_app::<Self, Migrator>(mode, environment, config).await
    }

    /// Dependências de processo, disponíveis em **todos** os modos.
    ///
    /// Este é o único gancho do Loco que roda tanto no `start` quanto no
    /// `task` e no `db migrate`: o `create_context` o chama antes de qualquer
    /// coisa (`loco_rs::boot::create_context`). Os `Initializer` **não**
    /// servem para isto — o `run_task` não os executa, e foi exatamente essa
    /// suposição que deixou o `scheduler` e o `probe` sem cliente ICMP e sem
    /// barramento de eventos, com todo monitor de ping caindo em `unknown`.
    async fn after_context(ctx: AppContext) -> Result<AppContext> {
        require_jwt_secret_in_production(&ctx.environment);
        require_postgres_outside_tests(&ctx.environment, &ctx.config.database.uri);
        // Todo pânico do processo vai ao log com o local e, dentro de uma
        // requisição, com o código do incidente que a tela mostra.
        netmonitor_nucleo::services::shared::incident::install_panic_hook();
        process_deps::install(&ctx);
        enable_sqlite_wal(&ctx).await;
        // O banco de logs é separado e tem migrator próprio. Fica aqui, e não
        // num `Initializer`, porque a purga de retenção roda no ciclo do
        // `scheduler` — que pode ser invocado como `task`, e o `run_task` não
        // executa initializers (ADR 007). Os *listeners*, esses sim, são
        // exclusivos do servidor e vivem em `initializers::syslog`.
        let database_url = ctx.config.database.uri.clone();
        syslog::db::install(&ctx, &database_url).await;

        // O **pipeline** de log (fila, escritor, barramento) monta aqui, e não
        // no `initializers::syslog`, por dois motivos que se somam:
        //
        // 1. `Hooks::init_logger` recebe o `AppContext` **depois** do
        //    `after_context` e **antes** dos initializers. É ali que a camada
        //    de `tracing` é instalada, e ela precisa da fila já existindo.
        // 2. `run_task` não executa initializers. Com a montagem lá, um
        //    processo `task scheduler_loop` ficaria sem log de aplicação
        //    nenhum — justamente o processo que mais tem o que contar.
        //
        // Os *listeners* continuam no initializer: abrir porta é coisa de
        // servidor.
        if let Err(error) = syslog::build(&ctx, &syslog::SyslogConfig::from_env()) {
            tracing::warn!(%error, "não foi possível montar o pipeline de logs");
        }
        Ok(ctx)
    }

    /// Instala a camada que grava o log da aplicação como log do dispositivo.
    ///
    /// Compõe com `logger::init_env_filter` e `logger::init_layer` do próprio
    /// Loco: a política de filtro e o formato continuam sendo os do
    /// `config.logger`, sem whitelist nem formato redeclarados aqui. O stdout
    /// segue intacto — é por ele que se opera o container —, e o evento não é
    /// duplicado dentro da aplicação: são dois destinos do **mesmo** evento.
    ///
    /// **O `file_appender` do Loco não é reproduzido**: nenhum `config/*.yaml`
    /// deste projeto o habilita, e copiar aqui um caminho de código que
    /// ninguém exercita seria dívida antes do primeiro uso. Ligá-lo pede
    /// acrescentar a camada correspondente nesta função — não há como fazê-lo
    /// pela configuração sozinha, porque o `init` do Loco deixou de rodar.
    fn init_logger(ctx: &AppContext) -> Result<bool> {
        let config = &ctx.config.logger;
        if !config.enable {
            // Logger desligado por configuração: nada a instalar, e o Loco
            // também não instalaria nada.
            return Ok(false);
        }

        let mut filtro =
            logger::init_env_filter::<Self>(config.override_filter.as_ref(), &config.level);
        // O filtro padrão do Loco só libera os módulos dele e o crate da
        // aplicação (`backend`). O código mora nos crates do workspace (ADR
        // 017): sem estas diretivas, o log de todos eles some. Quem define
        // `RUST_LOG` ou `override_filter` continua decidindo sozinho.
        if std::env::var_os("RUST_LOG").is_none() && config.override_filter.is_none() {
            for crate_name in WORKSPACE_CRATES {
                if let Ok(diretiva) = format!("{crate_name}={}", config.level).parse() {
                    filtro = filtro.add_directive(diretiva);
                }
            }
        }
        tracing_subscriber::registry()
            .with(logger::init_layer(std::io::stdout, &config.format, true))
            .with(syslog::app_layer::AppLogLayer)
            .with(filtro)
            .init();
        Ok(true)
    }

    async fn initializers(_ctx: &AppContext) -> Result<Vec<Box<dyn Initializer>>> {
        Ok(vec![
            Box::new(SetupInitializer),
            Box::new(SecretsInitializer),
            Box::new(AreasInitializer),
            Box::new(VersionInitializer),
            Box::new(MonitoringInitializer),
            Box::new(SystemDeviceInitializer),
            Box::new(SyslogInitializer),
            Box::new(FirewallInitializer),
            Box::new(AiInitializer),
            Box::new(BtestInitializer),
            Box::new(LinkTestsInitializer),
        ])
    }

    fn routes(ctx: &AppContext) -> AppRoutes {
        // `prefix` só vale para as rotas adicionadas depois dele (`add_route`
        // funde o prefixo no momento da adição). Tudo que é negócio vem depois,
        // sob `/api` (§5.6) — inclusive a identificação do serviço, que morava
        // em `GET /`. A raiz agora é da SPA (ver `Hooks::after_routes`), e uma
        // rota registrada vence o `fallback_service`: mantê-la lá devolveria
        // JSON a quem abrisse o endereço no navegador.
        let business_auth =
            axum::middleware::from_fn_with_state(ctx.clone(), controllers::auth_guard::require_jwt);
        AppRoutes::with_default_routes()
            .prefix("/api")
            .add_route(controllers::root::routes())
            .add_route(controllers::auth::routes())
            // O agente do probe não tem sessão de usuário: autentica-se pelo
            // `X-Probe-Token` dentro do handler (§7.10). Fora do guarda JWT.
            .add_route(controllers::probes::agent_routes())
            // Idem para o agente remoto (ADR 011): código de enrollment ou
            // token, validados no handler; o canal é um WebSocket de saída.
            .add_route(controllers::agents::agent_routes())
            // O gerenciador de pacotes do roteador não tem sessão: o espelho
            // (ADR 015 §10) confere o token da execução do plugin no handler.
            .add_route(netmonitor_network::controllers::package_mirror::routes())
            // O GitHub Actions não tem sessão: prova o repositório com o token
            // OIDC, conferido no handler (ADR 021). Fora do guarda JWT.
            .add_route(netmonitor_servers::controllers::deploys::hook_routes())
            // O GitHub App avisa os pushes (ADR 023): sem sessão, a assinatura
            // HMAC do app prova a origem. Fora do guarda JWT.
            .add_route(netmonitor_servers::controllers::deploy_builds::hook_routes())
            .add_route(controllers::dashboard::routes().layer(business_auth.clone()))
            .add_route(controllers::backup::routes().layer(business_auth.clone()))
            .add_route(controllers::storages::routes().layer(business_auth.clone()))
            .add_route(
                netmonitor_servers::controllers::databases::routes().layer(business_auth.clone()),
            )
            .add_route(controllers::sites::routes().layer(business_auth.clone()))
            .add_route(
                netmonitor_network::controllers::networks::routes().layer(business_auth.clone()),
            )
            .add_route(controllers::devices::routes().layer(business_auth.clone()))
            .add_route(controllers::monitors::routes().layer(business_auth.clone()))
            .add_route(
                netmonitor_network::controllers::discovery::routes().layer(business_auth.clone()),
            )
            .add_route(
                netmonitor_network::controllers::topology::routes().layer(business_auth.clone()),
            )
            .add_route(netmonitor_network::controllers::snmp::routes().layer(business_auth.clone()))
            .add_route(controllers::probes::routes().layer(business_auth.clone()))
            .add_route(controllers::agents::routes().layer(business_auth.clone()))
            .add_route(
                netmonitor_network::controllers::port_scan::routes().layer(business_auth.clone()),
            )
            .add_route(controllers::diagnostics::routes().layer(business_auth.clone()))
            .add_route(controllers::dns::routes().layer(business_auth.clone()))
            .add_route(controllers::dns_servers::routes().layer(business_auth.clone()))
            .add_route(
                netmonitor_servers::controllers::docker::routes().layer(business_auth.clone()),
            )
            .add_route(
                netmonitor_servers::controllers::docker_transfers::routes()
                    .layer(business_auth.clone()),
            )
            .add_route(
                netmonitor_servers::controllers::image_updates::routes()
                    .layer(business_auth.clone()),
            )
            .add_route(
                netmonitor_servers::controllers::deploys::routes().layer(business_auth.clone()),
            )
            .add_route(
                netmonitor_servers::controllers::deploy_builds::routes()
                    .layer(business_auth.clone()),
            )
            .add_route(
                netmonitor_servers_registry::controllers::routes().layer(business_auth.clone()),
            )
            .add_route(
                netmonitor_servers::controllers::deploy_github::routes()
                    .layer(business_auth.clone()),
            )
            .add_route(
                netmonitor_servers::controllers::ci_runners::routes().layer(business_auth.clone()),
            )
            .add_route(controllers::server_addresses::routes().layer(business_auth.clone()))
            .add_route(controllers::settings::routes().layer(business_auth.clone()))
            .add_route(controllers::users::routes().layer(business_auth.clone()))
            .add_route(controllers::me::routes().layer(business_auth.clone()))
            .add_route(
                netmonitor_network::controllers::vendors::routes().layer(business_auth.clone()),
            )
            .add_route(controllers::events::routes().layer(business_auth.clone()))
            .add_route(controllers::logs::routes().layer(business_auth.clone()))
            .add_route(controllers::maintenance_windows::routes().layer(business_auth.clone()))
            .add_route(controllers::audit::routes().layer(business_auth.clone()))
            .add_route(controllers::alerts::rules_routes().layer(business_auth.clone()))
            .add_route(controllers::alerts::routes().layer(business_auth.clone()))
            .add_route(controllers::areas::routes().layer(business_auth.clone()))
            .add_route(controllers::push::routes().layer(business_auth.clone()))
            .add_route(
                netmonitor_vpn::controllers::vpn_servers::routes().layer(business_auth.clone()),
            )
            .add_route(netmonitor_assistant::controllers::ai::routes().layer(business_auth.clone()))
            .add_route(
                netmonitor_assistant::controllers::ai_conversations::routes()
                    .layer(business_auth.clone()),
            )
            .add_route(
                netmonitor_assistant::controllers::ai_data_export::routes()
                    .layer(business_auth.clone()),
            )
            .add_route(netmonitor_mcp::controllers::routes().layer(business_auth.clone()))
            .add_route(
                netmonitor_network::controllers::plugins::routes().layer(business_auth.clone()),
            )
            .add_route(
                netmonitor_network_link_tests::controllers::routes().layer(business_auth.clone()),
            )
            .add_route(controllers::scheduled_tasks::routes().layer(business_auth.clone()))
            .add_route(netmonitor_network_wifi::controllers::routes().layer(business_auth.clone()))
            .add_route(netmonitor_firewall::routes().layer(business_auth.clone()))
            .add_route(netmonitor_vpn::controllers::vpn_peers::routes().layer(business_auth))
    }

    /// Monta a SPA depois das rotas — e só depois delas.
    ///
    /// O `fallback_service` do [`spa::mount`] atende o que não casou com rota
    /// nenhuma; qualquer caminho sob `/api` continua sendo da API. É esta
    /// inversão que aposenta o nginx: um processo, uma porta, uma origem.
    ///
    /// O middleware de incidente entra por último, e por isso por **fora** dos
    /// do Loco: vê o 500 que o `CatchPanic` dele produz e o troca pelo nosso
    /// corpo, com o código que liga a tela ao log.
    async fn after_routes(router: AxumRouter, ctx: &AppContext) -> Result<AxumRouter> {
        // O registry OCI (ADR 022) fica na raiz do host: o Docker exige
        // `/v2/`. Autentica pelo token do registry, não pela sessão.
        // O servidor MCP (ADR 024) também fica na raiz (`/mcp`) e autentica
        // exclusivamente pelo token pessoal `nmm_*`.
        let router = router
            .merge(netmonitor_servers_registry::api::routes().with_state(ctx.clone()))
            .merge(netmonitor_mcp::protocol::routes().with_state(ctx.clone()));
        Ok(spa::mount(router, &spa::web_root())
            .layer(axum::middleware::from_fn(
                netmonitor_nucleo::services::shared::incident::track,
            ))
            .layer(axum::middleware::from_fn(
                netmonitor_core::shared::stream_token::hide,
            ))
            // De onde veio cada requisição, resolvido uma vez com o
            // endereço real da conexão (só proxy confiável vale).
            .layer(axum::middleware::from_fn(
                netmonitor_core::shared::client_addr::stamp,
            )))
    }
    /// Serve até o sinal de encerramento e drena com prazo.
    ///
    /// O axum só devolve quando a **última** conexão fecha, e o SSE de uma aba
    /// aberta e o canal de um agente não fecham sozinhos: sem prazo, toda
    /// atualização terminava no `SIGKILL` do Docker, sem soltar a liderança,
    /// apagar temporários nem encerrar as sessões do banco.
    async fn serve(app: AxumRouter, ctx: &AppContext, serve_params: &ServeParams) -> Result<()> {
        // Só no servidor: uma `task` não emite nem confere sessão.
        if let Some(jwt) = ctx.config.auth.as_ref().and_then(|auth| auth.jwt.as_ref()) {
            if !is_usable_jwt_secret(&jwt.secret) {
                return Err(loco_rs::Error::string(
                    "JWT_SECRET não é base64 válido: nenhum login funcionaria. Gere uma com \
                     `openssl rand -base64 64 | tr -d '\\n'`",
                ));
            }
        }
        let stopping = CancellationToken::new();
        let on_shutdown = {
            let (ctx, stopping) = (ctx.clone(), stopping.clone());
            Box::pin(async move {
                Self::on_shutdown(&ctx).await;
                stopping.cancel();
            })
        };
        drain_until(
            serve_router(app, serve_params, on_shutdown),
            stopping.cancelled(),
            DRAIN_GRACE,
        )
        .await
    }

    /// Nenhum worker de fila registrado — o trabalho de background é o ciclo do
    /// `scheduler` e o agente do `probe`, ambos processos próprios.
    async fn connect_workers(_ctx: &AppContext, _queue: &Queue) -> Result<()> {
        Ok(())
    }

    #[allow(unused_variables)]
    fn register_tasks(tasks: &mut Tasks) {
        // tasks-inject (do not remove)
        tasks.register(tasks::user_create::UserCreate);
        tasks.register(tasks::auth_setup_token::AuthSetupToken);
        tasks.register(SchedulerRun);
        tasks.register(SchedulerLoop);
        tasks.register(tasks::probe_run::ProbeRun);
        tasks.register(tasks::probe_register::ProbeRegister);
        tasks.register(tasks::vpn_probe_register::VpnProbeRegister);
    }
    /// Limpa o esquema inteiro entre testes.
    ///
    /// A lista vive em [`tables::CREATION_ORDER`] e é percorrida ao contrário
    /// (filhos antes de pais). Tabelas ainda não migradas são puladas, então a
    /// lista já está completa desde a Fase 0 — nenhuma tabela nova precisa ser
    /// lembrada aqui depois.
    ///
    /// As memórias do processo chaveadas por id do banco vão junto: com o
    /// banco zerado, o monitor e a regra do próximo teste ganham os mesmos ids,
    /// e a baseline (ou a contagem de tolerância) do teste anterior batia uma
    /// regra que o teste novo nem criou. Saem pelo mesmo `invalidate` da
    /// restauração de backup (ADR 028); o estado em voo da coleta FDB, que em
    /// produção se esvazia sozinho, sai à parte.
    async fn truncate(ctx: &AppContext) -> Result<()> {
        tables::truncate_all(&ctx.db).await?;
        netmonitor_core::memory::IdKeyedMemories::from_context(ctx).invalidate();
        netmonitor_network::topology::fdb::coordinator::FdbCoordinator::from_context(ctx)
            .clear_state();
        netmonitor_network::topology::fdb::coordinator::clear_for_tests();
        Ok(())
    }
    async fn seed(ctx: &AppContext, base: &Path) -> Result<()> {
        db::seed::<users::ActiveModel>(&ctx.db, &base.join("users.yaml").display().to_string())
            .await?;
        Ok(())
    }
}

/// Espera o servidor terminar; depois de `stopping`, no máximo `grace`.
async fn drain_until(
    server: impl Future<Output = Result<()>>,
    stopping: impl Future<Output = ()>,
    grace: Duration,
) -> Result<()> {
    tokio::select! {
        outcome = server => outcome,
        () = async {
            stopping.await;
            tokio::time::sleep(grace).await;
        } => {
            tracing::info!("encerrando com conexões ainda abertas (SSE, agentes)");
            Ok(())
        }
    }
}

/// Falha o boot em produção se `JWT_SECRET` não estiver definida.
///
/// O Loco assina JWT com HS512 a partir de uma chave base64 vinda do ambiente.
/// Deixar um default no `production.yaml` ou no `docker-compose.yml` é o mesmo
/// que publicar a chave no repositório: qualquer um que leia o código consegue
/// forjar tokens de admin. Por isso a produção exige a variável explicitamente.
fn require_jwt_secret_in_production(environment: &Environment) {
    if *environment != Environment::Production {
        return;
    }

    let jwt_secret = std::env::var("JWT_SECRET")
        .ok()
        .filter(|value| !value.trim().is_empty());
    assert!(
        jwt_secret.is_some(),
        "JWT_SECRET é obrigatória em production: sem ela a assinatura de JWT usa um segredo que \
         está no código-fonte"
    );
}

/// O Loco decodifica o segredo a cada token emitido ou conferido: um valor fora
/// do base64 sobe o servidor e devolve 500 em todo login.
fn is_usable_jwt_secret(secret: &str) -> bool {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD
        .decode(secret)
        .is_ok_and(|key| !key.is_empty())
}

/// Produção e desenvolvimento rodam em PostgreSQL; o SQLite é só o banco da
/// suíte de testes (ADR 020). Um banco só fora dos testes evita duas
/// configurações e dois comportamentos de concorrência para a mesma
/// instalação — e a coordenação entre processos (LISTEN/NOTIFY, líder por
/// *advisory lock*) só existe no PostgreSQL.
///
/// Falha alto no boot, como a `JWT_SECRET`: subir em SQLite fora dos testes
/// seria trocar de banco sem ninguém perceber.
fn require_postgres_outside_tests(environment: &Environment, database_url: &str) {
    assert!(
        database_allowed(environment, database_url),
        "DATABASE_URL aponta para SQLite no ambiente {environment}: fora dos testes o NetMonitor \
         roda só em PostgreSQL. Em desenvolvimento, suba o banco com \
         `docker compose -f docker-compose.dev.yml up -d`"
    );
}

fn database_allowed(environment: &Environment, database_url: &str) -> bool {
    *environment == Environment::Test || !database_url.trim_start().starts_with("sqlite:")
}

/// Liga o WAL quando o banco é SQLite — hoje, só o banco da suíte de testes,
/// que roda o servidor e o scheduler no mesmo arquivo.
///
/// No modo padrão (`delete`) um `INSERT` bloqueia toda leitura, e o servidor
/// virou um processo só: o ciclo do scheduler grava resultados enquanto a tela
/// consulta o histórico. Com WAL, leitor e escritor convivem — é a diferença
/// entre o SQLite servir de banco de produção e não servir.
///
/// `journal_mode` é propriedade **do arquivo**, não da conexão: gravado uma
/// vez, vale para sempre e para todo processo que abrir o banco. Por isso um
/// `PRAGMA` no boot basta, e por isso ele não precisa entrar no pool.
///
/// O `busy_timeout` de 5 s que serializa dois escritores já vem do `sqlx`.
///
/// Falha aqui não derruba o boot: um banco em modo `delete` é mais lento, não
/// inutilizável — e no Postgres a função nem chega a executar.
async fn enable_sqlite_wal(ctx: &AppContext) {
    if ctx.db.get_database_backend() != DatabaseBackend::Sqlite {
        return;
    }
    let pragma = Statement::from_string(DatabaseBackend::Sqlite, "PRAGMA journal_mode = WAL;");
    match ctx.db.query_one_raw(pragma).await {
        Ok(_) => tracing::debug!("SQLite em WAL"),
        Err(error) => tracing::warn!(%error, "não foi possível ligar o WAL do SQLite"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jwt_secret_fora_do_base64_nao_serve() {
        assert!(is_usable_jwt_secret("v06Wz0VIum5J6JzeKtFl"));
        assert!(!is_usable_jwt_secret("minha senha!"));
        assert!(!is_usable_jwt_secret("abc"));
    }

    #[tokio::test]
    async fn conexao_que_nunca_fecha_nao_segura_o_encerramento() {
        let grace = Duration::from_millis(20);
        let stopping = CancellationToken::new();
        let drained = drain_until(std::future::pending(), stopping.cancelled(), grace);
        tokio::pin!(drained);

        // Sem sinal, o prazo nem começa a contar.
        assert!(tokio::time::timeout(grace * 5, &mut drained).await.is_err());
        stopping.cancel();
        tokio::time::timeout(Duration::from_secs(5), &mut drained)
            .await
            .expect("o encerramento ficou preso")
            .expect("encerra sem erro");
    }

    #[test]
    fn sqlite_so_nos_testes() {
        let sqlite = "sqlite://netmonitor_test.sqlite?mode=rwc";
        let postgres = "postgres://netmonitor@127.0.0.1:15432/netmonitor_dev";
        assert!(database_allowed(&Environment::Test, sqlite));
        assert!(database_allowed(&Environment::Test, postgres));
        assert!(!database_allowed(&Environment::Development, sqlite));
        assert!(!database_allowed(&Environment::Production, sqlite));
        assert!(!database_allowed(
            &Environment::Any("staging".into()),
            sqlite
        ));
        assert!(database_allowed(&Environment::Production, postgres));
    }
}
