//! Ações do operador sobre um alerta: reconhecer, silenciar e encerrar.
//!
//! Gravar o novo estado e avisar as telas pelo barramento são um passo só —
//! quem reconhece pela tela e quem reconhece pela IA passam pelo mesmo lugar.

use std::collections::HashMap;

use chrono::Utc;
use loco_rs::prelude::AppContext;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use serde_json::{json, Value};

use super::{
    contracts::{AlertEvaluationScope, AlertStatus},
    feed, repository, silence,
};
use crate::{
    models::{_entities::alert_events as alert_events_entity, alert_events, alert_rules, devices},
    services::shared::{errors::AppResult, transaction::begin_write},
};

/// Chave de `alert_events.data` com o instante em que alguém encerrou o alerta
/// — à mão, ou ao desligar a regra dele. O aviso que ainda não saiu é retirado
/// (`notifications::revival::withdrawal_of`).
pub const CLOSED_MANUALLY_AT: &str = "closedManuallyAt";

fn action_payload(event: &alert_events::Model) -> Value {
    json!({
        "id": event.id,
        "alertEventId": event.id,
        "monitorId": event.monitor_id,
        "deviceId": event.device_id,
        "status": event.status,
        "severity": event.severity,
        "message": event.message,
    })
}

/// Reconhece o alerta e publica `alert:acknowledged`.
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn acknowledge(
    ctx: &AppContext,
    event: alert_events::Model,
) -> AppResult<alert_events::Model> {
    let txn = begin_write(&ctx.db).await?;
    let current = alert_events::Entity::find_by_id(event.id)
        .one(&txn)
        .await?
        .unwrap_or(event);
    // Resolvido entre a leitura do chamador e esta transação: reconhecer não
    // reabre o episódio (e o índice de "um aberto por alvo" recusaria).
    if current.status == AlertStatus::Resolved.as_str() {
        txn.commit().await?;
        return Ok(current);
    }
    let saved = silence::acknowledge_alert(&txn, current).await?;
    txn.commit().await?;
    feed::publish(ctx, "alert:acknowledged", action_payload(&saved)).await;
    Ok(saved)
}

/// Silencia o alerta por `minutes` (padrão de 60 quando `<= 0`) e publica
/// `alert:silenced`.
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn silence(
    ctx: &AppContext,
    event: alert_events::Model,
    minutes: i64,
) -> AppResult<alert_events::Model> {
    let minutes = if minutes > 0 {
        minutes
    } else {
        silence::DEFAULT_SILENCE_MINUTES
    };
    let txn = begin_write(&ctx.db).await?;
    let current = alert_events::Entity::find_by_id(event.id)
        .one(&txn)
        .await?
        .unwrap_or(event);
    // Silenciar um alerta já resolvido não o reabre.
    if current.status == AlertStatus::Resolved.as_str() {
        txn.commit().await?;
        return Ok(current);
    }
    let saved = silence::silence_alert(&txn, current, minutes).await?;
    txn.commit().await?;
    let mut payload = action_payload(&saved);
    payload["silencedUntil"] = json!(silence::silenced_until(&saved).map(|at| at.to_rfc3339()));
    payload["durationMinutes"] = json!(minutes);
    feed::publish(ctx, "alert:silenced", payload).await;
    Ok(saved)
}

/// Retira o silêncio antes do prazo e publica `alert:updated`. O booleano diz se
/// havia silêncio a retirar; alerta resolvido fica como está.
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn unsilence(
    ctx: &AppContext,
    event: alert_events::Model,
) -> AppResult<(alert_events::Model, bool)> {
    let txn = begin_write(&ctx.db).await?;
    let current = alert_events::Entity::find_by_id(event.id)
        .one(&txn)
        .await?
        .unwrap_or(event);
    let lifted = if current.status == AlertStatus::Resolved.as_str() {
        None
    } else {
        silence::lift_silence(&txn, &current).await?
    };
    txn.commit().await?;
    let Some(saved) = lifted else {
        return Ok((current, false));
    };
    feed::publish(ctx, "alert:updated", feed::event_payload(&saved)).await;
    Ok((saved, true))
}

/// Encerra o alerta à mão e publica `alert:resolved`.
///
/// É a saída para o alerta que a central não tem como reverificar — o de
/// evento (túnel VPN, status de interface) cuja volta nunca chegou — e para o
/// que o operador sabe que já passou. Não notifica: quem encerrou já sabe. Se
/// a condição ainda existir, a próxima checagem abre um alerta novo.
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn close(ctx: &AppContext, event: alert_events::Model) -> AppResult<alert_events::Model> {
    close_because(ctx, event, None).await
}

/// Encerra os alertas abertos que a regra não vigia mais: ela foi desligada, ou
/// o escopo mudou. Devolve quantos fecharam.
///
/// Nenhuma leitura voltaria a decidir sobre eles, e com o alvo caído ficariam
/// abertos para sempre. Como em [`close`], ninguém é avisado: quem mexeu na
/// regra já sabe.
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn close_uncovered(
    ctx: &AppContext,
    rule: &alert_rules::Model,
    reason: &str,
) -> AppResult<usize> {
    let open = alert_events::Entity::find()
        .filter(alert_events_entity::Column::AlertRuleId.eq(rule.id))
        .filter(alert_events_entity::Column::Status.is_in(AlertStatus::OPEN))
        .all(&ctx.db)
        .await?;
    if open.is_empty() {
        return Ok(0);
    }
    let sites: HashMap<i64, Option<i64>> = devices::Entity::find()
        .filter(devices::Column::Id.is_in(open.iter().filter_map(|event| event.device_id)))
        .all(&ctx.db)
        .await?
        .into_iter()
        .map(|device| (device.id, device.site_id))
        .collect();

    let mut closed = 0;
    for event in open {
        let scope = AlertEvaluationScope {
            // Sem equipamento, o alerta não guarda o site do alvo: na dúvida,
            // ele fica aberto.
            site_id: event
                .device_id
                .map_or(rule.site_id, |id| sites.get(&id).copied().flatten()),
            device_id: event.device_id,
            monitor_id: event.monitor_id,
        };
        if !repository::covers(rule, scope) {
            close_because(ctx, event, Some(reason)).await?;
            closed += 1;
        }
    }
    Ok(closed)
}

async fn close_because(
    ctx: &AppContext,
    event: alert_events::Model,
    reason: Option<&str>,
) -> AppResult<alert_events::Model> {
    let txn = begin_write(&ctx.db).await?;
    let current = alert_events::Entity::find_by_id(event.id)
        .one(&txn)
        .await?
        .unwrap_or(event);
    if current.status == AlertStatus::Resolved.as_str() {
        txn.commit().await?;
        return Ok(current);
    }
    let now = Utc::now();
    let mut data = silence::merge_data(
        current.data.clone(),
        CLOSED_MANUALLY_AT,
        json!(now.to_rfc3339()),
    );
    if let Some(reason) = reason {
        data = silence::merge_data(Some(data), "closedReason", json!(reason));
    }
    let mut active: alert_events::ActiveModel = current.into();
    active.status = Set(AlertStatus::Resolved.as_str().into());
    active.resolved_at = Set(Some(now.into()));
    active.data = Set(Some(data));
    let saved = active.update(&txn).await?;
    txn.commit().await?;
    feed::publish(ctx, "alert:resolved", feed::event_payload(&saved)).await;
    Ok(saved)
}
