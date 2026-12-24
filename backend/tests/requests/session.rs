//! A sessão depois do login: trocar a própria senha, renovar em uso e abrir os
//! streams com o bilhete.

use std::time::Duration;

use backend::app::App;
use loco_rs::{app::AppContext, auth::jwt::JWT, testing::prelude::*, TestServer};
use netmonitor_core::models::users;
use netmonitor_nucleo::services::users::Role;
use sea_orm::{ActiveModelTrait, IntoActiveModel, Set};
use serde_json::{json, Map, Value};
use serial_test::serial;

use super::prepare_data::{self, auth_header, OPERATOR_PASSWORD};

const RENEWED: &str = "x-session-token";

/// Um token do usuário com a idade dada: o de verdade, com outro `iat`.
fn token_with_age(ctx: &AppContext, user: &users::Model, age_seconds: i64) -> String {
    let config = ctx.config.get_jwt_config().unwrap();
    let jwt = JWT::new(&config.secret);
    let fresh = user
        .generate_jwt(&config.secret, config.expiration)
        .unwrap();
    let mut claims: Map<String, Value> = jwt.validate(&fresh).unwrap().claims.claims;
    claims.insert(
        "iat".into(),
        (chrono::Utc::now().timestamp() - age_seconds).into(),
    );
    jwt.generate_token(3_600, user.pid.to_string(), claims)
        .unwrap()
}

/// Um token como os de antes do `sid`: só a conta, a validade e a marca da
/// senha.
fn legacy_token(ctx: &AppContext, user: &users::Model) -> String {
    let config = ctx.config.get_jwt_config().unwrap();
    let jwt = JWT::new(&config.secret);
    let fresh = user
        .generate_jwt(&config.secret, config.expiration)
        .unwrap();
    let mut claims = jwt.validate(&fresh).unwrap().claims.claims;
    claims.retain(|name, _| name == "pwd");
    jwt.generate_token(3_600, user.pid.to_string(), claims)
        .unwrap()
}

/// O `sid` do token.
fn session_id(ctx: &AppContext, token: &str) -> String {
    let secret = &ctx.config.get_jwt_config().unwrap().secret;
    let claims = JWT::new(secret).validate(token).unwrap().claims.claims;
    claims["sid"].as_str().unwrap().to_owned()
}

async fn status_of(request: &TestServer, token: &str, path: &str) -> u16 {
    let (header, value) = auth_header(token);
    request
        .get(path)
        .clear_headers()
        .add_header(header, value)
        .await
        .status_code()
        .as_u16()
}

async fn renewed_by(request: &TestServer, token: &str, path: &str) -> Option<String> {
    let (header, value) = auth_header(token);
    let response = request.get(path).add_header(header, value).await;
    let renewed = response.maybe_header(RENEWED)?;
    assert_eq!(response.header("cache-control"), "no-store");
    Some(renewed.to_str().unwrap().to_owned())
}

#[tokio::test]
#[serial]
async fn cada_um_troca_a_propria_senha_e_so_a_sessao_dele_continua() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        // Quem só lê também troca a dele.
        let user = prepare_data::session_with_role(&mut request, &ctx, Role::Viewer).await;
        let jwt = ctx.config.get_jwt_config().unwrap();
        let other = user.generate_jwt(&jwt.secret, jwt.expiration).unwrap();
        let mut events = netmonitor_core::events::EventBus::from_context(&ctx)
            .unwrap()
            .subscribe();
        let change = |current: &str, new: &str| {
            request
                .put("/api/auth/password")
                .json(&json!({ "currentPassword": current, "newPassword": new }))
        };

        for (current, new, field) in [
            ("Senha-errada-1", "Nova-senha-1", "currentPassword"),
            (OPERATOR_PASSWORD, "curta", "newPassword"),
            (OPERATOR_PASSWORD, "sem-maiuscula-1", "newPassword"),
            (OPERATOR_PASSWORD, OPERATOR_PASSWORD, "newPassword"),
        ] {
            let refused = change(current, new).await;
            assert_eq!(refused.status_code(), 422, "{}", refused.text());
            assert_eq!(refused.json::<Value>()["errors"][0]["field"], field);
        }
        assert_eq!(status_of(&request, &other, "/api/sites").await, 200);

        let changed = change(OPERATOR_PASSWORD, "Nova-senha-1").await;
        assert_eq!(changed.status_code(), 200, "{}", changed.text());
        let token = changed.json::<Value>()["token"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(status_of(&request, &token, "/api/sites").await, 200);
        assert_eq!(status_of(&request, &other, "/api/sites").await, 401);

        let end = std::iter::from_fn(|| events.try_recv().ok())
            .find(|event| event.event_type == "user:access_updated")
            .expect("aviso às outras sessões");
        assert_eq!(end.payload["reason"], "password");
        assert_eq!(end.payload["keptSession"], session_id(&ctx, &token));

        let login = request
            .post("/api/auth/login")
            .json(&json!({ "email": user.email, "password": "Nova-senha-1" }))
            .await;
        assert_eq!(login.status_code(), 200);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn sessao_em_uso_renova_e_continua_a_mesma() {
    request_with_config::<App, _, _>(RequestConfig::default(), |request, ctx| async move {
        let user = prepare_data::init_operator(&ctx).await.user;
        let fresh = token_with_age(&ctx, &user, 60);
        assert_eq!(renewed_by(&request, &fresh, "/api/sites").await, None);

        let used = token_with_age(&ctx, &user, 2 * 86_400);
        for path in ["/api/sites", "/api/auth/me"] {
            let renewed = renewed_by(&request, &used, path).await.expect(path);
            assert_eq!(session_id(&ctx, &renewed), session_id(&ctx, &used));
            assert_eq!(status_of(&request, &renewed, "/api/sites").await, 200);
            assert_eq!(renewed_by(&request, &renewed, path).await, None);
        }
    })
    .await;
}

#[tokio::test]
#[serial]
async fn sem_papel_valido_ou_com_a_conta_encerrada_nao_renova() {
    request_with_config::<App, _, _>(RequestConfig::default(), |request, ctx| async move {
        let user = prepare_data::init_operator(&ctx).await.user;
        let used = token_with_age(&ctx, &user, 2 * 86_400);

        let mut active = user.into_active_model();
        active.role = Set("extinto".into());
        let user = active.update(&ctx.db).await.unwrap();
        assert_eq!(renewed_by(&request, &used, "/api/auth/me").await, None);
        assert_eq!(renewed_by(&request, &used, "/api/sites").await, None);

        let mut active = user.into_active_model();
        active.role = Set("admin".into());
        active.password = Set("outro-hash".into());
        let user = active.update(&ctx.db).await.unwrap();
        assert_eq!(status_of(&request, &used, "/api/auth/me").await, 401);
        assert_eq!(renewed_by(&request, &used, "/api/sites").await, None);

        let used = token_with_age(&ctx, &user, 2 * 86_400);
        let mut active = user.into_active_model();
        active.active = Set(false);
        active.update(&ctx.db).await.unwrap();
        assert_eq!(status_of(&request, &used, "/api/auth/me").await, 401);
        assert_eq!(renewed_by(&request, &used, "/api/sites").await, None);
    })
    .await;
}

async fn ticket_for(request: &TestServer, token: &str) -> String {
    let (header, value) = auth_header(token);
    let response = request
        .post("/api/auth/stream-ticket")
        .add_header(header, value)
        .await;
    assert_eq!(response.status_code(), 200, "{}", response.text());
    response.json::<Value>()["ticket"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// Abre o stream sem cabeçalho, como o navegador. `None`: abriu e ficou aberto.
async fn open_stream(request: &TestServer, url: &str) -> Option<u16> {
    let opening = async { request.get(url).await.status_code().as_u16() };
    tokio::time::timeout(Duration::from_millis(700), opening)
        .await
        .ok()
}

#[tokio::test]
#[serial]
async fn o_bilhete_abre_o_stream_uma_vez_e_o_token_na_url_nao_abre() {
    request_with_config::<App, _, _>(RequestConfig::default(), |request, ctx| async move {
        let session = prepare_data::init_operator(&ctx).await;
        for path in ["/api/events/stream", "/api/logs/stream"] {
            let ticket = ticket_for(&request, &session.token).await;
            let url = format!("{path}?ticket={ticket}");
            assert_eq!(open_stream(&request, &url).await, None, "{path} não abriu");
            assert_eq!(open_stream(&request, &url).await, Some(401), "segundo uso");

            let legacy = format!("{path}?token={}", session.token);
            assert_eq!(open_stream(&request, &legacy).await, Some(401));
            assert_eq!(open_stream(&request, path).await, Some(401));
        }

        // Só vale num stream, e só enquanto a sessão valer.
        let ticket = ticket_for(&request, &session.token).await;
        assert_eq!(status_of(&request, &ticket, "/api/sites").await, 401);
        let other = request.get(&format!("/api/sites?ticket={ticket}")).await;
        assert_eq!(other.status_code(), 401);
        let mut active = session.user.into_active_model();
        active.active = Set(false);
        active.update(&ctx.db).await.unwrap();
        let url = format!("/api/events/stream?ticket={ticket}");
        assert_eq!(open_stream(&request, &url).await, Some(401));
    })
    .await;
}

/// O corpo de um stream que a central encerrou.
async fn closed_stream(stream: impl std::future::Future<Output = String>) -> String {
    tokio::time::timeout(Duration::from_secs(5), stream)
        .await
        .expect("o stream continuou aberto")
}

fn stream_with(
    request: &TestServer,
    token: &str,
    path: &str,
) -> impl std::future::Future<Output = String> {
    let (header, value) = auth_header(token);
    let stream = request.get(path).add_header(header, value);
    async move { stream.await.text() }
}

async fn change_password_with(request: &TestServer, token: &str) -> String {
    tokio::time::sleep(Duration::from_millis(500)).await;
    let (header, value) = auth_header(token);
    let changed = request
        .put("/api/auth/password")
        .add_header(header, value)
        .json(&json!({
            "currentPassword": OPERATOR_PASSWORD, "newPassword": "Nova-senha-1"
        }))
        .await;
    assert_eq!(changed.status_code(), 200, "{}", changed.text());
    changed.json::<Value>()["token"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// Todo stream aberto antes da troca fecha: o da própria sessão pode ser de uma
/// cópia do token. Só as outras sessões recebem o aviso, que desloga a tela; a
/// que trocou volta com o token novo, e a cópia não volta.
#[tokio::test]
#[serial]
async fn trocar_a_propria_senha_fecha_todos_os_streams_e_so_o_token_novo_volta() {
    request_with_config::<App, _, _>(RequestConfig::default(), |request, ctx| async move {
        let session = prepare_data::init_operator(&ctx).await;
        let jwt = ctx.config.get_jwt_config().unwrap();
        let other = session
            .user
            .generate_jwt(&jwt.secret, jwt.expiration)
            .unwrap();
        let ticket = ticket_for(&request, &session.token).await;
        let by_ticket = request.get(&format!("/api/events/stream?ticket={ticket}"));
        let (mine, mine_by_ticket, my_logs, theirs, token) = tokio::join!(
            closed_stream(stream_with(&request, &session.token, "/api/events/stream")),
            closed_stream(async { by_ticket.await.text() }),
            closed_stream(stream_with(&request, &session.token, "/api/logs/stream")),
            closed_stream(stream_with(&request, &other, "/api/events/stream")),
            change_password_with(&request, &session.token),
        );
        for body in [&mine, &mine_by_ticket, &my_logs] {
            assert!(body.contains("stream:connected"), "{body}");
            assert!(!body.contains("user:access_updated"), "{body}");
        }
        assert!(theirs.contains(r#""reason":"password""#), "{theirs}");

        for path in ["/api/events/stream", "/api/logs/stream"] {
            assert_eq!(status_of(&request, &session.token, path).await, 401);
            let ticket = ticket_for(&request, &token).await;
            let url = format!("{path}?ticket={ticket}");
            assert_eq!(open_stream(&request, &url).await, None, "{path} não voltou");
        }
    })
    .await;
}

/// Token de antes do `sid`: a conexão aberta com ele, os tokens que cada aba
/// ganhou ao renová-lo e o da troca de senha são todos a mesma sessão.
#[tokio::test]
#[serial]
async fn token_sem_sid_troca_a_senha_sem_derrubar_a_propria_tela() {
    request_with_config::<App, _, _>(RequestConfig::default(), |request, ctx| async move {
        let user = prepare_data::init_operator(&ctx).await.user;
        let old = legacy_token(&ctx, &user);
        let ticket = ticket_for(&request, &old).await;
        let mine = renewed_by(&request, &old, "/api/sites").await.unwrap();
        let tab = renewed_by(&request, &old, "/api/auth/me").await.unwrap();
        assert_eq!(session_id(&ctx, &mine), session_id(&ctx, &tab));

        let by_ticket = request.get(&format!("/api/events/stream?ticket={ticket}"));
        // Com o próprio token antigo: a renovação dele ainda não tinha chegado.
        let (by_header, by_ticket, token) = tokio::join!(
            closed_stream(stream_with(&request, &old, "/api/events/stream")),
            closed_stream(async { by_ticket.await.text() }),
            change_password_with(&request, &old),
        );
        for body in [by_header, by_ticket] {
            assert!(!body.contains("user:access_updated"), "{body}");
        }
        assert_eq!(session_id(&ctx, &token), session_id(&ctx, &mine));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_renovacao_repete_o_login_e_a_troca_de_senha_o_recomeca() {
    request_with_config::<App, _, _>(RequestConfig::default(), |request, ctx| async move {
        let user = prepare_data::init_operator(&ctx).await.user;
        let config = ctx.config.get_jwt_config().unwrap();
        let jwt = JWT::new(&config.secret);
        let now = chrono::Utc::now().timestamp();
        let signed_in = |days: i64| {
            let used = token_with_age(&ctx, &user, 2 * 86_400);
            let mut claims = jwt.validate(&used).unwrap().claims.claims;
            claims.insert("auth_time".into(), (now - days * 86_400).into());
            jwt.generate_token(3_600, user.pid.to_string(), claims)
                .unwrap()
        };
        let login_of = |token: &str| {
            jwt.validate(token).unwrap().claims.claims["auth_time"]
                .as_i64()
                .unwrap()
        };
        let renewed = renewed_by(&request, &signed_in(80), "/api/sites")
            .await
            .unwrap();
        assert_eq!(login_of(&renewed), now - 80 * 86_400);

        let old = signed_in(91);
        assert_eq!(renewed_by(&request, &old, "/api/sites").await, None);
        assert_eq!(status_of(&request, &old, "/api/sites").await, 200);

        let (header, value) = auth_header(&old);
        let changed = request
            .put("/api/auth/password")
            .add_header(header, value)
            .json(&json!({
                "currentPassword": OPERATOR_PASSWORD, "newPassword": "Nova-senha-1"
            }))
            .await;
        let body = changed.json::<Value>();
        assert!(login_of(body["token"].as_str().unwrap()) >= now);
    })
    .await;
}
