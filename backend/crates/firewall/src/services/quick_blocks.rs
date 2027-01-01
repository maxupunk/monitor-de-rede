//! Serviço de bloqueios rápidos de emergência (*quick blocks*, F2 — ADR 036).
//!
//! - Exclusivo de `admin` (RBAC na borda + política de rotas).
//! - Validação anti-lockout rigorosa (`422`) contra IP da sessão atual,
//!   `ManagementGuard`, faixas da VPN, IP do próprio equipamento, loopback,
//!   multicast, link-local e máscaras amplas demais (`< /16` v4 ou `< /48` v6).
//! - Persistência com `begin_write`, despacho pelo registry único de drivers
//!   e expiração periódica no líder.

use std::{collections::HashMap, net::IpAddr};

use chrono::{DateTime, Duration, Utc};
use loco_rs::app::AppContext;
use netmonitor_core::{
    devices::access::DeviceSshMode,
    models::_entities::{
        alert_events, devices, firewall_quick_blocks, networks, probes, users, vpn_peers,
        vpn_servers,
    },
    shared::{
        errors::{AppError, AppResult},
        transaction::begin_write,
    },
};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set};

use crate::{
    driver::{registry::driver_for, QuickBlockEntry, QuickBlockRef},
    model::{
        AgentFirewallPermission, IpFamily, ManagementGuard, QuickBlockDirection, QuickBlockStatus,
        TargetKind,
    },
    services::{
        anti_lockout, sse, targets,
        transport::{
            build_target_handle, has_test_handle_override, inspect_agent_permission,
            parse_driver_kind, parse_target_kind,
        },
    },
    views::{CreateQuickBlockInput, FirewallQuickBlockView},
};

/// Lista todos os bloqueios rápidos de um alvo (mais recentes primeiro).
///
/// # Errors
///
/// `NotFound` se o alvo não existir; propaga erro de banco.
pub async fn list_quick_blocks(
    db: &sea_orm::DatabaseConnection,
    target_id: i64,
) -> AppResult<Vec<FirewallQuickBlockView>> {
    let _ = targets::find_target(db, target_id).await?;
    let rows = firewall_quick_blocks::Entity::find()
        .filter(firewall_quick_blocks::Column::TargetId.eq(target_id))
        .order_by_desc(firewall_quick_blocks::Column::CreatedAt)
        .all(db)
        .await?;
    let user_names = load_user_names(db, &rows).await?;
    Ok(rows
        .into_iter()
        .map(|row| to_view(row, &user_names))
        .collect())
}

/// Cria e aplica um bloqueio rápido de emergência em um alvo de firewall.
///
/// # Errors
///
/// - `403 Forbidden`: agente sem permissão `firewall`.
/// - `404 NotFound`: alvo inexistente.
/// - `409 Conflict`: já existe bloqueio ativo idêntico neste alvo/direção.
/// - `422 Validation`: CIDR inválido, TTL inválido ou violação anti-lockout.
pub async fn create_quick_block(
    ctx: &AppContext,
    target_id: i64,
    input: CreateQuickBlockInput,
    requester_ip: Option<IpAddr>,
    user_id: Option<i64>,
    now: DateTime<Utc>,
) -> AppResult<FirewallQuickBlockView> {
    let target = targets::find_target(&ctx.db, target_id).await?;
    if !target.enabled {
        return Err(AppError::validation(
            "Alvo de firewall está desativado. Ative-o antes de aplicar bloqueios rápidos.",
        ));
    }

    if let Some(ttl) = input.ttl_secs {
        if ttl == 0 {
            return Err(AppError::validation(
                "ttlSecs deve ser maior que zero (ou omitido para bloqueio permanente).",
            ));
        }
    }

    let driver_kind = parse_driver_kind(&target.driver_kind)?;
    let driver = driver_for(driver_kind);

    ensure_agent_write_permission(ctx, &target)?;

    let protected = collect_protected_addresses(&ctx.db, &target, requester_ip).await?;
    let normalized = anti_lockout::validate_quick_block_safety(&input.cidr, &protected)?;
    let normalized_cidr = normalized.cidr;
    let family = normalized.family;

    if let Some(alert_id) = input.source_alert_id {
        let exists = alert_events::Entity::find_by_id(alert_id)
            .one(&ctx.db)
            .await?;
        if exists.is_none() {
            return Err(AppError::not_found(
                "Alerta de origem (`sourceAlertId`) não encontrado.",
            ));
        }
    }

    let direction_str = direction_as_str(input.direction);
    let existing = firewall_quick_blocks::Entity::find()
        .filter(firewall_quick_blocks::Column::TargetId.eq(target.id))
        .filter(firewall_quick_blocks::Column::Cidr.eq(&normalized_cidr))
        .filter(firewall_quick_blocks::Column::Direction.eq(direction_str))
        .filter(firewall_quick_blocks::Column::Status.is_in(["active", "applying"]))
        .one(&ctx.db)
        .await?;
    if existing.is_some() {
        return Err(AppError::conflict(format!(
            "Já existe um bloqueio rápido ativo ou em aplicação para {normalized_cidr} ({direction_str}) neste alvo."
        )));
    }

    let expires_at = input
        .ttl_secs
        .map(|secs| now + Duration::seconds(i64::from(secs)));
    let reason = input
        .reason
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    // Constrói o handle de transporte ANTES de inserir `status = "applying"`,
    // evitando que erros de canal/agente indisponível deixem a linha presa em
    // `"applying"` bloqueando novas tentativas com 409 permanente.
    let handle = build_target_handle(ctx, &target, DeviceSshMode::Interactive)?;

    let inserted = {
        let txn = begin_write(&ctx.db).await?;
        let model = firewall_quick_blocks::ActiveModel {
            target_id: Set(target.id),
            cidr: Set(normalized_cidr.clone()),
            family: Set(family_as_str(family).to_owned()),
            direction: Set(direction_str.to_owned()),
            reason: Set(reason.clone()),
            source_alert_id: Set(input.source_alert_id),
            status: Set("applying".to_owned()),
            expires_at: Set(expires_at.map(Into::into)),
            created_by: Set(user_id),
            revoked_at: Set(None),
            revoked_by: Set(None),
            created_at: Set(now.into()),
            ..Default::default()
        }
        .insert(&txn)
        .await?;
        txn.commit().await?;
        model
    };

    let entry = QuickBlockEntry {
        block_id: inserted.id,
        cidr: normalized_cidr,
        family,
        direction: input.direction,
        timeout_secs: input.ttl_secs,
        reason,
    };

    let final_row = match driver.quick_block(&handle, &entry).await {
        Ok(_receipt) => {
            let txn = begin_write(&ctx.db).await?;
            let mut active: firewall_quick_blocks::ActiveModel = inserted.into();
            active.status = Set("active".to_owned());
            let saved = active.update(&txn).await?;
            txn.commit().await?;
            saved
        }
        Err(err) => {
            if let Ok(txn) = begin_write(&ctx.db).await {
                let mut active: firewall_quick_blocks::ActiveModel = inserted.into();
                active.status = Set("failed".to_owned());
                let _ = active.update(&txn).await;
                let _ = txn.commit().await;
            }
            return Err(err);
        }
    };

    if let Some(alert_id) = input.source_alert_id {
        annotate_alert_mitigated(&ctx.db, alert_id, final_row.id).await;
    }

    if let Ok(summary) = targets::build_summary(ctx, &target, true, now).await {
        sse::publish_target_updated(ctx, summary).await;
    }

    let user_names = load_user_names(&ctx.db, std::slice::from_ref(&final_row)).await?;
    Ok(to_view(final_row, &user_names))
}

/// Revoga um bloqueio rápido existente (`DELETE .../quick-blocks/{block_id}`).
///
/// # Errors
///
/// `404` se alvo ou bloqueio não existir; propaga erro do driver/banco.
pub async fn revoke_quick_block(
    ctx: &AppContext,
    target_id: i64,
    block_id: i64,
    user_id: Option<i64>,
    now: DateTime<Utc>,
) -> AppResult<FirewallQuickBlockView> {
    let target = targets::find_target(&ctx.db, target_id).await?;
    let block = firewall_quick_blocks::Entity::find_by_id(block_id)
        .filter(firewall_quick_blocks::Column::TargetId.eq(target.id))
        .one(&ctx.db)
        .await?
        .ok_or_else(|| AppError::not_found("Bloqueio rápido não encontrado."))?;

    if block.status != "active" {
        let user_names = load_user_names(&ctx.db, std::slice::from_ref(&block)).await?;
        return Ok(to_view(block, &user_names));
    }

    ensure_agent_write_permission(ctx, &target)?;

    let driver_kind = parse_driver_kind(&target.driver_kind)?;
    let driver = driver_for(driver_kind);
    let handle = build_target_handle(ctx, &target, DeviceSshMode::Interactive)?;
    let reference = QuickBlockRef {
        block_id: block.id,
        cidr: block.cidr.clone(),
        family: parse_family(&block.family),
        direction: parse_direction(&block.direction),
    };
    driver.quick_unblock(&handle, &reference).await?;

    let updated = {
        let txn = begin_write(&ctx.db).await?;
        let mut active: firewall_quick_blocks::ActiveModel = block.into();
        active.status = Set("revoked".to_owned());
        active.revoked_at = Set(Some(now.into()));
        active.revoked_by = Set(user_id);
        let saved = active.update(&txn).await?;
        txn.commit().await?;
        saved
    };

    if let Ok(summary) = targets::build_summary(ctx, &target, true, now).await {
        sse::publish_target_updated(ctx, summary).await;
    }

    let user_names = load_user_names(&ctx.db, std::slice::from_ref(&updated)).await?;
    Ok(to_view(updated, &user_names))
}

/// Expira bloqueios rápidos vencidos (`expires_at <= now`) em lote (rotina no líder).
///
/// # Errors
///
/// Propaga erro de banco.
pub async fn expire_due_quick_blocks(ctx: &AppContext, now: DateTime<Utc>) -> AppResult<usize> {
    // Limpa linhas presas em `"applying"` há mais de 5 min (ex.: crash do processo
    // durante `driver.quick_block`) para nunca travar o CIDR com 409 permanente.
    let stale_applying_cutoff = (now - Duration::minutes(5)).fixed_offset();
    let stale_applying = firewall_quick_blocks::Entity::find()
        .filter(firewall_quick_blocks::Column::Status.eq("applying"))
        .filter(firewall_quick_blocks::Column::CreatedAt.lte(stale_applying_cutoff))
        .all(&ctx.db)
        .await?;
    for stuck in stale_applying {
        if let Ok(txn) = begin_write(&ctx.db).await {
            let mut active: firewall_quick_blocks::ActiveModel = stuck.into();
            active.status = Set("failed".to_owned());
            let _ = active.update(&txn).await;
            let _ = txn.commit().await;
        }
    }

    let due = firewall_quick_blocks::Entity::find()
        .filter(firewall_quick_blocks::Column::Status.eq("active"))
        .filter(firewall_quick_blocks::Column::ExpiresAt.lte(now.fixed_offset()))
        .all(&ctx.db)
        .await?;

    let mut expired_count = 0usize;
    for block in due {
        if let Ok(target) = targets::find_target(&ctx.db, block.target_id).await {
            if let Ok(driver_kind) = parse_driver_kind(&target.driver_kind) {
                if let Ok(handle) =
                    build_target_handle(ctx, &target, DeviceSshMode::BackgroundKeyOnly)
                {
                    let reference = QuickBlockRef {
                        block_id: block.id,
                        cidr: block.cidr.clone(),
                        family: parse_family(&block.family),
                        direction: parse_direction(&block.direction),
                    };
                    if let Err(err) = driver_for(driver_kind)
                        .quick_unblock(&handle, &reference)
                        .await
                    {
                        tracing::debug!(
                            block_id = block.id,
                            target_id = target.id,
                            %err,
                            "quick_unblock na expiração falhou (pode já ter expirado nativamente no equipamento)"
                        );
                    }
                }
            }
            if let Ok(txn) = begin_write(&ctx.db).await {
                let mut active: firewall_quick_blocks::ActiveModel = block.into();
                active.status = Set("expired".to_owned());
                active.revoked_at = Set(Some(now.into()));
                let _ = active.update(&txn).await;
                let _ = txn.commit().await;
                expired_count += 1;
            }
            if let Ok(summary) = targets::build_summary(ctx, &target, true, now).await {
                sse::publish_target_updated(ctx, summary).await;
            }
        }
    }

    Ok(expired_count)
}

fn ensure_agent_write_permission(
    ctx: &AppContext,
    target: &netmonitor_core::models::_entities::firewall_targets::Model,
) -> AppResult<()> {
    if parse_target_kind(&target.target_kind)? == TargetKind::LinuxAgent
        && !has_test_handle_override(ctx, target)
    {
        if let Some(probe_id) = target.probe_id {
            let live = inspect_agent_permission(ctx, probe_id);
            if live.online {
                match live.permission {
                    AgentFirewallPermission::Read => {
                        return Err(AppError::forbidden(
                            "O agente remoto possui apenas permissão de leitura (firewall_read). Habilite `firewall` em AGENT_ALLOW.",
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
    Ok(())
}

async fn collect_protected_addresses(
    db: &sea_orm::DatabaseConnection,
    target: &netmonitor_core::models::_entities::firewall_targets::Model,
    requester_ip: Option<IpAddr>,
) -> AppResult<anti_lockout::ProtectedAddresses> {
    let guard: ManagementGuard =
        serde_json::from_value(target.management_guard_json.clone()).unwrap_or_default();
    let management_cidrs = guard.preserve_management_cidrs;
    let mut infrastructure_cidrs = Vec::new();

    let mut resolved_device_id = target.device_id;
    if resolved_device_id.is_none() {
        if let Some(pid) = target.probe_id {
            if let Some(probe) = probes::Entity::find_by_id(pid).one(db).await? {
                resolved_device_id = probe.device_id;
            }
        }
    }
    if let Some(device_id) = resolved_device_id {
        if let Some(dev) = devices::Entity::find_by_id(device_id).one(db).await? {
            if let Some(ip) = dev.ip_address.filter(|s| !s.trim().is_empty()) {
                infrastructure_cidrs.push(ip);
            }
            if let Some(syslog_addr) = dev.syslog_server_address.filter(|s| !s.trim().is_empty()) {
                infrastructure_cidrs.push(syslog_addr);
            }
        }
    }

    // Protege o(s) dispositivo(s) do próprio sistema NetMonitor (central).
    for sys_dev in devices::Entity::find()
        .filter(devices::Column::SystemKey.is_not_null())
        .all(db)
        .await?
    {
        if let Some(ip) = sys_dev.ip_address.filter(|s| !s.trim().is_empty()) {
            infrastructure_cidrs.push(ip);
        }
    }

    // Tabelas da área opcional VPN (ADR 017): consulta resiliente quando a área
    // não tem schema montado (ex.: testes isolados do crate `firewall`).
    if let Ok(vpn_server_rows) = vpn_servers::Entity::find().all(db).await {
        let vpn_network_ids: Vec<i64> = vpn_server_rows.iter().map(|s| s.network_id).collect();
        for srv in &vpn_server_rows {
            if let Some(endpoint) = srv
                .public_endpoint
                .as_ref()
                .filter(|s| !s.trim().is_empty())
            {
                infrastructure_cidrs.push(endpoint.clone());
            }
        }
        if !vpn_network_ids.is_empty() {
            if let Ok(nets) = networks::Entity::find()
                .filter(networks::Column::Id.is_in(vpn_network_ids))
                .all(db)
                .await
            {
                for net in nets {
                    if !net.cidr.trim().is_empty() {
                        infrastructure_cidrs.push(net.cidr);
                    }
                }
            }
        }
    }

    if let Ok(peers) = vpn_peers::Entity::find().all(db).await {
        let peer_device_ids: Vec<i64> = peers.into_iter().map(|p| p.device_id).collect();
        if !peer_device_ids.is_empty() {
            if let Ok(devs) = devices::Entity::find()
                .filter(devices::Column::Id.is_in(peer_device_ids))
                .all(db)
                .await
            {
                for dev in devs {
                    if let Some(ip) = dev.ip_address.filter(|s| !s.trim().is_empty()) {
                        infrastructure_cidrs.push(ip);
                    }
                }
            }
        }
    }

    Ok(anti_lockout::ProtectedAddresses {
        requester_ip,
        management_cidrs,
        infrastructure_cidrs,
    })
}

async fn annotate_alert_mitigated(db: &sea_orm::DatabaseConnection, alert_id: i64, block_id: i64) {
    if let Ok(txn) = begin_write(db).await {
        if let Ok(Some(ev)) = alert_events::Entity::find_by_id(alert_id).one(&txn).await {
            let mut data = ev
                .data
                .clone()
                .unwrap_or_else(|| serde_json::Value::Object(serde_json::Map::new()));
            if let Some(map) = data.as_object_mut() {
                map.insert("mitigatedByBlockId".into(), serde_json::json!(block_id));
            }
            let mut active: alert_events::ActiveModel = ev.into();
            active.data = Set(Some(data));
            let _ = active.update(&txn).await;
            let _ = txn.commit().await;
        }
    }
}

async fn load_user_names(
    db: &sea_orm::DatabaseConnection,
    rows: &[firewall_quick_blocks::Model],
) -> AppResult<HashMap<i64, String>> {
    let mut ids: Vec<i64> = rows.iter().filter_map(|r| r.created_by).collect();
    ids.sort_unstable();
    ids.dedup();
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let found = users::Entity::find()
        .filter(users::Column::Id.is_in(ids))
        .all(db)
        .await?;
    Ok(found.into_iter().map(|u| (u.id, u.name)).collect())
}

fn to_view(
    m: firewall_quick_blocks::Model,
    user_names: &HashMap<i64, String>,
) -> FirewallQuickBlockView {
    FirewallQuickBlockView {
        id: m.id,
        target_id: m.target_id,
        cidr: m.cidr,
        family: m.family,
        direction: parse_direction(&m.direction),
        reason: m.reason,
        source_alert_id: m.source_alert_id,
        expires_at: m.expires_at.map(|ts| ts.with_timezone(&Utc)),
        status: parse_status(&m.status),
        created_by_name: m.created_by.and_then(|id| user_names.get(&id).cloned()),
        created_at: m.created_at.with_timezone(&Utc),
        revoked_at: m.revoked_at.map(|ts| ts.with_timezone(&Utc)),
    }
}

const fn family_as_str(family: IpFamily) -> &'static str {
    match family {
        IpFamily::Ipv4 => "ipv4",
        IpFamily::Ipv6 => "ipv6",
        IpFamily::Any => "any",
    }
}

fn parse_family(raw: &str) -> IpFamily {
    match raw {
        "ipv6" => IpFamily::Ipv6,
        "any" => IpFamily::Any,
        _ => IpFamily::Ipv4,
    }
}

const fn direction_as_str(dir: QuickBlockDirection) -> &'static str {
    match dir {
        QuickBlockDirection::Ingress => "ingress",
        QuickBlockDirection::Egress => "egress",
    }
}

fn parse_direction(raw: &str) -> QuickBlockDirection {
    match raw {
        "egress" => QuickBlockDirection::Egress,
        _ => QuickBlockDirection::Ingress,
    }
}

fn parse_status(raw: &str) -> QuickBlockStatus {
    match raw {
        "applying" => QuickBlockStatus::Applying,
        "active" => QuickBlockStatus::Active,
        "revoked" => QuickBlockStatus::Revoked,
        "expired" => QuickBlockStatus::Expired,
        _ => QuickBlockStatus::Failed,
    }
}
