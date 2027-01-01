//! Planejamento e simulação (*dry-run*) de alterações de firewall (F2 — ADR 036).
//!
//! O operador (`Role::Operator`) pode simular mudanças livremente (`simulation_only = true`),
//! mas somente o administrador (`Role::Admin`) recebe `can_apply = true`.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::{Arc, RwLock},
};

use chrono::{DateTime, Utc};
use loco_rs::app::AppContext;
use netmonitor_core::{
    devices::access::DeviceSshMode, memory::IdKeyedMemory, models::_entities::firewall_targets,
    shared::errors::AppResult,
};

use crate::{
    driver::{
        registry::driver_for, ApplyPlan, CompileContext, DiagnosticSeverity, DriverDiagnostic,
        FirewallDriver, ObservedState, RenderedArtifact, ResolvedCountryPrefixes,
        TargetEnvironmentMeta, TargetHandle,
    },
    memory::FirewallMemory,
    model::{
        AddressEntry, AddressMatch, AddressMatchKind, CanonicalRuleset, CoexistenceMode,
        ManagementGuard, NatKind,
    },
    services::{
        revisions,
        targets::{self, parse_coexistence_mode},
        transport::{build_target_handle, parse_driver_kind},
    },
    traffic::FirewallTrafficService,
    views::{PlanChangesInput, PlanChangesResponse, PlanDryRunView},
};

/// Cache leve em memória (escopo de `AppContext`, sem `static`) do último
/// `(ObservedState, TargetEnvironmentMeta)` observado por alvo.
///
/// Garante que simulações offline (`skip_remote_dry_run = true`) preservem o
/// contexto real de ambiente (Docker, WireGuard, `existing_managed` do OpenWrt,
/// regras manuais do MikroTik) mesmo sem nova chamada remota.
#[derive(Clone, Default)]
struct ObservedSnapshotCache {
    inner: Arc<RwLock<HashMap<i64, (ObservedState, TargetEnvironmentMeta)>>>,
}

impl ObservedSnapshotCache {
    fn from_context(ctx: &AppContext) -> Self {
        if let Some(existing) = ctx.shared_store.get::<Self>() {
            return existing;
        }
        let created = Self::default();
        FirewallMemory::from_context(ctx).attach(Arc::new(created.clone()));
        ctx.shared_store.insert(created.clone());
        created
    }
}

impl IdKeyedMemory for ObservedSnapshotCache {
    fn name(&self) -> &'static str {
        "firewall_observed_cache"
    }

    fn reset(&self) {
        if let Ok(mut guard) = self.inner.write() {
            guard.clear();
        };
    }
}

/// Armazena em cache o último snapshot observado para um alvo.
pub fn cache_observed_snapshot(
    ctx: &AppContext,
    target_id: i64,
    observed: ObservedState,
    environment: TargetEnvironmentMeta,
) {
    let cache = ObservedSnapshotCache::from_context(ctx);
    if let Ok(mut guard) = cache.inner.write() {
        guard.insert(target_id, (observed, environment));
    };
}

/// Recupera o último snapshot observado em cache para um alvo, se houver.
#[must_use]
pub fn get_cached_observed_snapshot(
    ctx: &AppContext,
    target_id: i64,
) -> Option<(ObservedState, TargetEnvironmentMeta)> {
    let cache = ObservedSnapshotCache::from_context(ctx);
    cache
        .inner
        .read()
        .ok()
        .and_then(|guard| guard.get(&target_id).cloned())
}

/// Remove o snapshot em cache ao excluir um alvo.
pub fn forget_observed_snapshot(ctx: &AppContext, target_id: i64) {
    let cache = ObservedSnapshotCache::from_context(ctx);
    if let Ok(mut guard) = cache.inner.write() {
        guard.remove(&target_id);
    };
}

/// Coleta `(ObservedState, TargetEnvironmentMeta, is_live)` via `driver.inspect`
/// (atualizando o cache) ou faz fallback para o último snapshot em cache quando
/// `handle` é `None` ou a coleta falhar em simulação.
pub async fn collect_observed_and_meta_with_source(
    ctx: &AppContext,
    target: &firewall_targets::Model,
    driver: &dyn FirewallDriver,
    handle: Option<&TargetHandle>,
) -> (Option<ObservedState>, Option<TargetEnvironmentMeta>, bool) {
    if let Some(h) = handle {
        if let Ok(raw) = driver.inspect(h).await {
            if let Ok(observed) = driver.parse_observed(&raw) {
                cache_observed_snapshot(ctx, target.id, observed.clone(), raw.environment.clone());
                return (Some(observed), Some(raw.environment), true);
            }
        }
    }
    match get_cached_observed_snapshot(ctx, target.id) {
        Some((obs, env)) => (Some(obs), Some(env), false),
        None => (None, None, false),
    }
}

/// Coleta `(ObservedState, TargetEnvironmentMeta)` vivo via `driver.inspect`
/// (atualizando o cache) ou faz fallback para o último snapshot em cache quando
/// `allow_remote == false` ou a coleta falhar em simulação.
pub async fn collect_observed_and_meta(
    ctx: &AppContext,
    target: &firewall_targets::Model,
    driver: &dyn FirewallDriver,
    handle: Option<&TargetHandle>,
) -> (Option<ObservedState>, Option<TargetEnvironmentMeta>) {
    let (obs, env, _) = collect_observed_and_meta_with_source(ctx, target, driver, handle).await;
    (obs, env)
}

/// Coleta códigos ISO-2 de país referenciados nas regras, grupos e NAT do ruleset.
#[must_use]
pub fn collect_referenced_countries(desired: &CanonicalRuleset) -> BTreeSet<String> {
    fn push_entries(out: &mut BTreeSet<String>, entries: &[AddressEntry]) {
        for entry in entries {
            if let AddressEntry::Country { code } = entry {
                let normalized = code.trim().to_ascii_uppercase();
                if normalized.len() == 2 {
                    out.insert(normalized);
                }
            }
        }
    }
    fn push_match(out: &mut BTreeSet<String>, m: &AddressMatch) {
        if let AddressMatchKind::Inline { entries } = &m.match_kind {
            push_entries(out, entries);
        }
    }

    let mut out = BTreeSet::new();
    for group in &desired.address_groups {
        push_entries(&mut out, &group.entries);
    }
    for rule in &desired.rules {
        push_match(&mut out, &rule.src);
        push_match(&mut out, &rule.dest);
    }
    for nat in &desired.nat_rules {
        match &nat.nat {
            NatKind::PortForward { allowed_src, .. } => push_match(&mut out, allowed_src),
            NatKind::Masquerade { src, .. } | NatKind::Snat { src, .. } => {
                push_match(&mut out, src);
            }
        }
    }
    out
}

/// Resolve prefixos GeoIP de países referenciados usando o `GeoIpEnricher` em memória.
#[must_use]
pub fn resolve_country_prefixes(
    ctx: &AppContext,
    desired: &CanonicalRuleset,
) -> BTreeMap<String, ResolvedCountryPrefixes> {
    let countries = collect_referenced_countries(desired);
    if countries.is_empty() {
        return BTreeMap::new();
    }
    let Some(traffic) = FirewallTrafficService::from_context(ctx) else {
        return BTreeMap::new();
    };
    let mut resolved = BTreeMap::new();
    for code in countries {
        if let Some(prefixes) = traffic.geoip.prefixes_for_country(&code) {
            resolved.insert(code, prefixes);
        }
    }
    resolved
}

/// Monta o [`CompileContext`] determinístico a partir do alvo, ambiente real
/// observado, artefato anterior e prefixos GeoIP resolvidos.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn build_compile_context(
    target: &firewall_targets::Model,
    previous_rendered: Option<String>,
    observed: Option<ObservedState>,
    environment: Option<TargetEnvironmentMeta>,
    extra_management_cidrs: Vec<String>,
    resolved_geoip: BTreeMap<String, ResolvedCountryPrefixes>,
    now: DateTime<Utc>,
) -> CompileContext {
    let guard: ManagementGuard =
        serde_json::from_value(target.management_guard_json.clone()).unwrap_or_default();

    let mut target_meta = environment.unwrap_or_else(|| TargetEnvironmentMeta {
        target_id: target.id,
        target_name: target.name.clone(),
        ipv6_enabled: true,
        has_cap_net_admin: true,
        ..Default::default()
    });
    target_meta.target_id = target.id;
    target_meta.target_name = target.name.clone();

    for cidr in guard
        .preserve_management_cidrs
        .into_iter()
        .chain(extra_management_cidrs)
    {
        if !target_meta.management_endpoints.contains(&cidr) {
            target_meta.management_endpoints.push(cidr);
        }
    }

    if let Some(obs) = &observed {
        for mgr in obs
            .unmanaged_detected
            .iter()
            .filter(|u| u.active)
            .map(|u| u.manager.clone())
        {
            if !target_meta.active_managers.contains(&mgr) {
                target_meta.active_managers.push(mgr);
            }
        }
        if target_meta
            .active_managers
            .iter()
            .any(|m| m.eq_ignore_ascii_case("docker"))
        {
            target_meta.docker_detected = true;
        }
    }

    let coexistence_mode: CoexistenceMode = parse_coexistence_mode(&target.coexistence_mode);

    CompileContext {
        now,
        target_meta,
        observed,
        previous_rendered,
        coexistence_mode,
        resolved_geoip,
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

/// Mescla diagnósticos devolvidos pelo `dry_run` no `ApplyPlan` sem duplicar
/// entradas já emitidas na compilação (DRY entre `services/plan.rs` e `services/apply.rs`).
pub(crate) fn merge_dry_run_diagnostics(plan: &mut ApplyPlan, diagnostics: &[DriverDiagnostic]) {
    for diag in diagnostics {
        let bucket = if diag.severity == DiagnosticSeverity::Blocker {
            &mut plan.blockers
        } else {
            &mut plan.warnings
        };
        if !bucket.contains(diag) {
            bucket.push(diag.clone());
        }
    }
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

    let handle = if input.skip_remote_dry_run {
        None
    } else {
        Some(build_target_handle(
            ctx,
            &target,
            DeviceSshMode::Interactive,
        )?)
    };
    let (observed, environment) =
        collect_observed_and_meta(ctx, &target, driver, handle.as_ref()).await;
    let resolved_geoip = resolve_country_prefixes(ctx, &desired);

    let compile_ctx = build_compile_context(
        &target,
        previous_rendered,
        observed,
        environment,
        Vec::new(),
        resolved_geoip,
        now,
    );
    let mut plan = driver.compile(&desired, &compile_ctx)?;
    if plan.base_state_hash.is_empty() {
        plan.base_state_hash = target.observed_state_hash.clone().unwrap_or_default();
    }

    let dry_run = if let Some(h) = handle.as_ref() {
        let result = driver.dry_run(h, &plan).await?;
        merge_dry_run_diagnostics(&mut plan, &result.diagnostics);
        plan.rendered_artifacts
            .extend(result.extra_artifacts.clone());
        PlanDryRunView::from(result)
    } else {
        let errors: Vec<String> = plan.blockers.iter().map(|d| d.message.clone()).collect();
        PlanDryRunView {
            ok: errors.is_empty(),
            native_validated: false,
            output: None,
            errors,
            diagnostics: Vec::new(),
        }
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
