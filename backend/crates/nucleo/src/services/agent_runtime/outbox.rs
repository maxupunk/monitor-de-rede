//! Buffer de entrega do agente: o que a central ainda não confirmou.
//!
//! Rollups de minuto e resultados de monitor que não voltaram como resposta
//! entram aqui e só saem quando a central confirma que os gravou
//! (`Body::DeliveryAck`). Escrever no socket não é entrega: o que foi enviado e
//! não confirmado sai de novo na próxima conexão, com a mesma identidade
//! ([`Pending::id`]) para a central reconhecer a repetição.
//!
//! Persistido em arquivo, uma linha por evento, para sobreviver a um reinício do
//! agente: guardar um evento acrescenta uma linha, e o arquivo é refeito quando
//! as confirmações acumulam. Há teto de itens e de bytes — descartando os mais
//! antigos, com registro no log — para não encher o disco do servidor
//! monitorado. Cada evento fica em memória já serializado e compartilhado com a
//! gravação, que não copia a fila.

use std::{
    collections::{HashSet, VecDeque},
    io::{BufReader, BufWriter, Write as _},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use serde::Deserialize;
use sha2::{Digest as _, Sha256};
use tokio::sync::Notify;
use uuid::Uuid;

use crate::services::agents::protocol::{AgentEvent, MAX_FRAME_BYTES};

/// Teto do buffer em bytes: dias de rollups de um host com dezenas de
/// containers, sem ocupar o disco do servidor monitorado.
const MAX_BYTES: usize = 64 * 1024 * 1024;
/// Um evento maior que isto não cabe num quadro (com a folga do envelope):
/// guardado, nunca sairia e seguraria todos os que vêm atrás.
const MAX_EVENT_BYTES: usize = MAX_FRAME_BYTES - 1024;
/// O que uma linha do arquivo tem além do evento, com folga.
const LINE_OVERHEAD: usize = 64;
/// Quanto o arquivo pode guardar do que já saiu da fila antes de ser refeito.
const FILE_SLACK: usize = 4 * 1024 * 1024;

/// Um evento à espera de confirmação.
#[derive(Debug, Clone)]
pub struct Pending {
    /// Identidade estável: a mesma em todo reenvio, inclusive depois de o
    /// agente reiniciar.
    pub id: Uuid,
    /// Posição na fila **deste processo**, crescente; é o que a confirmação
    /// cumulativa cita ([`Outbox::ack_through`]). Começa em 1.
    pub seq: u64,
    pub event: AgentEvent,
}

struct Entry {
    id: Uuid,
    seq: u64,
    json: Arc<str>,
}

/// Uma linha do arquivo.
#[derive(Deserialize)]
struct StoredLine {
    id: Uuid,
    event: AgentEvent,
}

struct Queue {
    items: VecDeque<Entry>,
    bytes: usize,
    next_seq: u64,
    /// Total descartado pelo teto desde que o agente subiu.
    discarded: u64,
    /// Sobe a cada alteração; o disco guarda a versão em `OutboxState::io`.
    version: u64,
    /// Há confirmação que ainda não foi ao disco.
    ack_unsaved: bool,
}

impl Queue {
    fn append(&mut self, id: Uuid, json: Arc<str>) {
        let seq = self.next_seq;
        self.next_seq += 1;
        self.bytes += json.len();
        self.items.push_back(Entry { id, seq, json });
    }

    fn pop_oldest(&mut self) {
        if let Some(entry) = self.items.pop_front() {
            self.bytes -= entry.json.len();
        }
    }
}

/// O que se sabe do arquivo.
#[derive(Default)]
struct Disk {
    /// Versão da fila que ele já reflete.
    version: u64,
    /// Última sequência gravada; as seguintes entram no fim.
    last_seq: u64,
    lines: usize,
    bytes: usize,
    /// O fim do arquivo é uma linha inteira escrita por este processo. Sem
    /// isso, acrescentar poderia emendar numa linha cortada.
    appendable: bool,
}

struct OutboxState {
    path: Option<PathBuf>,
    max_items: usize,
    max_bytes: usize,
    queue: Mutex<Queue>,
    /// Serializa a gravação: quem chega com uma versão já gravada (por uma
    /// gravação concorrente que viu a sua alteração) não grava de novo.
    disk: Mutex<Disk>,
    pushed: Notify,
}

pub struct Outbox {
    state: Arc<OutboxState>,
    /// Arquivo do formato antigo, já trazido para o novo, e a versão da fila
    /// que o contém.
    legacy: Option<(PathBuf, u64)>,
}

/// O evento como vai ao fio; `None` quando ele não caberia num quadro ou não
/// voltaria a ser lido (um número não finito vira `null`).
fn sendable(event: &AgentEvent) -> Option<Arc<str>> {
    let json = serde_json::to_string(event).ok()?;
    let readable =
        json.len() <= MAX_EVENT_BYTES && serde_json::from_str::<AgentEvent>(&json).is_ok();
    readable.then(|| json.into())
}

fn warn_unsendable() {
    tracing::warn!("evento do agente grande demais ou ilegível para o canal; descartado");
}

impl OutboxState {
    fn lock_queue(&self) -> std::sync::MutexGuard<'_, Queue> {
        self.queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Descarta os mais antigos até caber no teto e registra quantos foram. O
    /// mais novo sempre fica.
    fn trim(&self, queue: &mut Queue) -> bool {
        let mut trimmed: u64 = 0;
        while queue.items.len() > self.max_items
            || (queue.bytes > self.max_bytes && queue.items.len() > 1)
        {
            queue.pop_oldest();
            trimmed += 1;
        }
        if trimmed == 0 {
            return false;
        }
        queue.discarded += trimmed;
        tracing::warn!(
            descartados = trimmed,
            total = queue.discarded,
            guardados = queue.items.len(),
            "buffer de entrega do agente cheio: os eventos mais antigos foram descartados sem \
             chegar à central"
        );
        true
    }

    fn lock_disk(&self) -> std::sync::MutexGuard<'_, Disk> {
        self.disk
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Grava ao menos até a versão `target` (bloqueante). `compact` refaz o
    /// arquivo para tirar dele o que já saiu da fila.
    fn persist_upto(&self, path: &Path, target: u64, compact: bool) {
        let mut disk = self.lock_disk();
        let (version, rewrite, lines) = {
            let queue = self.lock_queue();
            let stale = disk.lines != queue.items.len();
            if disk.version >= target && !(compact && stale) {
                return;
            }
            let expected = queue.bytes + queue.items.len() * LINE_OVERHEAD;
            let rewrite = compact || !disk.appendable || disk.bytes > expected + FILE_SLACK;
            let from = if rewrite { 0 } else { disk.last_seq };
            let lines: Vec<(Uuid, u64, Arc<str>)> = queue
                .items
                .iter()
                .filter(|entry| entry.seq > from)
                .map(|entry| (entry.id, entry.seq, entry.json.clone()))
                .collect();
            (queue.version, rewrite, lines)
        };
        match write_lines(path, rewrite, &lines) {
            Ok(written) => {
                if rewrite {
                    *disk = Disk::default();
                }
                disk.version = version;
                disk.last_seq = lines.last().map_or(disk.last_seq, |(_, seq, _)| *seq);
                disk.lines += lines.len();
                disk.bytes += written;
                disk.appendable = true;
            }
            Err(error) => {
                disk.appendable = false;
                tracing::warn!(
                    %error,
                    arquivo = %path.display(),
                    "buffer offline não gravado (disco cheio?): um reinício do agente perde o que espera envio"
                );
            }
        }
    }
}

/// Escreve as linhas — num arquivo novo, trocado de uma vez, ou no fim do
/// atual — e devolve quantos bytes foram.
fn write_lines(
    path: &Path,
    rewrite: bool,
    lines: &[(Uuid, u64, Arc<str>)],
) -> std::io::Result<usize> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let temporary = path.with_extension("tmp");
    let file = if rewrite {
        std::fs::File::create(&temporary)?
    } else {
        std::fs::OpenOptions::new().append(true).open(path)?
    };
    let mut file = BufWriter::new(file);
    let mut written = 0;
    for (id, _, json) in lines {
        let head = format!("{{\"id\":\"{id}\",\"event\":");
        file.write_all(head.as_bytes())?;
        file.write_all(json.as_bytes())?;
        file.write_all(b"}\n")?;
        written += head.len() + json.len() + 2;
    }
    file.flush()?;
    if rewrite {
        // Sem isto, uma queda de energia poderia deixar o nome novo apontando
        // para um arquivo vazio. Só na troca: acrescentar não arrisca o que já
        // estava gravado, e um `fsync` por evento desgastaria o disco.
        file.get_ref().sync_all()?;
        drop(file);
        std::fs::rename(&temporary, path)?;
        sync_folder(path);
    }
    Ok(written)
}

/// Leva ao disco a troca de nome. Melhor esforço: nem todo sistema de arquivos
/// aceita, e o conteúdo já está seguro.
fn sync_folder(path: &Path) {
    #[cfg(unix)]
    if let Some(Ok(folder)) = path.parent().map(std::fs::File::open) {
        let _ = folder.sync_all();
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// O que saiu de uma leitura, inteira ou interrompida por `failure`.
#[derive(Default)]
struct Loaded {
    events: Vec<(Uuid, AgentEvent)>,
    failure: Option<std::io::Error>,
}

/// Lê as linhas; a que foi cortada por uma queda é ignorada.
fn read_lines(reader: impl std::io::BufRead) -> Loaded {
    let mut loaded = Loaded::default();
    let mut unreadable: u64 = 0;
    for line in reader.split(b'\n') {
        let line = match line {
            Ok(line) => line,
            Err(error) => {
                loaded.failure = Some(error);
                break;
            }
        };
        if line.is_empty() {
            continue;
        }
        match serde_json::from_slice::<StoredLine>(&line) {
            Ok(line) => loaded.events.push((line.id, line.event)),
            Err(_) => unreadable += 1,
        }
    }
    if unreadable > 0 {
        tracing::warn!(
            linhas = unreadable,
            "linhas ilegíveis no buffer offline; ignoradas"
        );
    }
    loaded
}

fn load(path: &Path) -> Loaded {
    match std::fs::File::open(path) {
        Ok(file) => read_lines(BufReader::new(file)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Loaded::default(),
        Err(error) => Loaded {
            failure: Some(error),
            ..Loaded::default()
        },
    }
}

/// Tira do caminho o arquivo que não pôde ser lido até o fim, para a próxima
/// gravação não apagar o que restou nele. `false` quando nem isso deu certo.
fn set_aside(path: &Path, failure: &std::io::Error) -> bool {
    let kept = path.with_extension("ilegivel");
    match std::fs::rename(path, &kept) {
        Ok(()) => {
            tracing::error!(
                erro = %failure,
                arquivo = %kept.display(),
                "buffer offline não pôde ser lido até o fim; o arquivo foi guardado à parte"
            );
            true
        }
        Err(error) => {
            tracing::error!(
                erro = %failure,
                renomear = %error,
                arquivo = %path.display(),
                "buffer offline ilegível e preso; os eventos ficam só em memória até o agente reiniciar"
            );
            false
        }
    }
}

/// Identidade de um evento do formato antigo, que não tinha uma: sai do
/// conteúdo, para o mesmo arquivo lido de novo não duplicar nada.
fn legacy_id(json: &str) -> Uuid {
    let digest = Sha256::digest(json.as_bytes());
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    Uuid::from_bytes(bytes)
}

impl Outbox {
    fn with_limits(path: Option<PathBuf>, max_items: usize, max_bytes: usize) -> Self {
        Self {
            state: Arc::new(OutboxState {
                path,
                max_items: max_items.max(1),
                max_bytes,
                queue: Mutex::new(Queue {
                    items: VecDeque::new(),
                    bytes: 0,
                    next_seq: 1,
                    discarded: 0,
                    version: 0,
                    ack_unsaved: false,
                }),
                disk: Mutex::new(Disk::default()),
                pushed: Notify::new(),
            }),
            legacy: None,
        }
    }

    /// Em memória, sem arquivo (testes).
    #[must_use]
    pub fn in_memory(max_items: usize) -> Self {
        Self::with_limits(None, max_items, MAX_BYTES)
    }

    /// Abre o arquivo existente.
    #[must_use]
    pub fn open(path: PathBuf, max_items: usize) -> Self {
        let Loaded { events, failure } = load(&path);
        let usable = failure
            .as_ref()
            .is_none_or(|failure| set_aside(&path, failure));
        let outbox = Self::with_limits(usable.then(|| path.clone()), max_items, MAX_BYTES);
        let target = {
            let mut queue = outbox.state.lock_queue();
            for (id, event) in events {
                match sendable(&event) {
                    Some(json) => queue.append(id, json),
                    None => warn_unsendable(),
                }
            }
            outbox.state.trim(&mut queue);
            queue.version += u64::from(failure.is_some());
            queue.version
        };
        // O que se salvou da leitura interrompida ganha um arquivo novo já.
        if usable {
            outbox.state.persist_upto(&path, target, false);
        }
        outbox
    }

    /// Traz os eventos do arquivo dos agentes até o protocolo 12. O arquivo fica
    /// onde está até [`Self::discard_legacy`]: se esta versão não ficar de pé,
    /// a anterior volta e o encontra como deixou.
    #[must_use]
    pub fn with_legacy(mut self, legacy: PathBuf) -> Self {
        let Ok(text) = std::fs::read_to_string(&legacy) else {
            return self;
        };
        let events: Vec<AgentEvent> = match serde_json::from_str(&text) {
            Ok(events) => events,
            Err(error) => {
                tracing::warn!(%error, arquivo = %legacy.display(), "buffer do agente anterior ilegível; ignorado");
                return self;
            }
        };
        drop(text);
        let target = {
            let mut queue = self.state.lock_queue();
            let mut known: HashSet<Uuid> = queue.items.iter().map(|entry| entry.id).collect();
            for event in events {
                let Some(json) = sendable(&event) else {
                    warn_unsendable();
                    continue;
                };
                let id = legacy_id(&json);
                if known.insert(id) {
                    queue.append(id, json);
                }
            }
            self.state.trim(&mut queue);
            queue.version += 1;
            queue.version
        };
        if let Some(path) = &self.state.path {
            self.state.persist_upto(path, target, false);
        }
        self.legacy = Some((legacy, target));
        self
    }

    /// Esta versão se firmou: apaga o arquivo antigo, se o que havia nele já
    /// está no novo.
    pub fn discard_legacy(&self) {
        let Some((legacy, target)) = &self.legacy else {
            return;
        };
        if self.state.lock_disk().version >= *target {
            let _ = std::fs::remove_file(legacy);
        }
    }

    /// Grava até `target` e espera a gravação terminar.
    async fn persist(&self, target: u64, compact: bool) {
        let Some(path) = self.state.path.clone() else {
            return;
        };
        let state = self.state.clone();
        if tokio::task::spawn_blocking(move || state.persist_upto(&path, target, compact))
            .await
            .is_err()
        {
            tracing::warn!("falha ao gravar o buffer offline do agente");
        }
    }

    /// Enfileira e só retorna com o evento no disco: um reinício logo depois
    /// não o perde. Gravações concorrentes coalescem numa só. `false` quando o
    /// evento não pode ir pelo canal e foi descartado.
    pub async fn push(&self, event: AgentEvent) -> bool {
        let Some(json) = sendable(&event) else {
            warn_unsendable();
            return false;
        };
        let target = {
            let mut queue = self.state.lock_queue();
            queue.append(Uuid::new_v4(), json);
            self.state.trim(&mut queue);
            queue.version += 1;
            queue.version
        };
        self.persist(target, false).await;
        self.state.pushed.notify_one();
        true
    }

    /// Espera um evento novo entrar.
    pub async fn pushed(&self) {
        self.state.pushed.notified().await;
    }

    /// Garante no disco o estado atual (encerramento do agente).
    pub async fn flush(&self) {
        let version = self.state.lock_queue().version;
        self.persist(version, true).await;
    }

    /// O próximo lote a enviar depois de `sent` (0 = nada enviado nesta
    /// conexão), sem remover nada. Os já enviados e não confirmados ocupam a
    /// janela: no máximo `max_items` e, passado o primeiro, `max_bytes` em voo.
    #[must_use]
    pub fn next_batch(&self, sent: u64, max_items: usize, max_bytes: usize) -> Vec<Pending> {
        let queue = self.state.lock_queue();
        let mut batch = Vec::new();
        let mut bytes = 0;
        for (index, entry) in queue.items.iter().enumerate() {
            bytes += entry.json.len();
            if entry.seq <= sent {
                continue;
            }
            if index >= max_items || (index > 0 && bytes > max_bytes) {
                break;
            }
            // Sempre legível: `sendable` conferiu na entrada.
            if let Ok(event) = serde_json::from_str(&entry.json) {
                batch.push(Pending {
                    id: entry.id,
                    seq: entry.seq,
                    event,
                });
            }
        }
        batch
    }

    /// A central gravou tudo até `seq`. Pela sequência, e não pela contagem: um
    /// `push` que descartou o mais antigo no meio do caminho não faz a
    /// confirmação apagar um evento que não saiu.
    ///
    /// O disco é atualizado depois ([`Self::save_acks`]): perder isso só reenvia
    /// o que a central já reconhece.
    pub fn ack_through(&self, seq: u64) {
        let mut queue = self.state.lock_queue();
        let before = queue.items.len();
        while queue.items.front().is_some_and(|entry| entry.seq <= seq) {
            queue.pop_oldest();
        }
        if queue.items.len() != before {
            queue.version += 1;
            queue.ack_unsaved = true;
        }
    }

    /// Leva ao disco, em segundo plano, as confirmações acumuladas. Separado do
    /// [`Self::ack_through`] para esvaziar um buffer grande sem regravar o
    /// arquivo inteiro a cada lote.
    pub fn save_acks(&self) {
        let target = {
            let mut queue = self.state.lock_queue();
            if !std::mem::take(&mut queue.ack_unsaved) {
                return;
            }
            queue.version
        };
        if let Some(path) = self.state.path.clone() {
            let state = self.state.clone();
            tokio::task::spawn_blocking(move || state.persist_upto(&path, target, true));
        }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.state.lock_queue().items.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.state.lock_queue().items.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use chrono::Utc;

    use super::*;
    use crate::services::telemetry::rollup::MetricsRollup;

    fn rollup(samples: u32) -> AgentEvent {
        AgentEvent::MetricsRollup {
            rollup: Box::new(MetricsRollup {
                bucket_at: Utc::now(),
                samples,
                host: None,
                containers: Vec::new(),
            }),
        }
    }

    fn samples(pending: &[Pending]) -> Vec<u32> {
        pending
            .iter()
            .map(|item| match &item.event {
                AgentEvent::MetricsRollup { rollup } => rollup.samples,
                _ => 0,
            })
            .collect()
    }

    fn all(outbox: &Outbox) -> Vec<Pending> {
        outbox.next_batch(0, usize::MAX, usize::MAX)
    }

    fn temp_path(dir: &tempfile::TempDir) -> PathBuf {
        dir.path().join("estado").join("deliveries.jsonl")
    }

    async fn filled(count: u32, max_items: usize) -> Outbox {
        let outbox = Outbox::in_memory(max_items);
        for n in 1..=count {
            outbox.push(rollup(n)).await;
        }
        outbox
    }

    #[tokio::test]
    async fn teto_de_itens_descarta_os_mais_antigos_e_conta() {
        let outbox = filled(3, 2).await;
        assert_eq!(samples(&all(&outbox)), vec![2, 3]);
        assert_eq!(outbox.state.lock_queue().discarded, 1);
    }

    #[tokio::test]
    async fn teto_de_bytes_descarta_os_mais_antigos_mas_guarda_o_novo() {
        let one = sendable(&rollup(1)).expect("cabe").len();
        let outbox = Outbox::with_limits(None, 100, one * 2 + one / 2);
        for n in 1..=3 {
            outbox.push(rollup(n)).await;
        }
        assert_eq!(samples(&all(&outbox)), vec![2, 3]);

        let tiny = Outbox::with_limits(None, 100, 1);
        tiny.push(rollup(1)).await;
        tiny.push(rollup(2)).await;
        assert_eq!(samples(&all(&tiny)), vec![2], "o mais novo sempre fica");
    }

    #[tokio::test]
    async fn evento_que_nao_cabe_no_quadro_nao_prende_a_fila() {
        let outbox = Outbox::in_memory(10);
        outbox
            .push(AgentEvent::DiscoveryResult {
                result: Box::new(agent_protocol::probes::ProbeDiscoveryResultPayload {
                    run_id: 1,
                    task_id: None,
                    hosts: Vec::new(),
                    error: Some("x".repeat(MAX_FRAME_BYTES)),
                }),
            })
            .await;
        outbox.push(rollup(1)).await;
        assert_eq!(samples(&all(&outbox)), vec![1]);
    }

    #[tokio::test]
    async fn reinicio_guarda_o_evento_com_a_mesma_identidade() {
        let dir = tempfile::tempdir().expect("pasta");
        let path = temp_path(&dir);
        let outbox = Outbox::open(path.clone(), 10);
        outbox.push(rollup(7)).await;
        let before = all(&outbox);

        // Sem esperar nada em segundo plano: o `push` já deixou no disco.
        let reopened = all(&Outbox::open(path, 10));
        assert_eq!(samples(&reopened), vec![7]);
        assert_eq!(reopened[0].id, before[0].id);
    }

    fn legacy_file(dir: &tempfile::TempDir, events: &[AgentEvent]) -> PathBuf {
        let path = dir.path().join("outbox.json");
        std::fs::write(&path, serde_json::to_string(events).expect("json")).expect("antigo");
        path
    }

    #[tokio::test]
    async fn arquivo_do_protocolo_12_e_trazido_e_so_sai_depois_de_confirmado() {
        let dir = tempfile::tempdir().expect("pasta");
        let path = temp_path(&dir);
        let events = [rollup(1), rollup(2)];
        let legacy = legacy_file(&dir, &events);
        let before = std::fs::read(&legacy).expect("antigo");

        let first = Outbox::open(path.clone(), 10).with_legacy(legacy.clone());
        first.push(rollup(3)).await;
        assert_eq!(samples(&all(&first)), vec![1, 2, 3]);
        // Se a versão 12 voltar agora, encontra o arquivo dela intacto.
        assert_eq!(std::fs::read(&legacy).expect("antigo"), before);

        // Partida seguinte antes de confirmar: nada entra duas vezes.
        let second = Outbox::open(path.clone(), 10).with_legacy(legacy.clone());
        assert_eq!(samples(&all(&second)), vec![1, 2, 3]);
        assert_eq!(all(&second)[0].id, all(&first)[0].id);
        second.discard_legacy();
        assert!(!legacy.exists());
        assert_eq!(samples(&all(&Outbox::open(path, 10))), vec![1, 2, 3]);
    }

    #[tokio::test]
    async fn arquivo_antigo_fica_se_o_novo_nao_pode_ser_gravado() {
        let dir = tempfile::tempdir().expect("pasta");
        let legacy = legacy_file(&dir, &[rollup(1)]);
        // Um arquivo no lugar da pasta: nada pode ser gravado ali.
        let folder = dir.path().join("estado");
        std::fs::write(&folder, b"x").expect("arquivo");
        let outbox = Outbox::open(folder.join("deliveries.jsonl"), 10).with_legacy(legacy.clone());
        outbox.discard_legacy();
        assert!(legacy.exists());
        assert_eq!(outbox.len(), 1);
    }

    /// Entrega o conteúdo e depois falha, como um disco com setor ruim.
    struct BadSector(std::io::Cursor<Vec<u8>>);

    impl std::io::Read for BadSector {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            match self.0.read(buffer)? {
                0 => Err(std::io::Error::other("setor ruim")),
                read => Ok(read),
            }
        }
    }

    #[tokio::test]
    async fn erro_de_leitura_nao_e_confundido_com_o_fim_do_arquivo() {
        let dir = tempfile::tempdir().expect("pasta");
        let path = temp_path(&dir);
        Outbox::open(path.clone(), 10).push(rollup(1)).await;
        let bytes = std::fs::read(&path).expect("arquivo");
        let loaded = read_lines(BufReader::new(BadSector(std::io::Cursor::new(bytes))));
        assert_eq!(loaded.events.len(), 1);
        assert!(loaded.failure.is_some());
    }

    #[tokio::test]
    async fn arquivo_que_nao_pode_ser_lido_e_guardado_a_parte() {
        let dir = tempfile::tempdir().expect("pasta");
        let path = temp_path(&dir);
        // Uma pasta no lugar do arquivo: existe, mas a leitura falha.
        std::fs::create_dir_all(path.join("conteudo")).expect("pasta");
        let outbox = Outbox::open(path.clone(), 10);
        assert!(path.with_extension("ilegivel").join("conteudo").exists());
        outbox.push(rollup(1)).await;
        assert_eq!(samples(&all(&Outbox::open(path, 10))), vec![1]);
    }

    #[tokio::test]
    async fn linha_cortada_por_uma_queda_nao_leva_as_outras() {
        let dir = tempfile::tempdir().expect("pasta");
        let path = temp_path(&dir);
        let outbox = Outbox::open(path.clone(), 10);
        outbox.push(rollup(1)).await;
        outbox.push(rollup(2)).await;
        let bytes = std::fs::read(&path).expect("arquivo");
        std::fs::write(&path, &bytes[..bytes.len() - 5]).expect("corte");

        let reopened = Outbox::open(path.clone(), 10);
        assert_eq!(samples(&all(&reopened)), vec![1]);
        reopened.push(rollup(3)).await;
        assert_eq!(samples(&all(&Outbox::open(path, 10))), vec![1, 3]);
    }

    #[tokio::test]
    async fn guardar_acrescenta_uma_linha_e_a_confirmacao_refaz_o_arquivo() {
        let dir = tempfile::tempdir().expect("pasta");
        let path = temp_path(&dir);
        let outbox = Outbox::open(path.clone(), 10);
        outbox.push(rollup(1)).await;
        let first = std::fs::read(&path).expect("arquivo");
        outbox.push(rollup(2)).await;
        outbox.ack_through(1);
        outbox.push(rollup(3)).await;
        let grown = std::fs::read(&path).expect("arquivo");
        assert!(grown.starts_with(&first), "só cresce no fim");
        assert_eq!(grown.iter().filter(|byte| **byte == b'\n').count(), 3);

        outbox.flush().await;
        assert_eq!(samples(&all(&Outbox::open(path, 10))), vec![2, 3]);
    }

    #[tokio::test]
    async fn arquivo_com_muito_do_que_ja_saiu_e_refeito_ao_guardar() {
        let dir = tempfile::tempdir().expect("pasta");
        let path = temp_path(&dir);
        let outbox = Outbox::open(path.clone(), 10);
        outbox.push(rollup(1)).await;
        outbox.ack_through(1);
        outbox.state.lock_disk().bytes = FILE_SLACK * 2;
        outbox.push(rollup(2)).await;
        assert_eq!(samples(&all(&Outbox::open(path, 10))), vec![2]);
    }

    #[test]
    fn abrir_sem_arquivo_nao_cria_nada() {
        let dir = tempfile::tempdir().expect("pasta");
        let path = temp_path(&dir);
        assert!(Outbox::open(path.clone(), 10).is_empty());
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn so_a_confirmacao_tira_o_evento_e_ela_e_cumulativa() {
        let outbox = filled(3, 10).await;
        let batch = outbox.next_batch(0, 2, usize::MAX);
        assert_eq!(samples(&batch), vec![1, 2]);
        assert_eq!(outbox.len(), 3, "enviar não remove");
        outbox.ack_through(batch[1].seq);
        assert_eq!(samples(&all(&outbox)), vec![3]);
    }

    #[tokio::test]
    async fn o_que_esta_em_voo_ocupa_a_janela() {
        let outbox = filled(5, 10).await;
        let first = outbox.next_batch(0, 2, usize::MAX);
        let sent = first[1].seq;
        assert!(outbox.next_batch(sent, 2, usize::MAX).is_empty());
        outbox.ack_through(first[0].seq);
        assert_eq!(samples(&outbox.next_batch(sent, 2, usize::MAX)), vec![3]);
    }

    #[tokio::test]
    async fn janela_de_bytes_sempre_deixa_passar_ao_menos_um() {
        let outbox = filled(3, 10).await;
        assert_eq!(samples(&outbox.next_batch(0, 10, 1)), vec![1]);
    }

    #[tokio::test]
    async fn confirmacao_nao_apaga_evento_que_nao_saiu() {
        let outbox = filled(3, 3).await;
        let batch = outbox.next_batch(0, 2, usize::MAX);
        // Entre o envio e a confirmação, o teto descarta o mais antigo (1).
        outbox.push(rollup(4)).await;
        outbox.ack_through(batch[1].seq);
        assert_eq!(samples(&all(&outbox)), vec![3, 4]);
    }

    #[tokio::test]
    async fn encerramento_grava_as_confirmacoes() {
        let dir = tempfile::tempdir().expect("pasta");
        let path = temp_path(&dir);
        let outbox = Outbox::open(path.clone(), 10);
        outbox.push(rollup(1)).await;
        outbox.push(rollup(2)).await;
        outbox.ack_through(1);
        outbox.flush().await;
        assert_eq!(samples(&all(&Outbox::open(path, 10))), vec![2]);
    }
}
