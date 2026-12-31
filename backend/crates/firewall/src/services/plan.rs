//! Planejamento e simulação (*dry-run*) de alterações de firewall (F2 — ADR 036).
//!
//! O operador (`Role::Operator`) pode simular mudanças livremente (`simulation_only = true`),
//! mas somente o administrador (`Role::Admin`) recebe `can_apply = true`.

use chrono::{DateTime, Utc};
use loco_rs::app::AppContext;
use netmonitor_core::{
    devices::access::DeviceSshMode, models::_entities::firewall_targets, shared::errors::AppResult,
};

use crate::{
    driver::{
        registry::driver_for, CompileContext, DiagnosticSeverity, ObservedState, RenderedArtifact,
        TargetEnvironmentMeta,
    },
    model::{CanonicalRuleset, CoexistenceMode, ManagementGuard},
    services::{
        revisions,
        targets::{self, parse_coexistence_mode},
        transport::{build_target_handle, parse_driver_kind},
    },
    views::{PlanChangesInput, PlanChangesResponse, PlanDryRunView},
};

/// Monta o [`CompileContext`] determinístico a partir do alvo e do estado anterior.
#[must_use]
pub fn build_compile_context(
    target: &firewall_targets::Model,
    previous_rendered: Option<String>,
    observed: Option<ObservedState>,
    extra_management_cidrs: Vec<String>,
    now: DateTime<Utc>,
) -> CompileContext {
    let guard: ManagementGuard =
        serde_json::from_value(target.management_guard_json.clone()).unwrap_or_default();
    let mut management_endpoints = guard.preserve_management_cidrs;
    for cidr in extra_management_cidrs {
        if !management_endpoints.contains(&cidr) {
            management_endpoints.push(cidr);
        }
    }

    let mut target_meta = TargetEnvironmentMeta {
        target_id: target.id,
        target_name: target.name.clone(),
        management_endpoints,
        ipv6_enabled: true,
        ..Default::default()
    };

    if let Some(obs) = &observed {
        target_meta.active_managers = obs
            .unmanaged_detected
            .iter()
            .filter(|u| u.active)
            .map(|u| u.manager.clone())
            .collect();
        target_meta.docker_detected = target_meta
            .active_managers
            .iter()
            .any(|m| m.eq_ignore_ascii_case("docker"));
    }

    let coexistence_mode: CoexistenceMode = parse_coexistence_mode(&target.coexistence_mode);

    CompileContext {
        now,
        target_meta,
        observed,
        previous_rendered,
        coexistence_mode,
        resolved_geoip: std::collections::BTreeMap::new(),
    }
}

/// Extrai o primeiro artefato renderizado de uma revisão anterior (para cálculo de diff).
#[must_use]
pub fn extract_primary_rendered(rendered_json: Option<&serde_json::Value>) -> Option<String> {
    rendered_json
        .and_then(|v| serde_json::from_value::<Vec<RenderedArtifact>>(v.clone()).ok())
        .and_then(|list| list.into_iter().next().map(|a| a.content))
}

/// Resolve qual [`CanonicalRuleset`] será usado em `plan` ou `apply`.
///
/// Ordem de precedência: `canonical` inline → `revision_id` explícita →
/// revisão desejada/aplicada atual do alvo (ou canônico padrão).
///
/// # Errors
///
/// `NotFound` se `revision_id` não pertencer ao alvo; propaga erro de banco.
pub async fn resolve_desired_canonical(
    ctx: &AppContext,
    target: &firewall_targets::Model,
    canonical: Option<CanonicalRuleset>,
    revision_id: Option<i64>,
) -> AppResult<CanonicalRuleset> {
    if let Some(ruleset) = canonical {
        return Ok(ruleset);
    }
    if let Some(rev_id) = revision_id {
        let rev = revisions::get_detail(&ctx.db, target.id, rev_id).await?;
        return Ok(rev.canonical);
    }
    let (_, effective) = revisions::load_effective_canonical(&ctx.db, target).await?;
    Ok(effective)
}

/// Compila o ruleset desejado no driver do alvo e, quando não pulado, executa
/// `dry_run` remoto (somente leitura) para validação nativa e artefatos extras.
///
/// # Errors
///
/// `NotFound` se o alvo não existir; propaga falhas de compilação ou transporte.
pub async fn plan_changes(
    ctx: &AppContext,
    target_id: i64,
    input: PlanChangesInput,
    is_admin: bool,
    now: DateTime<Utc>,
) -> AppResult<PlanChangesResponse> {
    let target = targets::find_target(&ctx.db, target_id).await?;
    let driver_kind = parse_driver_kind(&target.driver_kind)?;
    let driver = driver_for(driver_kind);

    let desired =
        resolve_desired_canonical(ctx, &target, input.canonical, input.revision_id).await?;
    let previous_rendered = revisions::load_applied_revision(&ctx.db, &target)
        .await?
        .and_then(|(rev, _)| extract_primary_rendered(rev.rendered_artifacts_json.as_ref()));

    let compile_ctx = build_compile_context(&target, previous_rendered, None, Vec::new(), now);
    let mut plan = driver.compile(&desired, &compile_ctx)?;
    if plan.base_state_hash.is_empty() {
        plan.base_state_hash = target.observed_state_hash.clone().unwrap_or_default();
    }

    let dry_run = if input.skip_remote_dry_run {
        let errors: Vec<String> = plan.blockers.iter().map(|d| d.message.clone()).collect();
        PlanDryRunView {
            ok: errors.is_empty(),
            native_validated: false,
            output: None,
            errors,
            diagnostics: Vec::new(),
        }
    } else {
        let handle = build_target_handle(ctx, &target, DeviceSshMode::Interactive)?;
        let result = driver.dry_run(&handle, &plan).await?;
        for diag in &result.diagnostics {
            if diag.severity == DiagnosticSeverity::Blocker {
                plan.blockers.push(diag.clone());
            } else {
                plan.warnings.push(diag.clone());
            }
        }
        plan.rendered_artifacts
            .extend(result.extra_artifacts.clone());
        PlanDryRunView::from(result)
    };

    let simulation_only = !is_admin || input.simulation_only;
    let can_apply = is_admin && !simulation_only && !plan.has_blockers() && dry_run.ok;

    Ok(PlanChangesResponse {
        plan,
        dry_run,
        simulation_only,
        can_apply,
    })
}
