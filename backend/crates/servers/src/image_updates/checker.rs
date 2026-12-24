//! Verificador compartilhado de atualizações de imagens (ADR 030 §2.4).
//!
//! * Roda uma vez no líder da função `Background` (`verificador_de_imagens`).
//! * Lista containers e imagens dos agentes online com `read`, deduplica
//!   referências, consulta o registry via [`RegistryGovernor`] (ou o registry
//!   próprio direto do banco, sem HTTP), grava `image_update_checks`, publica
//!   `docker:updates` e dispara `auto::schedule_detected` + `notify::detected`.

use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};

use chrono::{DateTime, Utc};
use loco_rs::app::AppContext;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};

use agent_protocol::{
    docker::{updates::UPDATE_LABEL, views::DockerContainerSummary},
    policy::Permission,
};
use netmonitor_core::{
    agents::HostKey,
    models::{deploy_targets, image_update_checks, registry_namespace_aliases, registry_tags},
    shared::{errors::AppResult, transaction::begin_write},
};

use crate::{
    deploys::access,
    docker::{engine, hosts},
};

use super::{
    auto, check_is_actionable,
    classify::{
        self, Classification, PreviousCheck, COMPOSE_DEPENDS_ON_LABEL, COMPOSE_SERVICE_LABEL,
    },
    events,
    governor::{self, RegistryGovernor},
    notify,
    plan::{self, EffectivePolicy},
    policies,
    reference::{ImageRef, DOCKER_HUB_REGISTRY},
    registry_client::{RegistryError, RemoteDigest},
    runs,
    settings::{self, ImageUpdateSettings},
    UpdateMode,
};

/// Frequência com que o verificador no líder confere se algum host venceu o
/// intervalo configurado (`interval_hours`).
const POLL_SCHEDULE_TICK: Duration = Duration::from_secs(5 * 60);

/// Consultas novas ao Docker Hub num ciclo. O limite do Hub é por conta ou IP
/// da central, não por servidor verificado.
#[derive(Debug, Default)]
struct HubBudget {
    used: u32,
}

impl HubBudget {
    /// Gasta uma consulta; `false` com o orçamento esgotado.
    fn spend(&mut self, limit: u32) -> bool {
        let allowed = self.used < limit;
        self.used += u32::from(allowed);
        allowed
    }
}

/// Resolve o digest de uma tag do registry próprio direto pelo banco (sem HTTP).
pub async fn resolve_internal_digest(
    ctx: &AppContext,
    repository: &str,
    tag: &str,
) -> Result<RemoteDigest, RegistryError> {
    // O container criado antes de o identificador mudar cita o nome antigo.
    let repo = registry_namespace_aliases::find_repository(&ctx.db, repository)
        .await
        .map_err(|error| RegistryError::Unreachable(error.to_string()))?;
    let Some(repo) = repo else {
        return Err(RegistryError::NotFound);
    };
    let tag_row = registry_tags::Entity::find()
        .filter(registry_tags::Column::RepositoryId.eq(repo.id))
        .filter(registry_tags::Column::Name.eq(tag))
        .one(&ctx.db)
        .await
        .map_err(|error| RegistryError::Unreachable(error.to_string()))?;
    let Some(tag_row) = tag_row else {
        return Err(RegistryError::NotFound);
    };
    Ok(RemoteDigest {
        digest: tag_row.manifest_digest,
    })
}

/// Verifica todos os containers de um único servidor Docker (`POST .../check`
/// ou rotina agendada).
///
/// # Errors
///
/// `503` se o agente estiver offline; erro do banco ou da Engine.
pub async fn check_host(
    ctx: &AppContext,
    host_key: &HostKey,
    now: DateTime<Utc>,
    force: bool,
) -> AppResult<()> {
    check_host_within(ctx, host_key, now, force, &mut HubBudget::default()).await
}

async fn check_host_within(
    ctx: &AppContext,
    host_key: &HostKey,
    now: DateTime<Utc>,
    force: bool,
    budget: &mut HubBudget,
) -> AppResult<()> {
    let probe_id = host_key.probe_id();
    let gov = RegistryGovernor::from_context(ctx);
    let Some(guard) = gov.begin_host_check(probe_id) else {
        return Ok(());
    };
    events::publish_host(ctx, host_key).await;

    let result = check_host_inner(ctx, host_key, &gov, now, force, budget).await;
    drop(guard);
    events::publish_host(ctx, host_key).await;
    result
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct QueryKey {
    canonical: String,
    credential_id: Option<i64>,
}

struct PreparedContainer {
    summary: DockerContainerSummary,
    name: String,
    service: Option<String>,
    parsed: Option<ImageRef>,
    effective: EffectivePolicy,
    managed_by_deploy: bool,
    built_here: bool,
    query_key: Option<QueryKey>,
}

async fn check_host_inner(
    ctx: &AppContext,
    host_key: &HostKey,
    gov: &RegistryGovernor,
    now: DateTime<Utc>,
    force: bool,
    budget: &mut HubBudget,
) -> AppResult<()> {
    let probe_id = host_key.probe_id();
    let host = hosts::resolve(ctx, *host_key)?;
    let containers = engine::list_containers(host.engine.as_ref()).await?;
    let images = engine::list_images(host.engine.as_ref()).await?;

    let cfg = settings::load(&ctx.db).await?;
    let host_policies = policies::list_for_probe(&ctx.db, probe_id).await?;
    let deploy_projects: HashSet<String> = deploy_targets::Entity::find()
        .filter(deploy_targets::Column::ProbeId.eq(probe_id))
        .all(&ctx.db)
        .await?
        .into_iter()
        .map(|target| target.project)
        .collect();
    let existing_checks: HashMap<String, image_update_checks::Model> =
        runs::checks_for_probe(&ctx.db, probe_id)
            .await?
            .into_iter()
            .map(|row| (row.container_name.clone(), row))
            .collect();

    let image_digests: HashMap<String, Vec<String>> = images
        .into_iter()
        .map(|img| (img.id, img.repo_digests))
        .collect();

    // 1. Prepara containers e coleta o conjunto deduplicado de consultas.
    let mut prepared = Vec::with_capacity(containers.len());
    let mut unique_queries: HashMap<QueryKey, ImageRef> = HashMap::new();

    for summary in containers {
        let name = summary.display_name();
        let service = summary.labels.get(COMPOSE_SERVICE_LABEL).cloned();
        let effective = plan::effective_policy(
            &host_policies,
            &name,
            summary.project_name.as_deref(),
            &summary.labels,
            cfg.default_mode,
        );
        let managed_by_deploy = summary
            .project_name
            .as_deref()
            .is_some_and(|project| deploy_projects.contains(project));
        let parsed = ImageRef::parse(&summary.image);
        let built_here = parsed.as_ref().is_some_and(|img| {
            let previous = existing_checks.get(&name).map(|row| PreviousCheck {
                status: &row.status,
                image: &row.image,
                local_image_id: &row.local_image_id,
            });
            classify::built_here(&summary, img, previous)
        });

        let needs_remote = !summary.protected
            && !managed_by_deploy
            && !built_here
            && effective.mode != UpdateMode::Off
            && parsed.as_ref().is_some_and(|img| !img.is_pinned())
            && image_digests.get(&summary.image_id).is_some_and(|digests| {
                parsed.as_ref().is_some_and(|img| {
                    digests
                        .iter()
                        .any(|entry| img.matching_repo_digest(entry).is_some())
                })
            });

        let query_key = if needs_remote {
            parsed.as_ref().map(|img| {
                let key = QueryKey {
                    canonical: img.canonical(),
                    credential_id: effective.credential_id(),
                };
                unique_queries
                    .entry(key.clone())
                    .or_insert_with(|| img.clone());
                key
            })
        } else {
            None
        };

        prepared.push(PreparedContainer {
            summary,
            name,
            service,
            parsed,
            effective,
            managed_by_deploy,
            built_here,
            query_key,
        });
    }

    // 2. Consulta cada referência única (registry próprio no banco ou HTTP via governor).
    let ttl = governor::cache_ttl(cfg.interval_hours);
    let mut results: HashMap<QueryKey, Result<RemoteDigest, RegistryError>> = HashMap::new();

    for (key, img) in unique_queries {
        let outcome = query_reference(
            ctx,
            gov,
            &cfg,
            &img,
            key.credential_id,
            ttl,
            force,
            now,
            budget,
        )
        .await;
        if let Some(outcome) = outcome {
            results.insert(key, outcome);
        }
    }

    // 3. Classifica e persiste `image_update_checks`, removendo containers que sumiram.
    let current_names: HashSet<String> = prepared.iter().map(|p| p.name.clone()).collect();
    let txn = begin_write(&ctx.db).await?;
    runs::lock_checks(&txn, &[probe_id]).await?;

    for (old_name, old_row) in &existing_checks {
        if !current_names.contains(old_name) {
            let _ = image_update_checks::Entity::delete_by_id(old_row.id)
                .exec(&txn)
                .await;
        }
    }

    let mut newly_detected = Vec::new();
    for item in prepared {
        let digests = image_digests
            .get(&item.summary.image_id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let previous = existing_checks.get(&item.name);
        let remote = item.query_key.as_ref().and_then(|key| {
            results
                .get(key)
                .map(|res| res.as_ref().map(|d| d.digest.as_str()))
        });
        let classified = classify::classify(
            &item.summary,
            digests,
            remote,
            &item.effective,
            item.managed_by_deploy,
            item.built_here,
            previous.and_then(|row| row.remote_digest.as_deref()),
        );
        let saved = upsert_check(&txn, probe_id, &item, &classified, previous, now).await?;
        if check_is_actionable(&saved)
            && saved.remote_digest.is_some()
            && saved.notified_digest != saved.remote_digest
        {
            newly_detected.push(saved);
        }
    }
    txn.commit().await?;

    // 4. Agenda atualizações automáticas e envia resumo de notificações.
    if let Err(error) = auto::schedule_detected(ctx, probe_id, now).await {
        tracing::warn!(%host_key, %error, "falha ao agendar atualizações automáticas");
    }
    if !newly_detected.is_empty() {
        let host_name = host_name(ctx, probe_id)
            .await
            .unwrap_or_else(|| host_key.to_string());
        notify::detected(ctx, host_key, &host_name, &cfg, &newly_detected).await;
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn query_reference(
    ctx: &AppContext,
    gov: &RegistryGovernor,
    cfg: &ImageUpdateSettings,
    img: &ImageRef,
    pinned_credential_id: Option<i64>,
    ttl: chrono::Duration,
    force: bool,
    now: DateTime<Utc>,
    budget: &mut HubBudget,
) -> Option<Result<RemoteDigest, RegistryError>> {
    if cfg.is_internal_registry(&img.registry) {
        let tag = img.tag.as_deref().unwrap_or("latest");
        return Some(resolve_internal_digest(ctx, &img.repository, tag).await);
    }

    // Orçamento do Docker Hub conta apenas consultas novas (fora do cache).
    let is_hub = img.registry == DOCKER_HUB_REGISTRY;
    let in_cache = gov.cached(img, ttl, force, now).is_some();
    if is_hub && !in_cache && !budget.spend(cfg.docker_hub_budget) {
        // Fica para o próximo ciclo (`None` mantém pendente/stale).
        return None;
    }

    let auth = match access::registry_auth_for(&ctx.db, &img.registry, pinned_credential_id).await {
        Ok(auth) => auth,
        Err(error) => {
            tracing::warn!(registry = %img.registry, %error, "falha ao abrir credencial do registry");
            None
        }
    };
    let insecure = cfg.is_insecure_registry(&img.registry);
    Some(
        gov.query(img, auth.as_ref(), insecure, false, ttl, force, now)
            .await,
    )
}

async fn upsert_check<C: sea_orm::ConnectionTrait>(
    db: &C,
    probe_id: i64,
    item: &PreparedContainer,
    classified: &Classification,
    previous: Option<&image_update_checks::Model>,
    now: DateTime<Utc>,
) -> AppResult<image_update_checks::Model> {
    let canonical = item
        .parsed
        .as_ref()
        .map_or_else(|| item.summary.image.clone(), ImageRef::canonical);
    let registry = item.parsed.as_ref().map_or_else(
        || DOCKER_HUB_REGISTRY.to_string(),
        |img| img.registry.clone(),
    );

    let remote_changed_at = match (&classified.remote_digest, previous) {
        (Some(new_digest), Some(prev))
            if prev.remote_digest.as_deref() == Some(new_digest.as_str()) =>
        {
            prev.remote_changed_at.or_else(|| Some(now.into()))
        }
        (Some(_), _) => Some(now.into()),
        (None, Some(prev)) => prev.remote_changed_at,
        (None, None) => None,
    };

    let update_label = item
        .summary
        .labels
        .get(UPDATE_LABEL)
        .map(|value| value.trim().chars().take(64).collect::<String>());
    let depends_on = item.summary.labels.get(COMPOSE_DEPENDS_ON_LABEL).cloned();

    let notified_digest = previous.and_then(|prev| prev.notified_digest.clone());

    if let Some(prev) = previous {
        let mut active: image_update_checks::ActiveModel = prev.clone().into();
        active.container_id = Set(item.summary.id.clone());
        active.project = Set(item.summary.project_name.clone());
        active.service = Set(item.service.clone());
        active.image = Set(item.summary.image.clone());
        active.image_canonical = Set(canonical);
        active.registry = Set(registry);
        active.local_image_id = Set(item.summary.image_id.clone());
        active.local_digest = Set(classified.local_digest.clone());
        active.remote_digest = Set(classified.remote_digest.clone());
        active.status = Set(classified.status.as_str().to_string());
        active.error = Set(classified.error.clone());
        active.remote_changed_at = Set(remote_changed_at);
        active.notified_digest = Set(notified_digest);
        active.checked_at = Set(Some(now.into()));
        active.update_label = Set(update_label);
        active.depends_on = Set(depends_on);
        Ok(active.update(db).await?)
    } else {
        Ok(image_update_checks::ActiveModel {
            probe_id: Set(probe_id),
            container_name: Set(item.name.clone()),
            container_id: Set(item.summary.id.clone()),
            project: Set(item.summary.project_name.clone()),
            service: Set(item.service.clone()),
            image: Set(item.summary.image.clone()),
            image_canonical: Set(canonical),
            registry: Set(registry),
            local_image_id: Set(item.summary.image_id.clone()),
            local_digest: Set(classified.local_digest.clone()),
            remote_digest: Set(classified.remote_digest.clone()),
            status: Set(classified.status.as_str().to_string()),
            error: Set(classified.error.clone()),
            remote_changed_at: Set(remote_changed_at),
            notified_digest: Set(None),
            checked_at: Set(Some(now.into())),
            update_label: Set(update_label),
            depends_on: Set(depends_on),
            ..Default::default()
        }
        .insert(db)
        .await?)
    }
}

pub(crate) async fn host_name(ctx: &AppContext, probe_id: i64) -> Option<String> {
    netmonitor_core::agents::identity::list(&ctx.db)
        .await
        .ok()?
        .into_iter()
        .find(|probe| probe.id == probe_id)
        .map(|probe| probe.name)
}

/// Cada ciclo começa por um servidor diferente: com o orçamento do Hub curto,
/// os últimos da lista nunca seriam consultados.
fn rotate<T>(hosts: &mut [T], now: DateTime<Utc>, interval: chrono::Duration) {
    let (Ok(cycle), false) = (
        usize::try_from(now.timestamp() / interval.num_seconds().max(1)),
        hosts.is_empty(),
    ) else {
        return;
    };
    let start = cycle % hosts.len();
    hosts.rotate_left(start);
}

/// Verifica todos os hosts online cujo intervalo de verificação venceu.
///
/// # Errors
///
/// Banco.
pub async fn check_due_hosts(ctx: &AppContext, now: DateTime<Utc>) -> AppResult<usize> {
    let cfg = settings::load(&ctx.db).await?;
    if !cfg.enabled {
        return Ok(0);
    }
    let interval = chrono::Duration::hours(i64::from(cfg.interval_hours));
    let mut all_hosts = hosts::list(ctx).await?;
    rotate(&mut all_hosts, now, interval);
    let mut budget = HubBudget::default();
    let mut checked = 0;

    for host in all_hosts {
        if !host.online || !host.docker_available || !host.policy.contains(&Permission::Read) {
            continue;
        }
        let checks = runs::checks_for_probe(&ctx.db, host.agent_id).await?;
        let last_checked = checks
            .iter()
            .filter_map(|row| row.checked_at.map(|dt| dt.with_timezone(&Utc)))
            .max();
        let due = last_checked.is_none_or(|at| now - at >= interval);
        if !due {
            continue;
        }
        let host_key = HostKey::agent(host.agent_id);
        if let Err(error) = check_host_within(ctx, &host_key, now, false, &mut budget).await {
            tracing::warn!(%host_key, %error, "verificação agendada de imagens falhou");
        } else {
            checked += 1;
        }
    }
    Ok(checked)
}

/// Rotina de fundo no líder da função `Background` (`verificador_de_imagens`).
pub async fn run(ctx: AppContext) {
    loop {
        if let Err(error) = check_due_hosts(&ctx, Utc::now()).await {
            tracing::warn!(%error, "ciclo do verificador de imagens falhou");
        }
        tokio::time::sleep(POLL_SCHEDULE_TICK).await;
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    #[test]
    fn orcamento_do_hub_e_do_ciclo() {
        let mut budget = HubBudget::default();
        assert!(budget.spend(2) && budget.spend(2));
        assert!(!budget.spend(2), "o servidor seguinte não ganha outro");
    }

    #[test]
    fn cada_ciclo_comeca_por_outro_servidor() {
        let interval = chrono::Duration::hours(6);
        let first = |cycle: i64| {
            let mut hosts = ["a", "b", "c"];
            let now = Utc
                .timestamp_opt(cycle * interval.num_seconds(), 0)
                .unwrap();
            rotate(&mut hosts, now, interval);
            hosts[0]
        };
        assert_eq!(
            [first(0), first(1), first(2), first(3)],
            ["a", "b", "c", "a"]
        );
        rotate::<u8>(&mut [], Utc::now(), interval);
    }
}
