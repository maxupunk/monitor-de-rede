//! Runners do GitHub Actions criados pelo agente (ADR 029).
//!
//! Cada runner é um container **efêmero**: pega um job e acaba. A central gera
//! a configuração JIT com o GitHub App (a chave do app nunca sai dela) e manda
//! ao agente só as operações fechadas `DockerCall::Runner*`, sob a permissão
//! `runner`, que fica fora do padrão. O agente sobe, acompanha e remove; quem
//! decide quantos e quando é a central.
//!
//! A configuração JIT vai como [`Secret`]: o `Debug` a esconde, e ela entra
//! só no ambiente do container (`ACTIONS_RUNNER_INPUT_JITCONFIG`), nunca em
//! linha de comando, banco, log ou SSE.

use serde::{Deserialize, Serialize};

use super::{
    images::validate_reference,
    stacks::{validate_env_secret, Secret},
    DockerError,
};

/// Label com o id do pool dono do container.
pub const RUNNER_POOL_LABEL: &str = "com.netmonitor.runner.pool";
/// Label com o nome do runner (o mesmo do container).
pub const RUNNER_NAME_LABEL: &str = "com.netmonitor.runner.name";
/// Rede só dos runners: sem ICC e sem acesso às redes das stacks.
pub const RUNNER_NETWORK: &str = "netmonitor-runners";
/// O repositório da imagem oficial — o padrão da lista `AGENT_RUNNER_IMAGES`.
pub const DEFAULT_RUNNER_IMAGE: &str = "ghcr.io/actions/actions-runner";
/// A versão fixada da imagem oficial que um pool novo usa.
pub const DEFAULT_RUNNER_IMAGE_TAG: &str = "2.338.2";
/// Prefixo obrigatório do nome de um runner (e do container).
pub const RUNNER_NAME_PREFIX: &str = "netmonitor-";
/// Prefixo do volume de cache de ferramentas de um pool.
pub const RUNNER_CACHE_VOLUME_PREFIX: &str = "netmonitor-runner-cache-";
/// Teto absoluto de runners ao mesmo tempo em um servidor (central e agente).
pub const MAX_RUNNERS_PER_HOST: u32 = 32;
/// Teto de núcleos que um pedido pode declarar.
const MAX_RUNNER_CPUS: f64 = 1024.0;

/// O menor limite de memória que o Docker aceita num container (6 MiB).
pub const MIN_RUNNER_MEMORY_BYTES: u64 = 6 * 1024 * 1024;

/// A imagem padrão com a versão fixada (`repo:tag`).
#[must_use]
pub fn default_runner_image() -> String {
    format!("{DEFAULT_RUNNER_IMAGE}:{DEFAULT_RUNNER_IMAGE_TAG}")
}

/// O volume de cache de ferramentas de um pool (nunca um bind do host).
#[must_use]
pub fn runner_cache_volume(pool_id: i64) -> String {
    format!("{RUNNER_CACHE_VOLUME_PREFIX}{pool_id}")
}

/// Teto de CPU e memória de um runner. O agente aplica o menor entre o
/// pedido e o teto local.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunnerLimits {
    /// Núcleos (ex.: `2.0` ou `1.5`).
    #[serde(default)]
    pub cpus: Option<f64>,
    /// Memória no formato do Docker (`4g`, `512m`).
    #[serde(default)]
    pub memory: Option<String>,
}

impl RunnerLimits {
    /// # Errors
    ///
    /// `Validation` para CPU fora de `(0, 1024]`, memória mal escrita ou abaixo
    /// de [`MIN_RUNNER_MEMORY_BYTES`] (quase sempre a unidade esquecida).
    pub fn validate(&self) -> Result<(), DockerError> {
        if let Some(cpus) = self.cpus {
            if !cpus.is_finite() || cpus <= 0.0 || cpus > MAX_RUNNER_CPUS {
                return Err(invalid("CPU do runner inválida (núcleos maiores que zero)"));
            }
        }
        if let Some(memory) = &self.memory {
            let bytes = parse_memory(memory).filter(|bytes| *bytes > 0);
            let Some(bytes) = bytes else {
                return Err(invalid(format!(
                    "Memória do runner inválida: '{memory}' (ex.: 4g, 512m)"
                )));
            };
            if bytes < MIN_RUNNER_MEMORY_BYTES {
                return Err(invalid(format!(
                    "Memória do runner muito baixa: '{memory}'. Informe a unidade: 4g (gigabytes) ou 512m (megabytes)"
                )));
            }
        }
        Ok(())
    }
    /// O menor entre estes limites e `ceiling`, item a item (o que faltar de
    /// um lado vale o do outro).
    #[must_use]
    pub fn capped_by(&self, ceiling: &Self) -> Self {
        let cpus = match (self.cpus, ceiling.cpus) {
            (Some(asked), Some(cap)) => Some(asked.min(cap)),
            (asked, cap) => asked.or(cap),
        };
        let memory = match (&self.memory, &ceiling.memory) {
            (Some(asked), Some(cap)) => match (parse_memory(asked), parse_memory(cap)) {
                (Some(a), Some(c)) if a > c => Some(cap.clone()),
                (Some(_), _) => Some(asked.clone()),
                (None, _) => Some(cap.clone()),
            },
            (asked, cap) => asked.clone().or_else(|| cap.clone()),
        };
        Self { cpus, memory }
    }
}

/// Bytes de uma memória no formato do Docker: número com sufixo opcional
/// `b`, `k`, `m` ou `g` (sem diferenciar maiúsculas).
#[must_use]
pub fn parse_memory(raw: &str) -> Option<u64> {
    let raw = raw.trim().to_ascii_lowercase();
    let (digits, unit) = match raw.as_bytes().last()? {
        b'b' => (&raw[..raw.len() - 1], 1_u64),
        b'k' => (&raw[..raw.len() - 1], 1024),
        b'm' => (&raw[..raw.len() - 1], 1024 * 1024),
        b'g' => (&raw[..raw.len() - 1], 1024 * 1024 * 1024),
        _ => (raw.as_str(), 1),
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u64>().ok()?.checked_mul(unit)
}

/// `DockerCall::RunnerStart`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunnerStartRequest {
    pub pool_id: i64,
    /// `^netmonitor-[a-z0-9-]{1,55}$`: vira o nome do container e do runner.
    pub name: String,
    /// `repo[:tag][@sha256:...]`; o agente confere contra `AGENT_RUNNER_IMAGES`.
    pub image: String,
    /// A configuração JIT de uso único gerada pela central.
    pub jit_config: Secret,
    #[serde(default)]
    pub limits: RunnerLimits,
    /// Volume nomeado `netmonitor-runner-cache-<pool>` em
    /// `/opt/hostedtoolcache`; nunca um bind do host.
    #[serde(default)]
    pub tool_cache: bool,
}

impl RunnerStartRequest {
    /// Vale dos dois lados: a central não manda o que o agente recusaria.
    ///
    /// # Errors
    ///
    /// `Validation` com o primeiro problema encontrado.
    pub fn validate(&self) -> Result<(), DockerError> {
        if self.pool_id <= 0 {
            return Err(invalid("Pool de runners inválido"));
        }
        validate_runner_name(&self.name)?;
        validate_runner_image(&self.image)?;
        let jit = self.jit_config.expose();
        if jit.is_empty() || jit.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err(invalid("Configuração JIT do runner inválida"));
        }
        validate_env_secret("Configuração JIT do runner", &self.jit_config)?;
        self.limits.validate()
    }
}

/// Nome de runner: `netmonitor-` seguido de 1 a 55 de `[a-z0-9-]`.
///
/// # Errors
///
/// `Validation` com a regra.
pub fn validate_runner_name(name: &str) -> Result<(), DockerError> {
    let valid = name.strip_prefix(RUNNER_NAME_PREFIX).is_some_and(|rest| {
        (1..=55).contains(&rest.len())
            && rest
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    });
    if valid {
        Ok(())
    } else {
        Err(invalid(format!(
            "Nome de runner inválido: '{name}' (netmonitor- e até 55 de a-z, 0-9 e '-')"
        )))
    }
}

/// Imagem de runner: `repo[:tag][@sha256:<64 hex>]`.
///
/// # Errors
///
/// `Validation` com a regra.
pub fn validate_runner_image(image: &str) -> Result<(), DockerError> {
    let (reference, digest) = match image.split_once('@') {
        Some((reference, digest)) => (reference, Some(digest)),
        None => (image, None),
    };
    validate_reference(reference)?;
    if let Some(digest) = digest {
        let valid = digest.strip_prefix("sha256:").is_some_and(|hex| {
            hex.len() == 64
                && hex
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        });
        if !valid {
            return Err(invalid(format!(
                "Digest de imagem inválido: '{digest}' (sha256:<64 hex>)"
            )));
        }
    }
    Ok(())
}

/// O repositório de uma referência, sem tag nem digest
/// (`ghcr.io/actions/actions-runner:2.338.2` → `ghcr.io/actions/actions-runner`).
#[must_use]
pub fn image_repository(image: &str) -> &str {
    let reference = image
        .split_once('@')
        .map_or(image, |(reference, _)| reference);
    let slash = reference.rfind('/').map_or(0, |at| at + 1);
    reference[slash..]
        .rfind(':')
        .map_or(reference, |at| &reference[..slash + at])
}

/// Resposta de `DockerCall::RunnerStart`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunnerStarted {
    pub name: String,
    pub container: String,
    #[serde(default)]
    pub image_digest: Option<String>,
}

/// O andamento de um runner (em `Chunk`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RunnerChunk {
    /// Uma linha do pull da imagem.
    Pulling { line: String },
    /// "Listening for Jobs": registrado e esperando.
    Listening,
    /// "Running job: <job>".
    JobStarted { job: String },
    /// "Job <job> completed with result: <Succeeded|Failed|Canceled>".
    JobCompleted { job: String, result: String },
}

/// Resposta de `DockerCall::RunnerWait`: o container saiu.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunnerExit {
    #[serde(default)]
    pub exit_code: Option<i64>,
    #[serde(default)]
    pub job: Option<String>,
    #[serde(default)]
    pub result: Option<String>,
}

/// Um container de runner deste host (`DockerCall::RunnerList`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunnerContainer {
    pub name: String,
    pub pool_id: i64,
    pub container: String,
    pub state: String,
    #[serde(default)]
    pub created_at: Option<String>,
}

/// Como está este host para receber runners (`DockerCall::RunnerReadiness`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunnerReadiness {
    pub docker_available: bool,
    pub arch: String,
    /// `x86_64` ou `aarch64`: as arquiteturas da imagem oficial.
    pub supported_arch: bool,
    pub image_allowed: bool,
    pub image_present: bool,
    pub allowed_images: Vec<String>,
    /// Teto local opcional do agente (`AGENT_RUNNER_MAX`, padrão [`MAX_RUNNERS_PER_HOST`]).
    pub max_runners: u32,
    pub running: u32,
    /// Teto local opcional do agente (`AGENT_RUNNER_CPUS`/`AGENT_RUNNER_MEMORY`).
    pub limits: RunnerLimits,
    pub host_cpus: Option<u32>,
    pub host_memory_bytes: Option<u64>,
    pub disk_free_bytes: Option<u64>,
    pub warnings: Vec<String>,
}

fn invalid(message: impl Into<String>) -> DockerError {
    DockerError::Validation(message.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> RunnerStartRequest {
        RunnerStartRequest {
            pool_id: 3,
            name: "netmonitor-central-1-3f9a1c".into(),
            image: default_runner_image(),
            jit_config: Secret::new("eyJqaXQiOiJzZWdyZWRvIn0="),
            limits: RunnerLimits {
                cpus: Some(2.0),
                memory: Some("4g".into()),
            },
            tool_cache: false,
        }
    }

    #[test]
    fn pedido_completo_e_valido_e_faz_ida_e_volta() {
        let request = request();
        request.validate().unwrap();
        let value = serde_json::to_value(&request).unwrap();
        assert_eq!(value["poolId"], 3);
        assert_eq!(value["jitConfig"], "eyJqaXQiOiJzZWdyZWRvIn0=");
        assert_eq!(value["limits"]["memory"], "4g");
        let again: RunnerStartRequest = serde_json::from_value(value).unwrap();
        assert_eq!(again.jit_config.expose(), request.jit_config.expose());
    }

    #[test]
    fn debug_nao_mostra_a_configuracao_jit() {
        let text = format!("{:?}", request());
        assert!(!text.contains("eyJqaXQi"), "{text}");
        assert!(text.contains("<oculto>"));
    }

    #[test]
    fn nome_imagem_jit_e_limites_ruins_sao_recusados() {
        for name in [
            "runner-1",
            "netmonitor-",
            "netmonitor-Maiuscula",
            "netmonitor-a_b",
            &format!("netmonitor-{}", "a".repeat(56)),
        ] {
            let mut bad = request();
            bad.name = name.to_string();
            assert!(bad.validate().is_err(), "aceitou {name}");
        }
        let mut image = request();
        image.image = "Ghcr.io/x".into();
        assert!(image.validate().is_err());
        let mut digest = request();
        digest.image = format!("{DEFAULT_RUNNER_IMAGE}@sha256:abc");
        assert!(digest.validate().is_err());
        let mut jit = request();
        jit.jit_config = Secret::new("a\nb");
        assert!(jit.validate().is_err());
        let mut empty = request();
        empty.jit_config = Secret::new("");
        assert!(empty.validate().is_err());
        let mut cpus = request();
        cpus.limits.cpus = Some(0.0);
        assert!(cpus.validate().is_err());
        let mut memory = request();
        memory.limits.memory = Some("quatro".into());
        assert!(memory.validate().is_err());
        let mut pool = request();
        pool.pool_id = 0;
        assert!(pool.validate().is_err());
    }

    #[test]
    fn imagem_com_digest_e_aceita() {
        let mut pinned = request();
        pinned.image = format!("{}@sha256:{}", default_runner_image(), "a".repeat(64));
        pinned.validate().unwrap();
    }

    #[test]
    fn repositorio_da_imagem_sem_tag_nem_digest() {
        assert_eq!(
            image_repository(&default_runner_image()),
            DEFAULT_RUNNER_IMAGE
        );
        assert_eq!(
            image_repository(&format!("{DEFAULT_RUNNER_IMAGE}@sha256:{}", "b".repeat(64))),
            DEFAULT_RUNNER_IMAGE
        );
        assert_eq!(
            image_repository("registry.local:5000/ci/runner:v1"),
            "registry.local:5000/ci/runner"
        );
        assert_eq!(
            image_repository("registry.local:5000/ci/runner"),
            "registry.local:5000/ci/runner"
        );
    }

    #[test]
    fn memoria_em_bytes() {
        assert_eq!(parse_memory("4g"), Some(4 * 1024 * 1024 * 1024));
        assert_eq!(parse_memory("512M"), Some(512 * 1024 * 1024));
        assert_eq!(parse_memory("1024"), Some(1024));
        for (memory, ok) in [("16", false), ("1024", false), ("16k", false), ("6m", true)] {
            let limits = RunnerLimits {
                cpus: None,
                memory: Some(memory.into()),
            };
            assert_eq!(limits.validate().is_ok(), ok, "{memory}");
        }
        for bad in ["", "g", "-1g", "4gg", "quatro"] {
            assert_eq!(parse_memory(bad), None, "{bad}");
        }
    }

    #[test]
    fn andamento_no_fio() {
        let chunk = RunnerChunk::JobCompleted {
            job: "clippy".into(),
            result: "Succeeded".into(),
        };
        let value = serde_json::to_value(&chunk).unwrap();
        assert_eq!(value["type"], "job_completed");
        assert_eq!(value["result"], "Succeeded");
        assert_eq!(
            serde_json::to_value(RunnerChunk::Listening).unwrap()["type"],
            "listening"
        );
    }

    #[test]
    fn capped_by_aplica_o_menor_dos_limites() {
        let ceiling = RunnerLimits {
            cpus: Some(2.0),
            memory: Some("4g".into()),
        };
        let higher = RunnerLimits {
            cpus: Some(4.0),
            memory: Some("8g".into()),
        };
        let lower = RunnerLimits {
            cpus: Some(1.0),
            memory: Some("512m".into()),
        };
        assert_eq!(higher.capped_by(&ceiling), ceiling);
        assert_eq!(lower.capped_by(&ceiling), lower);
        assert_eq!(RunnerLimits::default().capped_by(&ceiling), ceiling);
        assert_eq!(lower.capped_by(&RunnerLimits::default()), lower);
    }
}
