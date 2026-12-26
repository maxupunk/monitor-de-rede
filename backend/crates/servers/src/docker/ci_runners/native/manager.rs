//! Gerenciador do ciclo de vida de runners nativos Windows no agente (ADR 034).
//!
//! Mantém o estado das instâncias em execução no próprio `NativeRunnerManager`
//! (sem `static` global de domínio), aplica a política local soberana
//! (`RunnerPolicy::from_env`), isola cada runner em um workspace efêmero sob
//! [`JobObject`], faz streaming da saída usando `log_parse::{LineBuffer, parse_line}`
//! e oferece `wait` idempotente (cancelar o `wait` só interrompe o
//! acompanhamento sem encerrar o processo).

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};

use async_trait::async_trait;
use tokio::{
    io::AsyncReadExt,
    process::{Child, Command},
    sync::{mpsc, watch, Mutex, RwLock},
};
use tokio_util::sync::CancellationToken;

use agent_protocol::docker::ci_runners::{
    parse_memory, validate_runner_name, NativeRunnerStartRequest, RunnerChunk, RunnerContainer,
    RunnerExit, RunnerReadiness, RunnerRuntime, RunnerStarted,
};

use super::{
    binary::{self, ResolvedBinary},
    job_object::JobObject,
    tools,
    workspace::{self, RunnerWorkspace},
};
use crate::docker::{
    ci_runners::{
        log_parse::{parse_line, LineBuffer},
        readiness::{self, RunnerPolicy},
        spec::JIT_ENV,
        NativeRunnerHost, RunnerEvents,
    },
    DockerError,
};

/// Variável de ambiente para o diretório de estado do agente (mesmo nome do `AgentConfig`).
const STATE_DIR_ENV: &str = "AGENT_STATE_DIR";
/// Tempo de retenção do `RunnerExit` após o encerramento, para `wait` tardio.
const EXIT_RETENTION: Duration = Duration::from_secs(5 * 60);
/// Tempo de drenagem dos pipes de stdout/stderr após o processo sair.
const LOG_DRAIN: Duration = Duration::from_secs(5);
/// Teto de eventos `RunnerChunk` guardados por runner para replay idempotente.
const MAX_STORED_CHUNKS: usize = 256;
/// Abaixo disto de memória efetiva, a prontidão emite aviso.
const LOW_MEMORY_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// Abaixo disto de espaço livre no volume do agente, a prontidão emite aviso.
const LOW_DISK_BYTES: u64 = 10 * 1024 * 1024 * 1024;

/// Resolve o diretório de estado do agente a partir de `AGENT_STATE_DIR` ou do
/// padrão da plataforma.
#[must_use]
pub fn default_state_dir() -> PathBuf {
    if let Ok(raw) = std::env::var(STATE_DIR_ENV) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    #[cfg(windows)]
    {
        let base = std::env::var("ProgramData").unwrap_or_else(|_| r"C:\ProgramData".to_string());
        PathBuf::from(base).join("NetMonitor").join("agent")
    }
    #[cfg(not(windows))]
    {
        PathBuf::from("/var/lib/netmonitor-agent")
    }
}

/// Estratégia de preparação de binário e disparo do processo do runner.
///
/// Em produção ([`WindowsRunnerLauncher`]), exige Windows, usa `binary::ensure`
/// e inicia `bin\Runner.Listener.exe run` com `ACTIONS_RUNNER_INPUT_JITCONFIG`
/// exclusivamente no ambiente do processo filho. Em testes, permite injetar um
/// processo local controlado sem depender de rede ou do binário do GitHub.
#[async_trait]
pub(crate) trait RunnerLauncher: Send + Sync {
    fn check_supported(&self) -> Result<(), DockerError>;

    async fn prepare_binary(
        &self,
        state_dir: &Path,
        download_lock: &Mutex<()>,
        events: &RunnerEvents,
    ) -> Result<ResolvedBinary, DockerError>;

    fn spawn(
        &self,
        request: &NativeRunnerStartRequest,
        workspace: &RunnerWorkspace,
        job: &JobObject,
    ) -> Result<Child, DockerError>;
}

struct WindowsRunnerLauncher;

#[async_trait]
impl RunnerLauncher for WindowsRunnerLauncher {
    fn check_supported(&self) -> Result<(), DockerError> {
        if cfg!(windows) {
            Ok(())
        } else {
            Err(DockerError::Validation(
                "Runners nativos só são suportados em agentes Windows".into(),
            ))
        }
    }

    async fn prepare_binary(
        &self,
        state_dir: &Path,
        download_lock: &Mutex<()>,
        events: &RunnerEvents,
    ) -> Result<ResolvedBinary, DockerError> {
        binary::ensure(state_dir, download_lock, events).await
    }

    fn spawn(
        &self,
        request: &NativeRunnerStartRequest,
        workspace: &RunnerWorkspace,
        job: &JobObject,
    ) -> Result<Child, DockerError> {
        let mut command = Command::new(&workspace.listener_exe);
        command
            .arg("run")
            .current_dir(&workspace.root)
            .envs(workspace.env_vars())
            // Segredo JIT passado EXCLUSIVAMENTE no ambiente do processo filho
            // (ADR 029 / ADR 034): nunca CLI, nunca arquivo, nunca log.
            .env(JIT_ENV, request.jit_config.expose())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = command.spawn().map_err(|error| {
            tracing::error!(
                %error,
                runner = %request.name,
                exe = %workspace.listener_exe.display(),
                "falha ao iniciar processo do runner nativo"
            );
            DockerError::Unavailable
        })?;

        #[cfg(windows)]
        {
            if let Some(raw_handle) = child.raw_handle() {
                if let Err(error) = job.assign_process(raw_handle) {
                    tracing::error!(
                        %error,
                        runner = %request.name,
                        "falha ao associar processo do runner ao Job Object"
                    );
                    let _ = child.start_kill();
                    return Err(DockerError::Engine);
                }
            }
        }
        #[cfg(not(windows))]
        let _ = job;

        Ok(child)
    }
}

#[derive(Default)]
struct RunnerRunState {
    running: bool,
    chunks: Vec<RunnerChunk>,
    job: Option<String>,
    result: Option<String>,
    exit: Option<RunnerExit>,
}

impl RunnerRunState {
    fn push_chunk(&mut self, chunk: RunnerChunk) {
        match &chunk {
            RunnerChunk::JobStarted { job } => {
                self.job = Some(job.clone());
                self.result = None;
            }
            RunnerChunk::JobCompleted { job, result } => {
                self.job = Some(job.clone());
                self.result = Some(result.clone());
            }
            RunnerChunk::Pulling { .. } | RunnerChunk::Listening => {}
        }
        if self.chunks.len() < MAX_STORED_CHUNKS {
            self.chunks.push(chunk);
        }
    }
}

struct ManagedRunner {
    name: String,
    pool_id: i64,
    pid: u32,
    created_at: String,
    workspace_root: PathBuf,
    job: Arc<JobObject>,
    state: Mutex<RunnerRunState>,
    updates: watch::Sender<u64>,
}

/// Gerenciador de runners nativos Windows no host do agente.
pub struct NativeRunnerManager {
    state_dir: PathBuf,
    runners: Arc<RwLock<HashMap<String, Arc<ManagedRunner>>>>,
    download_lock: Arc<Mutex<()>>,
    launcher: Arc<dyn RunnerLauncher>,
}

impl NativeRunnerManager {
    /// Cria um gerenciador usando `AGENT_STATE_DIR` ou o diretório padrão.
    #[must_use]
    pub fn from_env() -> Self {
        Self::new(default_state_dir())
    }

    /// Cria um gerenciador com `state_dir` explícito.
    #[must_use]
    pub fn new(state_dir: PathBuf) -> Self {
        Self::with_launcher(state_dir, Arc::new(WindowsRunnerLauncher))
    }

    #[must_use]
    pub(crate) fn with_launcher(state_dir: PathBuf, launcher: Arc<dyn RunnerLauncher>) -> Self {
        Self {
            state_dir,
            runners: Arc::new(RwLock::new(HashMap::new())),
            download_lock: Arc::new(Mutex::new(())),
            launcher,
        }
    }

    async fn running_count(&self) -> u32 {
        let runners = self.runners.read().await;
        let mut count = 0_u32;
        for runner in runners.values() {
            if runner.state.lock().await.running {
                count = count.saturating_add(1);
            }
        }
        count
    }

    /// Conferência de prontidão do host Windows para runners nativos.
    ///
    /// # Errors
    ///
    /// Não falha em condições normais (ferramentas ausentes vêm no relatório).
    pub async fn readiness(&self) -> Result<RunnerReadiness, DockerError> {
        let host_cpus = tools::host_cpus();
        let policy = RunnerPolicy::from_env(host_cpus);
        let (detected_tools, running) = tokio::join!(tools::detect_all(), self.running_count());
        let (runner_binary_ready, runner_binary_version) = binary::is_ready(&self.state_dir);

        let mut readiness = RunnerReadiness {
            docker_available: false,
            arch: std::env::consts::ARCH.to_string(),
            supported_arch: cfg!(target_arch = "x86_64"),
            image_allowed: false,
            image_present: false,
            allowed_images: Vec::new(),
            max_runners: policy.max_runners,
            running,
            limits: policy.limits,
            host_cpus,
            host_memory_bytes: tools::host_memory_bytes(),
            disk_free_bytes: tools::disk_free_bytes(&self.state_dir),
            warnings: Vec::new(),
            os: std::env::consts::OS.to_string(),
            runtime: RunnerRuntime::Native,
            tools: detected_tools,
            is_elevated: tools::is_elevated(),
            runner_binary_ready,
            runner_binary_version,
        };
        readiness.warnings = native_warnings(&readiness);
        Ok(readiness)
    }

    /// Lista os runners nativos atualmente em execução gerenciados por este agente.
    ///
    /// # Errors
    ///
    /// Não falha em condições normais.
    pub async fn list(&self) -> Result<Vec<RunnerContainer>, DockerError> {
        let snapshot: Vec<Arc<ManagedRunner>> =
            self.runners.read().await.values().cloned().collect();
        let mut out = Vec::new();
        for runner in snapshot {
            if runner.state.lock().await.running {
                out.push(RunnerContainer {
                    name: runner.name.clone(),
                    pool_id: runner.pool_id,
                    container: format!("pid-{}", runner.pid),
                    state: "running".to_string(),
                    created_at: Some(runner.created_at.clone()),
                });
            }
        }
        Ok(out)
    }

    /// Valida o pedido, garante o binário, prepara o workspace efêmero, inicia
    /// o runner sob Job Object e inicia o monitoramento assíncrono de saída.
    ///
    /// # Errors
    ///
    /// `Validation` para pedido inválido, SO não suportado ou teto local atingido;
    /// `Conflict` quando já existe runner ativo com o mesmo nome;
    /// `Unavailable` / `Engine` para falhas de download, workspace ou spawn.
    pub async fn start(
        &self,
        request: &NativeRunnerStartRequest,
        events: RunnerEvents,
    ) -> Result<RunnerStarted, DockerError> {
        request.validate()?;
        self.launcher.check_supported()?;

        let host_cpus = tools::host_cpus();
        let policy = RunnerPolicy::from_env(host_cpus);

        {
            let runners = self.runners.read().await;
            if let Some(existing) = runners.get(&request.name) {
                if existing.state.lock().await.running {
                    return Err(DockerError::Conflict);
                }
            }
        }
        let alive = self.running_count().await;
        if alive >= policy.max_runners {
            return Err(DockerError::Validation(format!(
                "Este host já roda {alive} runner(s), o teto local deste agente ({})",
                readiness::MAX_ENV
            )));
        }

        let effective_limits = request.limits.capped_by(&policy.limits);
        let resolved = self
            .launcher
            .prepare_binary(&self.state_dir, &self.download_lock, &events)
            .await?;

        let state_dir = self.state_dir.clone();
        let bin_dir = resolved.dir.clone();
        let pool_id = request.pool_id;
        let name = request.name.clone();
        let tool_cache = request.tool_cache;
        let workspace = tokio::task::spawn_blocking(move || {
            workspace::prepare(&state_dir, &bin_dir, pool_id, &name, tool_cache)
        })
        .await
        .map_err(|_| DockerError::Engine)??;

        let job = Arc::new(
            JobObject::new(&effective_limits, host_cpus).map_err(|error| {
                tracing::error!(%error, runner = %request.name, "falha ao criar Job Object");
                let root = workspace.root.clone();
                let _ = workspace::cleanup(&root);
                DockerError::Engine
            })?,
        );

        let child = match self.launcher.spawn(request, &workspace, &job) {
            Ok(child) => child,
            Err(error) => {
                job.terminate();
                let root = workspace.root.clone();
                let _ = tokio::task::spawn_blocking(move || workspace::cleanup(&root)).await;
                return Err(error);
            }
        };

        let pid = child.id().unwrap_or(0);
        let (updates_tx, _) = watch::channel(0_u64);
        let managed = Arc::new(ManagedRunner {
            name: request.name.clone(),
            pool_id: request.pool_id,
            pid,
            created_at: chrono::Utc::now().to_rfc3339(),
            workspace_root: workspace.root.clone(),
            job,
            state: Mutex::new(RunnerRunState {
                running: true,
                ..Default::default()
            }),
            updates: updates_tx,
        });

        {
            let mut runners = self.runners.write().await;
            runners.insert(request.name.clone(), Arc::clone(&managed));
        }

        spawn_monitor(Arc::clone(&self.runners), Arc::clone(&managed), child);

        Ok(RunnerStarted {
            name: request.name.clone(),
            container: format!("pid-{pid}"),
            image_digest: Some(format!("native-v{}", resolved.version)),
        })
    }

    /// Acompanha um runner nativo de forma idempotente: entrega todos os chunks
    /// já observados e continua transmitindo até o `RunnerExit`.
    ///
    /// Cancelar `cancel` apenas interrompe a espera local sem matar o processo.
    ///
    /// # Errors
    ///
    /// `Validation` para nome inválido ou acompanhamento cancelado;
    /// `NotFound` quando o runner não é conhecido por este agente.
    pub async fn wait(
        &self,
        name: &str,
        events: RunnerEvents,
        cancel: CancellationToken,
    ) -> Result<RunnerExit, DockerError> {
        validate_runner_name(name)?;
        let runner = self
            .runners
            .read()
            .await
            .get(name)
            .cloned()
            .ok_or(DockerError::NotFound)?;

        let mut rx = runner.updates.subscribe();
        let mut sent: usize = 0;

        loop {
            // Marca o estado atual do watch antes de inspecionar o mutex:
            // qualquer atualização posterior aciona `rx.changed()` sem perda.
            let _ = rx.borrow_and_update();
            let exit = {
                let state = runner.state.lock().await;
                for chunk in &state.chunks[sent..] {
                    let _ = events.send(chunk.clone());
                }
                sent = state.chunks.len();
                state.exit.clone()
            };
            if let Some(exit) = exit {
                return Ok(exit);
            }

            tokio::select! {
                () = cancel.cancelled() => {
                    return Err(DockerError::Validation(
                        "Acompanhamento do runner cancelado".into(),
                    ));
                }
                changed = rx.changed() => {
                    if changed.is_err() {
                        let state = runner.state.lock().await;
                        return Ok(state.exit.clone().unwrap_or_default());
                    }
                }
            }
        }
    }

    /// Encerra o Job Object do runner nomeado, limpa o workspace efêmero e
    /// marca como parado. Já parado/removido conta como concluído.
    ///
    /// # Errors
    ///
    /// `Validation` para nome inválido.
    pub async fn stop(&self, name: &str) -> Result<(), DockerError> {
        validate_runner_name(name)?;
        let removed = self.runners.write().await.remove(name);
        let Some(runner) = removed else {
            return Ok(());
        };

        runner.job.terminate();
        {
            let mut state = runner.state.lock().await;
            state.running = false;
            if state.exit.is_none() {
                state.exit = Some(RunnerExit {
                    exit_code: None,
                    job: state.job.clone(),
                    result: state.result.clone(),
                });
            }
        }
        runner.updates.send_modify(|v| *v = v.wrapping_add(1));

        let root = runner.workspace_root.clone();
        if let Err(error) = tokio::task::spawn_blocking(move || workspace::cleanup(&root)).await {
            tracing::warn!(%error, runner = name, "falha ao limpar workspace no stop");
        }
        Ok(())
    }
}

fn spawn_monitor(
    runners: Arc<RwLock<HashMap<String, Arc<ManagedRunner>>>>,
    managed: Arc<ManagedRunner>,
    mut child: Child,
) {
    tokio::spawn(async move {
        let (raw_tx, mut raw_rx) = mpsc::unbounded_channel::<String>();

        let mut reader_tasks = Vec::new();
        if let Some(stdout) = child.stdout.take() {
            reader_tasks.push(tokio::spawn(pump_stream(stdout, raw_tx.clone())));
        }
        if let Some(stderr) = child.stderr.take() {
            reader_tasks.push(tokio::spawn(pump_stream(stderr, raw_tx.clone())));
        }
        drop(raw_tx);

        let managed_for_parse = Arc::clone(&managed);
        let parse_task = tokio::spawn(async move {
            let mut buffer = LineBuffer::default();
            while let Some(text) = raw_rx.recv().await {
                for line in buffer.push(&text) {
                    record_line(&managed_for_parse, &line).await;
                }
            }
            if let Some(rest) = buffer.finish() {
                record_line(&managed_for_parse, &rest).await;
            }
        });

        let exit_code = match child.wait().await {
            Ok(status) => status.code().map(i64::from),
            Err(error) => {
                tracing::debug!(%error, runner = %managed.name, "erro ao aguardar saída do runner");
                None
            }
        };

        // Garante que qualquer descendente remanescente seja encerrado pelo kernel.
        managed.job.terminate();

        let drain_readers = async {
            for handle in reader_tasks {
                let _ = handle.await;
            }
            let _ = parse_task.await;
        };
        let _ = tokio::time::timeout(LOG_DRAIN, drain_readers).await;

        let root = managed.workspace_root.clone();
        let _ = tokio::task::spawn_blocking(move || {
            if let Err(error) = workspace::cleanup(&root) {
                tracing::warn!(%error, dir = %root.display(), "falha ao limpar workspace após saída do runner");
            }
        })
        .await;

        {
            let mut state = managed.state.lock().await;
            state.running = false;
            if state.exit.is_none() {
                state.exit = Some(RunnerExit {
                    exit_code,
                    job: state.job.clone(),
                    result: state.result.clone(),
                });
            }
        }
        managed.updates.send_modify(|v| *v = v.wrapping_add(1));

        // Mantém o resultado final por um período curto para `wait` tardio e
        // depois libera a entrada (sem remover uma instância mais nova).
        tokio::spawn(async move {
            tokio::time::sleep(EXIT_RETENTION).await;
            let mut map = runners.write().await;
            if map
                .get(&managed.name)
                .is_some_and(|current| Arc::ptr_eq(current, &managed))
            {
                map.remove(&managed.name);
            }
        });
    });
}

async fn pump_stream<R>(mut reader: R, tx: mpsc::UnboundedSender<String>)
where
    R: tokio::io::AsyncRead + Unpin,
{
    let mut buf = [0_u8; 4096];
    loop {
        match reader.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let text = String::from_utf8_lossy(&buf[..n]).into_owned();
                if tx.send(text).is_err() {
                    break;
                }
            }
        }
    }
}

async fn record_line(managed: &ManagedRunner, line: &str) {
    if let Some(chunk) = parse_line(line) {
        {
            let mut state = managed.state.lock().await;
            state.push_chunk(chunk);
        }
        managed.updates.send_modify(|v| *v = v.wrapping_add(1));
    }
}

/// Avisos de prontidão específicos do runtime nativo Windows (sem `DOCKER-USER`).
#[must_use]
pub fn native_warnings(readiness: &RunnerReadiness) -> Vec<String> {
    let mut out = Vec::new();
    if readiness.os != "windows" {
        out.push(format!(
            "Runners nativos exigem Windows (este agente roda em {})",
            readiness.os
        ));
    }
    if readiness.is_elevated == Some(true) {
        out.push(
            "O agente está rodando elevado como Administrador: recomenda-se executar o serviço com uma conta sem privilégios administrativos"
                .to_string(),
        );
    }
    if readiness.max_runners == 0 {
        out.push(format!(
            "{}=0: o teto local deste agente impede runners",
            readiness::MAX_ENV
        ));
    } else if readiness.running >= readiness.max_runners {
        out.push(format!(
            "O teto local deste agente ({}={}) já está em uso",
            readiness::MAX_ENV,
            readiness.max_runners
        ));
    }
    let memory = readiness
        .limits
        .memory
        .as_deref()
        .and_then(parse_memory)
        .or(readiness.host_memory_bytes);
    if memory.is_some_and(|bytes| bytes < LOW_MEMORY_BYTES) {
        out.push("Menos de 2 GB de memória por runner: compilações grandes podem falhar".into());
    }
    if readiness
        .disk_free_bytes
        .is_some_and(|bytes| bytes < LOW_DISK_BYTES)
    {
        out.push("Menos de 10 GB livres no volume do diretório de estado do agente".into());
    }
    if !readiness.runner_binary_ready {
        out.push(
            "Pacote actions-runner-win-x64 ainda não baixado: será obtido e validado por SHA-256 no primeiro job"
                .into(),
        );
    }
    out
}

#[async_trait]
impl NativeRunnerHost for NativeRunnerManager {
    async fn native_runner_readiness(&self) -> Result<RunnerReadiness, DockerError> {
        self.readiness().await
    }

    async fn list_native_runners(&self) -> Result<Vec<RunnerContainer>, DockerError> {
        self.list().await
    }

    async fn start_native_runner(
        &self,
        request: &NativeRunnerStartRequest,
        events: RunnerEvents,
    ) -> Result<RunnerStarted, DockerError> {
        self.start(request, events).await
    }

    async fn wait_native_runner(
        &self,
        name: &str,
        events: RunnerEvents,
        cancel: CancellationToken,
    ) -> Result<RunnerExit, DockerError> {
        self.wait(name, events, cancel).await
    }

    async fn stop_native_runner(&self, name: &str) -> Result<(), DockerError> {
        self.stop(name).await
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use agent_protocol::docker::{ci_runners::RunnerLimits, stacks::Secret};

    use super::*;

    struct MockLauncher {
        bin_dir: PathBuf,
        mode: MockMode,
    }

    #[derive(Clone, Copy)]
    enum MockMode {
        /// Emite Listening -> JobStarted -> JobCompleted e sai com código 0.
        Succeed,
        /// Emite Listening e dorme até ser encerrado via `stop`.
        Sleep,
    }

    #[async_trait]
    impl RunnerLauncher for MockLauncher {
        fn check_supported(&self) -> Result<(), DockerError> {
            Ok(())
        }

        async fn prepare_binary(
            &self,
            _state_dir: &Path,
            _download_lock: &Mutex<()>,
            _events: &RunnerEvents,
        ) -> Result<ResolvedBinary, DockerError> {
            Ok(ResolvedBinary {
                dir: self.bin_dir.clone(),
                version: "2.338.2".to_string(),
            })
        }

        fn spawn(
            &self,
            request: &NativeRunnerStartRequest,
            workspace: &RunnerWorkspace,
            job: &JobObject,
        ) -> Result<Child, DockerError> {
            let mut command = if cfg!(windows) {
                let mut cmd = Command::new("cmd");
                let script = match self.mode {
                    MockMode::Succeed => {
                        "echo 2026-12-26 10:00:00Z: Listening for Jobs & \
                         echo 2026-12-26 10:00:01Z: Running job: build-win & \
                         echo 2026-12-26 10:00:02Z: Job build-win completed with result: Succeeded"
                    }
                    MockMode::Sleep => {
                        "echo 2026-12-26 10:00:00Z: Listening for Jobs & ping -n 30 127.0.0.1 >nul"
                    }
                };
                cmd.args(["/C", script]);
                cmd
            } else {
                let mut cmd = Command::new("sh");
                let script = match self.mode {
                    MockMode::Succeed => {
                        "echo '2026-12-26 10:00:00Z: Listening for Jobs'; \
                         echo '2026-12-26 10:00:01Z: Running job: build-win'; \
                         echo '2026-12-26 10:00:02Z: Job build-win completed with result: Succeeded'"
                    }
                    MockMode::Sleep => {
                        "echo '2026-12-26 10:00:00Z: Listening for Jobs'; sleep 30"
                    }
                };
                cmd.args(["-c", script]);
                cmd
            };

            command
                .current_dir(&workspace.root)
                .envs(workspace.env_vars())
                .env(JIT_ENV, request.jit_config.expose())
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);

            let child = command.spawn().map_err(|_| DockerError::Unavailable)?;
            #[cfg(windows)]
            if let Some(handle) = child.raw_handle() {
                job.assign_process(handle)
                    .map_err(|_| DockerError::Engine)?;
            }
            #[cfg(not(windows))]
            let _ = job;
            Ok(child)
        }
    }

    fn fake_bin_dir(base: &Path) -> PathBuf {
        let dir = base.join("bin-template");
        fs::create_dir_all(dir.join("bin")).unwrap();
        fs::create_dir_all(dir.join("externals")).unwrap();
        fs::write(binary::listener_path(&dir), b"fake").unwrap();
        dir
    }

    fn sample_request(name: &str) -> NativeRunnerStartRequest {
        NativeRunnerStartRequest {
            pool_id: 9,
            name: name.to_string(),
            jit_config: Secret::new("eyJqaXQiOiJ0ZXN0ZSJ9"),
            limits: RunnerLimits {
                cpus: Some(2.0),
                memory: Some("1g".into()),
            },
            tool_cache: true,
        }
    }

    #[test]
    fn avisos_nativos_nao_citam_docker_user_e_alertam_elevacao() {
        let readiness = RunnerReadiness {
            os: "windows".into(),
            runtime: RunnerRuntime::Native,
            max_runners: 2,
            running: 0,
            is_elevated: Some(true),
            host_memory_bytes: Some(1024 * 1024 * 1024),
            disk_free_bytes: Some(1024),
            runner_binary_ready: false,
            ..Default::default()
        };
        let list = native_warnings(&readiness);
        assert!(list.iter().all(|w| !w.contains("DOCKER-USER")), "{list:?}");
        assert!(list.iter().any(|w| w.contains("Administrador")), "{list:?}");
        assert!(list.iter().any(|w| w.contains("2 GB")), "{list:?}");
        assert!(list.iter().any(|w| w.contains("10 GB")), "{list:?}");
        assert!(list.iter().any(|w| w.contains("SHA-256")), "{list:?}");
    }

    #[tokio::test]
    async fn ciclo_de_vida_completo_e_wait_idempotente() {
        let tmp = tempfile::tempdir().unwrap();
        let bin_dir = fake_bin_dir(tmp.path());
        let state_dir = tmp.path().join("state");
        let manager = NativeRunnerManager::with_launcher(
            state_dir.clone(),
            Arc::new(MockLauncher {
                bin_dir,
                mode: MockMode::Succeed,
            }),
        );

        let (start_tx, _start_rx) = mpsc::unbounded_channel();
        let req = sample_request("netmonitor-win-ok-1");
        let started = manager.start(&req, start_tx).await.unwrap();
        assert_eq!(started.name, req.name);
        assert!(started.container.starts_with("pid-"));

        // Primeiro wait acompanha até o fim e recebe todos os chunks.
        let (wait_tx, mut wait_rx) = mpsc::unbounded_channel();
        let exit = manager
            .wait(&req.name, wait_tx, CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(exit.exit_code, Some(0));
        assert_eq!(exit.job.as_deref(), Some("build-win"));
        assert_eq!(exit.result.as_deref(), Some("Succeeded"));

        let mut chunks = Vec::new();
        while let Ok(chunk) = wait_rx.try_recv() {
            chunks.push(chunk);
        }
        assert_eq!(
            chunks,
            vec![
                RunnerChunk::Listening,
                RunnerChunk::JobStarted {
                    job: "build-win".into()
                },
                RunnerChunk::JobCompleted {
                    job: "build-win".into(),
                    result: "Succeeded".into()
                },
            ]
        );

        // Segundo wait (idempotente) recebe o replay completo e o mesmo RunnerExit.
        let (replay_tx, mut replay_rx) = mpsc::unbounded_channel();
        let exit2 = manager
            .wait(&req.name, replay_tx, CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(exit2, exit);
        let mut replayed = Vec::new();
        while let Ok(chunk) = replay_rx.try_recv() {
            replayed.push(chunk);
        }
        assert_eq!(replayed, chunks);

        // Workspace efêmero foi removido após saída.
        assert!(!state_dir.join("runners").join(&req.name).exists());
        assert!(manager.list().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn cancelar_wait_nao_mata_runner_e_stop_encerra_e_limpa() {
        let tmp = tempfile::tempdir().unwrap();
        let bin_dir = fake_bin_dir(tmp.path());
        let state_dir = tmp.path().join("state");
        let manager = NativeRunnerManager::with_launcher(
            state_dir.clone(),
            Arc::new(MockLauncher {
                bin_dir,
                mode: MockMode::Sleep,
            }),
        );

        let (start_tx, _start_rx) = mpsc::unbounded_channel();
        let req = sample_request("netmonitor-win-sleep-1");
        manager.start(&req, start_tx).await.unwrap();

        assert_eq!(manager.list().await.unwrap().len(), 1);

        // Cancelar o wait devolve erro de cancelamento, mas o runner continua ativo.
        let cancel = CancellationToken::new();
        cancel.cancel();
        let (wait_tx, _wait_rx) = mpsc::unbounded_channel();
        let err = manager.wait(&req.name, wait_tx, cancel).await.unwrap_err();
        assert!(matches!(err, DockerError::Validation(_)));
        assert_eq!(manager.list().await.unwrap().len(), 1);

        // Conflito ao tentar iniciar outro runner com o mesmo nome ativo.
        let (dup_tx, _dup_rx) = mpsc::unbounded_channel();
        assert!(matches!(
            manager.start(&req, dup_tx).await,
            Err(DockerError::Conflict)
        ));

        // Stop encerra o processo e remove o workspace.
        manager.stop(&req.name).await.unwrap();
        assert!(manager.list().await.unwrap().is_empty());
        assert!(!state_dir.join("runners").join(&req.name).exists());
        // Stop idempotente para runner já removido.
        manager.stop(&req.name).await.unwrap();
    }

    #[tokio::test]
    async fn readiness_reporta_runtime_nativo_sem_docker_user() {
        let tmp = tempfile::tempdir().unwrap();
        let manager = NativeRunnerManager::new(tmp.path().to_path_buf());
        let info = manager.readiness().await.unwrap();
        assert_eq!(info.runtime, RunnerRuntime::Native);
        assert_eq!(info.os, std::env::consts::OS);
        assert!(!info.docker_available);
        assert_eq!(info.tools.len(), 5);
        assert!(info.warnings.iter().all(|w| !w.contains("DOCKER-USER")));
    }
}
