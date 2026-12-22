//! Contrato HTTP do gerenciador Docker (ADR 014): toda rota é por host, e o
//! host é um agente — inclusive o desta central. Os testes ligam um agente em
//! memória cuja Engine não responde, para fixar o contrato sem Docker.

use std::sync::Arc;

use async_trait::async_trait;
use backend::app::App;
use loco_rs::{app::AppContext, testing::prelude::*};
use netmonitor_core::models::{audit_logs, deploy_applications, deploy_targets, probes};
use netmonitor_nucleo::{
    services::agent_runtime::{executor::CommandExecutor, tunnel::TunnelOpener},
    services::agents::{
        policy::Permission,
        protocol::{Command, ErrorCode, RemoteError},
        tunnel::TunnelStream,
    },
    services::users::Role,
};
use sea_orm::{ActiveModelTrait, EntityTrait, Set};
use serde_json::Value;
use serial_test::serial;
use tokio::{io::AsyncReadExt, sync::mpsc};
use tokio_util::sync::CancellationToken;

use super::{
    agent_harness::{agent_hello, connect_agent_with, enrolled_agent},
    prepare_data::session_with_role,
};

/// Agente cujo host não tem Docker: toda chamada responde "indisponível".
struct EngineDown;

#[async_trait]
impl CommandExecutor for EngineDown {
    async fn execute(
        &self,
        _command: Command,
        _chunks: mpsc::UnboundedSender<Value>,
        _cancel: CancellationToken,
    ) -> Result<Value, RemoteError> {
        Err(RemoteError::new(
            ErrorCode::Unavailable,
            "Docker Engine indisponível",
        ))
    }
}

/// O conteúdo de qualquer volume, para o teste da exportação.
const VOLUME_BYTES: &[u8] = b"conteudo do volume em tar";

/// Ponte de mentira: o volume é um buffer em memória.
struct FakeVolumes;

#[async_trait]
impl TunnelOpener for FakeVolumes {
    async fn open(&self, _host: &str, _port: u16) -> Result<TunnelStream, RemoteError> {
        Err(RemoteError::new(ErrorCode::Unsupported, "sem banco"))
    }

    async fn open_volume(&self, name: &str) -> Result<TunnelStream, RemoteError> {
        if name != "dados" {
            return Err(RemoteError::new(ErrorCode::NotFound, "volume inexistente"));
        }
        Ok(Box::new(tokio::io::join(VOLUME_BYTES, tokio::io::sink())))
    }
}

/// O host Docker de um agente em memória com a política dada.
async fn docker_host(ctx: &AppContext, policy: Vec<Permission>) -> (probes::Model, String) {
    let (probe, _) = enrolled_agent(ctx, "srv-docker").await;
    connect_agent_with(
        ctx,
        probe.clone(),
        agent_hello(policy),
        Arc::new(EngineDown),
        Arc::new(FakeVolumes),
    )
    .await;
    let base = format!("/api/docker/hosts/agent-{}", probe.id);
    (probe, base)
}

fn read_only() -> Vec<Permission> {
    vec![Permission::Read, Permission::Lifecycle]
}

#[tokio::test]
#[serial]
async fn rotas_exigem_sessao_e_um_host() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        assert_eq!(request.get("/api/docker/hosts").await.status_code(), 401);

        session_with_role(&mut request, &ctx, Role::Viewer).await;
        let hosts = request.get("/api/docker/hosts").await;
        assert_eq!(hosts.status_code(), 200, "{}", hosts.text());
        // A central não tem mais rota sem host nem o alias `local`.
        assert_eq!(request.get("/api/docker/status").await.status_code(), 404);
        assert_eq!(
            request
                .get("/api/docker/hosts/local/status")
                .await
                .status_code(),
            422
        );
        let offline = request.get("/api/docker/hosts/agent-999/status").await;
        assert_eq!(offline.status_code(), 503, "{}", offline.text());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn status_e_listagens_mantem_contrato_sem_engine() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let (_, base) = docker_host(&ctx, read_only()).await;
        session_with_role(&mut request, &ctx, Role::Viewer).await;

        let status = request.get(&format!("{base}/status")).await;
        assert_eq!(status.status_code(), 200, "{}", status.text());
        let body: Value = serde_json::from_str(&status.text()).unwrap();
        assert_eq!(body["available"], false);
        assert!(body.get("reason").is_some());

        for path in ["/containers", "/volumes", "/networks", "/images"] {
            let response = request.get(&format!("{base}{path}")).await;
            assert_eq!(response.status_code(), 200, "{path}: {}", response.text());
            let body: Value = serde_json::from_str(&response.text()).unwrap();
            assert_eq!(body["available"], false, "{path}: {body}");
            assert!(
                body["data"].as_array().unwrap().is_empty(),
                "{path}: {body}"
            );
        }

        let metrics = request.get(&format!("{base}/metrics")).await;
        assert_eq!(metrics.status_code(), 200, "{}", metrics.text());
        let body: Value = serde_json::from_str(&metrics.text()).unwrap();
        assert_eq!(body["dockerAvailable"], false);
        assert!(body["containers"].is_array());
        assert!(body["collectedAt"].is_string());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn somente_administrador_controla_a_engine() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let (_, base) = docker_host(&ctx, read_only()).await;
        session_with_role(&mut request, &ctx, Role::Operator).await;
        let response = request
            .post(&format!("{base}/networks"))
            .json(&serde_json::json!({ "name": "rede-teste" }))
            .await;
        assert_eq!(response.status_code(), 403, "{}", response.text());

        let export = request.get(&format!("{base}/volumes/dados/export")).await;
        assert_eq!(export.status_code(), 403, "{}", export.text());

        let clear_logs = request
            .delete(&format!("{base}/containers/exemplo/logs"))
            .await;
        assert_eq!(clear_logs.status_code(), 403, "{}", clear_logs.text());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn entradas_invalidas_falham_antes_de_tocar_na_engine() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let (_, base) = docker_host(&ctx, read_only()).await;
        session_with_role(&mut request, &ctx, Role::Admin).await;

        let network = request
            .post(&format!("{base}/networks"))
            .json(&serde_json::json!({ "name": "", "driver": "bridge" }))
            .await;
        assert_eq!(network.status_code(), 422, "{}", network.text());

        let logs = request
            .get(&format!("{base}/containers/exemplo/logs?tail=10001"))
            .await;
        assert_eq!(logs.status_code(), 422, "{}", logs.text());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn exportacao_de_volume_atravessa_a_ponte_do_agente() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let (_, base) = docker_host(&ctx, vec![Permission::Read, Permission::VolumeExport]).await;
        session_with_role(&mut request, &ctx, Role::Admin).await;

        let export = request.get(&format!("{base}/volumes/dados/export")).await;
        assert_eq!(export.status_code(), 200, "{}", export.text());
        let disposition = export
            .header("content-disposition")
            .to_str()
            .unwrap()
            .to_string();
        assert!(disposition.contains("volume-dados-"), "{disposition}");
        let mut unpacked = Vec::new();
        async_compression::tokio::bufread::GzipDecoder::new(export.as_bytes().as_ref())
            .read_to_end(&mut unpacked)
            .await
            .expect("gzip válido");
        assert_eq!(unpacked, VOLUME_BYTES, "o tar chega idêntico");

        // Volume inexistente: a recusa do agente chega como 404.
        let missing = request.get(&format!("{base}/volumes/outro/export")).await;
        assert_eq!(missing.status_code(), 404, "{}", missing.text());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn exportacao_respeita_a_politica_anunciada_pelo_agente() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let (_, base) = docker_host(&ctx, read_only()).await;
        session_with_role(&mut request, &ctx, Role::Admin).await;

        let export = request.get(&format!("{base}/volumes/dados/export")).await;
        assert_eq!(export.status_code(), 403, "{}", export.text());
        assert!(export.text().contains("volume_export"), "{}", export.text());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn compose_nao_troca_a_versao_de_um_alvo_de_deploy() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let policy = vec![Permission::Read, Permission::Compose];
        let (probe, base) = docker_host(&ctx, policy).await;
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let application = deploy_applications::ActiveModel {
            name: Set("Loja".into()),
            slug: Set("loja".into()),
            repository: Set("acme/loja".into()),
            compose_files: Set(serde_json::json!(["docker-compose.yml"])),
            image_tag_variable: Set("IMAGE_TAG".into()),
            images: Set(serde_json::json!([])),
            rollout: Set("parallel".into()),
            builder: Set("netmonitor".into()),
            build_args: Set(serde_json::json!([])),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .expect("aplicação");
        deploy_targets::ActiveModel {
            application_id: Set(application.id),
            name: Set("Produção".into()),
            probe_id: Set(Some(probe.id)),
            project: Set("loja-prod".into()),
            reference: Set("main".into()),
            requires_approval: Set(false),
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
        .expect("alvo");

        for (project, action, status) in [
            ("loja-prod", "up", 409),
            ("loja-prod", "pull", 409),
            ("loja-prod", "restart", 202),
            ("outro", "up", 202),
        ] {
            let response = request
                .post(&format!("{base}/compose/{project}"))
                .json(&serde_json::json!({ "action": action }))
                .await;
            assert_eq!(
                response.status_code(),
                status,
                "{project} {action}: {}",
                response.text()
            );
            if status == 409 {
                assert!(response.text().contains("Deploys"), "{}", response.text());
            }
        }
    })
    .await;
}

#[tokio::test]
#[serial]
async fn limpeza_sem_confirmacao_fica_na_auditoria() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let (_, base) = docker_host(&ctx, read_only()).await;
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let response = request.post(&format!("{base}/images/prune")).await;
        assert_eq!(response.status_code(), 503, "{}", response.text());
        let logs = audit_logs::Entity::find()
            .all(&ctx.db)
            .await
            .expect("auditoria");
        assert!(
            logs.iter().any(|log| log
                .description
                .as_deref()
                .is_some_and(|text| text.contains("sem confirmação"))),
            "{logs:?}"
        );
    })
    .await;
}
