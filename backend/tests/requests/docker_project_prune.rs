//! Limpar o resíduo de um projeto compose (ADR 032): a central exige a
//! permissão `cleanup`, entrega a imagem auxiliar e manda ao agente só o
//! nome do projeto, a imagem e o token da prévia — nunca um caminho.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use backend::app::App;
use loco_rs::{app::AppContext, testing::prelude::*};
use netmonitor_core::{events::EventBus, models::probes};
use netmonitor_nucleo::{
    services::agent_runtime::{executor::CommandExecutor, tunnel::TunnelOpener},
    services::agents::{
        policy::Permission,
        protocol::{Command, DockerCall, ErrorCode, RemoteError},
        tunnel::TunnelStream,
    },
    services::users::Role,
};
use serde_json::{json, Value};
use serial_test::serial;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::{
    agent_harness::{agent_hello, connect_agent_with, enrolled_agent},
    prepare_data::session_with_role,
};

const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// O agente: Engine x86_64 com a imagem auxiliar já carregada, e a prévia
/// pronta. Guarda os pedidos de limpeza que recebeu.
#[derive(Default)]
struct PruneAgent {
    calls: Mutex<Vec<Value>>,
    /// A limpeza só responde depois deste aviso.
    hold: Option<Arc<tokio::sync::Notify>>,
    /// O agente recusa a limpeza com este texto.
    refuses: Option<&'static str>,
    /// O que o agente ainda executa no projeto.
    operation: Option<&'static str>,
}

#[async_trait]
impl CommandExecutor for PruneAgent {
    async fn execute(
        &self,
        command: Command,
        _chunks: mpsc::UnboundedSender<Value>,
        _cancel: CancellationToken,
    ) -> Result<Value, RemoteError> {
        let Command::Docker { call } = command else {
            return Err(RemoteError::new(ErrorCode::Unsupported, "só docker"));
        };
        match call {
            DockerCall::Status => Ok(json!({
                "version": { "Version": "29.0.0" },
                "info": { "Architecture": "x86_64" }
            })),
            DockerCall::InspectImage { .. } => Ok(json!({ "Id": "sha256:helper" })),
            DockerCall::ProjectActivity { .. } => Ok(json!({
                "operation": self.operation,
                "stackDirs": [],
                "hasRepository": false
            })),
            DockerCall::ProjectPrunePlan { request } => {
                assert!(request.image.starts_with("netmonitor-rsync:"));
                Ok(json!({
                    "project": request.project,
                    "workingDir": "/root/sgcv4",
                    "kept": [{ "path": "docker-compose.yml", "kind": "file", "bytes": 4096, "reason": "compose_file" }],
                    "removed": [{ "path": "apps", "kind": "dir", "bytes": 1048576 }],
                    "keptBytes": 4096,
                    "removedBytes": 1048576,
                    "blockers": [],
                    "warnings": [],
                    "token": TOKEN
                }))
            }
            DockerCall::ProjectPrune { request } => {
                self.calls
                    .lock()
                    .unwrap()
                    .push(serde_json::to_value(&request).unwrap());
                if let Some(hold) = &self.hold {
                    hold.notified().await;
                }
                if let Some(reason) = self.refuses {
                    return Err(RemoteError::new(ErrorCode::Validation, reason));
                }
                Ok(json!({ "removed": 1, "freedBytes": 1048576 }))
            }
            _ => Err(RemoteError::new(ErrorCode::Unavailable, "indisponível")),
        }
    }
}

struct NoTunnel;

#[async_trait]
impl TunnelOpener for NoTunnel {
    async fn open(&self, _host: &str, _port: u16) -> Result<TunnelStream, RemoteError> {
        Err(RemoteError::new(ErrorCode::Unsupported, "sem ponte"))
    }

    async fn open_volume(&self, _name: &str) -> Result<TunnelStream, RemoteError> {
        Err(RemoteError::new(ErrorCode::Unsupported, "sem volume"))
    }
}

async fn host(
    ctx: &AppContext,
    policy: Vec<Permission>,
    agent: Arc<PruneAgent>,
) -> (probes::Model, String) {
    let (probe, _) = enrolled_agent(ctx, "srv-prune").await;
    connect_agent_with(
        ctx,
        probe.clone(),
        agent_hello(policy),
        agent,
        Arc::new(NoTunnel),
    )
    .await;
    let base = format!("/api/docker/hosts/agent-{}/compose/sgcv4/prune", probe.id);
    (probe, base)
}

/// A central só monta a imagem auxiliar com o sistema de arquivos dela.
fn with_helper_rootfs() -> std::path::PathBuf {
    let dir =
        std::env::temp_dir().join(format!("nm-teste-prune-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("x86_64.tar"), vec![7_u8; 4096]).unwrap();
    std::env::set_var("RSYNC_ROOTFS_DIR", &dir);
    dir
}

/// O snapshot da limpeza, quando chega a `state`: é o que uma tela aberta
/// depois recebe.
async fn wait_run(ctx: &AppContext, state: &str) -> Value {
    for _ in 0..200 {
        let run = EventBus::from_context(ctx)
            .unwrap()
            .current_snapshots()
            .into_iter()
            .find(|event| event.event_type == "docker:project-prune")
            .map(|event| event.payload);
        if let Some(run) = run.filter(|run| run["state"] == state) {
            return run;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    panic!("a limpeza não chegou a {state}");
}

#[tokio::test]
#[serial]
async fn sem_cleanup_a_central_nem_pede_a_previa() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let agent = Arc::new(PruneAgent::default());
        let (_, base) = host(&ctx, vec![Permission::Read, Permission::Deploy], agent).await;
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let response = request.post(&format!("{base}/plan")).await;
        assert_eq!(response.status_code(), 422, "{}", response.text());
        assert!(response.text().contains("cleanup"), "{}", response.text());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn previa_e_limpeza_com_o_nome_digitado() {
    let dir = with_helper_rootfs();
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let agent = Arc::new(PruneAgent::default());
        let (_, base) = host(
            &ctx,
            vec![Permission::Read, Permission::Cleanup],
            agent.clone(),
        )
        .await;
        session_with_role(&mut request, &ctx, Role::Admin).await;

        let plan = request.post(&format!("{base}/plan")).await;
        assert_eq!(plan.status_code(), 200, "{}", plan.text());
        let body: Value = serde_json::from_str(&plan.text()).unwrap();
        assert_eq!(body["removed"][0]["path"], "apps");
        assert_eq!(body["token"], TOKEN);

        let wrong = request
            .post(&base)
            .json(&json!({ "token": TOKEN, "confirm": "outro" }))
            .await;
        assert_eq!(wrong.status_code(), 422, "{}", wrong.text());
        assert!(agent.calls.lock().unwrap().is_empty());

        let done = request
            .post(&base)
            .json(&json!({ "token": TOKEN, "confirm": "sgcv4" }))
            .await;
        assert_eq!(done.status_code(), 202, "{}", done.text());
        let body: Value = serde_json::from_str(&done.text()).unwrap();
        assert_eq!(body["state"], "running");
        let run = wait_run(&ctx, "succeeded").await;
        assert_eq!(run["runId"], body["runId"]);
        assert_eq!(run["removed"], 1);
        assert_eq!(run["freedBytes"], 1_048_576);
        let calls = agent.calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0]["project"], "sgcv4");
        assert_eq!(calls[0]["token"], TOKEN);
        assert!(
            calls[0].get("workingDir").is_none(),
            "a central não manda caminho"
        );
    })
    .await;
    std::env::remove_var("RSYNC_ROOTFS_DIR");
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
#[serial]
async fn uma_limpeza_por_projeto_e_a_falha_fica_no_snapshot() {
    let dir = with_helper_rootfs();
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let release = Arc::new(tokio::sync::Notify::new());
        let agent = Arc::new(PruneAgent {
            hold: Some(release.clone()),
            refuses: Some("O auxiliar da limpeza falhou"),
            ..PruneAgent::default()
        });
        let (_, base) = host(&ctx, vec![Permission::Read, Permission::Cleanup], agent).await;
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let body = json!({ "token": TOKEN, "confirm": "sgcv4" });
        let first = request.post(&base).json(&body).await;
        assert_eq!(first.status_code(), 202, "{}", first.text());
        let second = request.post(&base).json(&body).await;
        assert_eq!(second.status_code(), 409, "{}", second.text());

        release.notify_one();
        let run = wait_run(&ctx, "failed").await;
        let error = run["error"].as_str().unwrap();
        assert!(error.contains("auxiliar da limpeza falhou"), "{error}");
        assert!(error.contains("pode já ter saído"), "{error}");
    })
    .await;
    std::env::remove_var("RSYNC_ROOTFS_DIR");
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
#[serial]
async fn projeto_em_migracao_nao_e_limpo() {
    use netmonitor_servers::docker::transfers::{
        repository::{self, NewTransfer},
        CopyMethod, TransferKind, TransferMode, TransferSpec,
    };
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let agent = Arc::new(PruneAgent::default());
        let (probe, base) = host(
            &ctx,
            vec![Permission::Read, Permission::Cleanup],
            agent.clone(),
        )
        .await;
        session_with_role(&mut request, &ctx, Role::Admin).await;
        repository::create(
            &ctx.db,
            NewTransfer {
                kind: TransferKind::Project,
                mode: TransferMode::Move,
                source_host_key: format!("agent-{}", probe.id),
                source_host_name: "srv-prune".into(),
                source_ref: "sgcv4".into(),
                target_host_key: "agent-999".into(),
                target_host_name: "outro".into(),
                target_project: "sgcv4".into(),
                spec: TransferSpec::default(),
                compose: "services: {}".into(),
                env: String::new(),
                retain_days: None,
                created_by: None,
                copy_method: CopyMethod::Direct,
                scheduled_for: None,
            },
        )
        .await
        .unwrap();
        let refused = request
            .post(&base)
            .json(&json!({ "token": TOKEN, "confirm": "sgcv4" }))
            .await;
        assert_eq!(refused.status_code(), 409, "{}", refused.text());
        assert!(refused.text().contains("migração"), "{}", refused.text());
        assert!(agent.calls.lock().unwrap().is_empty());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn limpeza_espera_o_que_o_agente_ainda_executa() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let agent = Arc::new(PruneAgent {
            operation: Some("prune"),
            ..PruneAgent::default()
        });
        let (_, base) = host(
            &ctx,
            vec![Permission::Read, Permission::Cleanup],
            agent.clone(),
        )
        .await;
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let refused = request
            .post(&base)
            .json(&json!({ "token": TOKEN, "confirm": "sgcv4" }))
            .await;
        assert_eq!(refused.status_code(), 409, "{}", refused.text());
        assert!(agent.calls.lock().unwrap().is_empty());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn deploy_fica_na_fila_enquanto_o_residuo_e_limpo() {
    use netmonitor_core::models::{_entities::deploy_applications, deploy_targets};
    use netmonitor_servers::deploys::{
        orchestrator,
        runs::{self, NewRun},
        RunStatus, RunTrigger,
    };
    use sea_orm::{ActiveModelTrait, Set};
    let dir = with_helper_rootfs();
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let release = Arc::new(tokio::sync::Notify::new());
        let agent = Arc::new(PruneAgent {
            hold: Some(release.clone()),
            ..PruneAgent::default()
        });
        let (probe, base) = host(&ctx, vec![Permission::Read, Permission::Cleanup], agent).await;
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let started = request
            .post(&base)
            .json(&json!({ "token": TOKEN, "confirm": "sgcv4" }))
            .await;
        assert_eq!(started.status_code(), 202, "{}", started.text());
        for _ in 0..100 {
            if wait_run(&ctx, "running").await["stage"] == "removing" {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let application = deploy_applications::ActiveModel {
            name: Set("SGC".into()),
            slug: Set("sgc".into()),
            repository: Set("acme/sgc".into()),
            compose_files: Set(json!(["docker-compose.yml"])),
            image_tag_variable: Set("IMAGE_TAG".into()),
            images: Set(json!([])),
            rollout: Set("sequential".into()),
            build_args: Set(json!({})),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        let target = deploy_targets::ActiveModel {
            application_id: Set(application.id),
            name: Set("prod".into()),
            probe_id: Set(Some(probe.id)),
            project: Set("sgcv4".into()),
            reference: Set("main".into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        let run = runs::insert(
            &ctx.db,
            NewRun {
                application_id: application.id,
                target_id: target.id,
                trigger: RunTrigger::Manual,
                triggered_by: None,
                reference: None,
                commit_sha: "a".repeat(40),
                commit_message: None,
                image_tag: "a".repeat(40),
                build_id: None,
                env_version_id: None,
                status: RunStatus::Queued,
                rollback_of_run_id: None,
                after_run_id: None,
                approved_by: None,
                scheduled_for: None,
            },
        )
        .await
        .unwrap();
        orchestrator::dispatch(&ctx, chrono::Utc::now())
            .await
            .unwrap();
        let queued = runs::find(&ctx.db, run.id).await.unwrap();
        assert_eq!(runs::status_of(&queued), RunStatus::Queued, "espera a vez");

        release.notify_one();
        wait_run(&ctx, "succeeded").await;
        // Livre, o despachante segue (e aqui recusa: o agente não libera deploy).
        for _ in 0..100 {
            orchestrator::dispatch(&ctx, chrono::Utc::now())
                .await
                .unwrap();
            let now = runs::find(&ctx.db, run.id).await.unwrap();
            if runs::status_of(&now) == RunStatus::Failed {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        panic!("o deploy não saiu da fila");
    })
    .await;
    std::env::remove_var("RSYNC_ROOTFS_DIR");
    let _ = std::fs::remove_dir_all(dir);
}
