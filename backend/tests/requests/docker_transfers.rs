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
            .get(id)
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
            DockerCall::ListContainers => Ok(json!(self.containers)),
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
            DockerCall::ContainerAction { id, action } => {
                match action {
                    ContainerAction::Stop if self.ignores_stop => {}
                    ContainerAction::Stop => {
                        self.running.lock().unwrap().insert(id.clone(), false);
                    }
                    ContainerAction::Start => {
                        self.running.lock().unwrap().insert(id.clone(), true);
                    }
                    _ => {}
                }
                self.record(format!("{id}:{action:?}"));
                Ok(Value::Null)
            }
            DockerCall::RemoveVolume { name, .. } => {
                self.record(format!("remove-volume:{name}"));
                Ok(Value::Null)
            }
            DockerCall::StackDeploy { request } => {
                let cut = {
                    let mut seen = self.seen.lock().unwrap();
                    seen.deploys.push(request.clone());
                    seen.cut_on_deploy.take()
                };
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
    for _ in 0..100 {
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
    for _ in 0..100 {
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
        let target = host(
            &ctx,
            "vps-nova",
            FakeEngine::empty(Arc::new(Mutex::new(Seen::default()))),
        )
        .await;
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
        wait_status(&ctx, id, "undone").await;
        let actions = source_seen.lock().unwrap().actions.join(" | ");
        assert!(actions.ends_with("db0001:Start"), "{actions}");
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
        tokio::select! {
            finished = relay::sync_volume(
                source.transfers.as_ref(),
                target.transfers.as_ref(),
                &pass,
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
            chrono::Utc::now(),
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
