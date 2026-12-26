//! Teste de integração ao vivo do binário real `netmonitor-agent.exe` no
//! Windows (ADR 034):
//!
//! 1. Valida o script `GET /api/agents/install.ps1` com o parser oficial do
//!    PowerShell (`[System.Management.Automation.Language.Parser]::ParseInput`).
//! 2. Sobe a central Axum real em `127.0.0.1:<porta_efemera>` sobre o SQLite em
//!    memória da suíte, cadastra um agente via `POST /api/agents`, executa o
//!    binário real `netmonitor-agent.exe` em `<tempdir>`, confirma enrollment,
//!    handshake WebSocket v14, `GET /api/agents`, `NativeRunnerCall::Readiness`,
//!    `NativeRunnerCall::List` e encerramento limpo.

use std::{process::Stdio, time::Duration};

use agent_protocol::docker::ci_runners::{
    NativeRunnerCall, RunnerContainer, RunnerReadiness, RunnerRuntime,
};
use backend::app::App;
use loco_rs::testing::prelude::*;
use netmonitor_nucleo::services::{
    agents::{hub::AgentHub, protocol::Command},
    users::Role,
};
use serde_json::{json, Value};
use serial_test::serial;
use tokio::io::AsyncReadExt;

use super::prepare_data::session_with_role;

fn json_of(text: &str) -> Value {
    serde_json::from_str(text).expect("resposta JSON")
}

#[tokio::test]
#[serial]
async fn install_ps1_passa_no_parser_oficial_do_powershell() {
    request_with_config::<App, _, _>(RequestConfig::default(), |request, _ctx| async move {
        let response = request.get("/api/agents/install.ps1").await;
        assert_eq!(response.status_code(), 200, "{}", response.text());
        let script = response.text();
        assert!(script.contains("AGENT_SERVER_URL"));
        assert!(script.contains("/api/agents/download/windows-x86_64"));
        assert!(script.contains("NetMonitorAgent"));

        let dir = tempfile::tempdir().expect("tempdir para install.ps1");
        let ps1_path = dir.path().join("install.ps1");
        std::fs::write(&ps1_path, &script).expect("grava install.ps1");

        let ps_cmd = r#"
$ErrorActionPreference = 'Stop'
$content = Get-Content -LiteralPath $env:PS1_TO_PARSE -Raw
$tokens = $null
$errors = $null
[void][System.Management.Automation.Language.Parser]::ParseInput($content, [ref]$tokens, [ref]$errors)
if ($errors.Count -gt 0) {
    $errors | ForEach-Object { [Console]::Error.WriteLine($_.ToString()) }
    exit 1
}
Write-Output "OK tokens=$($tokens.Count) errors=$($errors.Count)"
"#;

        let output = tokio::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", ps_cmd])
            .env("PS1_TO_PARSE", &ps1_path)
            .output()
            .await
            .expect("executa powershell.exe para validar install.ps1");

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success(),
            "PowerShell parser rejeitou install.ps1:\nstdout: {stdout}\nstderr: {stderr}"
        );
        assert!(
            stdout.contains("errors=0"),
            "esperado errors=0 na saída do parser: {stdout}"
        );
        println!("[live-windows] install.ps1 parser => {}", stdout.trim());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn netmonitor_agent_windows_ao_vivo_faz_enrollment_handshake_readiness_e_list() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session_with_role(&mut request, &ctx, Role::Admin).await;

        let agent_router = loco_rs::controller::AppRoutes::empty()
            .add_route(netmonitor_nucleo::controllers::agents::agent_routes())
            .to_router::<App>(ctx.clone(), axum::Router::new())
            .expect("router de agentes");
        let router = axum::Router::new().nest("/api", agent_router);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("porta efêmera 127.0.0.1:0");
        let address = listener.local_addr().expect("local_addr");
        let server = tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .await;
        });

        let created = request
            .post("/api/agents")
            .json(&json!({ "name": "win-live-agent" }))
            .await;
        assert_eq!(created.status_code(), 201, "{}", created.text());
        let created_body = json_of(&created.text());
        let agent_id = created_body["agent"]["id"].as_i64().expect("agent id");
        let enroll_code = created_body["enrollment"]["code"]
            .as_str()
            .expect("enrollment code")
            .to_string();
        let ps_install_cmd = created_body["enrollment"]["commands"]["powershell"]
            .as_str()
            .expect("commands.powershell");
        assert!(
            ps_install_cmd.contains("install.ps1") && ps_install_cmd.contains(&enroll_code),
            "commands.powershell inesperado: {ps_install_cmd}"
        );

        let state_dir = tempfile::tempdir().expect("tempdir para estado do agente");
        let agent_bin = env!("CARGO_BIN_EXE_netmonitor-agent");
        let server_url = format!("http://{address}");

        let mut child = tokio::process::Command::new(agent_bin)
            .env("AGENT_SERVER_URL", &server_url)
            .env("AGENT_ENROLL_CODE", &enroll_code)
            .env("AGENT_ALLOW", "read,runner_native")
            .env("AGENT_STATE_DIR", state_dir.path())
            .env("AGENT_LOG", "info")
            .env_remove("AGENT_TOKEN")
            .env_remove("AGENT_TOKEN_FILE")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("spawna netmonitor-agent.exe real");

        let mut child_stdout = child.stdout.take().expect("stdout");
        let mut child_stderr = child.stderr.take().expect("stderr");
        let stdout_task = tokio::spawn(async move {
            let mut buf = Vec::new();
            let _ = child_stdout.read_to_end(&mut buf).await;
            String::from_utf8_lossy(&buf).into_owned()
        });
        let stderr_task = tokio::spawn(async move {
            let mut buf = Vec::new();
            let _ = child_stderr.read_to_end(&mut buf).await;
            String::from_utf8_lossy(&buf).into_owned()
        });

        let hub = AgentHub::from_context(&ctx).expect("AgentHub instalado");
        let session = hub
            .wait_for(agent_id, Duration::from_secs(30))
            .await
            .expect("netmonitor-agent.exe deve conectar no AgentHub em até 30s");

        assert!(
            state_dir.path().join("token").is_file(),
            "token de enrollment deve ter sido salvo em AGENT_STATE_DIR/token"
        );

        let listed = request.get("/api/agents").await;
        assert_eq!(listed.status_code(), 200, "{}", listed.text());
        let agents = json_of(&listed.text());
        let agent = agents
            .as_array()
            .expect("array de agentes")
            .iter()
            .find(|item| item["id"].as_i64() == Some(agent_id))
            .expect("agente cadastrado presente em GET /api/agents");

        assert_eq!(agent["connected"], Value::Bool(true), "agent: {agent}");
        assert_eq!(agent["status"], "online", "agent: {agent}");
        assert_eq!(agent["host"]["os"], "windows", "agent: {agent}");
        assert_eq!(agent["host"]["arch"], "x86_64", "agent: {agent}");
        if std::env::var("COMPUTERNAME").is_ok_and(|v| !v.trim().is_empty()) {
            assert_ne!(
                agent["host"]["hostname"], "desconhecido",
                "hostname real do Windows deve ser reportado: {agent}"
            );
        }
        let policy: Vec<&str> = agent["host"]["policy"]
            .as_array()
            .expect("host.policy")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(
            policy.contains(&"read") && policy.contains(&"runner_native"),
            "host.policy esperada conter read e runner_native: {policy:?}"
        );

        let readiness_value = session
            .request(
                Command::NativeRunner {
                    call: NativeRunnerCall::Readiness,
                },
                Duration::from_secs(30),
            )
            .await
            .expect("NativeRunnerCall::Readiness deve responder");
        let readiness: RunnerReadiness =
            serde_json::from_value(readiness_value).expect("desserializa RunnerReadiness");

        assert_eq!(readiness.runtime, RunnerRuntime::Native);
        assert_eq!(readiness.os, "windows");
        assert_eq!(readiness.arch, "x86_64");
        assert!(readiness.supported_arch);
        assert!(
            readiness.host_cpus.unwrap_or(0) > 0,
            "CPUs reais devem ser > 0: {readiness:?}"
        );
        assert!(
            readiness.host_memory_bytes.unwrap_or(0) > 0,
            "RAM real deve ser > 0: {readiness:?}"
        );
        assert!(
            readiness.disk_free_bytes.unwrap_or(0) > 0,
            "Disco livre real deve ser > 0: {readiness:?}"
        );
        for expected_tool in ["git", "flutter", "cmake", "vs_build_tools", "dotnet"] {
            assert!(
                readiness.tools.iter().any(|t| t.name == expected_tool),
                "ferramenta '{expected_tool}' ausente em readiness.tools: {:?}",
                readiness.tools
            );
        }

        let list_value = session
            .request(
                Command::NativeRunner {
                    call: NativeRunnerCall::List,
                },
                Duration::from_secs(15),
            )
            .await
            .expect("NativeRunnerCall::List deve responder");
        let runners: Vec<RunnerContainer> =
            serde_json::from_value(list_value).expect("desserializa RunnerContainer list");
        assert!(
            runners.is_empty(),
            "nenhum runner deve estar ativo no teste ao vivo: {runners:?}"
        );

        // Confirma também que `GET /api/deploys/runners` hidrata `hosts[].tools`
        // ao vivo para o agente Windows conectado (sem retornar lista vazia).
        let runners_api = request.get("/api/deploys/runners").await;
        assert_eq!(runners_api.status_code(), 200, "{}", runners_api.text());
        let runners_body = json_of(&runners_api.text());
        let host_entry = runners_body["hosts"]
            .as_array()
            .expect("hosts em /api/deploys/runners")
            .iter()
            .find(|h| h["agentId"].as_i64() == Some(agent_id))
            .expect("host Windows presente em /api/deploys/runners");
        let host_tools = host_entry["tools"].as_array().expect("hosts[].tools array");
        assert_eq!(
            host_tools.len(),
            5,
            "hosts[].tools deve vir hidratado com as 5 ferramentas reais: {host_entry}"
        );
        assert!(
            readiness.warnings.is_empty(),
            "readiness.warnings não deve duplicar avisos de campos estruturados: {:?}",
            readiness.warnings
        );

        println!("=== RELATÓRIO AO VIVO netmonitor-agent.exe (Windows) ===");
        println!("central_url: {server_url}");
        println!(
            "agent_id: {agent_id} | connected: {} | status: {}",
            agent["connected"], agent["status"]
        );
        println!(
            "host: os={} arch={} hostname={} version={} policy={:?}",
            agent["host"]["os"],
            agent["host"]["arch"],
            agent["host"]["hostname"],
            agent["version"],
            policy
        );
        println!(
            "readiness: runtime={} os={} arch={} supported_arch={} max_runners={} running={}",
            readiness.runtime,
            readiness.os,
            readiness.arch,
            readiness.supported_arch,
            readiness.max_runners,
            readiness.running
        );
        println!(
            "hardware: cpus={:?} ram_bytes={:?} disk_free_bytes={:?} is_elevated={:?}",
            readiness.host_cpus,
            readiness.host_memory_bytes,
            readiness.disk_free_bytes,
            readiness.is_elevated
        );
        println!(
            "runner_binary: ready={} version={:?} warnings={:?}",
            readiness.runner_binary_ready, readiness.runner_binary_version, readiness.warnings
        );
        println!("tools ({}):", readiness.tools.len());
        for tool in &readiness.tools {
            println!(
                "  - {}: available={} version={:?} path={:?}",
                tool.name, tool.available, tool.version, tool.path
            );
        }
        println!("native_runners_list: count={}", runners.len());

        // Encerramento limpo do agente e da central efêmera.
        let _ = child.kill().await;
        let exit_status = tokio::time::timeout(Duration::from_secs(10), child.wait())
            .await
            .expect("netmonitor-agent.exe deve encerrar em até 10s")
            .expect("status de saída do agente");
        server.abort();
        let _ = server.await;
        let out_log = stdout_task.await.unwrap_or_default();
        let err_log = stderr_task.await.unwrap_or_default();
        println!("agent_exit: {exit_status}");
        if !out_log.trim().is_empty() {
            println!("agent_stdout:\n{}", out_log.trim());
        }
        if !err_log.trim().is_empty() {
            println!("agent_stderr:\n{}", err_log.trim());
        }
        state_dir.close().expect("limpeza do tempdir do agente");
        println!("cleanup: tempdir removido com sucesso");
    })
    .await;
}
