//! Testes das rotas de Notificações Web Push (PWA).

use backend::app::App;
use loco_rs::testing::prelude::*;
use netmonitor_core::{models::system_settings, shared::push_key};
use serial_test::serial;

use super::prepare_data;

async fn autenticado(request: &mut loco_rs::TestServer, ctx: &loco_rs::app::AppContext) {
    let session = prepare_data::init_user_login(request, ctx).await;
    let (header, value) = prepare_data::auth_header(&session.token);
    request.add_header(header, value);
}

#[tokio::test]
#[serial]
async fn a_chave_publica_vapid_e_gerada_e_devolvida_com_sucesso() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        autenticado(&mut request, &ctx).await;

        let resposta = request.get("/api/push/vapid-public-key").await;
        assert_eq!(resposta.status_code(), 200, "{}", resposta.text());
        let json: serde_json::Value = serde_json::from_str(&resposta.text()).unwrap();

        let public_key = json["publicKey"].as_str().expect("publicKey em string");
        assert!(!public_key.is_empty());

        // Segunda chamada devolve a mesma chave (persistida em system_settings)
        let resposta2 = request.get("/api/push/vapid-public-key").await;
        let json2: serde_json::Value = serde_json::from_str(&resposta2.text()).unwrap();
        assert_eq!(json2["publicKey"], public_key);

        // A privada só vai cifrada ao banco.
        let private = push_key::load(&ctx.db).await.unwrap().expect("gravada");
        let sealed = system_settings::Model::get(&ctx.db, push_key::SEALED)
            .await
            .unwrap()
            .and_then(|row| row.value)
            .expect("cifrada");
        assert_ne!(sealed, private);
        assert!(system_settings::Model::get(&ctx.db, push_key::PLAIN)
            .await
            .unwrap()
            .is_none());

        // Com outra ENCRYPTION_KEY ela não abre: sai um par novo, que os
        // aparelhos percebem pela pública, e ele se mantém.
        system_settings::Model::set(&ctx.db, push_key::SEALED, Some("bm90LW91cnM=".into()))
            .await
            .unwrap();
        let mut renewed = Vec::new();
        for _ in 0..2 {
            let text = request.get("/api/push/vapid-public-key").await.text();
            let body: serde_json::Value = serde_json::from_str(&text).unwrap();
            renewed.push(body["publicKey"].clone());
        }
        assert_ne!(renewed[0], public_key);
        assert_eq!(renewed[0], renewed[1]);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn o_status_do_push_reporta_dados_e_contagem() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        autenticado(&mut request, &ctx).await;

        let resposta = request.get("/api/push/status").await;
        assert_eq!(resposta.status_code(), 200, "{}", resposta.text());
        let json: serde_json::Value = serde_json::from_str(&resposta.text()).unwrap();

        assert_eq!(json["configured"], true);
        assert_eq!(json["totalSubscriptions"], 0);
        assert_eq!(json["userSubscriptions"], 0);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn registrar_e_remover_subscricao_webpush() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        autenticado(&mut request, &ctx).await;

        let endpoint = "https://fcm.googleapis.com/fcm/send/fake-test-device-token-123";
        let sub_payload = serde_json::json!({
            "endpoint": endpoint,
            "keys": {
                "p256dh": "BNcRdreALRFXTkOOUHK1EtK2wtaz5Ry4YfYCA_0QTpQtUbVlUls0VJXg7A8u-Ts1XbjhazAkj7I99e8QcYP7DkM",
                "auth": "tBHItJI5svbpez7KI4CCXg"
            },
            "userAgent": "Mozilla/5.0 (Windows NT 10.0; Win64; x64)"
        });

        let post_res = request.post("/api/push/subscriptions").json(&sub_payload).await;
        assert_eq!(post_res.status_code(), 200, "{}", post_res.text());
        let post_json: serde_json::Value = serde_json::from_str(&post_res.text()).unwrap();
        assert_eq!(post_json["success"], true);

        // Verifica status com 1 subscrição
        let status_res = request.get("/api/push/status").await;
        let status_json: serde_json::Value = serde_json::from_str(&status_res.text()).unwrap();
        assert_eq!(status_json["totalSubscriptions"], 1);
        assert_eq!(status_json["userSubscriptions"], 1);

        // Remove subscrição
        let del_payload = serde_json::json!({ "endpoint": endpoint });
        let del_res = request.delete("/api/push/subscriptions").json(&del_payload).await;
        assert_eq!(del_res.status_code(), 200, "{}", del_res.text());

        // Status volta a zero
        let status_depois = request.get("/api/push/status").await;
        let depois_json: serde_json::Value = serde_json::from_str(&status_depois.text()).unwrap();
        assert_eq!(depois_json["totalSubscriptions"], 0);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn inscricao_sem_dono_pode_ser_removida_por_quem_tem_o_endpoint() {
    use netmonitor_core::models::_entities::push_subscriptions;
    use sea_orm::{ActiveModelTrait, EntityTrait, PaginatorTrait, Set};

    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        autenticado(&mut request, &ctx).await;

        let endpoint = "https://fcm.googleapis.com/fcm/send/orfa-sem-usuario";
        let now: sea_orm::prelude::DateTimeWithTimeZone = chrono::Utc::now().into();
        push_subscriptions::ActiveModel {
            user_id: Set(None),
            endpoint: Set(endpoint.to_string()),
            p256dh: Set("p256dh".to_string()),
            auth: Set("auth".to_string()),
            created_at: Set(now),
            updated_at: Set(now),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .expect("inscrição órfã");

        let del_res = request
            .delete("/api/push/subscriptions")
            .json(&serde_json::json!({ "endpoint": endpoint }))
            .await;
        assert_eq!(del_res.status_code(), 200, "{}", del_res.text());
        let json: serde_json::Value = serde_json::from_str(&del_res.text()).unwrap();
        assert_eq!(json["rowsAffected"], 1);
        assert_eq!(
            push_subscriptions::Entity::find()
                .count(&ctx.db)
                .await
                .unwrap(),
            0
        );
    })
    .await;
}

/// Um serviço de push local que conta as entregas. A chave pública VAPID serve
/// de chave do navegador: é um ponto P-256 válido, e ninguém decifra nada aqui.
pub(super) async fn navegador_inscrito(
    ctx: &loco_rs::app::AppContext,
    user_id: i64,
) -> std::sync::Arc<std::sync::atomic::AtomicUsize> {
    use netmonitor_core::models::_entities::push_subscriptions;
    use sea_orm::{ActiveModelTrait, Set};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let entregas = std::sync::Arc::new(AtomicUsize::new(0));
    let contador = entregas.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let porta = listener.local_addr().unwrap().port();
    let app = axum::Router::new().route(
        "/{inscricao}",
        axum::routing::post(move || async move {
            contador.fetch_add(1, Ordering::SeqCst);
            axum::http::StatusCode::CREATED
        }),
    );
    tokio::spawn(async move { axum::serve(listener, app).await });
    let chave = netmonitor_nucleo::services::webpush::get_public_key(&ctx.db)
        .await
        .expect("chave");
    let now = chrono::Utc::now().into();
    push_subscriptions::ActiveModel {
        user_id: Set(Some(user_id)),
        endpoint: Set(format!("http://127.0.0.1:{porta}/{user_id}")),
        p256dh: Set(chave),
        auth: Set("AAECAwQFBgcICQoLDA0ODw".into()),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .expect("inscrição");
    entregas
}

async fn avisar(ctx: &loco_rs::app::AppContext, body: String) {
    use netmonitor_nucleo::services::notifications::{
        channels::webpush::WebPushChannel, NotificationChannel, NotificationMessage, Severity,
    };
    WebPushChannel::new()
        .send(
            ctx,
            &NotificationMessage {
                title: "🔔 [10 ALERTAS] Matriz".into(),
                body,
                severity: Severity::Critical,
                metadata: serde_json::json!({ "area": "core" }),
            },
        )
        .await;
}

#[tokio::test]
#[serial]
async fn resumo_grande_demais_para_o_push_chega_cortado() {
    request_with_config::<App, _, _>(RequestConfig::default(), |request, ctx| async move {
        let session = prepare_data::init_user_login(&request, &ctx).await;
        let entregas = navegador_inscrito(&ctx, session.user.id).await;
        avisar(&ctx, "Servidor fora do ar há muito tempo. ".repeat(200)).await;
        assert_eq!(entregas.load(std::sync::atomic::Ordering::SeqCst), 1);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn conta_desativada_nao_recebe_mais_alertas() {
    request_with_config::<App, _, _>(RequestConfig::default(), |request, ctx| async move {
        use sea_orm::{ActiveModelTrait, IntoActiveModel, Set};
        let session = prepare_data::init_user_login(&request, &ctx).await;
        let entregas = navegador_inscrito(&ctx, session.user.id).await;
        let mut conta = session.user.clone().into_active_model();
        conta.active = Set(false);
        conta.update(&ctx.db).await.expect("desativar");
        avisar(&ctx, "Queda".into()).await;
        assert_eq!(entregas.load(std::sync::atomic::Ordering::SeqCst), 0);
    })
    .await;
}
