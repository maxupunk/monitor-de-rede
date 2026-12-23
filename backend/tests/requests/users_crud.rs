use backend::app::App;
use loco_rs::testing::prelude::*;
use netmonitor_core::models::users;
use netmonitor_nucleo::services::users::Role;
use sea_orm::{ActiveModelTrait, IntoActiveModel, Set};
use serial_test::serial;

use super::prepare_data;

async fn session_with_role(
    request: &mut loco_rs::TestServer,
    ctx: &loco_rs::app::AppContext,
    role: Role,
) -> users::Model {
    let session = prepare_data::init_operator(ctx).await;
    let mut active = session.user.into_active_model();
    active.role = Set(role.as_str().to_string());
    let user = active.update(&ctx.db).await.unwrap();
    let (header, value) = prepare_data::auth_header(&session.token);
    request.add_header(header, value);
    user
}

#[tokio::test]
#[serial]
async fn administrador_cria_lista_atualiza_e_exclui_usuario() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session_with_role(&mut request, &ctx, Role::Admin).await;

        let created = request
            .post("/api/users")
            .json(&serde_json::json!({
                "name": "Leitura NOC",
                "email": "noc@example.com",
                "password": "SenhaForte1",
                "role": "viewer"
            }))
            .await;
        assert_eq!(created.status_code(), 201, "{}", created.text());
        let body: serde_json::Value = serde_json::from_str(&created.text()).unwrap();
        assert_eq!(body["role"], "viewer");
        assert_eq!(body["active"], true);
        let id = body["id"].as_i64().unwrap();

        let listed = request.get("/api/users").await;
        assert_eq!(listed.status_code(), 200, "{}", listed.text());
        let rows: serde_json::Value = serde_json::from_str(&listed.text()).unwrap();
        assert_eq!(rows.as_array().unwrap().len(), 2);

        let updated = request
            .put(&format!("/api/users/{id}"))
            .json(&serde_json::json!({
                "name": "Operador NOC",
                "email": "noc@example.com",
                "password": "",
                "role": "operator",
                "active": true
            }))
            .await;
        assert_eq!(updated.status_code(), 200, "{}", updated.text());
        let body: serde_json::Value = serde_json::from_str(&updated.text()).unwrap();
        assert_eq!(body["fullName"], "Operador NOC");
        assert_eq!(body["role"], "operator");

        let deleted = request.delete(&format!("/api/users/{id}")).await;
        assert_eq!(deleted.status_code(), 204, "{}", deleted.text());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn visualizador_pode_ler_mas_nao_escrever() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session_with_role(&mut request, &ctx, Role::Viewer).await;

        let read = request.get("/api/sites").await;
        assert_eq!(read.status_code(), 200, "{}", read.text());

        let write = request
            .post("/api/sites")
            .json(&serde_json::json!({ "name": "Bloqueado" }))
            .await;
        assert_eq!(write.status_code(), 403, "{}", write.text());
        assert!(write.text().contains("perfil"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn operador_nao_gerencia_usuarios() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session_with_role(&mut request, &ctx, Role::Operator).await;
        let response = request.get("/api/users").await;
        assert_eq!(response.status_code(), 403, "{}", response.text());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn administrador_nao_remove_a_si_mesmo_nem_o_ultimo_admin() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let admin = session_with_role(&mut request, &ctx, Role::Admin).await;

        let deleted = request.delete(&format!("/api/users/{}", admin.id)).await;
        assert_eq!(deleted.status_code(), 409, "{}", deleted.text());

        let demoted = request
            .put(&format!("/api/users/{}", admin.id))
            .json(&serde_json::json!({
                "name": admin.name,
                "email": admin.email,
                "password": "",
                "role": "viewer",
                "active": true
            }))
            .await;
        assert_eq!(demoted.status_code(), 409, "{}", demoted.text());
    })
    .await;
}

/// Um usuário comum com sessão aberta, criado pelo administrador da requisição.
async fn usuario_com_sessao(request: &loco_rs::TestServer) -> (i64, String) {
    let created = request
        .post("/api/users")
        .json(&serde_json::json!({
            "name": "Operador NOC",
            "email": "noc@example.com",
            "password": "SenhaForte1",
            "role": "operator"
        }))
        .await;
    assert_eq!(created.status_code(), 201, "{}", created.text());
    let id = created.json::<serde_json::Value>()["id"].as_i64().unwrap();
    (id, entrar(request, "SenhaForte1").await)
}

async fn entrar(request: &loco_rs::TestServer, password: &str) -> String {
    let login = request
        .post("/api/auth/login")
        .json(&serde_json::json!({ "email": "noc@example.com", "password": password }))
        .await;
    assert_eq!(login.status_code(), 200, "{}", login.text());
    login.json::<serde_json::Value>()["token"]
        .as_str()
        .unwrap()
        .to_owned()
}

async fn status_com(request: &loco_rs::TestServer, token: &str, path: &str) -> u16 {
    let (header, value) = prepare_data::auth_header(token);
    // Sem limpar, o cabeçalho do administrador iria junto — e na frente.
    let response = request
        .get(path)
        .clear_headers()
        .add_header(header, value)
        .await;
    response.status_code().as_u16()
}

/// O aviso de fim de sessão que o SSE do usuário recebeu — e que cala a
/// conexão dele dali em diante.
fn motivo_do_fim(
    events: &mut tokio::sync::broadcast::Receiver<netmonitor_core::events::DomainEvent>,
    ctx: &loco_rs::app::AppContext,
    user_id: i64,
) -> String {
    use netmonitor_core::{
        areas::AreaPolicies,
        events::{DomainEvent, EventAudience},
        roles::AreaAccess,
    };
    let mut audience = EventAudience::new(
        Some(user_id),
        AreaAccess::new(Role::Admin, std::collections::BTreeMap::new()),
        AreaPolicies::from_context(ctx),
    );
    let end = std::iter::from_fn(|| events.try_recv().ok())
        .find(|event| event.event_type == "user:access_updated")
        .expect("aviso de fim de sessão");
    assert!(audience.admits(&end), "o aviso chega ao próprio usuário");
    let any = DomainEvent {
        event_type: "monitor:result".into(),
        payload: serde_json::json!({}),
        occurred_at: String::new(),
    };
    assert!(!audience.admits(&any), "depois dele, mais nada chega");
    end.payload["reason"].as_str().unwrap().to_owned()
}

#[tokio::test]
#[serial]
async fn trocar_a_senha_encerra_as_sessoes_abertas_com_a_antiga() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let (id, token) = usuario_com_sessao(&request).await;
        assert_eq!(status_com(&request, &token, "/api/sites").await, 200);
        let bus = netmonitor_core::events::EventBus::from_context(&ctx).unwrap();
        let mut events = bus.subscribe();

        let mudar = |password: &str| {
            serde_json::json!({
                "name": "Operador NOC",
                "email": "noc@example.com",
                "password": password,
                "role": "operator",
                "active": true
            })
        };
        // Sem senha nova, a sessão continua.
        request
            .put(&format!("/api/users/{id}"))
            .json(&mudar(""))
            .await
            .assert_status_ok();
        assert_eq!(status_com(&request, &token, "/api/sites").await, 200);
        while events.try_recv().is_ok() {}

        request
            .put(&format!("/api/users/{id}"))
            .json(&mudar("OutraSenha2"))
            .await
            .assert_status_ok();
        assert_eq!(status_com(&request, &token, "/api/sites").await, 401);
        assert_eq!(status_com(&request, &token, "/api/auth/me").await, 401);
        assert_eq!(motivo_do_fim(&mut events, &ctx, id), "password");

        let nova = entrar(&request, "OutraSenha2").await;
        assert_eq!(status_com(&request, &nova, "/api/sites").await, 200);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn desativar_ou_excluir_encerra_a_sessao_e_o_sse_abertos() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let (id, token) = usuario_com_sessao(&request).await;
        let bus = netmonitor_core::events::EventBus::from_context(&ctx).unwrap();
        let mut events = bus.subscribe();

        let desativado = request
            .put(&format!("/api/users/{id}"))
            .json(&serde_json::json!({
                "name": "Operador NOC",
                "email": "noc@example.com",
                "password": "",
                "role": "operator",
                "areaRoles": { "servers": "viewer" },
                "active": false
            }))
            .await;
        assert_eq!(desativado.status_code(), 200, "{}", desativado.text());
        // Os papéis gravados continuam na tela do administrador.
        assert_eq!(
            desativado.json::<serde_json::Value>()["areaRoles"],
            serde_json::json!({ "servers": "viewer" })
        );
        assert_eq!(motivo_do_fim(&mut events, &ctx, id), "disabled");
        assert_eq!(status_com(&request, &token, "/api/auth/me").await, 401);

        let excluido = request.delete(&format!("/api/users/{id}")).await;
        assert_eq!(excluido.status_code(), 204, "{}", excluido.text());
        assert_eq!(motivo_do_fim(&mut events, &ctx, id), "deleted");
        // 401, e não 404: é o que faz a tela voltar para o login.
        assert_eq!(status_com(&request, &token, "/api/auth/me").await, 401);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn lista_mostra_o_ultimo_login_de_cada_usuario() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let admin = session_with_role(&mut request, &ctx, Role::Admin).await;
        let (id, _) = usuario_com_sessao(&request).await;

        let rows: Vec<serde_json::Value> = request.get("/api/users").await.json();
        let row = |id: i64| rows.iter().find(|row| row["id"] == id).unwrap();
        let at = row(id)["lastLoginAt"].as_str().expect("entrou agora");
        assert!(chrono::DateTime::parse_from_rfc3339(at).is_ok(), "{at}");
        // Nunca passou pelo login: sem data, e não uma data inventada.
        assert!(row(admin.id).get("lastLoginAt").is_none());

        // Editar o cadastro não apaga o dado da resposta que a tela mostra.
        let editado: serde_json::Value = request
            .put(&format!("/api/users/{id}"))
            .json(&serde_json::json!({
                "name": "Outro nome",
                "email": "noc@example.com",
                "password": "",
                "role": "operator",
                "active": true
            }))
            .await
            .json();
        assert_eq!(editado["lastLoginAt"], at, "{editado}");
    })
    .await;
}

/// As conexões abertas com a senha antiga fecham, em vez de só se calarem: a
/// resposta de cada stream só termina quando o servidor o encerra.
#[tokio::test]
#[serial]
async fn trocar_a_senha_fecha_os_streams_abertos() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let (id, token) = usuario_com_sessao(&request).await;
        let abrir = |path: &'static str| {
            let (header, value) = prepare_data::auth_header(&token);
            let stream = request.get(path).clear_headers().add_header(header, value);
            async move {
                tokio::time::timeout(std::time::Duration::from_secs(15), stream)
                    .await
                    .unwrap_or_else(|_| panic!("{path} continuou aberto"))
            }
        };
        let cadastro = |name: &str, password: &str| {
            serde_json::json!({
                "name": name,
                "email": "noc@example.com",
                "password": password,
                "role": "operator",
                "active": true
            })
        };
        let editar = async {
            // As duas conexões primeiro: a edição sem senha não as fecha.
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            for (name, password) in [("Outro nome", ""), ("Outro nome", "OutraSenha2")] {
                request
                    .put(&format!("/api/users/{id}"))
                    .json(&cadastro(name, password))
                    .await
                    .assert_status_ok();
            }
        };
        let (eventos, logs, ()) = tokio::join!(
            abrir("/api/events/stream"),
            abrir("/api/logs/stream"),
            editar
        );

        eventos.assert_status_ok();
        assert_eq!(
            eventos.text().matches("user:access_updated").count(),
            2,
            "o papel (edição sem senha) e o fim da sessão: {}",
            eventos.text()
        );
        assert!(eventos.text().contains(r#""reason":"password""#));
        logs.assert_status_ok();
        assert!(logs.text().contains("stream:connected"));
    })
    .await;
}
