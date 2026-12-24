//! Integração com a Docker Engine.
//!
//! Esta é a única fronteira do sistema que conhece `bollard`. Controllers
//! trabalham apenas com DTOs da aplicação e nunca executam o binário `docker`.
//!
//! O código daqui que fala com a Engine ([`source::LocalEngine`] e os módulos
//! que ele usa) roda **no agente** — o remoto e o local, ao lado da central
//! (ADR 014). O processo da API não monta o socket: vê todo host Docker pelo
//! canal do agente ([`hosts`]).

pub mod builds;
pub mod ci_runners;
pub mod cli;
pub mod compose;
pub mod engine;
pub mod hosts;
mod image_defaults;
pub(crate) mod lifecycle_guard;
pub mod log_clear;
pub mod log_stream;
pub mod maintenance;
pub mod metrics;
pub mod operations;
pub mod project_prune;
pub(crate) mod project_turn;
pub mod protection;
pub mod realtime;
pub mod remote_engine;
pub mod source;
mod stability;
pub mod stacks;
pub mod transfers;
pub mod update;
pub mod volume_export;
pub mod volume_import;
pub mod volume_sync;

#[cfg(not(test))]
use std::sync::{Arc, Mutex, Weak};
use std::{future::Future, time::Duration};

use bollard::Docker;

use netmonitor_core::shared::errors::{AppError, AppResult};

/// Um cliente por runtime vivo: o `bollard` mantém um pool de conexões preso
/// ao runtime que as abriu, e um cliente de um runtime já encerrado só
/// devolve "Engine indisponível". O `alive` é o sinal de vida desse runtime
/// (uma tarefa nele segura o `Arc`; ela some quando ele acaba): morto, o
/// cliente é recriado no runtime de quem pede. Nos testes do próprio crate
/// não se cacheia; nos de integração (cada `#[tokio::test]` com o seu
/// runtime, a biblioteca sem `cfg(test)`) é o sinal de vida que separa um
/// teste do outro.
#[cfg(not(test))]
struct CachedClient {
    docker: Docker,
    alive: Weak<()>,
}

#[cfg(not(test))]
static CACHED_CLIENT: Mutex<Option<CachedClient>> = Mutex::new(None);

const OPERATION_TIMEOUT: Duration = Duration::from_secs(12);

/// Iniciar, parar, reiniciar e remover um container. O `stop` espera o
/// `stop_grace_period` do próprio container (10 s por padrão, e o compose
/// costuma aumentar) antes de matar o processo: com o teto de 12 s das
/// consultas, a Engine seguia parando o container enquanto a tela recebia
/// "Engine indisponível".
pub const LIFECYCLE_TIMEOUT: Duration = Duration::from_secs(3 * 60);

pub const DISABLED_REASON: &str =
    "Integração Docker desativada: DOCKER_ENABLED=false no ambiente do agente";
pub const UNAVAILABLE_REASON: &str = "O agente não conseguiu acessar a Docker Engine. A Engine pode estar desligada, o socket pode não estar montado no container do agente ou ele pode não ter permissão";

pub use agent_protocol::docker::DockerError;

/// Uma chamada que prepara ou desmonta um container auxiliar (exportação,
/// gravação, `rsync`): criar, ligar e conferir volume e imagem. Com a Engine
/// ocupada — outros containers subindo ao mesmo tempo — elas passam fácil do
/// teto de 12 s das consultas, e cair aqui derrubaria a cópia inteira; o
/// teto é o das ações de ciclo de vida.
pub(crate) async fn helper_call<T>(
    future: impl Future<Output = Result<T, bollard::errors::Error>>,
) -> Result<T, DockerError> {
    call_within(LIFECYCLE_TIMEOUT, future).await
}

/// Tentativas de remover um container auxiliar.
const HELPER_REMOVE_ATTEMPTS: u32 = 5;

/// Remove um container auxiliar (exportação, gravação, `rsync`, limpeza de
/// log), insistindo: com a Engine ocupada, uma remoção só pode passar do teto
/// e falhar calada — e o auxiliar ficaria no host para sempre, prendendo o
/// volume que monta. "Não existe" conta como removido.
pub(crate) async fn remove_helper(id: &str) {
    let Ok(client) = client() else { return };
    for attempt in 1..=HELPER_REMOVE_ATTEMPTS {
        let removed = call_within(
            LIFECYCLE_TIMEOUT,
            client.remove_container(
                id,
                Some(bollard::container::RemoveContainerOptions {
                    force: true,
                    ..Default::default()
                }),
            ),
        )
        .await;
        match removed {
            Ok(()) | Err(DockerError::NotFound) => return,
            Err(error) => {
                tracing::debug!(id, attempt, %error, "auxiliar não saiu; de novo");
                tokio::time::sleep(Duration::from_secs(u64::from(attempt))).await;
            }
        }
    }
    tracing::warn!(id, "auxiliar não foi removido");
}

/// Roda `work` até o fim numa tarefa própria, mesmo que quem pediu desista
/// (a central cancela a abertura da ponte): uma abertura cortada entre criar
/// e iniciar um auxiliar o deixaria parado no host. O que ela devolver sem
/// ninguém esperando é descartado — e cada auxiliar se encerra e se remove
/// quando a ponte dele é descartada.
pub(crate) async fn to_completion<T: Send + 'static>(
    work: impl Future<Output = Result<T, DockerError>> + Send + 'static,
) -> Result<T, DockerError> {
    tokio::spawn(work)
        .await
        .unwrap_or(Err(DockerError::Unavailable))
}

#[must_use]
pub fn enabled() -> bool {
    !std::env::var("DOCKER_ENABLED").is_ok_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "false" | "0" | "no" | "off"
        )
    })
}

pub fn client() -> Result<Docker, DockerError> {
    if !enabled() {
        return Err(DockerError::Disabled);
    }
    cached_or_connect()
}

#[cfg(not(test))]
fn cached_or_connect() -> Result<Docker, DockerError> {
    let mut guard = CACHED_CLIENT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(cached) = guard.as_ref() {
        if cached.alive.strong_count() > 0 {
            return Ok(cached.docker.clone());
        }
    }
    let docker = connect()?;
    // Fora de um runtime não há a quem prender o pool: não se cacheia.
    *guard = tokio::runtime::Handle::try_current().ok().map(|runtime| {
        let token = Arc::new(());
        let alive = Arc::downgrade(&token);
        runtime.spawn(async move {
            let _token = token;
            std::future::pending::<()>().await;
        });
        CachedClient {
            docker: docker.clone(),
            alive,
        }
    });
    Ok(docker)
}

#[cfg(test)]
fn cached_or_connect() -> Result<Docker, DockerError> {
    connect()
}

fn connect() -> Result<Docker, DockerError> {
    Docker::connect_with_local_defaults().map_err(|error| {
        tracing::debug!(%error, "falha ao conectar ao socket da Docker Engine");
        DockerError::Unavailable
    })
}

pub(crate) async fn call<T>(
    future: impl Future<Output = Result<T, bollard::errors::Error>>,
) -> Result<T, DockerError> {
    call_within(OPERATION_TIMEOUT, future).await
}

/// [`call`] com outro teto — o das ações de ciclo de vida.
pub(crate) async fn call_within<T>(
    timeout: Duration,
    future: impl Future<Output = Result<T, bollard::errors::Error>>,
) -> Result<T, DockerError> {
    match tokio::time::timeout(timeout, future).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(error)) => Err(map_engine_error(&error)),
        Err(_) => Err(DockerError::Unavailable),
    }
}

fn map_engine_error(error: &bollard::errors::Error) -> DockerError {
    if let bollard::errors::Error::DockerResponseServerError {
        status_code,
        message,
    } = error
    {
        tracing::debug!(status_code, %message, "Docker Engine retornou erro HTTP");
        return match *status_code {
            404 => DockerError::NotFound,
            409 => DockerError::Conflict,
            _ => DockerError::Engine,
        };
    }
    tracing::debug!(%error, "falha de transporte com a Docker Engine");
    // Falhas de transporte (socket/pipe inexistente, conexão recusada ou
    // encerrada) significam Engine indisponível. Erros HTTP da Engine foram
    // tratados acima e continuam distinguindo conflito, ausência e 5xx.
    DockerError::Unavailable
}

/// Lê o relatório em JSON que o agente escreve no fim de uma ponte de
/// importação (imagem, volume) antes de fechar o lado dele.
///
/// # Errors
///
/// `Validation` com `missing` quando a ponte fechou sem relatório legível.
pub async fn read_tail_json<T, R>(reader: &mut R, missing: &str) -> Result<T, DockerError>
where
    T: serde::de::DeserializeOwned,
    R: tokio::io::AsyncRead + Unpin,
{
    use tokio::io::AsyncReadExt;
    let mut raw = Vec::new();
    reader
        .take(agent_protocol::docker::transfers::REPORT_MAX_BYTES)
        .read_to_end(&mut raw)
        .await
        .map_err(|_| DockerError::Engine)?;
    serde_json::from_slice(&raw).map_err(|_| DockerError::Validation(missing.to_string()))
}

pub fn validate_identifier(value: &str, label: &str) -> AppResult<String> {
    let value = value.trim();
    if value.is_empty() || value.len() > 255 || value.chars().any(char::is_control) {
        return Err(AppError::validation(format!("{label} inválido")));
    }
    Ok(value.to_string())
}
