//! Limpar o resíduo de um projeto compose (ADR 032): a central exige a
//! permissão `cleanup`, entrega a imagem auxiliar e manda ao agente só o
//! nome do projeto, a imagem e o token da prévia — nunca um caminho.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use backend::app::App;
use loco_rs::{app::AppContext, testing::prelude::*};
use netmonitor_core::models::probes;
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
        assert_eq!(done.status_code(), 200, "{}", done.text());
        let body: Value = serde_json::from_str(&done.text()).unwrap();
        assert_eq!(body["removed"], 1);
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
