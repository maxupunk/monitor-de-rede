//! Gestão de alvos de firewall (`firewall_targets`), probe, inspect e importação.
//!
//! Usa [`crate::driver::registry::driver_for`] para despachar polimorficamente
//! por `DriverKind` (OCP — sem `if driver == ...` espalhado).

use std::collections::HashMap;

use agent_protocol::firewall::FirewallCall;
use chrono::{DateTime, Utc};
use loco_rs::app::AppContext;
use netmonitor_core::{
    alerts::contracts::{AlertScopeKey, AlertStatus},
    devices::access::DeviceSshMode,
    models::_entities::{alert_events, devices, probes, sites},
    shared::{
        errors::{AppError, AppResult},
        transaction::begin_write,
    },
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, EntityTrait, PaginatorTrait, QueryFilter,
    QueryOrder, Set,
};

use crate::{
    central::Central,
    detection::{
        detectors::config_drift::{self, DriftCheckInput},
        known_services, DetectionEngine,
    },
    driver::{
        diff::compute_drift_diff, registry::driver_for, DriverCapabilities, ImportOptions,
        ObservedState,
    },
    entities::{firewall_quick_blocks, firewall_revisions, firewall_targets},
    model::{
        AgentFirewallPermission, CoexistenceMode, DriverKind, FirewallTargetStatus,
        ManagementGuard, PendingTxSummary, PolicyAction, QuickBlockStatus, RevisionStatus,
        TargetKind,
    },
    services::{
        anti_lockout::validate_management_guard_change,
        revisions, sse,
        transport::{
            build_target_handle, inspect_agent_permission, parse_driver_kind, parse_target_kind,
        },
    },
    traffic::FirewallTrafficService,
    views::{
        CreateTargetInput, FirewallImportResponse, FirewallInspectResponse, FirewallProbeReport,
        FirewallTargetDetail, FirewallTargetSummary, FirewallUnmanagedWarningView,
        UpdateTargetInput,
    },
};

const PROBE_TIMEOUT_MS: u64 = 15_000;

/// Sufixo canônico de escopo usado pelo detector `config_drift` (`firewall:config_drift:{id}:state`).
pub const CONFIG_DRIFT_SCOPE_SUFFIX: &str = "state";

/// Fecha eventual alerta aberto de `config_drift` para o alvo (DRY entre `apply` e `delete_target`).
pub async fn close_drift_alert(ctx: &AppContext, target_id: i64, reason: &str) {
    if let Some(central) = Central::from_context(ctx) {
        let scope =
            AlertScopeKey::firewall_threat("config_drift", target_id, CONFIG_DRIFT_SCOPE_SUFFIX);
        let _ = central
            .services()
            .close_alert_scope(ctx, &scope, reason)
            .await;
    }
}

/// Sincroniza um alvo na `FirewallTrafficMemory` delegando ao helper único de
/// `FirewallTrafficService` (`sync_target_from_db`, DRY com hidratação de boot).
pub async fn sync_traffic_target(ctx: &AppContext, target: &firewall_targets::Model) {
    let Some(traffic) = FirewallTrafficService::from_context(ctx) else {
        return;
    };
    if let Err(err) = traffic.sync_target_from_db(&ctx.db, target.id).await {
        tracing::warn!(
            target_id = target.id,
            %err,
            "falha ao sincronizar alvo de firewall na memória de tráfego"
        );
    }
}

/// Remove um alvo excluído da `FirewallTrafficMemory`.
pub fn remove_traffic_target(ctx: &AppContext, target_id: i64) {
    if let Some(traffic) = FirewallTrafficService::from_context(ctx) {
        traffic.remove_target(target_id);
    }
}

/// Valida a compatibilidade entre `TargetKind`, `DriverKind`, `probeId` e `deviceId`.
fn validate_target_binding(input: &CreateTargetInput) -> AppResult<()> {
    if input.name.trim().is_empty() || input.name.trim().len() > 120 {
        return Err(AppError::validation(
            "Nome do alvo de firewall deve ter entre 1 e 120 caracteres.",
        ));
    }
    match (input.target_kind, input.driver_kind) {
        (TargetKind::LinuxAgent, DriverKind::DebianNftables) => {
            if input.probe_id.is_none() {
                return Err(AppError::validation(
                    "Alvo Linux exige um agente remoto vinculado (`probeId`).",
                ));
            }
        }
        (TargetKind::OpenwrtDevice, DriverKind::OpenwrtFw4)
        | (TargetKind::MikrotikDevice, DriverKind::MikrotikRouterOs) => {
            if input.device_id.is_none() {
                return Err(AppError::validation(
                    "Alvo de roteador exige um equipamento cadastrado (`deviceId`).",
                ));
            }
        }
        _ => {
            return Err(AppError::validation(
                "Combinação incompatível entre tipo de alvo (`targetKind`) e driver (`driverKind`).",
            ));
        }
    }
    Ok(())
}

#[must_use]
pub fn parse_coexistence_mode(raw: &str) -> CoexistenceMode {
    parse_coexistence(raw)
}

fn parse_coexistence(raw: &str) -> CoexistenceMode {
    match raw {
        "observe_only" => CoexistenceMode::ObserveOnly,
        "takeover_after_import" => CoexistenceMode::TakeoverAfterImport,
        _ => CoexistenceMode::CoexistIsolatedTable,
    }
}

fn coexistence_as_str(mode: CoexistenceMode) -> &'static str {
    match mode {
        CoexistenceMode::CoexistIsolatedTable => "coexist_isolated_table",
        CoexistenceMode::ObserveOnly => "observe_only",
        CoexistenceMode::TakeoverAfterImport => "takeover_after_import",
    }
}

/// Carrega um alvo pelo id ou retorna `404`.
///
/// # Errors
///
/// `NotFound` se o alvo não existir.
pub async fn find_target<C: ConnectionTrait>(
    db: &C,
    target_id: i64,
) -> AppResult<firewall_targets::Model> {
    firewall_targets::Entity::find_by_id(target_id)
        .one(db)
        .await?
        .ok_or_else(|| AppError::not_found("Alvo de firewall não encontrado."))
}

/// Monta o [`FirewallTargetSummary`] de um alvo (incluindo `agentPermission`,
/// `canApply`, `remainingSecs` e `serverNow` contra clock skew).
///
/// # Errors
///
/// Propaga erro do banco ou de conversão.
pub async fn build_summary(
    ctx: &AppContext,
    row: &firewall_targets::Model,
    is_admin: bool,
    now: DateTime<Utc>,
) -> AppResult<FirewallTargetSummary> {
    let target_kind = parse_target_kind(&row.target_kind)?;
    let driver_kind = parse_driver_kind(&row.driver_kind)?;
    let driver = driver_for(driver_kind);

    let capabilities: DriverCapabilities = row
        .capabilities_json
        .as_ref()
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_else(|| driver.capabilities());

    let management_guard: ManagementGuard =
        serde_json::from_value(row.management_guard_json.clone()).unwrap_or_default();

    let unmanaged_warning: Option<FirewallUnmanagedWarningView> = row
        .unmanaged_warning_json
        .as_ref()
        .and_then(|v| serde_json::from_value(v.clone()).ok());

    let site_name = match row.site_id {
        Some(site_id) => sites::Entity::find_by_id(site_id)
            .one(&ctx.db)
            .await?
            .map(|s| s.name),
        None => None,
    };

    let (agent_permission, current_agent_policy, is_online, is_local_agent) = match target_kind {
        TargetKind::LinuxAgent => {
            let probe = match row.probe_id {
                Some(pid) => probes::Entity::find_by_id(pid).one(&ctx.db).await?,
                None => None,
            };
            let is_local = probe.as_ref().is_some_and(|p| {
                p.configuration
                    .as_ref()
                    .and_then(|c| c.get("local"))
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false)
            });
            let live = row
                .probe_id
                .map(|pid| inspect_agent_permission(ctx, pid))
                .unwrap_or(super::transport::AgentLivePermission {
                    online: false,
                    permission: AgentFirewallPermission::None,
                    policy_names: Vec::new(),
                });
            (live.permission, live.policy_names, live.online, is_local)
        }
        TargetKind::OpenwrtDevice | TargetKind::MikrotikDevice => {
            let device = match row.device_id {
                Some(did) => devices::Entity::find_by_id(did).one(&ctx.db).await?,
                None => None,
            };
            let online = device.as_ref().is_none_or(|d| d.status != "offline");
            (AgentFirewallPermission::Write, Vec::new(), online, false)
        }
    };

    let applied_rev = revisions::load_applied_revision(&ctx.db, row).await?;
    let (
        active_revision_id,
        active_revision_version,
        rules_count,
        default_input_policy,
        default_forward_policy,
        default_output_policy,
    ) = match applied_rev {
        Some((rev, canonical)) => (
            Some(rev.id),
            Some(rev.version),
            canonical.rules.len(),
            canonical.defaults.input,
            canonical.defaults.forward,
            canonical.defaults.output,
        ),
        None => (
            None,
            None,
            0,
            PolicyAction::Drop,
            PolicyAction::Drop,
            PolicyAction::Accept,
        ),
    };

    let pending_tx = match (
        row.pending_tx_id.as_deref().and_then(|s| s.parse().ok()),
        row.pending_revision_id,
        row.pending_confirm_deadline,
    ) {
        (Some(transaction_id), Some(revision_id), Some(deadline_tz)) => {
            let confirm_deadline = deadline_tz.with_timezone(&Utc);
            let remaining_secs =
                u32::try_from((confirm_deadline - now).num_seconds().max(0)).unwrap_or(u32::MAX);
            let applied_at = firewall_revisions::Entity::find_by_id(revision_id)
                .one(&ctx.db)
                .await?
                .and_then(|r| r.applied_at)
                .map_or(now, |t| t.with_timezone(&Utc));
            Some(PendingTxSummary {
                transaction_id,
                revision_id,
                applied_at,
                confirm_deadline,
                remaining_secs,
                server_now: now,
            })
        }
        _ => None,
    };

    let active_blocks_count = i64::try_from(
        firewall_quick_blocks::Entity::find()
            .filter(firewall_quick_blocks::Column::TargetId.eq(row.id))
            .filter(firewall_quick_blocks::Column::Status.eq(QuickBlockStatus::Active.as_str()))
            .count(&ctx.db)
            .await?,
    )
    .unwrap_or(0);

    let open_threats_count = count_open_threats(&ctx.db, row.id, row.device_id).await?;

    let status = compute_target_status(
        row,
        target_kind,
        is_online,
        agent_permission,
        pending_tx.is_some(),
        active_revision_id.is_some(),
    );

    let can_apply = is_admin
        && agent_permission == AgentFirewallPermission::Write
        && status != FirewallTargetStatus::Offline
        && status != FirewallTargetStatus::NoPermission;

    Ok(FirewallTargetSummary {
        id: row.id,
        name: row.name.clone(),
        target_kind,
        driver_kind,
        probe_id: row.probe_id,
        device_id: row.device_id,
        site_id: row.site_id,
        site_name,
        status,
        agent_permission,
        can_apply,
        capabilities,
        management_guard_enabled: management_guard.enabled,
        active_revision_id,
        active_revision_version,
        draft_revision_id: row.desired_revision_id,
        pending_tx,
        unmanaged_warning,
        active_blocks_count,
        open_threats_count,
        rules_count,
        default_input_policy,
        default_forward_policy,
        default_output_policy,
        last_inspected_at: row.last_inspected_at.map(|t| t.with_timezone(&Utc)),
        coexistence_mode: parse_coexistence(&row.coexistence_mode),
        current_agent_policy,
        is_local_agent,
        observed_state_hash: row.observed_state_hash.clone(),
        last_error: None,
    })
}

fn compute_target_status(
    row: &firewall_targets::Model,
    target_kind: TargetKind,
    is_online: bool,
    agent_permission: AgentFirewallPermission,
    has_pending_tx: bool,
    has_applied_revision: bool,
) -> FirewallTargetStatus {
    if has_pending_tx {
        return FirewallTargetStatus::PendingConfirm;
    }
    if target_kind == TargetKind::LinuxAgent {
        if !is_online {
            return FirewallTargetStatus::Offline;
        }
        if agent_permission == AgentFirewallPermission::None {
            return FirewallTargetStatus::NoPermission;
        }
    } else if !is_online {
        return FirewallTargetStatus::Offline;
    }

    match row.drift_status.as_str() {
        "drift" => FirewallTargetStatus::Drift,
        "error" => FirewallTargetStatus::Error,
        "applying" => FirewallTargetStatus::Applying,
        "synced" if has_applied_revision => FirewallTargetStatus::Synced,
        _ if has_applied_revision => FirewallTargetStatus::Synced,
        _ => FirewallTargetStatus::Unmanaged,
    }
}

async fn count_open_threats<C: ConnectionTrait>(
    db: &C,
    target_id: i64,
    device_id: Option<i64>,
) -> AppResult<i64> {
    let open_statuses: Vec<&str> = AlertStatus::OPEN
        .iter()
        .copied()
        .map(AlertStatus::as_str)
        .collect();
    let mut query =
        alert_events::Entity::find().filter(alert_events::Column::Status.is_in(open_statuses));
    if let Some(did) = device_id {
        query = query.filter(alert_events::Column::DeviceId.eq(did));
    }
    let rows = query.all(db).await?;
    let count = rows
        .into_iter()
        .filter(|ev| {
            ev.data.as_ref().is_some_and(|d| {
                d.get("eventType").and_then(|v| v.as_str()) == Some("firewall_threat")
                    && d.get("targetId").and_then(serde_json::Value::as_i64) == Some(target_id)
            })
        })
        .count();
    Ok(i64::try_from(count).unwrap_or(0))
}

/// Lista todos os alvos ordenados por nome.
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn list_targets(
    ctx: &AppContext,
    is_admin: bool,
    now: DateTime<Utc>,
) -> AppResult<Vec<FirewallTargetSummary>> {
    let rows = firewall_targets::Entity::find()
        .order_by_asc(firewall_targets::Column::Name)
        .all(&ctx.db)
        .await?;
    let mut out = Vec::with_capacity(rows.len());
    for row in &rows {
        out.push(build_summary(ctx, row, is_admin, now).await?);
    }
    Ok(out)
}

/// Obtém detalhes completos de um alvo.
///
/// # Errors
///
/// `NotFound` se o alvo não existir.
pub async fn get_target(
    ctx: &AppContext,
    target_id: i64,
    is_admin: bool,
    now: DateTime<Utc>,
) -> AppResult<FirewallTargetDetail> {
    let row = find_target(&ctx.db, target_id).await?;
    let summary = build_summary(ctx, &row, is_admin, now).await?;
    let management_guard: ManagementGuard =
        serde_json::from_value(row.management_guard_json.clone()).unwrap_or_default();
    Ok(FirewallTargetDetail {
        summary,
        management_guard,
        enabled: row.enabled,
        created_at: row.created_at.with_timezone(&Utc),
        updated_at: row.updated_at.with_timezone(&Utc),
    })
}

/// Cadastra um novo alvo de firewall validando invariantes de unicidade e vínculo.
///
/// # Errors
///
/// `Validation` em campos inválidos; `NotFound` se probe/device não existir;
/// `Conflict` se o mesmo agente/dispositivo já possuir alvo gerenciado.
pub async fn create_target(
    ctx: &AppContext,
    input: CreateTargetInput,
    now: DateTime<Utc>,
) -> AppResult<FirewallTargetSummary> {
    validate_target_binding(&input)?;

    let mut site_id = input.site_id;
    let mut device_id = input.device_id;

    if let Some(probe_id) = input.probe_id {
        let probe = probes::Entity::find_by_id(probe_id)
            .one(&ctx.db)
            .await?
            .ok_or_else(|| AppError::not_found("Agente remoto (probeId) não encontrado."))?;
        if site_id.is_none() {
            site_id = probe.site_id;
        }
        if device_id.is_none() {
            device_id = probe.device_id;
        }
        let dup = firewall_targets::Entity::find()
            .filter(firewall_targets::Column::ProbeId.eq(probe_id))
            .one(&ctx.db)
            .await?;
        if dup.is_some() {
            return Err(AppError::conflict(
                "Este servidor/agente já está cadastrado como alvo de firewall.",
            ));
        }
    }

    if let Some(did) = device_id {
        let device = devices::Entity::find_by_id(did)
            .one(&ctx.db)
            .await?
            .ok_or_else(|| AppError::not_found("Equipamento (deviceId) não encontrado."))?;
        if site_id.is_none() {
            site_id = device.site_id;
        }
        let dup = firewall_targets::Entity::find()
            .filter(firewall_targets::Column::DeviceId.eq(did))
            .one(&ctx.db)
            .await?;
        if dup.is_some() {
            return Err(AppError::conflict(
                "Este equipamento já está cadastrado como alvo de firewall.",
            ));
        }
    }

    if let Some(sid) = site_id {
        let exists = sites::Entity::find_by_id(sid).one(&ctx.db).await?;
        if exists.is_none() {
            return Err(AppError::not_found("Site (siteId) não encontrado."));
        }
    }

    let capabilities = driver_for(input.driver_kind).capabilities();
    let capabilities_json = serde_json::to_value(&capabilities)
        .map_err(|err| AppError::Internal(anyhow::anyhow!("capabilities: {err}")))?;
    let guard = input.management_guard.unwrap_or_default();
    let guard_json = serde_json::to_value(&guard)
        .map_err(|err| AppError::Internal(anyhow::anyhow!("management_guard: {err}")))?;
    let coexistence = input.coexistence_mode.unwrap_or_default();

    let txn = begin_write(&ctx.db).await?;
    let inserted = firewall_targets::ActiveModel {
        name: Set(input.name.trim().to_owned()),
        target_kind: Set(input.target_kind.as_str().to_owned()),
        driver_kind: Set(input.driver_kind.as_str().to_owned()),
        probe_id: Set(input.probe_id),
        device_id: Set(device_id),
        site_id: Set(site_id),
        enabled: Set(true),
        coexistence_mode: Set(coexistence_as_str(coexistence).to_owned()),
        management_guard_json: Set(guard_json),
        desired_revision_id: Set(None),
        applied_revision_id: Set(None),
        pending_revision_id: Set(None),
        observed_state_hash: Set(None),
        drift_status: Set("unmanaged".to_owned()),
        last_inspected_at: Set(None),
        pending_tx_id: Set(None),
        pending_confirm_deadline: Set(None),
        capabilities_json: Set(Some(capabilities_json)),
        unmanaged_warning_json: Set(None),
        created_at: Set(now.into()),
        updated_at: Set(now.into()),
        ..Default::default()
    }
    .insert(&txn)
    .await?;
    txn.commit().await?;

    sync_traffic_target(ctx, &inserted).await;

    let summary = build_summary(ctx, &inserted, true, now).await?;
    sse::publish_target_updated(ctx, summary.clone()).await;
    Ok(summary)
}

/// Atualiza metadados, modo de coexistência ou `ManagementGuard` de um alvo.
///
/// # Errors
///
/// `NotFound` se o alvo não existir; `Validation` (422) se tentar desligar o
/// `ManagementGuard` sem confirmar digitando o nome exato do alvo.
pub async fn update_target(
    ctx: &AppContext,
    target_id: i64,
    input: UpdateTargetInput,
    now: DateTime<Utc>,
) -> AppResult<FirewallTargetSummary> {
    let existing = find_target(&ctx.db, target_id).await?;

    if let Some(ref guard) = input.management_guard {
        validate_management_guard_change(
            guard,
            &existing.name,
            input.confirm_disable_guard_target_name.as_deref(),
        )?;
    }

    let txn = begin_write(&ctx.db).await?;
    let row = find_target(&txn, target_id).await?;
    let mut active: firewall_targets::ActiveModel = row.into();

    if let Some(name) = input.name {
        let trimmed = name.trim();
        if trimmed.is_empty() || trimmed.len() > 120 {
            return Err(AppError::validation(
                "Nome do alvo de firewall deve ter entre 1 e 120 caracteres.",
            ));
        }
        active.name = Set(trimmed.to_owned());
    }
    if let Some(enabled) = input.enabled {
        active.enabled = Set(enabled);
    }
    if let Some(mode) = input.coexistence_mode {
        active.coexistence_mode = Set(coexistence_as_str(mode).to_owned());
    }
    if let Some(guard) = input.management_guard {
        let guard_json = serde_json::to_value(&guard)
            .map_err(|err| AppError::Internal(anyhow::anyhow!("management_guard: {err}")))?;
        active.management_guard_json = Set(guard_json);
    }
    active.updated_at = Set(now.into());
    let updated = active.update(&txn).await?;
    txn.commit().await?;

    sync_traffic_target(ctx, &updated).await;

    let summary = build_summary(ctx, &updated, true, now).await?;
    sse::publish_target_updated(ctx, summary.clone()).await;
    Ok(summary)
}

/// Remove um alvo gerenciado (revisões, quick-blocks e telemetria saem em `CASCADE`).
///
/// # Errors
///
/// `NotFound` se o alvo não existir; `Conflict` se houver `commit-confirm` pendente.
pub async fn delete_target(ctx: &AppContext, target_id: i64, now: DateTime<Utc>) -> AppResult<()> {
    let locks = crate::services::apply::TargetApplyLocks::from_context(ctx);
    let _target_lock = locks.try_lock_target(target_id).ok_or_else(|| {
        AppError::conflict(
            "Já existe uma aplicação ou operação de firewall em andamento para este alvo. Aguarde antes de removê-lo.",
        )
    })?;

    let existing = find_target(&ctx.db, target_id).await?;
    if existing.pending_tx_id.is_some() {
        return Err(AppError::conflict(
            "Confirme ou reverta a transação pendente antes de remover este alvo.",
        ));
    }

    let txn = begin_write(&ctx.db).await?;
    firewall_targets::Entity::delete_by_id(target_id)
        .exec(&txn)
        .await?;
    txn.commit().await?;

    locks.remove_target(target_id);
    remove_traffic_target(ctx, target_id);
    crate::services::plan::forget_observed_snapshot(ctx, target_id);
    sse::forget_apply_progress(ctx, target_id);
    close_drift_alert(ctx, target_id, "Alvo de firewall removido").await;
    if let Ok(all) = list_targets(ctx, true, now).await {
        sse::publish_snapshot(ctx, all);
    }
    Ok(())
}

/// Verifica prontidão, capacidades, coexistência e netns isolado no alvo (`POST .../probe`).
///
/// # Errors
///
/// `NotFound` se o alvo não existir; propaga erro de transporte.
pub async fn probe_target(
    ctx: &AppContext,
    target_id: i64,
    now: DateTime<Utc>,
) -> AppResult<FirewallProbeReport> {
    let target = find_target(&ctx.db, target_id).await?;
    let driver_kind = parse_driver_kind(&target.driver_kind)?;
    let driver = driver_for(driver_kind);
    let handle = build_target_handle(ctx, &target, DeviceSshMode::Interactive)?;

    let report = match parse_target_kind(&target.target_kind)? {
        TargetKind::LinuxAgent => {
            let caller = handle
                .agent
                .as_ref()
                .ok_or_else(|| AppError::service_unavailable("Canal do agente indisponível."))?;
            let raw = caller
                .call(FirewallCall::ProbeEnvironment, PROBE_TIMEOUT_MS)
                .await?;
            parse_linux_probe_report(&raw, driver.capabilities())
        }
        TargetKind::OpenwrtDevice | TargetKind::MikrotikDevice => {
            let raw = driver.inspect(&handle).await?;
            let observed = driver.parse_observed(&raw)?;
            let diagnostics: Vec<String> = observed
                .diagnostics
                .iter()
                .map(|d| format!("{:?}: {}", d.code, d.message))
                .collect();
            let has_blocker = observed
                .diagnostics
                .iter()
                .any(|d| d.severity == crate::driver::DiagnosticSeverity::Blocker);
            FirewallProbeReport {
                ready: !has_blocker,
                capabilities: driver.capabilities(),
                detected_managers: observed
                    .unmanaged_detected
                    .iter()
                    .map(|u| u.manager.clone())
                    .collect(),
                interfaces: raw.environment.interfaces,
                diagnostics,
                in_container_isolated_netns: false,
                missing_cap_net_admin: false,
                message: if has_blocker {
                    Some("Foram encontrados bloqueios de compatibilidade no equipamento.".into())
                } else {
                    Some("Equipamento pronto para gerenciamento de firewall.".into())
                },
            }
        }
    };

    let warning = if report.in_container_isolated_netns {
        Some(FirewallUnmanagedWarningView {
            code: "agent_isolated_netns".into(),
            message: "Agente rodando em container com namespace de rede isolado. Use binário nativo systemd com CAP_NET_ADMIN ou container opt-in com network_mode: host.".into(),
            manager: None,
            severity: "blocker".into(),
        })
    } else if report.missing_cap_net_admin {
        Some(FirewallUnmanagedWarningView {
            code: "agent_missing_cap_net_admin".into(),
            message: "Agente sem CAP_NET_ADMIN para operar nftables no host.".into(),
            manager: None,
            severity: "blocker".into(),
        })
    } else {
        report
            .detected_managers
            .first()
            .map(|first_mgr| FirewallUnmanagedWarningView {
                code: "coexistence_manager_active".into(),
                message: format!("Gerenciador pré-existente detectado: {first_mgr}."),
                manager: Some(first_mgr.clone()),
                severity: "warning".into(),
            })
    };

    let txn = begin_write(&ctx.db).await?;
    let row = find_target(&txn, target_id).await?;
    let mut active: firewall_targets::ActiveModel = row.into();
    active.capabilities_json = Set(serde_json::to_value(&report.capabilities).ok());
    active.unmanaged_warning_json = Set(warning.and_then(|w| serde_json::to_value(w).ok()));
    active.updated_at = Set(now.into());
    active.update(&txn).await?;
    txn.commit().await?;

    Ok(report)
}

fn parse_linux_probe_report(
    raw: &serde_json::Value,
    capabilities: DriverCapabilities,
) -> FirewallProbeReport {
    let isolated_netns = raw
        .get("isolatedNetns")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let has_cap_net_admin = raw
        .get("hasCapNetAdmin")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(true);
    let nft_available = raw
        .get("nftAvailable")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or_else(|| {
            raw.get("firewallBackendVersion")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|v| !v.trim().is_empty())
        });

    let detected_managers: Vec<String> = raw
        .get("activeManagers")
        .and_then(serde_json::Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();

    let interfaces: Vec<String> = raw
        .get("interfaces")
        .and_then(serde_json::Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();

    let mut diagnostics = Vec::new();
    if isolated_netns {
        diagnostics.push("agent_isolated_netns".into());
    }
    if !has_cap_net_admin {
        diagnostics.push("agent_missing_cap_net_admin".into());
    }
    if !nft_available {
        diagnostics.push("nft_missing".into());
    }

    let ready = nft_available && has_cap_net_admin && !isolated_netns;
    let message = if isolated_netns {
        Some("Agente em container bridge isolado: instale via systemd com AmbientCapabilities=CAP_NET_ADMIN ou use network_mode: host.".into())
    } else if !has_cap_net_admin {
        Some("Agente sem CAP_NET_ADMIN para executar nftables.".into())
    } else if !nft_available {
        Some("Binário `nft` (nftables) não encontrado no host.".into())
    } else {
        Some("Servidor Linux pronto para gerenciamento via nftables.".into())
    };

    FirewallProbeReport {
        ready,
        capabilities,
        detected_managers,
        interfaces,
        diagnostics,
        in_container_isolated_netns: isolated_netns,
        missing_cap_net_admin: !has_cap_net_admin,
        message,
    }
}

/// Coleta o estado vivo do alvo (`POST .../inspect`), atualiza drift e avisa SSE.
///
/// # Errors
///
/// `NotFound` se o alvo não existir; propaga erro de transporte/parsing.
pub async fn inspect_target(
    ctx: &AppContext,
    target_id: i64,
    ssh_mode: DeviceSshMode,
    is_admin: bool,
    now: DateTime<Utc>,
) -> AppResult<FirewallInspectResponse> {
    let target = find_target(&ctx.db, target_id).await?;
    let driver_kind = parse_driver_kind(&target.driver_kind)?;
    let driver = driver_for(driver_kind);
    let handle = build_target_handle(ctx, &target, ssh_mode)?;

    let raw = driver.inspect(&handle).await?;
    let mut observed = driver.parse_observed(&raw)?;
    if target.pending_tx_id.is_none() {
        crate::services::plan::cache_observed_snapshot(
            ctx,
            target.id,
            observed.clone(),
            raw.environment.clone(),
        );
    }

    let applied = revisions::load_applied_revision(&ctx.db, &target).await?;
    let (drift_status, expected_info) = match &applied {
        Some((rev, applied_canonical)) => {
            // Compara contra o hash específico do driver salvo no apply/confirm (`appliedStateHash`),
            // nunca contra `rev.canonical_hash` (que é SHA-256 do JSON canônico).
            let expected_state_hash = rev
                .diff_summary_json
                .as_ref()
                .and_then(|v| v.get("appliedStateHash"))
                .and_then(serde_json::Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .or_else(|| target.observed_state_hash.clone())
                .unwrap_or_else(|| rev.canonical_hash.clone());
            let diff = compute_drift_diff(
                applied_canonical,
                &observed.canonical,
                &expected_state_hash,
                &observed.state_hash,
            );
            let drifted = diff.has_drift || expected_state_hash != observed.state_hash;
            observed.drift_diff = diff;
            (
                if drifted { "drift" } else { "synced" },
                Some((
                    expected_state_hash,
                    applied_canonical.defaults.input,
                    applied_canonical.management_guard.enabled,
                )),
            )
        }
        None => ("unmanaged", None),
    };

    let warning = build_unmanaged_warning(&observed);

    let txn = begin_write(&ctx.db).await?;
    let row = find_target(&txn, target_id).await?;
    let has_pending_tx = row.pending_tx_id.is_some();
    let mut active: firewall_targets::ActiveModel = row.into();
    // Durante `commit-confirm` pendente, preserva `observed_state_hash` e
    // `drift_status` confirmados anteriormente para que um rollback posterior
    // não deixe o alvo preso com o hash temporário descartado.
    if !has_pending_tx {
        active.observed_state_hash = Set(Some(observed.state_hash.clone()));
        active.drift_status = Set(drift_status.to_owned());
    }
    active.last_inspected_at = Set(Some(now.into()));
    active.unmanaged_warning_json = Set(warning.and_then(|w| serde_json::to_value(w).ok()));
    active.updated_at = Set(now.into());
    let updated = active.update(&txn).await?;
    txn.commit().await?;

    // Avalia detector de drift e envia ao motor de alertas existente (melhor esforço).
    if let Some((exp_hash, expected_input_policy, expected_guard_enabled)) = expected_info {
        let current_status = if updated.pending_tx_id.is_some() {
            FirewallTargetStatus::PendingConfirm
        } else if drift_status == "drift" {
            FirewallTargetStatus::Drift
        } else {
            FirewallTargetStatus::Synced
        };
        let engine = DetectionEngine::from_context(ctx);
        if let Some(finding) = config_drift::evaluate_drift(
            &DriftCheckInput {
                target_id: updated.id,
                target_name: &updated.name,
                site_id: updated.site_id,
                device_id: updated.device_id,
                current_status,
                expected_state_hash: &exp_hash,
                expected_input_policy,
                expected_guard_enabled,
                observed: &observed,
            },
            engine.memory(),
            now,
        ) {
            if let Err(err) = engine.deliver_findings(ctx, &[finding]).await {
                tracing::warn!(%err, target_id, "falha ao entregar achado de drift ao motor de alertas");
            }
        }
    }

    let summary = build_summary(ctx, &updated, is_admin, now).await?;
    sse::publish_target_updated(ctx, summary.clone()).await;

    Ok(FirewallInspectResponse {
        target: summary,
        observed,
    })
}

/// Importa o estado observado no alvo como novo rascunho canônico (`POST .../import`).
///
/// # Errors
///
/// `NotFound` se o alvo não existir; propaga erro de transporte/importação.
pub async fn import_target(
    ctx: &AppContext,
    target_id: i64,
    input: crate::views::ImportTargetInput,
    user_id: Option<i64>,
    now: DateTime<Utc>,
) -> AppResult<FirewallImportResponse> {
    let target = find_target(&ctx.db, target_id).await?;
    let driver_kind = parse_driver_kind(&target.driver_kind)?;
    let driver = driver_for(driver_kind);
    let handle = build_target_handle(ctx, &target, DeviceSshMode::Interactive)?;

    let raw = driver.inspect(&handle).await?;
    let observed = driver.parse_observed(&raw)?;
    crate::services::plan::cache_observed_snapshot(
        ctx,
        target.id,
        observed.clone(),
        raw.environment.clone(),
    );
    let guard: ManagementGuard =
        serde_json::from_value(target.management_guard_json.clone()).unwrap_or_default();

    let mut report = driver.import_ruleset(
        &observed,
        &ImportOptions {
            include_unmanaged_rules: input.include_unmanaged_rules,
            preserve_existing_zones: input.preserve_existing_zones,
            management_guard_cidrs: guard.preserve_management_cidrs.clone(),
        },
    )?;

    // Importar estado existente jamais deve desativar silenciosamente o anti-lockout do alvo.
    if guard.enabled && !report.canonical.management_guard.enabled {
        report.canonical.management_guard.enabled = true;
        if report
            .canonical
            .management_guard
            .preserve_ssh_ports
            .is_empty()
        {
            report.canonical.management_guard.preserve_ssh_ports = guard.preserve_ssh_ports;
        }
        if report
            .canonical
            .management_guard
            .preserve_management_cidrs
            .is_empty()
        {
            report.canonical.management_guard.preserve_management_cidrs =
                guard.preserve_management_cidrs;
        }
    }

    let note = input
        .change_note
        .as_deref()
        .unwrap_or("Importado do estado atual do equipamento");

    let (revision, _) = revisions::insert_revision(
        &ctx.db,
        target_id,
        RevisionStatus::Draft,
        &report.canonical,
        None,
        None,
        Some(note),
        user_id,
        None,
        now,
        true,
    )
    .await?;

    // Atualiza o hash observado (exceto durante commit-confirm pendente) e faz
    // bootstrap das portas já expostas em WAN.
    let txn = begin_write(&ctx.db).await?;
    let row = find_target(&txn, target_id).await?;
    let has_pending_tx = row.pending_tx_id.is_some();
    let mut active: firewall_targets::ActiveModel = row.into();
    if !has_pending_tx {
        active.observed_state_hash = Set(Some(observed.state_hash.clone()));
    }
    active.last_inspected_at = Set(Some(now.into()));
    active.updated_at = Set(now.into());
    let updated = active.update(&txn).await?;
    txn.commit().await?;

    let _ = known_services::bootstrap_imported_ports(
        &ctx.db,
        target_id,
        &observed.exposed_wan_ports,
        now,
    )
    .await;

    sync_traffic_target(ctx, &updated).await;

    let summary = build_summary(ctx, &updated, true, now).await?;
    sse::publish_target_updated(ctx, summary).await;

    Ok(FirewallImportResponse {
        revision_id: revision.id,
        version: revision.version,
        canonical: report.canonical,
        items: report.items,
        warnings: report.warnings,
        source_state_hash: report.source_state_hash,
    })
}

fn build_unmanaged_warning(observed: &ObservedState) -> Option<FirewallUnmanagedWarningView> {
    if let Some(blocker) = observed
        .diagnostics
        .iter()
        .find(|d| d.severity == crate::driver::DiagnosticSeverity::Blocker)
    {
        return Some(FirewallUnmanagedWarningView {
            code: serde_json::to_value(blocker.code)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_else(|| "blocker".into()),
            message: blocker.message.clone(),
            manager: None,
            severity: "blocker".into(),
        });
    }
    observed
        .unmanaged_detected
        .iter()
        .find(|u| u.active)
        .map(|u| FirewallUnmanagedWarningView {
            code: "coexistence_manager_active".into(),
            message: u.summary.clone(),
            manager: Some(u.manager.clone()),
            severity: "warning".into(),
        })
}

/// Mapa rápido `target_id -> nome` para logs e resumos.
#[allow(dead_code)]
pub async fn target_names<C: ConnectionTrait>(db: &C) -> AppResult<HashMap<i64, String>> {
    let rows = firewall_targets::Entity::find().all(db).await?;
    Ok(rows.into_iter().map(|r| (r.id, r.name)).collect())
}
