//! Deploy contínuo pela API (ADR 021): o assistente grava tudo ou nada, o
//! segredo entra e não sai, o papel por área decide quem vê e quem muda, o
//! webhook pede aprovação para produção sem repetir a mesma versão, e a
//! aprovação, a recusa e o cancelamento mudam o estado uma vez só.

use backend::app::App;
use loco_rs::{app::AppContext, testing::prelude::*, TestServer};
use netmonitor_core::models::users;
use netmonitor_core::shared::errors::AppError;
use netmonitor_servers::{
    deploys::{
        next_revision,
        oidc::GithubClaims,
        runs::{self, NewRun},
        webhook, RunStatus, RunTrigger,
    },
    dtos::deploys::{DeployInput, DeployWhen, HookInput},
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

fn setup(probe_id: i64, project: &str, requires_approval: bool) -> Value {
    json!({
        "application": {
            "name": "SGCv4",
            "slug": "sgc",
            "repository": "master-sistemas/sgcv4",
            "credentialId": null,
            "composeFiles": ["docker-compose.yml"],
            "imageTagVariable": "IMAGE_TAG",
            "images": [{ "name": "sgc-api", "dockerfile": "apps/api/Dockerfile", "context": "." }],
            "rollout": "sequential"
        },
        "target": {
            "name": "Produção",
            "probeId": probe_id,
            "project": project,
            "reference": "main",
            "requiresApproval": requires_approval,
            "waitTimeoutSecs": 180,
            "autoRollback": true,
            "keepImages": 3,
            "enabled": true
        },
        "env": "APP_KEY=segredo-da-aplicacao\nDB_HOST=postgres\n"
    })
}

fn claims(repository: &str, git_ref: &str, sha: &str) -> GithubClaims {
    serde_json::from_value(json!({
        "repository": repository,
        "ref": git_ref,
        "sha": sha,
        "event_name": "push",
        "actor": "maxuel",
        "exp": chrono::Utc::now().timestamp() + 300,
    }))
    .expect("claims")
}

#[tokio::test]
#[serial]
async fn assistente_grava_tudo_ou_nada_e_o_segredo_nao_sai() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session(&mut request, &ctx, "admin", json!({})).await;
        let (agent, _) = enrolled_agent(&ctx, "debian-prod").await;

        let created = request
            .post("/api/deploys/setup")
            .json(&setup(agent.id, "sgc", true))
            .await;
        assert_eq!(created.status_code(), 201, "{}", created.text());

        let overview = request.get("/api/deploys").await;
        assert_eq!(overview.status_code(), 200, "{}", overview.text());
        assert!(
            !overview.text().contains("segredo-da-aplicacao"),
            "valor do .env na visão geral"
        );
        let overview = body(&overview.text());
        let target = &overview["applications"][0]["targets"][0];
        assert_eq!(target["project"], json!("sgc"));
        assert_eq!(target["env"]["keys"], json!(["APP_KEY", "DB_HOST"]));
        assert_eq!(overview["hookPath"], json!("/api/deploy-hooks/github"));

        // O mesmo projeto no mesmo agente brigaria pelos containers: recusado,
        // e a aplicação nova do segundo assistente não fica pela metade.
        let mut again = setup(agent.id, "sgc", false);
        again["application"]["slug"] = json!("sgc-outro");
        let refused = request.post("/api/deploys/setup").json(&again).await;
        assert_eq!(refused.status_code(), 409, "{}", refused.text());
        let overview = body(&request.get("/api/deploys").await.text());
        assert_eq!(overview["applications"].as_array().map(Vec::len), Some(1));

        // Credencial: o token entra e não volta.
        let credential = request
            .post("/api/deploys/credentials")
            .json(&json!({ "name": "GitHub", "username": "bot", "secret": "ghp_token_secreto" }))
            .await;
        assert_eq!(credential.status_code(), 201, "{}", credential.text());
        assert!(!credential.text().contains("ghp_token_secreto"));
        assert!(!request
            .get("/api/deploys")
            .await
            .text()
            .contains("ghp_token_secreto"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn leitor_da_area_ve_mas_nao_muda_nem_abre_o_env() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let (agent, _) = enrolled_agent(&ctx, "debian-prod").await;
        let (application, target) = netmonitor_servers::deploys::applications::setup(
            &ctx.db,
            &serde_json::from_value(setup(agent.id, "sgc", true)).expect("setup"),
            None,
        )
        .await
        .expect("assistente");
        assert_eq!(application.slug, "sgc");

        session(
            &mut request,
            &ctx,
            "operator",
            json!({ "servers": "operator" }),
        )
        .await;
        assert_eq!(request.get("/api/deploys").await.status_code(), 200);
        let env = request
            .get(&format!("/api/deploys/targets/{}/env", target.id))
            .await;
        assert_eq!(
            env.status_code(),
            403,
            "operador abriu o .env: {}",
            env.text()
        );
        let deploy = request
            .post(&format!("/api/deploys/targets/{}/deploy", target.id))
            .json(&json!({ "when": "now" }))
            .await;
        assert_eq!(deploy.status_code(), 403, "{}", deploy.text());
        // O GitHub é lido com a credencial da central: só o administrador.
        for path in [
            "/api/deploys/github/repositories?connectionId=1".to_string(),
            format!("/api/deploys/applications/{}/github", application.id),
        ] {
            let response = request.get(&path).await;
            assert_eq!(response.status_code(), 403, "{path}: {}", response.text());
        }
        let workflow = request
            .get(&format!(
                "/api/deploys/applications/{}/workflow",
                application.id
            ))
            .await;
        assert_eq!(workflow.status_code(), 200, "{}", workflow.text());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn conectar_github_gera_o_formulario_e_recusa_retorno_forjado() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session(&mut request, &ctx, "admin", json!({})).await;

        let form = request
            .post("/api/deploys/github/manifest")
            .json(&json!({
                "origin": "https://central.exemplo.com/",
                "organization": "master-sistemas",
                "allowWrite": true
            }))
            .await;
        assert_eq!(form.status_code(), 200, "{}", form.text());
        let form = body(&form.text());
        assert!(form["actionUrl"].as_str().expect("action").starts_with(
            "https://github.com/organizations/master-sistemas/settings/apps/new?state="
        ));
        let manifest: Value =
            serde_json::from_str(form["manifest"].as_str().expect("manifest")).expect("json");
        assert_eq!(
            manifest["redirect_url"],
            "https://central.exemplo.com/deploys/github"
        );
        assert_eq!(manifest["default_permissions"]["workflows"], "write");
        // O aviso de push compila no servidor (ADR 023).
        assert_eq!(manifest["hook_attributes"]["active"], true);
        assert_eq!(
            manifest["hook_attributes"]["url"],
            "https://central.exemplo.com/api/deploy-hooks/github-app"
        );
        assert_eq!(manifest["default_events"][0], "push");

        let invalid = request
            .post("/api/deploys/github/manifest")
            .json(&json!({ "origin": "javascript:alert(1)" }))
            .await;
        assert!(
            invalid.status_code().is_client_error(),
            "{}",
            invalid.text()
        );

        // Um `state` que esta central não emitiu nem chega ao GitHub.
        let forged = request
            .post("/api/deploys/github/connections")
            .json(&json!({ "code": "abc123", "state": "forjado" }))
            .await;
        assert!(forged.status_code().is_client_error(), "{}", forged.text());
        assert!(forged.text().contains("não foi pedido por esta central"));

        let without_source = request.get("/api/deploys/github/repositories").await;
        assert!(without_source.status_code().is_client_error());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn aplicacao_ligada_a_conexao_mostra_a_conta_e_segura_a_remocao() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session(&mut request, &ctx, "admin", json!({})).await;
        let (agent, _) = enrolled_agent(&ctx, "debian-prod").await;
        let connection = netmonitor_core::models::deploy_github_connections::ActiveModel {
            account_login: Set("maxupunk".into()),
            account_type: Set("User".into()),
            app_id: Set(4242),
            app_slug: Set("netmonitor-abc123".into()),
            client_id: Set("Iv1.abc".into()),
            private_key_encrypted: Set("chave-privada-cifrada-do-app".into()),
            installation_id: Set(Some(77)),
            can_write: Set(true),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .expect("conexão");

        let missing = request
            .post("/api/deploys/applications")
            .json(&json!({
                "name": "SGCv4",
                "slug": "sgc",
                "repository": "maxupunk/SGCv4",
                "credentialId": null,
                "githubConnectionId": 999,
                "composeFiles": ["docker-compose.yml"],
                "imageTagVariable": "IMAGE_TAG",
                "rollout": "sequential"
            }))
            .await;
        assert_eq!(missing.status_code(), 404, "{}", missing.text());

        let mut input = setup(agent.id, "sgc", true);
        input["application"]["githubConnectionId"] = json!(connection.id);
        let created = request.post("/api/deploys/setup").json(&input).await;
        assert_eq!(created.status_code(), 201, "{}", created.text());
        let application_id = body(&created.text())["applicationId"].as_i64().expect("id");

        let overview = body(&request.get("/api/deploys").await.text());
        assert_eq!(overview["githubConnections"][0]["account"], "maxupunk");
        assert_eq!(overview["githubConnections"][0]["installed"], true);
        assert_eq!(
            overview["githubConnections"][0]["installUrl"],
            "https://github.com/apps/netmonitor-abc123/installations/new"
        );
        assert_eq!(overview["applications"][0]["githubAccount"], "maxupunk");
        assert!(
            !overview
                .to_string()
                .contains("chave-privada-cifrada-do-app"),
            "a chave saiu"
        );

        let path = format!("/api/deploys/github/connections/{}", connection.id);
        assert_eq!(request.delete(&path).await.status_code(), 409);
        assert_eq!(
            request
                .delete(&format!("/api/deploys/applications/{application_id}"))
                .await
                .status_code(),
            204
        );
        assert_eq!(request.delete(&path).await.status_code(), 204);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn webhook_sem_token_do_github_e_recusado() {
    request_with_config::<App, _, _>(RequestConfig::default(), |request, _ctx| async move {
        let without = request
            .post("/api/deploy-hooks/github")
            .json(&json!({}))
            .await;
        assert_eq!(without.status_code(), 401, "{}", without.text());
        let forged = request
            .post("/api/deploy-hooks/github")
            .add_header("Authorization", "Bearer nao.e.um.jwt")
            .json(&json!({}))
            .await;
        assert_eq!(forged.status_code(), 401, "{}", forged.text());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn push_na_main_pede_aprovacao_uma_vez_e_a_aprovacao_entra_na_fila() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session(&mut request, &ctx, "admin", json!({})).await;
        let (agent, _) = enrolled_agent(&ctx, "debian-prod").await;
        let created = request
            .post("/api/deploys/setup")
            .json(&setup(agent.id, "sgc", true))
            .await;
        assert_eq!(created.status_code(), 201, "{}", created.text());

        let sha = "a".repeat(40);
        let push = claims("Master-Sistemas/SGCv4", "refs/heads/main", &sha);
        let input = HookInput {
            commit_message: Some("feat: NF-e".into()),
            image_tag: None,
        };
        let first = webhook::handle(&ctx, &push, &input).await.expect("webhook");
        assert_eq!(first.runs.len(), 1, "{}", first.message);
        assert_eq!(first.runs[0].status, RunStatus::AwaitingApproval);
        let run_id = first.runs[0].id;

        // Reexecutar o workflow da mesma versão não cria outro deploy.
        let again = webhook::handle(&ctx, &push, &input).await.expect("webhook");
        assert!(again.runs.is_empty(), "{}", again.message);
        // Branch que nenhum alvo acompanha: nada a fazer.
        let other = claims(
            "master-sistemas/sgcv4",
            "refs/heads/develop",
            &"b".repeat(40),
        );
        assert!(webhook::handle(&ctx, &other, &input)
            .await
            .expect("webhook")
            .runs
            .is_empty());
        // Repositório que ninguém cadastrou.
        let unknown = claims("outro/repo", "refs/heads/main", &sha);
        assert!(webhook::handle(&ctx, &unknown, &input).await.is_err());

        let changes = request.get(&format!("/api/deploys/runs/{run_id}")).await;
        assert_eq!(body(&changes.text())["commitMessage"], json!("feat: NF-e"));

        let approved = request
            .post(&format!("/api/deploys/runs/{run_id}/approve"))
            .json(&json!({ "when": "now" }))
            .await;
        assert_eq!(approved.status_code(), 200, "{}", approved.text());
        assert_eq!(body(&approved.text())["status"], json!("queued"));

        // Aprovar de novo não aprova duas vezes.
        let twice = request
            .post(&format!("/api/deploys/runs/{run_id}/approve"))
            .json(&json!({ "when": "now" }))
            .await;
        assert_eq!(twice.status_code(), 409, "{}", twice.text());

        // Na fila ainda dá para cancelar.
        let cancelled = request
            .post(&format!("/api/deploys/runs/{run_id}/cancel"))
            .json(&json!({}))
            .await;
        assert_eq!(cancelled.status_code(), 200, "{}", cancelled.text());
        assert_eq!(body(&cancelled.text())["status"], json!("cancelled"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn versao_nova_substitui_a_pendente_e_a_recusa_fica_no_historico() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session(&mut request, &ctx, "admin", json!({})).await;
        let (agent, _) = enrolled_agent(&ctx, "debian-prod").await;
        let created = request
            .post("/api/deploys/setup")
            .json(&setup(agent.id, "sgc", true))
            .await;
        let target_id = body(&created.text())["targetId"].as_i64().expect("alvo");
        let input = HookInput::default();

        let old = webhook::handle(
            &ctx,
            &claims("master-sistemas/sgcv4", "refs/heads/main", &"a".repeat(40)),
            &input,
        )
        .await
        .expect("primeiro push");
        let new = webhook::handle(
            &ctx,
            &claims("master-sistemas/sgcv4", "refs/heads/main", &"b".repeat(40)),
            &input,
        )
        .await
        .expect("segundo push");

        let history = body(
            &request
                .get(&format!("/api/deploys/targets/{target_id}/runs"))
                .await
                .text(),
        );
        let status_of = |id: i64| {
            history
                .as_array()
                .and_then(|runs| runs.iter().find(|run| run["id"] == json!(id)))
                .map(|run| run["status"].clone())
        };
        assert_eq!(status_of(old.runs[0].id), Some(json!("superseded")));
        assert_eq!(status_of(new.runs[0].id), Some(json!("awaiting_approval")));

        let rejected = request
            .post(&format!("/api/deploys/runs/{}/reject", new.runs[0].id))
            .json(&json!({ "reason": "falta testar a NF-e" }))
            .await;
        assert_eq!(rejected.status_code(), 200, "{}", rejected.text());
        let rejected = body(&rejected.text());
        assert_eq!(rejected["status"], json!("rejected"));
        assert!(rejected["error"]
            .as_str()
            .is_some_and(|reason| reason.contains("falta testar a NF-e")));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn env_guarda_versoes_e_mostra_so_os_nomes_que_mudam() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session(&mut request, &ctx, "admin", json!({})).await;
        let (agent, _) = enrolled_agent(&ctx, "debian-prod").await;
        let created = request
            .post("/api/deploys/setup")
            .json(&setup(agent.id, "sgc", false))
            .await;
        let target_id = body(&created.text())["targetId"].as_i64().expect("alvo");

        let next = "APP_KEY=outro-segredo\nNOVA=1\n";
        let preview = request
            .post(&format!("/api/deploys/targets/{target_id}/env/preview"))
            .json(&json!({ "content": next }))
            .await;
        assert_eq!(preview.status_code(), 200, "{}", preview.text());
        assert!(!preview.text().contains("outro-segredo"));
        let preview = body(&preview.text());
        assert_eq!(preview["added"], json!(["NOVA"]));
        assert_eq!(preview["changed"], json!(["APP_KEY"]));
        assert_eq!(preview["removed"], json!(["DB_HOST"]));

        let invalid = request
            .post(&format!("/api/deploys/targets/{target_id}/env/preview"))
            .json(&json!({ "content": "isto não é env" }))
            .await;
        assert_eq!(invalid.status_code(), 422, "{}", invalid.text());

        let saved = request
            .put(&format!("/api/deploys/targets/{target_id}/env"))
            .json(&json!({ "content": next, "redeploy": false }))
            .await;
        assert_eq!(saved.status_code(), 200, "{}", saved.text());

        let versions = body(
            &request
                .get(&format!("/api/deploys/targets/{target_id}/env/versions"))
                .await
                .text(),
        );
        assert_eq!(versions.as_array().map(Vec::len), Some(2));
        assert_eq!(versions[0]["current"], json!(true));
        let current = body(
            &request
                .get(&format!("/api/deploys/targets/{target_id}/env"))
                .await
                .text(),
        );
        assert_eq!(current["content"], json!(next));

        // Sem versão no ar e sem acesso ao GitHub não há o que publicar — e
        // a resposta diz o que fazer, sem perguntar nada ao GitHub.
        let deploy = request
            .post(&format!("/api/deploys/targets/{target_id}/deploy"))
            .json(&json!({ "when": "now" }))
            .await;
        assert_eq!(deploy.status_code(), 422, "{}", deploy.text());
        assert!(
            deploy.text().contains("não tem acesso ao GitHub")
                && deploy.text().contains("informe o commit a publicar"),
            "{}",
            deploy.text()
        );
        // O diálogo lê o mesmo motivo, sem erro.
        let commits = request
            .get(&format!("/api/deploys/targets/{target_id}/github/commits"))
            .await;
        assert_eq!(commits.status_code(), 200, "{}", commits.text());
        let commits = body(&commits.text());
        assert_eq!(commits["branch"], json!("main"));
        assert_eq!(commits["commits"], json!([]));
        assert!(commits["unavailableReason"]
            .as_str()
            .is_some_and(|reason| reason.contains("não tem acesso ao GitHub")));
    })
    .await;
}

/// O dublê do GitHub para quando ele não pode ser consultado.
#[tokio::test]
#[serial]
async fn env_corrigido_alcanca_o_pendente_e_o_que_roda_segura_a_remocao() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session(&mut request, &ctx, "admin", json!({})).await;
        let (agent, _) = enrolled_agent(&ctx, "debian-prod").await;
        let created = request
            .post("/api/deploys/setup")
            .json(&setup(agent.id, "sgc", true))
            .await;
        let created = body(&created.text());
        let target_id = created["targetId"].as_i64().expect("alvo");
        let pushed = webhook::handle(
            &ctx,
            &claims("master-sistemas/sgcv4", "refs/heads/main", &"a".repeat(40)),
            &HookInput::default(),
        )
        .await
        .expect("push");
        let run_id = pushed.runs[0].id;

        let saved = request
            .put(&format!("/api/deploys/targets/{target_id}/env"))
            .json(&json!({ "content": "APP_KEY=corrigida\n", "redeploy": false }))
            .await;
        assert_eq!(saved.status_code(), 200, "{}", saved.text());
        let version = body(&saved.text())["version"]["id"].clone();
        let run = body(
            &request
                .get(&format!("/api/deploys/runs/{run_id}"))
                .await
                .text(),
        );
        assert_eq!(run["envVersionId"], version);
        assert_eq!(run["status"], json!("awaiting_approval"));

        let row = runs::find(&ctx.db, run_id).await.expect("deploy");
        let application_id = row.application_id;
        let mut active = row.into_active_model();
        active.status = Set(RunStatus::Running.as_str().to_owned());
        let row = active.update(&ctx.db).await.expect("rodando");
        for path in [
            format!("/api/deploys/targets/{target_id}"),
            format!("/api/deploys/applications/{application_id}"),
        ] {
            let refused = request.delete(&path).await;
            assert_eq!(refused.status_code(), 409, "{path}: {}", refused.text());
        }

        let mut active = row.into_active_model();
        active.status = Set(RunStatus::Queued.as_str().to_owned());
        active.update(&ctx.db).await.expect("na fila");
        let removed = request
            .delete(&format!("/api/deploys/targets/{target_id}"))
            .await;
        assert_eq!(removed.status_code(), 204, "{}", removed.text());
        assert!(runs::find(&ctx.db, run_id).await.is_err());
    })
    .await;
}

async fn never_asked(branch: String) -> Result<(String, Option<String>), AppError> {
    panic!("perguntou ao GitHub o último commit de {branch} sem precisar")
}

/// O "Publicar" com o commit vazio: alvo nunca publicado leva o commit mais
/// novo da branch (o GitHub é um dublê); alvo com versão no ar a reaplica; o
/// GitHub que não responde, alvo de tag e aplicação sem acesso viram texto
/// que diz o que fazer.
#[tokio::test]
#[serial]
async fn publicar_sem_commit_usa_o_mais_novo_da_branch_ou_reaplica_o_do_ar() {
    request_with_config::<App, _, _>(RequestConfig::default(), |_request, ctx| async move {
        let (agent, _) = enrolled_agent(&ctx, "debian-prod").await;
        let (application, target) = netmonitor_servers::deploys::applications::setup(
            &ctx.db,
            &serde_json::from_value(setup(agent.id, "sgc", false)).expect("setup"),
            None,
        )
        .await
        .expect("assistente");
        // Com acesso ao GitHub (o token só precisa existir: quem responde é o
        // dublê).
        let mut connected = application.clone();
        connected.credential_id = Some(1);
        let empty = DeployInput {
            commit_sha: Some("  ".into()),
            image_tag: None,
            when: DeployWhen::Now,
        };
        let head = "C".repeat(40);

        let asked = std::sync::Mutex::new(Vec::<String>::new());
        let revision = next_revision::resolve(&ctx.db, &connected, &target, &empty, |branch| {
            asked.lock().expect("trava").push(branch);
            let head = head.clone();
            async move { Ok((head, Some("feat: login".to_string()))) }
        })
        .await
        .expect("o mais novo da main");
        assert_eq!(asked.lock().expect("trava").as_slice(), ["main"]);
        assert_eq!(revision.commit_sha, "c".repeat(40));
        assert_eq!(revision.image_tag, "c".repeat(40));
        assert_eq!(revision.reference.as_deref(), Some("main"));
        assert_eq!(revision.commit_message.as_deref(), Some("feat: login"));

        // O GitHub que não responde: o motivo e o que fazer.
        let failed = next_revision::resolve(&ctx.db, &connected, &target, &empty, |_| async {
            Err::<(String, Option<String>), _>(AppError::business_rule("O GitHub negou o acesso"))
        })
        .await
        .expect_err("sem o mais novo");
        let text = failed.to_string();
        assert!(text.contains("último commit de main"), "{text}");
        assert!(text.contains("O GitHub negou o acesso"), "{text}");
        assert!(text.contains("informe o commit a publicar"), "{text}");

        // Sem acesso ao GitHub, nem pergunta.
        let refused = next_revision::resolve(&ctx.db, &application, &target, &empty, never_asked)
            .await
            .expect_err("sem acesso");
        assert!(refused.to_string().contains("não tem acesso ao GitHub"));

        // Alvo de tag não tem "mais novo" seguro.
        let mut tagged = target.clone();
        tagged.reference = "v*".into();
        let tag = next_revision::resolve(&ctx.db, &connected, &tagged, &empty, never_asked)
            .await
            .expect_err("tag");
        assert!(tag.to_string().contains("acompanha tags (v*)"), "{tag}");

        // Com versão no ar, o vazio a reaplica — o GitHub nem é consultado.
        let live = runs::insert(
            &ctx.db,
            NewRun {
                application_id: application.id,
                target_id: target.id,
                trigger: RunTrigger::Manual,
                triggered_by: None,
                reference: Some("main".into()),
                commit_sha: "a".repeat(40),
                commit_message: Some("feat: NF-e".into()),
                image_tag: "v4.2.0".into(),
                build_id: None,
                env_version_id: None,
                status: RunStatus::Succeeded,
                rollback_of_run_id: None,
                after_run_id: None,
                approved_by: None,
                scheduled_for: None,
            },
        )
        .await
        .expect("versão no ar");
        let again = next_revision::resolve(&ctx.db, &connected, &target, &empty, never_asked)
            .await
            .expect("reaplica");
        assert_eq!(again.commit_sha, live.commit_sha);
        assert_eq!(again.image_tag, "v4.2.0");

        // Commit informado continua valendo, e herda a tag do deploy anterior.
        let chosen = DeployInput {
            commit_sha: Some("A".repeat(40)),
            image_tag: None,
            when: DeployWhen::Now,
        };
        let picked = next_revision::resolve(&ctx.db, &connected, &target, &chosen, never_asked)
            .await
            .expect("commit");
        assert_eq!(picked.commit_sha, "a".repeat(40));
        assert_eq!(picked.image_tag, "v4.2.0");
    })
    .await;
}

/// O guia do primeiro deploy (tela e IA): do zero aponta o GitHub; com a
/// aplicação e o alvo cadastrados, as etapas andam — e `get_deploy_guide`
/// devolve o mesmo estado que a tela mostra.
#[tokio::test]
#[serial]
async fn guia_do_deploy_anda_com_o_cadastro_e_a_ia_le_o_mesmo() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session(&mut request, &ctx, "admin", json!({})).await;

        let zero = body(&request.get("/api/deploys").await.text());
        let steps = &zero["guide"]["steps"];
        assert_eq!(steps[0]["key"], json!("github"));
        assert_eq!(steps[0]["status"], json!("current"));
        assert_eq!(steps[0]["action"]["kind"], json!("connect_github"));
        assert_eq!(zero["guide"]["done"], json!(false));

        let (agent, _) = enrolled_agent(&ctx, "debian-prod").await;
        let created = request
            .post("/api/deploys/setup")
            .json(&setup(agent.id, "sgc", false))
            .await;
        assert_eq!(created.status_code(), 201, "{}", created.text());

        let after = body(&request.get("/api/deploys").await.text());
        let status = |key: &str| {
            after["guide"]["steps"]
                .as_array()
                .unwrap()
                .iter()
                .find(|step| step["key"] == json!(key))
                .map(|step| step["status"].clone())
                .unwrap()
        };
        assert_eq!(status("application"), json!("done"));
        assert_eq!(status("target"), json!("done"));
        assert_eq!(status("env"), json!("done"), "o assistente gravou o .env");

        let registry = netmonitor_assistant::harness::tools::ToolRegistry::new(
            netmonitor_core::ai::tools::ToolPolicy::passive(),
        );
        let output = registry
            .execute(&ctx, "get_deploy_guide", "{}")
            .await
            .expect("get_deploy_guide")
            .data;
        assert_eq!(output["done"], after["guide"]["done"]);
        let ai_steps = output["steps"].as_array().expect("etapas");
        assert_eq!(ai_steps.len(), 6);
        for (ai, screen) in ai_steps
            .iter()
            .zip(after["guide"]["steps"].as_array().unwrap())
        {
            assert_eq!(ai["step"], screen["key"]);
            assert_eq!(ai["status"], screen["status"]);
            assert_eq!(ai["now"], screen["detail"]);
            assert!(ai["how"].as_str().is_some_and(|how| !how.is_empty()));
        }
    })
    .await;
}
