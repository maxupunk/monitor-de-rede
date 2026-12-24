//! Migração de projeto entre servidores (ADR 026), de ponta a ponta: dois
//! agentes em memória — a origem com um projeto compose e o destino vazio —,
//! o mesmo canal e as mesmas pontes do socket real. A Engine de cada um é um
//! roteiro que registra o que a central pediu.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use agent_protocol::docker::{
    stacks::{StackDeployRequest, StackSource},
    transfers::{SyncRole, VolumeImportReport, VolumeImportRequest, VolumeSyncRequest},
    ContainerAction,
};
use agent_protocol::DockerCall;
use async_trait::async_trait;
use backend::app::App;
use loco_rs::{app::AppContext, testing::prelude::*, TestServer};
use netmonitor_core::models::{
    _entities::{deploy_applications, monitors},
    deploy_targets, docker_transfers, probes,
};
use netmonitor_nucleo::{
    services::agent_runtime::{executor::CommandExecutor, tunnel::TunnelOpener},
    services::agents::{
        policy::Permission,
        protocol::{Capability, Command, ErrorCode, RemoteError},
        tunnel::TunnelStream,
    },
    services::users::Role,
};
use sea_orm::{ActiveModelTrait, EntityTrait, IntoActiveModel, Set};
use serde_json::{json, Value};
use serial_test::serial;
use sha2::{Digest, Sha256};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::mpsc,
};
use tokio_util::sync::CancellationToken;

use super::{
    agent_harness::{agent_hello, connect_agent_with, enrolled_agent},
    prepare_data::session_with_role,
};

const VOLUME_BYTES: &[u8] = b"conteudo do volume do banco em tar";

/// O que um host da migração viu a central pedir.
#[derive(Default)]
struct Seen {
    actions: Vec<String>,
    deploys: Vec<StackDeployRequest>,
    imports: Vec<(VolumeImportRequest, Vec<u8>)>,
    /// Imagens carregadas pelo `docker load` (a do rsync).
    loaded: Vec<String>,
    /// O container foi recriado: o id antigo não existe, o nome leva a este.
    recreated_as: Option<String>,
    /// O container sumiu do host.
    gone: bool,
    /// Canal derrubado quando este host recebe o deploy.
    cut_on_deploy: Option<tokio::task::JoinHandle<()>>,
    /// A leitura do volume começa e nunca termina.
    stall_volume: bool,
    /// O deploy só responde depois deste aviso.
    hold_deploy: Option<Arc<tokio::sync::Notify>>,
    /// Containers que aparecem neste host depois do deploy.
    after_deploy: Vec<Value>,
    /// O que o agente diz estar fazendo com o projeto (`deploy`, `prune`).
    operation: Option<&'static str>,
    /// O agente não sabe onde fica a raiz das stacks.
    unknown_root: bool,
    /// O `stop` fica sem resposta e o container segue rodando.
    stop_unanswered: bool,
    /// A leitura de uma imagem começa e nunca termina.
    stall_image: bool,
    /// O container é ligado e cai em seguida.
    start_fails: bool,
    /// Um volume que não existe mais neste host.
    lost_volume: Option<&'static str>,
    /// O volume não sai (em uso por outro).
    keeps_volumes: bool,
    /// O agente recusa apagar a pasta do projeto.
    keeps_dir: bool,
    /// A Engine deste host não responde.
    engine_down: bool,
}

/// A Engine de mentira de um host: um projeto (ou nada) e o registro.
struct FakeEngine {
    containers: Vec<Value>,
    inspects: HashMap<String, Value>,
    images: HashMap<String, Value>,
    volumes: Vec<Value>,
    running: Mutex<HashMap<String, bool>>,
    seen: Arc<Mutex<Seen>>,
    deploy_fails: bool,
    /// O `stop` responde ok e o container segue rodando.
    ignores_stop: bool,
    /// `Info.Architecture` deste host.
    arch: &'static str,
}

impl FakeEngine {
    fn empty(seen: Arc<Mutex<Seen>>) -> Self {
        Self {
            containers: Vec::new(),
            inspects: HashMap::new(),
            images: HashMap::new(),
            volumes: Vec::new(),
            running: Mutex::new(HashMap::new()),
            seen,
            deploy_fails: false,
            ignores_stop: false,
            arch: std::env::consts::ARCH,
        }
    }

    /// O projeto `sgc`: um postgres com volume do compose.
    fn with_project(seen: Arc<Mutex<Seen>>) -> Self {
        let labels = json!({
            "com.docker.compose.project": "sgc",
            "com.docker.compose.service": "db",
            "com.docker.compose.container-number": "1",
            "com.docker.compose.project.working_dir": "/srv/sgc"
        });
        let mut engine = Self::empty(seen);
        engine.containers = vec![json!({
            "Id": "db0001",
            "Names": ["/sgc-db-1"],
            "Image": "postgres:16",
            "ImageID": "sha256:pg",
            "State": "running",
            "Status": "Up 2 hours",
            "Labels": labels,
            "Ports": [],
            "Created": 0
        })];
        engine.inspects.insert(
            "db0001".into(),
            json!({
                "Id": "db0001",
                "Name": "/sgc-db-1",
                "Image": "sha256:pg",
                "Config": {
                    "Image": "postgres:16",
                    "Env": ["PATH=/usr/bin", "POSTGRES_PASSWORD=antiga"],
                    "Labels": labels
                },
                "HostConfig": {
                    "RestartPolicy": { "Name": "unless-stopped" },
                    "NetworkMode": "sgc_default"
                },
                "Mounts": [{ "Type": "volume", "Name": "sgc_pgdata", "Destination": "/var/lib/postgresql/data", "RW": true }],
                "NetworkSettings": { "Networks": {} }
            }),
        );
        engine.images.insert(
            "sha256:pg".into(),
            json!({
                "Id": "sha256:pg",
                "RepoTags": ["postgres:16"],
                "RepoDigests": ["postgres@sha256:1234"],
                "Config": { "Env": ["PATH=/usr/bin"] }
            }),
        );
        engine.volumes = vec![json!({
            "Name": "sgc_pgdata",
            "Labels": { "com.docker.compose.project": "sgc", "com.docker.compose.volume": "pgdata" }
        })];
        engine.running.lock().unwrap().insert("db0001".into(), true);
        engine
    }

    fn record(&self, entry: String) {
        self.seen.lock().unwrap().actions.push(entry);
    }

    fn inspect(&self, id: &str) -> Result<Value, RemoteError> {
        let missing = || RemoteError::new(ErrorCode::NotFound, "sem container");
        let (gone, recreated) = {
            let seen = self.seen.lock().unwrap();
            (seen.gone, seen.recreated_as.clone())
        };
        let by_name = self
            .inspects
            .values()
            .find(|inspect| inspect["Name"] == format!("/{id}"));
        let mut inspect = match (&recreated, by_name) {
            _ if gone => return Err(missing()),
            (Some(new_id), found) if found.is_some() || new_id == id => {
                let mut inspect = self.inspects.values().next().cloned().unwrap();
                inspect["Id"] = json!(new_id);
                inspect
            }
            (Some(_), _) => return Err(missing()),
            (None, found) => self
                .inspects
                .get(id)
                .or(found)
                .cloned()
                .ok_or_else(missing)?,
        };
        let running = self
            .running
            .lock()
            .unwrap()
            .get(inspect["Id"].as_str().unwrap_or(id))
            .copied()
            .unwrap_or(false);
        inspect["State"] = json!({ "Running": running });
        Ok(inspect)
    }
}

#[async_trait]
impl CommandExecutor for FakeEngine {
    async fn execute(
        &self,
        command: Command,
        _chunks: mpsc::UnboundedSender<Value>,
        _cancel: CancellationToken,
    ) -> Result<Value, RemoteError> {
        let Command::Docker { call } = command else {
            return Err(RemoteError::new(ErrorCode::Unsupported, "só Docker"));
        };
        match call {
            DockerCall::Status => Ok(json!({
                "version": { "Version": "29.0.0" },
                "info": { "Architecture": self.arch }
            })),
            DockerCall::ListContainers => {
                let mut containers = self.containers.clone();
                let seen = self.seen.lock().unwrap();
                if seen.engine_down {
                    return Err(RemoteError::new(ErrorCode::Unavailable, "Engine parada"));
                }
                if !seen.deploys.is_empty() {
                    containers.extend(
                        seen.after_deploy
                            .iter()
                            .map(|container| stamped_by(container, seen.deploys.last())),
                    );
                }
                Ok(json!(containers))
            }
            DockerCall::InspectContainer { id } => self.inspect(&id),
            DockerCall::InspectImage { id } => self
                .images
                .get(&id)
                .cloned()
                .ok_or_else(|| RemoteError::new(ErrorCode::NotFound, "sem imagem")),
            DockerCall::ListVolumes => Ok(json!({ "Volumes": self.volumes, "Warnings": [] })),
            DockerCall::ListNetworks => Ok(json!([])),
            DockerCall::DiskUsage => Ok(json!({ "volumes": { "sgc_pgdata": 1_048_576 } })),
            DockerCall::InspectVolume { name } => {
                let seen = self.seen.lock().unwrap();
                if seen.lost_volume == Some(name.as_str()) {
                    return Err(RemoteError::new(ErrorCode::NotFound, "sem volume"));
                }
                let labels = seen
                    .imports
                    .iter()
                    .rev()
                    .find(|(request, _)| request.name == name)
                    .map(|(request, _)| json!(request.labels));
                drop(seen);
                labels
                    .or_else(|| {
                        self.volumes
                            .iter()
                            .find(|volume| volume["Name"] == name.as_str())
                            .map(|volume| volume["Labels"].clone())
                    })
                    .map(|labels| json!({ "Name": name, "Labels": labels }))
                    .ok_or_else(|| RemoteError::new(ErrorCode::NotFound, "sem volume"))
            }
            DockerCall::StackReadiness { .. } => Ok(json!({
                "stacksDir": "/stacks",
                "stacksDirIssue": null,
                "gitVersion": null,
                "composeVersion": "2.30.0",
                "freeBytes": 10_000_000_000_u64,
                "projectDirExists": false,
                "runningWorkingDir": null,
                "servicesWithoutHealthcheck": [],
                "protected": false
            })),
            DockerCall::StackDiscard { project, transfer } => {
                self.record(format!("discard-stack:{project}:{transfer}"));
                if self.seen.lock().unwrap().keeps_dir {
                    return Err(RemoteError::new(
                        ErrorCode::Validation,
                        "não há prova de que ela seja desta migração",
                    ));
                }
                Ok(json!({ "remaining": [] }))
            }
            DockerCall::ProjectActivity { project } => {
                let seen = self.seen.lock().unwrap();
                let dirs = if seen.unknown_root {
                    Vec::new()
                } else {
                    vec![format!("/stacks/{project}")]
                };
                Ok(json!({
                    "operation": seen.operation,
                    "stackDirs": dirs,
                    "hasRepository": false
                }))
            }
            DockerCall::CreateNetwork { name, .. } => {
                self.record(format!("create-network:{name}"));
                Ok(Value::Null)
            }
            DockerCall::RemoveNetwork { id } => {
                self.record(format!("remove-network:{id}"));
                Ok(Value::Null)
            }
            DockerCall::ContainerAction { id, action } => {
                if matches!(action, ContainerAction::Stop)
                    && self.seen.lock().unwrap().stop_unanswered
                {
                    return Err(RemoteError::new(ErrorCode::Timeout, "sem resposta"));
                }
                if matches!(action, ContainerAction::Remove { .. }) {
                    let mut seen = self.seen.lock().unwrap();
                    seen.after_deploy
                        .retain(|container| container["Id"] != id.as_str());
                }
                match action {
                    ContainerAction::Stop if self.ignores_stop => {}
                    ContainerAction::Stop => {
                        self.running.lock().unwrap().insert(id.clone(), false);
                    }
                    ContainerAction::Start => {
                        let up = !self.seen.lock().unwrap().start_fails;
                        self.running.lock().unwrap().insert(id.clone(), up);
                    }
                    _ => {}
                }
                self.record(format!("{id}:{action:?}"));
                Ok(Value::Null)
            }
            DockerCall::RemoveVolume { name, .. } => {
                if self.seen.lock().unwrap().keeps_volumes {
                    return Err(RemoteError::new(ErrorCode::Validation, "o volume não saiu"));
                }
                self.record(format!("remove-volume:{name}"));
                Ok(Value::Null)
            }
            DockerCall::StackDeploy { request } => {
                let (cut, hold) = {
                    let mut seen = self.seen.lock().unwrap();
                    seen.deploys.push(request.clone());
                    (seen.cut_on_deploy.take(), seen.hold_deploy.clone())
                };
                if let Some(hold) = hold {
                    hold.notified().await;
                }
                if let Some(link) = cut {
                    link.abort();
                    let _ = link.await;
                }
                if self.deploy_fails {
                    return Err(RemoteError::new(
                        ErrorCode::Validation,
                        "Não ficaram saudáveis: db",
                    ));
                }
                Ok(json!({
                    "commit": "inline",
                    "services": [{ "name": "db", "image": "postgres:16", "state": "running", "health": "healthy" }],
                    "removedImages": 0
                }))
            }
            other => Err(RemoteError::new(
                ErrorCode::Unsupported,
                format!("roteiro sem {}", other.label()),
            )),
        }
    }
}

/// O container da stack como a Engine o mostraria: com a marca que o compose
/// recebido pede. O de outra pasta não é dela.
fn stamped_by(container: &Value, deploy: Option<&StackDeployRequest>) -> Value {
    let mut container = container.clone();
    let from_stack = container["Labels"]["com.docker.compose.project.working_dir"] == "/stacks/sgc";
    let marker = "com.netmonitor.transfer:";
    let id = deploy.and_then(|deploy| match &deploy.source {
        StackSource::Inline { files } => files.first().and_then(|file| {
            let text = file.content.expose();
            let rest = &text[text.find(marker)? + marker.len()..];
            Some(
                rest.trim_start_matches([' ', '\'', '"'])
                    .chars()
                    .take_while(char::is_ascii_digit)
                    .collect::<String>(),
            )
        }),
        StackSource::Git(_) => None,
    });
    if let (true, Some(id)) = (from_stack, id) {
        container["Labels"]["com.netmonitor.transfer"] = json!(id);
    }
    container
}

/// Uma leitura que manda alguns bytes e nunca termina.
fn stalled() -> tokio::io::DuplexStream {
    let (mut writer, reader) = tokio::io::duplex(1024);
    tokio::spawn(async move {
        writer.write_all(VOLUME_BYTES).await.unwrap();
        // Segura a ponta aberta.
        std::future::pending::<()>().await;
        drop(writer);
    });
    reader
}

/// As pontes de um host: entrega o volume da origem e grava o do destino.
struct FakeTunnels {
    seen: Arc<Mutex<Seen>>,
}

#[async_trait]
impl TunnelOpener for FakeTunnels {
    async fn open(&self, _host: &str, _port: u16) -> Result<TunnelStream, RemoteError> {
        Err(RemoteError::new(ErrorCode::Unsupported, "sem banco"))
    }

    async fn open_volume(&self, name: &str) -> Result<TunnelStream, RemoteError> {
        if name != "sgc_pgdata" {
            return Err(RemoteError::new(ErrorCode::NotFound, "volume inexistente"));
        }
        if self.seen.lock().unwrap().stall_volume {
            return Ok(Box::new(tokio::io::join(stalled(), tokio::io::sink())));
        }
        Ok(Box::new(tokio::io::join(VOLUME_BYTES, tokio::io::sink())))
    }

    async fn open_import(
        &self,
        request: &agent_protocol::docker::images::ImageImportRequest,
    ) -> Result<TunnelStream, RemoteError> {
        let (agent_side, ours) = tokio::io::duplex(64 * 1024);
        let (mut reader, mut writer) = tokio::io::split(ours);
        let seen = self.seen.clone();
        let references = request.references.clone();
        tokio::spawn(async move {
            let mut archive = Vec::new();
            reader.read_to_end(&mut archive).await.expect("tar");
            seen.lock().unwrap().loaded.extend(references.clone());
            let report = json!({ "loaded": references, "error": null });
            writer
                .write_all(&serde_json::to_vec(&report).unwrap())
                .await
                .unwrap();
            writer.shutdown().await.unwrap();
        });
        Ok(Box::new(agent_side))
    }

    async fn open_image_save(
        &self,
        _request: &agent_protocol::docker::transfers::ImageSaveRequest,
    ) -> Result<TunnelStream, RemoteError> {
        if self.seen.lock().unwrap().stall_image {
            return Ok(Box::new(tokio::io::join(stalled(), tokio::io::sink())));
        }
        Ok(Box::new(tokio::io::join(VOLUME_BYTES, tokio::io::sink())))
    }

    /// Uma passada do rsync de mentira: a origem manda os bytes e espera o
    /// "ok"; o destino recebe até o fim e responde.
    async fn open_volume_sync(
        &self,
        request: &VolumeSyncRequest,
    ) -> Result<TunnelStream, RemoteError> {
        let (agent_side, ours) = tokio::io::duplex(64 * 1024);
        let (mut reader, mut writer) = tokio::io::split(ours);
        let seen = self.seen.clone();
        let request = request.clone();
        let pass = if request.tolerate_vanished {
            "quente"
        } else {
            "final"
        };
        seen.lock()
            .unwrap()
            .actions
            .push(format!("rsync:{:?}:{}:{pass}", request.role, request.name));
        tokio::spawn(async move {
            match request.role {
                SyncRole::Sender => {
                    writer.write_all(VOLUME_BYTES).await.unwrap();
                    let stall = seen.lock().unwrap().stall_volume;
                    if stall {
                        std::future::pending::<()>().await;
                    }
                    writer.shutdown().await.unwrap();
                    let mut ack = Vec::new();
                    reader.read_to_end(&mut ack).await.unwrap();
                }
                SyncRole::Receiver => {
                    let mut received = Vec::new();
                    reader.read_to_end(&mut received).await.unwrap();
                    let mut labels = request.labels.clone();
                    labels.insert(
                        agent_protocol::docker::transfers::TRANSFER_LABEL.to_string(),
                        request.transfer.to_string(),
                    );
                    seen.lock().unwrap().imports.push((
                        VolumeImportRequest {
                            name: request.name.clone(),
                            labels,
                            replace: false,
                        },
                        received,
                    ));
                    writer.write_all(b"ok").await.unwrap();
                    writer.shutdown().await.unwrap();
                }
            }
        });
        Ok(Box::new(agent_side))
    }

    async fn open_volume_import(
        &self,
        request: &VolumeImportRequest,
    ) -> Result<TunnelStream, RemoteError> {
        let (agent_side, ours) = tokio::io::duplex(64 * 1024);
        let (mut reader, mut writer) = tokio::io::split(ours);
        let seen = self.seen.clone();
        let request = request.clone();
        tokio::spawn(async move {
            let mut received = Vec::new();
            reader.read_to_end(&mut received).await.expect("tar");
            let report = VolumeImportReport {
                bytes: received.len() as u64,
                sha256: hex::encode(Sha256::digest(&received)),
                error: None,
            };
            seen.lock().unwrap().imports.push((request, received));
            writer
                .write_all(&serde_json::to_vec(&report).unwrap())
                .await
                .unwrap();
            writer.shutdown().await.unwrap();
        });
        Ok(Box::new(agent_side))
    }
}

/// Um host da migração, conectado e com Docker e compose.
async fn host(ctx: &AppContext, name: &str, engine: FakeEngine) -> probes::Model {
    host_with_link(ctx, name, engine).await.0
}

/// Como [`host`], devolvendo também o canal: abortá-lo derruba o agente.
async fn host_with_link(
    ctx: &AppContext,
    name: &str,
    engine: FakeEngine,
) -> (probes::Model, tokio::task::JoinHandle<()>) {
    let (probe, _) = enrolled_agent(ctx, name).await;
    let link = connect(ctx, &probe, engine).await;
    (probe, link)
}

/// Conecta (ou reconecta) o agente de `probe`.
async fn connect(
    ctx: &AppContext,
    probe: &probes::Model,
    engine: FakeEngine,
) -> tokio::task::JoinHandle<()> {
    let mut hello = agent_hello(Permission::ALL.to_vec());
    let available = Capability {
        available: true,
        version: Some("29.0.0".into()),
        reason: None,
    };
    hello.docker = available.clone();
    hello.compose = available;
    let seen = engine.seen.clone();
    connect_agent_with(
        ctx,
        probe.clone(),
        hello,
        Arc::new(engine),
        Arc::new(FakeTunnels { seen }),
    )
    .await
}

fn seen() -> Arc<Mutex<Seen>> {
    Arc::new(Mutex::new(Seen::default()))
}

fn actions(seen: &Arc<Mutex<Seen>>) -> String {
    seen.lock().unwrap().actions.join(" | ")
}

async fn start_transfer(request: &TestServer, body: &Value) -> i64 {
    let started = request.post("/api/docker/transfers").json(body).await;
    assert_eq!(started.status_code(), 202, "{}", started.text());
    serde_json::from_str::<Value>(&started.text()).unwrap()["id"]
        .as_i64()
        .unwrap()
}

/// O estado vai ao banco um instante antes de a execução soltar a vez dela
/// (ainda publica e avisa): até lá, a ação seguinte seria recusada ou pulada.
fn settled(id: i64) -> bool {
    !netmonitor_servers::docker::transfers::runner::running_here(id)
}

/// Espera uma migração parada em `status` ganhar um erro.
async fn wait_error(ctx: &AppContext, id: i64, status: &str) -> String {
    for _ in 0..400 {
        let transfer = docker_transfers::Entity::find_by_id(id)
            .one(&ctx.db)
            .await
            .unwrap()
            .expect("migração");
        if let (true, Some(error)) = (transfer.status == status && settled(id), transfer.error) {
            return error;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("a migração {id} não ficou em {status} com erro");
}

async fn wait_status(ctx: &AppContext, id: i64, wanted: &str) -> docker_transfers::Model {
    for _ in 0..400 {
        let transfer = docker_transfers::Entity::find_by_id(id)
            .one(&ctx.db)
            .await
            .unwrap()
            .expect("migração");
        if transfer.status == wanted && settled(id) {
            return transfer;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let transfer = docker_transfers::Entity::find_by_id(id)
        .one(&ctx.db)
        .await
        .unwrap()
        .unwrap();
    panic!(
        "a migração não chegou a {wanted}: {} — {:?}\n{}",
        transfer.status,
        transfer.error,
        transfer.log.unwrap_or_default()
    );
}

fn plan_body(source: &probes::Model, target: &probes::Model) -> Value {
    json!({
        "kind": "project",
        "mode": "move",
        "sourceHost": format!("agent-{}", source.id),
        "sourceRef": "sgc",
        "targetHost": format!("agent-{}", target.id),
    })
}

#[tokio::test]
#[serial]
async fn move_o_projeto_guarda_a_origem_e_remove_de_vez() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let source_seen = Arc::new(Mutex::new(Seen::default()));
        let target_seen = Arc::new(Mutex::new(Seen::default()));
        let source = host(
            &ctx,
            "vps-antiga",
            FakeEngine::with_project(source_seen.clone()),
        )
        .await;
        let target = host(&ctx, "vps-nova", FakeEngine::empty(target_seen.clone())).await;
        session_with_role(&mut request, &ctx, Role::Admin).await;

        let plan = request
            .post("/api/docker/transfers/plan")
            .json(&plan_body(&source, &target))
            .await;
        assert_eq!(plan.status_code(), 200, "{}", plan.text());
        let plan: Value = serde_json::from_str(&plan.text()).unwrap();
        assert_eq!(plan["blocked"], false, "{plan:#}");
        let compose = plan["compose"].as_str().unwrap();
        assert!(compose.contains("postgres:16@sha256:1234"), "{compose}");
        assert!(plan["env"]
            .as_str()
            .unwrap()
            .contains("POSTGRES_PASSWORD=antiga"));

        // O operador troca a senha do destino no .env.
        let mut body = plan_body(&source, &target);
        body["env"] = json!("POSTGRES_PASSWORD=nova\n");
        body["keepUntilCleared"] = json!(false);
        let started = request.post("/api/docker/transfers").json(&body).await;
        assert_eq!(started.status_code(), 202, "{}", started.text());
        let id = serde_json::from_str::<Value>(&started.text()).unwrap()["id"]
            .as_i64()
            .unwrap();

        let transfer = wait_status(&ctx, id, "awaiting_decision").await;
        assert_eq!(transfer.retain_days, Some(7));
        {
            let source_seen = source_seen.lock().unwrap();
            let actions = source_seen.actions.join(" | ");
            assert!(
                actions.contains("db0001:SetRestartPolicy { policy: No }"),
                "{actions}"
            );
            assert!(actions.contains("db0001:Stop"), "{actions}");
        }
        {
            let target_seen = target_seen.lock().unwrap();
            let (import, bytes) = &target_seen.imports[0];
            assert_eq!(import.name, "sgc_pgdata");
            assert_eq!(bytes.as_slice(), VOLUME_BYTES, "o volume chegou inteiro");
            let deploy = &target_seen.deploys[0];
            assert_eq!(deploy.project, "sgc");
            assert!(!deploy.pull);
            assert!(matches!(deploy.source, StackSource::Inline { .. }));
            assert_eq!(
                deploy.env_file.as_ref().map(|env| env.expose().to_string()),
                Some("POSTGRES_PASSWORD=nova\n".to_string())
            );
        }

        // Só uma migração ativa por origem.
        let again = request.post("/api/docker/transfers").json(&body).await;
        assert_eq!(again.status_code(), 409, "{}", again.text());

        let retire = request
            .post(&format!("/api/docker/transfers/{id}/retire-source"))
            .json(&json!({ "keepUntilCleared": true }))
            .await;
        assert_eq!(retire.status_code(), 202, "{}", retire.text());
        let retired = wait_status(&ctx, id, "source_retired").await;
        assert!(retired.retain_until.is_none(), "até o operador limpar");

        // O destino já é a produção: ele volta a receber versão nova. A origem
        // guardada, não.
        let held = netmonitor_servers::docker::transfers::repository::HeldContainers::load(&ctx.db)
            .await
            .unwrap();
        assert_eq!(held.transfer_of(target.id, "x", Some("sgc")), None);
        assert_eq!(held.transfer_of(source.id, "sgc-db-1", None), Some(id));
        let update = request
            .post(&format!(
                "/api/docker/hosts/agent-{}/containers/db0001/update",
                source.id
            ))
            .await;
        assert_eq!(update.status_code(), 409, "{}", update.text());
        assert!(update.text().contains("migração"), "{}", update.text());

        let wrong = request
            .post(&format!("/api/docker/transfers/{id}/remove-source"))
            .json(&json!({ "confirm": "outro", "removeVolumes": true }))
            .await;
        assert_eq!(wrong.status_code(), 422, "{}", wrong.text());
        let remove = request
            .post(&format!("/api/docker/transfers/{id}/remove-source"))
            .json(&json!({ "confirm": "sgc", "removeVolumes": true }))
            .await;
        assert_eq!(remove.status_code(), 202, "{}", remove.text());
        let done = wait_status(&ctx, id, "completed").await;
        assert!(done.finished_at.is_some());
        let actions = source_seen.lock().unwrap().actions.join(" | ");
        assert!(
            actions.contains("db0001:Remove { force: true }"),
            "{actions}"
        );
        assert!(actions.contains("remove-volume:sgc_pgdata"), "{actions}");

        let list = request.get("/api/docker/transfers").await;
        assert_eq!(list.status_code(), 200, "{}", list.text());
        let list: Value = serde_json::from_str(&list.text()).unwrap();
        assert_eq!(list["data"][0]["status"], "completed");
        assert!(
            list["data"][0].get("compose").is_none(),
            "a visão não leva o compose"
        );
        let log = request
            .get(&format!("/api/docker/transfers/{id}/log"))
            .await;
        assert!(log.text().contains("sgc_pgdata copiado"), "{}", log.text());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn falha_no_destino_devolve_a_origem() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let source_seen = Arc::new(Mutex::new(Seen::default()));
        let target_seen = Arc::new(Mutex::new(Seen::default()));
        let source = host(
            &ctx,
            "vps-antiga",
            FakeEngine::with_project(source_seen.clone()),
        )
        .await;
        let mut failing = FakeEngine::empty(target_seen.clone());
        failing.deploy_fails = true;
        let target = host(&ctx, "vps-nova", failing).await;
        session_with_role(&mut request, &ctx, Role::Admin).await;

        let started = request
            .post("/api/docker/transfers")
            .json(&plan_body(&source, &target))
            .await;
        assert_eq!(started.status_code(), 202, "{}", started.text());
        let id = serde_json::from_str::<Value>(&started.text()).unwrap()["id"]
            .as_i64()
            .unwrap();
        let failed = wait_status(&ctx, id, "failed").await;
        assert!(
            failed
                .error
                .as_deref()
                .unwrap_or_default()
                .contains("saudáveis"),
            "{:?}",
            failed.error
        );
        let actions = source_seen.lock().unwrap().actions.join(" | ");
        assert!(
            actions.contains("db0001:SetRestartPolicy { policy: UnlessStopped }"),
            "a política voltou: {actions}"
        );
        assert!(
            actions.ends_with("db0001:Start"),
            "a origem religou: {actions}"
        );
        let target_actions = target_seen.lock().unwrap().actions.join(" | ");
        assert!(
            target_actions.contains("remove-volume:sgc_pgdata"),
            "o volume copiado saiu do destino: {target_actions}"
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn origem_fora_do_ar_na_falha_e_devolvida_quando_o_agente_volta() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let (source_seen, target_seen) = (seen(), seen());
        let (source, link) = host_with_link(
            &ctx,
            "vps-antiga",
            FakeEngine::with_project(source_seen.clone()),
        )
        .await;
        target_seen.lock().unwrap().cut_on_deploy = Some(link);
        let mut failing = FakeEngine::empty(target_seen.clone());
        failing.deploy_fails = true;
        let target = host(&ctx, "vps-nova", failing).await;
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let id = start_transfer(&request, &plan_body(&source, &target)).await;

        let error = wait_error(&ctx, id, "running").await;
        assert!(error.contains("saudáveis"), "{error}");
        assert!(error.contains("ainda não voltou"), "{error}");
        assert!(
            !actions(&target_seen).contains("remove-volume"),
            "sem ver a origem, a cópia do destino fica"
        );

        // O agente volta com o container parado; a rotina termina o serviço.
        let engine = FakeEngine::with_project(source_seen.clone());
        engine
            .running
            .lock()
            .unwrap()
            .insert("db0001".into(), false);
        let _link = connect(&ctx, &source, engine).await;
        let later = chrono::Utc::now() + chrono::Duration::minutes(10);
        netmonitor_servers::docker::transfers::runner::recover_interrupted(&ctx, later)
            .await
            .unwrap();
        let error = wait_error(&ctx, id, "failed").await;
        assert!(error.contains("saudáveis"), "o motivo original: {error}");
        assert!(error.contains("A origem foi devolvida"), "{error}");
        assert!(actions(&source_seen).ends_with("db0001:Start"));
        assert!(actions(&target_seen).contains("remove-volume:sgc_pgdata"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn origem_que_nao_para_nao_e_copiada() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let target_seen = seen();
        let mut stubborn = FakeEngine::with_project(seen());
        stubborn.ignores_stop = true;
        let source = host(&ctx, "vps-antiga", stubborn).await;
        let target = host(&ctx, "vps-nova", FakeEngine::empty(target_seen.clone())).await;
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let id = start_transfer(&request, &plan_body(&source, &target)).await;
        let error = wait_error(&ctx, id, "failed").await;
        assert!(error.contains("continua rodando"), "{error}");
        assert!(target_seen.lock().unwrap().imports.is_empty());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn desfazer_confere_a_origem_antes_de_mexer_no_destino() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let (source_seen, target_seen) = (seen(), seen());
        let source = host(
            &ctx,
            "vps-antiga",
            FakeEngine::with_project(source_seen.clone()),
        )
        .await;
        let target = host(&ctx, "vps-nova", FakeEngine::empty(target_seen.clone())).await;
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let id = start_transfer(&request, &plan_body(&source, &target)).await;
        wait_status(&ctx, id, "awaiting_decision").await;

        // Enquanto a migração está aberta, ninguém recria os containers dela.
        let held = netmonitor_servers::docker::transfers::repository::HeldContainers::load(&ctx.db)
            .await
            .unwrap();
        assert_eq!(held.transfer_of(source.id, "sgc-db-1", None), Some(id));
        assert_eq!(held.transfer_of(target.id, "x", Some("sgc")), Some(id));
        assert_eq!(held.transfer_of(target.id, "x", None), None);

        source_seen.lock().unwrap().gone = true;
        let undo = format!("/api/docker/transfers/{id}/undo");
        assert_eq!(request.post(&undo).await.status_code(), 202);
        let error = wait_error(&ctx, id, "awaiting_decision").await;
        assert!(error.contains("sgc-db-1"), "{error}");
        assert!(
            !actions(&target_seen).contains("remove-volume"),
            "o destino era a única cópia"
        );

        // Recriado com outro id: é achado pelo nome.
        {
            let mut seen = source_seen.lock().unwrap();
            seen.gone = false;
            seen.recreated_as = Some("db0002".into());
        }
        assert_eq!(request.post(&undo).await.status_code(), 202);
        wait_status(&ctx, id, "undone").await;
        let source_actions = actions(&source_seen);
        assert!(source_actions.ends_with("db0002:Start"), "{source_actions}");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn volume_vai_para_o_nome_editado_e_o_nao_copiado_fica_na_origem() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let (source_seen, target_seen) = (seen(), seen());
        let source = host(
            &ctx,
            "vps-antiga",
            FakeEngine::with_project(source_seen.clone()),
        )
        .await;
        let target = host(&ctx, "vps-nova", FakeEngine::empty(target_seen.clone())).await;
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let mut body = plan_body(&source, &target);
        body["compose"] = json!(
            "services:\n  db:\n    image: postgres:16\n    volumes: [\"pgdata:/var/lib/postgresql/data\"]\n\
             volumes:\n  pgdata:\n    name: dados-do-sgc\n"
        );
        let id = start_transfer(&request, &body).await;
        let transfer = wait_status(&ctx, id, "awaiting_decision").await;
        assert_eq!(
            target_seen.lock().unwrap().imports[0].0.name,
            "dados-do-sgc"
        );

        // Como numa migração de antes do registro do que foi copiado.
        let mut spec: Value = serde_json::from_str(&transfer.spec).unwrap();
        assert_eq!(spec["volumes"][0]["copied"], true);
        spec["volumes"][0].as_object_mut().unwrap().remove("copied");
        let mut active = transfer.into_active_model();
        active.spec = Set(spec.to_string());
        active.update(&ctx.db).await.unwrap();

        let retire = request
            .post(&format!("/api/docker/transfers/{id}/retire-source"))
            .json(&json!({ "keepUntilCleared": true }))
            .await;
        assert_eq!(retire.status_code(), 202, "{}", retire.text());
        wait_status(&ctx, id, "source_retired").await;
        let remove = request
            .post(&format!("/api/docker/transfers/{id}/remove-source"))
            .json(&json!({ "confirm": "sgc", "removeVolumes": true }))
            .await;
        assert_eq!(remove.status_code(), 202, "{}", remove.text());
        wait_status(&ctx, id, "completed").await;
        let source_actions = actions(&source_seen);
        assert!(source_actions.contains("db0001:Remove"), "{source_actions}");
        assert!(!source_actions.contains("remove-volume"), "{source_actions}");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn desfazer_tira_o_destino_e_religa_a_origem() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let source_seen = Arc::new(Mutex::new(Seen::default()));
        let source = host(
            &ctx,
            "vps-antiga",
            FakeEngine::with_project(source_seen.clone()),
        )
        .await;
        let target_seen = seen();
        target_seen.lock().unwrap().keeps_dir = true;
        let target = host(&ctx, "vps-nova", FakeEngine::empty(target_seen.clone())).await;
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let started = request
            .post("/api/docker/transfers")
            .json(&plan_body(&source, &target))
            .await;
        let id = serde_json::from_str::<Value>(&started.text()).unwrap()["id"]
            .as_i64()
            .unwrap();
        wait_status(&ctx, id, "awaiting_decision").await;

        // Remover de vez só depois de derrubar.
        let early = request
            .post(&format!("/api/docker/transfers/{id}/remove-source"))
            .json(&json!({ "confirm": "sgc" }))
            .await;
        assert_eq!(early.status_code(), 409, "{}", early.text());

        let undo = request
            .post(&format!("/api/docker/transfers/{id}/undo"))
            .await;
        assert_eq!(undo.status_code(), 202, "{}", undo.text());
        // A pasta que o agente não apagou é dita, e não segura o desfecho.
        let done = wait_status(&ctx, id, "undone").await;
        assert!(
            done.error
                .unwrap_or_default()
                .contains(".env, com as senhas): não há prova"),
            "o aviso diz o que ficou e por quê"
        );
        assert!(actions(&target_seen).contains(&format!("discard-stack:sgc:{id}")));
        assert!(actions(&source_seen).ends_with("db0001:Start"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn so_o_administrador_migra_e_ve_os_arquivos() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session_with_role(&mut request, &ctx, Role::Operator).await;
        let list = request.get("/api/docker/transfers").await;
        assert_eq!(list.status_code(), 200, "{}", list.text());
        let plan = request
            .post("/api/docker/transfers/plan")
            .json(&json!({
                "kind": "project", "mode": "move", "sourceHost": "agent-1",
                "sourceRef": "sgc", "targetHost": "agent-2"
            }))
            .await;
        assert_eq!(plan.status_code(), 403, "{}", plan.text());
        let files = request.get("/api/docker/transfers/1/files").await;
        assert_eq!(files.status_code(), 403, "{}", files.text());
        assert_eq!(abort(&request, 1).await.0, 403, "cancelar também");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn origem_fora_do_ar_e_nome_invalido_sao_recusados() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let offline = request
            .post("/api/docker/transfers/plan")
            .json(&json!({
                "kind": "project", "mode": "move", "sourceHost": "agent-999",
                "sourceRef": "sgc", "targetHost": "agent-998"
            }))
            .await;
        assert_eq!(offline.status_code(), 503, "{}", offline.text());
        let invalid = request
            .post("/api/docker/transfers/plan")
            .json(&json!({
                "kind": "project", "mode": "move", "sourceHost": "agent-999",
                "sourceRef": "sgc", "targetHost": "agent-998", "targetProject": "Nome Ruim"
            }))
            .await;
        assert_eq!(invalid.status_code(), 422, "{}", invalid.text());
        let missing = request.get("/api/docker/transfers/4242").await;
        assert_eq!(missing.status_code(), 404, "{}", missing.text());
    })
    .await;
}

/// Um alvo de deploy de `application` que publica `project` em `probe`.
async fn deploy_target(
    ctx: &AppContext,
    application: i64,
    name: &str,
    probe: i64,
    project: &str,
) -> i64 {
    deploy_targets::ActiveModel {
        application_id: Set(application),
        name: Set(name.into()),
        probe_id: Set(Some(probe)),
        project: Set(project.into()),
        reference: Set("main".into()),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .expect("alvo")
    .id
}

async fn deploy_application(ctx: &AppContext) -> i64 {
    deploy_applications::ActiveModel {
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
    .expect("aplicação")
    .id
}

/// Onde o alvo publica agora: `(servidor, projeto)`.
async fn publishes_to(ctx: &AppContext, target: i64) -> (Option<i64>, String) {
    let target = deploy_targets::Entity::find_by_id(target)
        .one(&ctx.db)
        .await
        .unwrap()
        .expect("alvo");
    (target.probe_id, target.project)
}

#[tokio::test]
#[serial]
async fn desfazer_o_clone_nao_leva_a_homologacao_para_a_producao() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let source = host(&ctx, "vps-antiga", FakeEngine::with_project(seen())).await;
        let target = host(&ctx, "vps-nova", FakeEngine::empty(seen())).await;
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let application = deploy_application(&ctx).await;
        let production = deploy_target(&ctx, application, "Produção", source.id, "sgc").await;
        let mut body = plan_body(&source, &target);
        body["mode"] = json!("clone");
        body["targetProject"] = json!("sgc-hml");
        let id = start_transfer(&request, &body).await;
        wait_status(&ctx, id, "awaiting_decision").await;

        // O operador cria um alvo para o clone, sem apontar nada pela migração.
        let staging = deploy_target(&ctx, application, "Homologação", target.id, "sgc-hml").await;
        let undo = request
            .post(&format!("/api/docker/transfers/{id}/undo"))
            .await;
        assert_eq!(undo.status_code(), 202, "{}", undo.text());
        wait_status(&ctx, id, "undone").await;
        assert_eq!(
            publishes_to(&ctx, staging).await,
            (Some(target.id), "sgc-hml".to_string()),
            "a homologação não vai para a produção"
        );
        assert_eq!(
            publishes_to(&ctx, production).await,
            (Some(source.id), "sgc".to_string())
        );
        let log = request
            .get(&format!("/api/docker/transfers/{id}/log"))
            .await
            .text();
        assert!(log.contains("Homologação"), "o operador é avisado: {log}");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn monitores_da_origem_passam_para_o_destino() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let source = host(
            &ctx,
            "vps-antiga",
            FakeEngine::with_project(Arc::new(Mutex::new(Seen::default()))),
        )
        .await;
        let target = host(
            &ctx,
            "vps-nova",
            FakeEngine::empty(Arc::new(Mutex::new(Seen::default()))),
        )
        .await;
        let now = chrono::Utc::now();
        let monitor = monitors::ActiveModel {
            probe_id: Set(Some(source.id)),
            r#type: Set("container".into()),
            name: Set("Banco do SGC".into()),
            configuration: Set(json!({ "container": "sgc-db-1", "requireHealthy": true })),
            interval_seconds: Set(60),
            timeout_seconds: Set(10),
            retry_count: Set(1),
            enabled: Set(true),
            status: Set("up".into()),
            created_at: Set(now.into()),
            updated_at: Set(now.into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .expect("monitor");
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let application = deploy_application(&ctx).await;
        let production = deploy_target(&ctx, application, "Produção", source.id, "sgc").await;

        let mut body = plan_body(&source, &target);
        body["targetProject"] = json!("sgc-novo");
        let started = request.post("/api/docker/transfers").json(&body).await;
        assert_eq!(started.status_code(), 202, "{}", started.text());
        let id = serde_json::from_str::<Value>(&started.text()).unwrap()["id"]
            .as_i64()
            .unwrap();

        wait_status(&ctx, id, "awaiting_decision").await;

        let followers = request
            .get(&format!("/api/docker/transfers/{id}/followers"))
            .await;
        assert_eq!(followers.status_code(), 200, "{}", followers.text());
        let followers: Value = serde_json::from_str(&followers.text()).unwrap();
        assert_eq!(followers["monitors"][0]["targetContainer"], "sgc-novo-db-1");

        let moved = request
            .post(&format!("/api/docker/transfers/{id}/repoint"))
            .await;
        assert_eq!(moved.status_code(), 200, "{}", moved.text());
        let monitor = monitors::Entity::find_by_id(monitor.id)
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(monitor.probe_id, Some(target.id));
        assert_eq!(monitor.configuration["container"], "sgc-novo-db-1");
        assert_eq!(
            monitor.configuration["requireHealthy"], true,
            "o resto fica"
        );

        let after = request
            .get(&format!("/api/docker/transfers/{id}/followers"))
            .await;
        let after: Value = serde_json::from_str(&after.text()).unwrap();
        assert!(after["monitors"].as_array().unwrap().is_empty());
        assert_eq!(
            publishes_to(&ctx, production).await,
            (Some(target.id), "sgc-novo".to_string())
        );

        // Um monitor que o operador criou para o destino não é da migração.
        let mut own = monitor.clone().into_active_model();
        own.id = sea_orm::ActiveValue::NotSet;
        own.name = Set("Banco novo".into());
        let own = own.insert(&ctx.db).await.expect("monitor do destino");

        // Desfeita a migração, o monitor volta com a origem.
        let undo = request
            .post(&format!("/api/docker/transfers/{id}/undo"))
            .await;
        assert_eq!(undo.status_code(), 202, "{}", undo.text());
        wait_status(&ctx, id, "undone").await;
        let monitor = monitors::Entity::find_by_id(monitor.id)
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(monitor.probe_id, Some(source.id));
        assert_eq!(monitor.configuration["container"], "sgc-db-1");
        assert_eq!(
            publishes_to(&ctx, production).await,
            (Some(source.id), "sgc".to_string())
        );
        let own = monitors::Entity::find_by_id(own.id)
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(own.probe_id, Some(target.id), "o dele fica onde está");
    })
    .await;
}

/// Muda o horário (e, se pedido, o destino) de uma agendada direto no
/// banco, como se o tempo tivesse passado.
async fn reschedule(ctx: &AppContext, id: i64, minutes_ago: i64, target: Option<&str>) {
    let transfer = docker_transfers::Entity::find_by_id(id)
        .one(&ctx.db)
        .await
        .unwrap()
        .unwrap();
    let mut active = transfer.into_active_model();
    active.scheduled_for = Set(Some(
        (chrono::Utc::now() - chrono::Duration::minutes(minutes_ago)).into(),
    ));
    if let Some(target) = target {
        active.target_host_key = Set(target.to_string());
    }
    active.update(&ctx.db).await.unwrap();
}

#[tokio::test]
#[serial]
async fn agendada_comeca_no_horario_e_pode_ser_cancelada() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let source = host(
            &ctx,
            "vps-antiga",
            FakeEngine::with_project(Arc::new(Mutex::new(Seen::default()))),
        )
        .await;
        let target = host(
            &ctx,
            "vps-nova",
            FakeEngine::empty(Arc::new(Mutex::new(Seen::default()))),
        )
        .await;
        session_with_role(&mut request, &ctx, Role::Admin).await;

        let mut body = plan_body(&source, &target);
        body["scheduledFor"] =
            json!((chrono::Utc::now() - chrono::Duration::hours(1)).to_rfc3339());
        let past = request.post("/api/docker/transfers").json(&body).await;
        assert_eq!(past.status_code(), 422, "{}", past.text());

        body["scheduledFor"] =
            json!((chrono::Utc::now() + chrono::Duration::hours(2)).to_rfc3339());
        let scheduled = request.post("/api/docker/transfers").json(&body).await;
        assert_eq!(scheduled.status_code(), 202, "{}", scheduled.text());
        let view: Value = serde_json::from_str(&scheduled.text()).unwrap();
        assert_eq!(view["status"], "scheduled");
        assert!(view["scheduledFor"].is_string());
        assert!(view["startedAt"].is_null(), "não começou");
        let id = view["id"].as_i64().unwrap();

        // Sem destino no ar, os monitores não têm para onde ir.
        let early = request
            .post(&format!("/api/docker/transfers/{id}/repoint"))
            .await;
        assert_eq!(early.status_code(), 409, "{}", early.text());

        // Antes do horário, a rotina não mexe nela.
        netmonitor_servers::docker::transfers::runner::begin_due(&ctx)
            .await
            .unwrap();
        wait_status(&ctx, id, "scheduled").await;

        // Outra migração da mesma origem espera esta terminar.
        body["scheduledFor"] = Value::Null;
        let busy = request.post("/api/docker/transfers").json(&body).await;
        assert_eq!(busy.status_code(), 409, "{}", busy.text());

        reschedule(&ctx, id, 1, None).await;
        netmonitor_servers::docker::transfers::runner::begin_due(&ctx)
            .await
            .unwrap();
        let begun = wait_status(&ctx, id, "awaiting_decision").await;
        assert!(begun.started_at.is_some());

        // Cancelar só cabe antes de começar.
        let late = request
            .post(&format!("/api/docker/transfers/{id}/cancel"))
            .await;
        assert_eq!(late.status_code(), 409, "{}", late.text());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn agendada_espera_a_tolerancia_e_desiste_avisando() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let source = host(
            &ctx,
            "vps-antiga",
            FakeEngine::with_project(Arc::new(Mutex::new(Seen::default()))),
        )
        .await;
        let target = host(
            &ctx,
            "vps-nova",
            FakeEngine::empty(Arc::new(Mutex::new(Seen::default()))),
        )
        .await;
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let mut body = plan_body(&source, &target);
        body["scheduledFor"] =
            json!((chrono::Utc::now() + chrono::Duration::hours(2)).to_rfc3339());
        let scheduled = request.post("/api/docker/transfers").json(&body).await;
        let id = serde_json::from_str::<Value>(&scheduled.text()).unwrap()["id"]
            .as_i64()
            .unwrap();

        // O destino sumiu: dentro da tolerância, ela espera dizendo por quê.
        reschedule(&ctx, id, 5, Some("agent-999999")).await;
        netmonitor_servers::docker::transfers::runner::begin_due(&ctx)
            .await
            .unwrap();
        let waiting = wait_status(&ctx, id, "scheduled").await;
        assert!(
            waiting
                .error
                .as_deref()
                .unwrap_or_default()
                .starts_with("Esperando para começar"),
            "{:?}",
            waiting.error
        );

        // Passada a tolerância, desiste sem mexer em nada.
        reschedule(&ctx, id, 31, None).await;
        netmonitor_servers::docker::transfers::runner::begin_due(&ctx)
            .await
            .unwrap();
        let failed = wait_status(&ctx, id, "failed").await;
        assert!(
            failed
                .error
                .as_deref()
                .unwrap_or_default()
                .contains("Não começou no horário"),
            "{:?}",
            failed.error
        );

        // Uma nova agendada pode ser cancelada.
        let fresh = request.post("/api/docker/transfers").json(&body).await;
        assert_eq!(fresh.status_code(), 202, "{}", fresh.text());
        let fresh = serde_json::from_str::<Value>(&fresh.text()).unwrap()["id"]
            .as_i64()
            .unwrap();
        let cancel = request
            .post(&format!("/api/docker/transfers/{fresh}/cancel"))
            .await;
        assert_eq!(cancel.status_code(), 202, "{}", cancel.text());
        wait_status(&ctx, fresh, "cancelled").await;
    })
    .await;
}

#[tokio::test]
#[serial]
async fn rsync_em_duas_passadas_para_a_origem_so_na_diferenca() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        // Os sistemas de arquivos do auxiliar, um por arquitetura (qualquer
        // tar serve aqui; o conteúdo diferente dá tags diferentes).
        let rootfs = std::env::temp_dir().join(format!(
            "nm-teste-rsync-rootfs-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&rootfs).unwrap();
        for (arch, mark) in [(std::env::consts::ARCH, b'x'), ("aarch64-teste", b'y')] {
            let mut tar = vec![0_u8; 4096];
            tar[0] = mark;
            std::fs::write(rootfs.join(format!("{arch}.tar")), &tar).unwrap();
        }
        let _env = RestoreEnv::set("RSYNC_ROOTFS_DIR", &rootfs);

        let source_seen = Arc::new(Mutex::new(Seen::default()));
        let target_seen = Arc::new(Mutex::new(Seen::default()));
        let source = host(
            &ctx,
            "vps-antiga",
            FakeEngine::with_project(source_seen.clone()),
        )
        .await;
        // O destino é de outra arquitetura: ele recebe a imagem dela.
        let mut other_arch = FakeEngine::empty(target_seen.clone());
        other_arch.arch = "aarch64-teste";
        let target = host(&ctx, "vps-nova", other_arch).await;
        session_with_role(&mut request, &ctx, Role::Admin).await;

        let mut body = plan_body(&source, &target);
        body["copyMethod"] = json!("rsync");
        let plan = request.post("/api/docker/transfers/plan").json(&body).await;
        assert_eq!(plan.status_code(), 200, "{}", plan.text());
        let plan: Value = serde_json::from_str(&plan.text()).unwrap();
        assert_eq!(plan["blocked"], false, "{plan:#}");
        assert_eq!(plan["spec"]["volumes"][0]["sizeBytes"], 1_048_576);
        let titles: Vec<&str> = plan["checks"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|check| check["title"].as_str())
            .collect();
        assert!(
            titles.iter().any(|title| title.contains("pelo rsync")),
            "{titles:?}"
        );

        // Um destino de arquitetura que a central não traz: o rsync bloqueia.
        let exotic_seen = Arc::new(Mutex::new(Seen::default()));
        let mut exotic = FakeEngine::empty(exotic_seen);
        exotic.arch = "mips64";
        let exotic = host(&ctx, "vps-mips", exotic).await;
        let mut blocked = plan_body(&source, &exotic);
        blocked["copyMethod"] = json!("rsync");
        let blocked = request
            .post("/api/docker/transfers/plan")
            .json(&blocked)
            .await;
        let blocked: Value = serde_json::from_str(&blocked.text()).unwrap();
        assert_eq!(blocked["blocked"], true, "{blocked:#}");

        // No Clonar não há parada a encurtar: o rsync é recusado.
        let mut clone = body.clone();
        clone["mode"] = json!("clone");
        let refused = request
            .post("/api/docker/transfers/plan")
            .json(&clone)
            .await;
        assert_eq!(refused.status_code(), 422, "{}", refused.text());

        let started = request.post("/api/docker/transfers").json(&body).await;
        assert_eq!(started.status_code(), 202, "{}", started.text());
        let id = serde_json::from_str::<Value>(&started.text()).unwrap()["id"]
            .as_i64()
            .unwrap();
        let done = wait_status(&ctx, id, "awaiting_decision").await;
        assert_eq!(done.copy_method, "rsync");

        let actions = source_seen.lock().unwrap().actions.clone();
        let position = |wanted: &str| {
            actions
                .iter()
                .position(|action| action.starts_with(wanted))
                .unwrap_or_else(|| panic!("sem {wanted}: {actions:?}"))
        };
        let hot = position("rsync:Sender:sgc_pgdata:quente");
        let stop = position("db0001:Stop");
        let last = position("rsync:Sender:sgc_pgdata:final");
        assert!(
            hot < stop && stop < last,
            "quente, parada, diferença: {actions:?}"
        );

        {
            let target_seen = target_seen.lock().unwrap();
            assert_eq!(target_seen.imports.len(), 2, "duas passadas no destino");
            assert!(target_seen
                .imports
                .iter()
                .all(|(_, bytes)| bytes == VOLUME_BYTES));
            let target_image = target_seen.loaded[0].clone();
            let source_image = source_seen.lock().unwrap().loaded[0].clone();
            assert!(target_image.starts_with("netmonitor-rsync:"));
            assert!(source_image.starts_with("netmonitor-rsync:"));
            assert_ne!(
                target_image, source_image,
                "cada lado com a imagem da arquitetura dele"
            );
        }
        let log = request
            .get(&format!("/api/docker/transfers/{id}/log"))
            .await;
        assert!(log.text().contains("Cópia quente"), "{}", log.text());
        assert!(log.text().contains("Só a diferença"), "{}", log.text());
        let _ = std::fs::remove_dir_all(&rootfs);
    })
    .await;
}

/// `docker` no host do teste (só nos testes de verdade, ignorados).
fn docker_cli(args: &[&str]) -> String {
    let output = std::process::Command::new("docker")
        .args(args)
        .output()
        .expect("docker");
    String::from_utf8_lossy(&output.stdout).to_string()
}

/// Põe uma variável de ambiente e devolve o valor anterior ao sair — mesmo
/// quando o teste falha —, para não vazar para os testes seguintes.
struct RestoreEnv(&'static str, Option<std::ffi::OsString>);

impl RestoreEnv {
    fn set(name: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
        let previous = std::env::var_os(name);
        std::env::set_var(name, value);
        Self(name, previous)
    }
}

impl Drop for RestoreEnv {
    fn drop(&mut self) {
        match self.1.take() {
            Some(value) => std::env::set_var(self.0, value),
            None => std::env::remove_var(self.0),
        }
    }
}

/// Apaga os volumes do teste ao sair, mesmo quando uma conferência falha.
struct TestVolumes(Vec<String>);

impl Drop for TestVolumes {
    fn drop(&mut self) {
        for volume in &self.0 {
            for _ in 0..20 {
                let out = docker_cli(&["volume", "rm", "-f", volume]);
                let listed = docker_cli(&[
                    "volume",
                    "ls",
                    "-q",
                    "--filter",
                    &format!("name=^{volume}$"),
                ]);
                if out.trim() == volume.as_str() || listed.trim().is_empty() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(250));
            }
        }
    }
}

/// Um agente de verdade sobre a Engine local, com a política dada.
async fn real_agent(ctx: &AppContext, name: &str) -> probes::Model {
    use netmonitor_nucleo::services::agent_runtime::tunnel::LocalTunnelOpener;
    use netmonitor_nucleo::services::agents::policy::Policy;
    let (probe, _) = enrolled_agent(ctx, name).await;
    let policy = Policy::from_permissions(Permission::ALL);
    let mut hello = agent_hello(policy.permissions());
    let available = Capability {
        available: true,
        version: Some("real".into()),
        reason: None,
    };
    hello.docker = available.clone();
    hello.compose = available;
    connect_agent_with(
        ctx,
        probe.clone(),
        hello,
        Arc::new(super::agent_harness::NoCommands),
        Arc::new(
            LocalTunnelOpener::new(policy, Vec::new())
                .with_docker(Arc::new(netmonitor_servers::agent_host::LocalHostDocker)),
        ),
    )
    .await;
    probe
}

/// O rsync em duas passadas de ponta a ponta na Engine de verdade: dois
/// agentes, as pontes do canal e a central no meio. Precisa de Docker e de
/// `RSYNC_ROOTFS_DIR`: `cargo test --test mod rsync_de_verdade -- --ignored`.
#[tokio::test]
#[serial]
#[ignore = "precisa da Docker Engine local e de RSYNC_ROOTFS_DIR"]
async fn rsync_de_verdade_pelas_pontes_do_canal() {
    use netmonitor_servers::docker::{
        hosts::{self, HostKey},
        transfers::{relay, rsync_image, VolumeCopy},
    };
    request_with_config::<App, _, _>(RequestConfig::default(), |_request, ctx| async move {
        let source_probe = real_agent(&ctx, "origem-real").await;
        let target_probe = real_agent(&ctx, "destino-real").await;
        let source = hosts::resolve(&ctx, HostKey::agent(source_probe.id)).expect("origem");
        let target = hosts::resolve(&ctx, HostKey::agent(target_probe.id)).expect("destino");
        let image = rsync_image::available(std::env::consts::ARCH).expect("RSYNC_ROOTFS_DIR");
        rsync_image::ensure_on(&target, &image).await.expect("imagem");

        let suffix = uuid::Uuid::new_v4().simple().to_string();
        let from = format!("nm-teste-ponte-origem-{suffix}");
        let to = format!("nm-teste-ponte-destino-{suffix}");
        let partial = format!("nm-teste-ponte-parcial-{suffix}");
        let _cleanup = TestVolumes(vec![from.clone(), to.clone(), partial.clone()]);
        docker_cli(&["volume", "create", &from]);
        let write = "mkdir -p /v/d && echo oi > /v/a && echo x > /v/d/b                      && head -c 2000000 /dev/urandom > /v/big && chown 999:999 /v/a";
        docker_cli(&["run", "--rm", "-v", &format!("{from}:/v"), "alpine:latest", "sh", "-c", write]);
        let copy = VolumeCopy {
            key: "dados".into(),
            source: from.clone(),
            target: to.clone(),
            labels: std::collections::BTreeMap::new(),
            services: Vec::new(),
            size_bytes: None,
            copied: None,
        };
        for hot in [true, false] {
            if !hot {
                docker_cli(&[
                    "run", "--rm", "-v", &format!("{from}:/v"), "alpine:latest", "sh", "-c",
                    "echo novo > /v/novo && rm /v/d/b",
                ]);
            }
            let moved = tokio::time::timeout(
                Duration::from_secs(120),
                relay::sync_volume(
                    source.transfers.as_ref(),
                    target.transfers.as_ref(),
                    &relay::SyncPass {
                        transfer: 77,
                        source_image: &image.reference,
                        target_image: &image.reference,
                        copy: &copy,
                        hot,
                    },
                    &CancellationToken::new(),
                    &|_| {},
                ),
            )
            .await
            .expect("a passada não travou")
            .expect("a passada terminou bem");
            assert!(moved > 0);
        }
        let list = |volume: &str| {
            docker_cli(&[
                "run", "--rm", "-v", &format!("{volume}:/v"), "alpine:latest", "sh", "-c",
                "cd /v && find . | sort | while read f; do stat -c '%n %u %s' \"$f\"; done",
            ])
        };
        let (expected, got) = (list(&from), list(&to));
        // Uma passada interrompida no meio (a central caindo): os auxiliares
        // saem dos dois hosts, e o volume parcial do destino leva a marca da
        // migração — é ela que autoriza a limpeza depois.
        docker_cli(&[
            "run", "--rm", "-v", &format!("{from}:/v"), "alpine:latest", "sh", "-c",
            "head -c 300000000 /dev/zero > /v/enorme",
        ]);
        let partial_copy = VolumeCopy {
            target: partial.clone(),
            ..copy.clone()
        };
        // A central cai quando o volume parcial já existe e os dados já
        // passam — não num tempo fixo, que a Engine carregada não cumpre.
        let started = {
            let partial = partial.clone();
            async move {
                loop {
                    let partial = partial.clone();
                    let exists = tokio::task::spawn_blocking(move || {
                        !docker_cli(&["volume", "ls", "-q", "--filter", &format!("name=^{partial}$")])
                            .trim()
                            .is_empty()
                    })
                    .await
                    .unwrap();
                    if exists {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        };
        let pass = relay::SyncPass {
            transfer: 78,
            source_image: &image.reference,
            target_image: &image.reference,
            copy: &partial_copy,
            hot: true,
        };
        let never = CancellationToken::new();
        tokio::select! {
            finished = relay::sync_volume(
                source.transfers.as_ref(),
                target.transfers.as_ref(),
                &pass,
                &never,
                &|_| {},
            ) => panic!("a passada terminou antes da queda: {finished:?}"),
            waited = tokio::time::timeout(Duration::from_secs(120), started) => {
                waited.expect("o volume parcial não apareceu");
            }
        }
        let mut helpers = String::new();
        // A Engine carregada (a suíte inteira rodando) pode levar o seu tempo.
        for _ in 0..240 {
            helpers = docker_cli(&["ps", "-a", "--filter", "name=netmonitor-rsync", "-q"]);
            if helpers.trim().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        assert!(helpers.trim().is_empty(), "auxiliares ficaram: {helpers}");
        let mark = docker_cli(&[
            "volume", "inspect", "-f",
            "{{index .Labels \"com.netmonitor.transfer\"}}", &partial,
        ]);
        assert_eq!(mark.trim(), "78", "o parcial é da migração 78");
        assert_eq!(got, expected);
        assert!(got.contains("./novo "), "{got}");
        assert!(!got.contains("./d/b "), "{got}");
        assert!(got.contains("./a 999 "), "{got}");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn agente_que_cai_no_horario_faz_a_agendada_esperar() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let source = host(
            &ctx,
            "vps-antiga",
            FakeEngine::with_project(Arc::new(Mutex::new(Seen::default()))),
        )
        .await;
        let (target, link) = host_with_link(
            &ctx,
            "vps-nova",
            FakeEngine::empty(Arc::new(Mutex::new(Seen::default()))),
        )
        .await;
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let mut body = plan_body(&source, &target);
        body["scheduledFor"] =
            json!((chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339());
        let scheduled = request.post("/api/docker/transfers").json(&body).await;
        let id = serde_json::from_str::<Value>(&scheduled.text()).unwrap()["id"]
            .as_i64()
            .unwrap();

        // O agente do destino cai antes do horário.
        link.abort();
        for _ in 0..40 {
            if netmonitor_core::agents::hub::AgentHub::from_context(&ctx)
                .unwrap()
                .get(target.id)
                .is_none()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        reschedule(&ctx, id, 2, None).await;
        netmonitor_servers::docker::transfers::runner::begin_due(&ctx)
            .await
            .unwrap();
        let waiting = wait_status(&ctx, id, "scheduled").await;
        let reason = waiting.error.unwrap_or_default();
        assert!(reason.starts_with("Esperando para começar"), "{reason}");
        assert!(waiting.started_at.is_none(), "nada começou");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn recuperacao_so_toca_a_migracao_sem_sinal_de_vida() {
    use netmonitor_servers::docker::transfers::{
        repository::{self, NewTransfer},
        CopyMethod, TransferKind, TransferMode, TransferSpec,
    };
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let source_seen = Arc::new(Mutex::new(Seen::default()));
        let source = host(
            &ctx,
            "vps-antiga",
            FakeEngine::with_project(source_seen.clone()),
        )
        .await;
        let target = host(
            &ctx,
            "vps-nova",
            FakeEngine::empty(Arc::new(Mutex::new(Seen::default()))),
        )
        .await;
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let plan = request
            .post("/api/docker/transfers/plan")
            .json(&plan_body(&source, &target))
            .await;
        let plan: Value = serde_json::from_str(&plan.text()).unwrap();
        let spec: TransferSpec = serde_json::from_value(plan["spec"].clone()).unwrap();
        let new = |reference: &str| NewTransfer {
            kind: TransferKind::Project,
            mode: TransferMode::Move,
            source_host_key: format!("agent-{}", source.id),
            source_host_name: "vps-antiga".into(),
            source_ref: reference.to_string(),
            target_host_key: format!("agent-{}", target.id),
            target_host_name: "vps-nova".into(),
            target_project: reference.to_string(),
            spec: spec.clone(),
            compose: plan["compose"].as_str().unwrap().to_string(),
            env: String::new(),
            retain_days: Some(7),
            created_by: None,
            copy_method: CopyMethod::Direct,
            scheduled_for: None,
        };
        // A migração já tinha parado a origem (modo Mover) quando o processo
        // caiu.
        let stop = request
            .post(&format!(
                "/api/docker/hosts/agent-{}/containers/db0001/stop",
                source.id
            ))
            .await;
        assert_eq!(stop.status_code(), 200, "{}", stop.text());
        let stale = repository::create(&ctx.db, new("sgc")).await.unwrap();
        let alive = repository::create(&ctx.db, new("outro")).await.unwrap();
        // A primeira parou de dar sinal de vida há 10 minutos.
        let mut old = stale.clone().into_active_model();
        old.updated_at = Set((chrono::Utc::now() - chrono::Duration::minutes(10)).into());
        old.update(&ctx.db).await.unwrap();

        netmonitor_servers::docker::transfers::runner::recover_interrupted(
            &ctx,
            // Passou a suspeita sobre o agente que acabou de conectar, e a
            // outra ainda não está velha.
            chrono::Utc::now() + chrono::Duration::seconds(150),
        )
        .await
        .unwrap();

        let failed = wait_status(&ctx, stale.id, "failed").await;
        assert!(
            failed
                .error
                .unwrap_or_default()
                .contains("sem sinal de vida"),
            "o motivo diz o que houve"
        );
        let actions = source_seen.lock().unwrap().actions.join(" | ");
        assert!(
            actions.contains("db0001:SetRestartPolicy { policy: UnlessStopped }"),
            "{actions}"
        );
        assert!(
            actions.ends_with("db0001:Start"),
            "a origem voltou: {actions}"
        );
        // A que segue viva (sinal recente) não é tocada.
        wait_status(&ctx, alive.id, "running").await;
    })
    .await;
}

#[tokio::test]
#[serial]
async fn derrubar_que_falha_no_clonar_devolve_a_origem() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let source_seen = seen();
        let mut stubborn = FakeEngine::with_project(source_seen.clone());
        stubborn.ignores_stop = true;
        let source = host(&ctx, "vps-antiga", stubborn).await;
        let target = host(&ctx, "vps-nova", FakeEngine::empty(seen())).await;
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let mut body = plan_body(&source, &target);
        body["mode"] = json!("clone");
        let id = start_transfer(&request, &body).await;
        wait_status(&ctx, id, "awaiting_decision").await;
        assert_eq!(actions(&source_seen), "", "clonar não toca a origem");

        let retire = request
            .post(&format!("/api/docker/transfers/{id}/retire-source"))
            .json(&json!({}))
            .await;
        assert_eq!(retire.status_code(), 202, "{}", retire.text());
        let error = wait_error(&ctx, id, "awaiting_decision").await;
        assert!(error.contains("continua rodando"), "{error}");
        assert!(
            actions(&source_seen).ends_with("db0001:SetRestartPolicy { policy: UnlessStopped }"),
            "a política de reinício voltou: {}",
            actions(&source_seen)
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn dois_pedidos_iguais_ao_mesmo_tempo_viram_uma_migracao() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let source = host(&ctx, "vps-antiga", FakeEngine::with_project(seen())).await;
        let target = host(&ctx, "vps-nova", FakeEngine::empty(seen())).await;
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let mut body = plan_body(&source, &target);
        body["scheduledFor"] =
            json!((chrono::Utc::now() + chrono::Duration::hours(2)).to_rfc3339());
        let send = || async { request.post("/api/docker/transfers").json(&body).await };
        let (a, b, c) = tokio::join!(send(), send(), send());
        let mut codes = [a, b, c].map(|response| response.status_code().as_u16());
        codes.sort_unstable();
        assert_eq!(codes, [202, 409, 409]);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn origem_que_recebe_imagem_nova_nao_migra() {
    use netmonitor_servers::image_updates::{
        runs::{self, NewRun},
        RunStatus, RunTrigger,
    };
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let source = host(&ctx, "vps-antiga", FakeEngine::with_project(seen())).await;
        let target = host(&ctx, "vps-nova", FakeEngine::empty(seen())).await;
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let created = runs::create(
            &ctx.db,
            &[NewRun {
                probe_id: source.id,
                container_name: "sgc-db-1".into(),
                project: Some("sgc".into()),
                image: "postgres:16".into(),
                trigger: RunTrigger::Manual,
                status: RunStatus::Queued,
                batch_id: None,
                position: 0,
                from_image_id: None,
                from_digest: None,
                expected_digest: None,
                revert_to: None,
                requested_by: None,
                github_repository: None,
                github_ref: None,
                commit_sha: None,
                not_before: None,
            }],
        )
        .await
        .unwrap();
        runs::claim(&ctx.db, created[0].id, chrono::Utc::now())
            .await
            .unwrap()
            .expect("em execução");
        let started = request
            .post("/api/docker/transfers")
            .json(&plan_body(&source, &target))
            .await;
        assert_eq!(started.status_code(), 409, "{}", started.text());
        assert!(started.text().contains("imagem nova"), "{}", started.text());
    })
    .await;
}

/// Pede o cancelamento e devolve o status HTTP e o corpo.
async fn abort(request: &TestServer, id: i64) -> (u16, Value) {
    let response = request
        .post(&format!("/api/docker/transfers/{id}/abort"))
        .await;
    let body = serde_json::from_str(&response.text()).unwrap_or(Value::Null);
    (response.status_code().as_u16(), body)
}

/// Espera a condição do roteiro (o host recebeu o pedido que interessa).
async fn until(what: &str, ready: impl Fn() -> bool) {
    for _ in 0..200 {
        if ready() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("não aconteceu: {what}");
}

fn target_container(id: &str, name: &str, working_dir: &str) -> Value {
    json!({
        "Id": id,
        "Names": [format!("/{name}")],
        "Image": "postgres:16",
        "State": "running",
        "Labels": {
            "com.docker.compose.project": "sgc",
            "com.docker.compose.service": "db",
            "com.docker.compose.project.working_dir": working_dir
        }
    })
}

#[tokio::test]
#[serial]
async fn cancelar_no_meio_da_copia_religa_a_origem_e_limpa_o_destino() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let (source_seen, target_seen) = (seen(), seen());
        source_seen.lock().unwrap().stall_volume = true;
        let source = host(
            &ctx,
            "vps-antiga",
            FakeEngine::with_project(source_seen.clone()),
        )
        .await;
        let target = host(&ctx, "vps-nova", FakeEngine::empty(target_seen.clone())).await;
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let id = start_transfer(&request, &plan_body(&source, &target)).await;
        until("a origem parar", || {
            actions(&source_seen).contains("db0001:Stop")
        })
        .await;
        tokio::time::sleep(Duration::from_millis(200)).await;

        // Dois cliques: o segundo não é erro nem pede de novo.
        let ((first, body), (second, _)) = tokio::join!(abort(&request, id), abort(&request, id));
        assert_eq!((first, second), (202, 202), "{body}");

        let done = wait_status(&ctx, id, "cancelled").await;
        let error = done.error.unwrap_or_default();
        assert!(error.starts_with("Cancelada por "), "{error}");
        assert!(error.contains("A origem foi devolvida"), "{error}");
        assert!(done.finished_at.is_some());
        assert!(
            actions(&source_seen)
                .ends_with("db0001:SetRestartPolicy { policy: UnlessStopped } | db0001:Start"),
            "{}",
            actions(&source_seen)
        );
        assert!(
            !actions(&source_seen).contains("remove"),
            "a origem nunca perde dado"
        );
        assert_eq!(actions(&target_seen), "remove-volume:sgc_pgdata");
        assert!(target_seen.lock().unwrap().deploys.is_empty());

        let (late, body) = abort(&request, id).await;
        assert_eq!(late, 409, "{body}");
        // A origem está livre para outra migração.
        source_seen.lock().unwrap().stall_volume = false;
        let again = start_transfer(&request, &plan_body(&source, &target)).await;
        wait_status(&ctx, again, "awaiting_decision").await;
        let (up, body) = abort(&request, again).await;
        assert_eq!(up, 409, "{body}");
        assert!(body.to_string().contains("Desfazer"), "{body}");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn cancelar_com_o_destino_subindo_so_tira_o_que_e_da_migracao() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let (source_seen, target_seen) = (seen(), seen());
        let release = Arc::new(tokio::sync::Notify::new());
        {
            let mut seen = target_seen.lock().unwrap();
            seen.hold_deploy = Some(release.clone());
            seen.after_deploy = vec![target_container("novo01", "sgc-db-1", "/stacks/sgc"), {
                let mut stopped = target_container("alheio", "sgc-outro-1", "/home/ana/sgc");
                stopped["State"] = json!("exited");
                stopped
            }];
        }
        let source = host(
            &ctx,
            "vps-antiga",
            FakeEngine::with_project(source_seen.clone()),
        )
        .await;
        let target = host(&ctx, "vps-nova", FakeEngine::empty(target_seen.clone())).await;
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let id = start_transfer(&request, &plan_body(&source, &target)).await;
        until("o deploy chegar", || {
            !target_seen.lock().unwrap().deploys.is_empty()
        })
        .await;

        let (code, body) = abort(&request, id).await;
        assert_eq!(code, 202, "{body}");
        assert_eq!(body["status"], "running");
        assert_eq!(body["stage"], "cancelling");
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(
            !actions(&source_seen).contains("db0001:Start"),
            "com o destino ainda subindo, a origem não volta"
        );
        release.notify_one();

        let done = wait_status(&ctx, id, "cancelled").await;
        let error = done.error.unwrap_or_default();
        assert!(error.contains("sgc-outro-1"), "o que ficou é dito: {error}");
        let target_actions = actions(&target_seen);
        assert!(
            target_actions.contains("novo01:Remove { force: true }"),
            "{target_actions}"
        );
        assert!(!target_actions.contains("alheio"), "{target_actions}");
        assert!(
            target_actions.ends_with(&format!("discard-stack:sgc:{id}")),
            "a pasta sai por último: {target_actions}"
        );
        assert!(!error.contains(".env"), "{error}");
        assert!(actions(&source_seen).ends_with("db0001:Start"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn cancelar_com_a_origem_fora_do_ar_termina_quando_ela_volta() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let (source_seen, target_seen) = (seen(), seen());
        let release = Arc::new(tokio::sync::Notify::new());
        target_seen.lock().unwrap().hold_deploy = Some(release.clone());
        let (source, link) = host_with_link(
            &ctx,
            "vps-antiga",
            FakeEngine::with_project(source_seen.clone()),
        )
        .await;
        let target = host(&ctx, "vps-nova", FakeEngine::empty(target_seen.clone())).await;
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let id = start_transfer(&request, &plan_body(&source, &target)).await;
        until("o deploy chegar", || {
            !target_seen.lock().unwrap().deploys.is_empty()
        })
        .await;
        link.abort();
        let _ = link.await;
        assert_eq!(abort(&request, id).await.0, 202);
        release.notify_one();
        let error = wait_error(&ctx, id, "running").await;
        assert!(error.starts_with("Cancelada por "), "{error}");
        assert!(error.contains("ainda não voltou"), "{error}");
        assert_eq!(
            abort(&request, id).await.0,
            202,
            "clicar de novo não quebra"
        );

        // O agente volta (ou a central reinicia): a rotina termina.
        let engine = FakeEngine::with_project(source_seen.clone());
        engine
            .running
            .lock()
            .unwrap()
            .insert("db0001".into(), false);
        let _link = connect(&ctx, &source, engine).await;
        let later = chrono::Utc::now() + chrono::Duration::minutes(10);
        netmonitor_servers::docker::transfers::runner::recover_interrupted(&ctx, later)
            .await
            .unwrap();
        let done = wait_status(&ctx, id, "cancelled").await;
        let error = done.error.unwrap_or_default();
        assert!(error.contains("A origem foi devolvida"), "{error}");
        assert!(actions(&source_seen).ends_with("db0001:Start"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn central_que_reinicia_com_o_cancelamento_pedido_termina_cancelada() {
    use netmonitor_servers::docker::transfers::{
        repository::{self, Change, NewTransfer},
        CopyMethod, TransferKind, TransferMode, TransferSpec, TransferStage, TransferStatus,
    };
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let source = host(&ctx, "vps-antiga", FakeEngine::with_project(seen())).await;
        let target = host(&ctx, "vps-nova", FakeEngine::empty(seen())).await;
        // Registrada e sem ninguém executando: o processo caiu.
        let orphan = repository::create(
            &ctx.db,
            NewTransfer {
                kind: TransferKind::Project,
                mode: TransferMode::Move,
                source_host_key: format!("agent-{}", source.id),
                source_host_name: "vps-antiga".into(),
                source_ref: "sgc".into(),
                target_host_key: format!("agent-{}", target.id),
                target_host_name: "vps-nova".into(),
                target_project: "sgc".into(),
                spec: TransferSpec::default(),
                compose: "services: {}".into(),
                env: String::new(),
                retain_days: Some(7),
                created_by: None,
                copy_method: CopyMethod::Direct,
                scheduled_for: None,
            },
        )
        .await
        .unwrap();
        session_with_role(&mut request, &ctx, Role::Admin).await;
        assert_eq!(abort(&request, orphan.id).await.0, 202);

        // Nem a etapa seguinte nem o fim do deploy apagam o pedido.
        repository::set_stage(&ctx.db, orphan.id, TransferStage::Verify)
            .await
            .unwrap();
        assert!(repository::is_cancelling(&ctx.db, orphan.id).await.unwrap());
        let up = repository::transition(
            &ctx.db,
            orphan.id,
            &[TransferStatus::Running],
            TransferStatus::AwaitingDecision,
            Change {
                unless_cancelling: true,
                ..Change::default()
            },
        )
        .await
        .unwrap();
        assert!(!up, "o cancelamento venceu");

        let later = chrono::Utc::now() + chrono::Duration::minutes(10);
        netmonitor_servers::docker::transfers::runner::recover_interrupted(&ctx, later)
            .await
            .unwrap();
        wait_status(&ctx, orphan.id, "cancelled").await;
    })
    .await;
}

fn has(seen: &Arc<Mutex<Seen>>, entry: &str) -> bool {
    actions(seen).contains(entry)
}

/// A rotina do líder, dez minutos depois.
async fn recover(ctx: &AppContext) {
    let later = chrono::Utc::now() + chrono::Duration::minutes(10);
    netmonitor_servers::docker::transfers::runner::recover_interrupted(ctx, later)
        .await
        .unwrap();
}

async fn pending_of(ctx: &AppContext, id: i64) -> Value {
    let transfer = docker_transfers::Entity::find_by_id(id)
        .one(&ctx.db)
        .await
        .unwrap()
        .unwrap();
    serde_json::from_str::<Value>(&transfer.spec).unwrap()["pending"].clone()
}

/// Uma migração em andamento no banco, sem ninguém a executando: o processo
/// caiu com o destino subindo e a origem parada.
async fn orphan(
    ctx: &AppContext,
    request: &TestServer,
    source: &probes::Model,
    target: &probes::Model,
    change: impl FnOnce(&mut netmonitor_servers::docker::transfers::TransferSpec),
) -> i64 {
    use netmonitor_servers::docker::transfers::{
        repository::{self, NewTransfer},
        CopyMethod, TransferKind, TransferMode,
    };
    let plan = request
        .post("/api/docker/transfers/plan")
        .json(&plan_body(source, target))
        .await;
    let plan: Value = serde_json::from_str(&plan.text()).unwrap();
    let mut spec = serde_json::from_value(plan["spec"].clone()).unwrap();
    change(&mut spec);
    repository::create(
        &ctx.db,
        NewTransfer {
            kind: TransferKind::Project,
            mode: TransferMode::Move,
            source_host_key: format!("agent-{}", source.id),
            source_host_name: "vps-antiga".into(),
            source_ref: "sgc".into(),
            target_host_key: format!("agent-{}", target.id),
            target_host_name: "vps-nova".into(),
            target_project: "sgc".into(),
            spec,
            compose: plan["compose"].as_str().unwrap().to_string(),
            env: String::new(),
            retain_days: Some(7),
            created_by: None,
            copy_method: CopyMethod::Direct,
            scheduled_for: None,
        },
    )
    .await
    .unwrap()
    .id
}

fn stopped_source(seen: Arc<Mutex<Seen>>) -> FakeEngine {
    let engine = FakeEngine::with_project(seen);
    engine
        .running
        .lock()
        .unwrap()
        .insert("db0001".into(), false);
    engine
}

#[tokio::test]
#[serial]
async fn central_que_volta_com_o_up_no_ar_espera_o_agente_acabar() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let (source_seen, target_seen) = (seen(), seen());
        let source = host(&ctx, "vps-antiga", stopped_source(source_seen.clone())).await;
        let target = host(&ctx, "vps-nova", FakeEngine::empty(target_seen.clone())).await;
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let id = orphan(&ctx, &request, &source, &target, |spec| {
            spec.target_started = Some(true);
            // Rodava quando a migração começou; agora está parada por ela.
            spec.containers[0].running = true;
        })
        .await;
        {
            let mut seen = target_seen.lock().unwrap();
            seen.operation = Some("deploy");
            seen.imports.push((
                VolumeImportRequest {
                    name: "sgc_pgdata".into(),
                    labels: [("com.netmonitor.transfer".to_string(), id.to_string())].into(),
                    replace: false,
                },
                Vec::new(),
            ));
        }
        recover(&ctx).await;
        let error = wait_error(&ctx, id, "running").await;
        assert!(error.contains("ainda sobe"), "{error}");
        assert_eq!(actions(&target_seen), "", "nem o volume é tocado");
        assert!(
            !has(&source_seen, "db0001:Start"),
            "as duas cópias não rodam juntas"
        );
        assert_eq!(pending_of(&ctx, id).await, "source_return");

        // O agente acabou: agora dá para limpar e devolver.
        {
            let mut seen = target_seen.lock().unwrap();
            seen.operation = None;
            seen.deploys.push(StackDeployRequest {
                project: "sgc".into(),
                source: StackSource::Inline { files: Vec::new() },
                compose_files: Vec::new(),
                env_file: None,
                image_tag_variable: String::new(),
                image_tag: String::new(),
                registry: None,
                wait_timeout_secs: 1,
                keep_images: 0,
                pull: false,
            });
            seen.after_deploy = vec![target_container("novo01", "sgc-db-1", "/stacks/sgc")];
        }
        recover(&ctx).await;
        wait_status(&ctx, id, "failed").await;
        assert_eq!(
            actions(&target_seen),
            format!(
                "novo01:Remove {{ force: true }} | remove-volume:sgc_pgdata | discard-stack:sgc:{id}"
            )
        );
        assert!(actions(&source_seen).ends_with("db0001:Start"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn container_sem_prova_rodando_segura_a_origem() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let (source_seen, target_seen) = (seen(), seen());
        target_seen.lock().unwrap().after_deploy =
            vec![target_container("alheio", "sgc-db-1", "/home/ana/sgc")];
        let source = host(
            &ctx,
            "vps-antiga",
            FakeEngine::with_project(source_seen.clone()),
        )
        .await;
        let mut failing = FakeEngine::empty(target_seen.clone());
        failing.deploy_fails = true;
        let target = host(&ctx, "vps-nova", failing).await;
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let id = start_transfer(&request, &plan_body(&source, &target)).await;
        let error = wait_error(&ctx, id, "running").await;
        assert!(error.contains("não há prova"), "{error}");
        assert!(!has(&source_seen, "db0001:Start"), "{error}");
        assert!(!has(&target_seen, "remove-volume"), "{error}");

        // Nem um mês depois ela encerra sozinha.
        let month = chrono::Utc::now() + chrono::Duration::days(30);
        netmonitor_servers::docker::transfers::runner::recover_interrupted(&ctx, month)
            .await
            .unwrap();
        wait_error(&ctx, id, "running").await;

        // O dono o parou; "Tentar agora" termina sem esperar a rotina.
        target_seen.lock().unwrap().after_deploy[0]["State"] = json!("exited");
        let retry = request
            .post(&format!("/api/docker/transfers/{id}/retry"))
            .await;
        assert_eq!(retry.status_code(), 202, "{}", retry.text());
        let done = wait_status(&ctx, id, "failed").await;
        assert!(done.error.unwrap().contains("sgc-db-1"));
        assert!(!has(&target_seen, "alheio:"), "o que não é dela fica");
        assert!(actions(&source_seen).ends_with("db0001:Start"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn destino_que_cai_subindo_deixa_a_limpeza_pendente_e_avisada() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let (source_seen, target_seen) = (seen(), seen());
        {
            let mut seen = target_seen.lock().unwrap();
            seen.hold_deploy = Some(Arc::new(tokio::sync::Notify::new()));
            seen.after_deploy = vec![target_container("novo01", "sgc-db-1", "/stacks/sgc")];
        }
        let source = host(
            &ctx,
            "vps-antiga",
            FakeEngine::with_project(source_seen.clone()),
        )
        .await;
        let (target, link) =
            host_with_link(&ctx, "vps-nova", FakeEngine::empty(target_seen.clone())).await;
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let id = start_transfer(&request, &plan_body(&source, &target)).await;
        until("o deploy chegar", || {
            !target_seen.lock().unwrap().deploys.is_empty()
        })
        .await;
        // O socket cai com o pedido no ar (abortar só a tarefa do agente deixaria o
        // pedido em curso segurando o canal de mentira).
        netmonitor_core::agents::hub::AgentHub::from_context(&ctx)
            .unwrap()
            .get(target.id)
            .expect("sessão")
            .close();
        link.abort();
        let _ = link.await;

        let error = wait_error(&ctx, id, "running").await;
        assert!(error.contains("podem estar rodando"), "{error}");
        assert!(error.contains("volume sgc_pgdata"), "o que sobrou: {error}");
        assert_eq!(pending_of(&ctx, id).await, "target_cleanup");
        assert!(
            actions(&source_seen).ends_with("db0001:Start"),
            "sem o destino para conversar, o serviço volta"
        );

        // Dias depois, sem o agente: continua pendente, nunca encerra sozinha.
        let much_later = chrono::Utc::now() + chrono::Duration::days(3);
        netmonitor_servers::docker::transfers::runner::recover_interrupted(&ctx, much_later)
            .await
            .unwrap();
        wait_error(&ctx, id, "running").await;
        let before = actions(&source_seen);

        let _link = connect(&ctx, &target, FakeEngine::empty(target_seen.clone())).await;
        recover(&ctx).await;
        wait_status(&ctx, id, "failed").await;
        assert!(has(&target_seen, "novo01:Remove"));
        assert!(has(&target_seen, "remove-volume:sgc_pgdata"));
        assert_eq!(
            actions(&source_seen),
            before,
            "a origem não é mexida de novo"
        );
        assert_eq!(pending_of(&ctx, id).await, Value::Null);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn limpeza_pendente_so_o_operador_encerra() {
    use netmonitor_servers::docker::transfers::PendingReturn;
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let source = host(&ctx, "vps-antiga", FakeEngine::with_project(seen())).await;
        let target = host(&ctx, "vps-nova", FakeEngine::empty(seen())).await;
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let id = orphan(&ctx, &request, &source, &target, |_| {}).await;
        let url = format!("/api/docker/transfers/{id}/drop-cleanup");
        let early = request.post(&url).await;
        assert_eq!(early.status_code(), 409, "{}", early.text());
        netmonitor_servers::docker::transfers::repository::set_pending(
            &ctx.db,
            id,
            Some(PendingReturn::TargetCleanup),
        )
        .await
        .unwrap();
        let done = request.post(&url).await;
        assert_eq!(done.status_code(), 202, "{}", done.text());
        let closed = wait_status(&ctx, id, "failed").await;
        assert!(closed.error.unwrap().contains("podem estar rodando"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn stop_sem_resposta_nao_conta_como_origem_de_volta() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let source_seen = seen();
        source_seen.lock().unwrap().stop_unanswered = true;
        let (source, link) = host_with_link(
            &ctx,
            "vps-antiga",
            FakeEngine::with_project(source_seen.clone()),
        )
        .await;
        let target = host(&ctx, "vps-nova", FakeEngine::empty(seen())).await;
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let id = start_transfer(&request, &plan_body(&source, &target)).await;
        let error = wait_error(&ctx, id, "running").await;
        assert!(error.contains("ainda pode parar"), "{error}");
        assert_eq!(pending_of(&ctx, id).await, "source_return");

        // O `stop` atrasado aconteceu; a rotina religa.
        link.abort();
        let _ = link.await;
        let _link = connect(&ctx, &source, stopped_source(source_seen.clone())).await;
        recover(&ctx).await;
        wait_status(&ctx, id, "failed").await;
        assert!(actions(&source_seen).ends_with("db0001:Start"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn migracao_nao_comeca_com_o_projeto_ocupado() {
    use netmonitor_servers::docker::transfers::runner;
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let source_seen = seen();
        let source = host(
            &ctx,
            "vps-antiga",
            FakeEngine::with_project(source_seen.clone()),
        )
        .await;
        let target = host(&ctx, "vps-nova", FakeEngine::empty(seen())).await;
        session_with_role(&mut request, &ctx, Role::Admin).await;
        for operation in ["prune", "deploy", "update", "compose"] {
            source_seen.lock().unwrap().operation = Some(operation);
            let refused = request
                .post("/api/docker/transfers")
                .json(&plan_body(&source, &target))
                .await;
            assert_eq!(
                refused.status_code(),
                409,
                "{operation}: {}",
                refused.text()
            );
        }

        // Ocupado entre a conferência e o começo: espera e confere de novo.
        source_seen.lock().unwrap().operation = None;
        let id = orphan(&ctx, &request, &source, &target, |_| {}).await;
        source_seen.lock().unwrap().operation = Some("update");
        let running = tokio::spawn(runner::run(ctx.clone(), id));
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(actions(&source_seen), "", "nada é mexido enquanto espera");
        source_seen.lock().unwrap().operation = None;
        running.await.unwrap();
        let done = wait_status(&ctx, id, "awaiting_decision").await;
        assert!(done.log.unwrap().contains("Conferindo de novo"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn cancelar_no_meio_do_rsync_e_da_imagem_nao_para_a_origem() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let rootfs = std::env::temp_dir().join(format!(
            "nm-teste-cancela-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&rootfs).unwrap();
        std::fs::write(
            rootfs.join(format!("{}.tar", std::env::consts::ARCH)),
            vec![7_u8; 4096],
        )
        .unwrap();
        let _env = RestoreEnv::set("RSYNC_ROOTFS_DIR", &rootfs);
        let (source_seen, target_seen) = (seen(), seen());
        source_seen.lock().unwrap().stall_volume = true;
        let mut engine = FakeEngine::with_project(source_seen.clone());
        // Sem digest de registry, a imagem vai pela central.
        engine.images.get_mut("sha256:pg").unwrap()["RepoDigests"] = json!([]);
        let source = host(&ctx, "vps-antiga", engine).await;
        let target = host(&ctx, "vps-nova", FakeEngine::empty(target_seen.clone())).await;
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let mut body = plan_body(&source, &target);
        body["copyMethod"] = json!("rsync");

        let id = start_transfer(&request, &body).await;
        until("o rsync começar", || {
            has(&source_seen, "rsync:Sender:sgc_pgdata:quente")
        })
        .await;
        assert_eq!(abort(&request, id).await.0, 202);
        let done = wait_status(&ctx, id, "cancelled").await;
        let error = done.error.unwrap_or_default();
        assert!(error.contains("ficou como estava"), "{error}");
        assert!(error.contains("imagens levadas"), "{error}");

        source_seen.lock().unwrap().stall_image = true;
        let id = start_transfer(&request, &body).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(abort(&request, id).await.0, 202);
        wait_status(&ctx, id, "cancelled").await;
        assert!(!has(&source_seen, "db0001:"), "a origem nem foi tocada");
        assert!(target_seen.lock().unwrap().deploys.is_empty());
        let _ = std::fs::remove_dir_all(&rootfs);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn rede_criada_pela_migracao_sai_na_devolucao() {
    use netmonitor_servers::docker::transfers::{runner, NetworkNeed};
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let target_seen = seen();
        let source = host(&ctx, "vps-antiga", FakeEngine::with_project(seen())).await;
        let mut failing = FakeEngine::empty(target_seen.clone());
        failing.deploy_fails = true;
        let target = host(&ctx, "vps-nova", failing).await;
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let id = orphan(&ctx, &request, &source, &target, |spec| {
            spec.networks = vec![NetworkNeed {
                name: "proxy".into(),
                driver: "bridge".into(),
            }];
        })
        .await;
        runner::run(ctx.clone(), id).await;
        wait_status(&ctx, id, "failed").await;
        assert_eq!(
            actions(&target_seen),
            format!(
                "create-network:proxy | remove-volume:sgc_pgdata | remove-network:proxy | \
                 discard-stack:sgc:{id}"
            )
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn container_avulso_segura_a_pasta_do_projeto_dele() {
    use netmonitor_servers::docker::transfers::repository::HeldContainers;
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let source = host(&ctx, "vps-antiga", FakeEngine::with_project(seen())).await;
        let target = host(&ctx, "vps-nova", FakeEngine::empty(seen())).await;
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let mut body = plan_body(&source, &target);
        body["kind"] = json!("container");
        body["sourceRef"] = json!("sgc-db-1");
        body["targetProject"] = json!("avulso");
        let id = start_transfer(&request, &body).await;
        wait_status(&ctx, id, "awaiting_decision").await;
        let held = HeldContainers::load(&ctx.db).await.unwrap();
        assert_eq!(held.transfer_of_project(source.id, "sgc"), Some(id));
        assert_eq!(
            held.transfer_of(source.id, "sgc-web-1", Some("sgc")),
            None,
            "os outros containers do projeto seguem atualizáveis"
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn religar_assim_mesmo_pede_o_termo_e_deixa_a_limpeza_pendente() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let (source_seen, target_seen) = (seen(), seen());
        let source = host(&ctx, "vps-antiga", stopped_source(source_seen.clone())).await;
        let target = host(&ctx, "vps-nova", FakeEngine::empty(target_seen.clone())).await;
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let id = orphan(&ctx, &request, &source, &target, |spec| {
            spec.target_started = Some(true);
            spec.containers[0].running = true;
        })
        .await;
        target_seen.lock().unwrap().operation = Some("compose");
        recover(&ctx).await;
        wait_error(&ctx, id, "running").await;
        assert_eq!(pending_of(&ctx, id).await, "source_return");

        let url = format!("/api/docker/transfers/{id}/force-source");
        let refused = request.post(&url).json(&json!({})).await;
        assert_eq!(refused.status_code(), 422, "{}", refused.text());
        assert!(!has(&source_seen, "db0001:Start"));
        let forced = request
            .post(&url)
            .json(&json!({ "acceptRisk": true }))
            .await;
        assert_eq!(forced.status_code(), 202, "{}", forced.text());
        until("a origem voltar", || has(&source_seen, "db0001:Start")).await;
        until("a ação terminar", || settled(id)).await;
        let error = wait_error(&ctx, id, "running").await;
        assert!(error.contains("podem estar rodando"), "{error}");
        assert_eq!(pending_of(&ctx, id).await, "target_cleanup");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn origem_que_sumiu_com_o_destino_no_ar_pede_decisao() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let (source_seen, target_seen) = (seen(), seen());
        let source = host(&ctx, "vps-antiga", stopped_source(source_seen.clone())).await;
        let target = host(&ctx, "vps-nova", FakeEngine::empty(target_seen.clone())).await;
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let id = orphan(&ctx, &request, &source, &target, |spec| {
            spec.target_started = Some(true);
        })
        .await;
        source_seen.lock().unwrap().gone = true;
        recover(&ctx).await;
        let error = wait_error(&ctx, id, "running").await;
        assert!(error.contains("ficar com o destino"), "{error}");
        assert_eq!(pending_of(&ctx, id).await, "source_lost");
        assert_eq!(actions(&target_seen), "", "pode ser a única cópia");

        let keep = request
            .post(&format!("/api/docker/transfers/{id}/keep-target"))
            .await;
        assert_eq!(keep.status_code(), 202, "{}", keep.text());
        wait_status(&ctx, id, "completed").await;
        assert_eq!(actions(&target_seen), "");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn origem_guardada_volta_com_o_destino_morto() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let (source_seen, target_seen) = (seen(), seen());
        target_seen.lock().unwrap().after_deploy =
            vec![target_container("novo01", "sgc-db-1", "/stacks/sgc")];
        let source = host(
            &ctx,
            "vps-antiga",
            FakeEngine::with_project(source_seen.clone()),
        )
        .await;
        let (target, link) =
            host_with_link(&ctx, "vps-nova", FakeEngine::empty(target_seen.clone())).await;
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let id = start_transfer(&request, &plan_body(&source, &target)).await;
        wait_status(&ctx, id, "awaiting_decision").await;
        request
            .post(&format!("/api/docker/transfers/{id}/retire-source"))
            .json(&json!({}))
            .await;
        wait_status(&ctx, id, "source_retired").await;
        let url = format!("/api/docker/transfers/{id}/revive-source");
        let accept = json!({ "acceptRisk": true });
        let alive = request.post(&url).json(&accept).await;
        assert_eq!(alive.status_code(), 409, "{}", alive.text());
        assert!(alive.text().contains("Desfazer"), "{}", alive.text());

        link.abort();
        let _ = link.await;
        until("o destino cair", || {
            netmonitor_core::agents::hub::AgentHub::from_context(&ctx)
                .unwrap()
                .get(target.id)
                .is_none()
        })
        .await;
        let revived = request.post(&url).json(&accept).await;
        assert_eq!(revived.status_code(), 202, "{}", revived.text());
        let pending = wait_status(&ctx, id, "running").await;
        assert!(pending.error.unwrap().contains("podem estar rodando"));
        assert_eq!(pending_of(&ctx, id).await, "target_cleanup");
        assert!(actions(&source_seen).ends_with("db0001:Start"));

        // O servidor volta: os containers saem, os volumes (talvez mais novos)
        // ficam.
        let _link = connect(&ctx, &target, FakeEngine::empty(target_seen.clone())).await;
        recover(&ctx).await;
        let done = wait_status(&ctx, id, "undone").await;
        assert!(done.error.unwrap().contains("volume sgc_pgdata"));
        assert!(has(&target_seen, "novo01:Remove"));
        assert!(!has(&target_seen, "remove-volume"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn desfazer_so_apaga_volume_com_a_origem_no_ar() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let (source_seen, target_seen) = (seen(), seen());
        let source = host(
            &ctx,
            "vps-antiga",
            FakeEngine::with_project(source_seen.clone()),
        )
        .await;
        let target = host(&ctx, "vps-nova", FakeEngine::empty(target_seen.clone())).await;
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let id = start_transfer(&request, &plan_body(&source, &target)).await;
        wait_status(&ctx, id, "awaiting_decision").await;
        source_seen.lock().unwrap().start_fails = true;
        let undo = format!("/api/docker/transfers/{id}/undo");
        request.post(&undo).json(&json!({})).await;
        let error = wait_error(&ctx, id, "awaiting_decision").await;
        assert!(error.contains("volumes copiados ficaram"), "{error}");
        assert!(!has(&target_seen, "remove-volume"));

        source_seen.lock().unwrap().start_fails = false;
        request.post(&undo).json(&json!({})).await;
        wait_status(&ctx, id, "undone").await;
        assert!(has(&target_seen, "remove-volume:sgc_pgdata"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn projeto_preso_recusa_compose_inicio_e_segura_o_deploy() {
    use netmonitor_servers::deploys::{
        orchestrator,
        runs::{self, NewRun},
        RunStatus, RunTrigger,
    };
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let source = host(&ctx, "vps-antiga", FakeEngine::with_project(seen())).await;
        let target = host(&ctx, "vps-nova", FakeEngine::empty(seen())).await;
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let id = start_transfer(&request, &plan_body(&source, &target)).await;
        wait_status(&ctx, id, "awaiting_decision").await;

        for probe in [source.id, target.id] {
            let compose = request
                .post(&format!("/api/docker/hosts/agent-{probe}/compose/sgc"))
                .json(&json!({ "action": "up" }))
                .await;
            assert_eq!(compose.status_code(), 409, "{}", compose.text());
        }
        let start = request
            .post(&format!(
                "/api/docker/hosts/agent-{}/containers/db0001/start",
                source.id
            ))
            .await;
        assert_eq!(start.status_code(), 409, "{}", start.text());
        // O destino está no ar, à espera da decisão: ligar o dele pode.
        let held = netmonitor_servers::docker::transfers::repository::HeldContainers::load(&ctx.db)
            .await
            .unwrap();
        assert!(held
            .refuse_start(target.id, "sgc-db-1", Some("sgc"))
            .is_ok());
        assert!(held
            .refuse_start(source.id, "sgc-db-1", Some("sgc"))
            .is_err());

        let application = deploy_application(&ctx).await;
        let mut queued = Vec::new();
        for (name, probe) in [("origem", source.id), ("destino", target.id)] {
            let alvo = deploy_target(&ctx, application, name, probe, "sgc").await;
            let run = runs::insert(
                &ctx.db,
                NewRun {
                    application_id: application,
                    target_id: alvo,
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
            queued.push(run.id);
        }
        orchestrator::dispatch(&ctx, chrono::Utc::now())
            .await
            .unwrap();
        for run in &queued {
            let run = runs::find(&ctx.db, *run).await.unwrap();
            assert_eq!(runs::status_of(&run), RunStatus::Queued);
            let why = run.error.unwrap();
            assert!(
                why.contains(&format!("Esperando a migração #{id}")),
                "{why}"
            );
        }

        // Derrubada a origem, publicá-la de novo a religaria.
        request
            .post(&format!("/api/docker/transfers/{id}/retire-source"))
            .json(&json!({}))
            .await;
        wait_status(&ctx, id, "source_retired").await;
        orchestrator::dispatch(&ctx, chrono::Utc::now())
            .await
            .unwrap();
        let run = runs::find(&ctx.db, queued[0]).await.unwrap();
        assert_eq!(runs::status_of(&run), RunStatus::Failed);
        assert!(run.error.unwrap().contains("aponte o alvo"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn conflito_ve_a_cadeia_e_os_containers() {
    use netmonitor_servers::docker::transfers::{
        repository::{active_conflict, Place},
        SourceContainer, TransferKind, TransferSpec,
    };
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let source = host(&ctx, "vps-antiga", FakeEngine::with_project(seen())).await;
        let target = host(&ctx, "vps-nova", FakeEngine::empty(seen())).await;
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let id = orphan(&ctx, &request, &source, &target, |_| {}).await;
        let (a, b) = (
            format!("agent-{}", source.id),
            format!("agent-{}", target.id),
        );
        let clash = |places: [Place; 2]| {
            let db = ctx.db.clone();
            async move {
                active_conflict(&db, None, &places)
                    .await
                    .unwrap()
                    .map(|transfer| transfer.id)
            }
        };
        let empty = TransferSpec::default();
        let project = TransferKind::Project;
        assert_eq!(
            clash(Place::both(
                project,
                (&b, "sgc"),
                ("agent-99", "sgc"),
                &empty
            ))
            .await,
            Some(id),
            "o destino de uma é a origem da outra"
        );
        assert_eq!(
            clash(Place::both(project, ("agent-99", "x"), (&a, "sgc"), &empty)).await,
            Some(id),
            "o destino novo é a origem dela"
        );
        assert_eq!(
            clash(Place::both(project, (&a, "outro"), (&b, "outro"), &empty)).await,
            None
        );
        let single = TransferSpec {
            containers: vec![SourceContainer {
                id: "db0001".into(),
                name: "sgc-db-1".into(),
                service: "db".into(),
                restart: "no".into(),
                running: true,
            }],
            ..TransferSpec::default()
        };
        assert_eq!(
            clash(Place::both(
                TransferKind::Container,
                (&a, "sgc-db-1"),
                ("agent-99", "avulso"),
                &single,
            ))
            .await,
            Some(id),
            "o mesmo container, por outro caminho"
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn estado_mudado_por_fora_nao_deixa_o_destino_sem_dono() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let (source_seen, target_seen) = (seen(), seen());
        let release = Arc::new(tokio::sync::Notify::new());
        {
            let mut seen = target_seen.lock().unwrap();
            seen.hold_deploy = Some(release.clone());
            seen.after_deploy = vec![target_container("novo01", "sgc-db-1", "/stacks/sgc")];
        }
        let source = host(
            &ctx,
            "vps-antiga",
            FakeEngine::with_project(source_seen.clone()),
        )
        .await;
        let target = host(&ctx, "vps-nova", FakeEngine::empty(target_seen.clone())).await;
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let id = start_transfer(&request, &plan_body(&source, &target)).await;
        until("o deploy chegar", || {
            !target_seen.lock().unwrap().deploys.is_empty()
        })
        .await;
        let mut row = docker_transfers::Entity::find_by_id(id)
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap()
            .into_active_model();
        row.status = Set("failed".into());
        row.update(&ctx.db).await.unwrap();
        release.notify_one();
        until("a origem voltar", || has(&source_seen, "db0001:Start")).await;
        until("a ação terminar", || settled(id)).await;
        assert!(has(&target_seen, "novo01:Remove"));
        let done = wait_status(&ctx, id, "failed").await;
        assert!(done.error.unwrap().contains("mudou por fora"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_visao_nao_leva_caminhos_do_servidor() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let source = host(&ctx, "vps-antiga", FakeEngine::with_project(seen())).await;
        let target = host(&ctx, "vps-nova", FakeEngine::empty(seen())).await;
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let id = start_transfer(&request, &plan_body(&source, &target)).await;
        let row = wait_status(&ctx, id, "awaiting_decision").await;
        assert!(
            row.spec.contains("/stacks/sgc"),
            "gravado para a recuperação"
        );
        let view = request.get(&format!("/api/docker/transfers/{id}")).await;
        assert!(!view.text().contains("/stacks/sgc"), "{}", view.text());
    })
    .await;
}

/// O destino tem o volume que a migração `id` copiou.
fn with_copied_volume(seen: &Arc<Mutex<Seen>>, id: i64) {
    seen.lock().unwrap().imports.push((
        VolumeImportRequest {
            name: "sgc_pgdata".into(),
            labels: [("com.netmonitor.transfer".to_string(), id.to_string())].into(),
            replace: false,
        },
        Vec::new(),
    ));
}

async fn act(request: &TestServer, id: i64, action: &str, body: Value) -> u16 {
    let response = request
        .post(&format!("/api/docker/transfers/{id}/{action}"))
        .json(&body)
        .await;
    until("a ação terminar", || settled(id)).await;
    response.status_code().as_u16()
}

/// Dias depois de derrubar a origem, o servidor novo pode ter morrido: o volume
/// guardado é a última cópia, mesmo com o nome digitado.
#[tokio::test]
#[serial]
async fn remover_a_origem_guarda_o_volume_se_o_destino_nao_prova_a_copia() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let source_seen = Arc::new(Mutex::new(Seen::default()));
        let engine = FakeEngine::with_project(source_seen.clone());
        let source = host(&ctx, "vps-antiga", engine).await;
        let engine = FakeEngine::empty(Arc::new(Mutex::new(Seen::default())));
        let (target, link) = host_with_link(&ctx, "vps-nova", engine).await;
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let id = start_transfer(&request, &plan_body(&source, &target)).await;
        wait_status(&ctx, id, "awaiting_decision").await;
        let retire = json!({ "keepUntilCleared": true });
        assert_eq!(act(&request, id, "retire-source", retire).await, 202);
        wait_status(&ctx, id, "source_retired").await;

        link.abort();
        let _ = link.await;
        let remove = json!({ "confirm": "sgc", "removeVolumes": true });
        assert_eq!(act(&request, id, "remove-source", remove).await, 202);
        wait_status(&ctx, id, "completed").await;

        let done = actions(&source_seen);
        assert!(done.contains("db0001:Remove"), "{done}");
        assert!(!done.contains("remove-volume"), "{done}");
        let log = request
            .get(&format!("/api/docker/transfers/{id}/log"))
            .await;
        assert!(log.text().contains("única cópia"), "{}", log.text());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn origem_incompleta_nunca_custa_o_volume_do_destino() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let (source_seen, target_seen) = (seen(), seen());
        let source = host(&ctx, "vps-antiga", stopped_source(source_seen.clone())).await;
        let target = host(&ctx, "vps-nova", FakeEngine::empty(target_seen.clone())).await;
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let id = orphan(&ctx, &request, &source, &target, |spec| {
            spec.target_started = Some(true);
            spec.containers[0].running = true;
        })
        .await;
        with_copied_volume(&target_seen, id);
        source_seen.lock().unwrap().lost_volume = Some("sgc_pgdata");
        recover(&ctx).await;
        wait_error(&ctx, id, "running").await;
        assert_eq!(pending_of(&ctx, id).await, "source_lost");

        // O operador religa o que resta, com o destino ainda ocupado.
        target_seen.lock().unwrap().operation = Some("deploy");
        assert_eq!(
            act(&request, id, "force-source", json!({ "acceptRisk": true })).await,
            202
        );
        wait_error(&ctx, id, "running").await;
        assert_eq!(pending_of(&ctx, id).await, "target_cleanup");

        // Livre, o destino para — mas a cópia dele é a única que há.
        target_seen.lock().unwrap().operation = None;
        recover(&ctx).await;
        let done = wait_status(&ctx, id, "failed").await;
        assert!(
            !has(&target_seen, "remove-volume"),
            "{}",
            actions(&target_seen)
        );
        let error = done.error.unwrap();
        assert!(
            error.contains("não existe mais o volume sgc_pgdata"),
            "{error}"
        );
        assert!(error.contains("única cópia"), "{error}");
        assert!(!error.contains("remova à mão"), "{error}");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn origem_que_some_durante_a_limpeza_pendente_guarda_os_volumes() {
    use netmonitor_servers::docker::transfers::PendingReturn;
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        for gone in [true, false] {
            let (source_seen, target_seen) = (seen(), seen());
            let name = if gone { "sumiu" } else { "parou" };
            let engine = if gone {
                FakeEngine::with_project(source_seen.clone())
            } else {
                stopped_source(source_seen.clone())
            };
            let source = host(&ctx, &format!("vps-antiga-{name}"), engine).await;
            let target = host(
                &ctx,
                &format!("vps-nova-{name}"),
                FakeEngine::empty(target_seen.clone()),
            )
            .await;
            if gone {
                session_with_role(&mut request, &ctx, Role::Admin).await;
            }
            let id = orphan(&ctx, &request, &source, &target, |spec| {
                spec.target_started = Some(true);
                spec.containers[0].running = true;
                spec.pending = Some(PendingReturn::TargetCleanup);
            })
            .await;
            with_copied_volume(&target_seen, id);
            source_seen.lock().unwrap().gone = gone;
            recover(&ctx).await;
            let done = wait_status(&ctx, id, "failed").await;
            assert!(!has(&target_seen, "remove-volume"), "{name}");
            assert!(done.error.unwrap().contains("não está inteira"), "{name}");
        }
    })
    .await;
}

#[tokio::test]
#[serial]
async fn desfazer_interrompido_e_retomado() {
    use netmonitor_servers::docker::transfers::{repository, runner};
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let (source_seen, target_seen) = (seen(), seen());
        let source = host(
            &ctx,
            "vps-antiga",
            FakeEngine::with_project(source_seen.clone()),
        )
        .await;
        let (target, link) =
            host_with_link(&ctx, "vps-nova", FakeEngine::empty(target_seen.clone())).await;
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let id = start_transfer(&request, &plan_body(&source, &target)).await;
        wait_status(&ctx, id, "awaiting_decision").await;
        assert_eq!(act(&request, id, "retire-source", json!({})).await, 202);
        wait_status(&ctx, id, "source_retired").await;
        // A central caiu no meio do "Desfazer".
        repository::edit_spec(&ctx.db, id, |spec| spec.undoing = true)
            .await
            .unwrap();
        let remove = json!({ "confirm": "sgc", "removeVolumes": true });
        assert_eq!(act(&request, id, "remove-source", remove).await, 409);

        link.abort();
        let _ = link.await;
        until("o destino cair", || {
            netmonitor_core::agents::hub::AgentHub::from_context(&ctx)
                .unwrap()
                .get(target.id)
                .is_none()
        })
        .await;
        let later = chrono::Utc::now() + chrono::Duration::minutes(10);
        runner::resume_undoing(&ctx, later).await.unwrap();
        let waiting = repository::find(&ctx.db, id).await.unwrap();
        assert_eq!(waiting.status, "source_retired");
        assert!(waiting.reminded_at.is_some(), "avisou");
        assert!(
            repository::spec_of(&waiting).unwrap().undoing,
            "ainda preso"
        );

        let _link = connect(&ctx, &target, FakeEngine::empty(target_seen.clone())).await;
        runner::resume_undoing(&ctx, later).await.unwrap();
        let done = wait_status(&ctx, id, "undone").await;
        assert!(!repository::spec_of(&done).unwrap().undoing);
        assert!(has(&target_seen, "remove-volume:sgc_pgdata"));
        assert!(actions(&source_seen).ends_with("db0001:Start"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn desfazer_que_so_falhou_no_volume_protege_a_origem() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let target_seen = seen();
        let source = host(&ctx, "vps-antiga", FakeEngine::with_project(seen())).await;
        let target = host(&ctx, "vps-nova", FakeEngine::empty(target_seen.clone())).await;
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let id = start_transfer(&request, &plan_body(&source, &target)).await;
        wait_status(&ctx, id, "awaiting_decision").await;
        target_seen.lock().unwrap().keeps_volumes = true;
        assert_eq!(act(&request, id, "undo", json!({})).await, 202);
        wait_error(&ctx, id, "awaiting_decision").await;
        for refused in ["retire-source", "keep-both"] {
            assert_eq!(
                act(&request, id, refused, json!({})).await,
                409,
                "{refused}"
            );
        }
        assert_eq!(act(&request, id, "drop-cleanup", json!({})).await, 202);
        let done = wait_status(&ctx, id, "undone").await;
        let error = done.error.unwrap();
        assert!(error.contains("A origem está no ar"), "{error}");
        assert!(error.contains("volume sgc_pgdata"), "{error}");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn engine_parada_no_destino_deixa_religar_a_origem() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let target_seen = seen();
        let source = host(&ctx, "vps-antiga", FakeEngine::with_project(seen())).await;
        let target = host(&ctx, "vps-nova", FakeEngine::empty(target_seen.clone())).await;
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let id = start_transfer(&request, &plan_body(&source, &target)).await;
        wait_status(&ctx, id, "awaiting_decision").await;
        let accept = json!({ "acceptRisk": true });
        assert_eq!(
            act(&request, id, "revive-source", accept.clone()).await,
            409
        );
        target_seen.lock().unwrap().engine_down = true;
        assert_eq!(act(&request, id, "revive-source", accept).await, 202);
        wait_status(&ctx, id, "running").await;
        assert_eq!(pending_of(&ctx, id).await, "target_cleanup");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn no_clonar_a_origem_pode_ser_religada_ate_ser_derrubada() {
    use netmonitor_servers::docker::transfers::repository::HeldContainers;
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let source = host(&ctx, "vps-antiga", FakeEngine::with_project(seen())).await;
        let target = host(&ctx, "vps-nova", FakeEngine::empty(seen())).await;
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let mut body = plan_body(&source, &target);
        body["mode"] = json!("clone");
        let id = start_transfer(&request, &body).await;
        wait_status(&ctx, id, "awaiting_decision").await;
        let held = HeldContainers::load(&ctx.db).await.unwrap();
        assert!(held
            .refuse_start(source.id, "sgc-db-1", Some("sgc"))
            .is_ok());
        assert_eq!(act(&request, id, "retire-source", json!({})).await, 202);
        wait_status(&ctx, id, "source_retired").await;
        let held = HeldContainers::load(&ctx.db).await.unwrap();
        assert!(held
            .refuse_start(source.id, "sgc-db-1", Some("sgc"))
            .is_err());
    })
    .await;
}
