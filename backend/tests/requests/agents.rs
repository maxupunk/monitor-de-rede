//! Agentes remotos (ADR 011): cadastro, enrollment, canal, Docker por host,
//! pump de tarefas e histórico — com a central e um agente em memória.

use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use backend::app::App;
use chrono::Utc;
use loco_rs::{app::AppContext, testing::prelude::*};
use netmonitor_core::models::{devices, monitor_results, monitors, probes};
use netmonitor_nucleo::{
    services::agent_runtime::{executor::CommandExecutor, tunnel::LocalTunnelOpener},
    services::agents::{
        background,
        connection::{self, HandshakeError},
        delivery::DeliveryLedger,
        hub::AgentHub,
        inbound,
        policy::{Permission, Policy},
        protocol::{
            AgentEvent, Body, Capability, Command, DockerCall, Envelope, Hello, RemoteError,
            WireFrame, PROTOCOL_VERSION,
        },
        service::{to_view, AgentService},
    },
    services::events::EventBus,
    services::probes::{dispatcher, DEFAULT_VPN_PROBE_TOKEN},
    services::shared::crypto::sha256_hex,
    services::telemetry::rollup::{ContainerRollup, HostRollup, MetricsRollup},
    services::users::Role,
    views::docker::{DockerLiveSnapshot, DockerStatusResponse},
};
use netmonitor_servers::docker::{
    engine,
    hosts::{self, HostKey},
};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, IntoActiveModel, QueryFilter, Set};
use serde_json::{json, Value};
use serial_test::serial;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::{
    agent_harness::{connect_agent_with, enrolled_agent},
    prepare_data::session_with_role,
};

fn json_of(text: &str) -> Value {
    serde_json::from_str(text).expect("resposta JSON")
}

/// Executor falso do lado do agente: responde como um host com dois
/// containers e mede monitores sempre `up`.
struct FakeExecutor;

#[async_trait]
impl CommandExecutor for FakeExecutor {
    async fn execute(
        &self,
        command: Command,
        _chunks: mpsc::UnboundedSender<Value>,
        _cancel: CancellationToken,
    ) -> Result<Value, RemoteError> {
        Ok(match command {
            Command::Docker {
                call: DockerCall::ListContainers,
            } => json!([
                { "Id": "b", "Names": ["/web"], "State": "running", "Labels": {} },
                { "Id": "a", "Names": ["/api"], "State": "exited", "Labels": {} }
            ]),
            Command::Docker {
                call: DockerCall::Status,
            } => json!({
                "version": { "Version": "27.1.0" },
                "info": { "Name": "srv-remoto", "NCPU": 8 }
            }),
            Command::Monitor { .. } => json!({
                "success": true, "status": "up",
                "startedAt": Utc::now(), "finishedAt": Utc::now(),
                "durationMs": 3, "message": "ok", "metrics": [], "data": {}
            }),
            _ => Value::Null,
        })
    }
}

fn hello() -> Hello {
    Hello {
        protocol: PROTOCOL_VERSION,
        agent_version: "0.1.0".into(),
        hostname: "srv-remoto".into(),
        os: "Debian".into(),
        arch: "x86_64".into(),
        in_container: false,
        policy: vec![Permission::Read, Permission::Lifecycle, Permission::Monitor],
        docker: Capability {
            available: true,
            version: Some("27.1.0".into()),
            reason: None,
        },
        compose: Capability::default(),
    }
}

/// Liga a central a um agente em memória, sem ponte de banco liberada.
async fn connect_agent(ctx: &AppContext, probe: probes::Model) -> tokio::task::JoinHandle<()> {
    connect_agent_with(
        ctx,
        probe,
        hello(),
        Arc::new(FakeExecutor),
        Arc::new(LocalTunnelOpener::new(Policy::default(), Vec::new())),
    )
    .await
}

#[tokio::test]
#[serial]
async fn cadastro_emite_codigo_de_uso_unico_trocado_por_token() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let created = request
            .post("/api/agents")
            .json(&json!({ "name": "srv-01" }))
            .await;
        assert_eq!(created.status_code(), 201, "{}", created.text());
        let body = json_of(&created.text());
        let code = body["enrollment"]["code"]
            .as_str()
            .expect("código")
            .to_string();
        assert!(code.starts_with("nma_"));
        assert!(body["enrollment"]["commands"]["dockerCommand"]
            .as_str()
            .unwrap()
            .contains(&code));
        assert!(body["enrollment"]["commands"]["systemdCommand"]
            .as_str()
            .unwrap()
            .contains("install.sh"));
        assert_eq!(body["agent"]["status"], "pending");
        assert_eq!(
            body["agent"]["hostKey"],
            format!("agent-{}", body["agent"]["id"])
        );

        let enrolled = request
            .post("/api/agents/enroll")
            .json(&json!({ "code": code }))
            .await;
        assert_eq!(enrolled.status_code(), 200, "{}", enrolled.text());
        let token = json_of(&enrolled.text())["token"]
            .as_str()
            .expect("token")
            .to_string();
        let id = body["agent"]["id"].as_i64().expect("id");
        let saved = probes::Entity::find_by_id(id)
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            saved.token_hash,
            sha256_hex(&token),
            "o banco guarda só o hash"
        );

        let again = request
            .post("/api/agents/enroll")
            .json(&json!({ "code": code }))
            .await;
        assert_eq!(again.status_code(), 401, "código de uso único");

        let listed = json_of(&request.get("/api/agents").await.text());
        assert_eq!(listed.as_array().map(Vec::len), Some(1));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn comandos_de_instalacao_usam_os_enderecos_deste_servidor() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let saved = request
            .put("/api/server-addresses")
            .json(&json!({
                "overrides": { "public": "monitor.exemplo.com" },
                "custom": [{ "label": "Filial", "value": "172.20.0.5:9000" }],
                "preferredId": "public"
            }))
            .await;
        assert_eq!(saved.status_code(), 200, "{}", saved.text());
        let custom_id = json_of(&saved.text())["data"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["kind"] == "custom")
            .and_then(|entry| entry["id"].as_str())
            .expect("id do personalizado")
            .to_string();
        // A lista já traz a URL de cada caminho — a mesma dos comandos de
        // instalação, que o MCP e outras telas reaproveitam.
        let custom = json_of(&saved.text())["data"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["kind"] == "custom")
            .cloned()
            .unwrap();
        assert_eq!(custom["url"], "http://172.20.0.5:9000");

        // Sem dispositivo vinculado, o padrão é o preferido do operador — e
        // não a origem de quem abriu a tela.
        let created = json_of(
            &request
                .post("/api/agents")
                .json(&json!({ "name": "srv-dns" }))
                .await
                .text(),
        );
        let commands = &created["enrollment"]["commands"];
        assert_eq!(commands["addressId"], "public");
        assert!(commands["serverUrl"]
            .as_str()
            .unwrap()
            .starts_with("http://monitor.exemplo.com:"));
        let code = created["enrollment"]["code"].as_str().unwrap().to_string();

        let other = request
            .post("/api/agents/install-commands")
            .json(&json!({ "code": code, "addressId": custom_id }))
            .await;
        assert_eq!(other.status_code(), 200, "{}", other.text());
        let other = json_of(&other.text());
        assert_eq!(
            other["serverUrl"], "http://172.20.0.5:9000",
            "a porta digitada vale"
        );
        assert!(other["systemdCommand"]
            .as_str()
            .unwrap()
            .contains("AGENT_SERVER_URL=http://172.20.0.5:9000"));

        let bad_code = request
            .post("/api/agents/install-commands")
            .json(&json!({ "code": "nma_x; rm -rf /", "addressId": "public" }))
            .await;
        assert_eq!(bad_code.status_code(), 422);
        let unknown = request
            .post("/api/agents/install-commands")
            .json(&json!({ "code": code, "addressId": "inexistente" }))
            .await;
        assert_eq!(unknown.status_code(), 422);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn com_dominio_cadastrado_os_comandos_usam_o_dominio_por_padrao() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let saved = request
            .put("/api/server-addresses")
            .json(&json!({
                "overrides": {
                    "public": "200.1.2.3",
                    "domain": "https://Monitor.Exemplo.com"
                },
                "custom": [],
                "preferredId": null
            }))
            .await;
        assert_eq!(saved.status_code(), 200, "{}", saved.text());
        let saved = json_of(&saved.text());
        assert_eq!(
            saved["domainHttps"], true,
            "o esquema digitado liga o HTTPS"
        );
        let domain = saved["data"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["kind"] == "domain")
            .expect("domínio na lista")
            .clone();
        assert_eq!(domain["value"], "monitor.exemplo.com", "guarda só o host");
        assert_eq!(domain["https"], true);

        let created = json_of(
            &request
                .post("/api/agents")
                .json(&json!({ "name": "srv-web" }))
                .await
                .text(),
        );
        let commands = &created["enrollment"]["commands"];
        assert_eq!(commands["addressId"], "domain");
        assert_eq!(commands["serverUrl"], "https://monitor.exemplo.com");

        let ip = request
            .put("/api/server-addresses")
            .json(&json!({ "overrides": { "domain": "10.0.0.5" }, "custom": [] }))
            .await;
        assert_eq!(ip.status_code(), 422, "IP não é domínio");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn so_admin_cadastra_ou_revoga_agentes() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session_with_role(&mut request, &ctx, Role::Operator).await;
        assert_eq!(request.get("/api/agents").await.status_code(), 200);
        let denied = request
            .post("/api/agents")
            .json(&json!({ "name": "x" }))
            .await;
        assert_eq!(denied.status_code(), 403);
        let (probe, _) = enrolled_agent(&ctx, "srv-02").await;
        let revoke = request
            .post(&format!("/api/agents/{}/revoke", probe.id))
            .await;
        assert_eq!(revoke.status_code(), 403);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn canal_recusa_token_padrao_e_origem_fora_do_tunel() {
    request_with_config::<App, _, _>(RequestConfig::default(), |_request, ctx| async move {
        let service = AgentService::new(&ctx.db);
        // Probe comum com o token compartilhado: vale no HTTP legado, nunca no canal.
        probes::ActiveModel {
            name: Set("probe-lan".into()),
            token_hash: Set(sha256_hex(DEFAULT_VPN_PROBE_TOKEN)),
            status: Set("pending".into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        assert!(service
            .authenticate(DEFAULT_VPN_PROBE_TOKEN, None)
            .await
            .is_err());

        let device = devices::ActiveModel {
            name: Set("srv-vpn".into()),
            r#type: Set("server".into()),
            ip_address: Set(Some("10.8.0.9".into())),
            access_mode: Set(Some("vpn".into())),
            status: Set("unknown".into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        let (probe, token) = enrolled_agent(&ctx, "srv-vpn").await;
        let mut active = probe.into_active_model();
        active.device_id = Set(Some(device.id));
        active.update(&ctx.db).await.unwrap();

        let tunnel = "10.8.0.9".parse().ok();
        let outside = "200.10.20.30".parse().ok();
        assert!(service.authenticate(&token, tunnel).await.is_ok());
        assert!(service.authenticate(&token, outside).await.is_err());
        assert!(service.authenticate("errado", tunnel).await.is_err());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn docker_do_host_remoto_atravessa_o_canal_com_o_mesmo_mapeamento() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let (probe, _) = enrolled_agent(&ctx, "srv-remoto").await;
        let agent = connect_agent(&ctx, probe.clone()).await;

        let saved = probes::Entity::find_by_id(probe.id)
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.status, "online");
        assert_eq!(saved.version.as_deref(), Some("0.1.0"));

        let host = hosts::resolve(&ctx, HostKey::agent(probe.id)).expect("host remoto");
        let containers = engine::list_containers(host.engine.as_ref())
            .await
            .expect("lista");
        assert_eq!(containers.len(), 2);
        assert_eq!(
            containers[0].names,
            vec!["/api"],
            "ordenados pelo mapeamento central"
        );
        let status = engine::status(host.engine.as_ref()).await;
        assert!(status.available);
        assert_eq!(status.engine_version.as_deref(), Some("27.1.0"));

        session_with_role(&mut request, &ctx, Role::Viewer).await;
        let path = format!("/api/docker/hosts/agent-{}/containers", probe.id);
        let response = request.get(&path).await;
        assert_eq!(response.status_code(), 200, "{}", response.text());
        assert_eq!(
            json_of(&response.text())["data"].as_array().map(Vec::len),
            Some(2)
        );

        let hosts_list = json_of(&request.get("/api/docker/hosts").await.text());
        let remote = hosts_list
            .as_array()
            .unwrap()
            .iter()
            .find(|host| host["key"] == format!("agent-{}", probe.id))
            .expect("host do agente na lista");
        assert_eq!(remote["online"], true);
        assert_eq!(remote["kind"], "agent");

        // Política anunciada barra antes de enviar: update não foi liberado.
        let forbidden = request
            .post(&format!(
                "/api/docker/hosts/agent-{}/containers/web/stop",
                probe.id
            ))
            .await;
        assert_eq!(forbidden.status_code(), 403, "viewer não muta");

        agent.abort();
        for _ in 0..100 {
            let current = probes::Entity::find_by_id(probe.id)
                .one(&ctx.db)
                .await
                .unwrap()
                .unwrap();
            if current.status == "offline" {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("a queda do canal não marcou o agente offline");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn rotas_por_host_validam_a_chave_e_a_conexao() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session_with_role(&mut request, &ctx, Role::Viewer).await;
        // `local` não é mais chave: o Docker da central é o do agente local.
        assert_eq!(
            request
                .get("/api/docker/hosts/local/status")
                .await
                .status_code(),
            422
        );
        assert_eq!(
            request
                .get("/api/docker/hosts/remoto/status")
                .await
                .status_code(),
            422
        );
        let offline = request.get("/api/docker/hosts/agent-999/containers").await;
        assert_eq!(offline.status_code(), 503, "{}", offline.text());
        // Histórico é do banco: responde mesmo sem o agente conectado.
        let history = request
            .get("/api/docker/hosts/agent-999/history?range=24h")
            .await;
        assert_eq!(history.status_code(), 200, "{}", history.text());
        assert_eq!(json_of(&history.text())["stepMinutes"], 5);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn pump_entrega_o_monitor_ao_agente_e_o_resultado_volta_com_o_probe() {
    request_with_config::<App, _, _>(RequestConfig::default(), |_request, ctx| async move {
        let (probe, _) = enrolled_agent(&ctx, "srv-monitor").await;
        let _agent = connect_agent(&ctx, probe.clone()).await;
        let monitor = monitors::ActiveModel {
            probe_id: Set(Some(probe.id)),
            r#type: Set("ping".into()),
            name: Set("gateway do site".into()),
            configuration: Set(json!({ "host": "127.0.0.1" })),
            interval_seconds: Set(60),
            timeout_seconds: Set(5),
            retry_count: Set(1),
            enabled: Set(true),
            status: Set("unknown".into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        dispatcher::dispatch_task(
            &ctx.db,
            probe.id,
            &dispatcher::ProbeTask {
                id: dispatcher::task_id(monitor.id, Utc::now()),
                monitor_id: monitor.id,
                task_type: "ping".into(),
                timeout_ms: 2_000,
                payload: json!({ "host": "127.0.0.1" }),
            },
        )
        .await
        .unwrap();

        let session = AgentHub::from_context(&ctx)
            .unwrap()
            .get(probe.id)
            .expect("sessão");
        background::pump_session(&ctx, &session)
            .await
            .expect("pump");
        for _ in 0..100 {
            let results = monitor_results::Entity::find()
                .filter(monitor_results::Column::MonitorId.eq(monitor.id))
                .all(&ctx.db)
                .await
                .unwrap();
            if let Some(result) = results.first() {
                assert_eq!(result.probe_id, Some(probe.id));
                assert_eq!(result.status, "up");
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("o resultado do agente não chegou");
    })
    .await;
}

fn rollup(bucket_at: chrono::DateTime<Utc>, cpu: f64) -> MetricsRollup {
    MetricsRollup {
        bucket_at,
        samples: 6,
        host: Some(HostRollup {
            cpu_avg: cpu,
            cpu_max: cpu + 10.0,
            memory_used_avg: 1_000.0,
            memory_total: 4_000,
            load1: 0.5,
            net_rx_bps: 10.0,
            net_tx_bps: 20.0,
            disks: Vec::new(),
        }),
        containers: vec![ContainerRollup {
            name: "web".into(),
            project: Some("portal".into()),
            cpu_avg: cpu / 2.0,
            cpu_max: cpu,
            memory_avg: 100.0,
            memory_max: 200,
            net_rx_bytes: 300,
            net_tx_bytes: 400,
            block_read_bytes: 0,
            block_write_bytes: 0,
        }],
    }
}

#[tokio::test]
#[serial]
async fn rollup_do_agente_vira_historico_e_reenvio_nao_duplica() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let (probe, _) = enrolled_agent(&ctx, "srv-historico").await;
        let bucket = netmonitor_nucleo::services::telemetry::rollup::bucket_of(Utc::now());
        for cpu in [40.0, 60.0] {
            inbound::store(
                &ctx,
                probe.id,
                &AgentEvent::MetricsRollup {
                    rollup: Box::new(rollup(bucket, cpu)),
                },
                Utc::now(),
            )
            .await
            .expect("gravado");
        }
        session_with_role(&mut request, &ctx, Role::Viewer).await;
        let history = json_of(
            &request
                .get(&format!(
                    "/api/docker/hosts/agent-{}/history?range=1h",
                    probe.id
                ))
                .await
                .text(),
        );
        let points = history["host"].as_array().expect("série");
        assert_eq!(
            points.len(),
            1,
            "o mesmo minuto é substituído, não duplicado"
        );
        assert_eq!(points[0]["cpuAvg"], 60.0);
        assert_eq!(history["containers"][0]["name"], "web");
        assert_eq!(history["containers"][0]["netRxBytes"], 300);

        let container = json_of(
            &request
                .get(&format!(
                    "/api/docker/hosts/agent-{}/history/containers/web?range=1h",
                    probe.id
                ))
                .await
                .text(),
        );
        assert_eq!(container["points"].as_array().map(Vec::len), Some(1));

        // Remover o agente leva o histórico junto.
        AgentService::new(&ctx.db)
            .delete(probe.id)
            .await
            .expect("remoção");
        let empty = json_of(
            &request
                .get(&format!(
                    "/api/docker/hosts/agent-{}/history?range=1h",
                    probe.id
                ))
                .await
                .text(),
        );
        assert!(empty["host"].as_array().unwrap().is_empty());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn snapshot_do_agente_fica_guardado_para_quem_assinar_depois() {
    request_with_config::<App, _, _>(RequestConfig::default(), |_request, ctx| async move {
        let snapshot = DockerLiveSnapshot {
            host_key: "local".into(),
            status: DockerStatusResponse {
                available: true,
                reason: None,
                engine_version: None,
                api_version: None,
                name: None,
                operating_system: None,
                architecture: None,
                cpus: None,
                memory_total_bytes: None,
                containers: None,
                containers_running: None,
                containers_stopped: None,
                images: None,
            },
            containers: Vec::new(),
            metrics: serde_json::from_value(json!({
                "dockerAvailable": true, "unavailableReason": null,
                "failedContainerCount": 0, "collectedAt": "", "containers": []
            }))
            .unwrap(),
        };
        inbound::publish_live(
            &ctx,
            77,
            AgentEvent::DockerLive {
                snapshot: Box::new(snapshot),
            },
        );
        let bus = EventBus::from_context(&ctx).unwrap();
        let stored = bus
            .current_snapshots()
            .into_iter()
            .find(|event| event.event_type == "docker:snapshot")
            .expect("snapshot guardado");
        assert_eq!(
            stored.payload["hostKey"], "agent-77",
            "a central carimba a chave do host"
        );
        bus.forget_snapshots("agent-77");
        assert!(bus
            .current_snapshots()
            .iter()
            .all(|event| event.payload["hostKey"] != "agent-77"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn peer_da_vpn_com_agente_leva_a_instalacao_no_script_linux() {
    let dir = std::env::temp_dir().join(format!("wg-agente-{}", std::process::id()));
    std::env::set_var("WG_CONFIG_DIR", &dir);
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session_with_role(&mut request, &ctx, Role::Admin).await;
        request
            .put("/api/vpn/server")
            .json(&json!({ "cidr": "10.8.0.0/24", "publicEndpoint": "vpn.exemplo.com.br" }))
            .await;
        let created = request
            .post("/api/vpn/peers")
            .json(&json!({ "name": "srv-docker", "profile": "linux", "installAgent": true }))
            .await;
        assert_eq!(created.status_code(), 201, "{}", created.text());
        let body = json_of(&created.text());
        let device_id = body["device"]["id"].as_i64().expect("dispositivo");

        let script = serde_json::to_string(&body["artifact"]).expect("artefato");
        assert!(
            script.contains("/api/agents/install.sh"),
            "o script instala o agente"
        );
        assert!(
            script.contains("AGENT_ENROLL_CODE='nma_"),
            "com código de uso único"
        );
        assert!(
            script.contains("http://10.8.0.1:"),
            "pela central dentro do túnel"
        );

        let agents = json_of(&request.get("/api/agents").await.text());
        let agent = &agents.as_array().expect("lista")[0];
        assert_eq!(agent["deviceId"], device_id);
        assert_eq!(agent["enforceTunnelIp"], true);
        assert_eq!(agent["deviceIp"], "10.8.0.2");
    })
    .await;
    let _ = std::fs::remove_dir_all(dir);
}

/// O servidor que se conectou pelo domínio entra na VPN com o mesmo cadastro:
/// o peer novo recebe o agente que já existia, que passa a exigir o túnel.
#[tokio::test]
#[serial]
async fn servidor_ja_cadastrado_passa_para_a_vpn_sem_virar_outro() {
    let dir = std::env::temp_dir().join(format!("wg-mover-{}", std::process::id()));
    std::env::set_var("WG_CONFIG_DIR", &dir);
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session_with_role(&mut request, &ctx, Role::Admin).await;
        request
            .put("/api/vpn/server")
            .json(&json!({ "cidr": "10.8.0.0/24", "publicEndpoint": "200.1.2.3" }))
            .await;
        let created = request
            .post("/api/agents")
            .json(&json!({ "name": "srv-producao", "siteId": null, "deviceId": null }))
            .await;
        assert_eq!(created.status_code(), 201, "{}", created.text());
        let agent_id = json_of(&created.text())["agent"]["id"]
            .as_i64()
            .expect("agente");

        let peer = request
            .post("/api/vpn/peers")
            .json(&json!({ "name": "srv-producao", "profile": "linux", "agentId": agent_id }))
            .await;
        assert_eq!(peer.status_code(), 201, "{}", peer.text());
        let body = json_of(&peer.text());
        let device_id = body["device"]["id"].as_i64().expect("dispositivo");
        let script = serde_json::to_string(&body["artifact"]).expect("artefato");
        assert!(
            script.contains("AGENT_ENROLL_CODE='nma_") && script.contains("http://10.8.0.1:"),
            "o script reinstala o agente pela central dentro do túnel"
        );

        let agents = json_of(&request.get("/api/agents").await.text());
        let agents = agents.as_array().expect("lista");
        assert_eq!(agents.len(), 1, "nenhum segundo cadastro");
        assert_eq!(agents[0]["id"], agent_id);
        assert_eq!(agents[0]["deviceId"], device_id);
        assert_eq!(agents[0]["enforceTunnelIp"], true);

        // Já na VPN: um segundo túnel para o mesmo servidor é recusado, e o
        // peer não é criado.
        let again = request
            .post("/api/vpn/peers")
            .json(&json!({ "name": "srv-outro", "profile": "linux", "agentId": agent_id }))
            .await;
        assert_eq!(again.status_code(), 400, "{}", again.text());
        let peers = json_of(&request.get("/api/vpn/peers").await.text());
        assert_eq!(peers.as_array().expect("peers").len(), 1);
    })
    .await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
#[serial]
async fn compose_e_aceito_e_o_resultado_segue_pelo_sse() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let (probe, _) = enrolled_agent(&ctx, "srv-compose").await;
        let _agent = connect_agent(&ctx, probe.clone()).await;
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let response = request
            .post(&format!(
                "/api/docker/hosts/agent-{}/compose/portal",
                probe.id
            ))
            .json(&json!({ "action": "up" }))
            .await;
        assert_eq!(response.status_code(), 202, "{}", response.text());
        let accepted = json_of(&response.text());
        assert_eq!(accepted["kind"], "compose");
        assert_eq!(accepted["hostKey"], format!("agent-{}", probe.id));
        assert!(accepted["operationId"].is_string());
    })
    .await;
}

/// Central e agente sobem juntos: um agente de outra versão do protocolo é
/// recusado no handshake, com a mensagem de qual lado atualizar, e não entra
/// no hub.
#[tokio::test]
#[serial]
async fn handshake_recusa_agente_de_outra_versao_do_protocolo() {
    request_with_config::<App, _, _>(RequestConfig::default(), |_request, ctx| async move {
        let (probe, _) = enrolled_agent(&ctx, "antigo").await;
        let probe_id = probe.id;
        let (to_server, incoming) = mpsc::channel(4);
        let (outgoing, _from_server) = mpsc::channel(4);
        let old = Hello {
            protocol: PROTOCOL_VERSION - 1,
            ..hello()
        };
        to_server
            .send(WireFrame::Text(
                Envelope::new(Body::Hello(old)).encode().unwrap(),
            ))
            .await
            .unwrap();

        let error = connection::serve(ctx.clone(), probe, incoming, outgoing)
            .await
            .expect_err("versão diferente é recusada");
        assert!(matches!(error, HandshakeError::Protocol(v) if v == PROTOCOL_VERSION - 1));
        assert!(error.to_string().contains("atualize"), "{error}");
        assert!(AgentHub::from_context(&ctx)
            .unwrap()
            .get(probe_id)
            .is_none());

        // A recusa fica registrada para a tela dizer "desatualizado" (ADR 031)…
        let refused = probes::Entity::find_by_id(probe_id)
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            refused.refused_protocol,
            Some(i32::from(PROTOCOL_VERSION - 1))
        );
        assert!(refused.refused_at.is_some());
        let view = to_view(&refused, None, false);
        let refusal = view.refusal.expect("recusa na view");
        assert!(refusal.agent_older);
        assert_eq!(refusal.central_protocol, PROTOCOL_VERSION);

        // …e some quando o agente volta na versão certa.
        let connected = AgentService::new(&ctx.db)
            .mark_connected(refused, &hello())
            .await
            .unwrap();
        assert_eq!(connected.refused_protocol, None);
        assert!(to_view(&connected, None, true).refusal.is_none());
    })
    .await;
}

/// O agente da versão anterior, num WebSocket de verdade, lê o código 4426 e a
/// versão da central — o que dispara a autoatualização dele (ADR 031).
#[tokio::test]
#[serial]
async fn agente_do_protocolo_anterior_recebe_o_fechamento_4426() {
    request_with_config::<App, _, _>(RequestConfig::default(), |_request, ctx| async move {
        use futures::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::{client::IntoClientRequest, Message};

        let (_, token) = enrolled_agent(&ctx, "srv-12").await;
        let router = loco_rs::controller::AppRoutes::empty()
            .add_route(netmonitor_nucleo::controllers::agents::agent_routes())
            .to_router::<App>(ctx.clone(), axum::Router::new())
            .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .await
        });

        let mut request = format!("ws://{address}/agents/connect")
            .into_client_request()
            .unwrap();
        request
            .headers_mut()
            .insert("x-probe-token", token.parse().unwrap());
        let (mut socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
        let old = Envelope {
            v: 12,
            id: uuid::Uuid::new_v4(),
            body: Body::Hello(Hello {
                protocol: 12,
                ..hello()
            }),
        };
        socket
            .send(Message::Text(old.encode().unwrap().into()))
            .await
            .unwrap();
        let close = tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(Ok(message)) = socket.next().await {
                if let Message::Close(frame) = message {
                    return frame;
                }
            }
            None
        })
        .await
        .unwrap()
        .expect("fechamento com motivo");
        assert_eq!(u16::from(close.code), 4426);
        assert_eq!(
            close.reason.as_str(),
            format!("protocolo {PROTOCOL_VERSION}")
        );
        server.abort();
    })
    .await;
}

/// O agente recusado por versão lê, sem login, o protocolo da central e o
/// hash de cada binário publicado antes de se atualizar (ADR 031).
#[tokio::test]
#[serial]
async fn release_descreve_protocolo_e_binarios_publicados() {
    let dist = tempfile::tempdir().unwrap();
    std::fs::write(dist.path().join("netmonitor-agent-x86_64"), b"abc").unwrap();
    std::env::set_var("AGENT_DIST_DIR", dist.path());
    request_with_config::<App, _, _>(RequestConfig::default(), |request, _ctx| async move {
        let response = request.get("/api/agents/release").await;
        assert_eq!(response.status_code(), 200, "{}", response.text());
        let body = json_of(&response.text());
        assert_eq!(body["protocol"], PROTOCOL_VERSION);
        assert!(body["build"].is_string(), "build ausente: {body}");
        let binaries = body["binaries"].as_array().unwrap();
        assert_eq!(binaries.len(), 1, "só o que existe na pasta: {body}");
        assert_eq!(binaries[0]["arch"], "x86_64");
        assert_eq!(binaries[0]["size"], 3);
        assert_eq!(
            binaries[0]["sha256"],
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    })
    .await;
    std::env::remove_var("AGENT_DIST_DIR");
}

#[tokio::test]
#[serial]
async fn atualizacao_sob_demanda_exige_admin_recusa_offline_e_evita_lote_duplicado() {
    let dist = tempfile::tempdir().unwrap();
    std::fs::write(dist.path().join("netmonitor-agent-x86_64"), b"abc").unwrap();
    std::env::set_var("AGENT_DIST_DIR", dist.path());
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let (probe, _) = enrolled_agent(&ctx, "srv-remoto").await;

        // Não-admin (operator) recebe 403.
        let op = super::prepare_data::init_operator(&ctx).await;
        let mut active: netmonitor_core::models::users::ActiveModel = op.user.into();
        active.role = Set("operator".into());
        active.area_roles = Set(Some(json!({ "servers": "operator" })));
        let op_user = active.update(&ctx.db).await.expect("operator");
        let (header, value) = super::prepare_data::auth_header(&op.token);
        request.add_header(header.clone(), value);

        let forbidden_one = request
            .post(&format!("/api/agents/{}/update", probe.id))
            .await;
        assert_eq!(forbidden_one.status_code(), 403, "{}", forbidden_one.text());
        let forbidden_all = request.post("/api/agents/update-all").await;
        assert_eq!(forbidden_all.status_code(), 403, "{}", forbidden_all.text());
        let forbidden_cancel = request.post("/api/agents/update/cancel").await;
        assert_eq!(
            forbidden_cancel.status_code(),
            403,
            "{}",
            forbidden_cancel.text()
        );

        // Troca para admin.
        let mut active: netmonitor_core::models::users::ActiveModel = op_user.into();
        active.role = Set("admin".into());
        active.update(&ctx.db).await.expect("admin");

        // Agente offline -> 422.
        let offline = request
            .post(&format!("/api/agents/{}/update", probe.id))
            .await;
        assert_eq!(offline.status_code(), 422, "{}", offline.text());

        // Conecta o agente no hub com versão antiga e inicia um lote -> 202.
        let (tx, _rx) = mpsc::channel(4);
        let session = std::sync::Arc::new(netmonitor_core::agents::session::AgentSession::new(
            probe.id,
            probe.name.clone(),
            Hello {
                agent_version: "0.1.0".into(),
                ..hello()
            },
            tx,
        ));
        AgentHub::from_context(&ctx)
            .expect("hub")
            .register(session.clone());

        let started = request
            .post(&format!("/api/agents/{}/update", probe.id))
            .await;
        assert_eq!(started.status_code(), 202, "{}", started.text());
        let batch = json_of(&started.text());
        assert_eq!(batch["running"], true);
        assert_eq!(batch["items"][0]["agentId"], probe.id);

        // Segundo lote enquanto o primeiro ainda roda -> 409 Conflict.
        let duplicate = request.post("/api/agents/update-all").await;
        assert_eq!(duplicate.status_code(), 409, "{}", duplicate.text());

        // Cancelar retorna 200 com cancelRequested = true.
        let cancelled = request.post("/api/agents/update/cancel").await;
        assert_eq!(cancelled.status_code(), 200, "{}", cancelled.text());
        assert_eq!(json_of(&cancelled.text())["cancelRequested"], true);
    })
    .await;
    std::env::remove_var("AGENT_DIST_DIR");
}

/// Liga só a ponta da central e manda o `Hello`; quem chama decide quando.
type Channel = (
    mpsc::Sender<WireFrame>,
    mpsc::Receiver<WireFrame>,
    tokio::task::JoinHandle<()>,
);

fn dial(ctx: &AppContext, probe: probes::Model) -> Channel {
    let (to_server, incoming) = mpsc::channel(8);
    let (outgoing, from_server) = mpsc::channel(8);
    let ctx = ctx.clone();
    let serving = tokio::spawn(async move {
        let _ = connection::serve(ctx, probe, incoming, outgoing).await;
    });
    (to_server, from_server, serving)
}

fn hello_frame() -> WireFrame {
    WireFrame::Text(Envelope::new(Body::Hello(hello())).encode().unwrap())
}

async fn status_of(ctx: &AppContext, id: i64) -> String {
    probes::Entity::find_by_id(id)
        .one(&ctx.db)
        .await
        .unwrap()
        .expect("agente")
        .status
}

/// O token foi aceito, mas o `Hello` ainda não chegou: a revogação que cai
/// nesse meio não encontra sessão para derrubar — e não pode ser desfeita.
#[tokio::test]
#[serial]
async fn revogar_durante_a_conexao_nao_ressuscita_o_agente() {
    request_with_config::<App, _, _>(RequestConfig::default(), |_request, ctx| async move {
        let (probe, token) = enrolled_agent(&ctx, "srv-revogado").await;
        let service = AgentService::new(&ctx.db);
        let authenticated = service.authenticate(&token, None).await.expect("vale");
        let (to_server, _from_server, serving) = dial(&ctx, authenticated);

        service.revoke(probe.id).await.expect("revogado");
        to_server.send(hello_frame()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(3), serving)
            .await
            .expect("a conexão termina")
            .unwrap();

        assert_eq!(status_of(&ctx, probe.id).await, probes::STATUS_REVOKED);
        assert!(service.authenticate(&token, None).await.is_err());
        assert!(AgentHub::from_context(&ctx)
            .unwrap()
            .get(probe.id)
            .is_none());
    })
    .await;
}

/// Reinstalação: o código novo troca o token e derruba a conexão antiga. Até o
/// agente voltar, o servidor está fora do ar — e a tela precisa dizer isso.
#[tokio::test]
#[serial]
async fn reinstalacao_marca_o_servidor_offline_ate_ele_voltar() {
    request_with_config::<App, _, _>(RequestConfig::default(), |request, ctx| async move {
        let (probe, _) = enrolled_agent(&ctx, "srv-reinstalado").await;
        let _agent = connect_agent(&ctx, probe.clone()).await;
        assert_eq!(status_of(&ctx, probe.id).await, "online");

        let code = AgentService::new(&ctx.db)
            .reissue_code(probe.id)
            .await
            .expect("código");
        let enrolled = request
            .post("/api/agents/enroll")
            .json(&json!({ "code": code }))
            .await;
        assert_eq!(enrolled.status_code(), 200, "{}", enrolled.text());

        tokio::time::timeout(Duration::from_secs(3), async {
            while status_of(&ctx, probe.id).await != "offline" {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("sem conexão, o agente fica offline");
    })
    .await;
}

/// A central subiu de versão: o `online` que sobrou do banco não pode conviver
/// com a recusa.
#[tokio::test]
#[serial]
async fn recusa_por_versao_tira_o_online_que_sobrou() {
    request_with_config::<App, _, _>(RequestConfig::default(), |_request, ctx| async move {
        let (probe, _) = enrolled_agent(&ctx, "srv-antigo").await;
        let service = AgentService::new(&ctx.db);
        let probe = service.mark_connected(probe, &hello()).await.unwrap();
        assert_eq!(probe.status, "online");
        let (to_server, _from_server, serving) = dial(&ctx, probe.clone());
        let old = Hello {
            protocol: PROTOCOL_VERSION - 1,
            ..hello()
        };
        to_server
            .send(WireFrame::Text(
                Envelope::new(Body::Hello(old)).encode().unwrap(),
            ))
            .await
            .unwrap();
        serving.await.unwrap();
        assert_eq!(status_of(&ctx, probe.id).await, "offline");
    })
    .await;
}

/// O agente é gerido só por `/api/agents`: pela rota das sondas, um operador
/// revogaria (ou apagaria) o servidor sem ser administrador, e o token do
/// agente trocaria a própria exigência do túnel.
#[tokio::test]
#[serial]
async fn rotas_de_sonda_nao_alcancam_o_agente() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let (probe, token) = enrolled_agent(&ctx, "srv-protegido").await;
        for response in [
            request
                .post("/api/probes/heartbeat")
                .add_header("x-probe-token", token.clone())
                .json(&json!({ "configuration": { "role": "agent", "enforceTunnelIp": false } }))
                .await,
            request
                .get("/api/probes/tasks")
                .add_header("x-probe-token", token.clone())
                .await,
        ] {
            assert_eq!(response.status_code(), 401, "{}", response.text());
        }

        session_with_role(&mut request, &ctx, Role::Operator).await;
        let path = format!("/api/probes/{}", probe.id);
        for response in [
            request.post(&format!("{path}/revoke")).await,
            request
                .put(&path)
                .json(&json!({ "status": "online" }))
                .await,
            request.delete(&path).await,
        ] {
            assert_eq!(response.status_code(), 400, "{}", response.text());
            assert!(
                response.text().contains("Servidores remotos"),
                "{}",
                response.text()
            );
        }
        let saved = probes::Entity::find_by_id(probe.id)
            .one(&ctx.db)
            .await
            .unwrap()
            .expect("continua cadastrado");
        assert_eq!(saved.configuration, probe.configuration);
        assert_ne!(saved.status, probes::STATUS_REVOKED);
    })
    .await;
}

/// Host sem `monitor` no `AGENT_ALLOW`: a tarefa não fica presa na fila e o
/// monitor diz o que liberar, em vez de congelar no último estado.
#[tokio::test]
#[serial]
async fn agente_sem_permissao_de_monitor_explica_no_resultado() {
    request_with_config::<App, _, _>(RequestConfig::default(), |_request, ctx| async move {
        let (probe, _) = enrolled_agent(&ctx, "srv-restrito").await;
        let _agent = connect_agent_with(
            &ctx,
            probe.clone(),
            Hello {
                policy: vec![Permission::Read],
                ..hello()
            },
            Arc::new(FakeExecutor),
            Arc::new(LocalTunnelOpener::new(Policy::default(), Vec::new())),
        )
        .await;
        let monitor = monitors::ActiveModel {
            name: Set("ping da filial".into()),
            r#type: Set("ping".into()),
            probe_id: Set(Some(probe.id)),
            status: Set("up".into()),
            configuration: Set(json!({ "host": "10.0.0.1" })),
            enabled: Set(true),
            interval_seconds: Set(60),
            timeout_seconds: Set(5),
            retry_count: Set(0),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .expect("monitor");
        dispatcher::dispatch_task(
            &ctx.db,
            probe.id,
            &dispatcher::ProbeTask {
                id: dispatcher::task_id(monitor.id, Utc::now()),
                monitor_id: monitor.id,
                task_type: "ping".into(),
                timeout_ms: 1_000,
                payload: json!({ "host": "10.0.0.1" }),
            },
        )
        .await
        .expect("tarefa");

        let session = AgentHub::from_context(&ctx)
            .unwrap()
            .get(probe.id)
            .expect("conectado");
        background::pump_session(&ctx, &session)
            .await
            .expect("pump");

        let result = monitor_results::Entity::find()
            .filter(monitor_results::Column::MonitorId.eq(monitor.id))
            .one(&ctx.db)
            .await
            .unwrap()
            .expect("resultado gravado");
        assert_eq!(result.status, "unknown");
        assert!(
            result.message.unwrap_or_default().contains("AGENT_ALLOW"),
            "o motivo diz o que liberar"
        );
        assert!(dispatcher::get_pending_tasks(&ctx.db, probe.id)
            .await
            .unwrap()
            .is_empty());
    })
    .await;
}

/// Conecta, manda as entregas em sequência e espera a confirmação da última.
/// Devolve as confirmações recebidas, na ordem.
async fn deliver(
    ctx: &AppContext,
    probe: &probes::Model,
    events: &[(uuid::Uuid, AgentEvent)],
) -> Vec<u64> {
    let (to_server, mut from_server, serving) = dial(ctx, probe.clone());
    to_server.send(hello_frame()).await.unwrap();
    send_deliveries(&to_server, events).await;
    let acks = acks_until(&mut from_server, events.len() as u64).await;
    drop(to_server);
    serving.await.unwrap();
    acks
}

async fn send_deliveries(to_server: &mpsc::Sender<WireFrame>, events: &[(uuid::Uuid, AgentEvent)]) {
    for (index, (id, event)) in events.iter().enumerate() {
        let delivery = Envelope::reply(
            *id,
            Body::Delivery {
                seq: index as u64 + 1,
                event: event.clone(),
            },
        );
        to_server
            .send(WireFrame::Text(delivery.encode().unwrap()))
            .await
            .unwrap();
    }
}

async fn acks_until(from_server: &mut mpsc::Receiver<WireFrame>, last: u64) -> Vec<u64> {
    tokio::time::timeout(Duration::from_secs(30), async {
        let mut acks = Vec::new();
        while acks.last() != Some(&last) {
            let Some(WireFrame::Text(text)) = from_server.recv().await else {
                panic!("a conexão caiu sem confirmar: {acks:?}");
            };
            if let Body::DeliveryAck { seq } = Envelope::decode(&text).unwrap().body {
                acks.push(seq);
            }
        }
        acks
    })
    .await
    .expect("confirmação a tempo")
}

fn monitor_event(monitor_id: i64, seconds_ago: i64) -> (uuid::Uuid, AgentEvent) {
    let started = Utc::now() - chrono::Duration::seconds(seconds_ago);
    (
        uuid::Uuid::new_v4(),
        AgentEvent::MonitorResult {
            monitor_id,
            task_id: None,
            result: serde_json::from_value(json!({
                "success": true, "status": "up",
                "startedAt": started,
                "finishedAt": started + chrono::Duration::milliseconds(5),
                "durationMs": 5, "message": null, "metrics": [], "data": {}
            }))
            .unwrap(),
        },
    )
}

/// O reenvio depois da queda não duplica: nem com a central de pé (memória da
/// entrega), nem com ela reiniciada entre gravar e confirmar (chave natural).
#[tokio::test]
#[serial]
async fn entrega_e_confirmada_depois_de_gravar_e_o_reenvio_nao_duplica() {
    request_with_config::<App, _, _>(RequestConfig::default(), |_request, ctx| async move {
        let (probe, _) = enrolled_agent(&ctx, "srv-entrega").await;
        let monitor = monitors::ActiveModel {
            probe_id: Set(Some(probe.id)),
            r#type: Set("ping".into()),
            name: Set("gateway".into()),
            configuration: Set(json!({ "host": "127.0.0.1" })),
            interval_seconds: Set(60),
            timeout_seconds: Set(5),
            retry_count: Set(1),
            enabled: Set(true),
            status: Set("unknown".into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        // O do meio é de um monitor que não existe mais: recusado de vez, não
        // pode segurar o seguinte.
        let events = [
            monitor_event(monitor.id, 30),
            monitor_event(monitor.id + 999, 20),
            monitor_event(monitor.id, 10),
        ];
        let stored = || async {
            monitor_results::Entity::find()
                .filter(monitor_results::Column::MonitorId.eq(monitor.id))
                .all(&ctx.db)
                .await
                .unwrap()
                .len()
        };

        let acks = deliver(&ctx, &probe, &events).await;
        assert!(acks.is_sorted(), "cumulativa: {acks:?}");
        assert_eq!(stored().await, 2);

        deliver(&ctx, &probe, &events).await;
        assert_eq!(stored().await, 2, "reenvio com a central de pé");

        DeliveryLedger::install(&ctx);
        deliver(&ctx, &probe, &events).await;
        assert_eq!(stored().await, 2, "reenvio depois de a central reiniciar");
    })
    .await;
}

/// Sem gravar não há confirmação, e a que vem depois espera a vez: confirmada
/// antes, o agente descartaria a que falhou.
#[tokio::test]
#[serial]
async fn falha_do_banco_segura_a_confirmacao_ate_gravar() {
    request_with_config::<App, _, _>(RequestConfig::default(), |_request, ctx| async move {
        use netmonitor_core::models::host_metrics_1m;
        use sea_orm::ConnectionTrait;

        let (probe, _) = enrolled_agent(&ctx, "srv-banco").await;
        let bucket = netmonitor_nucleo::services::telemetry::rollup::bucket_of(Utc::now());
        let events: Vec<_> = [bucket - chrono::Duration::minutes(1), bucket]
            .into_iter()
            .map(|at| {
                let event = AgentEvent::MetricsRollup {
                    rollup: Box::new(rollup(at, 40.0)),
                };
                (uuid::Uuid::new_v4(), event)
            })
            .collect();
        ctx.db
            .execute_unprepared("ALTER TABLE host_metrics_1m RENAME TO host_metrics_1m_fora")
            .await
            .unwrap();
        let (to_server, mut from_server, serving) = dial(&ctx, probe.clone());
        to_server.send(hello_frame()).await.unwrap();
        send_deliveries(&to_server, &events).await;
        let early = tokio::time::timeout(
            Duration::from_millis(800),
            acks_until(&mut from_server, events.len() as u64),
        )
        .await;
        ctx.db
            .execute_unprepared("ALTER TABLE host_metrics_1m_fora RENAME TO host_metrics_1m")
            .await
            .unwrap();
        assert!(early.is_err(), "confirmou sem gravar");

        acks_until(&mut from_server, events.len() as u64).await;
        let rows = host_metrics_1m::Entity::find().all(&ctx.db).await.unwrap();
        assert_eq!(rows.len(), 2);
        drop(to_server);
        serving.await.unwrap();
    })
    .await;
}

async fn event_count(ctx: &AppContext, kind: &str) -> usize {
    use netmonitor_core::models::event_outbox;
    event_outbox::Entity::find()
        .all(&ctx.db)
        .await
        .unwrap()
        .iter()
        .filter(|row| serde_json::to_string(row).unwrap().contains(kind))
        .count()
}

/// O status do dispositivo falha depois de o resultado estar gravado: o erro
/// não pode voltar, senão a repetição acharia a linha pronta e o alerta e o
/// tempo real nunca sairiam.
#[tokio::test]
#[serial]
async fn falha_depois_de_gravar_o_resultado_nao_pula_o_tempo_real() {
    request_with_config::<App, _, _>(RequestConfig::default(), |_request, ctx| async move {
        use sea_orm::ConnectionTrait;

        let (probe, _) = enrolled_agent(&ctx, "srv-pos-commit").await;
        let device = devices::ActiveModel {
            name: Set("gateway".into()),
            r#type: Set("router".into()),
            status: Set("unknown".into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        let monitor = monitors::ActiveModel {
            probe_id: Set(Some(probe.id)),
            device_id: Set(Some(device.id)),
            r#type: Set("ping".into()),
            name: Set("gateway".into()),
            configuration: Set(json!({ "host": "127.0.0.1" })),
            interval_seconds: Set(60),
            timeout_seconds: Set(5),
            retry_count: Set(1),
            enabled: Set(true),
            status: Set("unknown".into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        let (_, event) = monitor_event(monitor.id, 5);
        ctx.db
            .execute_unprepared("ALTER TABLE devices RENAME TO devices_fora")
            .await
            .unwrap();
        let stored = inbound::store(&ctx, probe.id, &event, Utc::now()).await;
        ctx.db
            .execute_unprepared("ALTER TABLE devices_fora RENAME TO devices")
            .await
            .unwrap();
        stored.expect("o resultado foi gravado");
        assert_eq!(event_count(&ctx, "monitor:result").await, 1);
    })
    .await;
}

/// A falha que chega atrasada (a conexão caiu, o agente entregou depois) não
/// desfaz a varredura concluída, e o resultado atrasado substitui a falha.
#[tokio::test]
#[serial]
async fn falha_atrasada_nao_sobrescreve_varredura_concluida() {
    request_with_config::<App, _, _>(RequestConfig::default(), |_request, ctx| async move {
        use netmonitor_core::models::{discovery_results, discovery_runs, networks};

        let (probe, _) = enrolled_agent(&ctx, "srv-varredura").await;
        let network = networks::ActiveModel {
            name: Set("Filial".into()),
            cidr: Set("10.20.0.0/24".into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        let run = discovery_runs::ActiveModel {
            network_id: Set(network.id),
            probe_id: Set(Some(probe.id)),
            status: Set("running".into()),
            started_at: Set(Utc::now().into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        let outcome = |error: Option<&str>| AgentEvent::DiscoveryResult {
            result: serde_json::from_value(json!({
                "runId": run.id,
                "taskId": null,
                "hosts": if error.is_some() { json!([]) } else { json!([{
                    "ipAddress": "10.20.0.7", "macAddress": null, "hostname": null,
                    "mdnsName": null, "vendor": null, "deviceType": null,
                    "openPorts": [22], "confidence": 20, "data": {}
                }]) },
                "error": error,
            }))
            .unwrap(),
        };
        let mut seen = Vec::new();
        for error in [Some("agente desconectado"), None, Some("tempo esgotado")] {
            inbound::store(&ctx, probe.id, &outcome(error), Utc::now())
                .await
                .unwrap();
            let run = discovery_runs::Entity::find_by_id(run.id)
                .one(&ctx.db)
                .await
                .unwrap()
                .unwrap();
            seen.push((run.status, run.error));
        }
        assert_eq!(
            seen,
            [
                (
                    "failed".to_string(),
                    Some("agente desconectado".to_string())
                ),
                ("completed".to_string(), None),
                ("completed".to_string(), None),
            ]
        );
        assert_eq!(event_count(&ctx, "discovery:failed").await, 1);
        assert_eq!(event_count(&ctx, "discovery:completed").await, 1);
        let hosts = discovery_results::Entity::find()
            .all(&ctx.db)
            .await
            .unwrap();
        assert_eq!(hosts.len(), 1);
    })
    .await;
}

/// O banco recusa o conteúdo da varredura: a entrega é descartada, mas a run
/// termina como falha, com o motivo, e não segura a próxima.
#[tokio::test]
#[serial]
async fn varredura_recusada_pelo_banco_termina_como_falha() {
    request_with_config::<App, _, _>(RequestConfig::default(), |_request, ctx| async move {
        use netmonitor_core::models::{discovery_runs, networks};
        use sea_orm::{ConnectionTrait, DbBackend};

        // A recusa é forçada por um gatilho, na sintaxe do SQLite da suíte.
        if ctx.db.get_database_backend() != DbBackend::Sqlite {
            return;
        }
        let (probe, _) = enrolled_agent(&ctx, "srv-recusa").await;
        let network = networks::ActiveModel {
            name: Set("Filial".into()),
            cidr: Set("10.21.0.0/24".into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        let run = discovery_runs::ActiveModel {
            network_id: Set(network.id),
            probe_id: Set(Some(probe.id)),
            status: Set("running".into()),
            started_at: Set(Utc::now().into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        ctx.db
            .execute_unprepared(
                "CREATE TRIGGER recusa BEFORE INSERT ON discovery_results \
                 BEGIN SELECT RAISE(ABORT, 'recusado'); END",
            )
            .await
            .unwrap();
        let event = AgentEvent::DiscoveryResult {
            result: serde_json::from_value(json!({
                "runId": run.id, "taskId": null, "error": null,
                "hosts": [{
                    "ipAddress": "10.21.0.7", "macAddress": null, "hostname": null,
                    "mdnsName": null, "vendor": null, "deviceType": null,
                    "openPorts": [], "confidence": 20, "data": {}
                }]
            }))
            .unwrap(),
        };
        deliver(&ctx, &probe, &[(uuid::Uuid::new_v4(), event)]).await;
        ctx.db
            .execute_unprepared("DROP TRIGGER recusa")
            .await
            .unwrap();
        let run = discovery_runs::Entity::find_by_id(run.id)
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(run.status, "failed");
        assert!(run.error.unwrap().contains("recusou"));
    })
    .await;
}
