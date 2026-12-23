//! O canal que falhou numa mensagem que outro canal aceitou.
//!
//! A linha do diário é uma por mensagem, e basta um canal aceitar para ela estar
//! entregue: é o que ancora o cooldown, o agrupamento e o par 🚨/✅, e nada
//! disso pode esperar o Discord voltar quando o Telegram já recebeu. O que
//! faltou vira **outra** linha, de um canal só ([`KIND`]), que não conta para
//! nenhuma dessas perguntas: o tipo dela está fora do vocabulário de
//! [`super::policy::NotificationKind`] e ela não aponta regra nem alvo.
//!
//! **Cada canal é uma fila em ordem.** Enquanto há algo atrasado para um canal,
//! as mensagens novas entram atrás ([`backlog`]) — senão o ✅ chegaria antes do
//! 🚨 que ficou esperando. Uma mensagem nova também acorda a fila: se o canal já
//! voltou, tudo sai junto, na ordem. E a fila para na primeira falha, para um
//! canal fora custar uma tentativa por passagem, e não uma por mensagem.

use std::{
    collections::HashSet,
    time::{Duration as StdDuration, Instant},
};

use chrono::{DateTime, Duration, Utc};
use loco_rs::app::AppContext;
use sea_orm::{
    sea_query::Expr, ActiveModelTrait, ColumnTrait, Condition, ConnectionTrait, EntityTrait,
    QueryFilter, QuerySelect, Set,
};

use super::{
    contracts::{ChannelOutcome, NotificationMessage},
    outbox::{self, DispatchStats, PENDING, PROCESSING, SENT, SUPPRESSED},
    policy::{self, SuppressReason},
    NotificationService,
};
use crate::{models::notification_outbox, services::shared::errors::AppResult};

/// Valor de `notification_outbox.kind` destas linhas.
pub const KIND: &str = "redelivery";

/// O canal mora em `group_key`: é a fila dele, e nenhum grupo de correlação usa
/// este prefixo.
const QUEUE_PREFIX: &str = "channel:";

/// Quanto uma fila envia por passagem do despacho.
const MESSAGES_PER_PASS: u64 = 10;
const TIME_PER_PASS: StdDuration = StdDuration::from_secs(5);

/// O canal desta linha, se ela for uma repetição.
#[must_use]
pub fn channel_of(row: &notification_outbox::Model) -> Option<&str> {
    (row.kind == KIND)
        .then(|| row.group_key.strip_prefix(QUEUE_PREFIX))
        .flatten()
}

fn queue_of(channel: &str) -> String {
    format!("{QUEUE_PREFIX}{channel}")
}

/// Os canais com mensagem atrasada na fila.
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn backlog<C: ConnectionTrait>(db: &C) -> AppResult<HashSet<String>> {
    let queues: Vec<String> = notification_outbox::Entity::find()
        .select_only()
        .column(notification_outbox::Column::GroupKey)
        .distinct()
        .filter(notification_outbox::Column::Kind.eq(KIND))
        .filter(notification_outbox::Column::Status.is_in([PENDING, PROCESSING]))
        .into_tuple()
        .all(db)
        .await?;
    Ok(queues
        .iter()
        .filter_map(|queue| queue.strip_prefix(QUEUE_PREFIX))
        .map(ToString::to_string)
        .collect())
}

/// Guarda a mensagem para o canal que ficou sem ela.
///
/// `wake`: o canal já tinha fila e nem foi tentado — a mensagem entra atrás e a
/// fila sai agora. Senão ele acabou de falhar, e a primeira repetição espera.
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn queue<C: ConnectionTrait>(
    db: &C,
    channel: &str,
    message: &NotificationMessage,
    wake: bool,
    now: DateTime<Utc>,
) -> AppResult<()> {
    let after = if wake {
        now
    } else {
        policy::retry_at(now, now).unwrap_or(now)
    };
    notification_outbox::ActiveModel {
        group_key: Set(queue_of(channel)),
        kind: Set(KIND.into()),
        title: Set(message.title.clone()),
        body: Set(message.body.clone()),
        severity: Set(message.severity.as_str().into()),
        metadata: Set(message.metadata.clone()),
        status: Set(PENDING.into()),
        inhibitable: Set(false),
        deliver_after: Set(after.into()),
        ..Default::default()
    }
    .insert(db)
    .await?;
    if wake {
        schedule(db, &queue_of(channel), now).await?;
    }
    Ok(())
}

/// Marca a fila inteira para o mesmo instante: horários diferentes por linha a
/// tirariam de ordem.
async fn schedule<C: ConnectionTrait>(db: &C, queue: &str, at: DateTime<Utc>) -> AppResult<()> {
    let at: sea_orm::prelude::DateTimeWithTimeZone = at.into();
    notification_outbox::Entity::update_many()
        .col_expr(notification_outbox::Column::DeliverAfter, Expr::value(at))
        .filter(notification_outbox::Column::Kind.eq(KIND))
        .filter(notification_outbox::Column::GroupKey.eq(queue))
        .filter(notification_outbox::Column::Status.eq(PENDING))
        .exec(db)
        .await?;
    Ok(())
}

/// Acorda a fila de um canal: ela sai na próxima passagem, na ordem.
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn wake<C: ConnectionTrait>(db: &C, channel: &str, now: DateTime<Utc>) -> AppResult<()> {
    schedule(db, &queue_of(channel), now).await
}

/// Desiste de uma vez do que passou do prazo de repetição. Devolve quantas
/// linhas saíram.
///
/// Vem antes de tudo na passagem: um canal que voltou depois de dias não recebe
/// avisos velhos, nem segura os novos atrás deles.
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn expire<C: ConnectionTrait>(db: &C, now: DateTime<Utc>) -> AppResult<u64> {
    let cutoff: sea_orm::prelude::DateTimeWithTimeZone =
        (now - Duration::hours(policy::RETRY_WINDOW_HOURS)).into();
    let expired = notification_outbox::Entity::update_many()
        .col_expr(notification_outbox::Column::Status, Expr::value(SUPPRESSED))
        .col_expr(
            notification_outbox::Column::SuppressReason,
            Expr::value(SuppressReason::Undelivered.as_str()),
        )
        .filter(notification_outbox::Column::Kind.eq(KIND))
        .filter(notification_outbox::Column::Status.eq(PENDING))
        .filter(notification_outbox::Column::CreatedAt.lte(cutoff))
        .exec(db)
        .await?
        .rows_affected;
    if expired > 0 {
        tracing::warn!(expired, "canal fora por tempo demais; avisos descartados");
    }
    Ok(expired)
}

/// Repete, na ordem, o que está vencido na fila de cada canal.
///
/// Roda dentro do ciclo do agendador, então cada fila tem um orçamento por
/// passagem ([`MESSAGES_PER_PASS`], [`TIME_PER_PASS`]) e as filas saem em
/// paralelo: o que sobra continua vencido e sai no ciclo seguinte.
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn dispatch(
    ctx: &AppContext,
    channels: &NotificationService,
    stats: &mut DispatchStats,
) -> AppResult<()> {
    let now = Utc::now();
    let due: Vec<String> = notification_outbox::Entity::find()
        .select_only()
        .column(notification_outbox::Column::GroupKey)
        .distinct()
        .filter(notification_outbox::Column::Kind.eq(KIND))
        .filter(notification_outbox::Column::Status.is_in([PENDING, PROCESSING]))
        .filter(notification_outbox::Column::DeliverAfter.lte(now))
        .into_tuple()
        .all(&ctx.db)
        .await?;
    let mut claimed = Vec::with_capacity(due.len());
    for queue in due {
        // Um canal por reserva: a fila longa de um não toma a vez do outro.
        let only = Condition::all()
            .add(notification_outbox::Column::Kind.eq(KIND))
            .add(notification_outbox::Column::GroupKey.eq(queue.as_str()));
        let rows = outbox::claim_due(&ctx.db, only, MESSAGES_PER_PASS, now).await?;
        claimed.push((queue, rows));
    }
    let drained = futures::future::join_all(
        claimed
            .into_iter()
            .map(|(queue, rows)| drain(ctx, channels, queue, rows, now)),
    )
    .await;
    for queue_stats in drained {
        let queue_stats = queue_stats?;
        stats.delivered += queue_stats.delivered;
        stats.suppressed += queue_stats.suppressed;
    }
    Ok(())
}

/// Envia as linhas reservadas de uma fila, até a primeira falha ou o fim do
/// tempo da passagem.
async fn drain(
    ctx: &AppContext,
    channels: &NotificationService,
    queue: String,
    rows: Vec<notification_outbox::Model>,
    now: DateTime<Utc>,
) -> AppResult<DispatchStats> {
    let channel = queue.strip_prefix(QUEUE_PREFIX).unwrap_or_default();
    let started = Instant::now();
    let mut stats = DispatchStats::default();
    let mut rows = rows.into_iter();
    while let Some(row) = rows.next() {
        if started.elapsed() >= TIME_PER_PASS {
            let mut rest = vec![row.id];
            rest.extend(rows.by_ref().map(|row| row.id));
            outbox::postpone(ctx, &rest, now).await?;
            break;
        }
        match channels
            .attempt_one(ctx, &outbox::single_message(&row), channel)
            .await
        {
            ChannelOutcome::Delivered => {
                stats.delivered += 1;
                outbox::mark(ctx, &[row.id], SENT, None, now).await?;
            }
            // Recusada, ou o canal saiu da configuração: não há a quem repetir.
            ChannelOutcome::Rejected | ChannelOutcome::Skipped => {
                outbox::give_up(ctx, &[row.id], &mut stats, now).await?;
            }
            ChannelOutcome::Unreachable => {
                let after = policy::retry_at(row.created_at.with_timezone(&Utc), now);
                let mut waiting: Vec<i64> = rows.by_ref().map(|row| row.id).collect();
                match after {
                    Some(_) => waiting.push(row.id),
                    None => outbox::give_up(ctx, &[row.id], &mut stats, now).await?,
                }
                let after = after.or_else(|| policy::retry_at(now, now)).unwrap_or(now);
                tracing::warn!(channel, "canal continua fora; nova tentativa agendada");
                outbox::postpone(ctx, &waiting, after).await?;
                schedule(&ctx.db, &queue, after).await?;
            }
        }
    }
    Ok(stats)
}
