//! Buracos do ciclo de vida do alerta e da entrega: o alerta que nunca
//! fechava, a recaída que não contava, a mensagem perdida com a internet fora
//! e a queda que ninguém soube porque começou na manutenção.
//!
//! O episódio é conduzido com resultados sintéticos, como em
//! `alert_notification_hygiene`, de onde vêm os auxiliares.

use backend::app::App;

use std::sync::{Arc, Mutex};

use axum::{extract::State, http::StatusCode, routing::post, Json, Router};
use chrono::{Duration, Utc};
use loco_rs::{app::AppContext, testing::prelude::*, TestServer};
use netmonitor_core::{
    events::EventBus,
    models::{
        _entities::{alert_events as alert_events_entity, audit_logs},
        alert_events, alert_rules, devices, maintenance_windows, monitor_results, monitors,
        notification_outbox, probe_tasks, probes,
    },
};
use netmonitor_nucleo::services::{
    alerts::{manager, AlertEvaluationContext, AlertEvaluationScope},
    monitoring::{
        contracts::{CheckMetric, CheckResult, MonitorStatus},
        result_processor::process_result,
    },
    notifications::outbox,
    syslog::matcher::PatternRule,
};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use serde_json::{json, Value};
use serial_test::serial;

use super::{
    alert_notification_hygiene::{
        agrupamento_padrao, diario, json_of, liberar_agora, monitor_quebrado, resultado,
        sem_agrupamento, so_a_regra_do_teste,
    },
    prepare_data,
};

/// Webhook local que guarda o que recebeu e responde o status pedido.
#[derive(Clone)]
struct Webhook {
    recebidas: Arc<Mutex<Vec<Value>>>,
    status: Arc<Mutex<StatusCode>>,
}

impl Webhook {
    /// Sobe o servidor e o configura como o canal de webhook do processo.
    async fn subir() -> Self {
        Self::subir_em("GENERIC_WEBHOOK_URL").await
    }

    /// Como [`Self::subir`], para o canal da variável dada.
    async fn subir_em(variavel: &str) -> Self {
        async fn receber(State(hook): State<Webhook>, Json(corpo): Json<Value>) -> StatusCode {
            let status = *hook.status.lock().unwrap();
            if status.is_success() {
                hook.recebidas.lock().unwrap().push(corpo);
            }
            status
        }
        let hook = Self {
            recebidas: Arc::default(),
            status: Arc::new(Mutex::new(StatusCode::OK)),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let porta = listener.local_addr().unwrap().port();
        let app = Router::new()
            .route("/", post(receber))
            .with_state(hook.clone());
        tokio::spawn(async move { axum::serve(listener, app).await });
        std::env::set_var(variavel, format!("http://127.0.0.1:{porta}/"));
        hook
    }

    fn responder(&self, status: StatusCode) {
        *self.status.lock().unwrap() = status;
    }

    fn mensagens(&self) -> Vec<Value> {
        self.recebidas
            .lock()
            .unwrap()
            .iter()
            .map(|corpo| corpo["message"].clone())
            .collect()
    }

    /// Os títulos como o Discord os recebe.
    fn titulos_do_discord(&self) -> Vec<String> {
        self.recebidas
            .lock()
            .unwrap()
            .iter()
            .map(|corpo| {
                corpo["embeds"][0]["title"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string()
            })
            .collect()
    }

    fn titulos(&self) -> Vec<String> {
        self.mensagens()
            .iter()
            .map(|message| message["title"].as_str().unwrap_or_default().to_string())
            .collect()
    }
}

/// O contexto sem o mailer de teste, que aceita tudo: sobra só o webhook.
fn so_com_webhook(ctx: &AppContext) -> AppContext {
    let mut ctx = ctx.clone();
    ctx.mailer = None;
    ctx
}

fn limpar_ambiente() {
    std::env::remove_var("GENERIC_WEBHOOK_URL");
    std::env::remove_var("DISCORD_WEBHOOK_URL");
    agrupamento_padrao();
}

async fn entrar(request: &mut TestServer, ctx: &AppContext) {
    let session = prepare_data::init_user_login(request, ctx).await;
    let (header, value) = prepare_data::auth_header(&session.token);
    request.add_header(header, value);
}

async fn criar_regra(request: &TestServer, payload: Value) -> i64 {
    json_of(&request.post("/api/alert-rules").json(&payload).await.text())["id"]
        .as_i64()
        .expect("regra criada")
}

fn regra_de_queda() -> Value {
    json!({
        "name": "Queda",
        "condition": { "field": "status", "operator": "eq", "value": "down" },
        "severity": "critical",
        "recoveryWindowSeconds": 0
    })
}

fn no_ar_com_perda(perda: f64) -> CheckResult {
    CheckResult {
        metrics: vec![CheckMetric {
            name: "packet_loss".into(),
            value: perda,
            unit: "%".into(),
        }],
        ..resultado(MonitorStatus::Up)
    }
}

async fn processar(ctx: &AppContext, monitor_id: i64, resultado: CheckResult) {
    process_result(ctx, monitor_id, &resultado, None)
        .await
        .expect("processar resultado");
}

async fn evento_da_regra(ctx: &AppContext, rule_id: i64) -> alert_events::Model {
    alert_events::Entity::find()
        .filter(alert_events_entity::Column::AlertRuleId.eq(rule_id))
        .one(&ctx.db)
        .await
        .expect("consulta")
        .expect("evento da regra")
}

async fn dispositivo(ctx: &AppContext, nome: &str, pai: Option<i64>) -> devices::Model {
    devices::ActiveModel {
        parent_id: Set(pai),
        name: Set(nome.into()),
        r#type: Set("router".into()),
        status: Set("online".into()),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .expect("dispositivo")
}

async fn carimbar_ultimo_problema(ctx: &AppContext, rule_id: i64, atras: Duration) {
    let evento = evento_da_regra(ctx, rule_id).await;
    let mut data = evento.data.clone().expect("data");
    data["lastProblemAt"] = json!((Utc::now() - atras).to_rfc3339());
    let mut ativo: alert_events::ActiveModel = evento.into();
    ativo.data = Set(Some(data));
    ativo.update(&ctx.db).await.expect("carimbo");
}

#[tokio::test]
#[serial]
async fn a_queda_fecha_mesmo_com_outra_regra_do_alvo_disparando() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        entrar(&mut request, &ctx).await;
        let queda = so_a_regra_do_teste(&request, regra_de_queda()).await;
        let perda = criar_regra(
            &request,
            json!({
                "name": "Perda alta",
                "condition": { "field": "packetLoss", "operator": "gt", "value": 5 },
                "severity": "warning",
                "recoveryWindowSeconds": 0
            }),
        )
        .await;
        let monitor_id = monitor_quebrado(&request, "Alvo", None).await;

        processar(&ctx, monitor_id, resultado(MonitorStatus::Down)).await;
        assert_eq!(evento_da_regra(&ctx, queda).await.status, "active");

        // Voltou, mas com perda: a queda acabou; a perda é outro alerta.
        processar(&ctx, monitor_id, no_ar_com_perda(20.0)).await;
        assert_eq!(evento_da_regra(&ctx, queda).await.status, "resolved");
        assert_eq!(evento_da_regra(&ctx, perda).await.status, "active");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn queda_mais_curta_que_a_tolerancia_ainda_e_recaida_do_alerta_aberto() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        entrar(&mut request, &ctx).await;
        let mut payload = regra_de_queda();
        payload["recoveryWindowSeconds"] = json!(300);
        let regra = so_a_regra_do_teste(&request, payload).await;
        let monitor_id = monitor_quebrado(&request, "Alvo", None).await;

        processar(&ctx, monitor_id, resultado(MonitorStatus::Down)).await;
        processar(&ctx, monitor_id, resultado(MonitorStatus::Up)).await;
        assert_eq!(evento_da_regra(&ctx, regra).await.status, "recovering");
        carimbar_ultimo_problema(&ctx, regra, Duration::seconds(290)).await;

        // Com o alerta aberto, a tolerância passa a valer: a nova queda ainda
        // não a cumpriu, mas o alvo não está estável.
        let mut ativo: alert_rules::ActiveModel = alert_rules::Entity::find_by_id(regra)
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap()
            .into();
        ativo.duration_seconds = Set(600);
        ativo.update(&ctx.db).await.expect("tolerância");

        processar(&ctx, monitor_id, resultado(MonitorStatus::Down)).await;
        let evento = evento_da_regra(&ctx, regra).await;
        assert_eq!(evento.status, "active", "a queda curta é recaída");
        assert_eq!(evento.data.unwrap()["recurrenceCount"], 1);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn silencio_vencido_devolve_o_alerta_a_ativo_se_o_problema_continua() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        entrar(&mut request, &ctx).await;
        let regra = so_a_regra_do_teste(&request, regra_de_queda()).await;
        let monitor_id = monitor_quebrado(&request, "Alvo", None).await;
        processar(&ctx, monitor_id, resultado(MonitorStatus::Down)).await;

        let evento = evento_da_regra(&ctx, regra).await;
        request
            .post(&format!("/api/alerts/{}/silence", evento.id))
            .json(&json!({ "minutes": 60 }))
            .await
            .assert_status_ok();
        processar(&ctx, monitor_id, resultado(MonitorStatus::Down)).await;
        let evento = evento_da_regra(&ctx, regra).await;
        assert_eq!(evento.status, "silenced", "dentro do prazo, segue calado");

        let mut data = evento.data.clone().unwrap();
        data["silencedUntil"] = json!((Utc::now() - Duration::minutes(1)).to_rfc3339());
        let mut ativo: alert_events::ActiveModel = evento.into();
        ativo.data = Set(Some(data));
        ativo.update(&ctx.db).await.unwrap();
        processar(&ctx, monitor_id, resultado(MonitorStatus::Down)).await;
        assert_eq!(evento_da_regra(&ctx, regra).await.status, "active");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn com_todos_os_canais_fora_a_mensagem_espera_e_sai_depois() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        entrar(&mut request, &ctx).await;
        sem_agrupamento();
        let hook = Webhook::subir().await;
        let ctx = so_com_webhook(&ctx);
        so_a_regra_do_teste(&request, regra_de_queda()).await;
        let monitor_id = monitor_quebrado(&request, "Alvo", None).await;
        processar(&ctx, monitor_id, resultado(MonitorStatus::Down)).await;

        hook.responder(StatusCode::BAD_GATEWAY);
        let stats = outbox::dispatch_pending(&ctx).await.expect("despacho");
        assert_eq!(stats.delivered, 0);
        let linha = diario(&ctx).await.remove(0);
        assert_eq!(linha.status, "pending", "nenhum canal recebeu");
        assert!(linha.deliver_after.with_timezone(&Utc) > Utc::now());

        // A volta também espera: o ✅ nunca sai antes do 🚨.
        processar(&ctx, monitor_id, resultado(MonitorStatus::Up)).await;

        hook.responder(StatusCode::OK);
        liberar_agora(&ctx).await;
        outbox::dispatch_pending(&ctx).await.expect("despacho");
        assert!(diario(&ctx).await.iter().all(|row| row.status == "sent"));
        let mensagens = hook.mensagens();
        assert_eq!(
            mensagens.len(),
            1,
            "as duas couberam numa só: {mensagens:?}"
        );
        let corpo = mensagens[0]["body"].as_str().unwrap();
        assert!(corpo.find('🚨').unwrap() < corpo.find('✅').unwrap());
        limpar_ambiente();
    })
    .await;
}

#[tokio::test]
#[serial]
async fn mensagem_que_ninguem_aceitou_nao_e_repetida_para_sempre() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        entrar(&mut request, &ctx).await;
        sem_agrupamento();
        let hook = Webhook::subir().await;
        let ctx = so_com_webhook(&ctx);
        so_a_regra_do_teste(&request, regra_de_queda()).await;
        let monitor_id = monitor_quebrado(&request, "Alvo", None).await;
        processar(&ctx, monitor_id, resultado(MonitorStatus::Down)).await;
        hook.responder(StatusCode::BAD_GATEWAY);

        // Um dia inteiro sem canal: desiste e deixa o motivo no diário.
        let mut ativo: notification_outbox::ActiveModel = diario(&ctx).await.remove(0).into();
        ativo.created_at = Set((Utc::now() - Duration::hours(25)).into());
        ativo.update(&ctx.db).await.unwrap();
        outbox::dispatch_pending(&ctx).await.expect("despacho");
        let linha = diario(&ctx).await.remove(0);
        assert_eq!(linha.status, "suppressed");
        assert_eq!(linha.suppress_reason.as_deref(), Some("undelivered"));

        // Recusa definitiva (a mensagem é que está errada) não se repete.
        let mut ativo: notification_outbox::ActiveModel = linha.into();
        ativo.status = Set("pending".into());
        ativo.created_at = Set(Utc::now().into());
        ativo.update(&ctx.db).await.unwrap();
        hook.responder(StatusCode::BAD_REQUEST);
        outbox::dispatch_pending(&ctx).await.expect("despacho");
        let linha = diario(&ctx).await.remove(0);
        assert_eq!(linha.suppress_reason.as_deref(), Some("undelivered"));
        limpar_ambiente();
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_volta_antes_de_o_disparo_sair_chega_depois_dele() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        entrar(&mut request, &ctx).await;
        std::env::set_var("NOTIFICATION_DIGEST_WAIT_SECONDS", "30");
        std::env::set_var("NOTIFICATION_DIGEST_WINDOW_SECONDS", "300");
        let hook = Webhook::subir().await;
        let mut payload = regra_de_queda();
        payload["severity"] = json!("warning");
        so_a_regra_do_teste(&request, payload).await;
        let monitor_id = monitor_quebrado(&request, "Alvo", None).await;

        processar(&ctx, monitor_id, resultado(MonitorStatus::Down)).await;
        processar(&ctx, monitor_id, resultado(MonitorStatus::Up)).await;
        let linhas = diario(&ctx).await;
        assert_eq!(linhas.len(), 2);
        assert_eq!(linhas[1].kind, "resolved");
        assert_eq!(
            linhas[1].status, "pending",
            "o 🚨 ainda vai sair: o ✅ não pode ser engolido"
        );
        assert!(linhas[1].deliver_after >= linhas[0].deliver_after);

        // Só o ✅ vencido: ele espera o 🚨.
        let mut ativo: notification_outbox::ActiveModel = linhas[1].clone().into();
        ativo.deliver_after = Set((Utc::now() - Duration::seconds(1)).into());
        ativo.update(&ctx.db).await.unwrap();
        outbox::dispatch_pending(&ctx).await.expect("despacho");
        assert!(hook.titulos().is_empty(), "✅ sem 🚨: {:?}", hook.titulos());

        liberar_agora(&ctx).await;
        outbox::dispatch_pending(&ctx).await.expect("despacho");
        assert!(diario(&ctx).await.iter().all(|row| row.status == "sent"));
        limpar_ambiente();
    })
    .await;
}

#[tokio::test]
#[serial]
async fn queda_que_continua_depois_da_manutencao_e_avisada() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        entrar(&mut request, &ctx).await;
        sem_agrupamento();
        let hook = Webhook::subir().await;
        so_a_regra_do_teste(&request, regra_de_queda()).await;
        let alvo = dispositivo(&ctx, "Switch", None).await;
        let monitor_id = monitor_quebrado(&request, "Alvo", Some(alvo.id)).await;
        let janela = maintenance_windows::ActiveModel {
            device_id: Set(Some(alvo.id)),
            name: Set("Troca do nobreak".into()),
            starts_at: Set((Utc::now() - Duration::hours(1)).into()),
            ends_at: Set((Utc::now() + Duration::hours(1)).into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .expect("janela");

        processar(&ctx, monitor_id, resultado(MonitorStatus::Down)).await;
        outbox::dispatch_pending(&ctx).await.expect("despacho");
        let linha = diario(&ctx).await.remove(0);
        assert_eq!(linha.suppress_reason.as_deref(), Some("maintenance"));

        let mut fim: maintenance_windows::ActiveModel = janela.into();
        fim.ends_at = Set((Utc::now() - Duration::seconds(1)).into());
        fim.update(&ctx.db).await.unwrap();

        // A janela acabou, mas ninguém conferiu o alvo ainda: pode ter voltado.
        outbox::dispatch_pending(&ctx).await.expect("despacho");
        assert!(hook.titulos().is_empty());

        // A checagem seguinte confirma que continua caído.
        processar(&ctx, monitor_id, resultado(MonitorStatus::Down)).await;
        liberar_agora(&ctx).await;
        outbox::dispatch_pending(&ctx).await.expect("despacho");
        assert_eq!(hook.titulos(), ["🚨 [CRITICAL] Queda"]);
        let mensagem = hook.mensagens().remove(0);
        assert!(mensagem["metadata"].get("revival").is_none());
        assert_eq!(diario(&ctx).await.len(), 1, "é a mesma linha do diário");

        // E o ✅ tem o par dele.
        processar(&ctx, monitor_id, resultado(MonitorStatus::Up)).await;
        outbox::dispatch_pending(&ctx).await.expect("despacho");
        assert_eq!(hook.titulos().len(), 2);
        limpar_ambiente();
    })
    .await;
}

#[tokio::test]
#[serial]
async fn alvo_que_voltou_com_a_manutencao_continua_sem_aviso() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        entrar(&mut request, &ctx).await;
        sem_agrupamento();
        let hook = Webhook::subir().await;
        let mut payload = regra_de_queda();
        payload["recoveryWindowSeconds"] = json!(300);
        so_a_regra_do_teste(&request, payload).await;
        let alvo = dispositivo(&ctx, "Switch", None).await;
        let monitor_id = monitor_quebrado(&request, "Alvo", Some(alvo.id)).await;
        let janela = maintenance_windows::ActiveModel {
            device_id: Set(Some(alvo.id)),
            name: Set("Troca do nobreak".into()),
            starts_at: Set((Utc::now() - Duration::hours(1)).into()),
            ends_at: Set((Utc::now() + Duration::hours(1)).into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .expect("janela");
        processar(&ctx, monitor_id, resultado(MonitorStatus::Down)).await;
        let mut fim: maintenance_windows::ActiveModel = janela.into();
        fim.ends_at = Set((Utc::now() - Duration::seconds(1)).into());
        fim.update(&ctx.db).await.unwrap();

        outbox::dispatch_pending(&ctx).await.expect("despacho");
        processar(&ctx, monitor_id, resultado(MonitorStatus::Up)).await;
        liberar_agora(&ctx).await;
        outbox::dispatch_pending(&ctx).await.expect("despacho");
        assert!(hook.titulos().is_empty());
        let linha = diario(&ctx).await.remove(0);
        assert_eq!(linha.status, "suppressed");
        assert_eq!(linha.suppress_reason.as_deref(), Some("maintenance"));
        limpar_ambiente();
    })
    .await;
}

#[tokio::test]
#[serial]
async fn queda_que_dura_mais_que_o_cooldown_e_avisada() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        entrar(&mut request, &ctx).await;
        sem_agrupamento();
        let hook = Webhook::subir().await;
        let mut payload = regra_de_queda();
        payload["notificationCooldownSeconds"] = json!(900);
        so_a_regra_do_teste(&request, payload).await;
        let monitor_id = monitor_quebrado(&request, "Alvo", None).await;

        for status in [MonitorStatus::Down, MonitorStatus::Up, MonitorStatus::Down] {
            processar(&ctx, monitor_id, resultado(status)).await;
            outbox::dispatch_pending(&ctx).await.expect("despacho");
        }
        assert_eq!(hook.titulos().len(), 2, "a segunda queda caiu no cooldown");

        // O cooldown venceu e o alvo continua caído.
        let primeira = diario(&ctx).await.remove(0);
        let mut ativo: notification_outbox::ActiveModel = primeira.into();
        ativo.sent_at = Set(Some((Utc::now() - Duration::hours(1)).into()));
        ativo.update(&ctx.db).await.unwrap();
        outbox::dispatch_pending(&ctx).await.expect("despacho");
        processar(&ctx, monitor_id, resultado(MonitorStatus::Down)).await;
        liberar_agora(&ctx).await;
        outbox::dispatch_pending(&ctx).await.expect("despacho");
        assert_eq!(hook.titulos().len(), 3, "{:?}", hook.titulos());
        limpar_ambiente();
    })
    .await;
}

/// Pai com um monitor no estado dado e um alerta aberto nele.
async fn pai_com_alerta(request: &TestServer, ctx: &AppContext, status: &str) -> i64 {
    let pai = dispositivo(ctx, "Roteador", None).await;
    let monitor_id = monitor_quebrado(request, "Do pai", Some(pai.id)).await;
    let mut ativo: monitors::ActiveModel = monitors::Entity::find_by_id(monitor_id)
        .one(&ctx.db)
        .await
        .unwrap()
        .unwrap()
        .into();
    ativo.status = Set(status.into());
    ativo.update(&ctx.db).await.unwrap();
    alert_events::ActiveModel {
        device_id: Set(Some(pai.id)),
        monitor_id: Set(Some(monitor_id)),
        scope_key: Set(Some(format!("monitor:{monitor_id}"))),
        status: Set("active".into()),
        severity: Set("warning".into()),
        started_at: Set(Utc::now().into()),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .expect("alerta do pai");
    pai.id
}

#[tokio::test]
#[serial]
async fn alerta_de_cpu_no_pai_nao_cala_a_queda_do_filho() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        entrar(&mut request, &ctx).await;
        sem_agrupamento();
        let hook = Webhook::subir().await;
        let mut payload = regra_de_queda();
        payload["inhibitWhenParentDown"] = json!(true);
        so_a_regra_do_teste(&request, payload).await;

        // O monitor do pai está no ar: o alerta dele é de outra coisa.
        let pai = pai_com_alerta(&request, &ctx, "up").await;
        let filho = dispositivo(&ctx, "Servidor", Some(pai)).await;
        let monitor_id = monitor_quebrado(&request, "Do filho", Some(filho.id)).await;
        processar(&ctx, monitor_id, resultado(MonitorStatus::Down)).await;
        liberar_agora(&ctx).await;
        outbox::dispatch_pending(&ctx).await.expect("despacho");
        assert_eq!(hook.titulos(), ["🚨 [CRITICAL] Queda"]);
        limpar_ambiente();
    })
    .await;
}

#[tokio::test]
#[serial]
async fn filho_que_segue_caido_depois_de_o_pai_voltar_e_avisado() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        entrar(&mut request, &ctx).await;
        sem_agrupamento();
        let hook = Webhook::subir().await;
        let mut payload = regra_de_queda();
        payload["inhibitWhenParentDown"] = json!(true);
        so_a_regra_do_teste(&request, payload).await;
        let pai = pai_com_alerta(&request, &ctx, "down").await;
        let filho = dispositivo(&ctx, "Servidor", Some(pai)).await;
        let monitor_id = monitor_quebrado(&request, "Do filho", Some(filho.id)).await;
        processar(&ctx, monitor_id, resultado(MonitorStatus::Down)).await;
        liberar_agora(&ctx).await;
        outbox::dispatch_pending(&ctx).await.expect("despacho");
        let linha = diario(&ctx).await.remove(0);
        assert_eq!(linha.suppress_reason.as_deref(), Some("inhibited"));

        // O pai voltou; o filho, não.
        let do_pai = alert_events::Entity::find()
            .filter(alert_events_entity::Column::DeviceId.eq(pai))
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        let mut ativo: alert_events::ActiveModel = do_pai.into();
        ativo.status = Set("resolved".into());
        ativo.update(&ctx.db).await.unwrap();
        outbox::dispatch_pending(&ctx).await.expect("despacho");
        let linha = diario(&ctx).await.remove(0);
        assert_eq!(linha.status, "pending");
        assert!(
            linha.deliver_after.with_timezone(&Utc) > Utc::now() + Duration::seconds(60),
            "o filho ganha a carência para também voltar"
        );
        processar(&ctx, monitor_id, resultado(MonitorStatus::Down)).await;
        liberar_agora(&ctx).await;
        outbox::dispatch_pending(&ctx).await.expect("despacho");
        assert_eq!(hook.titulos(), ["🚨 [CRITICAL] Queda"]);
        limpar_ambiente();
    })
    .await;
}

#[tokio::test]
#[serial]
async fn areas_diferentes_nao_dividem_a_mensagem_consolidada() {
    request_with_config::<App, _, _>(RequestConfig::default(), |_request, ctx| async move {
        sem_agrupamento();
        let hook = Webhook::subir().await;
        for modelo in [None, Some("vpn_peer_disconnected")] {
            let regra = alert_rules::ActiveModel {
                name: Set("Regra".into()),
                r#type: Set("monitor".into()),
                template_key: Set(modelo.map(ToString::to_string)),
                condition: Set(json!({})),
                severity: Set("warning".into()),
                duration_seconds: Set(0),
                recovery_window_seconds: Set(0),
                flap_threshold: Set(0),
                flap_window_seconds: Set(0),
                notification_cooldown_seconds: Set(0),
                inhibit_when_parent_down: Set(false),
                enabled: Set(true),
                ..Default::default()
            }
            .insert(&ctx.db)
            .await
            .expect("regra");
            notification_outbox::ActiveModel {
                alert_rule_id: Set(Some(regra.id)),
                group_key: Set("global".into()),
                kind: Set("problem".into()),
                title: Set(modelo.unwrap_or("nucleo").into()),
                body: Set("Corpo".into()),
                severity: Set("warning".into()),
                metadata: Set(json!({})),
                status: Set("pending".into()),
                inhibitable: Set(false),
                deliver_after: Set((Utc::now() - Duration::seconds(1)).into()),
                ..Default::default()
            }
            .insert(&ctx.db)
            .await
            .expect("linha");
        }
        outbox::dispatch_pending(&ctx).await.expect("despacho");
        let areas: Vec<_> = hook
            .mensagens()
            .iter()
            .map(|message| message["metadata"]["area"].clone())
            .collect();
        assert_eq!(areas, [json!("core"), json!("vpn")]);
        limpar_ambiente();
    })
    .await;
}

async fn alerta_avulso(ctx: &AppContext, status: &str, atras: Duration) -> alert_events::Model {
    let quando = (Utc::now() - atras).into();
    alert_events::ActiveModel {
        status: Set(status.into()),
        severity: Set("warning".into()),
        started_at: Set(quando),
        created_at: Set(quando),
        message: Set(Some("Avulso".into())),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .expect("alerta")
}

#[tokio::test]
#[serial]
async fn alerta_aberto_antigo_nao_some_da_lista_dos_ativos() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        entrar(&mut request, &ctx).await;
        let antigo = alerta_avulso(&ctx, "active", Duration::days(20)).await;
        for _ in 0..105 {
            alerta_avulso(&ctx, "resolved", Duration::hours(1)).await;
        }
        let lista = json_of(&request.get("/api/alerts").await.text());
        let ids: Vec<i64> = lista
            .as_array()
            .unwrap()
            .iter()
            .map(|event| event["id"].as_i64().unwrap())
            .collect();
        assert_eq!(ids.len(), 101);
        assert!(ids.contains(&antigo.id));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn reconhecer_e_silenciar_ficam_na_auditoria() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        entrar(&mut request, &ctx).await;
        let alerta = alerta_avulso(&ctx, "active", Duration::hours(1)).await;
        request
            .post(&format!("/api/alerts/{}/acknowledge", alerta.id))
            .await
            .assert_status_ok();
        // Um prazo absurdo vira o máximo, e não um erro interno.
        request
            .post(&format!("/api/alerts/{}/silence", alerta.id))
            .json(&json!({ "minutes": i64::MAX }))
            .await
            .assert_status_ok();
        let trilha = json_of(
            &request
                .get("/api/audit-logs?resourceType=alert_event")
                .await
                .text(),
        );
        assert_eq!(trilha["data"].as_array().unwrap().len(), 2, "{trilha}");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_barra_da_hora_conta_os_alertas_daquela_hora() {
    use chrono::Timelike;
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        entrar(&mut request, &ctx).await;
        // Um minuto antes de a hora corrente começar: é da barra anterior, mesmo
        // que tenha sido "há menos de uma hora".
        let minutos = i64::from(Utc::now().minute()) + 1;
        alerta_avulso(&ctx, "resolved", Duration::minutes(minutos)).await;
        let resposta = json_of(
            &request
                .get("/api/events/hourly-distribution?hours=3")
                .await
                .text(),
        );
        let contagem: Vec<i64> = resposta["bins"]
            .as_array()
            .unwrap()
            .iter()
            .map(|bin| bin["warning"].as_i64().unwrap())
            .collect();
        assert_eq!(contagem, [0, 1, 0]);
    })
    .await;
}

fn regra_de_log() -> Value {
    json!({
        "name": "Login recusado",
        "type": "log_pattern",
        "condition": {
            "field": "logMatchCount", "operator": "gte", "value": 5,
            "pattern": "login failure", "windowSeconds": 120, "minSeverity": 4
        },
        "severity": "warning"
    })
}

async fn padrao_lido(ctx: &AppContext, rule_id: i64) -> Option<(String, i64, Option<i16>)> {
    let regra = alert_rules::Entity::find_by_id(rule_id)
        .one(&ctx.db)
        .await
        .unwrap()
        .unwrap();
    PatternRule::from_rule(&regra).map(|lida| {
        (
            lida.regex.as_str().to_string(),
            lida.window_seconds,
            lida.min_severity,
        )
    })
}

#[tokio::test]
#[serial]
async fn regra_de_log_criada_e_editada_pela_tela_continua_ouvindo() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        entrar(&mut request, &ctx).await;
        let regra = criar_regra(&request, regra_de_log()).await;
        assert_eq!(
            padrao_lido(&ctx, regra).await,
            Some(("login failure".into(), 120, Some(4)))
        );

        // Trocar só o limiar não apaga o que a regra procura.
        request
            .put(&format!("/api/alert-rules/{regra}"))
            .json(&json!({
                "condition": { "field": "logMatchCount", "operator": "gte", "value": 9 }
            }))
            .await
            .assert_status_ok();
        assert_eq!(
            padrao_lido(&ctx, regra).await,
            Some(("login failure".into(), 120, Some(4)))
        );

        request
            .put(&format!("/api/alert-rules/{regra}"))
            .json(&json!({
                "condition": {
                    "field": "logMatchCount", "operator": "gte", "value": 9,
                    "pattern": "invalid user", "windowSeconds": 60, "minSeverity": null
                }
            }))
            .await
            .assert_status_ok();
        assert_eq!(
            padrao_lido(&ctx, regra).await,
            Some(("invalid user".into(), 60, None))
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn regra_de_log_que_nunca_dispararia_e_recusada() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        entrar(&mut request, &ctx).await;
        for padrao in [json!(null), json!("  "), json!("falha (")] {
            let mut payload = regra_de_log();
            payload["condition"]["pattern"] = padrao.clone();
            let resposta = request.post("/api/alert-rules").json(&payload).await;
            assert_eq!(
                resposta.status_code(),
                StatusCode::UNPROCESSABLE_ENTITY,
                "{padrao}"
            );
        }
    })
    .await;
}

#[tokio::test]
#[serial]
async fn os_avisos_da_tela_levam_os_nomes_e_o_escopo() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        entrar(&mut request, &ctx).await;
        so_a_regra_do_teste(&request, regra_de_queda()).await;
        let aparelho = dispositivo(&ctx, "Roteador", None).await;
        let monitor_id = monitor_quebrado(&request, "Ping do roteador", Some(aparelho.id)).await;

        let mut avisos = EventBus::from_context(&ctx).unwrap().subscribe();
        processar(&ctx, monitor_id, resultado(MonitorStatus::Down)).await;
        let mut payload = regra_de_queda();
        payload["deviceId"] = json!(aparelho.id);
        payload["enabled"] = json!(false);
        criar_regra(&request, payload).await;

        let mut vistos = std::collections::HashMap::new();
        while let Ok(aviso) = avisos.try_recv() {
            vistos.insert(aviso.event_type, aviso.payload);
        }
        let disparo = &vistos["alert:triggered"];
        assert_eq!(
            disparo["device"],
            json!({ "id": aparelho.id, "name": "Roteador" })
        );
        assert_eq!(
            disparo["monitor"],
            json!({ "id": monitor_id, "name": "Ping do roteador" })
        );
        let regra = &vistos["alert_rule:created"];
        assert_eq!(regra["deviceId"], json!(aparelho.id));
        assert!(regra.as_object().unwrap().contains_key("siteId"));
        assert!(regra.as_object().unwrap().contains_key("monitorId"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn o_ranking_de_instabilidade_respeita_o_limite() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        entrar(&mut request, &ctx).await;
        for alvo in 1..=3 {
            for _ in 0..2 {
                let evento = alerta_avulso(&ctx, "resolved", Duration::hours(1)).await;
                let mut ativo: alert_events::ActiveModel = evento.into();
                ativo.scope_key = Set(Some(format!("monitor:{alvo}")));
                ativo.data = Set(Some(json!({ "recurrenceCount": alvo })));
                ativo.update(&ctx.db).await.unwrap();
            }
        }
        let tamanho = |corpo: String| json_of(&corpo).as_array().unwrap().len();
        let tudo = request.get("/api/alerts/instability").await.text();
        assert_eq!(tamanho(tudo), 3);
        let resposta = request.get("/api/alerts/instability?limit=2").await.text();
        assert_eq!(tamanho(resposta), 2);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn o_silencio_pode_ser_retirado_antes_do_prazo() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        entrar(&mut request, &ctx).await;
        let alerta = alerta_avulso(&ctx, "active", Duration::hours(1)).await;
        let rota = format!("/api/alerts/{}/silence", alerta.id);
        request
            .post(&rota)
            .json(&json!({ "minutes": 60 }))
            .await
            .assert_status_ok();

        let mut avisos = EventBus::from_context(&ctx).unwrap().subscribe();
        let resposta = request.delete(&rota).await;
        resposta.assert_status_ok();
        let evento = json_of(&resposta.text())["event"].clone();
        assert_eq!(evento["status"], "active");
        assert!(evento["silencedUntil"].is_null());
        let aviso = std::iter::from_fn(|| avisos.try_recv().ok())
            .find(|aviso| aviso.event_type == "alert:updated")
            .expect("as telas abertas ficam sabendo");
        assert_eq!(aviso.payload["status"], "active");
        assert!(aviso.payload["data"].get("silencedUntil").is_none());

        // Repetir é inofensivo, e quem já fechou não reabre.
        request.delete(&rota).await.assert_status_ok();
        request
            .post(&format!("/api/alerts/{}/close", alerta.id))
            .await
            .assert_status_ok();
        let fechado = json_of(&request.delete(&rota).await.text());
        assert_eq!(fechado["event"]["status"], "resolved");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn conferir_o_alerta_de_um_agente_vivo_espera_a_medida_dele() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        entrar(&mut request, &ctx).await;
        let agente = probes::ActiveModel {
            name: Set("Filial".into()),
            token_hash: Set("hash-filial".into()),
            status: Set("online".into()),
            last_seen_at: Set(Some(Utc::now().into())),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        let monitor_id = monitor_quebrado(&request, "Servidor da filial", None).await;
        let mut monitor: monitors::ActiveModel = monitors::Entity::find_by_id(monitor_id)
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap()
            .into();
        monitor.probe_id = Set(Some(agente.id));
        monitor.update(&ctx.db).await.unwrap();
        let alerta = alerta_avulso(&ctx, "active", Duration::hours(1)).await;
        let mut alerta: alert_events::ActiveModel = alerta.into();
        alerta.monitor_id = Set(Some(monitor_id));
        let alerta = alerta.update(&ctx.db).await.unwrap();

        let resposta = request
            .post(&format!("/api/alerts/{}/verify", alerta.id))
            .await;
        let corpo = json_of(&resposta.text());
        assert_eq!(corpo["resolved"], false);
        assert_eq!(corpo["pending"], true, "{corpo}");
        assert!(corpo["message"].as_str().unwrap().contains("agente"));
        let todos = json_of(&request.post("/api/alerts/verify-all").await.text());
        assert_eq!(todos["pendingCount"], 1, "{todos}");

        let medidas = monitor_results::Entity::find().all(&ctx.db).await.unwrap();
        assert!(medidas.is_empty(), "a central não mede no lugar do agente");
        let tarefas = probe_tasks::Entity::find().all(&ctx.db).await.unwrap();
        assert!(tarefas.iter().all(|t| t.monitor_id == monitor_id) && !tarefas.is_empty());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn desligar_ou_excluir_a_regra_encerra_o_alerta_dela() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        entrar(&mut request, &ctx).await;
        sem_agrupamento();
        let hook = Webhook::subir().await;
        let ctx = so_com_webhook(&ctx);
        let regra = so_a_regra_do_teste(&request, regra_de_queda()).await;
        let monitor_id = monitor_quebrado(&request, "Alvo", None).await;
        processar(&ctx, monitor_id, resultado(MonitorStatus::Down)).await;
        assert_eq!(evento_da_regra(&ctx, regra).await.status, "active");

        // O alvo segue caído: sem a regra, nenhuma leitura fecharia o alerta.
        request
            .put(&format!("/api/alert-rules/{regra}"))
            .json(&json!({ "enabled": false }))
            .await
            .assert_status_ok();
        let evento = evento_da_regra(&ctx, regra).await;
        assert_eq!(evento.status, "resolved");
        assert_eq!(evento.data.unwrap()["closedReason"], "Regra desativada");
        // O 🚨 que ainda não tinha saído não chega depois de encerrado.
        outbox::dispatch_pending(&ctx).await.expect("despacho");
        assert!(hook.titulos().is_empty(), "{:?}", hook.titulos());
        let linha = diario(&ctx).await.remove(0);
        assert_eq!(linha.suppress_reason.as_deref(), Some("withdrawn"));

        // Excluir: a cascata apaga o alerta, e as telas precisam saber antes.
        let regra = criar_regra(&request, regra_de_queda()).await;
        processar(&ctx, monitor_id, resultado(MonitorStatus::Down)).await;
        let aberto = evento_da_regra(&ctx, regra).await;
        let mut avisos = EventBus::from_context(&ctx).unwrap().subscribe();
        request.delete(&format!("/api/alert-rules/{regra}")).await;
        let avisos: Vec<_> = std::iter::from_fn(|| avisos.try_recv().ok()).collect();
        let fechado = avisos
            .iter()
            .position(|aviso| aviso.event_type == "alert:resolved")
            .expect("o alerta fecha nas telas abertas");
        assert_eq!(avisos[fechado].payload["id"], aberto.id);
        let excluida = avisos
            .iter()
            .position(|aviso| aviso.event_type == "alert_rule:deleted")
            .unwrap();
        assert!(fechado < excluida);
        limpar_ambiente();
    })
    .await;
}

#[tokio::test]
#[serial]
async fn mudar_o_escopo_encerra_so_o_que_ficou_de_fora() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        entrar(&mut request, &ctx).await;
        let regra = so_a_regra_do_teste(&request, regra_de_queda()).await;
        let fica = dispositivo(&ctx, "Fica", None).await;
        let sai = dispositivo(&ctx, "Sai", None).await;
        for alvo in [&fica, &sai] {
            let monitor_id = monitor_quebrado(&request, &alvo.name, Some(alvo.id)).await;
            processar(&ctx, monitor_id, resultado(MonitorStatus::Down)).await;
        }
        request
            .put(&format!("/api/alert-rules/{regra}"))
            .json(&json!({ "deviceId": fica.id }))
            .await
            .assert_status_ok();
        let status = |device_id: i64| {
            let ctx = ctx.clone();
            async move {
                alert_events::Entity::find()
                    .filter(alert_events_entity::Column::DeviceId.eq(device_id))
                    .one(&ctx.db)
                    .await
                    .unwrap()
                    .unwrap()
                    .status
            }
        };
        assert_eq!(status(fica.id).await, "active");
        assert_eq!(status(sai.id).await, "resolved");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn o_canal_que_falhou_recebe_depois_na_ordem_e_uma_vez_so() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        entrar(&mut request, &ctx).await;
        sem_agrupamento();
        let webhook = Webhook::subir().await;
        let discord = Webhook::subir_em("DISCORD_WEBHOOK_URL").await;
        let ctx = so_com_webhook(&ctx);
        so_a_regra_do_teste(&request, regra_de_queda()).await;
        let monitor_id = monitor_quebrado(&request, "Alvo", None).await;

        discord.responder(StatusCode::BAD_GATEWAY);
        processar(&ctx, monitor_id, resultado(MonitorStatus::Down)).await;
        outbox::dispatch_pending(&ctx).await.expect("despacho");
        assert_eq!(webhook.titulos().len(), 1);
        let linhas = diario(&ctx).await;
        assert_eq!(linhas[0].status, "sent", "um canal aceitou: está anunciado");
        assert_eq!(linhas[1].kind, "redelivery");
        assert_eq!(linhas[1].status, "pending");
        assert!(linhas[1].deliver_after.with_timezone(&Utc) > Utc::now());

        // Ainda fora: a linha espera, sem repetir em quem já recebeu.
        liberar_agora(&ctx).await;
        outbox::dispatch_pending(&ctx).await.expect("despacho");
        assert_eq!(webhook.titulos().len(), 1);
        assert_eq!(diario(&ctx).await[1].status, "pending");

        // A volta sai na hora em quem está no ar, e acorda a fila do outro.
        discord.responder(StatusCode::OK);
        processar(&ctx, monitor_id, resultado(MonitorStatus::Up)).await;
        outbox::dispatch_pending(&ctx).await.expect("despacho");
        assert_eq!(webhook.titulos().len(), 2);
        let titulos = discord.titulos_do_discord();
        assert_eq!(titulos.len(), 2, "{titulos:?}");
        assert!(
            titulos[0].contains('🚨') && titulos[1].contains('✅'),
            "{titulos:?}"
        );
        assert!(diario(&ctx).await.iter().all(|row| row.status == "sent"));

        outbox::dispatch_pending(&ctx).await.expect("despacho");
        assert_eq!(discord.titulos_do_discord().len(), 2);
        limpar_ambiente();
    })
    .await;
}

#[tokio::test]
#[serial]
async fn o_prazo_de_repeticao_conta_do_fim_do_silencio() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        entrar(&mut request, &ctx).await;
        sem_agrupamento();
        let hook = Webhook::subir().await;
        let ctx = so_com_webhook(&ctx);
        let regra = so_a_regra_do_teste(&request, regra_de_queda()).await;
        let monitor_id = monitor_quebrado(&request, "Alvo", None).await;
        processar(&ctx, monitor_id, resultado(MonitorStatus::Down)).await;

        // Silenciado antes de o aviso sair: ele não sai.
        let evento = evento_da_regra(&ctx, regra).await;
        let rota = format!("/api/alerts/{}/silence", evento.id);
        request.post(&rota).json(&json!({ "minutes": 60 })).await;
        outbox::dispatch_pending(&ctx).await.expect("despacho");
        assert!(hook.titulos().is_empty(), "{:?}", hook.titulos());
        let linha = diario(&ctx).await.remove(0);
        assert_eq!(linha.suppress_reason.as_deref(), Some("silenced"));

        // Trinta horas depois o silêncio acaba e o alvo continua caído.
        let mut ativo: notification_outbox::ActiveModel = linha.into();
        ativo.created_at = Set((Utc::now() - Duration::hours(30)).into());
        ativo.update(&ctx.db).await.unwrap();
        request.delete(&rota).await.assert_status_ok();
        outbox::dispatch_pending(&ctx).await.expect("despacho");
        processar(&ctx, monitor_id, resultado(MonitorStatus::Down)).await;

        hook.responder(StatusCode::BAD_GATEWAY);
        liberar_agora(&ctx).await;
        outbox::dispatch_pending(&ctx).await.expect("despacho");
        let linha = diario(&ctx).await.remove(0);
        assert_eq!(linha.status, "pending", "uma falha só não esgota o prazo");

        hook.responder(StatusCode::OK);
        liberar_agora(&ctx).await;
        outbox::dispatch_pending(&ctx).await.expect("despacho");
        assert_eq!(hook.titulos(), ["🚨 [CRITICAL] Queda"]);
        limpar_ambiente();
    })
    .await;
}

#[tokio::test]
#[serial]
async fn fato_visto_uma_vez_so_dispara_mesmo_com_tolerancia_na_regra() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        entrar(&mut request, &ctx).await;
        let regra = so_a_regra_do_teste(
            &request,
            json!({
                "name": "Túnel caiu",
                "condition": {
                    "field": "vpnStatusTransition", "operator": "eq",
                    "value": "connected_to_disconnected"
                },
                "severity": "critical",
                "durationSeconds": 30
            }),
        )
        .await;
        let dataset = json!({ "vpnStatusTransition": "connected_to_disconnected" });
        manager::evaluate(
            &ctx,
            &AlertEvaluationContext {
                scope: AlertEvaluationScope::default(),
                scope_key: "vpn_peer:1".into(),
                target_label: "Filial".into(),
                dataset: dataset.as_object().cloned().unwrap(),
                message: None,
                data: serde_json::Map::new(),
                recovered: false,
                degraded: false,
                refresh_open: false,
            },
        )
        .await
        .expect("avaliação");
        assert_eq!(evento_da_regra(&ctx, regra).await.status, "active");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn verificar_diz_o_que_aconteceu_e_a_pausa_fica_na_auditoria() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        entrar(&mut request, &ctx).await;
        let mut payload = regra_de_queda();
        payload["recoveryWindowSeconds"] = json!(300);
        let regra = so_a_regra_do_teste(&request, payload).await;

        // Porta aberta: o alvo voltou, mas a regra ainda observa a estabilidade.
        let porta = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let monitor = json!({
            "name": "Alvo", "type": "tcp", "target": "127.0.0.1",
            "port": porta.local_addr().unwrap().port()
        });
        let monitor_id = json_of(&request.post("/api/monitors").json(&monitor).await.text())["id"]
            .as_i64()
            .unwrap();
        processar(&ctx, monitor_id, resultado(MonitorStatus::Down)).await;
        let evento = evento_da_regra(&ctx, regra).await;
        let verificar = format!("/api/alerts/{}/verify", evento.id);
        let corpo = json_of(&request.post(&verificar).await.text());
        assert_eq!(corpo["event"]["status"], "recovering", "{corpo}");
        let mensagem = corpo["message"].as_str().unwrap();
        assert!(mensagem.contains("voltou ao normal"), "{mensagem}");

        // Um alerta que sobrou num monitor pausado: nada foi medido.
        request
            .post(&format!("/api/monitors/{monitor_id}/disable"))
            .await
            .assert_status_ok();
        let sobra = alerta_avulso(&ctx, "active", Duration::hours(1)).await;
        let mut ativo: alert_events::ActiveModel = sobra.clone().into();
        ativo.monitor_id = Set(Some(monitor_id));
        ativo.update(&ctx.db).await.unwrap();
        let corpo = json_of(
            &request
                .post(&format!("/api/alerts/{}/verify", sobra.id))
                .await
                .text(),
        );
        let mensagem = corpo["message"].as_str().unwrap();
        assert!(mensagem.contains("pausado"), "{mensagem}");

        // Reativar mede já, e as duas trocas ficam registradas.
        let mut ativo: monitors::ActiveModel = monitors::Entity::find_by_id(monitor_id)
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap()
            .into();
        ativo.next_run_at = Set(Some((Utc::now() + Duration::hours(1)).into()));
        ativo.update(&ctx.db).await.unwrap();
        request
            .post(&format!("/api/monitors/{monitor_id}/enable"))
            .await
            .assert_status_ok();
        let monitor = monitors::Entity::find_by_id(monitor_id)
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        assert!(monitor.next_run_at.is_none());
        let registros: Vec<String> = audit_logs::Entity::find()
            .filter(audit_logs::Column::ResourceId.eq(monitor_id))
            .all(&ctx.db)
            .await
            .unwrap()
            .into_iter()
            .filter_map(|linha| linha.description)
            .collect();
        for esperado in ["Pausou o monitor", "Reativou o monitor"] {
            assert!(
                registros.iter().any(|texto| texto == esperado),
                "{registros:?}"
            );
        }
    })
    .await;
}

/// Uma linha na fila do canal de webhook, criada `atras` no passado.
async fn atrasada(ctx: &AppContext, titulo: &str, atras: Duration) {
    let criada = Utc::now() - atras;
    notification_outbox::ActiveModel {
        group_key: Set("channel:webhook".into()),
        kind: Set("redelivery".into()),
        title: Set(titulo.into()),
        body: Set("Corpo".into()),
        severity: Set("warning".into()),
        metadata: Set(json!({})),
        status: Set("pending".into()),
        inhibitable: Set(false),
        deliver_after: Set(criada.into()),
        created_at: Set(criada.into()),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .expect("linha atrasada");
}

#[tokio::test]
#[serial]
async fn a_fila_de_um_canal_sai_aos_poucos_na_ordem_e_sem_o_vencido() {
    request_with_config::<App, _, _>(RequestConfig::default(), |_request, ctx| async move {
        let hook = Webhook::subir().await;
        let ctx = so_com_webhook(&ctx);
        atrasada(&ctx, "vencida", Duration::hours(25)).await;
        for numero in 0..25 {
            atrasada(&ctx, &format!("m{numero}"), Duration::hours(1)).await;
        }
        // O ciclo do agendador espera o despacho: cada passagem envia um pouco.
        for esperado in [10, 20, 25] {
            outbox::dispatch_pending(&ctx).await.expect("despacho");
            assert_eq!(hook.titulos().len(), esperado);
        }
        let ordem: Vec<String> = (0..25).map(|numero| format!("m{numero}")).collect();
        assert_eq!(hook.titulos(), ordem);
        let vencida = diario(&ctx).await.remove(0);
        assert_eq!(vencida.status, "suppressed");
        assert_eq!(vencida.suppress_reason.as_deref(), Some("undelivered"));
        limpar_ambiente();
    })
    .await;
}

#[tokio::test]
#[serial]
async fn o_canal_que_voltou_recebe_ja_quando_o_outro_cai() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        entrar(&mut request, &ctx).await;
        sem_agrupamento();
        let webhook = Webhook::subir().await;
        let discord = Webhook::subir_em("DISCORD_WEBHOOK_URL").await;
        let ctx = so_com_webhook(&ctx);
        so_a_regra_do_teste(&request, regra_de_queda()).await;
        let monitor_id = monitor_quebrado(&request, "Alvo", None).await;

        // O webhook perdeu o 🚨 e a próxima tentativa dele está longe.
        webhook.responder(StatusCode::BAD_GATEWAY);
        processar(&ctx, monitor_id, resultado(MonitorStatus::Down)).await;
        outbox::dispatch_pending(&ctx).await.expect("despacho");
        let atrasada = diario(&ctx).await.remove(1);
        assert_eq!(atrasada.group_key, "channel:webhook");
        let mut ativo: notification_outbox::ActiveModel = atrasada.into();
        ativo.deliver_after = Set((Utc::now() + Duration::minutes(15)).into());
        ativo.update(&ctx.db).await.unwrap();

        // Agora é ele que está no ar, e o Discord caiu.
        webhook.responder(StatusCode::OK);
        discord.responder(StatusCode::BAD_GATEWAY);
        processar(&ctx, monitor_id, resultado(MonitorStatus::Up)).await;
        outbox::dispatch_pending(&ctx).await.expect("despacho");
        assert_eq!(webhook.titulos().len(), 1, "a fila saiu sem esperar");
        assert!(webhook.titulos()[0].contains('🚨'));

        liberar_agora(&ctx).await;
        outbox::dispatch_pending(&ctx).await.expect("despacho");
        let titulos = webhook.titulos();
        assert_eq!(titulos.len(), 2, "{titulos:?}");
        assert!(titulos[1].contains('✅'), "{titulos:?}");
        limpar_ambiente();
    })
    .await;
}
