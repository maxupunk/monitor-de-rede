//! Runners do GitHub pela API (ADR 029): quem tem a área vê, só o
//! administrador muda; o app sem `administration: write` não cria pool; a
//! edição, a parada e a remoção gravam a intenção que o supervisor aplica; a
//! conexão com pool não sai.

use backend::app::App;
use loco_rs::{app::AppContext, testing::prelude::*, TestServer};
use netmonitor_core::models::{ci_runner_pools, ci_runners, deploy_github_connections, users};
use netmonitor_servers::{
    ci_runners::pools::{self, Draft, PublicAck},
    dtos::ci_runners::RunnerPoolInput,
};
use sea_orm::{ActiveModelTrait, IntoActiveModel, Set};
use serde_json::{json, Value};
use serial_test::serial;

use super::{agent_harness::enrolled_agent, prepare_data};

async fn session(
    request: &mut TestServer,
    ctx: &AppContext,
    role: &str,
    area_roles: Value,
) -> users::Model {
    let session = prepare_data::init_operator(ctx).await;
    let mut active = session.user.into_active_model();
    active.role = Set(role.to_owned());
    active.area_roles = Set(Some(area_roles));
    let user = active.update(&ctx.db).await.expect("papel");
    let (header, value) = prepare_data::auth_header(&session.token);
    request.add_header(header, value);
    user
}

fn body(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or(Value::Null)
}

async fn connection(
    ctx: &AppContext,
    can_manage_runners: bool,
) -> deploy_github_connections::Model {
    deploy_github_connections::ActiveModel {
        account_login: Set("maxupunk".into()),
        account_type: Set("User".into()),
        app_id: Set(4242),
        app_slug: Set("netmonitor-abc123".into()),
        client_id: Set("Iv1.abc".into()),
        private_key_encrypted: Set("chave-privada-cifrada-do-app".into()),
        installation_id: Set(Some(77)),
        can_write: Set(false),
        can_manage_runners: Set(can_manage_runners),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .expect("conexão")
}

fn pool_input(agent_id: i64, connection_id: i64) -> Value {
    json!({
        "name": "monitor-de-rede-central",
        "agentId": agent_id,
        "connectionId": connection_id,
        "scope": "repository",
        "repository": "maxupunk/monitor-de-rede",
        "labels": ["linux-x64"],
        "desiredRunners": 1,
        "cpus": 2.0,
        "memory": "4g",
        "toolCache": false,
        "acknowledgePublic": true
    })
}

async fn runner(ctx: &AppContext, pool_id: i64, name: &str, status: &str) -> ci_runners::Model {
    ci_runners::ActiveModel {
        pool_id: Set(pool_id),
        name: Set(name.into()),
        status: Set(status.into()),
        stop_requested: Set(false),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .expect("runner")
}

#[tokio::test]
#[serial]
async fn app_sem_administration_nao_cria_pool() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session(&mut request, &ctx, "admin", json!({})).await;
        let (agent, _) = enrolled_agent(&ctx, "debian-ci").await;
        let row = connection(&ctx, false).await;

        let created = request
            .post("/api/deploys/runners/github/pools")
            .json(&pool_input(agent.id, row.id))
            .await;
        assert_eq!(created.status_code(), 422, "{}", created.text());
        assert!(
            created.text().contains("Administration"),
            "{}",
            created.text()
        );

        let mut invalid = pool_input(agent.id, row.id);
        invalid["labels"] = json!(["com espaço"]);
        let refused = request
            .post("/api/deploys/runners/github/pools")
            .json(&invalid)
            .await;
        assert_eq!(refused.status_code(), 422, "{}", refused.text());

        // A conferência não fala com o GitHub sem a permissão e explica o
        // que falta, com as ações para resolver.
        let readiness = request
            .post("/api/deploys/runners/github/readiness")
            .json(&pool_input(agent.id, row.id))
            .await;
        assert_eq!(readiness.status_code(), 200, "{}", readiness.text());
        let readiness = body(&readiness.text());
        assert_eq!(readiness["canCreate"], false);
        let checks = readiness["checks"].as_array().expect("conferências");
        let agent_online = checks
            .iter()
            .find(|item| item["key"] == "agent_online")
            .expect("agente");
        assert_eq!(agent_online["status"], "error");
        let permission = checks
            .iter()
            .find(|item| item["key"] == "connection_permission")
            .expect("permissão");
        assert_eq!(permission["status"], "error");
        assert_eq!(permission["action"]["kind"], "open_url");
        assert_eq!(
            permission["action"]["value"],
            "https://github.com/settings/apps/netmonitor-abc123/permissions"
        );

        let overview = body(&request.get("/api/deploys").await.text());
        assert_eq!(overview["githubConnections"][0]["canManageRunners"], false);
        assert_eq!(
            overview["githubConnections"][0]["permissionsUrl"],
            "https://github.com/settings/apps/netmonitor-abc123/permissions"
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn pool_mostra_runners_vivos_e_grava_a_intencao() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session(&mut request, &ctx, "admin", json!({})).await;
        let (agent, _) = enrolled_agent(&ctx, "debian-ci").await;
        let row = connection(&ctx, true).await;
        let input: RunnerPoolInput =
            serde_json::from_value(pool_input(agent.id, row.id)).expect("entrada");
        let draft = Draft::validate(&input).expect("rascunho");
        let ack = PublicAck {
            by: "Max".into(),
            at: chrono::Utc::now(),
        };
        let pool = pools::create(&ctx.db, &draft, true, Some(&ack), Some("Max"))
            .await
            .expect("pool");
        let idle = runner(&ctx, pool.id, "netmonitor-central-1-aaaaaa", "idle").await;
        let finished = runner(&ctx, pool.id, "netmonitor-central-1-bbbbbb", "finished").await;

        let list = request.get("/api/deploys/runners").await;
        assert_eq!(list.status_code(), 200, "{}", list.text());
        let view = body(&list.text())["pools"][0].clone();
        assert_eq!(view["name"], "monitor-de-rede-central");
        assert_eq!(view["agentId"], agent.id);
        assert_eq!(view["agentName"], "debian-ci");
        assert_eq!(view["agentOnline"], false);
        assert_eq!(
            view["labels"],
            json!(["self-hosted", "netmonitor", "linux-x64"])
        );
        assert_eq!(view["runsOn"], "[self-hosted, netmonitor, linux-x64]");
        assert_eq!(
            view["workflowSnippet"],
            "runs-on: [self-hosted, netmonitor]"
        );
        assert_eq!(view["cpus"], 2.0);
        assert_eq!(view["memory"], "4g");
        assert_eq!(view["publicRepository"], true);
        assert_eq!(view["publicAcknowledgedBy"], "Max");
        assert_eq!(view["status"], "starting");
        assert_eq!(
            view["counts"],
            json!({ "starting": 0, "idle": 1, "busy": 0 })
        );
        assert_eq!(view["runners"].as_array().map(Vec::len), Some(1));
        assert_eq!(view["runners"][0]["id"], idle.id);

        let history = request
            .get(&format!(
                "/api/deploys/runners/{}/history?page=1&perPage=1",
                pool.id
            ))
            .await;
        assert_eq!(history.status_code(), 200, "{}", history.text());
        let history = body(&history.text());
        assert_eq!(history["total"], 2);
        assert_eq!(history["items"][0]["id"], finished.id, "mais novo primeiro");

        let patched = request
            .patch(&format!("/api/deploys/runners/github/pools/{}", pool.id))
            .json(
                &json!({ "desiredRunners": 2, "enabled": false, "labels": ["linux-x64", "rust"] }),
            )
            .await;
        assert_eq!(patched.status_code(), 200, "{}", patched.text());
        let patched = body(&patched.text());
        assert_eq!(patched["desiredRunners"], 2);
        assert_eq!(patched["enabled"], false);
        assert_eq!(patched["status"], "disabled");
        assert_eq!(
            patched["runsOn"],
            "[self-hosted, netmonitor, linux-x64, rust]"
        );

        let too_many = request
            .patch(&format!("/api/deploys/runners/github/pools/{}", pool.id))
            .json(&json!({ "desiredRunners": 11 }))
            .await;
        assert_eq!(too_many.status_code(), 422, "{}", too_many.text());

        let stop = request
            .post(&format!(
                "/api/deploys/runners/github/pools/{}/runners/{}/stop",
                pool.id, idle.id
            ))
            .await;
        assert_eq!(stop.status_code(), 202, "{}", stop.text());
        let ended = request
            .post(&format!(
                "/api/deploys/runners/github/pools/{}/runners/{}/stop",
                pool.id, finished.id
            ))
            .await;
        assert_eq!(ended.status_code(), 409, "{}", ended.text());

        let in_use = request
            .delete(&format!("/api/deploys/github/connections/{}", row.id))
            .await;
        assert_eq!(in_use.status_code(), 409, "{}", in_use.text());

        let removed = request
            .delete(&format!("/api/deploys/runners/github/pools/{}", pool.id))
            .await;
        assert_eq!(removed.status_code(), 202, "{}", removed.text());
        let after = body(&request.get("/api/deploys/runners").await.text());
        assert_eq!(after["pools"][0]["status"], "removing");
        let locked = request
            .patch(&format!("/api/deploys/runners/github/pools/{}", pool.id))
            .json(&json!({ "desiredRunners": 1 }))
            .await;
        assert_eq!(locked.status_code(), 409, "{}", locked.text());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn operador_ve_os_pools_mas_nao_muda() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let (agent, _) = enrolled_agent(&ctx, "debian-ci").await;
        let row = connection(&ctx, true).await;
        session(
            &mut request,
            &ctx,
            "operator",
            json!({ "servers": "operator" }),
        )
        .await;

        let list = request.get("/api/deploys/runners").await;
        assert_eq!(list.status_code(), 200, "{}", list.text());
        assert_eq!(body(&list.text())["pools"], json!([]));

        let created = request
            .post("/api/deploys/runners/github/pools")
            .json(&pool_input(agent.id, row.id))
            .await;
        assert_eq!(created.status_code(), 403, "{}", created.text());
        let readiness = request
            .post("/api/deploys/runners/github/readiness")
            .json(&pool_input(agent.id, row.id))
            .await;
        assert_eq!(readiness.status_code(), 403, "{}", readiness.text());
        let fork = request
            .post("/api/deploys/runners/github/fork-approval")
            .json(&json!({ "connectionId": row.id, "repository": "maxupunk/monitor-de-rede" }))
            .await;
        assert_eq!(fork.status_code(), 403, "{}", fork.text());
        let host_put = request
            .put(&format!("/api/deploys/runners/github/hosts/{}", agent.id))
            .json(&json!({ "maxRunners": 4 }))
            .await;
        assert_eq!(host_put.status_code(), 403, "{}", host_put.text());

        // Diagnóstico somente leitura segue a mesma permissão de leitura de GET /api/deploys/runners.
        let diag_missing = request
            .get("/api/deploys/runners/pools/9999/diagnostics")
            .await;
        assert_eq!(diag_missing.status_code(), 404, "{}", diag_missing.text());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn diagnostico_somente_leitura_retorna_formato_esperado_e_404_para_pool_inexistente() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session(
            &mut request,
            &ctx,
            "operator",
            json!({ "servers": "operator" }),
        )
        .await;
        let (agent, _) = enrolled_agent(&ctx, "debian-ci").await;
        let row = connection(&ctx, true).await;
        let input: RunnerPoolInput =
            serde_json::from_value(pool_input(agent.id, row.id)).expect("entrada");
        let draft = Draft::validate(&input).expect("rascunho");
        let pool = pools::create(&ctx.db, &draft, false, None, Some("Max"))
            .await
            .expect("pool");

        let response = request
            .get(&format!(
                "/api/deploys/runners/pools/{}/diagnostics",
                pool.id
            ))
            .await;
        assert_eq!(response.status_code(), 200, "{}", response.text());
        let payload = body(&response.text());
        assert_eq!(payload["repository"], "maxupunk/monitor-de-rede");
        assert_eq!(payload["poolName"], "monitor-de-rede-central");
        assert_eq!(
            payload["poolLabels"],
            json!(["self-hosted", "netmonitor", "linux-x64"])
        );
        assert_eq!(
            payload["recommendedRunsOn"],
            "runs-on: [self-hosted, netmonitor]"
        );
        assert_eq!(payload["diagnosisSeverity"], "warning");
        assert!(payload["diagnosisTitle"].is_string());
        assert!(payload["diagnosisDetail"].is_string());
        assert!(payload["workflowsError"].is_string());
        assert!(payload["runsError"].is_string());
        assert_eq!(payload["recentRuns"], json!([]));
        assert_eq!(payload["workflows"], json!([]));

        let missing = request
            .get("/api/deploys/runners/pools/9999/diagnostics")
            .await;
        assert_eq!(missing.status_code(), 404, "{}", missing.text());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn limites_por_servidor_sao_editados_pelo_admin_e_validam_pools() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session(&mut request, &ctx, "admin", json!({})).await;
        let (agent, _) = enrolled_agent(&ctx, "debian-ci").await;
        let row = connection(&ctx, true).await;

        // Padrão antes de configurar: maxRunners = 2, sem tetos de CPU/memória.
        let initial = body(&request.get("/api/deploys/runners").await.text());
        let hosts = initial["hosts"].as_array().expect("hosts");
        let host = hosts
            .iter()
            .find(|item| item["agentId"] == agent.id)
            .expect("host padrão");
        assert_eq!(host["maxRunners"], 2);
        assert!(host["cpus"].is_null());
        assert!(host["memory"].is_null());

        // Entradas inválidas são recusadas com 422.
        let too_high = request
            .put(&format!("/api/deploys/runners/github/hosts/{}", agent.id))
            .json(&json!({ "maxRunners": 33 }))
            .await;
        assert_eq!(too_high.status_code(), 422, "{}", too_high.text());

        let bad_memory = request
            .put(&format!("/api/deploys/runners/github/hosts/{}", agent.id))
            .json(&json!({ "maxRunners": 4, "memory": "quatro" }))
            .await;
        assert_eq!(bad_memory.status_code(), 422, "{}", bad_memory.text());

        // Admin grava novos limites (inclusive acima do antigo teto de 10).
        let updated = request
            .put(&format!("/api/deploys/runners/github/hosts/{}", agent.id))
            .json(&json!({ "maxRunners": 12, "cpus": 2.5, "memory": "6G" }))
            .await;
        assert_eq!(updated.status_code(), 200, "{}", updated.text());
        let updated = body(&updated.text());
        assert_eq!(updated["agentId"], agent.id);
        assert_eq!(updated["maxRunners"], 12);
        assert_eq!(updated["cpus"], 2.5);
        assert_eq!(updated["memory"], "6g");
        assert!(updated["updatedBy"].is_string());

        // GET /api/deploys/runners devolve o valor persistido.
        let listed = body(&request.get("/api/deploys/runners").await.text());
        let listed_host = listed["hosts"]
            .as_array()
            .expect("hosts")
            .iter()
            .find(|item| item["agentId"] == agent.id)
            .expect("host salvo");
        assert_eq!(listed_host["maxRunners"], 12);
        assert_eq!(listed_host["cpus"], 2.5);
        assert_eq!(listed_host["memory"], "6g");

        // Pool criado respeita o teto do servidor (12 aceito, 13 recusado).
        let input: RunnerPoolInput =
            serde_json::from_value(pool_input(agent.id, row.id)).expect("entrada");
        let draft = Draft::validate(&input).expect("rascunho");
        let pool = pools::create(&ctx.db, &draft, false, None, Some("Max"))
            .await
            .expect("pool");

        let ok_scale = request
            .patch(&format!("/api/deploys/runners/github/pools/{}", pool.id))
            .json(&json!({ "desiredRunners": 12 }))
            .await;
        assert_eq!(ok_scale.status_code(), 200, "{}", ok_scale.text());

        let over_limit = request
            .patch(&format!("/api/deploys/runners/github/pools/{}", pool.id))
            .json(&json!({ "desiredRunners": 13 }))
            .await;
        assert_eq!(over_limit.status_code(), 422, "{}", over_limit.text());
        assert!(
            over_limit.text().contains("Limites por servidor"),
            "{}",
            over_limit.text()
        );

        let over_cpu = request
            .patch(&format!("/api/deploys/runners/github/pools/{}", pool.id))
            .json(&json!({ "cpus": 4.0 }))
            .await;
        assert_eq!(over_cpu.status_code(), 422, "{}", over_cpu.text());

        // Pool em erro com falhas acumuladas volta para starting ao receber enabled=true.
        let mut failing: ci_runner_pools::ActiveModel = pool.clone().into();
        failing.status = Set("error".into());
        failing.failures = Set(5);
        failing.last_error = Set(Some(
            "Este host já roda 2 runner(s), o teto de AGENT_RUNNER_MAX".into(),
        ));
        failing.update(&ctx.db).await.expect("forçar erro");

        let resumed = request
            .patch(&format!("/api/deploys/runners/github/pools/{}", pool.id))
            .json(&json!({ "enabled": true }))
            .await;
        assert_eq!(resumed.status_code(), 200, "{}", resumed.text());
        let resumed = body(&resumed.text());
        assert_eq!(resumed["status"], "starting");
        assert_eq!(resumed["enabled"], true);
        assert!(resumed["lastError"].is_null());
    })
    .await;
}
