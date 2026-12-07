//! Classificação pura do estado de atualização de um container (ADR 030 §2.4).

use agent_protocol::docker::views::DockerContainerSummary;

use super::{
    plan::EffectivePolicy, reference::ImageRef, registry_client::RegistryError, CheckStatus,
    UpdateMode,
};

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
/// 5. `local_only` (imagem sem `RepoDigests` para o repositório)
/// 6. Comparação com o resultado remoto (ou `pending` se ainda não consultado;
///    em erro do registry, preserva `previous_remote_digest`).
#[must_use]
pub fn classify(
    container: &DockerContainerSummary,
    image_repo_digests: &[String],
    remote: Option<Result<&str, &RegistryError>>,
    effective: &EffectivePolicy,
    managed_by_deploy: bool,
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
            None,
        );
        assert_eq!(c.status, CheckStatus::Pinned);
        let c = classify(
            &container(&d_old, false),
            &digests,
            None,
            &policy(UpdateMode::Notify),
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
            None,
        );
        assert_eq!(c.status, CheckStatus::UpdateAvailable);
        assert_eq!(c.local_digest.as_deref(), Some(d_old.as_str()));
        assert_eq!(c.remote_digest.as_deref(), Some(d_new.as_str()));

        // unauthorized / not_found / rate_limited / unreachable preservam digest anterior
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
                &container("nginx:alpine", false),
                &digests,
                Some(Err(&err)),
                &policy(UpdateMode::Notify),
                false,
                Some(&d_new),
            );
            assert_eq!(c.status, expected);
            assert_eq!(c.remote_digest.as_deref(), Some(d_new.as_str()));
            assert!(c.error.is_some());
        }
    }
}
