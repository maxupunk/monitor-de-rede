//! Observa o estado das interfaces coletadas via SNMP (§8.2).
//!
//! O serviço não decide o que é alerta: publica os fatos no feed em tempo real
//! e entrega o mesmo conjunto ao motor de alertas. Políticas como "downgrade de
//! negociação é um aviso" vivem em "Regras Configuradas" (catálogo
//! `interface_speed_downgrade`), podendo ser ajustadas ou desligadas pelo
//! operador sem alterar código.

use std::collections::{BTreeMap, HashSet};

use chrono::{DateTime, Duration, Utc};
use loco_rs::app::AppContext;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use serde_json::{json, Value};

use crate::central::Central;
use netmonitor_core::{
    alerts::{
        contracts::{AlertEvaluationContext, AlertEvaluationScope, AlertScopeKey},
        datasets::interface_state::{self, InterfaceFacts},
        fields,
    },
    events::EventBus,
    models::{_entities::alert_events, device_interfaces, devices},
    monitoring::link_speed::format_speed,
    shared::errors::AppResult,
};

/// Avalia o que mudou na interface desde a coleta anterior.
///
/// # Errors
///
/// Propaga erro do banco vindo do motor de alertas.
pub async fn evaluate_interface_state(
    ctx: &AppContext,
    device: &devices::Model,
    interface: &device_interfaces::Model,
    previous_oper_status: Option<&str>,
    previous_speed: Option<i64>,
) -> AppResult<()> {
    let dataset = interface_state::build(&InterfaceFacts {
        name: &interface.name,
        oper_status: interface.oper_status.as_deref(),
        speed: interface.speed,
        previous_oper_status,
        previous_speed,
    });
    let message = interface_state::describe(&dataset);

    if interface_state::has_transition(&dataset) {
        publish_transitions(ctx, device, interface, &dataset, &message).await;
    }

    let mut data = serde_json::Map::new();
    data.insert("eventType".into(), json!("interface_state"));
    data.insert("interfaceId".into(), json!(interface.id));
    data.insert("ifIndex".into(), json!(interface.snmp_index));
    for (key, value) in &dataset {
        data.insert(key.clone(), value.clone());
    }

    Central::from_context(ctx)?
        .evaluate_alert(
            ctx,
            &AlertEvaluationContext {
                scope: AlertEvaluationScope {
                    site_id: device.site_id,
                    device_id: Some(device.id),
                    monitor_id: None,
                },
                scope_key: AlertScopeKey::interface(interface.id),
                target_label: format!("{} / {}", device.name, interface.name),
                dataset: dataset.clone(),
                message: Some(message),
                data,
                recovered: interface_state::is_recovery(&dataset),
                // Interface não tem "warning": ou houve transição ou voltou.
                degraded: false,
                refresh_open: false,
            },
        )
        .await
}

/// Há quanto tempo o alerta precisa estar aberto para fechar porque a
/// interface sumiu do equipamento. Um PPPoE caído também some da tabela, e o
/// alerta dele não pode fechar enquanto alguém ainda pode estar atrás.
const MISSING_INTERFACE_GRACE: Duration = Duration::days(7);

/// Por que ninguém mais vai observar a volta desta interface, se for o caso.
/// `observed` é a linha dela nesta leitura; `None`, quando não veio.
/// `disabled_on_device` vem da leitura: o `admin_status` da linha é a escolha
/// do operador na central, não o estado do equipamento.
fn unobserved_reason(
    observed: Option<&device_interfaces::Model>,
    disabled_on_device: bool,
    alert_started_at: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Option<&'static str> {
    match observed {
        Some(interface) if interface.admin_status.as_deref() == Some("down") => {
            Some("A interface deixou de ser monitorada.")
        }
        Some(_) if disabled_on_device => Some("A interface foi desativada no equipamento."),
        None if now - alert_started_at >= MISSING_INTERFACE_GRACE => {
            Some("A interface não existe mais no equipamento.")
        }
        _ => None,
    }
}

/// Fecha os alertas de interface que esta leitura mostra que ninguém mais
/// observa: sem isso, ficariam abertos para sempre.
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn close_unobserved(
    ctx: &AppContext,
    device_id: i64,
    observed: &BTreeMap<i32, device_interfaces::Model>,
    disabled_on_device: &HashSet<i32>,
    now: DateTime<Utc>,
) -> AppResult<()> {
    // Tabela vazia é falha de leitura, não equipamento sem portas.
    if observed.is_empty() {
        return Ok(());
    }
    let open = alert_events::Entity::find()
        .filter(alert_events::Column::DeviceId.eq(device_id))
        .filter(alert_events::Column::ScopeKey.starts_with("interface:"))
        .filter(alert_events::Column::ResolvedAt.is_null())
        .all(&ctx.db)
        .await?;
    for event in open {
        let Some(scope_key) = event.scope_key else {
            continue;
        };
        let interface = observed
            .iter()
            .find(|(_, interface)| AlertScopeKey::interface(interface.id) == scope_key);
        let disabled = interface.is_some_and(|(index, _)| disabled_on_device.contains(index));
        let row = interface.map(|(_, interface)| interface);
        if let Some(reason) = unobserved_reason(row, disabled, event.started_at.to_utc(), now) {
            Central::from_context(ctx)?
                .close_alert_scope(ctx, &scope_key, reason)
                .await?;
        }
    }
    Ok(())
}

/// Feed em tempo real: os fatos observados, independentemente de alertar.
async fn publish_transitions(
    ctx: &AppContext,
    device: &devices::Model,
    interface: &device_interfaces::Model,
    dataset: &serde_json::Map<String, Value>,
    message: &str,
) {
    let Ok(bus) = EventBus::from_context(ctx) else {
        return;
    };
    let base = json!({
        "deviceId": device.id,
        "deviceName": device.name,
        "interfaceId": interface.id,
        "ifName": interface.name,
        "ifIndex": interface.snmp_index,
        "message": message,
    });
    let merged = |extra: Value| {
        let mut object = base.as_object().cloned().unwrap_or_default();
        if let Value::Object(extra) = extra {
            object.extend(extra);
        }
        Value::Object(object)
    };

    if let Some(transition) = dataset
        .get(fields::INTERFACE_STATUS_TRANSITION)
        .and_then(Value::as_str)
    {
        let payload = merged(json!({
            "previousStatus": dataset.get(fields::INTERFACE_PREVIOUS_OPER_STATUS),
            "currentStatus": dataset.get(fields::INTERFACE_OPER_STATUS),
            "transition": transition,
        }));
        emit(ctx, &bus, "interface:status_change", payload).await;
    }

    if let Some(transition) = dataset
        .get(fields::INTERFACE_SPEED_TRANSITION)
        .and_then(Value::as_str)
    {
        let previous = dataset
            .get(fields::INTERFACE_PREVIOUS_SPEED_BPS)
            .and_then(Value::as_i64);
        let current = dataset
            .get(fields::INTERFACE_SPEED_BPS)
            .and_then(Value::as_i64);
        let payload = merged(json!({
            "previousSpeed": previous,
            "currentSpeed": current,
            "previousSpeedFormatted": format_speed(previous),
            "currentSpeedFormatted": format_speed(current),
            "transition": transition,
        }));
        // Downgrade tem evento próprio: a tela o destaca de uma renegociação
        // qualquer, e o nome do evento é contrato do frontend.
        let kind = if transition == fields::interface_speed_transition::DOWNGRADE {
            "interface:speed_downgrade"
        } else {
            "interface:speed_change"
        };
        emit(ctx, &bus, kind, payload).await;
    }
}

async fn emit(ctx: &AppContext, bus: &EventBus, kind: &str, payload: Value) {
    if let Err(error) = bus.publish(&ctx.db, kind, payload).await {
        tracing::warn!(%error, event = kind, "falha ao publicar transição de interface");
    }
}
