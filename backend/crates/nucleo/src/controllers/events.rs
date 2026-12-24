//! Historico de alertas e stream SSE de eventos de dominio.

use axum::extract::{Extension, Query};
use axum::http::{header, HeaderValue};
use axum::response::{
    sse::{Event, KeepAlive, Sse},
    IntoResponse,
};
use chrono::Utc;
use loco_rs::{auth::jwt::UserClaims, prelude::*};
use netmonitor_core::{
    areas::AreaPolicies,
    events::{EncodedEvent, EventAudience},
    roles::AreaAccess,
};
use sea_orm::{DatabaseConnection, EntityTrait, QueryOrder, QuerySelect};
use std::convert::Infallible;
use std::sync::Arc;
use tokio::sync::{broadcast, mpsc};
use tokio_stream::{wrappers::ReceiverStream, StreamExt};

use crate::{
    dtos::{
        alerts::{
            HourlyDistributionBin, HourlyDistributionQuery, HourlyDistributionResponse,
            HourlyDistributionTotals,
        },
        resources::PaginationQuery,
    },
    models::alert_events,
    services::{
        auth::session::{self, SessionClaims, STREAM_LIFETIME},
        events::{DomainEvent, EventBus, Interests, Presence},
        shared::{
            errors::AppResult,
            pagination::{paginate, PaginatedResponse},
        },
    },
    views::alerts::serialize_events,
};

/// `GET /api/events` — histórico paginado no envelope `{ data, meta }`, com
/// `device` e `monitor` achatados como na Central de Alertas.
async fn index(
    State(ctx): State<AppContext>,
    Query(query): Query<PaginationQuery>,
) -> AppResult<Response> {
    let page = paginate(
        &ctx.db,
        alert_events::Entity::find()
            .order_by_desc(crate::models::_entities::alert_events::Column::CreatedAt)
            // Desempate estável: sem ele, alertas do mesmo instante repetem ou
            // somem na virada da página.
            .order_by_desc(crate::models::_entities::alert_events::Column::Id),
        query.page.unwrap_or(1),
        query.limit.unwrap_or(20),
        |row| row,
    )
    .await?;
    Ok(format::json(PaginatedResponse {
        data: serialize_events(&ctx.db, page.data).await?,
        meta: page.meta,
    })?)
}

/// `GET /api/events/stream?interest=docker` — o barramento SSE global.
///
/// `interest` lista (por vírgula) os dados caros que esta aba exibe agora; só
/// enquanto alguma aba os declara a fonte os produz (ARQ-05).
#[derive(Debug, serde::Deserialize)]
struct StreamQuery {
    interest: Option<String>,
}

/// Um quadro da conexão: o JSON e se é o primeiro (que leva o `retry`).
type Frame = (Arc<str>, bool);

/// Envia o que esta conexão pode ver; `false` quando ela acabou: o navegador
/// fechou, ou o token dela deixou de valer (com o aviso entregue ou, na sessão
/// que trocou a própria senha, sem ele).
async fn send_admitted(
    sender: &mpsc::Sender<Frame>,
    audience: &mut EventAudience,
    events: impl IntoIterator<Item = Arc<EncodedEvent>>,
) -> bool {
    for encoded in events {
        if !audience.admits(&encoded.event) {
            if audience.is_revoked() {
                return false;
            }
            continue;
        }
        if sender
            .send((Arc::clone(&encoded.json), false))
            .await
            .is_err()
            || audience.is_revoked()
        {
            return false;
        }
    }
    true
}

/// Leva o barramento até uma conexão SSE, enquanto ela estiver aberta e a
/// sessão dela (`claims`) valer. Voltar no fechamento solta o `sender`, e o
/// stream termina depois do que já estava na fila.
async fn relay(
    db: &DatabaseConnection,
    claims: &UserClaims,
    bus: &EventBus,
    mut audience: EventAudience,
    mut updates: broadcast::Receiver<Arc<EncodedEvent>>,
    snapshots: Vec<Arc<EncodedEvent>>,
    sender: &mpsc::Sender<Frame>,
) {
    let connected = EncodedEvent::new(DomainEvent {
        event_type: "stream:connected".into(),
        payload: serde_json::json!({}),
        occurred_at: Utc::now().to_rfc3339(),
    });
    // `retry` vai junto do primeiro quadro (§11.1): o `EventSource` do
    // navegador tem backoff próprio, e sem esta linha uma queda de rede
    // pode deixar o painel mudo por muito mais do que os 3 s combinados.
    if sender
        .send((Arc::clone(&connected.json), true))
        .await
        .is_err()
    {
        return;
    }
    // Estado inicial dos recursos em tempo real (Docker de cada host):
    // chega logo após o `connected`, sem esperar o próximo ciclo.
    if !send_admitted(sender, &mut audience, snapshots).await {
        return;
    }
    loop {
        let received = tokio::select! {
            () = sender.closed() => return,
            res = updates.recv() => res,
        };
        match received {
            Ok(encoded) => {
                if !send_admitted(sender, &mut audience, [encoded]).await {
                    return;
                }
            }
            Err(broadcast::error::RecvError::Lagged(skipped)) => {
                let resync = EncodedEvent::new(DomainEvent {
                    event_type: "stream:resync".into(),
                    payload: serde_json::json!({ "skipped": skipped }),
                    occurred_at: Utc::now().to_rfc3339(),
                });
                if sender
                    .send((Arc::clone(&resync.json), false))
                    .await
                    .is_err()
                {
                    return;
                }
                // Entre os perdidos pode estar a mudança de acesso deste
                // usuário ou o último estado de um recurso: os dois são
                // refeitos agora, e não na próxima coleta. O perdido também
                // pode ter sido o fim da sessão: só o token diz, porque a
                // conta continua ativa quando a senha muda. Na dúvida, fecha —
                // quem reconectar passa pelo guarda.
                let Ok((_, access)) = session_access(db, claims).await else {
                    return;
                };
                audience.set_access(access);
                let snapshots = bus.current_encoded_snapshots();
                if !send_admitted(sender, &mut audience, snapshots).await {
                    return;
                }
            }
            Err(broadcast::error::RecvError::Closed) => return,
        }
    }
}

/// O dono do token e o que ele pode ver agora; erro quando a sessão não vale.
async fn session_access(
    db: &DatabaseConnection,
    claims: &UserClaims,
) -> AppResult<(i64, AreaAccess)> {
    let user = session::user_of(db, claims).await?;
    Ok((user.id, AreaAccess::of_user(&user)?))
}

async fn stream(
    State(ctx): State<AppContext>,
    Extension(claims): Extension<SessionClaims>,
    Query(query): Query<StreamQuery>,
) -> AppResult<Response> {
    let bus = EventBus::from_context(&ctx)?;
    // Assina antes de ler a sessão: o fim dela entre o guarda e a assinatura
    // não passaria por aqui.
    let updates = bus.subscribe_encoded();
    // Papel por área (ADR 019): esta conexão só recebe o que o usuário pode ver.
    let (user_id, access) = session_access(&ctx.db, &claims).await?;
    let interest =
        Interests::from_context(&ctx).connect(query.interest.as_deref().unwrap_or_default());
    // Enquanto o stream estiver aberto, o usuário conta como online: um pedido
    // de aprovação da IA chega na tela, não como notificação no celular.
    let presence = Presence::from_context(&ctx).connect(user_id);
    let audience = EventAudience::new(Some(user_id), access, AreaPolicies::from_context(&ctx))
        .of_session(Some(&session::session_id(&claims)));
    let snapshots = bus.current_encoded_snapshots();
    let (sender, receiver) = mpsc::channel::<Frame>(32);
    let db = ctx.db.clone();
    tokio::spawn(async move {
        let connection = relay(&db, &claims, &bus, audience, updates, snapshots, &sender);
        let _ = tokio::time::timeout(STREAM_LIFETIME, connection).await;
    });
    let stream = ReceiverStream::new(receiver).map(move |(json, first)| {
        // Os guardas vivem com o stream: o navegador fechou, eles caem junto.
        let _presence = &presence;
        let _interest = &interest;
        let frame = Event::default().data(json.as_ref());
        Ok::<Event, Infallible>(if first {
            frame.retry(std::time::Duration::from_millis(3_000))
        } else {
            frame
        })
    });
    let mut response = Sse::new(stream)
        .keep_alive(
            KeepAlive::new()
                .interval(std::time::Duration::from_secs(25))
                .text("keep-alive"),
        )
        .into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache, no-transform"),
    );
    headers.insert(header::CONNECTION, HeaderValue::from_static("keep-alive"));
    headers.insert("x-accel-buffering", HeaderValue::from_static("no"));
    Ok(response)
}

/// O começo da hora do instante.
fn hour_floor(at: chrono::DateTime<Utc>) -> chrono::DateTime<Utc> {
    use chrono::{DurationRound, TimeDelta};
    at.duration_trunc(TimeDelta::hours(1)).unwrap_or(at)
}

/// `GET /api/events/hourly-distribution` — agregação de eventos por hora (padrão últimas 6h).
async fn hourly_distribution(
    State(ctx): State<AppContext>,
    Query(query): Query<HourlyDistributionQuery>,
) -> AppResult<Response> {
    use chrono::{Duration, Timelike};
    use sea_orm::{ColumnTrait, QueryFilter};

    let hours_count = query.hours.unwrap_or(6).clamp(1, 48);
    let now = Utc::now();

    // 1. Inicializa os baldes de horas ordenados cronologicamente
    let mut bins: Vec<HourlyDistributionBin> = Vec::with_capacity(hours_count as usize);
    for i in 0..hours_count {
        let bin_time = now - Duration::hours(hours_count - 1 - i);
        let hour = bin_time.hour();
        let label = format!("{:02}:00", hour);
        bins.push(HourlyDistributionBin {
            label,
            hour,
            timestamp: bin_time.to_rfc3339(),
            critical: 0,
            warning: 0,
            info: 0,
        });
    }

    // 2. Consulta apenas `created_at` e `severity` criados no período (sem transferir JSON `data`)
    let cutoff = hour_floor(now) - Duration::hours(hours_count - 1);
    let rows: Vec<(sea_orm::prelude::DateTimeWithTimeZone, String)> = alert_events::Entity::find()
        .select_only()
        .column(crate::models::_entities::alert_events::Column::CreatedAt)
        .column(crate::models::_entities::alert_events::Column::Severity)
        .filter(crate::models::_entities::alert_events::Column::CreatedAt.gte(cutoff))
        .filter(crate::models::_entities::alert_events::Column::CreatedAt.lte(now))
        .into_tuple()
        .all(&ctx.db)
        .await?;

    let mut totals = HourlyDistributionTotals {
        critical: 0,
        warning: 0,
        info: 0,
        total: 0,
    };

    // 3. Distribui os eventos nos baldes
    for (created_at, severity) in rows {
        let row_time = created_at.with_timezone(&Utc);
        // Pela hora do relógio, que é o rótulo da barra: às 14h10, o alerta das
        // 13h50 é das 13h, e não "da última hora".
        let hours_ago = (hour_floor(now) - hour_floor(row_time)).num_hours();

        if hours_ago >= 0 && hours_ago < hours_count {
            let bin_idx = (hours_count - 1 - hours_ago) as usize;
            if let Some(bin) = bins.get_mut(bin_idx) {
                if severity.eq_ignore_ascii_case("critical")
                    || severity.eq_ignore_ascii_case("error")
                {
                    bin.critical += 1;
                    totals.critical += 1;
                } else if severity.eq_ignore_ascii_case("warning") {
                    bin.warning += 1;
                    totals.warning += 1;
                } else {
                    bin.info += 1;
                    totals.info += 1;
                }
                totals.total += 1;
            }
        }
    }

    Ok(format::json(HourlyDistributionResponse {
        hours: hours_count,
        bins,
        totals,
    })?)
}

pub fn routes() -> Routes {
    Routes::new()
        .prefix("/events")
        .add("/", get(index))
        .add("/stream", get(stream))
        .add("/hourly-distribution", get(hourly_distribution))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::users;
    use netmonitor_core::{
        areas::{Area, AreaPolicy, Consequence, Evidence},
        roles::Role,
    };
    use sea_orm::{ActiveModelTrait, IntoActiveModel, Set};

    /// Só o que o público do SSE consulta: os eventos `vpn:` são da VPN.
    struct SoVpn;

    #[async_trait::async_trait]
    impl AreaPolicy for SoVpn {
        fn area(&self) -> Area {
            Area::Vpn
        }

        async fn evidence(&self, _db: &DatabaseConnection) -> AppResult<Evidence> {
            unreachable!("o SSE não consulta")
        }

        async fn consequences(&self, _db: &DatabaseConnection) -> AppResult<Vec<Consequence>> {
            unreachable!("o SSE não consulta")
        }

        fn event_prefixes(&self) -> &'static [&'static str] {
            &["vpn:"]
        }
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

    async fn ana(db: &DatabaseConnection) -> users::Model {
        users::ActiveModel {
            email: Set("a@b.c".into()),
            password: Set("x".into()),
            name: Set("Ana".into()),
            role: Set("viewer".into()),
            active: Set(true),
            ..Default::default()
        }
        .insert(db)
        .await
        .expect("usuário")
    }

    /// Os tipos que chegaram, e se a conexão fechou sozinha.
    async fn recebidos(mut receiver: mpsc::Receiver<Frame>) -> (Vec<String>, bool) {
        let mut tipos = Vec::new();
        let espera = std::time::Duration::from_secs(2);
        loop {
            match tokio::time::timeout(espera, receiver.recv()).await {
                Ok(Some((json, _))) => {
                    let event: serde_json::Value = serde_json::from_str(&json).unwrap();
                    tipos.push(event["type"].as_str().unwrap().to_string());
                }
                Ok(None) => return (tipos, true),
                Err(_) => return (tipos, false),
            }
        }
    }

    fn avisa_acesso(bus: &EventBus, user_id: i64, role: &str) {
        bus.publish_ephemeral(
            "user:access_updated",
            serde_json::json!({ "userId": user_id, "role": role, "areaRoles": {} }),
        );
    }

    #[tokio::test]
    async fn sessao_encerrada_entrega_o_aviso_e_fecha_a_conexao() {
        let db = banco().await;
        let user = ana(&db).await;
        let claims = session::claims_for_tests(&user);
        let bus = EventBus::create();
        let access = AreaAccess::of_user(&user).unwrap();
        let audience = EventAudience::new(Some(user.id), access, AreaPolicies::default());
        let updates = bus.subscribe_encoded();
        // Mudar de papel não fecha; o fim da sessão fecha, e o cadastro editado
        // logo depois não a reabre.
        avisa_acesso(&bus, user.id, "operator");
        bus.publish_ephemeral("monitor:result", serde_json::json!({}));
        avisa_acesso(&bus, user.id, netmonitor_core::roles::REVOKED_ROLE);
        avisa_acesso(&bus, user.id, "operator");
        bus.publish_ephemeral("monitor:result", serde_json::json!({}));
        let (sender, receiver) = mpsc::channel::<Frame>(64);
        let leitor = bus.clone();
        tokio::spawn(async move {
            relay(&db, &claims, &leitor, audience, updates, vec![], &sender).await;
        });

        let (tipos, fechou) = recebidos(receiver).await;
        assert_eq!(
            tipos,
            [
                "stream:connected",
                "user:access_updated",
                "monitor:result",
                "user:access_updated"
            ]
        );
        assert!(fechou);
    }

    #[tokio::test]
    async fn fim_da_sessao_perdido_no_atraso_tambem_fecha_a_conexao() {
        let db = banco().await;
        let user = ana(&db).await;
        let claims = session::claims_for_tests(&user);
        let bus = EventBus::create();
        let access = AreaAccess::of_user(&user).unwrap();
        let audience = EventAudience::new(Some(user.id), access, AreaPolicies::default());
        let updates = bus.subscribe_encoded();
        // A senha muda, a conta segue ativa e o aviso se perde na rajada.
        avisa_acesso(&bus, user.id, netmonitor_core::roles::REVOKED_ROLE);
        let mut trocada = user.into_active_model();
        trocada.password = Set("y".into());
        trocada.update(&db).await.expect("senha nova");
        for _ in 0..1_100 {
            bus.publish_ephemeral("monitor:result", serde_json::json!({}));
        }
        let (sender, receiver) = mpsc::channel::<Frame>(8_192);
        let leitor = bus.clone();
        tokio::spawn(async move {
            relay(&db, &claims, &leitor, audience, updates, vec![], &sender).await;
        });

        let (tipos, fechou) = recebidos(receiver).await;
        assert_eq!(tipos, ["stream:connected", "stream:resync"]);
        assert!(fechou);
    }

    #[tokio::test]
    async fn conexao_que_perdeu_eventos_refaz_o_acesso_e_o_estado() {
        let db = banco().await;
        let user = ana(&db).await;
        let claims = session::claims_for_tests(&user);
        let bus = EventBus::create();
        // A conexão abriu quando a pessoa ainda via a VPN; hoje não vê mais.
        let antigo = AreaAccess::new(Role::Viewer, [(Area::Vpn, Role::Viewer)].into());
        let policies = AreaPolicies::new(vec![Box::new(SoVpn)]);
        let audience = EventAudience::new(Some(user.id), antigo, policies);
        let updates = bus.subscribe_encoded();
        // Mais do que a fila aguenta, antes de a conexão ler: o aviso da
        // mudança de acesso e o estado publicado agora ficam para trás.
        bus.publish_snapshot("core:estado", "k", serde_json::json!({ "v": 1 }));
        for _ in 0..1_100 {
            bus.publish_ephemeral("vpn:peers", serde_json::json!({}));
        }
        let (sender, receiver) = mpsc::channel::<Frame>(8_192);
        let leitor = bus.clone();
        let tarefa = tokio::spawn(async move {
            relay(&db, &claims, &leitor, audience, updates, vec![], &sender).await;
        });

        let (tipos, fechou) = recebidos(receiver).await;
        tarefa.abort();
        assert!(!fechou, "a sessão ainda vale");
        assert_eq!(
            tipos,
            ["stream:connected", "stream:resync", "core:estado"],
            "sem a VPN, e com o estado atual"
        );
    }
}
