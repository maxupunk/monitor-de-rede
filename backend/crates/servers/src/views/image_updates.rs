//! Serialização das atualizações de imagem para a tela e para o SSE
//! `docker:updates` (ADR 030).
//!
//! Nenhuma credencial ou segredo passa por aqui.

use std::collections::HashMap;

use chrono::{DateTime, Duration, Utc};
use loco_rs::app::AppContext;
use serde::Serialize;
use ts_rs::TS;

use agent_protocol::policy::Permission;
use netmonitor_core::{
    agents::{hub::AgentHub, identity, HostKey},
    models::{image_update_checks, image_update_policies, image_update_runs, probes},
    shared::errors::{AppError, AppResult},
};

use crate::image_updates::{
    governor::RegistryGovernor,
    policies, runs,
    settings::{self, ImageUpdateSettings},
    CheckStatus, ModeSource, PolicyScope, UpdateMode,
};

fn timestamp(value: &sea_orm::prelude::DateTimeWithTimeZone) -> String {
    value.to_rfc3339()
}

fn optional_timestamp(value: Option<&sea_orm::prelude::DateTimeWithTimeZone>) -> Option<String> {
    value.map(timestamp)
}

/// Contadores por host.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct ImageUpdatesCounts {
    pub update_available: u32,
    pub up_to_date: u32,
    pub attention: u32,
}

impl ImageUpdatesCounts {
    #[must_use]
    pub fn of(checks: &[image_update_checks::Model]) -> Self {
        let mut counts = Self::default();
        for row in checks {
            match CheckStatus::parse(&row.status) {
                Ok(CheckStatus::UpdateAvailable) => counts.update_available += 1,
                Ok(CheckStatus::UpToDate) => counts.up_to_date += 1,
                Ok(status) if status.is_attention() => counts.attention += 1,
                _ => {}
            }
        }
        counts
    }
}

/// Estado de um container verificado.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct ImageUpdateContainerView {
    pub name: String,
    pub container_id: String,
    pub project: Option<String>,
    pub service: Option<String>,
    pub image: String,
    pub registry: String,
    pub status: String,
    pub local_digest: Option<String>,
    pub remote_digest: Option<String>,
    pub remote_changed_at: Option<String>,
    pub error: Option<String>,
    pub mode: String,
    pub mode_source: String,
    pub actionable: bool,
    pub blocked_reason: Option<String>,
    pub previous_image_id: Option<String>,
}

/// Execução de atualização (ativa ou histórica).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct ImageUpdateRunView {
    #[ts(type = "number")]
    pub id: i64,
    pub host_key: String,
    pub container_name: String,
    pub project: Option<String>,
    pub image: String,
    pub trigger: String,
    pub status: String,
    pub batch_id: Option<String>,
    pub position: i32,
    pub from_digest: Option<String>,
    pub to_digest: Option<String>,
    pub operation_id: Option<String>,
    pub requested_by: Option<String>,
    pub github_repository: Option<String>,
    pub github_ref: Option<String>,
    pub commit_sha: Option<String>,
    pub not_before: Option<String>,
    pub error: Option<String>,
    pub log: Option<String>,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub created_at: String,
}

impl From<&image_update_runs::Model> for ImageUpdateRunView {
    fn from(row: &image_update_runs::Model) -> Self {
        Self {
            id: row.id,
            host_key: HostKey::agent(row.probe_id).to_string(),
            container_name: row.container_name.clone(),
            project: row.project.clone(),
            image: row.image.clone(),
            trigger: row.trigger.clone(),
            status: row.status.clone(),
            batch_id: row.batch_id.clone(),
            position: row.position,
            from_digest: row.from_digest.clone(),
            to_digest: row.to_digest.clone(),
            operation_id: row.operation_id.clone(),
            requested_by: row.requested_by.clone(),
            github_repository: row.github_repository.clone(),
            github_ref: row.github_ref.clone(),
            commit_sha: row.commit_sha.clone(),
            not_before: optional_timestamp(row.not_before.as_ref()),
            error: row.error.clone(),
            log: row.log.clone(),
            started_at: optional_timestamp(row.started_at.as_ref()),
            finished_at: optional_timestamp(row.finished_at.as_ref()),
            created_at: timestamp(&row.created_at),
        }
    }
}

/// Snapshot por servidor Docker — também o payload do SSE `docker:updates`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct ImageUpdatesHostView {
    pub host_key: String,
    pub host_name: String,
    pub online: bool,
    pub can_update: bool,
    pub checked_at: Option<String>,
    pub next_check_at: Option<String>,
    pub checking: bool,
    pub counts: ImageUpdatesCounts,
    pub containers: Vec<ImageUpdateContainerView>,
    pub active_runs: Vec<ImageUpdateRunView>,
}

/// `GET /api/docker/updates`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct ImageUpdatesOverviewView {
    pub hosts: Vec<ImageUpdatesHostView>,
    pub settings: ImageUpdateSettings,
}

/// `POST /api/docker/{host}/updates/apply`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct ApplyImageUpdatesResult {
    pub batch_id: Option<String>,
    pub runs: Vec<ImageUpdateRunView>,
}

/// `GET /api/docker/updates/runs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct ImageUpdateHistoryView {
    pub items: Vec<ImageUpdateRunView>,
    #[ts(type = "number")]
    pub total: u64,
}

/// Política de atualização cadastrada.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct ImageUpdatePolicyView {
    #[ts(type = "number")]
    pub id: i64,
    #[ts(type = "number")]
    pub agent_id: i64,
    pub scope: String,
    pub target: String,
    pub mode: String,
    pub github_repository: Option<String>,
    pub github_ref: Option<String>,
    #[ts(type = "number | null")]
    pub credential_id: Option<i64>,
    pub window_start: Option<String>,
    pub window_end: Option<String>,
    pub requires_approval: bool,
    pub created_by: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

impl From<&image_update_policies::Model> for ImageUpdatePolicyView {
    fn from(row: &image_update_policies::Model) -> Self {
        Self {
            id: row.id,
            agent_id: row.probe_id,
            scope: row.scope.clone(),
            target: row.target.clone(),
            mode: row.mode.clone(),
            github_repository: row.github_repository.clone(),
            github_ref: row.github_ref.clone(),
            credential_id: row.credential_id,
            window_start: row.window_start.clone(),
            window_end: row.window_end.clone(),
            requires_approval: row.requires_approval,
            created_by: row.created_by.clone(),
            created_at: timestamp(&row.created_at),
            updated_at: timestamp(&row.updated_at),
        }
    }
}

/// `GET /api/docker/updates/workflow`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct ImageUpdateWorkflowView {
    pub snippet: String,
}

/// Referência de run devolvida no log do Actions pelo hook do CI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct ImageHookRunRef {
    #[ts(type = "number")]
    pub id: i64,
    pub host: String,
    pub container: String,
    pub status: String,
}

/// Resultado por imagem do hook OIDC do CI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct ImageHookItemResponse {
    pub image: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub runs: Vec<ImageHookRunRef>,
}

/// `POST /api/deploy-hooks/github/images`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct ImageHookResponse {
    pub message: String,
    pub items: Vec<ImageHookItemResponse>,
}

/// Gera o snippet de job do GitHub Actions para atualizar containers via OIDC
/// (`/api/deploy-hooks/github/images`).
#[must_use]
pub fn workflow_snippet(origin: Option<&str>, image: Option<&str>) -> String {
    let url = origin
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or("https://central.exemplo.com", |s| s.trim_end_matches('/'));
    let image = image
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("ghcr.io/${{ github.repository }}:latest");
    format!(
        "  netmonitor-update:\n\
         \x20   needs: build\n\
         \x20   runs-on: ubuntu-latest\n\
         \x20   if: github.event_name == 'push' || github.event_name == 'workflow_dispatch'\n\
         \x20   permissions:\n\
         \x20     id-token: write\n\
         \x20     contents: read\n\
         \x20   steps:\n\
         \x20     - name: Atualizar containers no NetMonitor\n\
         \x20       env:\n\
         \x20         NETMONITOR_URL: ${{{{ vars.NETMONITOR_URL || '{url}' }}}}\n\
         \x20         IMAGE: {image}\n\
         \x20         DIGEST: ${{{{ needs.build.outputs.digest }}}}\n\
         \x20       run: |\n\
         \x20         set -euo pipefail\n\
         \x20         TOKEN=$(curl -fsS -H \"Authorization: bearer $ACTIONS_ID_TOKEN_REQUEST_TOKEN\" \\\n\
         \x20           \"$ACTIONS_ID_TOKEN_REQUEST_URL&audience=netmonitor-deploy\" | jq -r .value)\n\
         \x20         BODY=$(jq -n --arg image \"$IMAGE\" --arg digest \"${{DIGEST:-}}\" \\\n\
         \x20           '{{images: [{{image: $image}} + (if $digest == \"\" then {{}} else {{digest: $digest}} end)]}}')\n\
         \x20         curl -fsS --retry 3 -X POST \"$NETMONITOR_URL/api/deploy-hooks/github/images\" \\\n\
         \x20           -H \"Authorization: Bearer $TOKEN\" -H 'Content-Type: application/json' -d \"$BODY\""
    )
}

// ── Hidratação do snapshot de host ────────────────────────────────────────

fn resolve_policy_mode(
    host_policies: &[image_update_policies::Model],
    container_name: &str,
    project: Option<&str>,
    default_mode: UpdateMode,
) -> (UpdateMode, ModeSource) {
    if let Some(policy) = host_policies
        .iter()
        .find(|p| p.scope == PolicyScope::Container.as_str() && p.target == container_name)
    {
        return (
            UpdateMode::parse(&policy.mode).unwrap_or(default_mode),
            ModeSource::Container,
        );
    }
    if let Some(project) = project {
        if let Some(policy) = host_policies
            .iter()
            .find(|p| p.scope == PolicyScope::Project.as_str() && p.target == project)
        {
            return (
                UpdateMode::parse(&policy.mode).unwrap_or(default_mode),
                ModeSource::Project,
            );
        }
    }
    if let Some(policy) = host_policies
        .iter()
        .find(|p| p.scope == PolicyScope::Host.as_str())
    {
        return (
            UpdateMode::parse(&policy.mode).unwrap_or(default_mode),
            ModeSource::Host,
        );
    }
    (default_mode, ModeSource::Default)
}

fn actionability(
    status: CheckStatus,
    online: bool,
    can_update: bool,
    error: Option<&str>,
) -> (bool, Option<String>) {
    match status {
        CheckStatus::Protected => (
            false,
            Some("Container protegido (com.netmonitor.protected)".into()),
        ),
        CheckStatus::ManagedByDeploy => (false, Some("Gerenciado pelo Deploy contínuo".into())),
        CheckStatus::Pinned => (false, Some("Imagem fixada por digest (@sha256)".into())),
        CheckStatus::LocalOnly => (false, Some("Imagem local sem registry de origem".into())),
        CheckStatus::Excluded => (
            false,
            Some("Excluído por política ou label com.netmonitor.update=disabled".into()),
        ),
        // Offline e permissão só bloqueiam o que haveria para aplicar: numa
        // imagem já atualizada não há o que bloquear.
        status if status.is_actionable() && !online => (false, Some("Servidor offline".into())),
        status if status.is_actionable() && !can_update => (
            false,
            Some("O agente não tem a permissão update em AGENT_ALLOW".into()),
        ),
        status if status.is_actionable() => (true, None),
        _ => (false, error.map(ToString::to_string)),
    }
}

/// Monta o [`ImageUpdatesHostView`] a partir dos dados já carregados.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn build_host_view(
    probe: &probes::Model,
    online: bool,
    can_update: bool,
    checking: bool,
    checks: &[image_update_checks::Model],
    host_policies: &[image_update_policies::Model],
    active_runs: &[image_update_runs::Model],
    previous_images: &HashMap<(i64, String), String>,
    cfg: &ImageUpdateSettings,
) -> ImageUpdatesHostView {
    let checked_at_dt: Option<DateTime<Utc>> = checks
        .iter()
        .filter_map(|row| row.checked_at.map(|dt| dt.with_timezone(&Utc)))
        .max();
    let next_check_at = checked_at_dt
        .filter(|_| cfg.enabled)
        .map(|dt| (dt + Duration::hours(i64::from(cfg.interval_hours))).to_rfc3339());

    let containers = checks
        .iter()
        .map(|row| {
            let status = CheckStatus::parse(&row.status).unwrap_or(CheckStatus::Pending);
            let (mut mode, mut mode_source) = resolve_policy_mode(
                host_policies,
                &row.container_name,
                row.project.as_deref(),
                cfg.default_mode,
            );
            if status == CheckStatus::Excluded && mode != UpdateMode::Off {
                mode = UpdateMode::Off;
                mode_source = ModeSource::Label;
            }
            let (actionable, blocked_reason) =
                actionability(status, online, can_update, row.error.as_deref());
            let previous_image_id = previous_images
                .get(&(probe.id, row.container_name.clone()))
                .cloned();
            ImageUpdateContainerView {
                name: row.container_name.clone(),
                container_id: row.container_id.clone(),
                project: row.project.clone(),
                service: row.service.clone(),
                image: row.image.clone(),
                registry: row.registry.clone(),
                status: row.status.clone(),
                local_digest: row.local_digest.clone(),
                remote_digest: row.remote_digest.clone(),
                remote_changed_at: optional_timestamp(row.remote_changed_at.as_ref()),
                error: row.error.clone(),
                mode: mode.as_str().to_string(),
                mode_source: mode_source.as_str().to_string(),
                actionable,
                blocked_reason,
                previous_image_id,
            }
        })
        .collect();

    ImageUpdatesHostView {
        host_key: HostKey::agent(probe.id).to_string(),
        host_name: probe.name.clone(),
        online,
        can_update,
        checked_at: checked_at_dt.map(|dt| dt.to_rfc3339()),
        next_check_at,
        checking,
        counts: ImageUpdatesCounts::of(checks),
        containers,
        active_runs: active_runs.iter().map(ImageUpdateRunView::from).collect(),
    }
}

/// Hidrata um único servidor (`GET /api/docker/{host}/updates` e SSE
/// `docker:updates`).
///
/// # Errors
///
/// `404` se o agente não existir; banco.
pub async fn hydrate_host(
    ctx: &AppContext,
    probe_id: i64,
    checking: bool,
) -> AppResult<ImageUpdatesHostView> {
    let probe = identity::list(&ctx.db)
        .await?
        .into_iter()
        .find(|p| p.id == probe_id && p.status != probes::STATUS_REVOKED)
        .ok_or_else(|| AppError::not_found("Servidor (agente) não encontrado"))?;
    let hub = AgentHub::from_context(ctx).ok();
    let session = hub.as_ref().and_then(|hub| hub.get(probe.id));
    let online = session.is_some();
    let can_update = session
        .as_ref()
        .is_some_and(|session| session.allows(Permission::Update));
    let cfg = settings::load(&ctx.db).await?;
    let checks = runs::checks_for_probe(&ctx.db, probe.id).await?;
    let host_policies = policies::list_for_probe(&ctx.db, probe.id).await?;
    let active_runs = runs::active_for_probes(&ctx.db, &[probe.id]).await?;
    let previous = runs::latest_previous_images(&ctx.db, &[probe.id]).await?;
    Ok(build_host_view(
        &probe,
        online,
        can_update,
        checking,
        &checks,
        &host_policies,
        &active_runs,
        &previous,
        &cfg,
    ))
}

/// Hidrata todos os agentes ativos + configurações (`GET /api/docker/updates`).
///
/// # Errors
///
/// Banco.
pub async fn hydrate_overview(ctx: &AppContext) -> AppResult<ImageUpdatesOverviewView> {
    let agents: Vec<probes::Model> = identity::list(&ctx.db)
        .await?
        .into_iter()
        .filter(|p| p.status != probes::STATUS_REVOKED)
        .collect();
    let ids: Vec<i64> = agents.iter().map(|p| p.id).collect();
    let cfg = settings::load(&ctx.db).await?;
    let all_checks = runs::checks_for_probes(&ctx.db, &ids).await?;
    let all_policies = policies::list(&ctx.db).await?;
    let all_active = runs::active_for_probes(&ctx.db, &ids).await?;
    let previous = runs::latest_previous_images(&ctx.db, &ids).await?;
    let hub = AgentHub::from_context(ctx).ok();
    let governor = RegistryGovernor::from_context(ctx);

    let hosts = agents
        .iter()
        .map(|probe| {
            let session = hub.as_ref().and_then(|hub| hub.get(probe.id));
            let online = session.is_some();
            let can_update = session
                .as_ref()
                .is_some_and(|session| session.allows(Permission::Update));
            let checks: Vec<_> = all_checks
                .iter()
                .filter(|c| c.probe_id == probe.id)
                .cloned()
                .collect();
            let host_policies: Vec<_> = all_policies
                .iter()
                .filter(|p| p.probe_id == probe.id)
                .cloned()
                .collect();
            let active_runs: Vec<_> = all_active
                .iter()
                .filter(|r| r.probe_id == probe.id)
                .cloned()
                .collect();
            build_host_view(
                probe,
                online,
                can_update,
                governor.is_checking(probe.id),
                &checks,
                &host_policies,
                &active_runs,
                &previous,
                &cfg,
            )
        })
        .collect();

    Ok(ImageUpdatesOverviewView {
        hosts,
        settings: cfg,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn so_a_atualizacao_disponivel_e_acionavel() {
        assert_eq!(
            actionability(CheckStatus::UpdateAvailable, true, true, None),
            (true, None)
        );
        // Já atualizada: nem botão, nem bloqueio a explicar.
        for (online, can_update) in [(true, true), (false, true), (true, false)] {
            assert_eq!(
                actionability(CheckStatus::UpToDate, online, can_update, None),
                (false, None)
            );
        }
        assert_eq!(
            actionability(CheckStatus::UpdateAvailable, false, true, None).1,
            Some("Servidor offline".into())
        );
        assert!(!actionability(CheckStatus::UpdateAvailable, true, false, None).0);
    }

    #[test]
    fn snippet_do_workflow_contem_oidc_e_rota_de_imagens() {
        let snippet = workflow_snippet(
            Some("https://net.exemplo.com/"),
            Some("ghcr.io/acme/api:latest"),
        );
        assert!(snippet.contains("https://net.exemplo.com"));
        assert!(snippet.contains("IMAGE: ghcr.io/acme/api:latest"));
        assert!(snippet.contains("/api/deploy-hooks/github/images"));
        assert!(snippet.contains("audience=netmonitor-deploy"));
        assert!(snippet.contains("id-token: write"));
    }
}
