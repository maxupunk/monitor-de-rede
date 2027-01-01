//! Aplicação segura com *commit-confirm*, trava otimista (`baseStateHash`),
//! anti-lockout duplo, confirmação, reversão e reconciliação de transações expiradas
//! (F2 — ADR 036).

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use chrono::{DateTime, Duration, Utc};
use loco_rs::app::AppContext;
use netmonitor_core::{
    devices::access::DeviceSshMode,
    memory::IdKeyedMemory,
    models::_entities::{firewall_revisions, firewall_targets},
    shared::{
        errors::{AppError, AppResult},
        transaction::begin_write,
    },
};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};
use uuid::Uuid;

use crate::{
    driver::{registry::driver_for, ApplyMode, DiagnosticSeverity, PlanChangeKind},
    memory::FirewallMemory,
    model::{AgentFirewallPermission, CanonicalRuleset, RevisionStatus, TargetKind},
    services::{
        anti_lockout,
        plan::{
            build_compile_context, collect_observed_and_meta_with_source, extract_primary_rendered,
            merge_dry_run_diagnostics, resolve_country_prefixes, resolve_desired_canonical,
        },
        revisions, sse, targets,
        transport::{
            build_target_handle, has_test_handle_override, inspect_agent_permission,
            parse_driver_kind, parse_target_kind,
        },
    },
    views::{
        ApplyChangesInput, ApplyChangesResponse, ApplyStage, ConfirmResponse, RevisionDiffCounts,
        RollbackResponse,
    },
};

/// Guarda de inicialização preguiçosa para testes que não passam por `process_deps::install`.
static TARGET_LOCKS_INIT: Mutex<()> = Mutex::new(());

/// Locks assíncronos por `target_id` armazenados no `shared_store` e anexados à
/// [`FirewallMemory`] (ADR 028) para serializar `apply`, `confirm`, `rollback`,
/// `reconcile` e `delete_target` sem corridas TOCTOU.
#[derive(Clone, Default)]
pub struct TargetApplyLocks {
    inner: Arc<Mutex<HashMap<i64, Arc<AsyncMutex<()>>>>>,
}

impl TargetApplyLocks {
    /// Instala uma instância única no `shared_store` e a anexa à [`FirewallMemory`].
    pub fn install(ctx: &AppContext) -> Self {
        let _init = TARGET_LOCKS_INIT.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = ctx.shared_store.get::<Self>() {
            return existing;
        }
        let created = Self::default();
        FirewallMemory::from_context(ctx).attach(Arc::new(created.clone()));
        ctx.shared_store.insert(created.clone());
        created
    }

    #[must_use]
    pub fn from_context(ctx: &AppContext) -> Self {
        if let Some(existing) = ctx.shared_store.get::<Self>() {
            return existing;
        }
        Self::install(ctx)
    }

    fn mutex_for(&self, target_id: i64) -> Arc<AsyncMutex<()>> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .entry(target_id)
            .or_insert_with(|| Arc::new(AsyncMutex::new(())))
            .clone()
    }

    #[must_use]
    pub fn try_lock_target(&self, target_id: i64) -> Option<OwnedMutexGuard<()>> {
        self.mutex_for(target_id).try_lock_owned().ok()
    }

    pub async fn lock_target(&self, target_id: i64) -> OwnedMutexGuard<()> {
        self.mutex_for(target_id).lock_owned().await
    }

    /// Remove a entrada do mapa após a exclusão do alvo para evitar vazamento.
    pub fn remove_target(&self, target_id: i64) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.remove(&target_id);
    }
}

impl IdKeyedMemory for TargetApplyLocks {
    fn name(&self) -> &'static str {
        "firewall_target_apply_locks"
    }

    fn reset(&self) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.clear();
    }
}

/// Timeout padrão de *commit-confirm* (2 minutos).
pub const DEFAULT_COMMIT_CONFIRM_SECS: u32 = 120;
/// Timeout mínimo permitido para *commit-confirm* (30 s).
pub const MIN_COMMIT_CONFIRM_SECS: u32 = 30;
/// Timeout máximo permitido para *commit-confirm* (10 min).
pub const MAX_COMMIT_CONFIRM_SECS: u32 = 600;
/// Folga após o deadline antes da central marcar a transação como revertida.
pub const RECONCILE_GRACE_SECS: i64 = 10;

/// Executa o fluxo completo de aplicação segura em um alvo de firewall.
///
/// # Errors
///
/// - `403 Forbidden`: agente conectado apenas com `firewall_read` (sem permissão `firewall`).
/// - `404 NotFound`: alvo ou revisão inexistente.
/// - `409 Conflict`: transação pendente em andamento ou drift de `baseStateHash`.
/// - `422 Validation`: alvo desativado, timeout fora da faixa, tentativa de desligar
///   `ManagementGuard` sem confirmação, bloqueios de compilação ou falha no `dry_run`.
pub async fn apply_changes(
    ctx: &AppContext,
    target_id: i64,
    input: ApplyChangesInput,
    user_id: Option<i64>,
    now: DateTime<Utc>,
) -> AppResult<ApplyChangesResponse> {
    let _target_lock = TargetApplyLocks::from_context(ctx)
        .try_lock_target(target_id)
        .ok_or_else(|| {
            AppError::conflict(
                "Já existe uma aplicação ou operação de firewall em andamento para este alvo.",
            )
        })?;

    let target = targets::find_target(&ctx.db, target_id).await?;
    if !target.enabled {
        return Err(AppError::validation(
            "Alvo de firewall está desativado. Ative-o antes de aplicar regras.",
        ));
    }

    if target.pending_tx_id.is_some() {
        return Err(AppError::conflict(
            "Já existe uma aplicação aguardando confirmação neste alvo. Confirme ou reverta antes de iniciar outra.",
        ));
    }

    let provided_hash = input.base_state_hash.trim();
    let db_observed_hash = target
        .observed_state_hash
        .as_deref()
        .filter(|h| !h.is_empty());
    if db_observed_hash.is_some() {
        if provided_hash.is_empty() {
            return Err(AppError::validation(
                "baseStateHash é obrigatório para aplicar alterações com segurança.",
            ));
        }
        if provided_hash == "initial" {
            return Err(AppError::conflict(
                "O estado do firewall já foi inspecionado. Gere um novo plano antes de aplicar.",
            ));
        }
    }

    if let Some(secs) = input.confirm_timeout_secs {
        if !(MIN_COMMIT_CONFIRM_SECS..=MAX_COMMIT_CONFIRM_SECS).contains(&secs) {
            return Err(AppError::validation(format!(
                "confirmTimeoutSecs deve estar entre {MIN_COMMIT_CONFIRM_SECS} e {MAX_COMMIT_CONFIRM_SECS} segundos."
            )));
        }
    }

    let driver_kind = parse_driver_kind(&target.driver_kind)?;
    let driver = driver_for(driver_kind);

    if parse_target_kind(&target.target_kind)? == TargetKind::LinuxAgent
        && !has_test_handle_override(ctx, &target)
    {
        if let Some(probe_id) = target.probe_id {
            let live = inspect_agent_permission(ctx, probe_id);
            if live.online {
                match live.permission {
                    AgentFirewallPermission::Read => {
                        return Err(AppError::forbidden(
                            "O agente remoto possui apenas permissão de leitura (firewall_read). Habilite `firewall` em AGENT_ALLOW para aplicar regras.",
                        ));
                    }
                    AgentFirewallPermission::None => {
                        return Err(AppError::forbidden(
                            "O agente remoto não autoriza o módulo firewall em AGENT_ALLOW.",
                        ));
                    }
                    AgentFirewallPermission::Write => {}
                }
            }
        }
    }

    let resolved_mode = input.resolve_mode();
    let confirm_disable = input.confirm_disable_guard_target_name.clone();
    let change_note = input.change_note.clone();

    let desired =
        resolve_desired_canonical(ctx, &target, input.canonical, input.revision_id).await?;

    anti_lockout::validate_management_guard_change(
        &desired.management_guard,
        &target.name,
        confirm_disable.as_deref(),
    )?;

    let handle = build_target_handle(ctx, &target, DeviceSshMode::Interactive)?;
    let (observed, environment, is_live_observed) =
        collect_observed_and_meta_with_source(ctx, &target, driver, Some(&handle)).await;
    let live_hash = is_live_observed
        .then(|| observed.as_ref().map(|o| o.state_hash.clone()))
        .flatten()
        .filter(|h| !h.is_empty());

    // Trava otimista de concorrência contra o estado vivo (ou fallback do banco
    // se a coleta viva não estiver disponível): aceita o hash devolvido por `/plan`
    // em alvo novo ou após drift, impede enviar o literal `"initial"` ao agente e
    // recusa drift vivo antes de rodar `dry_run` ou inserir revisão.
    let effective_base_hash = if provided_hash.is_empty() || provided_hash == "initial" {
        live_hash.unwrap_or_default()
    } else if let Some(lh) = live_hash {
        if lh != provided_hash {
            return Err(AppError::conflict(
                "O estado do firewall mudou desde a última inspeção (drift detectado). Inspecione ou gere um novo plano antes de aplicar.",
            ));
        }
        lh
    } else {
        match db_observed_hash {
            Some(db_hash) if db_hash == provided_hash => provided_hash.to_owned(),
            _ => {
                return Err(AppError::conflict(
                    "O estado do firewall mudou desde a última inspeção (drift detectado). Inspecione novamente antes de aplicar.",
                ));
            }
        }
    };

    let resolved_geoip = resolve_country_prefixes(ctx, &desired);

    let previous_rendered = revisions::load_applied_revision(&ctx.db, &target)
        .await?
        .and_then(|(rev, _)| extract_primary_rendered(rev.rendered_artifacts_json.as_ref()));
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
    plan.base_state_hash = effective_base_hash;

    if plan.has_blockers() {
        let reasons: Vec<String> = plan.blockers.iter().map(|d| d.message.clone()).collect();
        return Err(AppError::validation(format!(
            "Aplicação bloqueada pela validação de segurança: {}",
            reasons.join("; ")
        )));
    }

    let provisional_tx = Uuid::new_v4();
    sse::publish_apply_progress(
        ctx,
        target.id,
        provisional_tx,
        ApplyStage::Validating,
        None,
        None,
        now,
        Some("Validando plano (dry-run) no alvo...".into()),
    );

    let dry = driver.dry_run(&handle, &plan).await?;
    merge_dry_run_diagnostics(&mut plan, &dry.diagnostics);
    plan.rendered_artifacts.extend(dry.extra_artifacts.clone());
    if !dry.ok {
        let detail = dry
            .raw_output
            .clone()
            .or_else(|| {
                dry.diagnostics
                    .iter()
                    .find(|d| d.severity == DiagnosticSeverity::Blocker)
                    .map(|d| d.message.clone())
            })
            .unwrap_or_else(|| "O dry-run no alvo falhou.".into());
        sse::publish_apply_progress(
            ctx,
            target.id,
            provisional_tx,
            ApplyStage::Failed,
            None,
            None,
            now,
            Some(detail.clone()),
        );
        sse::forget_apply_progress(ctx, target.id);
        return Err(AppError::validation(format!(
            "Falha no dry-run do firewall: {detail}"
        )));
    }

    let mode = match resolved_mode {
        ApplyMode::CommitConfirm { timeout_secs }
            if driver.capabilities().supports_commit_confirm =>
        {
            ApplyMode::CommitConfirm { timeout_secs }
        }
        _ => ApplyMode::Immediate,
    };
    let confirm_timeout = match mode {
        ApplyMode::CommitConfirm { timeout_secs } => timeout_secs,
        ApplyMode::Immediate => DEFAULT_COMMIT_CONFIRM_SECS,
    };

    let mut diff_counts = RevisionDiffCounts::default();
    for ch in &plan.changes {
        match ch.kind {
            PlanChangeKind::Added => diff_counts.added += 1,
            PlanChangeKind::Modified => diff_counts.modified += 1,
            PlanChangeKind::Removed => diff_counts.removed += 1,
        }
    }
    let initial_status = match mode {
        ApplyMode::CommitConfirm { .. } => RevisionStatus::PendingConfirm,
        ApplyMode::Immediate => RevisionStatus::Applied,
    };

    let (revision, _) = revisions::insert_revision(
        &ctx.db,
        target.id,
        initial_status,
        &desired,
        Some(plan.rendered_artifacts.as_slice()),
        Some(&diff_counts),
        change_note.as_deref(),
        user_id,
        user_id,
        now,
        true,
    )
    .await?;

    sse::publish_apply_progress(
        ctx,
        target.id,
        provisional_tx,
        ApplyStage::Applying,
        Some(revision.id),
        None,
        now,
        Some("Aplicando regras no alvo...".into()),
    );

    let mut receipt = match driver.apply(&handle, &plan, mode).await {
        Ok(receipt) => receipt,
        Err(err) => {
            mark_revision_failed(&ctx.db, revision.id).await;
            sse::publish_apply_progress(
                ctx,
                target.id,
                provisional_tx,
                ApplyStage::Failed,
                Some(revision.id),
                None,
                now,
                Some(err.to_string()),
            );
            sse::forget_apply_progress(ctx, target.id);
            return Err(err);
        }
    };

    receipt.revision_id = Some(revision.id);
    receipt.server_now = now;
    if receipt.auto_rollback_armed {
        // Deadline sempre ancorado no relógio da central (`now`) para imunidade a clock skew,
        // respeitando eventual teto menor imposto pelo driver (ex.: OpenWrt 300s).
        let effective_timeout = receipt
            .remaining_secs
            .unwrap_or(confirm_timeout)
            .min(confirm_timeout);
        let deadline = now + Duration::seconds(i64::from(effective_timeout));
        receipt.confirm_deadline = Some(deadline);
        receipt.remaining_secs = Some(effective_timeout);
    } else {
        receipt.confirm_deadline = None;
        receipt.remaining_secs = None;
    }

    let updated_target = {
        let txn = begin_write(&ctx.db).await?;
        let row = targets::find_target(&txn, target.id).await?;
        let prev_applied_id = row.applied_revision_id;
        let guard_json = serde_json::to_value(&desired.management_guard)
            .unwrap_or_else(|_| row.management_guard_json.clone());

        let mut active_target: firewall_targets::ActiveModel = row.into();
        active_target.updated_at = Set(now.into());

        let rev_row = firewall_revisions::Entity::find_by_id(revision.id)
            .one(&txn)
            .await?
            .ok_or_else(|| AppError::not_found("Revisão criada não encontrada."))?;
        let mut diff_json = rev_row
            .diff_summary_json
            .clone()
            .unwrap_or_else(|| serde_json::json!({}));
        if let Some(obj) = diff_json.as_object_mut() {
            obj.insert(
                "appliedStateHash".to_owned(),
                serde_json::json!(receipt.state_hash.clone()),
            );
        }
        let mut active_rev: firewall_revisions::ActiveModel = rev_row.into();
        active_rev.applied_at = Set(Some(now.into()));
        active_rev.diff_summary_json = Set(Some(diff_json));

        if receipt.auto_rollback_armed {
            // No CommitConfirm, preserva `management_guard_json` e `observed_state_hash`
            // anteriores até a confirmação explícita (seguro em rollback/timeout).
            active_target.pending_tx_id = Set(Some(receipt.transaction_id.to_string()));
            active_target.pending_revision_id = Set(Some(revision.id));
            active_target.pending_confirm_deadline = Set(receipt.confirm_deadline.map(Into::into));
            active_rev.status = Set(RevisionStatus::PendingConfirm.as_str().to_owned());
        } else {
            if let Some(old_id) = prev_applied_id.filter(|id| *id != revision.id) {
                if let Some(old_rev) = firewall_revisions::Entity::find_by_id(old_id)
                    .one(&txn)
                    .await?
                {
                    let mut old_active: firewall_revisions::ActiveModel = old_rev.into();
                    old_active.status = Set(RevisionStatus::Superseded.as_str().to_owned());
                    old_active.update(&txn).await?;
                }
            }
            active_target.management_guard_json = Set(guard_json);
            active_target.observed_state_hash = Set(Some(receipt.state_hash.clone()));
            active_target.drift_status = Set("synced".to_owned());
            active_target.last_inspected_at = Set(Some(now.into()));
            active_target.applied_revision_id = Set(Some(revision.id));
            active_target.desired_revision_id = Set(Some(revision.id));
            active_target.pending_tx_id = Set(None);
            active_target.pending_revision_id = Set(None);
            active_target.pending_confirm_deadline = Set(None);
            active_rev.status = Set(RevisionStatus::Applied.as_str().to_owned());
            active_rev.confirmed_at = Set(Some(now.into()));
        }

        active_rev.update(&txn).await?;
        let saved = active_target.update(&txn).await?;
        txn.commit().await?;
        saved
    };

    if !receipt.auto_rollback_armed {
        targets::close_drift_alert(
            ctx,
            updated_target.id,
            "Regras aplicadas pelo administrador",
        )
        .await;
        targets::sync_traffic_target(ctx, &updated_target).await;
    }

    if receipt.auto_rollback_armed {
        sse::publish_apply_progress(
            ctx,
            updated_target.id,
            receipt.transaction_id,
            ApplyStage::PendingConfirm,
            Some(revision.id),
            receipt.confirm_deadline,
            now,
            Some(
                "Alterações aplicadas. Confirme antes do tempo limite para evitar rollback automático."
                    .into(),
            ),
        );
    } else {
        sse::publish_apply_progress(
            ctx,
            updated_target.id,
            receipt.transaction_id,
            ApplyStage::Confirmed,
            Some(revision.id),
            None,
            now,
            Some("Alterações aplicadas com sucesso.".into()),
        );
        sse::forget_apply_progress(ctx, updated_target.id);
    }

    let summary = targets::build_summary(ctx, &updated_target, true, now).await?;
    sse::publish_target_updated(ctx, summary.clone()).await;

    Ok(ApplyChangesResponse {
        receipt,
        version: revision.version,
        target: summary,
    })
}

/// Confirma uma transação *commit-confirm* pendente (`POST .../confirm`).
///
/// # Errors
///
/// `404` se o alvo não existir; `409 Conflict` se não houver transação pendente
/// correspondente ao `transaction_id`.
pub async fn confirm_transaction(
    ctx: &AppContext,
    target_id: i64,
    tx_id: Uuid,
    now: DateTime<Utc>,
) -> AppResult<ConfirmResponse> {
    let _target_lock = TargetApplyLocks::from_context(ctx)
        .lock_target(target_id)
        .await;
    let tx_id_str = tx_id.to_string();

    let target = targets::find_target(&ctx.db, target_id).await?;
    let expected = target.pending_tx_id.as_deref().ok_or_else(|| {
        AppError::conflict("Não há transação pendente de confirmação neste alvo.")
    })?;
    if expected != tx_id_str {
        return Err(AppError::conflict(
            "transactionId não corresponde à transação pendente atual deste alvo.",
        ));
    }

    let driver_kind = parse_driver_kind(&target.driver_kind)?;
    let driver = driver_for(driver_kind);
    let handle = build_target_handle(ctx, &target, DeviceSshMode::Interactive)?;

    let receipt = driver.confirm(&handle, tx_id).await?;
    let confirmed_rev_id = target.pending_revision_id;

    let updated_target = {
        let txn = begin_write(&ctx.db).await?;
        let row = targets::find_target(&txn, target.id).await?;
        if row.pending_tx_id.as_deref() != Some(tx_id_str.as_str()) {
            return Err(AppError::conflict(
                "A transação pendente expirou ou foi alterada antes da confirmação.",
            ));
        }
        let prev_applied_id = row.applied_revision_id;
        let pending_rev_id = row.pending_revision_id;

        if let (Some(old_id), Some(new_id)) = (prev_applied_id, pending_rev_id) {
            if old_id != new_id {
                if let Some(old_rev) = firewall_revisions::Entity::find_by_id(old_id)
                    .one(&txn)
                    .await?
                {
                    let mut old_active: firewall_revisions::ActiveModel = old_rev.into();
                    old_active.status = Set(RevisionStatus::Superseded.as_str().to_owned());
                    old_active.update(&txn).await?;
                }
            }
        }

        let mut confirmed_guard_json = None;
        let mut confirmed_state_hash = None;
        if let Some(rev_id) = pending_rev_id {
            if let Some(rev) = firewall_revisions::Entity::find_by_id(rev_id)
                .one(&txn)
                .await?
            {
                if let Ok(canonical) =
                    serde_json::from_value::<CanonicalRuleset>(rev.canonical_json.clone())
                {
                    confirmed_guard_json = serde_json::to_value(&canonical.management_guard).ok();
                }
                confirmed_state_hash = rev
                    .diff_summary_json
                    .as_ref()
                    .and_then(|v| v.get("appliedStateHash"))
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
                    .or_else(|| Some(rev.canonical_hash.clone()));

                let mut rev_active: firewall_revisions::ActiveModel = rev.into();
                rev_active.status = Set(RevisionStatus::Applied.as_str().to_owned());
                rev_active.confirmed_at = Set(Some(now.into()));
                rev_active.update(&txn).await?;
            }
        }

        let mut active_target: firewall_targets::ActiveModel = row.into();
        if let Some(rev_id) = pending_rev_id {
            active_target.applied_revision_id = Set(Some(rev_id));
            active_target.desired_revision_id = Set(Some(rev_id));
        }
        if let Some(guard_json) = confirmed_guard_json {
            active_target.management_guard_json = Set(guard_json);
        }
        if let Some(state_hash) = confirmed_state_hash {
            active_target.observed_state_hash = Set(Some(state_hash));
        }
        active_target.pending_tx_id = Set(None);
        active_target.pending_revision_id = Set(None);
        active_target.pending_confirm_deadline = Set(None);
        active_target.drift_status = Set("synced".to_owned());
        active_target.last_inspected_at = Set(Some(now.into()));
        active_target.updated_at = Set(now.into());
        let saved = active_target.update(&txn).await?;
        txn.commit().await?;
        saved
    };

    targets::close_drift_alert(
        ctx,
        updated_target.id,
        "Regras aplicadas e confirmadas pelo administrador",
    )
    .await;
    targets::sync_traffic_target(ctx, &updated_target).await;

    sse::publish_apply_progress(
        ctx,
        updated_target.id,
        tx_id,
        ApplyStage::Confirmed,
        confirmed_rev_id,
        None,
        now,
        Some("Alterações confirmadas e persistidas.".into()),
    );
    sse::forget_apply_progress(ctx, updated_target.id);

    let summary = targets::build_summary(ctx, &updated_target, true, now).await?;
    sse::publish_target_updated(ctx, summary.clone()).await;

    Ok(ConfirmResponse {
        receipt,
        target: summary,
    })
}

/// Reverte imediatamente uma transação *commit-confirm* pendente (`POST .../rollback`).
///
/// # Errors
///
/// `404` se o alvo não existir; `409 Conflict` se não houver transação pendente
/// correspondente ao `transaction_id`.
pub async fn rollback_transaction(
    ctx: &AppContext,
    target_id: i64,
    tx_id: Uuid,
    now: DateTime<Utc>,
) -> AppResult<RollbackResponse> {
    let _target_lock = TargetApplyLocks::from_context(ctx)
        .lock_target(target_id)
        .await;
    let tx_id_str = tx_id.to_string();

    let target = targets::find_target(&ctx.db, target_id).await?;
    let expected = target
        .pending_tx_id
        .as_deref()
        .ok_or_else(|| AppError::conflict("Não há transação pendente para reverter neste alvo."))?;
    if expected != tx_id_str {
        return Err(AppError::conflict(
            "transactionId não corresponde à transação pendente atual deste alvo.",
        ));
    }

    let driver_kind = parse_driver_kind(&target.driver_kind)?;
    let driver = driver_for(driver_kind);
    let handle = build_target_handle(ctx, &target, DeviceSshMode::Interactive)?;

    let receipt = driver.rollback(&handle, tx_id).await?;
    let rolled_rev_id = target.pending_revision_id;

    let updated_target = {
        let txn = begin_write(&ctx.db).await?;
        let row = targets::find_target(&txn, target.id).await?;
        if row.pending_tx_id.as_deref() != Some(tx_id_str.as_str()) {
            return Err(AppError::conflict(
                "A transação pendente já foi encerrada ou alterada.",
            ));
        }
        let pending_rev_id = row.pending_revision_id;

        if let Some(rev_id) = pending_rev_id {
            if let Some(rev) = firewall_revisions::Entity::find_by_id(rev_id)
                .one(&txn)
                .await?
            {
                let mut rev_active: firewall_revisions::ActiveModel = rev.into();
                rev_active.status = Set(RevisionStatus::RolledBack.as_str().to_owned());
                rev_active.rolled_back_at = Set(Some(now.into()));
                rev_active.update(&txn).await?;
            }
        }

        let mut active_target: firewall_targets::ActiveModel = row.into();
        active_target.pending_tx_id = Set(None);
        active_target.pending_revision_id = Set(None);
        active_target.pending_confirm_deadline = Set(None);
        if let Some(restored) = receipt.restored_state_hash.as_deref() {
            active_target.observed_state_hash = Set(Some(restored.to_owned()));
        }
        active_target.updated_at = Set(now.into());
        let saved = active_target.update(&txn).await?;
        txn.commit().await?;
        saved
    };

    sse::publish_apply_progress(
        ctx,
        updated_target.id,
        tx_id,
        ApplyStage::RolledBack,
        rolled_rev_id,
        None,
        now,
        Some("Alterações revertidas para o estado anterior.".into()),
    );
    sse::forget_apply_progress(ctx, updated_target.id);

    let summary = targets::build_summary(ctx, &updated_target, true, now).await?;
    sse::publish_target_updated(ctx, summary.clone()).await;

    Ok(RollbackResponse {
        receipt,
        target: summary,
    })
}

/// Reconcilia transações *commit-confirm* cujo prazo expirou há mais de
/// [`RECONCILE_GRACE_SECS`] segundos (executado pela rotina periódica no líder).
///
/// # Errors
///
/// Propaga erro de banco.
pub async fn reconcile_expired_transactions(
    ctx: &AppContext,
    now: DateTime<Utc>,
) -> AppResult<usize> {
    let cutoff = (now - Duration::seconds(RECONCILE_GRACE_SECS)).fixed_offset();
    let expired = firewall_targets::Entity::find()
        .filter(firewall_targets::Column::PendingTxId.is_not_null())
        .filter(firewall_targets::Column::PendingConfirmDeadline.lte(cutoff))
        .all(&ctx.db)
        .await?;

    let mut count = 0usize;
    let locks = TargetApplyLocks::from_context(ctx);
    for target in expired {
        let Some(_target_lock) = locks.try_lock_target(target.id) else {
            continue;
        };
        let Some(expected_tx) = target.pending_tx_id.clone() else {
            continue;
        };
        let tx_uuid = Uuid::parse_str(&expected_tx).unwrap_or_else(|_| Uuid::nil());
        let rolled_rev_id = target.pending_revision_id;
        let updated = {
            let txn = begin_write(&ctx.db).await?;
            let Some(row) = firewall_targets::Entity::find_by_id(target.id)
                .one(&txn)
                .await?
            else {
                continue;
            };
            if row.pending_tx_id.as_deref() != Some(expected_tx.as_str()) {
                continue;
            }
            if let Some(rev_id) = row.pending_revision_id {
                if let Some(rev) = firewall_revisions::Entity::find_by_id(rev_id)
                    .one(&txn)
                    .await?
                {
                    let mut rev_active: firewall_revisions::ActiveModel = rev.into();
                    rev_active.status = Set(RevisionStatus::RolledBack.as_str().to_owned());
                    rev_active.rolled_back_at = Set(Some(now.into()));
                    rev_active.update(&txn).await?;
                }
            }
            let mut active: firewall_targets::ActiveModel = row.into();
            active.pending_tx_id = Set(None);
            active.pending_revision_id = Set(None);
            active.pending_confirm_deadline = Set(None);
            active.updated_at = Set(now.into());
            let saved = active.update(&txn).await?;
            txn.commit().await?;
            saved
        };

        sse::publish_apply_progress(
            ctx,
            updated.id,
            tx_uuid,
            ApplyStage::RolledBack,
            rolled_rev_id,
            None,
            now,
            Some("Tempo de confirmação esgotado: rollback automático assumido.".into()),
        );
        sse::forget_apply_progress(ctx, updated.id);
        if targets::inspect_target(ctx, updated.id, DeviceSshMode::BackgroundKeyOnly, true, now)
            .await
            .is_err()
        {
            if let Ok(summary) = targets::build_summary(ctx, &updated, true, now).await {
                sse::publish_target_updated(ctx, summary).await;
            }
        }
        count += 1;
    }

    Ok(count)
}

async fn mark_revision_failed(db: &sea_orm::DatabaseConnection, revision_id: i64) {
    if let Ok(txn) = begin_write(db).await {
        if let Ok(Some(rev)) = firewall_revisions::Entity::find_by_id(revision_id)
            .one(&txn)
            .await
        {
            let mut active: firewall_revisions::ActiveModel = rev.into();
            active.status = Set(RevisionStatus::Failed.as_str().to_owned());
            let _ = active.update(&txn).await;
            let _ = txn.commit().await;
        }
    }
}
