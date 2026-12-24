//! Execução de um CLI no host do agente (`docker compose`, `git`), com cada
//! linha de saída repassada como progresso.
//!
//! Só o agente chama isto (ADR 010, ADR 014): o processo da API nunca
//! executa `docker` nem `git`. Os argumentos vão um a um — nunca por shell —
//! e segredos vão por variável de ambiente do processo filho, nunca na linha
//! de comando, que qualquer `ps` do host mostraria.

use std::{collections::VecDeque, future::Future, path::Path, process::Stdio, time::Duration};

use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, BufReader},
    sync::mpsc,
};

use super::{maintenance::Progress, DockerError};

/// Linhas finais guardadas para a mensagem de erro.
const TAIL_LINES: usize = 20;
/// Depois do prazo: quanto o comando tem para sair sozinho, e quanto se espera a
/// saída dele fechar.
const TERM_GRACE: Duration = Duration::from_secs(15);
const KILL_GRACE: Duration = Duration::from_secs(10 * 60);
/// Teto de uma linha: a que passa disso sai em pedaços.
const MAX_LINE_BYTES: u64 = 64 * 1024;

/// O que o comando deixou: se terminou bem e as últimas linhas.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliOutcome {
    pub success: bool,
    pub tail: Vec<String>,
}

impl CliOutcome {
    /// As últimas linhas numa só, para a mensagem de erro.
    #[must_use]
    pub fn summary(&self) -> String {
        self.tail.join(" | ")
    }
}

/// O comando a executar.
pub struct Cli<'a> {
    pub program: &'a str,
    pub args: &'a [String],
    pub envs: &'a [(String, String)],
    pub cwd: Option<&'a Path>,
    pub timeout: Duration,
}

impl<'a> Cli<'a> {
    #[must_use]
    pub const fn new(program: &'a str, args: &'a [String], timeout: Duration) -> Self {
        Self {
            program,
            args,
            envs: &[],
            cwd: None,
            timeout,
        }
    }

    #[must_use]
    pub const fn envs(mut self, envs: &'a [(String, String)]) -> Self {
        self.envs = envs;
        self
    }

    #[must_use]
    pub const fn cwd(mut self, cwd: &'a Path) -> Self {
        self.cwd = Some(cwd);
        self
    }

    /// Executa e repassa stdout e stderr, linha a linha, para `progress`.
    ///
    /// # Errors
    ///
    /// `Unavailable` quando o programa não existe ou estoura o tempo;
    /// `Engine` quando a saída não pode ser lida.
    pub async fn run(self, progress: &Progress) -> Result<CliOutcome, DockerError> {
        let mut command = tokio::process::Command::new(self.program);
        command
            .args(self.args)
            .envs(self.envs.iter().map(|(key, value)| (key, value)))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        // Um grupo só dele: o `docker compose` é outro processo (o plugin), que
        // sobreviveria à morte do `docker`.
        #[cfg(unix)]
        command.process_group(0);
        if let Some(cwd) = self.cwd {
            command.current_dir(cwd);
        }
        let mut child = command.spawn().map_err(|_| DockerError::Unavailable)?;
        let stdout = child.stdout.take().ok_or(DockerError::Engine)?;
        let stderr = child.stderr.take().ok_or(DockerError::Engine)?;
        let (lines_tx, mut lines_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        for reader in [
            Box::new(stdout) as Box<dyn tokio::io::AsyncRead + Unpin + Send>,
            Box::new(stderr),
        ] {
            let lines_tx = lines_tx.clone();
            tokio::spawn(forward_output(reader, lines_tx));
        }
        drop(lines_tx);

        let mut tail: VecDeque<String> = VecDeque::with_capacity(TAIL_LINES + 1);
        let collect = async {
            while let Some(line) = lines_rx.recv().await {
                let _ = progress.send(line.clone());
                tail.push_back(line);
                if tail.len() > TAIL_LINES {
                    tail.pop_front();
                }
            }
            child.wait().await
        };
        let Ok(status) = tokio::time::timeout(self.timeout, collect).await else {
            stop_group(&mut child, &mut lines_rx).await;
            return Err(DockerError::Unavailable);
        };
        let status = status.map_err(|_| DockerError::Engine)?;
        Ok(CliOutcome {
            success: status.success(),
            tail: tail.into(),
        })
    }
}

/// Encerra o comando que passou do prazo e **espera** tudo o que ele abriu sair:
/// a saída só fecha quando o último descendente a larga, inclusive um que tenha
/// ido para outro grupo.
async fn stop_group(
    child: &mut tokio::process::Child,
    output: &mut mpsc::UnboundedReceiver<String>,
) {
    let pid = child.id();
    signal_group(pid, false);
    if !closes_within(output, TERM_GRACE).await {
        signal_group(pid, true);
        let _ = child.start_kill();
        if !closes_within(output, KILL_GRACE).await {
            tracing::error!("um comando passou do prazo e não terminou nem à força");
        }
    }
    let _ = child.start_kill();
    let _ = child.wait().await;
}

async fn closes_within(output: &mut mpsc::UnboundedReceiver<String>, limit: Duration) -> bool {
    let drain = async { while output.recv().await.is_some() {} };
    tokio::time::timeout(limit, drain).await.is_ok()
}

#[cfg(unix)]
fn signal_group(pid: Option<u32>, force: bool) {
    let Some(pid) = pid.and_then(|pid| i32::try_from(pid).ok()) else {
        return;
    };
    let signal = if force { libc::SIGKILL } else { libc::SIGTERM };
    // SAFETY: só manda um sinal; o grupo é o que `process_group(0)` criou para
    // este filho, ainda não recolhido.
    unsafe {
        libc::killpg(pid, signal);
    }
}

#[cfg(not(unix))]
fn signal_group(_pid: Option<u32>, _force: bool) {}

/// Lê a saída até o fim, qualquer que seja a codificação: parar no meio
/// fecharia o pipe e derrubaria o processo na próxima escrita.
async fn forward_output(
    reader: impl tokio::io::AsyncRead + Unpin,
    lines: mpsc::UnboundedSender<String>,
) {
    let mut reader = BufReader::new(reader);
    let mut buffer = Vec::new();
    loop {
        buffer.clear();
        let read = (&mut reader)
            .take(MAX_LINE_BYTES)
            .read_until(b'\n', &mut buffer)
            .await;
        if !matches!(read, Ok(size) if size > 0) {
            break;
        }
        let text = String::from_utf8_lossy(&buffer);
        let _ = lines.send(text.trim_end_matches(['\r', '\n']).to_string());
    }
}

/// Roda `work` com um [`Progress`] cujas linhas são convertidas por `map` e
/// entregues em `tx`, aguardando o esvaziamento antes de retornar.
pub async fn forward_lines<C, T, F, Fut>(
    tx: &mpsc::UnboundedSender<C>,
    map: impl Fn(String) -> C + Send + 'static,
    work: F,
) -> T
where
    C: Send + 'static,
    F: FnOnce(Progress) -> Fut,
    Fut: Future<Output = T>,
{
    let (progress, mut lines) = mpsc::unbounded_channel::<String>();
    let tx = tx.clone();
    let forward = tokio::spawn(async move {
        while let Some(text) = lines.recv().await {
            if tx.send(map(text)).is_err() {
                break;
            }
        }
    });
    let result = work(progress).await;
    let _ = forward.await;
    result
}

/// A saída inteira de um comando curto (`git rev-parse`, `--version`), sem
/// progresso.
///
/// # Errors
///
/// `Unavailable` quando o programa não existe ou estoura o tempo.
pub async fn capture(
    program: &str,
    args: &[&str],
    cwd: Option<&Path>,
    timeout: Duration,
) -> Result<(bool, String), DockerError> {
    capture_with_envs(program, args, &[], cwd, timeout).await
}

/// Igual a [`capture`], passando variáveis de ambiente explícitas ao processo
/// filho (ex.: `GIT_CONFIG_*` para `safe.directory`).
///
/// # Errors
///
/// `Unavailable` quando o programa não existe ou estoura o tempo.
pub async fn capture_with_envs(
    program: &str,
    args: &[&str],
    envs: &[(String, String)],
    cwd: Option<&Path>,
    timeout: Duration,
) -> Result<(bool, String), DockerError> {
    let mut command = tokio::process::Command::new(program);
    command
        .args(args)
        .envs(envs.iter().map(|(key, value)| (key, value)))
        .stdin(Stdio::null())
        .kill_on_drop(true);
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    let output = tokio::time::timeout(timeout, command.output())
        .await
        .map_err(|_| DockerError::Unavailable)?
        .map_err(|_| DockerError::Unavailable)?;
    Ok((
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).trim().to_string(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn lines_of(output: &[u8]) -> Vec<String> {
        let (tx, mut rx) = mpsc::unbounded_channel();
        forward_output(output, tx).await;
        let mut lines = Vec::new();
        while let Some(line) = rx.recv().await {
            lines.push(line);
        }
        lines
    }

    #[tokio::test]
    async fn byte_fora_de_utf8_nao_interrompe_a_leitura() {
        assert_eq!(
            lines_of(b"antes\r\na\xE7\xE3o\n\ndepois").await,
            ["antes", "a\u{FFFD}\u{FFFD}o", "", "depois"]
        );
    }

    #[tokio::test]
    async fn linha_sem_fim_sai_em_pedacos() {
        let size = usize::try_from(MAX_LINE_BYTES).expect("cabe");
        let lines = lines_of(&vec![b'x'; size + 1]).await;
        assert_eq!(lines.iter().map(String::len).collect::<Vec<_>>(), [size, 1]);
    }
}
