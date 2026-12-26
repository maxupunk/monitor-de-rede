//! Integração do `netmonitor-agent` com o Windows Service Control Manager (ADR 034).
//!
//! Quando iniciado com `--service` no Windows, o agente se registra no SCM sob
//! o nome [`SERVICE_NAME`] (`NetMonitorAgent`) e converte os controles
//! `ServiceControl::Stop` e `ServiceControl::Shutdown` no cancelamento do
//! [`CancellationToken`] para encerramento gracioso. Sem `--service`, roda em
//! modo console (Ctrl+C).

use tokio_util::sync::CancellationToken;

/// Nome registrado no Windows Service Control Manager (`sc.exe create NetMonitorAgent`).
pub const SERVICE_NAME: &str = "NetMonitorAgent";

/// Código de saída usado quando o agente posicionou um binário novo e precisa
/// ser reiniciado pelo supervisor (SCM `sc.exe failure` ou systemd/Docker).
pub const UPGRADE_EXIT_CODE: u32 = 75;

/// Resultado da execução do agente devolvido ao ciclo de vida do serviço.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceOutcome {
    /// Encerramento normal solicitado pelo SCM ou por sinal de parada.
    Stopped,
    /// Autoatualização preparada e posicionada: o supervisor deve reiniciar.
    Upgrade,
    /// Configuração ausente ou inválida (não vale reiniciar em laço).
    ConfigError,
}

/// Retorna `true` quando `--service` foi passado na linha de comando.
#[must_use]
pub fn is_service_mode() -> bool {
    let args: Vec<String> = std::env::args().skip(1).collect();
    is_service_mode_args(&args)
}

/// Função pura para detectar a flag `--service` em argumentos de CLI.
#[must_use]
pub fn is_service_mode_args(args: &[String]) -> bool {
    args.iter().any(|arg| arg == "--service")
}

#[cfg(windows)]
mod platform {
    use std::{
        ffi::OsString,
        sync::{Mutex, OnceLock},
        time::Duration,
    };

    use tokio_util::sync::CancellationToken;
    use windows_service::{
        define_windows_service,
        service::{
            ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus,
            ServiceType,
        },
        service_control_handler::{self, ServiceControlHandlerResult},
        service_dispatcher,
    };

    use super::{ServiceOutcome, SERVICE_NAME, UPGRADE_EXIT_CODE};

    type RunnerBox = Box<dyn FnOnce(CancellationToken) -> ServiceOutcome + Send + 'static>;

    fn runner_slot() -> &'static Mutex<Option<RunnerBox>> {
        static SLOT: OnceLock<Mutex<Option<RunnerBox>>> = OnceLock::new();
        SLOT.get_or_init(|| Mutex::new(None))
    }

    define_windows_service!(ffi_service_main, service_main);

    fn service_main(_arguments: Vec<OsString>) {
        let Some(runner) = runner_slot()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        else {
            return;
        };

        let shutdown = CancellationToken::new();
        let stop_signal = shutdown.clone();
        let status_handle = match service_control_handler::register(SERVICE_NAME, move |event| {
            match event {
                ServiceControl::Stop | ServiceControl::Shutdown => {
                    tracing::info!(
                        ?event,
                        "controle de serviço Windows recebido; finalizando o agente"
                    );
                    stop_signal.cancel();
                    ServiceControlHandlerResult::NoError
                }
                ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
                _ => ServiceControlHandlerResult::NotImplemented,
            }
        }) {
            Ok(handle) => handle,
            Err(error) => {
                tracing::error!(%error, "falha ao registrar manipulador de controle do serviço Windows");
                return;
            }
        };

        let _ = status_handle.set_service_status(ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state: ServiceState::Running,
            controls_accepted: ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN,
            exit_code: ServiceExitCode::NO_ERROR,
            checkpoint: 0,
            wait_hint: Duration::default(),
            process_id: None,
        });

        let outcome = runner(shutdown);

        match outcome {
            ServiceOutcome::Stopped => {
                let _ = status_handle.set_service_status(ServiceStatus {
                    service_type: ServiceType::OWN_PROCESS,
                    current_state: ServiceState::Stopped,
                    controls_accepted: ServiceControlAccept::empty(),
                    exit_code: ServiceExitCode::NO_ERROR,
                    checkpoint: 0,
                    wait_hint: Duration::default(),
                    process_id: None,
                });
            }
            ServiceOutcome::ConfigError => {
                let _ = status_handle.set_service_status(ServiceStatus {
                    service_type: ServiceType::OWN_PROCESS,
                    current_state: ServiceState::Stopped,
                    controls_accepted: ServiceControlAccept::empty(),
                    exit_code: ServiceExitCode::ServiceSpecific(2),
                    checkpoint: 0,
                    wait_hint: Duration::default(),
                    process_id: None,
                });
            }
            ServiceOutcome::Upgrade => {
                // Reporta StopPending e sai com código 75 para o SCM disparar
                // a ação de recuperação (`sc.exe failure`) no novo executável.
                let _ = status_handle.set_service_status(ServiceStatus {
                    service_type: ServiceType::OWN_PROCESS,
                    current_state: ServiceState::StopPending,
                    controls_accepted: ServiceControlAccept::empty(),
                    exit_code: ServiceExitCode::ServiceSpecific(UPGRADE_EXIT_CODE),
                    checkpoint: 1,
                    wait_hint: Duration::from_secs(5),
                    process_id: None,
                });
                std::process::exit(UPGRADE_EXIT_CODE as i32);
            }
        }
    }

    pub fn run<F>(runner: F) -> Result<(), String>
    where
        F: FnOnce(CancellationToken) -> ServiceOutcome + Send + 'static,
    {
        *runner_slot()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Box::new(runner));
        service_dispatcher::start(SERVICE_NAME, ffi_service_main).map_err(|error| {
            format!("não foi possível iniciar o serviço Windows '{SERVICE_NAME}': {error}")
        })
    }
}

#[cfg(not(windows))]
mod platform {
    use tokio_util::sync::CancellationToken;

    use super::ServiceOutcome;

    pub fn run<F>(_runner: F) -> Result<(), String>
    where
        F: FnOnce(CancellationToken) -> ServiceOutcome + Send + 'static,
    {
        Err("o modo --service só é suportado no Windows".to_string())
    }
}

/// Conecta o processo ao Windows Service Control Manager e executa `runner`.
///
/// # Errors
///
/// Fora do Windows ou quando o processo não foi iniciado pelo SCM.
pub fn run<F>(runner: F) -> Result<(), String>
where
    F: FnOnce(CancellationToken) -> ServiceOutcome + Send + 'static,
{
    platform::run(runner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detecta_flag_service_nos_argumentos() {
        assert!(!is_service_mode_args(&[]));
        assert!(!is_service_mode_args(&["--console".into()]));
        assert!(is_service_mode_args(&["--service".into()]));
        assert!(is_service_mode_args(&["--foo".into(), "--service".into()]));
    }
}
