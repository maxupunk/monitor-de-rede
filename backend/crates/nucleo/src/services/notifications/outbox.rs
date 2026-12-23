//! Diário e despacho de notificações (Fase 4 do roadmap, §2.3 da análise).
//!
//! Até a Fase 3, quem abria um alerta entregava a notificação na linha
//! seguinte. Dois problemas moravam aí: um crash entre o `INSERT` do evento e o
//! envio perdia a notificação sem deixar rastro, e não havia onde pendurar
//! cooldown ou agrupamento — a decisão e a entrega eram o mesmo gesto.
//!
//! Aqui elas se separam. O motor **enfileira** ([`enqueue`]), a política pura
//! ([`super::policy`]) decide o destino, e o ciclo do scheduler **despacha**
//! ([`dispatch_pending`]). O que a tabela ganha em troca do salto de alguns
//! segundos na entrega:
//!
//! - **Entrega ao menos uma vez**: a linha fica `pending` até os canais serem
//!   chamados. Processo que morre no meio reenvia no ciclo seguinte. O canal
//!   que falhou enquanto outro aceitou tem a fila dele ([`super::redelivery`]).
//! - **Cooldown**: a última entrega de cada par (regra, alvo) está gravada.
//! - **Agrupamento**: mensagens represadas do mesmo grupo saem consolidadas.
//! - **Inibição**: a linha inibível espera a carência e é julgada na entrega,
//!   quando o pai já teve tempo de ser detectado.
//! - **Auditoria**: "por que não fui avisado?" tem resposta — a linha
//!   suprimida guarda o motivo.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Duration, Utc};
use loco_rs::app::AppContext;
use netmonitor_core::areas::Area;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, ConnectionTrait, DatabaseConnection, EntityTrait,
    QueryFilter, QueryOrder, QuerySelect, Set,
};

use crate::{
    models::{alert_rules, devices, notification_outbox, sites},
    services::{
        alerts::{catalog::templates, inhibition},
        maintenance_windows::is_under_maintenance,
        notifications::{
            contracts::{ChannelOutcome, NotificationMessage, Severity},
            formatter,
            policy::{
                self, Decision, DeliveryInput, DeliveryLog, DigestPolicy, NotificationKind,
                NotificationPolicy, SuppressReason,
            },
            redelivery,
            revival::{self, Standing},
            service::Delivery,
            NotificationService,
        },
        shared::{errors::AppResult, transaction::begin_write},
    },
};

/// Valores de `notification_outbox.status`.
pub(super) const PENDING: &str = "pending";
pub(super) const PROCESSING: &str = "processing";
pub(super) const SENT: &str = "sent";
pub(super) const SUPPRESSED: &str = "suppressed";

/// Prazo após o qual uma linha presa em `processing` (crash no meio do envio)
/// volta a ficar elegível para entrega. A passagem viva renova o carimbo
/// (`sent_at`) a cada grupo entregue ([`refresh_claim`]), então só um claim
/// sem progresso por todo esse prazo — processo morto — é recuperado.
const STALE_CLAIM_MINUTES: i64 = 5;

/// Quantas linhas um despacho processa por passagem.
///
/// O ciclo do scheduler roda a cada poucos segundos; um teto evita que uma
/// tempestade acumulada trave o ciclo inteiro numa única passagem. O que sobra
/// sai na seguinte, em ordem de id.
const DISPATCH_BATCH: u64 = 200;

/// Espera antes de reexaminar uma linha que ainda não pode sair: o ✅ cujo 🚨
/// está na fila, o problema que ninguém reconferiu, o grupo que nem foi tentado
/// porque o canal acabou de falhar.
const RECHECK_SECONDS: i64 = 30;

/// Grupo de correlação `global`: alvo sem site e sem dispositivo.
const GLOBAL_GROUP: &str = "global";

/// Uma notificação pedida pelo motor de alertas.
///
/// O site não entra: ele é derivado do dispositivo na hora do enfileiramento,
/// junto com a hierarquia. Assim quem pede a notificação — manager e recovery,
/// que chegam ao mesmo ponto por caminhos diferentes — não precisa carregar
/// contexto que o banco já sabe.
#[derive(Debug, Clone)]
pub struct NotificationRequest {
    pub alert_rule_id: Option<i64>,
    pub scope_key: Option<String>,
    pub device_id: Option<i64>,
    pub kind: NotificationKind,
    /// Parâmetros da regra; tudo zerado quando a regra sumiu.
    pub policy: NotificationPolicy,
    /// Há silêncio vigente pedido pelo operador para este alerta.
    pub silenced: bool,
    pub message: NotificationMessage,
}

/// O que uma passagem do despachante fez.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DispatchStats {
    /// Mensagens efetivamente entregues aos canais (uma consolidada conta 1).
    pub delivered: u64,
    /// Linhas que couberam numa mensagem consolidada.
    pub consolidated: u64,
    /// Linhas engolidas pela inibição na hora da entrega.
    pub suppressed: u64,
}

impl DispatchStats {
    #[must_use]
    pub const fn total(&self) -> u64 {
        self.delivered + self.consolidated + self.suppressed
    }
}

/// Chave de correlação do agrupamento.
///
/// Site primeiro: "8 alertas no site Matriz" é a frase que o operador entende.
/// Sem site, o dispositivo agrupa os alertas do mesmo equipamento; sem nenhum
/// dos dois, tudo cai no grupo global — que é o certo para alertas de alvo
/// solto (checagem externa, por exemplo).
#[must_use]
pub fn group_key(site_id: Option<i64>, device_id: Option<i64>) -> String {
    match (site_id, device_id) {
        (Some(site), _) => format!("site:{site}"),
        (None, Some(device)) => format!("device:{device}"),
        (None, None) => GLOBAL_GROUP.to_string(),
    }
}

/// Enfileira a notificação, gravando a decisão da política.
///
/// Devolve a [`Decision`] tomada — é o que os testes inspecionam sem precisar
/// esperar o despachante.
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn enqueue(ctx: &AppContext, request: NotificationRequest) -> AppResult<Decision> {
    let now = Utc::now();
    // Uma consulta responde às duas perguntas do dispositivo: em que site ele
    // agrupa e se tem pai declarado para a inibição julgar depois.
    let device = match request.device_id {
        Some(device_id) => devices::Entity::find_by_id(device_id).one(&ctx.db).await?,
        None => None,
    };
    let group = group_key(
        device.as_ref().and_then(|device| device.site_id),
        request.device_id,
    );
    let digest = DigestPolicy::from_env();
    let under_maintenance = is_under_maintenance(
        &ctx.db,
        device.as_ref().and_then(|device| device.site_id),
        request.device_id,
        now,
    )
    .await?;

    let mut log = delivery_log(
        &ctx.db,
        request.alert_rule_id,
        request.scope_key.as_deref(),
        now,
    )
    .await?;
    // O 🚨 ainda na fila (agrupamento, carência, canal fora) vai sair: o ✅ dele
    // não é órfão, só não pode passar na frente.
    let queued_problem = if request.kind == NotificationKind::Resolved {
        queued_problem(
            &ctx.db,
            request.alert_rule_id,
            request.scope_key.as_deref(),
            None,
        )
        .await?
    } else {
        None
    };
    log.announced |= queued_problem.is_some();

    let decision = policy::decide(&DeliveryInput {
        kind: request.kind,
        severity: request.message.severity,
        policy: request.policy,
        digest,
        log,
        group_last_sent_at: group_last_sent_at(&ctx.db, &group).await?,
        silenced: request.silenced,
        under_maintenance,
        now,
    });

    // Só faz sentido pagar a carência da inibição quando há de fato um pai
    // declarado: sem hierarquia, atrasar a mensagem seria custo sem benefício.
    let inhibitable = request.policy.inhibit_when_parent_down
        && device.is_some_and(|device| device.parent_id.is_some());

    let (status, suppress_reason, mut deliver_after) = match decision {
        Decision::Deliver => (PENDING, None, now),
        Decision::Digest { after } => (PENDING, None, after),
        Decision::Suppress(reason) => (SUPPRESSED, Some(reason), now),
    };
    if status == PENDING && inhibitable {
        deliver_after =
            deliver_after.max(now + Duration::seconds(policy::INHIBITION_GRACE_SECONDS));
    }
    if let Some(problem) = queued_problem {
        deliver_after = deliver_after.max(problem.deliver_after.with_timezone(&Utc));
    }

    notification_outbox::ActiveModel {
        alert_rule_id: Set(request.alert_rule_id),
        scope_key: Set(request.scope_key),
        device_id: Set(request.device_id),
        group_key: Set(group),
        kind: Set(request.kind.as_str().into()),
        title: Set(request.message.title),
        body: Set(request.message.body),
        severity: Set(request.message.severity.as_str().into()),
        metadata: Set(request.message.metadata),
        status: Set(status.into()),
        suppress_reason: Set(suppress_reason.map(|reason| reason.as_str().to_string())),
        inhibitable: Set(inhibitable),
        deliver_after: Set(deliver_after.into()),
        sent_at: Set(None),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await?;

    Ok(decision)
}

/// Entrega o que já venceu, consolidando o que couber numa mensagem só.
///
/// Chamado a cada ciclo do scheduler. Falha de canal **não** sobe (§8.9): se
/// nenhum canal aceitou, a mensagem espera e tenta de novo
/// ([`policy::retry_at`]) até o prazo; se algum aceitou, está entregue, e só os
/// que falharam a recebem depois ([`redelivery`]).
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn dispatch_pending(ctx: &AppContext) -> AppResult<DispatchStats> {
    // Uma instância só de canais por passagem: antes da Fase 4, cada alerta
    // relia o ambiente para montar os quatro destinos do zero.
    let channels = NotificationService::with_default_channels();
    let expired = redelivery::expire(&ctx.db, Utc::now()).await?;
    let mut stats = dispatch_messages(ctx, &channels).await?;
    stats.suppressed += expired;
    redelivery::dispatch(ctx, &channels, &mut stats).await?;
    Ok(stats)
}

async fn dispatch_messages(
    ctx: &AppContext,
    channels: &NotificationService,
) -> AppResult<DispatchStats> {
    let now = Utc::now();
    let revived = revival::revive(&ctx.db, now).await?;
    if revived > 0 {
        tracing::info!(
            revived,
            "problemas que continuam depois do silêncio voltaram para a fila"
        );
    }
    let due = claim_pending_batch(&ctx.db, now).await?;
    if due.is_empty() {
        return Ok(DispatchStats::default());
    }

    // Pré-carrega ancestrais em alerta em lote (evita N+1 durante tempestade em cascata).
    let inhibitable_devices: Vec<i64> = due
        .iter()
        .filter(|row| row.inhibitable)
        .filter_map(|row| row.device_id)
        .collect();
    let explaining_by_device =
        inhibition::explaining_ancestors(&ctx.db, &inhibitable_devices).await?;

    let mut stats = DispatchStats::default();
    let mut deliverable = Vec::with_capacity(due.len());
    let mut suppressed_ids = Vec::new();
    for row in due {
        let ancestor = if row.inhibitable {
            row.device_id
                .and_then(|id| explaining_by_device.get(&id).copied())
        } else {
            None
        };
        if let Some(ancestor) = ancestor {
            tracing::debug!(
                notification_id = row.id,
                device_id = row.device_id,
                ancestor,
                "notificação inibida: o pai do dispositivo está em alerta"
            );
            suppressed_ids.push(row.id);
            stats.suppressed += 1;
            continue;
        }
        deliverable.push(row);
    }
    if !suppressed_ids.is_empty() {
        mark(
            ctx,
            &suppressed_ids,
            SUPPRESSED,
            Some(SuppressReason::Inhibited),
            now,
        )
        .await?;
    }
    let deliverable = settle_problems(ctx, deliverable, &mut stats, now).await?;
    let deliverable = settle_resolutions(ctx, deliverable, &mut stats, now).await?;
    if deliverable.is_empty() {
        return Ok(stats);
    }

    // Os canais com mensagem atrasada não são tentados aqui: a nova entra atrás
    // das outras. O que falhar nesta passagem também não é tentado de novo nela
    // — um canal fora custaria o tempo limite a cada grupo.
    let mut behind: HashMap<String, bool> = redelivery::backlog(&ctx.db)
        .await?
        .into_iter()
        .map(|channel| (channel, true))
        .collect();
    let claimed_ids: Vec<i64> = deliverable.iter().map(|row| row.id).collect();
    let areas = areas_of_rules(&ctx.db, &deliverable).await?;
    let mut groups = by_group(deliverable, &areas).into_iter();
    while let Some(((group, area), rows)) = groups.next() {
        // Heartbeat do claim: uma passagem lenta (canal demorando) não pode
        // parecer abandonada e ser devolvida a `pending` por outra.
        refresh_claim(&ctx.db, &claimed_ids).await?;
        let ids: Vec<i64> = rows.iter().map(|row| row.id).collect();
        let mut message = if rows.len() == 1 {
            single_message(&rows[0])
        } else {
            let label = group_label(&ctx.db, &group).await?;
            formatter::alert_digest(&label, &digest_items(&rows), highest_severity(&rows))
        };
        // A área do alerta (ADR 019): o canal por usuário (Web Push) só
        // entrega a quem tem acesso a ela.
        if let Some(metadata) = message.metadata.as_object_mut() {
            metadata.insert("area".into(), area.id().into());
        } else {
            message.metadata = serde_json::json!({ "area": area.id() });
        }
        let outcomes = channels.attempt_all(ctx, &message, &behind).await;
        let results: Vec<ChannelOutcome> = outcomes.iter().map(|(_, outcome)| *outcome).collect();
        match Delivery::of(&results) {
            Delivery::Rejected if behind.is_empty() => {
                give_up(ctx, &ids, &mut stats, now).await?;
            }
            Delivery::Done | Delivery::Rejected => {
                for (channel, outcome) in outcomes {
                    if outcome == ChannelOutcome::Unreachable {
                        behind.insert(channel, false);
                    }
                }
                for (channel, wake) in &behind {
                    redelivery::queue(&ctx.db, channel, &message, *wake, now).await?;
                }
                stats.delivered += 1;
                if rows.len() > 1 {
                    stats.consolidated += rows.len() as u64;
                }
                mark(ctx, &ids, SENT, None, now).await?;
            }
            Delivery::Retry => {
                retry_later(ctx, &rows, &mut stats, now).await?;
                // Um canal com fila nem foi tentado, e pode ser justamente o
                // que já voltou: a fila dele sai agora, para esta mensagem
                // passar por ele na próxima tentativa.
                for channel in behind
                    .iter()
                    .filter(|(_, wake)| **wake)
                    .map(|(name, _)| name)
                {
                    redelivery::wake(&ctx.db, channel, now).await?;
                }
                // Com todos os canais fora, insistir grupo a grupo só seguraria
                // o ciclo pelo tempo limite de cada um. Os demais voltam logo —
                // e não atrás deste, que pode ser o único problema.
                let untried: Vec<i64> = groups
                    .by_ref()
                    .flat_map(|(_, rows)| rows)
                    .map(|row| row.id)
                    .collect();
                postpone(ctx, &untried, now + Duration::seconds(RECHECK_SECONDS)).await?;
            }
        }
    }

    Ok(stats)
}

/// Os avisos de problema que ainda valem: sai de cena o do alerta silenciado,
/// encerrado ou apagado enquanto a mensagem esperava. Dos que voltaram para a
/// fila ([`revival`]), sai o do problema visto de novo, espera o que ninguém
/// conferiu, cala o do que acabou.
async fn settle_problems(
    ctx: &AppContext,
    rows: Vec<notification_outbox::Model>,
    stats: &mut DispatchStats,
    now: DateTime<Utc>,
) -> AppResult<Vec<notification_outbox::Model>> {
    let events = revival::events_of(&ctx.db, &rows).await?;
    let mut deliverable = Vec::with_capacity(rows.len());
    let mut unknown = Vec::new();
    for row in rows {
        if !announces_problem(&row) {
            deliverable.push(row);
            continue;
        }
        let event = revival::event_id_of(&row).and_then(|id| events.get(&id));
        if let Some(reason) = revival::withdrawal_of(&row, event, now) {
            stats.suppressed += 1;
            mark(ctx, &[row.id], SUPPRESSED, Some(reason), now).await?;
            continue;
        }
        match revival::standing_of(&row, event, now) {
            None | Some(Standing::Confirmed) => deliverable.push(row),
            Some(Standing::Unknown) => unknown.push(row.id),
            Some(Standing::Over(reason)) => {
                stats.suppressed += 1;
                mark(ctx, &[row.id], SUPPRESSED, Some(reason), now).await?;
            }
        }
    }
    postpone(ctx, &unknown, now + Duration::seconds(RECHECK_SECONDS)).await?;
    Ok(deliverable)
}

/// O ✅ sai junto com o 🚨 dele ou depois: espera o que ainda está na fila e cala
/// se o 🚨 acabou engolido.
async fn settle_resolutions(
    ctx: &AppContext,
    rows: Vec<notification_outbox::Model>,
    stats: &mut DispatchStats,
    now: DateTime<Utc>,
) -> AppResult<Vec<notification_outbox::Model>> {
    let announcing: HashSet<(Option<i64>, Option<String>)> = rows
        .iter()
        .filter(|row| announces_problem(row))
        .map(|row| (row.alert_rule_id, row.scope_key.clone()))
        .collect();
    let mut deliverable = Vec::with_capacity(rows.len());
    for row in rows {
        let in_this_batch = announcing.contains(&(row.alert_rule_id, row.scope_key.clone()));
        if row.kind != NotificationKind::Resolved.as_str() || in_this_batch {
            deliverable.push(row);
            continue;
        }
        let scope = row.scope_key.as_deref();
        if let Some(problem) =
            queued_problem(&ctx.db, row.alert_rule_id, scope, Some(row.id)).await?
        {
            let recheck = now + Duration::seconds(RECHECK_SECONDS);
            let after = recheck.max(problem.deliver_after.with_timezone(&Utc));
            postpone(ctx, &[row.id], after).await?;
        } else if delivery_log(&ctx.db, row.alert_rule_id, scope, now)
            .await?
            .announced
        {
            deliverable.push(row);
        } else {
            stats.suppressed += 1;
            mark(
                ctx,
                &[row.id],
                SUPPRESSED,
                Some(SuppressReason::Unannounced),
                now,
            )
            .await?;
        }
    }
    Ok(deliverable)
}

fn announces_problem(row: &notification_outbox::Model) -> bool {
    row.kind
        .parse()
        .is_ok_and(NotificationKind::announces_problem)
}

/// O aviso de problema do par (regra, alvo) que ainda está na fila, anterior à
/// linha `before`.
async fn queued_problem<C: ConnectionTrait>(
    db: &C,
    alert_rule_id: Option<i64>,
    scope_key: Option<&str>,
    before: Option<i64>,
) -> AppResult<Option<notification_outbox::Model>> {
    let mut query = notification_outbox::Entity::find()
        .filter(pair_filter(alert_rule_id, scope_key))
        .filter(notification_outbox::Column::Status.is_in([PENDING, PROCESSING]))
        .filter(notification_outbox::Column::Kind.is_in([
            NotificationKind::Problem.as_str(),
            NotificationKind::Flapping.as_str(),
        ]))
        .order_by_desc(notification_outbox::Column::Id);
    if let Some(before) = before {
        query = query.filter(notification_outbox::Column::Id.lt(before));
    }
    Ok(query.one(db).await?)
}

/// Nenhum canal aceitou: cada linha volta no seu tempo, e a que esgotou o prazo
/// fica registrada como não entregue.
async fn retry_later(
    ctx: &AppContext,
    rows: &[notification_outbox::Model],
    stats: &mut DispatchStats,
    now: DateTime<Utc>,
) -> AppResult<()> {
    let mut expired = Vec::new();
    for row in rows {
        match policy::retry_at(revival::waiting_since(row), now) {
            Some(after) => postpone(ctx, &[row.id], after).await?,
            None => expired.push(row.id),
        }
    }
    tracing::warn!(
        rows = rows.len(),
        expired = expired.len(),
        "nenhum canal aceitou a notificação; nova tentativa agendada"
    );
    give_up(ctx, &expired, stats, now).await
}

pub(super) async fn give_up(
    ctx: &AppContext,
    ids: &[i64],
    stats: &mut DispatchStats,
    now: DateTime<Utc>,
) -> AppResult<()> {
    stats.suppressed += ids.len() as u64;
    mark(ctx, ids, SUPPRESSED, Some(SuppressReason::Undelivered), now).await
}

/// Devolve à fila linhas que esta passagem reservou, para depois de `after`.
pub(super) async fn postpone(ctx: &AppContext, ids: &[i64], after: DateTime<Utc>) -> AppResult<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let after: sea_orm::prelude::DateTimeWithTimeZone = after.into();
    notification_outbox::Entity::update_many()
        .col_expr(
            notification_outbox::Column::Status,
            sea_orm::sea_query::Expr::value(PENDING),
        )
        .col_expr(
            notification_outbox::Column::SentAt,
            sea_orm::sea_query::Expr::value(Option::<sea_orm::prelude::DateTimeWithTimeZone>::None),
        )
        .col_expr(
            notification_outbox::Column::DeliverAfter,
            sea_orm::sea_query::Expr::value(after),
        )
        .filter(notification_outbox::Column::Id.is_in(ids.iter().copied()))
        .filter(notification_outbox::Column::Status.eq(PROCESSING))
        .exec(&ctx.db)
        .await?;
    Ok(())
}

/// Reserva atomicamente um lote de notificações vencidas dentro de `begin_write`,
/// impedindo envios duplicados quando duas passagens do agendador se sobrepõem.
///
/// No PostgreSQL o `SELECT ... FOR UPDATE SKIP LOCKED` trava as linhas lidas
/// até o commit: outra passagem simultânea pula essas linhas em vez de lê-las
/// como `pending`. No SQLite a cláusula some e o `BEGIN IMMEDIATE` já
/// serializa as passagens. O lote devolvido é só o que **esta** passagem
/// efetivamente marcou (`rows_affected` conferido; divergência relê).
async fn claim_pending_batch(
    db: &DatabaseConnection,
    now: DateTime<Utc>,
) -> AppResult<Vec<notification_outbox::Model>> {
    claim_due(
        db,
        Condition::all().add(notification_outbox::Column::Kind.ne(redelivery::KIND)),
        DISPATCH_BATCH,
        now,
    )
    .await
}

/// O claim de [`claim_pending_batch`] para o recorte `only` do diário, até
/// `limit` linhas.
pub(super) async fn claim_due(
    db: &DatabaseConnection,
    only: Condition,
    limit: u64,
    now: DateTime<Utc>,
) -> AppResult<Vec<notification_outbox::Model>> {
    let txn = begin_write(db).await?;
    let stale_before: sea_orm::prelude::DateTimeWithTimeZone =
        (now - Duration::minutes(STALE_CLAIM_MINUTES)).into();
    // Recupera linhas presas em `processing` caso o processo tenha morrido no meio.
    notification_outbox::Entity::update_many()
        .col_expr(
            notification_outbox::Column::Status,
            sea_orm::sea_query::Expr::value(PENDING),
        )
        .col_expr(
            notification_outbox::Column::SentAt,
            sea_orm::sea_query::Expr::value(Option::<sea_orm::prelude::DateTimeWithTimeZone>::None),
        )
        .filter(notification_outbox::Column::Status.eq(PROCESSING))
        .filter(notification_outbox::Column::SentAt.lt(stale_before))
        .exec(&txn)
        .await?;

    let due = notification_outbox::Entity::find()
        .filter(notification_outbox::Column::Status.eq(PENDING))
        .filter(notification_outbox::Column::DeliverAfter.lte(now))
        .filter(only)
        .order_by_asc(notification_outbox::Column::Id)
        .limit(limit)
        .lock_with_behavior(
            sea_orm::sea_query::LockType::Update,
            sea_orm::sea_query::LockBehavior::SkipLocked,
        )
        .all(&txn)
        .await?;
    if due.is_empty() {
        txn.commit().await?;
        return Ok(Vec::new());
    }

    let ids: Vec<i64> = due.iter().map(|row| row.id).collect();
    let stamp: sea_orm::prelude::DateTimeWithTimeZone = now.into();
    let claimed = notification_outbox::Entity::update_many()
        .col_expr(
            notification_outbox::Column::Status,
            sea_orm::sea_query::Expr::value(PROCESSING),
        )
        .col_expr(
            notification_outbox::Column::SentAt,
            sea_orm::sea_query::Expr::value(Some(stamp)),
        )
        .filter(notification_outbox::Column::Id.is_in(ids.clone()))
        .filter(notification_outbox::Column::Status.eq(PENDING))
        .exec(&txn)
        .await?;
    let due = if claimed.rows_affected == due.len() as u64 {
        due
    } else {
        // Alguma linha mudou de dono entre a leitura e o UPDATE: devolve só o
        // que ficou com o carimbo desta passagem.
        notification_outbox::Entity::find()
            .filter(notification_outbox::Column::Id.is_in(ids))
            .filter(notification_outbox::Column::Status.eq(PROCESSING))
            .filter(notification_outbox::Column::SentAt.eq(stamp))
            .order_by_asc(notification_outbox::Column::Id)
            .all(&txn)
            .await?
    };
    txn.commit().await?;
    Ok(due)
}

/// Renova o carimbo das linhas que esta passagem ainda tem em `processing`.
async fn refresh_claim<C: ConnectionTrait>(db: &C, ids: &[i64]) -> AppResult<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let stamp: sea_orm::prelude::DateTimeWithTimeZone = Utc::now().into();
    notification_outbox::Entity::update_many()
        .col_expr(
            notification_outbox::Column::SentAt,
            sea_orm::sea_query::Expr::value(Some(stamp)),
        )
        .filter(notification_outbox::Column::Id.is_in(ids.iter().copied()))
        .filter(notification_outbox::Column::Status.eq(PROCESSING))
        .exec(db)
        .await?;
    Ok(())
}

/// Um lote que sai numa mensagem só: o grupo de correlação e a área.
type GroupKey = (String, Area);

/// Agrupa preservando a ordem de chegada dos grupos e das linhas.
///
/// Áreas diferentes não dividem a mensagem: a consolidada é entregue a quem vê
/// a área dela (ADR 019), e misturar levaria o alerta de uma a quem não a vê.
fn by_group(
    rows: Vec<notification_outbox::Model>,
    areas: &HashMap<i64, Area>,
) -> Vec<(GroupKey, Vec<notification_outbox::Model>)> {
    let mut order: Vec<GroupKey> = Vec::new();
    let mut grouped: HashMap<GroupKey, Vec<notification_outbox::Model>> = HashMap::new();
    for row in rows {
        let area = row
            .alert_rule_id
            .and_then(|id| areas.get(&id).copied())
            .unwrap_or(Area::Core);
        let key = (row.group_key.clone(), area);
        if !grouped.contains_key(&key) {
            order.push(key.clone());
        }
        grouped.entry(key).or_default().push(row);
    }
    order
        .into_iter()
        .filter_map(|key| grouped.remove(&key).map(|rows| (key, rows)))
        .collect()
}

pub(super) fn single_message(row: &notification_outbox::Model) -> NotificationMessage {
    let mut metadata = row.metadata.clone();
    if let Some(metadata) = metadata.as_object_mut() {
        metadata.remove(revival::REVIVAL);
    }
    NotificationMessage {
        title: row.title.clone(),
        body: row.body.clone(),
        severity: Severity::parse(&row.severity),
        metadata,
    }
}

/// A área de cada regra das linhas (pelo modelo do catálogo). Regra manual ou
/// já removida: o Núcleo, que todo usuário vê.
async fn areas_of_rules<C: ConnectionTrait>(
    db: &C,
    rows: &[notification_outbox::Model],
) -> AppResult<HashMap<i64, Area>> {
    let rule_ids: HashSet<i64> = rows.iter().filter_map(|row| row.alert_rule_id).collect();
    if rule_ids.is_empty() {
        return Ok(HashMap::new());
    }
    Ok(alert_rules::Entity::find()
        .filter(alert_rules::Column::Id.is_in(rule_ids))
        .all(db)
        .await?
        .iter()
        .map(|rule| {
            let area = rule
                .template_key
                .as_deref()
                .and_then(templates::find)
                .map_or(Area::Core, |template| template.category.area());
            (rule.id, area)
        })
        .collect())
}

/// Os pares (título, corpo) que a mensagem consolidada enumera.
fn digest_items(rows: &[notification_outbox::Model]) -> Vec<(String, String)> {
    rows.iter()
        .map(|row| (row.title.clone(), row.body.clone()))
        .collect()
}

/// A maior severidade do lote manda no cabeçalho: um crítico no meio de oito
/// avisos não pode chegar rotulado como aviso.
fn highest_severity(rows: &[notification_outbox::Model]) -> Severity {
    rows.iter()
        .map(|row| Severity::parse(&row.severity))
        .max_by_key(|severity| match severity {
            Severity::Info => 0,
            Severity::Warning => 1,
            Severity::Critical => 2,
        })
        .unwrap_or(Severity::Warning)
}

/// Nome legível do grupo, resolvido só quando há mensagem consolidada.
async fn group_label<C: ConnectionTrait>(db: &C, group: &str) -> AppResult<String> {
    if let Some(id) = group
        .strip_prefix("site:")
        .and_then(|id| id.parse::<i64>().ok())
    {
        if let Some(site) = sites::Entity::find_by_id(id).one(db).await? {
            return Ok(site.name);
        }
    }
    if let Some(id) = group
        .strip_prefix("device:")
        .and_then(|id| id.parse::<i64>().ok())
    {
        if let Some(device) = devices::Entity::find_by_id(id).one(db).await? {
            return Ok(device.name);
        }
    }
    Ok("vários alvos".to_string())
}

/// Marca as linhas com o desfecho. `sent_at` é carimbado nos dois casos: o
/// cooldown e o agrupamento medem do instante da **decisão**, e uma linha
/// suprimida por inibição não deve reabrir a janela do grupo.
pub(super) async fn mark(
    ctx: &AppContext,
    ids: &[i64],
    status: &str,
    reason: Option<SuppressReason>,
    now: DateTime<Utc>,
) -> AppResult<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let stamp: sea_orm::prelude::DateTimeWithTimeZone = now.into();
    notification_outbox::Entity::update_many()
        .col_expr(
            notification_outbox::Column::Status,
            sea_orm::sea_query::Expr::value(status),
        )
        .col_expr(
            notification_outbox::Column::SuppressReason,
            sea_orm::sea_query::Expr::value(reason.map(|reason| reason.as_str())),
        )
        .col_expr(
            notification_outbox::Column::SentAt,
            sea_orm::sea_query::Expr::value(if status == SENT { Some(stamp) } else { None }),
        )
        .filter(notification_outbox::Column::Id.is_in(ids.to_vec()))
        .exec(&ctx.db)
        .await?;
    Ok(())
}

/// Filtro do par (regra, alvo). `NULL` precisa de `IS NULL`: `= NULL` nunca
/// casa, e o par sem regra existe — uma regra apagada deixa o histórico dela.
fn pair_filter(alert_rule_id: Option<i64>, scope_key: Option<&str>) -> Condition {
    let by_rule = match alert_rule_id {
        Some(id) => notification_outbox::Column::AlertRuleId.eq(id),
        None => notification_outbox::Column::AlertRuleId.is_null(),
    };
    let by_scope = match scope_key {
        Some(key) => notification_outbox::Column::ScopeKey.eq(key),
        None => notification_outbox::Column::ScopeKey.is_null(),
    };
    Condition::all().add(by_rule).add(by_scope)
}

/// O que já foi entregue para o par (regra, alvo).
///
/// Duas consultas curtas em vez de uma varredura: a última mensagem entregue
/// (que diz se há problema anunciado em aberto) e a última mensagem de
/// **problema** (que ancora o cooldown). O `now` entra só para não considerar
/// entregas com carimbo no futuro, que um relógio desacertado poderia gravar.
async fn delivery_log<C: ConnectionTrait>(
    db: &C,
    alert_rule_id: Option<i64>,
    scope_key: Option<&str>,
    now: DateTime<Utc>,
) -> AppResult<DeliveryLog> {
    let base = || {
        notification_outbox::Entity::find()
            .filter(pair_filter(alert_rule_id, scope_key))
            .filter(notification_outbox::Column::Status.eq(SENT))
            .filter(notification_outbox::Column::SentAt.lte(now))
            .order_by_desc(notification_outbox::Column::Id)
    };

    let announced = base()
        .one(db)
        .await?
        .and_then(|row| row.kind.parse::<NotificationKind>().ok())
        .is_some_and(NotificationKind::announces_problem);

    let last_problem_at = base()
        .filter(notification_outbox::Column::Kind.is_in([
            NotificationKind::Problem.as_str(),
            NotificationKind::Flapping.as_str(),
        ]))
        .one(db)
        .await?
        .and_then(|row| row.sent_at)
        .map(|at| at.with_timezone(&Utc));

    Ok(DeliveryLog {
        last_problem_at,
        announced,
    })
}

/// Última entrega de qualquer mensagem do grupo correlato.
async fn group_last_sent_at<C: ConnectionTrait>(
    db: &C,
    group: &str,
) -> AppResult<Option<DateTime<Utc>>> {
    // Pelo instante, e não pelo id: a linha que esperou sai depois das novas.
    Ok(notification_outbox::Entity::find()
        .filter(notification_outbox::Column::GroupKey.eq(group))
        .filter(notification_outbox::Column::Status.eq(SENT))
        .filter(notification_outbox::Column::SentAt.is_not_null())
        .order_by_desc(notification_outbox::Column::SentAt)
        .one(db)
        .await?
        .and_then(|row| row.sent_at)
        .map(|at| at.with_timezone(&Utc)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn linha(id: i64, group: &str, severity: &str) -> notification_outbox::Model {
        let now = Utc::now().into();
        notification_outbox::Model {
            id,
            alert_rule_id: Some(1),
            scope_key: Some(format!("monitor:{id}")),
            device_id: None,
            group_key: group.into(),
            kind: "problem".into(),
            title: format!("Alerta {id}"),
            body: format!("Corpo {id}"),
            severity: severity.into(),
            metadata: json!({}),
            status: PENDING.into(),
            suppress_reason: None,
            inhibitable: false,
            deliver_after: now,
            sent_at: None,
            created_at: now,
        }
    }

    #[test]
    fn o_grupo_prefere_o_site_e_cai_para_o_dispositivo() {
        assert_eq!(group_key(Some(3), Some(12)), "site:3");
        assert_eq!(group_key(None, Some(12)), "device:12");
        assert_eq!(group_key(None, None), "global");
    }

    #[test]
    fn o_agrupamento_preserva_a_ordem_de_chegada() {
        let grupos = by_group(
            vec![
                linha(1, "site:1", "warning"),
                linha(2, "site:2", "warning"),
                linha(3, "site:1", "warning"),
            ],
            &HashMap::new(),
        );
        let chaves: Vec<&str> = grupos
            .iter()
            .map(|((group, _), _)| group.as_str())
            .collect();
        assert_eq!(chaves, ["site:1", "site:2"]);
        assert_eq!(grupos[0].1.len(), 2);
        assert_eq!(grupos[1].1.len(), 1);
    }

    #[test]
    fn a_maior_severidade_do_lote_manda_no_cabecalho() {
        let rows = [
            linha(1, "site:1", "info"),
            linha(2, "site:1", "critical"),
            linha(3, "site:1", "warning"),
        ];
        assert_eq!(highest_severity(&rows), Severity::Critical);
        assert_eq!(highest_severity(&rows[..1]), Severity::Info);
        assert_eq!(highest_severity(&[]), Severity::Warning);
    }

    #[test]
    fn a_mensagem_avulsa_e_a_propria_linha() {
        let message = single_message(&linha(7, "site:1", "critical"));
        assert_eq!(message.title, "Alerta 7");
        assert_eq!(message.body, "Corpo 7");
        assert_eq!(message.severity, Severity::Critical);
    }

    #[test]
    fn as_estatisticas_somam_os_tres_desfechos() {
        let stats = DispatchStats {
            delivered: 2,
            consolidated: 8,
            suppressed: 3,
        };
        assert_eq!(stats.total(), 13);
        assert_eq!(DispatchStats::default().total(), 0);
    }

    async fn banco() -> DatabaseConnection {
        use crate::test_schema::{MigratorTrait, TestMigrator as Migrator};
        let db = sea_orm::Database::connect(
            sea_orm::ConnectOptions::new("sqlite::memory:".to_owned())
                .max_connections(1)
                .min_connections(1)
                .to_owned(),
        )
        .await
        .expect("banco");
        Migrator::up(&db, None).await.expect("migrations");
        db
    }

    async fn enfileirada(
        db: &DatabaseConnection,
        status: &str,
        sent_at: Option<DateTime<Utc>>,
    ) -> i64 {
        let now = Utc::now();
        notification_outbox::ActiveModel {
            group_key: Set(GLOBAL_GROUP.into()),
            kind: Set("problem".into()),
            title: Set("t".into()),
            body: Set("b".into()),
            severity: Set("warning".into()),
            metadata: Set(json!({})),
            status: Set(status.into()),
            inhibitable: Set(false),
            deliver_after: Set((now - Duration::seconds(1)).into()),
            sent_at: Set(sent_at.map(Into::into)),
            created_at: Set(now.into()),
            ..Default::default()
        }
        .insert(db)
        .await
        .expect("linha")
        .id
    }

    #[tokio::test]
    async fn o_claim_entrega_cada_linha_a_uma_passagem_so() {
        let db = banco().await;
        let id = enfileirada(&db, PENDING, None).await;

        let primeira = claim_pending_batch(&db, Utc::now()).await.expect("claim");
        let segunda = claim_pending_batch(&db, Utc::now()).await.expect("claim");

        assert_eq!(primeira.iter().map(|row| row.id).collect::<Vec<_>>(), [id]);
        assert!(segunda.is_empty(), "a linha já é da primeira passagem");
    }

    #[tokio::test]
    async fn so_o_claim_sem_progresso_volta_para_a_fila() {
        let db = banco().await;
        let now = Utc::now();
        let abandonada = enfileirada(&db, PROCESSING, Some(now - Duration::minutes(10))).await;
        let viva = enfileirada(&db, PROCESSING, Some(now - Duration::minutes(10))).await;
        // A passagem viva renovou o carimbo do claim dela.
        refresh_claim(&db, &[viva]).await.expect("heartbeat");

        let lote = claim_pending_batch(&db, now).await.expect("claim");

        assert_eq!(
            lote.iter().map(|row| row.id).collect::<Vec<_>>(),
            [abandonada]
        );
    }
}
