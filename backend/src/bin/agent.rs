//! `netmonitor-agent` — o agente que roda nos servidores remotos (ADR 011 / ADR 034).
//!
//! Não sobe o Loco nem abre banco: lê o ambiente (e `<state_dir>/agent.env`
//! quando ausente do processo, como no Windows Service), obtém o token
//! (enrollment na primeira vez), amostra host e containers e mantém o canal de
//! saída com a central. Ver `services::agent_runtime`.
//!
//! No Windows:
//! - `--service`: integra ao Windows Service Control Manager (`NetMonitorAgent`).
//! - sem `--service`: executa em modo console (Ctrl+C).

use backend::registries;

use netmonitor_core::{
    agents::targets::DeviceNetworks, monitoring::CheckDeps,
    network_tools::ping_client::PingClientCell,
};
use netmonitor_nucleo::services::agent_runtime::{
    client::{self, AgentExit, AgentHost},
    config::{self, AgentConfig},
    update::{self, StagedExecOutcome},
    windows_service::{self, ServiceOutcome, UPGRADE_EXIT_CODE},
};
use tokio_util::sync::CancellationToken;
use tracing_subscriber::EnvFilter;

fn main() {
    // Carrega `<state_dir>/agent.env` antes de subir threads ou o logger, para
    // que Windows Service e console respeitem `--state-dir`, `AGENT_LOG`,
    // `AGENT_SERVER_URL`, `AGENT_ALLOW`, `AGENT_RUNNER_*`, etc. Variáveis já
    // definidas no processo vencem (exceto `--state-dir` explícito da CLI).
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cli_state_dir = config::state_dir_from_args(&args);
    config::load_env_file_for_state_dir(cli_state_dir.as_deref());

    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_env("AGENT_LOG").unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    if windows_service::is_service_mode_args(&args) {
        if let Err(error) = windows_service::run(|shutdown| run_agent_blocking(shutdown, true)) {
            tracing::error!(%error, "falha ao executar o agente como serviço Windows");
            std::process::exit(2);
        }
        return;
    }

    let shutdown = CancellationToken::new();
    let outcome = run_agent_blocking(shutdown, false);
    match outcome {
        ServiceOutcome::Stopped => {}
        ServiceOutcome::ConfigError => std::process::exit(2),
        ServiceOutcome::Upgrade => std::process::exit(UPGRADE_EXIT_CODE as i32),
    }
}

fn run_agent_blocking(shutdown: CancellationToken, service_mode: bool) -> ServiceOutcome {
    let config = match AgentConfig::from_env() {
        Ok(config) => config,
        Err(error) => {
            tracing::error!(%error, "configuração inválida do agente");
            return ServiceOutcome::ConfigError;
        }
    };
    // Autoatualização (ADR 031/034): um binário mais novo já preparado assume
    // daqui, antes de qualquer conexão.
    if update::exec_staged_if_newer_with_mode(&config.state_dir, service_mode)
        == StagedExecOutcome::ExitForServiceRestart
    {
        return ServiceOutcome::Upgrade;
    }

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(error) => {
            tracing::error!(%error, "não foi possível iniciar o runtime async do agente");
            return ServiceOutcome::ConfigError;
        }
    };

    runtime.block_on(async move {
        tracing::info!(
            versao = %netmonitor_core::build::app_version(),
            central = %config.server_url,
            politica = ?config.policy.permissions(),
            modo = if service_mode { "windows-service" } else { "console" },
            "iniciando o agente NetMonitor"
        );
        // As peças das áreas (ponto de montagem do agente): os tipos de monitor
        // com a Engine local, os comandos e o Docker deste host.
        let deps = CheckDeps {
            ping: Some(PingClientCell::open()),
            checkers: registries::agent_monitor_checkers(),
        };
        let (firewall_handler, firewall) = registries::agent_firewall_components(&config.state_dir);
        let host = AgentHost {
            handlers: registries::agent_command_handlers_with_firewall(
                &deps,
                DeviceNetworks::from_env(),
                firewall_handler,
            ),
            docker: registries::agent_host_docker(),
            firewall,
            deps,
        };
        if !service_mode {
            let signal_token = shutdown.clone();
            tokio::spawn(async move {
                wait_for_shutdown_signal().await;
                tracing::info!("sinal de encerramento recebido; finalizando o agente");
                signal_token.cancel();
            });
        }

        let state_dir = config.state_dir.clone();
        if client::run_until_shutdown(config, host, shutdown).await == AgentExit::Upgrade {
            let _ = update::exec_prepared_upgrade_with_mode(&state_dir, service_mode);
            // No modo serviço Windows o executável novo já está no lugar; em
            // falha da troca, sair com 75 deixa o supervisor (SCM/systemd/Docker)
            // reiniciar e tentar novamente na partida.
            return ServiceOutcome::Upgrade;
        }
        ServiceOutcome::Stopped
    })
}

async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut term = match signal(SignalKind::terminate()) {
            Ok(sig) => Some(sig),
            Err(error) => {
                tracing::warn!(%error, "não foi possível registrar SIGTERM");
                None
            }
        };
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = async {
                if let Some(sig) = term.as_mut() {
                    sig.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
