//! O problema que continuou depois de o motivo do silêncio acabar.
//!
//! A manutenção, o cooldown, a inibição e o silêncio pedido antes de o aviso
//! sair engolem o 🚨 de quem caiu **naquela hora**. Se o alvo segue caído quando
//! a janela fecha, o cooldown vence, o pai volta ou o silêncio acaba, a queda
//! passa a ser notícia — e ninguém mais a pediria: o alerta
//! já está aberto, e continuação não notifica. Aqui a própria linha engolida
//! volta para a fila ([`revive`]).
//!
//! **Voltar para a fila não é sair.** No instante em que a janela fecha,
//! ninguém sabe ainda se o alvo voltou junto; avisar pelo estado antigo daria
//! um 🚨 falso a cada manutenção. A linha espera uma leitura **posterior** que
//! confirme o problema ([`standing_of`]); se o alvo voltou, ela é engolida de
//! novo pelo motivo original.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Duration, Utc};
use sea_orm::{ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, QuerySelect, QueryTrait};
use serde_json::{json, Value};

use super::{
    contracts::Severity,
    policy::{
        self, Decision, DeliveryInput, DeliveryLog, DigestPolicy, NotificationKind,
        NotificationPolicy, SuppressReason,
    },
};
use crate::{
    models::{_entities::alert_events, alert_rules, notification_outbox},
    services::{
        alerts::{actions, contracts::AlertStatus, inhibition, silence, state_machine},
        maintenance_windows,
        shared::errors::AppResult,
    },
};

/// Marca interna em `notification_outbox.metadata`: quando a linha voltou para
/// a fila e o que a tinha engolido. Sai antes da entrega.
pub const REVIVAL: &str = "revival";

/// Os silêncios que acabam sozinhos. O ✅ órfão (`unannounced`) e o do alerta
/// encerrado (`withdrawn`) são definitivos.
const TEMPORARY: [SuppressReason; 4] = [
    SuppressReason::Silenced,
    SuppressReason::Maintenance,
    SuppressReason::Cooldown,
    SuppressReason::Inhibited,
];

/// Status em que o problema está em curso e o operador ainda não disse que
/// sabe dele.
const IN_PROBLEM: [AlertStatus; 3] = [
    AlertStatus::Active,
    AlertStatus::Flapping,
    AlertStatus::Silenced,
];

/// (regra, alvo): um alerta aberto por par.
type Pair = (i64, String);

/// O que fazer com uma linha que voltou para a fila.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Standing {
    /// O problema foi visto depois da volta: sai.
    Confirmed,
    /// Ninguém conferiu o alvo ainda.
    Unknown,
    /// O problema acabou, ou o operador já o assumiu.
    Over(SuppressReason),
}

/// Devolve à fila os 🚨 engolidos por um motivo que já não vale, dos alertas
/// que continuam em problema. Devolve quantos voltaram.
///
/// O número de consultas é fixo, seja qual for o tamanho da tempestade.
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn revive<C: ConnectionTrait>(db: &C, now: DateTime<Utc>) -> AppResult<u64> {
    let candidates = candidates(db, now).await?;
    if candidates.is_empty() {
        return Ok(0);
    }
    let device_ids: Vec<i64> = candidates.iter().filter_map(|row| row.device_id).collect();
    let in_maintenance =
        maintenance_windows::devices_under_maintenance(db, &device_ids, now).await?;
    let explained = inhibition::explaining_ancestors(db, &device_ids).await?;
    let policies = policies_of(db, &candidates).await?;
    let last_sent = last_problem_sent(db, &candidates).await?;

    let mut revived = 0;
    for row in candidates {
        let Some(pair) = pair_of(&row) else { continue };
        let policy = policies.get(&pair.0).copied().unwrap_or_default();
        if row.inhibitable && row.device_id.is_some_and(|id| explained.contains_key(&id)) {
            continue;
        }
        let deliver_after = match policy::decide(&DeliveryInput {
            kind: NotificationKind::Problem,
            severity: Severity::parse(&row.severity),
            policy,
            digest: DigestPolicy::from_env(),
            log: DeliveryLog {
                last_problem_at: last_sent.get(&pair).copied(),
                announced: false,
            },
            group_last_sent_at: None,
            silenced: false,
            under_maintenance: row.device_id.is_some_and(|id| in_maintenance.contains(&id)),
            now,
        }) {
            Decision::Suppress(_) => continue,
            Decision::Deliver => now,
            Decision::Digest { after } => after,
        };
        // A mesma carência do enfileiramento: o filho volta uns ciclos depois
        // do pai.
        let deliver_after = if row.inhibitable {
            deliver_after.max(now + Duration::seconds(policy::INHIBITION_GRACE_SECONDS))
        } else {
            deliver_after
        };
        revived += requeue(db, &row, deliver_after, now).await?;
    }
    Ok(revived)
}

/// O último 🚨 de cada alerta em problema, se foi engolido por um motivo
/// temporário e o operador não recebeu nada sobre o episódio.
async fn candidates<C: ConnectionTrait>(
    db: &C,
    now: DateTime<Utc>,
) -> AppResult<Vec<notification_outbox::Model>> {
    let open_scopes = alert_events::Entity::find()
        .select_only()
        .column(alert_events::Column::ScopeKey)
        .filter(alert_events::Column::Status.is_in(IN_PROBLEM))
        .filter(alert_events::Column::ScopeKey.is_not_null())
        .into_query();
    let rows = notification_outbox::Entity::find()
        .filter(notification_outbox::Column::Status.eq("suppressed"))
        .filter(notification_outbox::Column::Kind.eq(NotificationKind::Problem.as_str()))
        .filter(
            notification_outbox::Column::SuppressReason
                .is_in(TEMPORARY.map(SuppressReason::as_str)),
        )
        .filter(notification_outbox::Column::ScopeKey.in_subquery(open_scopes))
        .all(db)
        .await?;
    let mut latest: HashMap<Pair, notification_outbox::Model> = HashMap::new();
    for row in rows {
        let Some(pair) = pair_of(&row) else { continue };
        let newer = latest.get(&pair).is_none_or(|known| row.id > known.id);
        if newer {
            latest.insert(pair, row);
        }
    }
    if latest.is_empty() {
        return Ok(Vec::new());
    }

    let scopes: Vec<String> = latest.keys().map(|(_, scope)| scope.clone()).collect();
    let events: HashMap<Pair, alert_events::Model> = alert_events::Entity::find()
        .filter(alert_events::Column::Status.is_in(IN_PROBLEM))
        .filter(alert_events::Column::ScopeKey.is_in(scopes.clone()))
        .all(db)
        .await?
        .into_iter()
        .filter_map(|event| Some(((event.alert_rule_id?, event.scope_key.clone()?), event)))
        .collect();
    // O que já saiu, ou ainda vai sair, sobre cada par.
    let spoken: Vec<(
        Option<i64>,
        Option<String>,
        sea_orm::prelude::DateTimeWithTimeZone,
    )> = notification_outbox::Entity::find()
        .select_only()
        .column(notification_outbox::Column::AlertRuleId)
        .column(notification_outbox::Column::ScopeKey)
        .column(notification_outbox::Column::CreatedAt)
        .filter(notification_outbox::Column::ScopeKey.is_in(scopes))
        .filter(notification_outbox::Column::Status.ne("suppressed"))
        .filter(notification_outbox::Column::Kind.is_in([
            NotificationKind::Problem.as_str(),
            NotificationKind::Flapping.as_str(),
        ]))
        .into_tuple()
        .all(db)
        .await?;
    let mut last_spoken: HashMap<Pair, DateTime<Utc>> = HashMap::new();
    for (rule, scope, at) in spoken {
        let (Some(rule), Some(scope)) = (rule, scope) else {
            continue;
        };
        let at = at.with_timezone(&Utc);
        last_spoken
            .entry((rule, scope))
            .and_modify(|known| *known = (*known).max(at))
            .or_insert(at);
    }

    Ok(latest
        .into_iter()
        .filter(|(pair, row)| {
            events.get(pair).is_some_and(|event| {
                row_belongs_to(row, event)
                    && !silence::window_open(event, now)
                    && last_spoken
                        .get(pair)
                        .is_none_or(|at| *at < event.started_at)
            })
        })
        .map(|(_, row)| row)
        .collect())
}

/// A linha é do episódio aberto, e não de um anterior do mesmo par?
fn row_belongs_to(row: &notification_outbox::Model, event: &alert_events::Model) -> bool {
    event_id_of(row) == Some(event.id)
}

/// O alerta de que a linha fala.
#[must_use]
pub fn event_id_of(row: &notification_outbox::Model) -> Option<i64> {
    row.metadata.get("alertEventId").and_then(Value::as_i64)
}

/// Desde quando a linha pode sair: a volta para a fila, ou a criação. É daqui
/// que conta o prazo de repetição — uma manutenção de dois dias não pode gastar
/// o prazo do aviso que ela segurou.
#[must_use]
pub fn waiting_since(row: &notification_outbox::Model) -> DateTime<Utc> {
    revived_at(row).unwrap_or_else(|| row.created_at.with_timezone(&Utc))
}

fn revived_at(row: &notification_outbox::Model) -> Option<DateTime<Utc>> {
    let raw = row.metadata.get(REVIVAL)?.get("at")?.as_str()?;
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|at| at.with_timezone(&Utc))
}

/// Por que o aviso de problema na fila não deve mais sair, se for o caso: o
/// operador silenciou ou encerrou o alerta, ou o alerta foi apagado, antes de a
/// mensagem ser entregue. `event` é o alerta de que a linha fala.
#[must_use]
pub fn withdrawal_of(
    row: &notification_outbox::Model,
    event: Option<&alert_events::Model>,
    now: DateTime<Utc>,
) -> Option<SuppressReason> {
    event_id_of(row)?;
    let Some(event) = event else {
        return Some(SuppressReason::Withdrawn);
    };
    let closed_by_hand = event.status == AlertStatus::Resolved.as_str()
        && event
            .data
            .as_ref()
            .is_some_and(|data| data.get(actions::CLOSED_MANUALLY_AT).is_some());
    if closed_by_hand {
        Some(SuppressReason::Withdrawn)
    } else {
        silence::window_open(event, now).then_some(SuppressReason::Silenced)
    }
}

fn pair_of(row: &notification_outbox::Model) -> Option<Pair> {
    Some((row.alert_rule_id?, row.scope_key.clone()?))
}

async fn policies_of<C: ConnectionTrait>(
    db: &C,
    rows: &[notification_outbox::Model],
) -> AppResult<HashMap<i64, NotificationPolicy>> {
    let ids: HashSet<i64> = rows.iter().filter_map(|row| row.alert_rule_id).collect();
    Ok(alert_rules::Entity::find()
        .filter(alert_rules::Column::Id.is_in(ids))
        .all(db)
        .await?
        .iter()
        .map(|rule| (rule.id, NotificationPolicy::from(rule)))
        .collect())
}

/// A última entrega de problema de cada par — o que ancora o cooldown.
async fn last_problem_sent<C: ConnectionTrait>(
    db: &C,
    rows: &[notification_outbox::Model],
) -> AppResult<HashMap<Pair, DateTime<Utc>>> {
    let scopes: HashSet<String> = rows
        .iter()
        .filter_map(|row| row.scope_key.clone())
        .collect();
    let sent: Vec<(
        Option<i64>,
        Option<String>,
        Option<sea_orm::prelude::DateTimeWithTimeZone>,
    )> = notification_outbox::Entity::find()
        .select_only()
        .column(notification_outbox::Column::AlertRuleId)
        .column(notification_outbox::Column::ScopeKey)
        .column_as(notification_outbox::Column::SentAt.max(), "last_sent_at")
        .filter(notification_outbox::Column::ScopeKey.is_in(scopes))
        .filter(notification_outbox::Column::Status.eq("sent"))
        .filter(notification_outbox::Column::Kind.is_in([
            NotificationKind::Problem.as_str(),
            NotificationKind::Flapping.as_str(),
        ]))
        .group_by(notification_outbox::Column::AlertRuleId)
        .group_by(notification_outbox::Column::ScopeKey)
        .into_tuple()
        .all(db)
        .await?;
    Ok(sent
        .into_iter()
        .filter_map(|(rule, scope, at)| Some(((rule?, scope?), at?.with_timezone(&Utc))))
        .collect())
}

async fn requeue<C: ConnectionTrait>(
    db: &C,
    row: &notification_outbox::Model,
    deliver_after: DateTime<Utc>,
    now: DateTime<Utc>,
) -> AppResult<u64> {
    let reason = row.suppress_reason.clone();
    let metadata = silence::merge_data(
        Some(row.metadata.clone()),
        REVIVAL,
        json!({ "at": now.to_rfc3339(), "reason": reason }),
    );
    let stamp: sea_orm::prelude::DateTimeWithTimeZone = deliver_after.into();
    Ok(notification_outbox::Entity::update_many()
        .col_expr(
            notification_outbox::Column::Status,
            sea_orm::sea_query::Expr::value("pending"),
        )
        .col_expr(
            notification_outbox::Column::SuppressReason,
            sea_orm::sea_query::Expr::value(Option::<String>::None),
        )
        .col_expr(
            notification_outbox::Column::DeliverAfter,
            sea_orm::sea_query::Expr::value(stamp),
        )
        .col_expr(
            notification_outbox::Column::Metadata,
            sea_orm::sea_query::Expr::value(metadata),
        )
        .filter(notification_outbox::Column::Id.eq(row.id))
        .filter(notification_outbox::Column::Status.eq("suppressed"))
        .exec(db)
        .await?
        .rows_affected)
}

/// O que se sabe hoje do problema de uma linha que voltou para a fila; `None`
/// se ela nunca foi engolida.
#[must_use]
pub fn standing_of(
    row: &notification_outbox::Model,
    event: Option<&alert_events::Model>,
    now: DateTime<Utc>,
) -> Option<Standing> {
    let mark = row.metadata.get(REVIVAL)?;
    let reason = mark
        .get("reason")
        .and_then(Value::as_str)
        .and_then(|raw| TEMPORARY.into_iter().find(|reason| reason.as_str() == raw))
        .unwrap_or(SuppressReason::Cooldown);
    let in_problem = event.filter(|event| {
        event
            .status
            .parse()
            .is_ok_and(|status| IN_PROBLEM.contains(&status))
            && !silence::window_open(event, now)
    });
    let (Some(event), Some(revived_at)) = (in_problem, revived_at(row)) else {
        return Some(Standing::Over(reason));
    };
    // Sem monitor (túnel, interface) não há leitura repetida a esperar: a volta
    // teria fechado o alerta.
    let seen_after = event.monitor_id.is_none()
        || state_machine::last_problem_at(
            event.data.as_ref().and_then(Value::as_object),
            event.started_at.with_timezone(&Utc),
        ) > revived_at;
    Some(if seen_after {
        Standing::Confirmed
    } else {
        Standing::Unknown
    })
}

/// Os alertas de que as linhas de problema falam, por id.
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn events_of<C: ConnectionTrait>(
    db: &C,
    rows: &[notification_outbox::Model],
) -> AppResult<HashMap<i64, alert_events::Model>> {
    let ids: Vec<i64> = rows
        .iter()
        .filter(|row| {
            row.kind
                .parse()
                .is_ok_and(NotificationKind::announces_problem)
        })
        .filter_map(event_id_of)
        .collect();
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    Ok(alert_events::Entity::find()
        .filter(alert_events::Column::Id.is_in(ids))
        .all(db)
        .await?
        .into_iter()
        .map(|event| (event.id, event))
        .collect())
}
