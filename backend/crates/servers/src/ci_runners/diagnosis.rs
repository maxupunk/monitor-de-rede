//! Diagnóstico puro dos runners do GitHub (ADR 029).
//!
//! Sem E/S nem acesso ao banco: recebe os fatos coletados dos servidores e
//! pools ([`HostFacts`], [`PoolFacts`]) e devolve uma lista estruturada de
//! achados ([`Finding`]) com causa e correção acionável — inclusive distinguindo
//! agente local da central de agente remoto (onde o `.env` da central não tem
//! efeito).

use serde::Serialize;

use agent_protocol::docker::ci_runners::{RunnerReadiness, RunnerRuntime, DEFAULT_RUNNER_IMAGE};

use super::hosts::{shared_slots_warning, HostLimits};

/// Fatos conhecidos de um servidor (agente) para diagnóstico.
#[derive(Debug, Clone)]
pub struct HostFacts {
    pub agent_id: i64,
    pub agent_name: String,
    pub local: bool,
    pub online: bool,
    pub os: Option<String>,
    pub allows_runner: bool,
    pub allows_runner_native: bool,
    pub refused_protocol: Option<i32>,
    pub agent_version: Option<String>,
    pub limits: HostLimits,
    pub live: u32,
    pub desired: u32,
    pub agent: Option<Result<RunnerReadiness, String>>,
}

/// Fatos conhecidos de um pool de runners para diagnóstico.
#[derive(Debug, Clone)]
pub struct PoolFacts {
    pub id: i64,
    pub name: String,
    pub agent_id: i64,
    pub status: String,
    pub enabled: bool,
    pub desired: i32,
    pub last_error: Option<String>,
}

/// Um achado do diagnóstico, com severidade e ação corretiva sugerida.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Finding {
    /// `"error"`, `"warning"` ou `"info"`.
    pub severity: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pool_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pool_name: Option<String>,
    pub title: String,
    pub detail: String,
    pub fix: String,
}

fn agent_ceiling_fix(local: bool) -> String {
    if local {
        "Atualize as imagens da central (docker compose pull && docker compose up -d) ou defina \
         AGENT_RUNNER_MAX no .env da central e confirme que o docker-compose.yml repassa a variável."
            .to_string()
    } else {
        "Este servidor é um agente remoto: o .env da central não vale para ele. Atualize o agente \
         nesse servidor (ou defina AGENT_RUNNER_MAX no ambiente do agente lá) e reinicie-o."
            .to_string()
    }
}

fn agent_allow_fix(local: bool, permission: &str) -> String {
    if local {
        format!(
            "Acrescente {permission} em LOCAL_AGENT_ALLOW no .env da central e recrie o agente local \
             (docker compose up -d netmonitor-agent)."
        )
    } else {
        format!(
            "Acrescente {permission} em AGENT_ALLOW no próprio servidor remoto e reinicie o agente lá."
        )
    }
}

fn is_windows_host(host: &HostFacts) -> bool {
    host.os
        .as_deref()
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("windows"))
        || matches!(&host.agent, Some(Ok(r)) if r.runtime == RunnerRuntime::Native)
}

/// Analisa os servidores e pools de runners e devolve todos os achados
/// encontrados (erros, avisos e informações), sem fazer E/S.
#[must_use]
pub fn diagnose(hosts: &[HostFacts], pools: &[PoolFacts]) -> Vec<Finding> {
    let mut findings = Vec::new();

    for host in hosts {
        let host_pools: Vec<&PoolFacts> = pools
            .iter()
            .filter(|pool| pool.agent_id == host.agent_id)
            .collect();
        let error_pools_mentioning_max: Vec<&PoolFacts> = host_pools
            .iter()
            .copied()
            .filter(|pool| {
                pool.status == "error"
                    && pool
                        .last_error
                        .as_deref()
                        .is_some_and(|err| err.contains("AGENT_RUNNER_MAX"))
            })
            .collect();

        // 3. Protocolo recusado (agente desatualizado).
        if let Some(proto) = host.refused_protocol {
            findings.push(Finding {
                severity: "error",
                agent_id: Some(host.agent_id),
                agent_name: Some(host.agent_name.clone()),
                pool_id: None,
                pool_name: None,
                title: format!("Agente '{}' recusado por protocolo v{proto}", host.agent_name),
                detail: "A central recusou a conexão deste agente por incompatibilidade de versão do protocolo.".into(),
                fix: if host.local {
                    "Atualize central e agente local juntos (docker compose pull && docker compose up -d).".into()
                } else {
                    "Atualize o agente no servidor remoto para a mesma versão da central.".into()
                },
            });
        }

        let is_windows = is_windows_host(host);

        // 1. Agente offline.
        if !host.online {
            findings.push(Finding {
                severity: "error",
                agent_id: Some(host.agent_id),
                agent_name: Some(host.agent_name.clone()),
                pool_id: None,
                pool_name: None,
                title: format!("Servidor '{}' está offline", host.agent_name),
                detail: "O agente não está conectado à central; novos runners não podem subir neste host.".into(),
                fix: if host.local {
                    "Verifique o container netmonitor-agent no servidor da central (docker compose ps/logs).".into()
                } else {
                    "Verifique o serviço/container do netmonitor-agent no servidor remoto e a conectividade com a central.".into()
                },
            });
        } else if is_windows && !host.allows_runner_native {
            // 2a. Windows sem permissão `runner_native`.
            findings.push(Finding {
                severity: "error",
                agent_id: Some(host.agent_id),
                agent_name: Some(host.agent_name.clone()),
                pool_id: None,
                pool_name: None,
                title: format!(
                    "Servidor '{}' não libera a permissão runner_native",
                    host.agent_name
                ),
                detail:
                    "A política local do agente Windows bloqueia operações Command::NativeRunner."
                        .into(),
                fix: agent_allow_fix(host.local, "runner_native"),
            });
        } else if !is_windows && !host.allows_runner {
            // 2b. Linux/Docker sem permissão `runner`.
            findings.push(Finding {
                severity: "error",
                agent_id: Some(host.agent_id),
                agent_name: Some(host.agent_name.clone()),
                pool_id: None,
                pool_name: None,
                title: format!(
                    "Servidor '{}' não libera a permissão runner",
                    host.agent_name
                ),
                detail: "A política local do agente bloqueia operações DockerCall::Runner*.".into(),
                fix: agent_allow_fix(host.local, "runner"),
            });
        }

        // 4. Limite da central zerado.
        if host.limits.max_runners == 0 {
            findings.push(Finding {
                severity: if host.desired > 0 { "error" } else { "warning" },
                agent_id: Some(host.agent_id),
                agent_name: Some(host.agent_name.clone()),
                pool_id: None,
                pool_name: None,
                title: format!("Limite de runners zerado em '{}'", host.agent_name),
                detail: "O limite configurado na central para este servidor é 0 (runners desligados).".into(),
                fix: "Aumente o limite em Runners do GitHub → Limites por servidor (ou ci_runner_action set_host_limits).".into(),
            });
        }

        // Agente antigo: os runners disputam as vagas de operação longa.
        if let Some(detail) =
            shared_slots_warning(host.agent_version.as_deref(), host.limits.max_runners)
        {
            findings.push(Finding {
                severity: "warning",
                agent_id: Some(host.agent_id),
                agent_name: Some(host.agent_name.clone()),
                pool_id: None,
                pool_name: None,
                title: format!(
                    "Agente '{}' desatualizado para tantos runners",
                    host.agent_name
                ),
                detail,
                fix: "Atualize o agente deste servidor em Servidores remotos.".into(),
            });
        }

        // 7. Soma desejada pelos pools acima do limite configurado na central.
        if host.desired > host.limits.max_runners {
            findings.push(Finding {
                severity: "warning",
                agent_id: Some(host.agent_id),
                agent_name: Some(host.agent_name.clone()),
                pool_id: None,
                pool_name: None,
                title: format!(
                    "Pools em '{}' pedem {} runner(s), mas o limite da central é {}",
                    host.agent_name, host.desired, host.limits.max_runners
                ),
                detail: format!(
                    "A soma de runners desejados nos pools ativos ({}) excede o teto configurado para o servidor ({}).",
                    host.desired, host.limits.max_runners
                ),
                fix: "Reduza a quantidade desejada nos pools ou aumente o limite do servidor em Limites por servidor (ci_runner_action set_host_limits).".into(),
            });
        }

        // Checagens vindas da consulta ao vivo (`RunnerReadiness`) do agente.
        let mut emitted_ceiling_finding = false;
        match &host.agent {
            Some(Ok(readiness)) => {
                if is_windows {
                    let git_missing = readiness
                        .tools
                        .iter()
                        .find(|tool| tool.name.eq_ignore_ascii_case("git"))
                        .is_some_and(|tool| !tool.available);
                    if git_missing {
                        findings.push(Finding {
                            severity: "error",
                            agent_id: Some(host.agent_id),
                            agent_name: Some(host.agent_name.clone()),
                            pool_id: None,
                            pool_name: None,
                            title: format!("Git ausente no servidor Windows '{}'", host.agent_name),
                            detail:
                                "O GitHub Actions Runner exige git.exe disponível no host Windows."
                                    .into(),
                            fix: "Instale o Git for Windows e reinicie o serviço do agente.".into(),
                        });
                    }
                    if readiness.is_elevated == Some(true) {
                        findings.push(Finding {
                            severity: "warning",
                            agent_id: Some(host.agent_id),
                            agent_name: Some(host.agent_name.clone()),
                            pool_id: None,
                            pool_name: None,
                            title: format!(
                                "Agente Windows '{}' rodando como Administrador",
                                host.agent_name
                            ),
                            detail: "Executar jobs nativos sob privilégio administrativo amplia o risco em produção."
                                .into(),
                            fix: "Configure o serviço Windows do netmonitor-agent para usar uma conta local dedicada sem privilégios de administrador."
                                .into(),
                        });
                    }
                } else {
                    // 10. Docker indisponível.
                    if !readiness.docker_available {
                        findings.push(Finding {
                            severity: "error",
                            agent_id: Some(host.agent_id),
                            agent_name: Some(host.agent_name.clone()),
                            pool_id: None,
                            pool_name: None,
                            title: format!("Docker indisponível em '{}'", host.agent_name),
                            detail: "O agente não conseguiu falar com a Engine Docker deste servidor.".into(),
                            fix: "Verifique o serviço Docker e o acesso ao /var/run/docker.sock no servidor.".into(),
                        });
                    }

                    // 9. Imagem não liberada.
                    if !readiness.image_allowed {
                        findings.push(Finding {
                            severity: "error",
                            agent_id: Some(host.agent_id),
                            agent_name: Some(host.agent_name.clone()),
                            pool_id: None,
                            pool_name: None,
                            title: format!("Imagem do runner não liberada em '{}'", host.agent_name),
                            detail: format!(
                                "O agente aceita apenas: {}.",
                                readiness.allowed_images.join(", ")
                            ),
                            fix: format!(
                                "Adicione a imagem em AGENT_RUNNER_IMAGES (ex.: AGENT_RUNNER_IMAGES={DEFAULT_RUNNER_IMAGE}) no ambiente do agente e reinicie-o."
                            ),
                        });
                    }
                }

                // 5. Teto local do agente menor que o limite da central.
                if readiness.max_runners < host.limits.max_runners {
                    emitted_ceiling_finding = true;
                    let mut detail = format!(
                        "A central permite até {} runner(s) em '{}', mas o agente reporta teto local de {} (AGENT_RUNNER_MAX ou versão antiga com padrão 2).",
                        host.limits.max_runners, host.agent_name, readiness.max_runners
                    );
                    let mut fix = agent_ceiling_fix(host.local);
                    if !error_pools_mentioning_max.is_empty() {
                        let names: Vec<&str> = error_pools_mentioning_max
                            .iter()
                            .map(|pool| pool.name.as_str())
                            .collect();
                        detail.push_str(&format!(
                            " Pool(s) em erro por esse teto: {}.",
                            names.join(", ")
                        ));
                        fix.push_str(
                            " Depois, retome os pools em erro (ci_runner_action resume_pool ou botão Retomar).",
                        );
                    }
                    findings.push(Finding {
                        severity: if host.desired > readiness.max_runners {
                            "error"
                        } else {
                            "warning"
                        },
                        agent_id: Some(host.agent_id),
                        agent_name: Some(host.agent_name.clone()),
                        pool_id: None,
                        pool_name: None,
                        title: format!(
                            "Teto local do agente '{}' ({}) é menor que o limite da central ({})",
                            host.agent_name, readiness.max_runners, host.limits.max_runners
                        ),
                        detail,
                        fix,
                    });
                }

                // 6. Ocupação do agente no teto.
                if readiness.max_runners > 0 && readiness.running >= readiness.max_runners {
                    findings.push(Finding {
                        severity: "warning",
                        agent_id: Some(host.agent_id),
                        agent_name: Some(host.agent_name.clone()),
                        pool_id: None,
                        pool_name: None,
                        title: format!(
                            "Agente '{}' atingiu o teto em uso ({}/{})",
                            host.agent_name, readiness.running, readiness.max_runners
                        ),
                        detail: "Todos os slots liberados pelo agente já estão ocupados por containers de runner.".into(),
                        fix: if readiness.max_runners < host.limits.max_runners {
                            agent_ceiling_fix(host.local)
                        } else {
                            "Aguarde jobs concluírem ou aumente o limite do servidor em Limites por servidor.".into()
                        },
                    });
                }
            }
            Some(Err(error)) => {
                findings.push(Finding {
                    severity: "warning",
                    agent_id: Some(host.agent_id),
                    agent_name: Some(host.agent_name.clone()),
                    pool_id: None,
                    pool_name: None,
                    title: format!(
                        "Falha ao consultar prontidão ao vivo de '{}'",
                        host.agent_name
                    ),
                    detail: error.clone(),
                    fix: "Verifique a conexão e os logs do agente nesse servidor.".into(),
                });
            }
            None => {}
        }

        // 8. Pools em estado `error` (os que já foram agrupados no item 5 não duplicam o aviso).
        for pool in host_pools {
            if pool.status != "error" {
                continue;
            }
            let mentions_max = pool
                .last_error
                .as_deref()
                .is_some_and(|err| err.contains("AGENT_RUNNER_MAX"));
            if mentions_max && emitted_ceiling_finding {
                continue;
            }
            let mut fix = "Retome o pool (ci_runner_action resume_pool ou botão Retomar na tela)."
                .to_string();
            if mentions_max {
                fix = format!("{} Depois: {fix}", agent_ceiling_fix(host.local));
            }
            findings.push(Finding {
                severity: "error",
                agent_id: Some(host.agent_id),
                agent_name: Some(host.agent_name.clone()),
                pool_id: Some(pool.id),
                pool_name: Some(pool.name.clone()),
                title: format!("Pool '{}' está em erro", pool.name),
                detail: pool.last_error.clone().unwrap_or_else(|| {
                    "O pool entrou em erro e parou de abrir novos runners.".into()
                }),
                fix,
            });
        }
    }

    findings
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_protocol::docker::ci_runners::RunnerLimits;

    fn ok_readiness(max_runners: u32, running: u32) -> RunnerReadiness {
        RunnerReadiness {
            docker_available: true,
            arch: "x86_64".into(),
            supported_arch: true,
            image_allowed: true,
            image_present: true,
            allowed_images: vec![DEFAULT_RUNNER_IMAGE.into()],
            max_runners,
            running,
            limits: RunnerLimits::default(),
            ..Default::default()
        }
    }

    fn base_host(local: bool) -> HostFacts {
        HostFacts {
            agent_id: 3,
            agent_name: "srv-2-mini-dell".into(),
            local,
            online: true,
            os: Some("linux".into()),
            allows_runner: true,
            allows_runner_native: false,
            refused_protocol: None,
            agent_version: Some("v1.0.23".into()),
            limits: HostLimits {
                max_runners: 6,
                limits: RunnerLimits::default(),
            },
            live: 2,
            desired: 6,
            agent: Some(Ok(ok_readiness(32, 2))),
        }
    }

    #[test]
    fn caso_real_agente_remoto_com_teto_2_e_pool_em_erro_orienta_agente_remoto() {
        let mut host = base_host(false);
        host.agent = Some(Ok(ok_readiness(2, 2)));
        let pools = vec![
            PoolFacts {
                id: 1,
                name: "sgcv4-srv-2-mini-dell".into(),
                agent_id: 3,
                status: "degraded".into(),
                enabled: true,
                desired: 3,
                last_error: Some(
                    "Este host já roda 2 runner(s), o teto de AGENT_RUNNER_MAX".into(),
                ),
            },
            PoolFacts {
                id: 2,
                name: "pontox-v3-srv-2-mini-dell".into(),
                agent_id: 3,
                status: "error".into(),
                enabled: true,
                desired: 3,
                last_error: Some(
                    "Este host já roda 2 runner(s), o teto de AGENT_RUNNER_MAX".into(),
                ),
            },
        ];

        let findings = diagnose(&[host], &pools);
        let ceiling = findings
            .iter()
            .find(|f| f.title.contains("Teto local do agente"))
            .expect("achado de teto");
        assert_eq!(ceiling.severity, "error");
        assert!(ceiling.fix.contains("agente remoto"), "{}", ceiling.fix);
        assert!(
            ceiling.fix.contains(".env da central não vale para ele"),
            "{}",
            ceiling.fix
        );
        assert!(
            ceiling.detail.contains("pontox-v3-srv-2-mini-dell"),
            "pool em erro agrupado no achado do teto: {}",
            ceiling.detail
        );
        assert!(
            !findings.iter().any(|f| f.pool_id == Some(2)),
            "não duplica o pool já agrupado no item 5"
        );
        assert!(findings
            .iter()
            .any(|f| f.title.contains("atingiu o teto em uso")));
    }

    #[test]
    fn agente_antigo_so_avisa_das_vagas_com_limite_alto() {
        let warned = |max_runners: u32, version: &str| {
            let mut host = base_host(false);
            host.limits.max_runners = max_runners;
            host.agent_version = Some(version.into());
            diagnose(&[host], &[])
                .iter()
                .any(|f| f.title.contains("desatualizado para tantos runners"))
        };
        assert!(warned(12, "v1.0.23"));
        assert!(!warned(6, "v1.0.23"));
        assert!(!warned(12, "v1.0.24"));
    }

    #[test]
    fn agente_local_com_teto_menor_orienta_compose_e_env_da_central() {
        let mut host = base_host(true);
        host.agent_name = "Este servidor".into();
        host.agent = Some(Ok(ok_readiness(2, 1)));
        let findings = diagnose(&[host], &[]);
        let ceiling = findings
            .iter()
            .find(|f| f.title.contains("Teto local do agente"))
            .expect("achado");
        assert!(ceiling.fix.contains("docker compose pull"));
        assert!(ceiling.fix.contains(".env da central"));
    }

    #[test]
    fn cobre_offline_permissao_protocolo_zerado_soma_docker_imagem_e_erro_avulso() {
        let mut offline = base_host(false);
        offline.online = false;
        offline.refused_protocol = Some(9);
        offline.limits.max_runners = 0;
        offline.desired = 2;
        offline.agent = None;
        let f1 = diagnose(&[offline], &[]);
        assert!(f1
            .iter()
            .any(|f| f.title.contains("recusado por protocolo")));
        assert!(f1.iter().any(|f| f.title.contains("está offline")));
        assert!(f1.iter().any(|f| f.title.contains("zerado")));
        assert!(f1.iter().any(|f| f.title.contains("limite da central")));

        let mut no_perm = base_host(false);
        no_perm.allows_runner = false;
        no_perm.agent = None;
        let f2 = diagnose(&[no_perm], &[]);
        assert!(f2
            .iter()
            .any(|f| f.title.contains("permissão runner") && f.fix.contains("AGENT_ALLOW")));

        let mut bad_host = base_host(false);
        bad_host.agent = Some(Ok(RunnerReadiness {
            docker_available: false,
            image_allowed: false,
            allowed_images: vec!["ghcr.io/custom/runner".into()],
            max_runners: 32,
            running: 0,
            ..Default::default()
        }));
        let pool_err = PoolFacts {
            id: 9,
            name: "api".into(),
            agent_id: 3,
            status: "error".into(),
            enabled: true,
            desired: 1,
            last_error: Some("5 falhas em 10 min".into()),
        };
        let f3 = diagnose(&[bad_host], &[pool_err]);
        assert!(f3.iter().any(|f| f.title.contains("Docker indisponível")));
        assert!(f3
            .iter()
            .any(|f| f.title.contains("Imagem do runner não liberada")
                && f.fix.contains("AGENT_RUNNER_IMAGES")));
        assert!(f3
            .iter()
            .any(|f| f.pool_id == Some(9) && f.fix.contains("resume_pool")));
    }

    #[test]
    fn host_windows_nativo_nao_acusa_falta_de_docker_e_checa_runner_native_git_e_elevacao() {
        let win = HostFacts {
            agent_id: 9,
            agent_name: "win-vm".into(),
            local: false,
            online: true,
            os: Some("windows".into()),
            allows_runner: false,
            allows_runner_native: true,
            refused_protocol: None,
            agent_version: Some("v1.0.30".into()),
            limits: HostLimits {
                max_runners: 2,
                limits: RunnerLimits::default(),
            },
            live: 0,
            desired: 1,
            agent: Some(Ok(RunnerReadiness {
                docker_available: false,
                image_allowed: false,
                max_runners: 2,
                running: 0,
                os: "windows".into(),
                runtime: RunnerRuntime::Native,
                is_elevated: Some(true),
                tools: vec![agent_protocol::docker::ci_runners::RunnerToolStatus {
                    name: "git".into(),
                    available: false,
                    version: None,
                    path: None,
                }],
                ..Default::default()
            })),
        };
        let findings = diagnose(&[win], &[]);
        assert!(!findings.iter().any(|f| f.title.contains("Docker")));
        assert!(!findings.iter().any(|f| f.title.contains("Imagem")));
        assert!(findings.iter().any(|f| f.title.contains("Git ausente")));
        assert!(findings.iter().any(|f| f.title.contains("Administrador")));
    }
}
