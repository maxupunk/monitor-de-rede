//! A política local de runners do host e a prontidão que a tela mostra antes
//! de criar um pool (`DockerCall::RunnerReadiness`).
//!
//! A política é **do host** (ADR 011): `AGENT_RUNNER_IMAGES` (as imagens
//! liberadas) e os tetos locais opcionais `AGENT_RUNNER_MAX` (quantos ao mesmo
//! tempo, padrão [`MAX_RUNNERS_PER_HOST`]) e
//! `AGENT_RUNNER_CPUS`/`AGENT_RUNNER_MEMORY` (teto opcional de cada um).
//! Os limites operacionais ficam na central (`ci_runner_hosts`); o ambiente do
//! agente atua apenas como teto rígido local opcional. A central não amplia
//! nada disso.

use std::collections::HashMap;

use bollard::container::ListContainersOptions;

use agent_protocol::docker::ci_runners::{
    image_repository, validate_runner_image, MAX_RUNNERS_PER_HOST,
};

use super::{
    RunnerContainer, RunnerLimits, RunnerReadiness, DEFAULT_RUNNER_IMAGE, RUNNER_NAME_LABEL,
    RUNNER_POOL_LABEL,
};
use crate::docker::{call, client, DockerError};

/// Imagens liberadas, separadas por vírgula: repositórios
/// (`ghcr.io/actions/actions-runner`) ou referências exatas (`repo:tag`).
pub const IMAGES_ENV: &str = "AGENT_RUNNER_IMAGES";
/// Teto rígido local opcional de runners ao mesmo tempo neste host.
pub const MAX_ENV: &str = "AGENT_RUNNER_MAX";
/// Teto rígido local opcional de CPU de cada runner (núcleos, ex.: `2` ou `1.5`).
pub const CPUS_ENV: &str = "AGENT_RUNNER_CPUS";
/// Teto rígido local opcional de memória de cada runner (ex.: `4g`).
pub const MEMORY_ENV: &str = "AGENT_RUNNER_MEMORY";
/// Abaixo disto de memória por runner, a prontidão avisa.
const LOW_MEMORY_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// Abaixo disto de disco livre, a prontidão avisa.
const LOW_DISK_BYTES: u64 = 10 * 1024 * 1024 * 1024;

/// A política local de runners.
#[derive(Debug, Clone, PartialEq)]
pub struct RunnerPolicy {
    pub allowed_images: Vec<String>,
    pub max_runners: u32,
    pub limits: RunnerLimits,
}

impl RunnerPolicy {
    /// Lê do ambiente do agente.
    #[must_use]
    pub fn from_env(host_cpus: Option<u32>) -> Self {
        let var = |name: &str| std::env::var(name).ok();
        Self::parse(
            var(IMAGES_ENV).as_deref(),
            var(MAX_ENV).as_deref(),
            var(CPUS_ENV).as_deref(),
            var(MEMORY_ENV).as_deref(),
            host_cpus,
        )
    }

    /// Valores crus do ambiente → política. Entrada inválida cai no padrão:
    /// imagem mal escrita some da lista, CPU sem número deixa um núcleo do
    /// host livre (a mesma regra do builder dedicado) e memória mal escrita
    /// fica sem teto.
    #[must_use]
    pub fn parse(
        images: Option<&str>,
        max: Option<&str>,
        cpus: Option<&str>,
        memory: Option<&str>,
        host_cpus: Option<u32>,
    ) -> Self {
        let mut allowed_images: Vec<String> = images
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|image| !image.is_empty() && validate_runner_image(image).is_ok())
            .map(String::from)
            .collect();
        if allowed_images.is_empty() {
            allowed_images.push(DEFAULT_RUNNER_IMAGE.to_string());
        }
        let max_runners = max
            .and_then(|raw| raw.trim().parse::<u32>().ok())
            .unwrap_or(MAX_RUNNERS_PER_HOST)
            .min(MAX_RUNNERS_PER_HOST);
        let cpus = cpus
            .and_then(|raw| raw.trim().parse::<f64>().ok())
            .filter(|cpus| cpus.is_finite() && *cpus > 0.0)
            .or_else(|| {
                host_cpus
                    .filter(|cpus| *cpus > 1)
                    .map(|cpus| f64::from(cpus - 1))
            });
        let memory = memory
            .map(|raw| raw.trim().to_ascii_lowercase())
            .filter(|raw| {
                agent_protocol::docker::ci_runners::parse_memory(raw).is_some_and(|b| b > 0)
            });
        Self {
            allowed_images,
            max_runners,
            limits: RunnerLimits { cpus, memory },
        }
    }

    /// A imagem está na lista: o repositório dela é um dos liberados, ou a
    /// referência é exatamente uma das liberadas.
    #[must_use]
    pub fn allows_image(&self, image: &str) -> bool {
        let repository = image_repository(image);
        self.allowed_images
            .iter()
            .any(|allowed| allowed == image || allowed == repository)
    }
}

/// As arquiteturas da imagem oficial.
#[must_use]
pub fn supported_arch(arch: &str) -> bool {
    matches!(arch, "x86_64" | "amd64" | "aarch64" | "arm64")
}

fn host_cpus() -> Option<u32> {
    std::thread::available_parallelism()
        .ok()
        .and_then(|count| u32::try_from(count.get()).ok())
}

/// Os avisos da prontidão (o que não impede, mas a pessoa precisa saber).
#[must_use]
pub fn warnings(readiness: &RunnerReadiness) -> Vec<String> {
    let mut warnings = vec![
        "Os jobs saem para a rede do host pela bridge: bloqueie a LAN com uma regra DOCKER-USER se o código do workflow não deve alcançá-la".to_string(),
    ];
    if readiness.max_runners == 0 {
        warnings.push(format!(
            "{MAX_ENV}=0: o teto local deste agente impede runners"
        ));
    } else if readiness.running >= readiness.max_runners {
        warnings.push(format!(
            "O teto local deste agente ({MAX_ENV}={}) já está em uso",
            readiness.max_runners
        ));
    }
    let memory = readiness
        .limits
        .memory
        .as_deref()
        .and_then(agent_protocol::docker::ci_runners::parse_memory)
        .or(readiness.host_memory_bytes);
    if memory.is_some_and(|bytes| bytes < LOW_MEMORY_BYTES) {
        warnings
            .push("Menos de 2 GB de memória por runner: compilações grandes podem falhar".into());
    }
    if readiness
        .disk_free_bytes
        .is_some_and(|bytes| bytes < LOW_DISK_BYTES)
    {
        warnings.push("Menos de 10 GB livres no disco do Docker".into());
    }
    warnings
}

/// Os containers de runner (com o label de pool) deste host.
///
/// # Errors
///
/// Engine inacessível.
pub async fn list() -> Result<Vec<RunnerContainer>, DockerError> {
    let filters = HashMap::from([("label".to_string(), vec![RUNNER_POOL_LABEL.to_string()])]);
    let containers = call(client()?.list_containers(Some(ListContainersOptions {
        all: true,
        filters,
        ..Default::default()
    })))
    .await?;
    Ok(containers
        .into_iter()
        .filter_map(|summary| {
            let labels = summary.labels.unwrap_or_default();
            let pool_id = labels.get(RUNNER_POOL_LABEL)?.parse().ok()?;
            let name = labels.get(RUNNER_NAME_LABEL).cloned().or_else(|| {
                summary
                    .names
                    .as_ref()?
                    .first()
                    .map(|name| name.trim_start_matches('/').to_string())
            })?;
            Some(RunnerContainer {
                name,
                pool_id,
                container: summary.id.unwrap_or_default(),
                state: summary.state.unwrap_or_default(),
                created_at: summary
                    .created
                    .and_then(|secs| chrono::DateTime::from_timestamp(secs, 0))
                    .map(|at| at.to_rfc3339()),
            })
        })
        .collect())
}

/// Quantos runners estão de pé (criados ou rodando).
#[must_use]
pub fn running(containers: &[RunnerContainer]) -> u32 {
    let alive = containers
        .iter()
        .filter(|runner| matches!(runner.state.as_str(), "created" | "running" | "restarting"))
        .count();
    u32::try_from(alive).unwrap_or(u32::MAX)
}

/// A prontidão do host para `image`.
///
/// # Errors
///
/// `Validation` para imagem mal escrita. Engine fora não é erro: vira
/// `docker_available = false`.
pub async fn inspect(image: &str) -> Result<RunnerReadiness, DockerError> {
    validate_runner_image(image)?;
    let cpus = host_cpus();
    let policy = RunnerPolicy::from_env(cpus);
    let mut readiness = RunnerReadiness {
        arch: std::env::consts::ARCH.to_string(),
        image_allowed: policy.allows_image(image),
        allowed_images: policy.allowed_images.clone(),
        max_runners: policy.max_runners,
        limits: policy.limits.clone(),
        host_cpus: cpus,
        ..Default::default()
    };
    if let Ok(client) = client() {
        let (info, present, containers) = tokio::join!(
            call(client.info()),
            call(client.inspect_image(image)),
            list(),
        );
        if let Ok(info) = info {
            readiness.docker_available = true;
            if let Some(arch) = info.architecture.filter(|arch| !arch.is_empty()) {
                readiness.arch = arch;
            }
            readiness.host_cpus = info
                .ncpu
                .and_then(|n| u32::try_from(n).ok())
                .or(readiness.host_cpus);
            readiness.host_memory_bytes = info.mem_total.and_then(|n| u64::try_from(n).ok());
            if let Some(root) = info.docker_root_dir.filter(|root| !root.is_empty()) {
                readiness.disk_free_bytes = disk_free(&root).await;
            }
        }
        readiness.image_present = present.is_ok();
        readiness.running = containers.map(|list| running(&list)).unwrap_or_default();
    }
    readiness.supported_arch = supported_arch(&readiness.arch);
    readiness.warnings = warnings(&readiness);
    Ok(readiness)
}

/// Espaço livre no diretório do Docker, quando o agente o enxerga.
async fn disk_free(path: &str) -> Option<u64> {
    let (ok, output) = crate::docker::cli::capture(
        "df",
        &["-Pk", path],
        None,
        std::time::Duration::from_secs(10),
    )
    .await
    .ok()?;
    ok.then(|| crate::docker::stacks::readiness::parse_df(&output))
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn padrao_e_a_imagem_oficial_teto_maximo_e_um_nucleo_livre() {
        let policy = RunnerPolicy::parse(None, None, None, None, Some(8));
        assert_eq!(
            policy.allowed_images,
            vec![DEFAULT_RUNNER_IMAGE.to_string()]
        );
        assert_eq!(policy.max_runners, MAX_RUNNERS_PER_HOST);
        assert_eq!(policy.limits.cpus, Some(7.0));
        assert_eq!(policy.limits.memory, None);
        assert_eq!(
            RunnerPolicy::parse(None, None, None, None, Some(1))
                .limits
                .cpus,
            None
        );
    }

    #[test]
    fn ambiente_explicito_e_lido_e_o_invalido_cai_no_padrao() {
        let policy = RunnerPolicy::parse(
            Some(" registry.local:5000/ci/runner:v1 , Ruim/Imagem, ghcr.io/acme/runner "),
            Some("4"),
            Some("1.5"),
            Some("6G"),
            Some(8),
        );
        assert_eq!(
            policy.allowed_images,
            vec![
                "registry.local:5000/ci/runner:v1".to_string(),
                "ghcr.io/acme/runner".to_string()
            ]
        );
        assert_eq!(policy.max_runners, 4);
        assert_eq!(policy.limits.cpus, Some(1.5));
        assert_eq!(policy.limits.memory.as_deref(), Some("6g"));
        let fallback = RunnerPolicy::parse(Some(" , "), Some("x"), Some("-1"), Some("muito"), None);
        assert_eq!(
            fallback.allowed_images,
            vec![DEFAULT_RUNNER_IMAGE.to_string()]
        );
        assert_eq!(fallback.max_runners, MAX_RUNNERS_PER_HOST);
        assert_eq!(fallback.limits, RunnerLimits::default());
        assert_eq!(
            RunnerPolicy::parse(None, Some("1000"), None, None, None).max_runners,
            MAX_RUNNERS_PER_HOST
        );
    }

    #[test]
    fn imagem_liberada_pelo_repositorio_ou_pela_referencia_exata() {
        let policy = RunnerPolicy::parse(
            Some("ghcr.io/actions/actions-runner, registry.local:5000/ci/runner:v1"),
            None,
            None,
            None,
            None,
        );
        assert!(policy.allows_image(&super::super::default_runner_image()));
        assert!(policy.allows_image(&format!(
            "ghcr.io/actions/actions-runner@sha256:{}",
            "a".repeat(64)
        )));
        assert!(policy.allows_image("registry.local:5000/ci/runner:v1"));
        assert!(!policy.allows_image("registry.local:5000/ci/runner:v2"));
        assert!(!policy.allows_image("ghcr.io/actions/actions-runner-malicioso:1"));
        assert!(!policy.allows_image("docker.io/library/ubuntu:24.04"));
    }

    #[test]
    fn arquiteturas_da_imagem_oficial() {
        assert!(supported_arch("x86_64"));
        assert!(supported_arch("aarch64"));
        assert!(!supported_arch("armv7l"));
    }

    #[test]
    fn avisos_de_teto_memoria_e_disco() {
        let readiness = RunnerReadiness {
            max_runners: 2,
            running: 2,
            host_memory_bytes: Some(1024 * 1024 * 1024),
            disk_free_bytes: Some(1024),
            ..Default::default()
        };
        let list = warnings(&readiness);
        assert_eq!(list.len(), 4, "{list:?}");
        assert!(list[0].contains("DOCKER-USER"));
        let roomy = RunnerReadiness {
            max_runners: 2,
            limits: RunnerLimits {
                cpus: None,
                memory: Some("4g".into()),
            },
            disk_free_bytes: Some(100 * 1024 * 1024 * 1024),
            ..Default::default()
        };
        assert_eq!(warnings(&roomy).len(), 1);
    }

    #[test]
    fn de_pe_conta_criados_e_rodando() {
        let runner = |state: &str| RunnerContainer {
            name: "netmonitor-a".into(),
            pool_id: 1,
            container: "c".into(),
            state: state.into(),
            created_at: None,
        };
        assert_eq!(
            running(&[runner("running"), runner("created"), runner("exited")]),
            2
        );
    }
}
