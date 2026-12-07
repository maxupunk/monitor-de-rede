//! O corpo do `POST /containers/create` de um runner — função pura, testável
//! sem Docker.
//!
//! O container é **isolado** (ADR 029): comando fixo (não vem da central),
//! rede própria sem ICC, `AutoRemove`, sem reinício, sem `privileged`, sem
//! `CapAdd`, sem dispositivos, sem bind do host (e, portanto, sem
//! `docker.sock`) e com teto de CPU, memória e processos. A configuração JIT
//! entra só no ambiente, onde o runner a lê sozinho.

use std::{collections::HashMap, fmt};

use bollard::{
    container::Config,
    models::{HostConfig, Mount, MountTypeEnum, RestartPolicy, RestartPolicyNameEnum},
};

use agent_protocol::docker::ci_runners::parse_memory;

use super::{
    runner_cache_volume, RunnerLimits, RunnerStartRequest, RUNNER_NAME_LABEL, RUNNER_NETWORK,
    RUNNER_POOL_LABEL,
};

/// Variável que o runner lê para se registrar com a configuração JIT.
pub const JIT_ENV: &str = "ACTIONS_RUNNER_INPUT_JITCONFIG";
/// O script do runner na imagem oficial.
pub const RUN_SCRIPT: &str = "/home/runner/run.sh";
/// Onde o cache de ferramentas (`actions/setup-*`) fica, com `tool_cache`.
pub const TOOL_CACHE_DIR: &str = "/opt/hostedtoolcache";
/// Teto de processos do container.
pub const PIDS_LIMIT: i64 = 4096;

/// O volume nasce do `root`: com o cache ligado, o comando (fixo, como o
/// outro) entrega o diretório ao usuário `runner` antes de chamar o script.
const TOOL_CACHE_CMD: &str =
    "sudo chown runner:runner /opt/hostedtoolcache && exec /home/runner/run.sh";

/// O container de um runner pronto para o `create`. O `Debug` não mostra o
/// ambiente: ele leva a configuração JIT.
#[derive(Clone)]
pub struct RunnerSpec {
    pub name: String,
    pub config: Config<String>,
}

impl fmt::Debug for RunnerSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RunnerSpec")
            .field("name", &self.name)
            .field("image", &self.config.image)
            .field("env", &"<oculto>")
            .finish_non_exhaustive()
    }
}

/// O menor entre o pedido e o teto local, item a item (o que faltar de um
/// lado vale o do outro).
#[must_use]
pub fn effective_limits(requested: &RunnerLimits, local: &RunnerLimits) -> RunnerLimits {
    let cpus = match (requested.cpus, local.cpus) {
        (Some(asked), Some(cap)) => Some(asked.min(cap)),
        (asked, cap) => asked.or(cap),
    };
    let memory = match (&requested.memory, &local.memory) {
        (Some(asked), Some(cap)) => match (parse_memory(asked), parse_memory(cap)) {
            (Some(a), Some(c)) if a > c => Some(cap.clone()),
            (Some(_), _) => Some(asked.clone()),
            (None, _) => Some(cap.clone()),
        },
        (asked, cap) => asked.clone().or_else(|| cap.clone()),
    };
    RunnerLimits { cpus, memory }
}

#[allow(clippy::cast_possible_truncation)]
fn nano_cpus(cpus: f64) -> i64 {
    (cpus * 1_000_000_000.0).round() as i64
}

/// Monta o container de `request` com os `limits` já efetivos.
#[must_use]
pub fn build(request: &RunnerStartRequest, limits: &RunnerLimits) -> RunnerSpec {
    let labels = HashMap::from([
        (RUNNER_POOL_LABEL.to_string(), request.pool_id.to_string()),
        (RUNNER_NAME_LABEL.to_string(), request.name.clone()),
    ]);
    let mut env = vec![format!("{JIT_ENV}={}", request.jit_config.expose())];
    let (cmd, mounts) = if request.tool_cache {
        env.push(format!("RUNNER_TOOL_CACHE={TOOL_CACHE_DIR}"));
        (
            vec![
                "/bin/bash".to_string(),
                "-c".to_string(),
                TOOL_CACHE_CMD.to_string(),
            ],
            Some(vec![Mount {
                typ: Some(MountTypeEnum::VOLUME),
                source: Some(runner_cache_volume(request.pool_id)),
                target: Some(TOOL_CACHE_DIR.to_string()),
                ..Default::default()
            }]),
        )
    } else {
        (vec![RUN_SCRIPT.to_string()], None)
    };
    let memory = limits
        .memory
        .as_deref()
        .and_then(parse_memory)
        .and_then(|bytes| i64::try_from(bytes).ok());
    RunnerSpec {
        name: request.name.clone(),
        config: Config {
            image: Some(request.image.clone()),
            cmd: Some(cmd),
            env: Some(env),
            labels: Some(labels),
            host_config: Some(HostConfig {
                auto_remove: Some(true),
                restart_policy: Some(RestartPolicy {
                    name: Some(RestartPolicyNameEnum::NO),
                    maximum_retry_count: None,
                }),
                privileged: Some(false),
                network_mode: Some(RUNNER_NETWORK.to_string()),
                nano_cpus: limits.cpus.map(nano_cpus),
                memory,
                pids_limit: Some(PIDS_LIMIT),
                binds: Some(Vec::new()),
                mounts,
                ..Default::default()
            }),
            ..Default::default()
        },
    }
}

#[cfg(test)]
mod tests {
    use agent_protocol::docker::{ci_runners::default_runner_image, stacks::Secret};

    use super::*;

    const JIT: &str = "JIT_DE_TESTE_eyJzZWdyZWRvIjp0cnVlfQ";

    fn request(tool_cache: bool) -> RunnerStartRequest {
        RunnerStartRequest {
            pool_id: 7,
            name: "netmonitor-central-7-3f9a1c".into(),
            image: default_runner_image(),
            jit_config: Secret::new(JIT),
            limits: RunnerLimits {
                cpus: Some(4.0),
                memory: Some("8g".into()),
            },
            tool_cache,
        }
    }

    fn local() -> RunnerLimits {
        RunnerLimits {
            cpus: Some(2.0),
            memory: Some("4g".into()),
        }
    }

    fn assert_isolated(spec: &RunnerSpec) {
        let json = serde_json::to_string(&spec.config).unwrap();
        assert!(!json.contains("docker.sock"), "{json}");
        let host = spec.config.host_config.as_ref().unwrap();
        assert_eq!(host.privileged, Some(false));
        assert_eq!(host.auto_remove, Some(true));
        assert_eq!(host.binds.as_deref(), Some(&[][..]));
        assert!(host.cap_add.is_none());
        assert!(host.devices.is_none());
        assert!(host.device_requests.is_none());
        assert!(host.volumes_from.is_none());
        assert!(host.pid_mode.is_none());
        assert!(host.ipc_mode.is_none());
        assert_eq!(host.network_mode.as_deref(), Some(RUNNER_NETWORK));
        assert!(host
            .mounts
            .iter()
            .flatten()
            .all(|mount| mount.typ == Some(MountTypeEnum::VOLUME)));
    }

    #[test]
    fn container_isolado_com_o_teto_local() {
        let request = request(false);
        let spec = build(&request, &effective_limits(&request.limits, &local()));
        assert_isolated(&spec);
        insta::with_settings!({ sort_maps => true }, {
            insta::assert_yaml_snapshot!(spec.config);
        });
    }

    #[test]
    fn cache_de_ferramentas_e_um_volume_nomeado() {
        let request = request(true);
        let spec = build(&request, &effective_limits(&request.limits, &local()));
        assert_isolated(&spec);
        insta::with_settings!({ sort_maps => true }, {
            insta::assert_yaml_snapshot!(spec.config);
        });
    }

    #[test]
    fn debug_nao_mostra_a_configuracao_jit() {
        let request = request(false);
        let spec = build(&request, &RunnerLimits::default());
        let text = format!("{spec:?}");
        assert!(!text.contains(JIT), "{text}");
        assert!(text.contains("netmonitor-central-7-3f9a1c"));
        assert!(!format!("{request:?}").contains(JIT));
    }

    #[test]
    fn limites_efetivos_sao_o_menor_dos_dois() {
        assert_eq!(effective_limits(&request(false).limits, &local()), local());
        let asked = RunnerLimits {
            cpus: Some(1.0),
            memory: Some("512m".into()),
        };
        assert_eq!(effective_limits(&asked, &local()), asked);
        assert_eq!(
            effective_limits(&RunnerLimits::default(), &local()),
            local()
        );
        assert_eq!(effective_limits(&asked, &RunnerLimits::default()), asked);
        let spec = build(&request(false), &RunnerLimits::default());
        let host = spec.config.host_config.unwrap();
        assert!(host.nano_cpus.is_none());
        assert!(host.memory.is_none());
    }
}
