//! Apoio aos testes do deploy: banco em memória e cadastros mínimos.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use chrono::Utc;
use loco_rs::app::AppContext;
use sea_orm::{ActiveModelTrait, ConnectOptions, Database, DatabaseTransaction, Set};
use serde_json::{json, Value};
use tokio::sync::mpsc;

use agent_protocol::{
    docker::stacks::{StackChunk, StackDeployOutcome, StackDeployRequest, StackSource, StackStage},
    policy::Permission,
    tunnel::TunnelStream,
    Body, Command, DockerCall, Envelope, ErrorCode, Outcome, RemoteError,
};
use netmonitor_core::{
    agents::{
        hub::AgentHub,
        session::{testing::hello, AgentSession},
    },
    models::{
        deploy_applications, deploy_builds, deploy_env_versions, deploy_runs, deploy_targets,
        probes,
    },
    shared::errors::{AppError, AppResult},
};

use super::{
    images::{ImageOrigin, ImageStore, ImageStores, ScanVerdict},
    runs, RunStatus,
};
use crate::migrations::{MigratorTrait, TestMigrator};

pub const COMMIT_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

pub async fn test_ctx() -> AppContext {
    let db = Database::connect(
        ConnectOptions::new("sqlite::memory:".to_owned())
            .max_connections(1)
            .min_connections(1)
            .to_owned(),
    )
    .await
    .expect("banco em memória");
    TestMigrator::up(&db, None).await.expect("migrations");
    let mut ctx = loco_rs::tests_cfg::app::get_app_context().await;
    ctx.db = db;
    ctx
}

pub async fn insert_agent(ctx: &AppContext, name: &str) -> probes::Model {
    probes::ActiveModel {
        name: Set(name.into()),
        token_hash: Set(format!("hash-{name}")),
        status: Set("offline".into()),
        configuration: Set(Some(json!({ "role": "agent" }))),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .expect("agente")
}

pub async fn insert_app(ctx: &AppContext, name: &str, slug: &str) -> deploy_applications::Model {
    deploy_applications::ActiveModel {
        name: Set(name.into()),
        slug: Set(slug.into()),
        repository: Set(format!("acme/{slug}")),
        compose_files: Set(json!(["docker-compose.yml"])),
        image_tag_variable: Set("IMAGE_TAG".into()),
        images: Set(json!([])),
        rollout: Set("parallel".into()),
        builder: Set("netmonitor".into()),
        build_args: Set(json!([])),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .expect("aplicação")
}

pub async fn insert_target(
    ctx: &AppContext,
    app_id: i64,
    probe_id: i64,
    name: &str,
    project: &str,
    requires_approval: bool,
) -> deploy_targets::Model {
    deploy_targets::ActiveModel {
        application_id: Set(app_id),
        name: Set(name.into()),
        probe_id: Set(Some(probe_id)),
        project: Set(project.into()),
        reference: Set("main".into()),
        requires_approval: Set(requires_approval),
        wait_timeout_secs: Set(180),
        auto_rollback: Set(true),
        keep_images: Set(3),
        enabled: Set(true),
        position: Set(0),
        vulnerability_policy: Set("warn".into()),
        require_provenance: Set(false),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .expect("alvo")
}

pub async fn insert_run(
    ctx: &AppContext,
    app_id: i64,
    target_id: i64,
    status: RunStatus,
    log: Option<&str>,
) -> deploy_runs::Model {
    deploy_runs::ActiveModel {
        application_id: Set(app_id),
        target_id: Set(target_id),
        trigger: Set("manual".into()),
        commit_sha: Set(COMMIT_A.into()),
        image_tag: Set(COMMIT_A.into()),
        status: Set(status.as_str().into()),
        log: Set(log.map(str::to_owned)),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .expect("run")
}

pub async fn insert_build(
    ctx: &AppContext,
    app_id: i64,
    status: &str,
    log: Option<&str>,
) -> deploy_builds::Model {
    let now = Utc::now().into();
    deploy_builds::ActiveModel {
        application_id: Set(app_id),
        reference: Set(Some("refs/heads/main".into())),
        commit_sha: Set(COMMIT_A.into()),
        trigger: Set("manual".into()),
        status: Set(status.into()),
        no_cache: Set(false),
        images: Set(json!([])),
        log: Set(log.map(str::to_owned)),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .expect("build")
}

/// A aplicação publicada pelo GitHub Actions: o deploy não passa pelo registry
/// da central.
pub async fn built_by_github(
    ctx: &AppContext,
    app: deploy_applications::Model,
) -> deploy_applications::Model {
    let mut active: deploy_applications::ActiveModel = app.into();
    active.builder = Set("github_actions".into());
    active.update(&ctx.db).await.expect("aplicação")
}

pub async fn at_commit(ctx: &AppContext, run: deploy_runs::Model, commit: &str) {
    let mut active: deploy_runs::ActiveModel = run.into();
    active.commit_sha = Set(commit.into());
    active.image_tag = Set(commit.into());
    active.update(&ctx.db).await.expect("deploy");
}

/// O deploy no ar passa a usar um `.env` que ninguém consegue mais decifrar.
pub async fn break_env_of_live(ctx: &AppContext, target_id: i64) {
    let version = deploy_env_versions::ActiveModel {
        target_id: Set(target_id),
        content_encrypted: Set("ilegível".into()),
        keys: Set(json!([])),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .expect("versão");
    let live = runs::live(&ctx.db, target_id)
        .await
        .expect("consulta")
        .expect("no ar");
    let mut active: deploy_runs::ActiveModel = live.into();
    active.env_version_id = Set(Some(version.id));
    active.update(&ctx.db).await.expect("deploy");
}

enum End {
    Succeed,
    Fail(String),
    /// O canal cai antes da resposta.
    Drop,
}

/// O que o agente de mentira faz com um `StackDeploy`.
pub struct Step {
    stages: Vec<StackStage>,
    end: End,
}

impl Step {
    pub fn succeeds(stages: &[StackStage]) -> Self {
        Self {
            stages: stages.to_vec(),
            end: End::Succeed,
        }
    }

    pub fn fails(stages: &[StackStage], error: &str) -> Self {
        Self {
            stages: stages.to_vec(),
            end: End::Fail(error.into()),
        }
    }

    pub fn drops(stages: &[StackStage]) -> Self {
        Self {
            stages: stages.to_vec(),
            end: End::Drop,
        }
    }
}

/// Um agente que segue um roteiro: um passo por deploy recebido. Depois de
/// cair, reconecta enquanto houver passos.
pub struct FakeAgent(Arc<Mutex<Vec<StackDeployRequest>>>);

impl FakeAgent {
    pub async fn connect(
        ctx: &AppContext,
        probe_id: i64,
        policy: Vec<Permission>,
        steps: Vec<Step>,
    ) -> Self {
        AgentHub::install(ctx);
        let hub = AgentHub::from_context(ctx).expect("hub");
        let received = Arc::new(Mutex::new(Vec::new()));
        let agent = Self(received.clone());
        let open = move || {
            let (tx, rx) = mpsc::channel::<Envelope>(8);
            let session = Arc::new(AgentSession::new(
                probe_id,
                "srv",
                hello(policy.clone()),
                tx,
            ));
            hub.register(session.clone());
            (hub.clone(), session, rx)
        };
        let mut connection = open();
        tokio::spawn(async move {
            let mut steps = steps.into_iter().peekable();
            while let Some(envelope) = connection.2.recv().await {
                let Body::Request {
                    command:
                        Command::Docker {
                            call: DockerCall::StackDeploy { request },
                        },
                    ..
                } = envelope.body
                else {
                    continue;
                };
                let Some(step) = steps.next() else { return };
                let commit = commit_of(&request);
                received.lock().expect("lista").push(request);
                let session = connection.1.clone();
                for stage in step.stages {
                    session.handle(Envelope::reply(
                        envelope.id,
                        Body::Chunk {
                            data: json!(StackChunk::Stage { stage }),
                        },
                    ));
                }
                let outcome = match step.end {
                    End::Succeed => Outcome::Ok {
                        value: json!(StackDeployOutcome {
                            commit,
                            services: Vec::new(),
                            removed_images: 0,
                        }),
                    },
                    End::Fail(message) => Outcome::Err {
                        error: RemoteError::new(ErrorCode::Validation, message),
                    },
                    End::Drop => {
                        connection.0.unregister(&session);
                        if steps.peek().is_none() {
                            return;
                        }
                        tokio::time::sleep(Duration::from_millis(20)).await;
                        connection = open();
                        continue;
                    }
                };
                session.handle(Envelope::reply(envelope.id, Body::Response { outcome }));
            }
        });
        agent
    }

    /// Os commits pedidos, na ordem.
    pub fn commits(&self) -> Vec<String> {
        self.0
            .lock()
            .expect("lista")
            .iter()
            .map(commit_of)
            .collect()
    }
}

fn commit_of(request: &StackDeployRequest) -> String {
    match &request.source {
        StackSource::Git(source) => source.commit.clone(),
        StackSource::Inline { .. } => String::new(),
    }
}

/// `repositório:tag` → digest e origem.
type StoredImages = HashMap<(String, String), (String, Value)>;

/// Um registry em memória.
#[derive(Clone, Default)]
pub struct FakeStore(Arc<Mutex<StoredImages>>);

impl FakeStore {
    pub fn install(ctx: &AppContext) -> Self {
        let store = Self::default();
        ctx.shared_store
            .insert(ImageStores(Arc::new(store.clone())));
        store
    }

    pub fn put(&self, repository: &str, tag: &str, digest: &str, origin: Value) {
        self.0
            .lock()
            .expect("registry")
            .insert((repository.into(), tag.into()), (digest.into(), origin));
    }

    pub fn digest(&self, repository: &str, tag: &str) -> Option<String> {
        self.0
            .lock()
            .expect("registry")
            .get(&(repository.to_string(), tag.to_string()))
            .map(|(digest, _)| digest.clone())
    }
}

#[async_trait]
impl ImageStore for FakeStore {
    async fn ingest(
        &self,
        _ctx: &AppContext,
        _repository: &str,
        _application_id: i64,
        _tags: &[String],
        _archive: TunnelStream,
        _origin: &ImageOrigin,
    ) -> AppResult<String> {
        Err(AppError::conflict("o teste não guarda imagem"))
    }

    async fn find(
        &self,
        _ctx: &AppContext,
        repository: &str,
        tag: &str,
    ) -> AppResult<Option<(String, i64)>> {
        Ok(self.digest(repository, tag).map(|digest| (digest, 1)))
    }

    async fn retag(
        &self,
        _ctx: &AppContext,
        repository: &str,
        tag: &str,
        aliases: &[String],
    ) -> AppResult<()> {
        let mut images = self.0.lock().expect("registry");
        let image = images
            .get(&(repository.to_string(), tag.to_string()))
            .cloned()
            .ok_or_else(|| AppError::not_found("sem imagem"))?;
        for alias in aliases {
            images.insert((repository.to_string(), alias.clone()), image.clone());
        }
        Ok(())
    }

    async fn deliver(
        &self,
        _ctx: &AppContext,
        _repository: &str,
        _tag: &str,
        _architecture: &str,
        _reference: &str,
        _sink: &mut TunnelStream,
    ) -> AppResult<()> {
        Ok(())
    }

    async fn verdict(
        &self,
        _ctx: &AppContext,
        _repository: &str,
        _tag: &str,
        _application_id: i64,
    ) -> AppResult<ScanVerdict> {
        Ok(ScanVerdict::default())
    }

    async fn provenance(
        &self,
        _ctx: &AppContext,
        repository: &str,
        tag: &str,
    ) -> AppResult<Option<Value>> {
        Ok(self
            .0
            .lock()
            .expect("registry")
            .get(&(repository.to_string(), tag.to_string()))
            .map(|(_, origin)| origin.clone()))
    }

    async fn move_namespace(
        &self,
        _txn: &DatabaseTransaction,
        from: &str,
        to: &str,
    ) -> AppResult<()> {
        let mut images = self.0.lock().expect("registry");
        let moved = std::mem::take(&mut *images)
            .into_iter()
            .map(|((repository, tag), image)| {
                let name = repository
                    .strip_prefix(&format!("{from}/"))
                    .map_or_else(|| repository.clone(), |rest| format!("{to}/{rest}"));
                ((name, tag), image)
            })
            .collect();
        *images = moved;
        Ok(())
    }

    async fn namespace_moved(&self, _ctx: &AppContext, _from: &str, _to: &str) {}
}
