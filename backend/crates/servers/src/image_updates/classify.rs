//! Classificação pura do estado de atualização de um container (ADR 030 §2.4).

use agent_protocol::docker::views::DockerContainerSummary;

use super::{
    plan::EffectivePolicy, reference::ImageRef, registry_client::RegistryError, CheckStatus,
    UpdateMode,
};

/// Label do Compose com o nome do serviço.
pub const COMPOSE_SERVICE_LABEL: &str = "com.docker.compose.service";
/// Label do Compose com as dependências do serviço.
pub const COMPOSE_DEPENDS_ON_LABEL: &str = "com.docker.compose.depends_on";

/// O que a conferência anterior de um container concluiu.
#[derive(Debug, Clone, Copy)]
pub struct PreviousCheck<'a> {
    pub status: &'a str,
    pub image: &'a str,
    pub local_image_id: &'a str,
}

/// A imagem foi compilada neste servidor — sabido sem consultar a rede.
///
/// Com o image store do containerd (padrão da Engine 29), até a imagem
/// compilada no servidor ganha `RepoDigests`, então eles não provam mais que
/// ela veio de um registry. Sobram dois sinais:
/// * o nome é o que o Compose dá a um serviço com `build:`
///   (`<projeto>-<serviço>`, ou `<projeto>_<serviço>` no Compose v1), sem
///   registry nem dono;
/// * a conferência anterior já concluiu isso para esta mesma imagem (mesma
///   referência e mesmo ID local) — não se pergunta de novo ao Docker Hub.
#[must_use]
pub fn built_here(
    container: &DockerContainerSummary,
    parsed: &ImageRef,
    previous: Option<PreviousCheck<'_>>,
) -> bool {
    if previous.is_some_and(|prev| {
        prev.status == CheckStatus::LocalOnly.as_str()
            && prev.image == container.image
            && prev.local_image_id == container.image_id
    }) {
        return true;
    }
    let (Some(project), Some(service)) = (
        container.project_name.as_deref(),
        container.labels.get(COMPOSE_SERVICE_LABEL),
    ) else {
        return false;
    };
    is_compose_build_name(parsed, project, service)
}

/// O nome é o que o Compose dá à imagem de um serviço com `build:`
/// (`<projeto>-<serviço>`, ou `<projeto>_<serviço>` no Compose v1), sem
/// registry nem dono.
#[must_use]
pub fn is_compose_build_name(parsed: &ImageRef, project: &str, service: &str) -> bool {
    if !parsed.is_hub_library() {
        return false;
    }
    let name = parsed.repository.trim_start_matches("library/");
    [
        format!("{project}-{service}"),
        format!("{project}_{service}"),
    ]
    .iter()
    .any(|default| default.eq_ignore_ascii_case(name))
}

/// Resultado da classificação de um container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Classification {
    pub status: CheckStatus,
    pub local_digest: Option<String>,
    pub remote_digest: Option<String>,
    pub error: Option<String>,
}

/// Determina o [`CheckStatus`] de um container sem fazer E/S.
///
/// Ordem de prioridade:
/// 1. `protected` (`com.netmonitor.protected`)
/// 2. `managed_by_deploy` (projeto já pertence a `deploy_targets`)
/// 3. `excluded` (política `off` ou label soberana `com.netmonitor.update=disabled`)
/// 4. `pinned` (referência `@sha256:...` ou ID cru `sha256:...`)
/// 5. `local_only` (compilada neste servidor — [`built_here`] —, sem
///    `RepoDigests` para o repositório, ou recusada pelo espaço oficial do
///    Docker Hub, onde só existe imagem pública)
/// 6. Comparação com o resultado remoto (ou `pending` se ainda não consultado;
///    em erro do registry, preserva `previous_remote_digest`).
#[must_use]
pub fn classify(
    container: &DockerContainerSummary,
    image_repo_digests: &[String],
    remote: Option<Result<&str, &RegistryError>>,
    effective: &EffectivePolicy,
    managed_by_deploy: bool,
    built_here: bool,
    previous_remote_digest: Option<&str>,
) -> Classification {
    if container.protected {
        return simple(CheckStatus::Protected, None, None, None);
    }
    if managed_by_deploy {
        return simple(CheckStatus::ManagedByDeploy, None, None, None);
    }
    if effective.mode == UpdateMode::Off {
        return simple(CheckStatus::Excluded, None, None, None);
    }

    let Some(parsed) = ImageRef::parse(&container.image) else {
        return simple(CheckStatus::Pinned, None, None, None);
    };
    if parsed.is_pinned() {
        return simple(CheckStatus::Pinned, parsed.digest, None, None);
    }
    if built_here {
        return simple(CheckStatus::LocalOnly, None, None, None);
    }

    let matching: Vec<&str> = image_repo_digests
        .iter()
        .filter_map(|entry| parsed.matching_repo_digest(entry))
        .collect();
    if matching.is_empty() {
        return simple(CheckStatus::LocalOnly, None, None, None);
    }

    let first_local = matching.first().map(|digest| (*digest).to_string());
    let prev_remote = previous_remote_digest.map(ToString::to_string);

    match remote {
        None => simple(CheckStatus::Pending, first_local, prev_remote, None),
        Some(Ok(remote_digest)) => {
            if matching.contains(&remote_digest) {
                simple(
                    CheckStatus::UpToDate,
                    Some(remote_digest.to_string()),
                    Some(remote_digest.to_string()),
                    None,
                )
            } else {
                simple(
                    CheckStatus::UpdateAvailable,
                    first_local,
                    Some(remote_digest.to_string()),
                    None,
                )
            }
        }
        Some(Err(RegistryError::Unauthorized(_) | RegistryError::NotFound))
            if parsed.is_hub_library() =>
        {
            simple(CheckStatus::LocalOnly, None, None, None)
        }
        Some(Err(err)) => {
            let status = match err {
                RegistryError::Unauthorized(_) => CheckStatus::Unauthorized,
                RegistryError::NotFound => CheckStatus::NotFound,
                RegistryError::RateLimited { .. } => CheckStatus::RateLimited,
                RegistryError::Unreachable(_) | RegistryError::Protocol(_) => {
                    CheckStatus::Unreachable
                }
            };
            simple(status, first_local, prev_remote, Some(err.to_string()))
        }
    }
}

fn simple(
    status: CheckStatus,
    local_digest: Option<String>,
    remote_digest: Option<String>,
    error: Option<String>,
) -> Classification {
    Classification {
        status,
        local_digest,
        remote_digest,
        error,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use crate::image_updates::ModeSource;

    fn container(image: &str, protected: bool) -> DockerContainerSummary {
        DockerContainerSummary {
            id: "cid-1".into(),
            names: vec!["/web".into()],
            image: image.into(),
            image_id: "sha256:local".into(),
            state: "running".into(),
            status: "Up".into(),
            labels: HashMap::new(),
            ports: Vec::new(),
            created: 0,
            project_name: Some("portal".into()),
            protected,
        }
    }

    fn policy(mode: UpdateMode) -> EffectivePolicy {
        EffectivePolicy {
            mode,
            source: ModeSource::Default,
            policy: None,
        }
    }

    #[test]
    fn classifica_todos_os_doze_estados() {
        let d_old = format!("sha256:{}", "a".repeat(64));
        let d_new = format!("sha256:{}", "b".repeat(64));
        let digests = vec![format!("nginx@{d_old}")];

        // protected
        let c = classify(
            &container("nginx:alpine", true),
            &digests,
            None,
            &policy(UpdateMode::Notify),
            false,
            false,
            None,
        );
        assert_eq!(c.status, CheckStatus::Protected);

        // managed_by_deploy
        let c = classify(
            &container("nginx:alpine", false),
            &digests,
            None,
            &policy(UpdateMode::Notify),
            true,
            false,
            None,
        );
        assert_eq!(c.status, CheckStatus::ManagedByDeploy);

        // excluded
        let c = classify(
            &container("nginx:alpine", false),
            &digests,
            None,
            &policy(UpdateMode::Off),
            false,
            false,
            None,
        );
        assert_eq!(c.status, CheckStatus::Excluded);

        // pinned (@sha256 e id cru)
        let c = classify(
            &container(&format!("nginx@{d_old}"), false),
            &digests,
            None,
            &policy(UpdateMode::Notify),
            false,
            false,
            None,
        );
        assert_eq!(c.status, CheckStatus::Pinned);
        let c = classify(
            &container(&d_old, false),
            &digests,
            None,
            &policy(UpdateMode::Notify),
            false,
            false,
            None,
        );
        assert_eq!(c.status, CheckStatus::Pinned);

        // local_only
        let c = classify(
            &container("nginx:alpine", false),
            &[],
            None,
            &policy(UpdateMode::Notify),
            false,
            false,
            None,
        );
        assert_eq!(c.status, CheckStatus::LocalOnly);

        // local_only: compilada aqui, mesmo com RepoDigests (containerd store)
        let c = classify(
            &container("nginx:alpine", false),
            &digests,
            None,
            &policy(UpdateMode::Notify),
            false,
            true,
            None,
        );
        assert_eq!(c.status, CheckStatus::LocalOnly);

        // pending
        let c = classify(
            &container("nginx:alpine", false),
            &digests,
            None,
            &policy(UpdateMode::Notify),
            false,
            false,
            None,
        );
        assert_eq!(c.status, CheckStatus::Pending);

        // up_to_date
        let c = classify(
            &container("nginx:alpine", false),
            &digests,
            Some(Ok(&d_old)),
            &policy(UpdateMode::Notify),
            false,
            false,
            None,
        );
        assert_eq!(c.status, CheckStatus::UpToDate);

        // update_available
        let c = classify(
            &container("nginx:alpine", false),
            &digests,
            Some(Ok(&d_new)),
            &policy(UpdateMode::Notify),
            false,
            false,
            None,
        );
        assert_eq!(c.status, CheckStatus::UpdateAvailable);
        assert_eq!(c.local_digest.as_deref(), Some(d_old.as_str()));
        assert_eq!(c.remote_digest.as_deref(), Some(d_new.as_str()));

        // unauthorized / not_found / rate_limited / unreachable preservam digest anterior
        let owned = vec![format!("acme/web@{d_old}")];
        for (err, expected) in [
            (
                RegistryError::Unauthorized("401".into()),
                CheckStatus::Unauthorized,
            ),
            (RegistryError::NotFound, CheckStatus::NotFound),
            (
                RegistryError::RateLimited {
                    retry_after: Some(60),
                },
                CheckStatus::RateLimited,
            ),
            (
                RegistryError::Unreachable("timeout".into()),
                CheckStatus::Unreachable,
            ),
        ] {
            let c = classify(
                &container("acme/web:1", false),
                &owned,
                Some(Err(&err)),
                &policy(UpdateMode::Notify),
                false,
                false,
                Some(&d_new),
            );
            assert_eq!(c.status, expected);
            assert_eq!(c.remote_digest.as_deref(), Some(d_new.as_str()));
            assert!(c.error.is_some());
        }
    }

    #[test]
    fn recusa_no_espaco_oficial_do_hub_e_imagem_local() {
        let digest = format!("sha256:{}", "a".repeat(64));
        let digests = vec![format!("nextjus-api@{digest}")];
        for err in [
            RegistryError::Unauthorized("401".into()),
            RegistryError::NotFound,
        ] {
            let c = classify(
                &container("nextjus-api:prod", false),
                &digests,
                Some(Err(&err)),
                &policy(UpdateMode::Notify),
                false,
                false,
                None,
            );
            assert_eq!(c.status, CheckStatus::LocalOnly);
            assert!(c.error.is_none());
        }
        // Fora do espaço oficial a recusa continua pedindo credencial.
        let ghcr = vec![format!("ghcr.io/acme/api@{digest}")];
        let c = classify(
            &container("ghcr.io/acme/api:latest", false),
            &ghcr,
            Some(Err(&RegistryError::Unauthorized("401".into()))),
            &policy(UpdateMode::Notify),
            false,
            false,
            None,
        );
        assert_eq!(c.status, CheckStatus::Unauthorized);
    }

    #[test]
    fn reconhece_imagem_compilada_pelo_compose() {
        let mut c = container("backup_multi-db_rust-backend", false);
        c.project_name = Some("backup_multi-db_rust".into());
        c.labels
            .insert(COMPOSE_SERVICE_LABEL.into(), "backend".into());
        let parsed = ImageRef::parse(&c.image).expect("ok");
        assert!(built_here(&c, &parsed, None));

        // Nome de imagem escolhido no compose: não dá para saber sem perguntar.
        let mut custom = container("nextjus-api:prod", false);
        custom
            .labels
            .insert(COMPOSE_SERVICE_LABEL.into(), "nextjus-api".into());
        let parsed = ImageRef::parse(&custom.image).expect("ok");
        assert!(!built_here(&custom, &parsed, None));

        // ...até a primeira conferência concluir; depois fica lembrado.
        let previous = PreviousCheck {
            status: "local_only",
            image: "nextjus-api:prod",
            local_image_id: "sha256:local",
        };
        assert!(built_here(&custom, &parsed, Some(previous)));
        let rebuilt = PreviousCheck {
            local_image_id: "sha256:outra",
            ..previous
        };
        assert!(!built_here(&custom, &parsed, Some(rebuilt)));

        // Imagem de registry nunca é "compilada aqui" pelo nome.
        let mut ghcr = container("ghcr.io/acme/portal-web:latest", false);
        ghcr.labels
            .insert(COMPOSE_SERVICE_LABEL.into(), "web".into());
        let parsed = ImageRef::parse(&ghcr.image).expect("ok");
        assert!(!built_here(&ghcr, &parsed, None));
    }
}
