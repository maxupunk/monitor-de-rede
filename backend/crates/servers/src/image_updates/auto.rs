//! Gatilhos automáticos de atualização de imagens (ADR 030 §2.5 e §2.7):
//! * `schedule_detected`: modo `auto` quando o verificador encontra versão nova;
//! * `ci_requested`: hook OIDC `POST /api/deploy-hooks/github/images` (modo `auto_ci`);
//! * `internal_tag_moved`: push no registry próprio (`catalog::set_tag`).

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Local, Utc};
use loco_rs::app::AppContext;

use netmonitor_core::{
    agents::HostKey,
    models::{image_update_checks, image_update_runs},
    shared::errors::{AppError, AppResult},
};

use crate::{
    deploys::{
        oidc::GithubClaims,
        refs::{self, GitRef},
        webhook,
    },
    dtos::image_updates::ImageHookInput,
    views::image_updates::{ImageHookItemResponse, ImageHookResponse, ImageHookRunRef},
};

use super::{
    checker, dispatcher, events,
    governor::RegistryGovernor,
    notify::{self, RunMoment},
    plan, policies,
    reference::ImageRef,
    runs::{self, NewRun},
    settings, CheckStatus, RunStatus, RunTrigger, UpdateMode,
};

/// Agenda atualizações automáticas (`mode == auto`) para os containers de
/// `probe_id` que estão em `update_available`.
///
/// # Errors
///
/// Banco.
pub async fn schedule_detected(
    ctx: &AppContext,
    probe_id: i64,
    now: DateTime<Utc>,
) -> AppResult<usize> {
    let cfg = settings::load(&ctx.db).await?;
    let gov = RegistryGovernor::from_context(ctx);
    let host_policies = policies::list_for_probe(&ctx.db, probe_id).await?;
    let checks = runs::checks_for_probe(&ctx.db, probe_id).await?;
    let (recent_runs, _) = runs::history(&ctx.db, Some(probe_id), None, Some(1), Some(200)).await?;
    let local_now = now.with_timezone(&Local);

    let mut to_create = Vec::new();
    for check in &checks {
        let labels = gov.container_update_labels(probe_id, &check.container_name);
        let effective = plan::effective_policy(
            &host_policies,
            &check.container_name,
            check.project.as_deref(),
            &labels,
            cfg.default_mode,
        );
        if !plan::should_auto(check, &effective, &recent_runs) {
            continue;
        }
        let (status, not_before) =
            plan::initial_auto_status(effective.requires_approval(), effective.window(), local_now);
        to_create.push(NewRun {
            probe_id,
            container_name: check.container_name.clone(),
            project: check.project.clone(),
            image: check.image.clone(),
            trigger: RunTrigger::Schedule,
            status,
            batch_id: None,
            position: 0,
            from_image_id: Some(check.local_image_id.clone()),
            from_digest: check.local_digest.clone(),
            expected_digest: check.remote_digest.clone(),
            revert_to: None,
            requested_by: Some("agendamento".to_string()),
            github_repository: None,
            github_ref: None,
            commit_sha: None,
            not_before,
        });
    }

    if to_create.is_empty() {
        return Ok(0);
    }

    let created = runs::create(&ctx.db, &to_create).await?;
    let host_key = HostKey::agent(probe_id);
    let host_name = checker::host_name(ctx, probe_id)
        .await
        .unwrap_or_else(|| host_key.to_string());
    for run in &created {
        if run.status == RunStatus::AwaitingApproval.as_str() {
            notify::run_event(ctx, &host_name, RunMoment::AwaitingApproval, run, &cfg).await;
        }
    }
    events::publish_host(ctx, &host_key).await;
    dispatcher::nudge(ctx);
    Ok(created.len())
}

/// Processa o aviso OIDC do GitHub Actions (`POST /api/deploy-hooks/github/images`).
///
/// O token OIDC nunca escolhe host nem container: só casa com políticas
/// `auto_ci` que autorizam `claims.repository` e `claims.git_ref`. Imagens sem
/// política compatível retornam `status: "ignored"` sem vazar o inventário.
///
/// # Errors
///
/// `Validation` para evento que não seja `push`/`workflow_dispatch`, ref de PR
/// ou payload inválido; banco.
pub async fn ci_requested(
    ctx: &AppContext,
    claims: &GithubClaims,
    input: &ImageHookInput,
) -> AppResult<ImageHookResponse> {
    input.validate()?;
    if !webhook::is_deploy_event(claims.event_name.as_deref()) {
        return Err(AppError::validation(format!(
            "O evento {} do GitHub não dispara atualização: só push e workflow_dispatch",
            claims.event_name.as_deref().unwrap_or("(sem nome)")
        )));
    }
    let git_ref = GitRef::parse(&claims.git_ref)?;

    let cfg = settings::load(&ctx.db).await?;
    let gov = RegistryGovernor::from_context(ctx);
    let all_policies = policies::list(&ctx.db).await?;
    let mut policies_by_probe: HashMap<i64, Vec<_>> = HashMap::new();
    for policy in all_policies {
        policies_by_probe
            .entry(policy.probe_id)
            .or_default()
            .push(policy);
    }

    let local_now = Local::now();
    let mut items = Vec::with_capacity(input.images.len());
    let mut touched_probes = HashSet::new();
    let mut total_runs = 0usize;

    for item in &input.images {
        let Some(parsed) = ImageRef::parse(&item.image) else {
            items.push(ImageHookItemResponse {
                image: item.image.clone(),
                status: "ignored".into(),
                reason: Some("referência de imagem inválida".into()),
                runs: Vec::new(),
            });
            continue;
        };
        let canonical = parsed.canonical();
        let checks = runs::checks_by_canonical(&ctx.db, &canonical).await?;
        let expected_digest = item
            .digest
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        let mut new_runs = Vec::new();
        for check in checks {
            if !is_ci_eligible_status(&check.status) {
                continue;
            }
            let host_policies = policies_by_probe
                .get(&check.probe_id)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let labels = gov.container_update_labels(check.probe_id, &check.container_name);
            let effective = plan::effective_policy(
                host_policies,
                &check.container_name,
                check.project.as_deref(),
                &labels,
                cfg.default_mode,
            );
            if effective.mode != UpdateMode::AutoCi {
                continue;
            }
            let Some(policy) = effective.policy.as_ref() else {
                continue;
            };
            let repo_matches = policy
                .github_repository
                .as_deref()
                .is_some_and(|repo| repo.eq_ignore_ascii_case(&claims.repository));
            if !repo_matches {
                continue;
            }
            if let Some(filter) = policy.github_ref.as_deref() {
                if !refs::matches(filter, &git_ref) {
                    continue;
                }
            }
            if expected_digest.is_some() && check.local_digest == expected_digest {
                continue;
            }
            let (recent, _) = runs::history(
                &ctx.db,
                Some(check.probe_id),
                Some(&check.container_name),
                Some(1),
                Some(20),
            )
            .await
            .unwrap_or_default();
            if should_skip_ci_container(&check, expected_digest.as_deref(), &recent) {
                continue;
            }
            let (status, not_before) = plan::initial_auto_status(
                effective.requires_approval(),
                effective.window(),
                local_now,
            );
            new_runs.push(NewRun {
                probe_id: check.probe_id,
                container_name: check.container_name,
                project: check.project,
                image: check.image,
                trigger: RunTrigger::Ci,
                status,
                batch_id: None,
                position: 0,
                from_image_id: Some(check.local_image_id),
                from_digest: check.local_digest,
                expected_digest: expected_digest.clone(),
                revert_to: None,
                requested_by: Some(format!("github:{}", claims.repository)),
                github_repository: Some(claims.repository.clone()),
                github_ref: Some(claims.git_ref.clone()),
                commit_sha: Some(claims.sha.clone()),
                not_before,
            });
        }

        if new_runs.is_empty() {
            items.push(ImageHookItemResponse {
                image: item.image.clone(),
                status: "ignored".into(),
                reason: Some(
                    "nenhuma política auto_ci autoriza este repositório/ref para esta imagem"
                        .into(),
                ),
                runs: Vec::new(),
            });
            continue;
        }

        let created = runs::create(&ctx.db, &new_runs).await?;
        total_runs += created.len();
        let item_status = summarize_statuses(&created);
        let mut refs_out = Vec::with_capacity(created.len());
        for row in &created {
            touched_probes.insert(row.probe_id);
            let host_key = HostKey::agent(row.probe_id);
            if row.status == RunStatus::AwaitingApproval.as_str() {
                let name = checker::host_name(ctx, row.probe_id)
                    .await
                    .unwrap_or_else(|| host_key.to_string());
                notify::run_event(ctx, &name, RunMoment::AwaitingApproval, row, &cfg).await;
            }
            refs_out.push(ImageHookRunRef {
                id: row.id,
                host: host_key.to_string(),
                container: row.container_name.clone(),
                status: row.status.clone(),
            });
        }
        items.push(ImageHookItemResponse {
            image: item.image.clone(),
            status: item_status,
            reason: None,
            runs: refs_out,
        });
    }

    for probe_id in touched_probes {
        events::publish_host(ctx, &HostKey::agent(probe_id)).await;
    }
    if total_runs > 0 {
        dispatcher::nudge(ctx);
    }

    let message = if total_runs == 0 {
        "Nenhuma atualização disparada para as imagens informadas".to_string()
    } else if total_runs == 1 {
        "1 atualização enfileirada".to_string()
    } else {
        format!("{total_runs} atualizações enfileiradas")
    };
    Ok(ImageHookResponse { message, items })
}

/// Disparado após `catalog::set_tag` no registry próprio (ADR 030 §2.7).
///
/// Vale para políticas `auto` e `auto_ci` sem `github_repository` definido.
pub async fn internal_tag_moved(ctx: &AppContext, repository: &str, tag: &str, digest: &str) {
    let Ok(cfg) = settings::load(&ctx.db).await else {
        return;
    };
    if cfg.internal_registry_hosts.is_empty() {
        return;
    }
    let Ok(all_policies) = policies::list(&ctx.db).await else {
        return;
    };
    let mut policies_by_probe: HashMap<i64, Vec<_>> = HashMap::new();
    for policy in all_policies {
        policies_by_probe
            .entry(policy.probe_id)
            .or_default()
            .push(policy);
    }

    let gov = RegistryGovernor::from_context(ctx);
    let local_now = Local::now();
    let mut touched_probes = HashSet::new();
    let mut created_any = false;

    for host in &cfg.internal_registry_hosts {
        let Some(parsed) = ImageRef::parse(&format!("{host}/{repository}:{tag}")) else {
            continue;
        };
        let Ok(checks) = runs::checks_by_canonical(&ctx.db, &parsed.canonical()).await else {
            continue;
        };
        let mut to_create = Vec::new();
        for check in checks {
            if !is_ci_eligible_status(&check.status) {
                continue;
            }
            if check.local_digest.as_deref() == Some(digest) {
                continue;
            }
            let host_policies = policies_by_probe
                .get(&check.probe_id)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let labels = gov.container_update_labels(check.probe_id, &check.container_name);
            let effective = plan::effective_policy(
                host_policies,
                &check.container_name,
                check.project.as_deref(),
                &labels,
                cfg.default_mode,
            );
            let allowed = match effective.mode {
                UpdateMode::Auto => true,
                UpdateMode::AutoCi => effective
                    .policy
                    .as_ref()
                    .is_some_and(|policy| policy.github_repository.is_none()),
                UpdateMode::Off | UpdateMode::Notify => false,
            };
            if !allowed {
                continue;
            }
            let (recent, _) = runs::history(
                &ctx.db,
                Some(check.probe_id),
                Some(&check.container_name),
                Some(1),
                Some(20),
            )
            .await
            .unwrap_or_default();
            if plan::has_active_or_same_digest_run(
                &recent,
                check.probe_id,
                &check.container_name,
                digest,
            ) {
                continue;
            }
            let (status, not_before) = plan::initial_auto_status(
                effective.requires_approval(),
                effective.window(),
                local_now,
            );
            to_create.push(NewRun {
                probe_id: check.probe_id,
                container_name: check.container_name,
                project: check.project,
                image: check.image,
                trigger: RunTrigger::Registry,
                status,
                batch_id: None,
                position: 0,
                from_image_id: Some(check.local_image_id),
                from_digest: check.local_digest,
                expected_digest: Some(digest.to_string()),
                revert_to: None,
                requested_by: Some("registry interno".to_string()),
                github_repository: None,
                github_ref: None,
                commit_sha: None,
                not_before,
            });
        }
        if !to_create.is_empty() {
            if let Ok(created) = runs::create(&ctx.db, &to_create).await {
                created_any = true;
                for row in &created {
                    touched_probes.insert(row.probe_id);
                    if row.status == RunStatus::AwaitingApproval.as_str() {
                        let host_key = HostKey::agent(row.probe_id);
                        let name = checker::host_name(ctx, row.probe_id)
                            .await
                            .unwrap_or_else(|| host_key.to_string());
                        notify::run_event(ctx, &name, RunMoment::AwaitingApproval, row, &cfg).await;
                    }
                }
            }
        }
    }

    for probe_id in touched_probes {
        events::publish_host(ctx, &HostKey::agent(probe_id)).await;
    }
    if created_any {
        dispatcher::nudge(ctx);
    }
}

fn is_ci_eligible_status(raw: &str) -> bool {
    !matches!(
        CheckStatus::parse(raw).ok(),
        Some(
            CheckStatus::Protected
                | CheckStatus::ManagedByDeploy
                | CheckStatus::Excluded
                | CheckStatus::Pinned
                | CheckStatus::LocalOnly
        )
    )
}

fn should_skip_ci_container(
    check: &image_update_checks::Model,
    expected_digest: Option<&str>,
    recent_runs: &[image_update_runs::Model],
) -> bool {
    if let Some(digest) = expected_digest {
        if check.local_digest.as_deref() == Some(digest) {
            return true;
        }
        return plan::has_active_or_same_digest_run(
            recent_runs,
            check.probe_id,
            &check.container_name,
            digest,
        );
    }
    recent_runs.iter().any(|run| {
        run.probe_id == check.probe_id
            && run.container_name == check.container_name
            && RunStatus::parse(&run.status).is_ok_and(RunStatus::is_live)
    })
}

fn summarize_statuses(runs: &[image_update_runs::Model]) -> String {
    if runs.iter().any(|r| r.status == RunStatus::Queued.as_str()) {
        return RunStatus::Queued.as_str().to_string();
    }
    if runs
        .iter()
        .any(|r| r.status == RunStatus::Scheduled.as_str())
    {
        return RunStatus::Scheduled.as_str().to_string();
    }
    RunStatus::AwaitingApproval.as_str().to_string()
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use netmonitor_core::models::image_update_policies;

    use super::*;
    use crate::image_updates::{ModeSource, PolicyScope};

    fn ts() -> sea_orm::prelude::DateTimeWithTimeZone {
        Utc.with_ymd_and_hms(2026, 12, 7, 12, 0, 0)
            .single()
            .expect("ts")
            .into()
    }

    fn sample_check(
        local_digest: Option<&str>,
        remote_digest: Option<&str>,
    ) -> image_update_checks::Model {
        let now = ts();
        image_update_checks::Model {
            id: 1,
            probe_id: 12,
            container_name: "api".into(),
            container_id: "cid-api".into(),
            project: Some("portal".into()),
            service: Some("api".into()),
            image: "ghcr.io/acme/portal:latest".into(),
            image_canonical: "ghcr.io/acme/portal:latest".into(),
            registry: "ghcr.io".into(),
            local_image_id: "sha256:old".into(),
            local_digest: local_digest.map(ToString::to_string),
            remote_digest: remote_digest.map(ToString::to_string),
            status: CheckStatus::UpdateAvailable.as_str().into(),
            error: None,
            remote_changed_at: None,
            notified_digest: None,
            checked_at: Some(now),
            created_at: now,
            updated_at: now,
        }
    }

    fn sample_run(
        status: RunStatus,
        expected_digest: Option<&str>,
        to_digest: Option<&str>,
    ) -> image_update_runs::Model {
        let now = ts();
        image_update_runs::Model {
            id: 10,
            probe_id: 12,
            container_name: "api".into(),
            project: Some("portal".into()),
            image: "ghcr.io/acme/portal:latest".into(),
            trigger: RunTrigger::Ci.as_str().into(),
            status: status.as_str().into(),
            batch_id: None,
            position: 0,
            from_image_id: None,
            to_image_id: None,
            from_digest: None,
            to_digest: to_digest.map(ToString::to_string),
            expected_digest: expected_digest.map(ToString::to_string),
            revert_to: None,
            requested_by: None,
            github_repository: None,
            github_ref: None,
            commit_sha: None,
            operation_id: None,
            not_before: None,
            approved_by: None,
            error: None,
            log: None,
            started_at: None,
            finished_at: None,
            created_at: now,
            updated_at: now,
        }
    }

    #[test]
    fn label_soberana_notify_no_governor_bloqueia_auto_e_auto_ci() {
        let now = ts();
        let gov = RegistryGovernor::default();
        gov.set_host_update_labels(12, HashMap::from([("api".into(), "notify".into())]));
        let labels = gov.container_update_labels(12, "api");

        let auto_policy = image_update_policies::Model {
            id: 1,
            probe_id: 12,
            scope: PolicyScope::Project.as_str().into(),
            target: "portal".into(),
            mode: UpdateMode::Auto.as_str().into(),
            github_repository: None,
            github_ref: None,
            credential_id: None,
            window_start: None,
            window_end: None,
            requires_approval: false,
            created_by: None,
            created_at: now,
            updated_at: now,
        };
        let eff_auto = plan::effective_policy(
            &[auto_policy],
            "api",
            Some("portal"),
            &labels,
            UpdateMode::Auto,
        );
        assert_eq!(eff_auto.mode, UpdateMode::Notify);
        assert_eq!(eff_auto.source, ModeSource::Label);
        let digest_new = format!("sha256:{}", "b".repeat(64));
        let chk = sample_check(Some("sha256:old"), Some(&digest_new));
        assert!(!plan::should_auto(&chk, &eff_auto, &[]));

        let ci_policy = image_update_policies::Model {
            id: 2,
            probe_id: 12,
            scope: PolicyScope::Host.as_str().into(),
            target: String::new(),
            mode: UpdateMode::AutoCi.as_str().into(),
            github_repository: Some("acme/portal".into()),
            github_ref: Some("main".into()),
            credential_id: None,
            window_start: None,
            window_end: None,
            requires_approval: false,
            created_by: None,
            created_at: now,
            updated_at: now,
        };
        let eff_ci = plan::effective_policy(
            &[ci_policy],
            "api",
            Some("portal"),
            &labels,
            UpdateMode::Off,
        );
        assert_eq!(eff_ci.mode, UpdateMode::Notify);
        assert_eq!(eff_ci.source, ModeSource::Label);
    }

    #[test]
    fn dedupe_do_ci_pula_digest_local_igual_e_runs_ativos_ou_repetidos() {
        let d_old = format!("sha256:{}", "a".repeat(64));
        let d_new = format!("sha256:{}", "b".repeat(64));
        let d_newer = format!("sha256:{}", "c".repeat(64));
        let chk = sample_check(Some(&d_old), Some(&d_new));

        // Container já está no digest informado pelo CI -> pula.
        assert!(should_skip_ci_container(&chk, Some(&d_old), &[]));

        // Digest novo sem runs anteriores -> permite.
        assert!(!should_skip_ci_container(&chk, Some(&d_new), &[]));

        // Retry do curl enquanto run anterior está na fila -> pula (com ou sem digest).
        let queued = sample_run(RunStatus::Queued, Some(&d_new), None);
        assert!(should_skip_ci_container(
            &chk,
            Some(&d_new),
            std::slice::from_ref(&queued)
        ));
        assert!(should_skip_ci_container(
            &chk,
            None,
            std::slice::from_ref(&queued)
        ));

        // Run já concluído para o mesmo digest -> pula; digest mais novo -> permite.
        let done = sample_run(RunStatus::Succeeded, Some(&d_new), Some(&d_new));
        assert!(should_skip_ci_container(
            &chk,
            Some(&d_new),
            std::slice::from_ref(&done)
        ));
        assert!(!should_skip_ci_container(
            &chk,
            Some(&d_newer),
            std::slice::from_ref(&done)
        ));
    }
}
