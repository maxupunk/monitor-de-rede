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
async fn administrador_lista_logs_de_auditoria() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session_with_role(&mut request, &ctx, Role::Admin).await;

        let login = request
            .post("/api/auth/login")
            .json(&serde_json::json!({
                "email": prepare_data::OPERATOR_EMAIL,
                "password": prepare_data::OPERATOR_PASSWORD
            }))
            .await;
        assert_eq!(login.status_code(), 200, "{}", login.text());

        let response = request.get("/api/audit-logs").await;
        assert_eq!(response.status_code(), 200, "{}", response.text());

        let body: serde_json::Value = serde_json::from_str(&response.text()).unwrap();
        let data = body["data"].as_array().expect("data array");
        assert!(!data.is_empty(), "esperava ao menos o log de login");
        let actions: Vec<&str> = data.iter().map(|l| l["action"].as_str().unwrap()).collect();
        assert!(
            actions.contains(&"login"),
            "esperava log de login: {actions:?}"
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn operador_ou_visualizador_nao_acessa_auditoria() {
    for role in [Role::Operator, Role::Viewer] {
        request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
            session_with_role(&mut request, &ctx, role).await;

            let response = request.get("/api/audit-logs").await;
            assert_eq!(response.status_code(), 403, "{}", response.text());
        })
        .await;
    }
}

#[tokio::test]
#[serial]
async fn filtra_logs_por_acao_e_recurso() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let admin = session_with_role(&mut request, &ctx, Role::Admin).await;

        let site = request
            .post("/api/sites")
            .json(&serde_json::json!({ "name": "Audit Site" }))
            .await;
        assert_eq!(site.status_code(), 201, "{}", site.text());

        let by_action = request.get("/api/audit-logs?action=create").await;
        assert_eq!(by_action.status_code(), 200, "{}", by_action.text());
        let body: serde_json::Value = serde_json::from_str(&by_action.text()).unwrap();
        assert!(body["data"]
            .as_array()
            .unwrap()
            .iter()
            .all(|l| l["action"] == "create"));

        let by_user = request
            .get(&format!("/api/audit-logs?userId={}", admin.id))
            .await;
        assert_eq!(by_user.status_code(), 200, "{}", by_user.text());
        let body: serde_json::Value = serde_json::from_str(&by_user.text()).unwrap();
        assert!(!body["data"].as_array().unwrap().is_empty());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn paginacao_devolve_meta_correta() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session_with_role(&mut request, &ctx, Role::Admin).await;

        let response = request.get("/api/audit-logs?page=1&limit=5").await;
        assert_eq!(response.status_code(), 200, "{}", response.text());

        let body: serde_json::Value = serde_json::from_str(&response.text()).unwrap();
        assert!(body["meta"]["currentPage"].is_u64());
        assert!(body["meta"]["lastPage"].is_u64());
        assert!(body["meta"]["total"].is_u64());
        assert!(body["meta"]["perPage"].is_u64());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_busca_acha_por_recurso_e_por_quem_fez() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let admin = session_with_role(&mut request, &ctx, Role::Admin).await;
        for name in ["Matriz Norte", "Filial Sul"] {
            let site = request
                .post("/api/sites")
                .json(&serde_json::json!({ "name": name }))
                .await;
            assert_eq!(site.status_code(), 201, "{}", site.text());
        }
        let labels = |text: String| -> Vec<String> {
            let body: serde_json::Value = serde_json::from_str(&text).unwrap();
            body["data"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|row| row["resourceLabel"].as_str().map(str::to_owned))
                .collect()
        };

        let by_label = labels(request.get("/api/audit-logs?q=matriz").await.text());
        assert_eq!(by_label, ["Matriz Norte"]);

        let email = admin.email.to_uppercase().replace('@', "%40");
        let by_author = labels(
            request
                .get(&format!("/api/audit-logs?q={email}&resourceType=site"))
                .await
                .text(),
        );
        assert_eq!(by_author, ["Filial Sul", "Matriz Norte"]);

        let none = labels(request.get("/api/audit-logs?q=inexistente").await.text());
        assert!(none.is_empty(), "{none:?}");
    })
    .await;
}

fn of<'a>(entries: &'a [Entry], kind: &str) -> Vec<&'a Entry> {
    entries
        .iter()
        .filter(|entry| entry.1.as_deref() == Some(kind))
        .collect()
}

/// `(ação, recurso, usuário, descrição, alterações)` de cada registro, do mais
/// antigo para o mais novo.
type Entry = (
    String,
    Option<String>,
    Option<i64>,
    String,
    Option<serde_json::Value>,
);

async fn trail(ctx: &loco_rs::app::AppContext) -> Vec<Entry> {
    use netmonitor_core::models::audit_logs;
    use sea_orm::{EntityTrait, QueryOrder};
    audit_logs::Entity::find()
        .order_by_asc(audit_logs::Column::Id)
        .all(&ctx.db)
        .await
        .expect("auditoria")
        .into_iter()
        .map(|row| {
            (
                row.action,
                row.resource_type,
                row.user_id,
                row.description.unwrap_or_default(),
                row.changes,
            )
        })
        .collect()
}

#[tokio::test]
#[serial]
async fn login_recusado_fica_na_trilha_sem_usuario_e_sem_o_que_foi_digitado() {
    request_with_config::<App, _, _>(RequestConfig::default(), |request, ctx| async move {
        let session = prepare_data::init_operator(&ctx).await;
        for (email, password) in [
            (prepare_data::OPERATOR_EMAIL, "Senha-errada-9"),
            // A senha no campo de e-mail: engano comum, e não pode ir à trilha.
            ("Minha-Senha-Secreta-1", "x"),
        ] {
            let response = request
                .post("/api/auth/login")
                .json(&serde_json::json!({ "email": email, "password": password }))
                .await;
            assert_eq!(response.status_code(), 401, "{}", response.text());
        }

        let entries = trail(&ctx).await;
        let refused: Vec<&Entry> = entries
            .iter()
            .filter(|entry| entry.3.starts_with("Login recusado"))
            .collect();
        assert_eq!(refused.len(), 2, "{entries:?}");
        assert!(refused[0].3.contains("senha incorreta"));
        assert!(refused[1].3.contains("e-mail sem cadastro"));
        assert!(refused.iter().all(|entry| entry.2.is_none()));

        let dump = format!("{entries:?}").to_lowercase();
        assert!(!dump.contains("senha-errada-9"), "{dump}");
        assert!(!dump.contains("minha-senha-secreta"), "{dump}");

        // Recusa não vira "último login" na lista de usuários.
        let logins = netmonitor_nucleo::services::users::UserService::new(&ctx.db)
            .last_logins()
            .await
            .unwrap();
        assert!(!logins.contains_key(&session.user.id));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn instalacao_e_troca_de_senha_ficam_na_trilha_sem_a_senha() {
    use netmonitor_nucleo::services::auth::setup::SetupService;

    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let token = SetupService::new(&ctx.db).token().await.unwrap();
        let setup = request
            .post("/api/auth/setup")
            .json(&serde_json::json!({
                "name": "Operador", "email": "admin@netmonitor.local",
                "password": "Primeira-senha-1", "token": token,
            }))
            .await;
        assert_eq!(setup.status_code(), 200, "{}", setup.text());
        let setup: serde_json::Value = serde_json::from_str(&setup.text()).unwrap();

        let (header, value) = prepare_data::auth_header(setup["token"].as_str().unwrap());
        for (current, status) in [("Senha-errada-9", 422), ("Primeira-senha-1", 200)] {
            let change = request
                .put("/api/auth/password")
                .add_header(header.clone(), value.clone())
                .json(&serde_json::json!({
                    "currentPassword": current, "newPassword": "Segunda-senha-2"
                }))
                .await;
            assert_eq!(change.status_code(), status, "{}", change.text());
        }

        // O administrador troca a senha de outro usuário pela tela.
        let other = prepare_data::create_user(&ctx, "Ana", "ana@loco.com", "Ana-senha-1").await;
        let session = users::Model::find_by_email(&ctx.db, "admin@netmonitor.local")
            .await
            .unwrap();
        let jwt = ctx.config.get_jwt_config().unwrap();
        let (header, value) =
            prepare_data::auth_header(&session.generate_jwt(&jwt.secret, jwt.expiration).unwrap());
        request.add_header(header, value);
        let update = request
            .put(&format!("/api/users/{}", other.id))
            .json(&serde_json::json!({
                "name": "Ana", "email": "ana@loco.com", "password": "Terceira-senha-3",
                "role": "operator", "active": true
            }))
            .await;
        assert_eq!(update.status_code(), 200, "{}", update.text());

        let entries = trail(&ctx).await;
        for expected in [
            "Instalação concluída",
            "Troca da própria senha recusada",
            "trocou a própria senha",
            "(senha alterada)",
        ] {
            assert!(
                entries.iter().any(|entry| entry.3.contains(expected)),
                "faltou {expected:?}: {entries:?}"
            );
        }
        let dump = format!("{entries:?}");
        for secret in [
            "Primeira-senha-1",
            "Segunda-senha-2",
            "Terceira-senha-3",
            token.as_str(),
            "Senha-errada-9",
            setup["token"].as_str().unwrap(),
        ] {
            assert!(!dump.contains(secret), "segredo na trilha: {dump}");
        }
    })
    .await;
}

#[tokio::test]
#[serial]
async fn configuracoes_dns_e_topologia_ficam_na_trilha() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session_with_role(&mut request, &ctx, Role::Admin).await;

        // Salvar duas vezes o mesmo valor é uma mudança só.
        for _ in 0..2 {
            let settings = request
                .put("/api/settings")
                .json(&serde_json::json!({
                    "defaultPingIntervalSeconds": 120, "autoDiscoveryEnabled": false
                }))
                .await;
            assert_eq!(settings.status_code(), 200, "{}", settings.text());
        }
        let addresses = request
            .put("/api/server-addresses")
            .json(&serde_json::json!({
                "overrides": { "lan": "192.168.1.10" }, "custom": [],
                "preferredId": null, "domainHttps": false
            }))
            .await;
        assert_eq!(addresses.status_code(), 200, "{}", addresses.text());

        let dns = request
            .post("/api/dns/servers")
            .json(&serde_json::json!({
                "name": "Filtro", "protocol": "doh",
                "address": "https://dns.exemplo.com/conta-secreta"
            }))
            .await;
        assert_eq!(dns.status_code(), 201, "{}", dns.text());
        let dns: serde_json::Value = serde_json::from_str(&dns.text()).unwrap();
        let removed = request
            .delete(&format!("/api/dns/servers/{}", dns["id"]))
            .await;
        assert_eq!(removed.status_code(), 204);

        let mut ends = Vec::new();
        for name in ["Borda", "Torre"] {
            let switch = request
                .post("/api/topology/unmanaged-switch")
                .json(&serde_json::json!({ "name": name, "portCount": 5 }))
                .await;
            assert_eq!(switch.status_code(), 201, "{}", switch.text());
            let switch: serde_json::Value = serde_json::from_str(&switch.text()).unwrap();
            ends.push(switch["id"].as_i64().unwrap());
        }
        let link = request
            .post("/api/topology/links")
            .json(&serde_json::json!({ "sourceDeviceId": ends[0], "targetDeviceId": ends[1] }))
            .await;
        assert_eq!(link.status_code(), 201, "{}", link.text());
        let link: serde_json::Value = serde_json::from_str(&link.text()).unwrap();
        let deleted = request
            .delete(&format!("/api/topology/links/{}", link["id"]))
            .await;
        assert_eq!(deleted.status_code(), 200, "{}", deleted.text());

        let entries = trail(&ctx).await;
        let settings = of(&entries, "system_setting");
        assert_eq!(settings.len(), 2, "{entries:?}");
        let changes = settings[0].4.as_ref().expect("antes e depois");
        assert_eq!(changes["new"]["defaultPingIntervalSeconds"], 120);
        assert_ne!(changes["old"], changes["new"]);

        assert_eq!(of(&entries, "dns_server").len(), 2, "{entries:?}");
        assert!(
            !format!("{entries:?}").contains("conta-secreta"),
            "a URL do DoH vazou na trilha"
        );
        assert_eq!(of(&entries, "device").len(), 2, "{entries:?}");
        let links: Vec<&str> = of(&entries, "topology_link")
            .into_iter()
            .map(|e| e.3.as_str())
            .collect();
        assert_eq!(links.len(), 2, "{links:?}");
        assert!(links[0].contains("Borda") && links[0].contains("Torre"));
        assert!(links[1].ends_with("removida"));
        assert!(entries.iter().all(|entry| entry.2.is_some()));
    })
    .await;
}
