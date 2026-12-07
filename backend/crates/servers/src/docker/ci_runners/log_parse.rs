//! A saída do runner virando andamento ([`RunnerChunk`]) — funções puras.
//!
//! O runner escreve linhas como `2026-12-05 21:40:00Z: Listening for Jobs`.
//! O log do Docker chega em blocos (que podem cortar uma linha ao meio) e,
//! no follow, com o carimbo de tempo da Engine na frente; [`LineBuffer`]
//! junta os pedaços e [`parse_line`] reconhece as três linhas que importam.

use super::RunnerChunk;

const LISTENING: &str = "Listening for Jobs";
const RUNNING_JOB: &str = "Running job: ";
const COMPLETED: &str = " completed with result: ";
/// Teto de uma linha guardada à espera do fim (protege a memória do agente).
const MAX_PENDING_BYTES: usize = 64 * 1024;

/// Uma linha do runner → andamento, quando é uma das que importam.
#[must_use]
pub fn parse_line(line: &str) -> Option<RunnerChunk> {
    let line = line.trim();
    if line.contains(LISTENING) {
        return Some(RunnerChunk::Listening);
    }
    if let Some(at) = line.find(RUNNING_JOB) {
        let job = line[at + RUNNING_JOB.len()..].trim();
        return (!job.is_empty()).then(|| RunnerChunk::JobStarted {
            job: job.to_string(),
        });
    }
    let at = line.rfind(COMPLETED)?;
    let result = line[at + COMPLETED.len()..].trim();
    let head = &line[..at];
    let start = head
        .find(": Job ")
        .map(|found| found + ": Job ".len())
        .or_else(|| head.starts_with("Job ").then_some("Job ".len()))?;
    let job = head[start..].trim();
    (!job.is_empty() && !result.is_empty()).then(|| RunnerChunk::JobCompleted {
        job: job.to_string(),
        result: result.to_string(),
    })
}

/// Junta os blocos do log em linhas inteiras.
#[derive(Debug, Default)]
pub struct LineBuffer {
    pending: String,
}

impl LineBuffer {
    /// As linhas que este bloco completou (sem o carimbo da Engine).
    pub fn push(&mut self, text: &str) -> Vec<String> {
        self.pending.push_str(text);
        let mut lines = Vec::new();
        while let Some(end) = self.pending.find('\n') {
            let line: String = self.pending.drain(..=end).collect();
            lines.push(strip_engine_timestamp(line.trim_end()).to_string());
        }
        if self.pending.len() > MAX_PENDING_BYTES {
            self.pending.clear();
        }
        lines
    }

    /// O que sobrou sem quebra de linha (o fim do log).
    pub fn finish(&mut self) -> Option<String> {
        let rest = std::mem::take(&mut self.pending);
        let rest = strip_engine_timestamp(rest.trim_end());
        (!rest.is_empty()).then(|| rest.to_string())
    }
}

/// Tira o carimbo RFC 3339 que a Engine põe na frente com `timestamps=true`
/// (`2026-12-05T21:40:00.123456789Z `).
fn strip_engine_timestamp(line: &str) -> &str {
    match line.split_once(' ') {
        Some((stamp, rest))
            if stamp.len() >= 20
                && stamp.ends_with('Z')
                && stamp.as_bytes().get(10) == Some(&b'T')
                && stamp.as_bytes()[..4].iter().all(u8::is_ascii_digit) =>
        {
            rest
        }
        _ => line,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linhas_reais_do_runner() {
        assert_eq!(
            parse_line("2026-12-05 21:40:00Z: Listening for Jobs"),
            Some(RunnerChunk::Listening)
        );
        assert_eq!(
            parse_line("2026-12-05 21:40:05Z: Running job: clippy"),
            Some(RunnerChunk::JobStarted {
                job: "clippy".into()
            })
        );
        assert_eq!(
            parse_line("2026-12-05 21:44:12Z: Job clippy completed with result: Succeeded"),
            Some(RunnerChunk::JobCompleted {
                job: "clippy".into(),
                result: "Succeeded".into()
            })
        );
        assert_eq!(
            parse_line("2026-12-05 21:44:12Z: Job test (sqlite) completed with result: Failed"),
            Some(RunnerChunk::JobCompleted {
                job: "test (sqlite)".into(),
                result: "Failed".into()
            })
        );
        assert_eq!(
            parse_line("Job build completed with result: Canceled"),
            Some(RunnerChunk::JobCompleted {
                job: "build".into(),
                result: "Canceled".into()
            })
        );
    }

    #[test]
    fn linhas_sem_andamento_sao_ignoradas() {
        for line in [
            "",
            "√ Connected to GitHub",
            "Current runner version: '2.338.2'",
            "2026-12-05 21:40:00Z: Running job: ",
            "completed with result: Succeeded",
        ] {
            assert_eq!(parse_line(line), None, "{line}");
        }
    }

    #[test]
    fn blocos_cortados_viram_linhas_inteiras_sem_o_carimbo_da_engine() {
        let mut buffer = LineBuffer::default();
        assert!(buffer
            .push("2026-12-06T00:40:00.123456789Z 2026-12-05 21:40:00Z: Listen")
            .is_empty());
        let lines = buffer.push(
            "ing for Jobs\n2026-12-06T00:40:05.1Z 2026-12-05 21:40:05Z: Running job: fmt\nfim",
        );
        assert_eq!(
            lines,
            vec![
                "2026-12-05 21:40:00Z: Listening for Jobs".to_string(),
                "2026-12-05 21:40:05Z: Running job: fmt".to_string(),
            ]
        );
        assert_eq!(parse_line(&lines[0]), Some(RunnerChunk::Listening));
        assert_eq!(buffer.finish().as_deref(), Some("fim"));
        assert_eq!(buffer.finish(), None);
    }
}
