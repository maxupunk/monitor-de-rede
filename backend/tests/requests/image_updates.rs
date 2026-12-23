//! Atualização de imagens nos servidores Docker pela API (ADR 030):
//! leitor vê, só admin muda; política `auto_ci` exige repositório; configurações
//! e histórico; reivindicação atômica de runs; hook OIDC recusa sem token.

use backend::app::App;
use chrono::Utc;
use loco_rs::{app::AppContext, testing::prelude::*, TestServer};
use netmonitor_core::{
    agents::HostKey,
    events::EventBus,
    models::{image_update_checks, image_update_policies, image_update_runs, users},
};
use netmonitor_servers::{
    deploys::{access, credentials, oidc::GithubClaims},
    dtos::{
        deploys::CredentialInput,
        image_updates::{ApplySelection, ImageHookInput, ImageHookItem},
    },
    image_updates::{
        auto, dispatcher, events,
        runs::{self, NewRun},
        RunStatus, RunTrigger,
    },
};
use sea_orm::{ActiveModelTrait, EntityTrait, IntoActiveModel, Set};
use serde_json::{json, Value};
use serial_test::serial;

use super::{
    agent_harness::{connect_tunnel_agent, enrolled_agent},
    prepare_data,
};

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

#[tokio::test]
#[serial]
async fn operador_ve_atualizacoes_mas_nao_muda() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let (agent, _) = enrolled_agent(&ctx, "srv-01").await;
        let host = format!("agent-{}", agent.id);
        session(
            &mut request,
            &ctx,
            "operator",
            json!({ "servers": "operator" }),
        )
        .await;

        assert_eq!(request.get("/api/docker/updates").await.status_code(), 200);
        assert_eq!(
            request
                .get(&format!("/api/docker/{host}/updates"))
                .await
                .status_code(),
            200
        );
        assert_eq!(
            request.get("/api/docker/updates/runs").await.status_code(),
            200
        );
        assert_eq!(
            request
                .get("/api/docker/updates/policies")
                .await
                .status_code(),
            200
        );
        assert_eq!(
            request
                .get("/api/docker/updates/settings")
                .await
                .status_code(),
            200
        );
        let wf = request
            .get("/api/docker/updates/workflow?image=ghcr.io/acme/api:latest")
            .await;
        assert_eq!(wf.status_code(), 200, "{}", wf.text());
        assert!(body(&wf.text())["snippet"]
            .as_str()
            .unwrap_or_default()
            .contains("/api/deploy-hooks/github/images"));

        // Mutações exigem administrador da área Servidores.
        let apply = request
            .post(&format!("/api/docker/{host}/updates/apply"))
            .json(&json!({ "all": true }))
            .await;
        assert_eq!(apply.status_code(), 403, "{}", apply.text());

        let policy = request
            .post("/api/docker/updates/policies")
            .json(&json!({
                "agentId": agent.id,
                "scope": "host",
                "target": "",
                "mode": "notify"
            }))
            .await;
        assert_eq!(policy.status_code(), 403, "{}", policy.text());

        let settings = request
            .put("/api/docker/updates/settings")
            .json(&json!({ "intervalHours": 12 }))
            .await;
        assert_eq!(settings.status_code(), 403, "{}", settings.text());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn politicas_e_configuracoes_validam_e_persistem() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session(&mut request, &ctx, "admin", json!({})).await;
        let (agent, _) = enrolled_agent(&ctx, "srv-01").await;

        // `auto_ci` sem repositório -> 422.
        let missing_repo = request
            .post("/api/docker/updates/policies")
            .json(&json!({
                "agentId": agent.id,
                "scope": "project",
                "target": "portal",
                "mode": "auto_ci"
            }))
            .await;
        assert_eq!(missing_repo.status_code(), 422, "{}", missing_repo.text());

        // Criação válida -> 201.
        let created = request
            .post("/api/docker/updates/policies")
            .json(&json!({
                "agentId": agent.id,
                "scope": "project",
                "target": "portal",
                "mode": "auto_ci",
                "githubRepository": "acme/portal",
                "githubRef": "main",
                "windowStart": "23:00",
                "windowEnd": "05:00",
                "requiresApproval": true
            }))
            .await;
        assert_eq!(created.status_code(), 201, "{}", created.text());
        let id = body(&created.text())["id"].as_i64().expect("id");

        // Duplicada no mesmo `(agentId, scope, target)` -> 409.
        let dup = request
            .post("/api/docker/updates/policies")
            .json(&json!({
                "agentId": agent.id,
                "scope": "project",
                "target": "portal",
                "mode": "notify"
            }))
            .await;
        assert_eq!(dup.status_code(), 409, "{}", dup.text());

        // Edição -> 200.
        let updated = request
            .put(&format!("/api/docker/updates/policies/{id}"))
            .json(&json!({
                "agentId": agent.id,
                "scope": "project",
                "target": "portal",
                "mode": "auto",
                "requiresApproval": false
            }))
            .await;
        assert_eq!(updated.status_code(), 200, "{}", updated.text());
        assert_eq!(body(&updated.text())["mode"], "auto");

        // Remoção -> 204.
        let deleted = request
            .delete(&format!("/api/docker/updates/policies/{id}"))
            .await;
        assert_eq!(deleted.status_code(), 204, "{}", deleted.text());

        // Configurações: inválido -> 422; válido -> persiste.
        let bad_cfg = request
            .put("/api/docker/updates/settings")
            .json(&json!({ "intervalHours": 0 }))
            .await;
        assert_eq!(bad_cfg.status_code(), 422, "{}", bad_cfg.text());

        let saved_cfg = request
            .put("/api/docker/updates/settings")
            .json(&json!({
                "enabled": true,
                "intervalHours": 12,
                "defaultMode": "notify",
                "notifyChannels": true,
                "notifyAutoSuccess": true,
                "internalRegistryHosts": ["registry.local:5000"],
                "insecureRegistries": [],
                "dockerHubBudget": 50
            }))
            .await;
        assert_eq!(saved_cfg.status_code(), 200, "{}", saved_cfg.text());
        assert_eq!(body(&saved_cfg.text())["intervalHours"], 12);
        assert_eq!(body(&saved_cfg.text())["dockerHubBudget"], 50);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn visao_do_host_runs_reivindicacao_e_hook_sem_token() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session(&mut request, &ctx, "admin", json!({})).await;
        let (agent, _) = enrolled_agent(&ctx, "srv-01").await;
        let host = format!("agent-{}", agent.id);
        let digest_old = format!("sha256:{}", "1".repeat(64));
        let digest_new = format!("sha256:{}", "2".repeat(64));

        image_update_checks::ActiveModel {
            probe_id: Set(agent.id),
            container_name: Set("web".into()),
            container_id: Set("cid-web".into()),
            project: Set(Some("portal".into())),
            service: Set(Some("web".into())),
            image: Set("nginx:alpine".into()),
            image_canonical: Set("docker.io/library/nginx:alpine".into()),
            registry: Set("docker.io".into()),
            local_image_id: Set(digest_old.clone()),
            local_digest: Set(Some(digest_old.clone())),
            remote_digest: Set(Some(digest_new.clone())),
            status: Set("update_available".into()),
            checked_at: Set(Some(Utc::now().into())),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .expect("check");

        let created = runs::create(
            &ctx.db,
            &[
                NewRun {
                    probe_id: agent.id,
                    container_name: "web".into(),
                    project: Some("portal".into()),
                    image: "nginx:alpine".into(),
                    trigger: RunTrigger::Ci,
                    status: RunStatus::AwaitingApproval,
                    batch_id: None,
                    position: 0,
                    from_image_id: Some(digest_old.clone()),
                    from_digest: Some(digest_old.clone()),
                    expected_digest: Some(digest_new.clone()),
                    revert_to: None,
                    requested_by: Some("github:acme/portal".into()),
                    github_repository: Some("acme/portal".into()),
                    github_ref: Some("main".into()),
                    commit_sha: Some("abc1234".into()),
                    not_before: None,
                },
                NewRun {
                    probe_id: agent.id,
                    container_name: "worker".into(),
                    project: Some("portal".into()),
                    image: "nginx:alpine".into(),
                    trigger: RunTrigger::Manual,
                    status: RunStatus::Queued,
                    batch_id: None,
                    position: 0,
                    from_image_id: Some(digest_old.clone()),
                    from_digest: Some(digest_old.clone()),
                    expected_digest: None,
                    revert_to: None,
                    requested_by: Some("Max".into()),
                    github_repository: None,
                    github_ref: None,
                    commit_sha: None,
                    not_before: None,
                },
            ],
        )
        .await
        .expect("runs");
        let awaiting_id = created[0].id;
        let queued_id = created[1].id;

        // Dois cliques: o segundo pedido do mesmo container é recusado, e com
        // um deles recriando o container o outro espera a vez.
        let pick = ApplySelection::Containers(vec!["web".into()]);
        let (_, first) = runs::enqueue_manual(&ctx.db, agent.id, &pick, "Max")
            .await
            .expect("primeiro clique");
        for selection in [pick, ApplySelection::All] {
            let error = runs::enqueue_manual(&ctx.db, agent.id, &selection, "Max")
                .await
                .expect_err("segundo clique");
            assert!(error.to_string().contains("já está sendo"), "{error}");
        }
        let revert = runs::create(
            &ctx.db,
            &[NewRun {
                probe_id: agent.id,
                container_name: "web".into(),
                project: Some("portal".into()),
                image: "nginx:alpine".into(),
                trigger: RunTrigger::Revert,
                status: RunStatus::Queued,
                batch_id: None,
                position: 0,
                from_image_id: None,
                from_digest: None,
                expected_digest: None,
                revert_to: Some(digest_old.clone()),
                requested_by: Some("Max".into()),
                github_repository: None,
                github_ref: None,
                commit_sha: None,
                not_before: None,
            }],
        )
        .await
        .expect("reversão");
        let now = Utc::now();
        assert!(runs::claim(&ctx.db, first[0].id, now)
            .await
            .expect("claim")
            .is_some());
        assert!(runs::claim(&ctx.db, revert[0].id, now)
            .await
            .expect("claim")
            .is_none());
        assert!(
            runs::cancel(&ctx.db, agent.id, first[0].id, None, now)
                .await
                .is_err(),
            "a que já começou não é cancelada"
        );
        for id in [first[0].id, revert[0].id] {
            image_update_runs::Entity::delete_by_id(id)
                .exec(&ctx.db)
                .await
                .expect("limpa");
        }

        // Reivindicação atômica: só o primeiro ganha.
        let first_claim = runs::claim(&ctx.db, queued_id, Utc::now())
            .await
            .expect("claim 1");
        assert!(first_claim.is_some());
        let second_claim = runs::claim(&ctx.db, queued_id, Utc::now())
            .await
            .expect("claim 2");
        assert!(second_claim.is_none());

        let host_view = request.get(&format!("/api/docker/{host}/updates")).await;
        assert_eq!(host_view.status_code(), 200, "{}", host_view.text());
        let host_json = body(&host_view.text());
        assert_eq!(host_json["hostKey"], host);
        assert_eq!(host_json["counts"]["updateAvailable"], 1);
        assert_eq!(host_json["containers"][0]["name"], "web");
        assert_eq!(host_json["activeRuns"].as_array().map(Vec::len), Some(2));

        // Aprovar run aguardando aprovação -> vira queued.
        let approved = request
            .post(&format!(
                "/api/docker/{host}/updates/runs/{awaiting_id}/approve"
            ))
            .await;
        assert_eq!(approved.status_code(), 200, "{}", approved.text());
        assert_eq!(body(&approved.text())["status"], "queued");

        // Cancelar run em fila -> vira cancelled.
        let cancelled = request
            .post(&format!(
                "/api/docker/{host}/updates/runs/{awaiting_id}/cancel"
            ))
            .await;
        assert_eq!(cancelled.status_code(), 200, "{}", cancelled.text());
        assert_eq!(body(&cancelled.text())["status"], "cancelled");

        // Histórico paginado.
        let history = request
            .get(&format!(
                "/api/docker/updates/runs?host={host}&page=1&perPage=1"
            ))
            .await;
        assert_eq!(history.status_code(), 200, "{}", history.text());
        let history_json = body(&history.text());
        assert_eq!(history_json["total"], 2);
        assert_eq!(history_json["items"].as_array().map(Vec::len), Some(1));

        // Hook público sem Bearer -> 401.
        let hook = request
            .post("/api/deploy-hooks/github/images")
            .json(&json!({ "images": [{ "image": "ghcr.io/acme/portal:latest" }] }))
            .await;
        assert_eq!(hook.status_code(), 401, "{}", hook.text());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn hook_oidc_e_credencial_por_registry() {
    request_with_config::<App, _, _>(RequestConfig::default(), |_request, ctx| async move {
        let (agent, _) = enrolled_agent(&ctx, "srv-ci").await;
        let digest_old = format!("sha256:{}", "3".repeat(64));
        let digest_new = format!("sha256:{}", "4".repeat(64));

        image_update_checks::ActiveModel {
            probe_id: Set(agent.id),
            container_name: Set("api".into()),
            container_id: Set("cid-api".into()),
            project: Set(Some("portal".into())),
            service: Set(Some("api".into())),
            image: Set("ghcr.io/acme/portal:latest".into()),
            image_canonical: Set("ghcr.io/acme/portal:latest".into()),
            registry: Set("ghcr.io".into()),
            local_image_id: Set(digest_old.clone()),
            local_digest: Set(Some(digest_old.clone())),
            status: Set("up_to_date".into()),
            checked_at: Set(Some(Utc::now().into())),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .expect("check");

        image_update_policies::ActiveModel {
            probe_id: Set(agent.id),
            scope: Set("project".into()),
            target: Set("portal".into()),
            mode: Set("auto_ci".into()),
            github_repository: Set(Some("acme/portal".into())),
            github_ref: Set(Some("main".into())),
            requires_approval: Set(false),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .expect("policy");

        let input = ImageHookInput {
            images: vec![ImageHookItem {
                image: "ghcr.io/acme/portal:latest".into(),
                digest: Some(digest_new.clone()),
            }],
        };

        // Evento pull_request -> 422.
        let pr_claims: GithubClaims = serde_json::from_value(json!({
            "repository": "acme/portal",
            "ref": "refs/pull/1/merge",
            "sha": "abc1234",
            "event_name": "pull_request",
            "actor": "fork-user",
            "exp": Utc::now().timestamp() + 300,
        }))
        .expect("claims");
        let pr_err = auto::ci_requested(&ctx, &pr_claims, &input)
            .await
            .expect_err("pr recusado");
        assert_eq!(
            pr_err.status(),
            axum::http::StatusCode::UNPROCESSABLE_ENTITY
        );

        // Repositório sem política -> item ignored.
        let other_claims: GithubClaims = serde_json::from_value(json!({
            "repository": "outro/repo",
            "ref": "refs/heads/main",
            "sha": "abc1234",
            "event_name": "push",
            "actor": "dev",
            "exp": Utc::now().timestamp() + 300,
        }))
        .expect("claims");
        let ignored = auto::ci_requested(&ctx, &other_claims, &input)
            .await
            .expect("ignored");
        assert_eq!(ignored.items.len(), 1);
        assert_eq!(ignored.items[0].status, "ignored");
        assert!(ignored.items[0].runs.is_empty());

        // Casamento com política auto_ci -> run queued criado.
        let push_claims: GithubClaims = serde_json::from_value(json!({
            "repository": "acme/portal",
            "ref": "refs/heads/main",
            "sha": "def5678",
            "event_name": "push",
            "actor": "dev",
            "exp": Utc::now().timestamp() + 300,
        }))
        .expect("claims");
        let queued = auto::ci_requested(&ctx, &push_claims, &input)
            .await
            .expect("queued");
        assert_eq!(queued.items[0].status, "queued");
        assert_eq!(queued.items[0].runs.len(), 1);
        assert_eq!(queued.items[0].runs[0].container, "api");
        let first = queued.items[0].runs[0].id;

        // O mesmo aviso de novo -> ignorado, com o motivo de verdade.
        let again = auto::ci_requested(&ctx, &push_claims, &input)
            .await
            .expect("repetido");
        assert_eq!(again.items[0].status, "ignored");
        let reason = again.items[0].reason.as_deref().unwrap_or_default();
        assert!(reason.contains("esperando a vez"), "{reason}");

        // Versão mais nova -> a que esperava é substituída.
        let newer = ImageHookInput {
            images: vec![ImageHookItem {
                image: "ghcr.io/acme/portal:latest".into(),
                digest: Some(format!("sha256:{}", "5".repeat(64))),
            }],
        };
        let replaced = auto::ci_requested(&ctx, &push_claims, &newer)
            .await
            .expect("mais nova");
        assert_eq!(replaced.items[0].status, "queued");
        let second = replaced.items[0].runs[0].id;
        assert_eq!(
            runs::find(&ctx.db, first).await.expect("run").status,
            "superseded"
        );

        // Execução sem sinal de vida vira falha; viva, fica.
        let now = Utc::now();
        runs::claim(&ctx.db, second, now).await.expect("claim");
        dispatcher::recover_interrupted(&ctx, now)
            .await
            .expect("viva");
        assert_eq!(
            runs::find(&ctx.db, second).await.expect("run").status,
            "running"
        );
        let later = now + chrono::Duration::minutes(10);
        dispatcher::recover_interrupted(&ctx, later)
            .await
            .expect("parada");
        assert_eq!(
            runs::find(&ctx.db, second).await.expect("run").status,
            "failed"
        );

        // Mudança de estado só vale a partir do estado esperado.
        assert!(!runs::transition(
            &ctx.db,
            second,
            &runs::PENDING,
            RunStatus::Cancelled,
            runs::StatusChange::default(),
        )
        .await
        .expect("transition"));

        // Depois da falha, o mesmo aviso tenta de novo.
        let retried = auto::ci_requested(&ctx, &push_claims, &newer)
            .await
            .expect("nova tentativa");
        assert_eq!(retried.items[0].status, "queued");

        // Credencial por host de registry (`deploys::access::registry_auth_for`).
        let cred = credentials::create(
            &ctx.db,
            &CredentialInput {
                name: "GHCR".into(),
                registry: Some("ghcr.io".into()),
                username: "bot".into(),
                secret: Some("ghp_segredo_teste".into()),
            },
        )
        .await
        .expect("cred");
        let found = access::registry_auth_for(&ctx.db, "ghcr.io", None)
            .await
            .expect("lookup")
            .expect("encontrada");
        assert_eq!(found.username, "bot");
        let mismatch = access::registry_auth_for(&ctx.db, "docker.io", Some(cred.id))
            .await
            .expect("mismatch");
        assert!(mismatch.is_none());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn agente_que_volta_destrava_a_tela_de_atualizacoes() {
    request_with_config::<App, _, _>(RequestConfig::default(), |_request, ctx| async move {
        let routine = tokio::spawn(dispatcher::run(ctx.clone()));
        let (agent, _) = enrolled_agent(&ctx, "srv-volta").await;
        let key = format!("agent-{}", agent.id);
        let bus = EventBus::from_context(&ctx).expect("barramento");
        let online = || {
            bus.current_snapshots().into_iter().find_map(|event| {
                (event.event_type == "docker:updates" && event.payload["hostKey"] == key)
                    .then(|| event.payload["online"].as_bool())
                    .flatten()
            })
        };
        // A tela guardou o estado de quando o agente estava fora.
        events::publish_host(&ctx, &HostKey::agent(agent.id)).await;
        assert_eq!(online(), Some(false));

        let _link = connect_tunnel_agent(&ctx, &agent, "127.0.0.1:5432").await;
        for _ in 0..100 {
            if online() == Some(true) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert_eq!(online(), Some(true), "o snapshot acompanha a conexão");
        routine.abort();
    })
    .await;
}
