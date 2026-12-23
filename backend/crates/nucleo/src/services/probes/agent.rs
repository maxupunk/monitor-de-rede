//! Agente do probe (§8.11).
//!
//! Roda no processo `probe`/`vpn-probe`, do outro lado da rede: heartbeat →
//! flush do buffer offline → busca tarefas → executa → reporta. Não fala com o
//! banco — só com a API HTTP —, porque o ponto do agente é justamente estar
//! onde o servidor central não alcança.

use std::time::Duration;

use agent_protocol::{probes::DiscoveredHost, Command};
use chrono::Utc;
use loco_rs::app::AppContext;
use netmonitor_core::agents::command::AgentCommandHandlers;
use serde_json::json;

use super::{
    buffer::{BufferedDiscoveryResult, BufferedResult, ProbeBuffer},
    dispatcher::{ProbeDiscoveryTask, ProbeTask},
    DEFAULT_VPN_PROBE_TOKEN,
};
use crate::services::monitoring::{
    contracts::{CheckResult, MonitorStatus},
    runner::{run_monitor, RunOptions},
};

/// Ritmo padrão do ciclo. A janela de `PROBE_OFFLINE_AFTER_SECONDS` (90 s) é
/// dimensionada em cima deste valor.
pub const DEFAULT_INTERVAL_MS: u64 = 5_000;

const DEFAULT_SERVER_URL: &str = "http://localhost:3333";
const AGENT_VERSION: &str = "1.0.0";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
/// Quantos resultados guardados vão em cada reenvio.
const FLUSH_BLOCK: usize = 100;

#[derive(Debug, Clone, Default)]
pub struct ProbeAgentOptions {
    pub server_url: Option<String>,
    pub probe_token: Option<String>,
    pub interval_ms: Option<u64>,
    pub buffer_path: Option<String>,
    pub version: Option<String>,
}

/// Precedência do token: opção da CLI,
/// `PROBE_TOKEN`, `VPN_PROBE_TOKEN` e por fim o token compartilhado do
/// vpn-probe. O último degrau é o que permite subir o container do túnel sem
/// configuração nenhuma.
#[must_use]
pub fn resolve_token(explicit: Option<&str>) -> String {
    explicit
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string)
        .or_else(|| non_empty_env("PROBE_TOKEN"))
        .or_else(|| non_empty_env("VPN_PROBE_TOKEN"))
        .unwrap_or_else(|| DEFAULT_VPN_PROBE_TOKEN.to_string())
}

/// URL do servidor central, com as duas variáveis que o compose já define.
#[must_use]
pub fn resolve_server_url(explicit: Option<&str>) -> String {
    explicit
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string)
        .or_else(|| non_empty_env("PROBE_SERVER_URL"))
        .or_else(|| non_empty_env("SERVER_URL"))
        .unwrap_or_else(|| DEFAULT_SERVER_URL.to_string())
        .trim_end_matches('/')
        .to_string()
}

fn non_empty_env(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

pub struct ProbeAgent {
    server_url: String,
    probe_token: String,
    interval: Duration,
    version: String,
    buffer: ProbeBuffer,
    client: reqwest::Client,
    /// Quem executa os comandos das áreas que o probe recebe (a varredura, da
    /// Rede), montado pela tarefa `probe_run`.
    handlers: AgentCommandHandlers,
}

impl ProbeAgent {
    /// # Errors
    ///
    /// Falha só se o cliente HTTP não puder ser construído (TLS ausente).
    pub fn new(options: ProbeAgentOptions) -> Result<Self, reqwest::Error> {
        let interval_ms = options
            .interval_ms
            .or_else(|| {
                non_empty_env("PROBE_INTERVAL_MS").and_then(|value| value.parse::<u64>().ok())
            })
            .filter(|value| *value > 0)
            .unwrap_or(DEFAULT_INTERVAL_MS);
        Ok(Self {
            server_url: resolve_server_url(options.server_url.as_deref()),
            probe_token: resolve_token(options.probe_token.as_deref()),
            interval: Duration::from_millis(interval_ms),
            version: options.version.unwrap_or_else(|| AGENT_VERSION.to_string()),
            buffer: options
                .buffer_path
                .map_or_else(ProbeBuffer::default, ProbeBuffer::new),
            client: reqwest::Client::builder()
                .timeout(REQUEST_TIMEOUT)
                .build()?,
            handlers: AgentCommandHandlers::default(),
        })
    }

    /// Os comandos das áreas que este probe sabe executar (a varredura).
    #[must_use]
    pub fn with_handlers(mut self, handlers: AgentCommandHandlers) -> Self {
        self.handlers = handlers;
        self
    }

    #[must_use]
    pub fn server_url(&self) -> &str {
        &self.server_url
    }

    /// Laço principal. Só termina por sinal do sistema — é um processo de
    /// longa duração, e não uma tarefa que roda e sai.
    pub async fn start(&self, ctx: &AppContext) {
        tracing::info!(server = %self.server_url, "agente probe inicializado");
        loop {
            self.step(ctx).await;
            tokio::time::sleep(self.interval).await;
        }
    }

    /// Um ciclo completo. Nunca devolve erro: a única resposta correta a uma
    /// falha de rede aqui é tentar de novo no próximo ciclo.
    pub async fn step(&self, ctx: &AppContext) {
        // O flush só acontece com o servidor comprovadamente no ar — reenviar
        // às cegas gastaria o timeout de cada item a cada 5 segundos.
        if self.send_heartbeat().await {
            self.flush_offline_buffer().await;
        }
        let tasks = self.fetch_tasks().await;
        if !tasks.monitors.is_empty() {
            self.execute_and_report_batch(ctx, tasks.monitors).await;
        }
        for task in tasks.discovery {
            self.execute_discovery_and_report(&task).await;
        }
    }

    async fn send_heartbeat(&self) -> bool {
        let body = json!({
            "version": self.version,
            "configuration": {
                "platform": std::env::consts::OS,
                "arch": std::env::consts::ARCH,
            },
        });
        self.post("/api/probes/heartbeat", &body).await.is_some()
    }

    async fn fetch_tasks(&self) -> ProbeTaskBatch {
        let response = self
            .client
            .get(format!("{}/api/probes/tasks", self.server_url))
            .header("X-Probe-Token", &self.probe_token)
            .send()
            .await;
        let Ok(response) = response else {
            return ProbeTaskBatch::default();
        };
        if !response.status().is_success() {
            tracing::warn!(status = %response.status(), "servidor recusou a busca de tarefas");
            return ProbeTaskBatch::default();
        }
        #[derive(serde::Deserialize)]
        struct TasksEnvelope {
            #[serde(default)]
            tasks: Vec<ProbeTask>,
            #[serde(default, rename = "discoveryTasks")]
            discovery_tasks: Vec<ProbeDiscoveryTask>,
        }
        response
            .json::<TasksEnvelope>()
            .await
            .map(|envelope| ProbeTaskBatch {
                monitors: envelope.tasks,
                discovery: envelope.discovery_tasks,
            })
            .unwrap_or_default()
    }

    async fn execute_and_report_batch(&self, ctx: &AppContext, tasks: Vec<ProbeTask>) {
        use futures::stream::{self, StreamExt};

        // Posta em sublotes à medida que as checagens terminam: um monitor
        // lento (timeout longo) não segura o resultado dos rápidos.
        let finished = stream::iter(tasks)
            .map(|task| async move {
                let result = match run_monitor(
                    ctx,
                    &task.task_type,
                    &task.payload,
                    RunOptions {
                        timeout_ms: Some(task.timeout_ms.max(1) as u64),
                    },
                )
                .await
                {
                    Ok(result) => result,
                    // Falha de execução vira observação `down` com a explicação, e não
                    // silêncio: o operador precisa ver que o probe tentou.
                    Err(error) => failed_result(&error.to_string()),
                };
                (task, result)
            })
            .buffer_unordered(8)
            .ready_chunks(8);
        let mut finished = std::pin::pin!(finished);
        while let Some(outcomes) = finished.next().await {
            self.report_outcomes(outcomes).await;
        }
    }

    /// Envia um sublote de resultados; sem servidor, guarda no buffer offline.
    async fn report_outcomes(&self, outcomes: Vec<(ProbeTask, CheckResult)>) {
        let batch: Vec<_> = outcomes
            .iter()
            .map(|(task, result)| {
                json!({ "monitorId": task.monitor_id, "taskId": task.id, "result": result })
            })
            .collect();
        if self
            .post("/api/probes/results", &json!({ "results": batch }))
            .await
            .is_none()
        {
            let now = Utc::now().to_rfc3339();
            let offline_items = outcomes
                .into_iter()
                .map(|(task, result)| BufferedResult {
                    task_id: task.id,
                    monitor_id: task.monitor_id,
                    result: serde_json::to_value(&result).unwrap_or_else(|_| json!({})),
                    timestamp: now.clone(),
                })
                .collect();
            self.buffer.save_results_offline(offline_items).await;
        }
    }

    async fn execute_discovery_and_report(&self, task: &ProbeDiscoveryTask) {
        let cancel = tokio_util::sync::CancellationToken::new();
        let command = Command::Discovery { task: task.clone() };
        // A varredura é da Rede: quem a executa é o handler registrado.
        let scan_cancel = cancel.clone();
        let scan = async {
            let Some(handler) = self.handlers.find(&command) else {
                return Err("este probe não executa varreduras".to_owned());
            };
            let (chunks, _) = tokio::sync::mpsc::unbounded_channel();
            let value = handler
                .execute(command.clone(), chunks, scan_cancel)
                .await
                .map_err(|error| error.message)?;
            serde_json::from_value::<Vec<DiscoveredHost>>(value).map_err(|error| error.to_string())
        };
        let outcome =
            tokio::time::timeout(Duration::from_millis(task.timeout_ms.max(1)), scan).await;
        let (hosts, error) = match outcome {
            Ok(Ok(hosts)) => (hosts, None),
            Ok(Err(error)) => (Vec::new(), Some(error)),
            Err(_) => {
                cancel.cancel();
                (
                    Vec::new(),
                    Some("tempo limite do discovery remoto excedido".into()),
                )
            }
        };
        let body = json!({
            "discoveryResults": [{
                "runId": task.run_id,
                "taskId": task.id,
                "hosts": hosts,
                "error": error,
            }],
        });
        if self.post("/api/probes/results", &body).await.is_none() {
            self.buffer
                .save_discovery_result_offline(BufferedDiscoveryResult {
                    task_id: task.id.clone(),
                    run_id: task.run_id,
                    hosts,
                    error,
                    timestamp: Utc::now().to_rfc3339(),
                })
                .await;
        }
    }

    /// Reenvia o que ficou guardado, em blocos.
    ///
    /// Um POST só com horas de medições passaria do limite de corpo e do tempo
    /// da requisição — e, recusado, seria repetido inteiro a cada ciclo, sem
    /// nunca esvaziar. Cada bloco aceito sai do arquivo na hora; na primeira
    /// falha o resto espera o próximo ciclo.
    async fn flush_offline_buffer(&self) {
        let mut pending = self.buffer.pending_results().await;
        let total = pending.len();
        while !pending.is_empty() {
            let block = pending.len().min(FLUSH_BLOCK);
            let results: Vec<_> = pending[..block]
                .iter()
                .map(|item| {
                    json!({
                        "monitorId": item.monitor_id,
                        "taskId": item.task_id,
                        "result": item.result,
                    })
                })
                .collect();
            if self
                .post("/api/probes/results", &json!({ "results": results }))
                .await
                .is_none()
            {
                return;
            }
            pending.drain(..block);
            self.buffer.replace_pending_results(&pending).await;
        }
        if total > 0 {
            tracing::info!(count = total, "buffer offline do probe reenviado");
        }

        let pending_discovery = self.buffer.pending_discovery_results().await;
        if !pending_discovery.is_empty()
            && self
                .post(
                    "/api/probes/results",
                    &json!({ "discoveryResults": pending_discovery }),
                )
                .await
                .is_some()
        {
            self.buffer.clear_pending_discovery_results().await;
        }
    }

    /// `Some(())` quando o servidor aceitou; `None` em qualquer falha — o
    /// chamador só precisa saber se pode seguir em frente.
    async fn post(&self, path: &str, body: &serde_json::Value) -> Option<()> {
        let response = self
            .client
            .post(format!("{}{path}", self.server_url))
            .header("X-Probe-Token", &self.probe_token)
            .json(body)
            .send()
            .await
            .ok()?;
        if response.status().is_success() {
            Some(())
        } else {
            tracing::warn!(status = %response.status(), path, "servidor recusou a requisição do probe");
            None
        }
    }
}

#[derive(Default)]
struct ProbeTaskBatch {
    monitors: Vec<ProbeTask>,
    discovery: Vec<ProbeDiscoveryTask>,
}

const EXECUTION_FAILURE_PREFIX: &str = "Falha na execução pelo probe: ";

/// `true` quando o probe não chegou a medir (sem socket ICMP, configuração
/// inválida): nada se sabe do alvo, e a queda seria falsa.
pub(super) fn is_execution_failure(result: &CheckResult) -> bool {
    result.status == MonitorStatus::Down
        && result
            .message
            .as_deref()
            .is_some_and(|message| message.starts_with(EXECUTION_FAILURE_PREFIX))
}

/// Observação de falha na execução pelo probe.
///
/// Sai `down` no fio, como sempre saiu; a central a grava como `unknown`
/// ([`is_execution_failure`]), o que vale também para os agentes já instalados.
pub(crate) fn failed_result(message: &str) -> CheckResult {
    let now = Utc::now();
    CheckResult {
        success: false,
        status: MonitorStatus::Down,
        started_at: now,
        finished_at: now,
        duration_ms: 0,
        message: Some(format!("{EXECUTION_FAILURE_PREFIX}{message}")),
        metrics: Vec::new(),
        data: json!({ "error": message }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serial_test::serial;

    #[test]
    #[serial]
    fn o_token_cai_para_o_compartilhado_do_vpn_probe() {
        std::env::remove_var("PROBE_TOKEN");
        std::env::remove_var("VPN_PROBE_TOKEN");
        assert_eq!(resolve_token(None), DEFAULT_VPN_PROBE_TOKEN);
        assert_eq!(resolve_token(Some("explicito")), "explicito");
    }

    #[test]
    #[serial]
    fn a_precedencia_do_token_respeita_cli_e_ambiente() {
        std::env::set_var("PROBE_TOKEN", "do-ambiente");
        std::env::set_var("VPN_PROBE_TOKEN", "do-vpn");
        assert_eq!(resolve_token(None), "do-ambiente");
        std::env::remove_var("PROBE_TOKEN");
        assert_eq!(resolve_token(None), "do-vpn");
        std::env::remove_var("VPN_PROBE_TOKEN");
    }

    #[test]
    #[serial]
    fn a_url_do_servidor_perde_a_barra_final() {
        std::env::remove_var("PROBE_SERVER_URL");
        std::env::remove_var("SERVER_URL");
        assert_eq!(
            resolve_server_url(Some("http://server:3333/")),
            "http://server:3333"
        );
        assert_eq!(resolve_server_url(None), DEFAULT_SERVER_URL);
    }

    /// Central de mentira: conta os itens de cada POST e aceita os primeiros
    /// `aceitos`.
    async fn central(aceitos: usize) -> (String, std::sync::Arc<std::sync::Mutex<Vec<usize>>>) {
        let recebidos = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = recebidos.clone();
        let app = axum::Router::new().route(
            "/api/probes/results",
            axum::routing::post(move |axum::Json(body): axum::Json<serde_json::Value>| {
                let log = log.clone();
                async move {
                    let mut log = log.lock().unwrap();
                    log.push(body["results"].as_array().map_or(0, Vec::len));
                    if log.len() > aceitos {
                        axum::http::StatusCode::SERVICE_UNAVAILABLE
                    } else {
                        axum::http::StatusCode::OK
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (url, recebidos)
    }

    #[tokio::test]
    async fn o_buffer_e_reenviado_em_blocos_e_guarda_o_que_nao_foi_aceito() {
        let dir = tempfile::tempdir().unwrap();
        let (url, recebidos) = central(2).await;
        let agent = ProbeAgent::new(ProbeAgentOptions {
            server_url: Some(url),
            probe_token: Some("t".into()),
            buffer_path: Some(dir.path().join("buffer.json").display().to_string()),
            ..Default::default()
        })
        .unwrap();
        let itens = (0..250)
            .map(|id| BufferedResult {
                task_id: format!("task-{id}"),
                monitor_id: id,
                result: json!({}),
                timestamp: String::new(),
            })
            .collect();
        agent.buffer.save_results_offline(itens).await;

        agent.flush_offline_buffer().await;

        assert_eq!(*recebidos.lock().unwrap(), [100, 100, 50]);
        let restante = agent.buffer.pending_results().await;
        assert_eq!(restante.len(), 50, "só o bloco recusado continua guardado");
        assert_eq!(restante[0].monitor_id, 200);
    }

    #[test]
    fn falha_de_execucao_vira_observacao_e_nao_silencio() {
        let result = failed_result("conexão recusada");
        assert_eq!(result.status, MonitorStatus::Down);
        assert!(is_execution_failure(&result));
        assert!(!result.success);
        assert_eq!(
            result.message.as_deref(),
            Some("Falha na execução pelo probe: conexão recusada")
        );
        assert_eq!(result.data["error"], "conexão recusada");
    }
}
