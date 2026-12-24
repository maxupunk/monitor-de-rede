//! Da origem ao destino, pela central (ADR 026 §2).
//!
//! A central abre as duas pontes — o `VolumeExport` (ou o `ImageSave`) no
//! agente da origem e o `VolumeImport` (ou o `ImageImport`) no do destino — e
//! copia os bytes de uma para a outra **sem gravar em disco**: a janela de
//! crédito de cada ponte faz o destino lento segurar a origem. No caminho, a
//! central calcula o SHA-256 do que mandou; o destino calcula o do que
//! gravou; os dois têm de bater.

use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

use agent_protocol::docker::transfers::{
    ImageSaveRequest, SyncRole, VolumeImportReport, VolumeImportRequest, VolumeSyncRequest,
    TRANSFER_LABEL,
};
use netmonitor_core::{
    agents::bridge::RawTunnel,
    shared::errors::{AppError, AppResult},
};

use super::{cancel::interrupted, TransferHost, VolumeCopy};
use crate::docker::{
    builds::{read_report, ImageHost, ImageImportRequest},
    maintenance::DockerMaintenance,
    read_tail_json, DockerError,
};

/// Quanto esperar o agente confirmar o fim de uma passada do `rsync`.
const FINISH_GRACE: Duration = Duration::from_secs(60);
/// De quanto em quanto tempo o andamento de uma cópia é relatado.
const PROGRESS_EVERY: Duration = Duration::from_secs(2);
const CHUNK: usize = 256 * 1024;

/// Quanto passou pela central e o SHA-256 disso.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Relayed {
    pub bytes: u64,
    pub sha256: String,
}

fn unavailable(error: DockerError) -> AppError {
    AppError::service_unavailable(error.to_string())
}

/// Copia `reader` em `writer` calculando o SHA-256, relata o total de tempos
/// em tempos e fecha a escrita no fim — é o que diz ao agente que o arquivo
/// acabou.
///
/// # Errors
///
/// A leitura ou a escrita caiu.
pub async fn pump<R, W>(
    reader: &mut R,
    writer: &mut W,
    progress: &(dyn Fn(u64) + Send + Sync),
) -> std::io::Result<Relayed>
where
    R: AsyncRead + Unpin + ?Sized,
    W: AsyncWrite + Unpin + ?Sized,
{
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; CHUNK];
    let mut bytes = 0_u64;
    let mut last = Instant::now();
    loop {
        let read = reader.read(&mut buffer).await?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        writer.write_all(&buffer[..read]).await?;
        bytes += read as u64;
        if last.elapsed() >= PROGRESS_EVERY {
            progress(bytes);
            last = Instant::now();
        }
    }
    writer.shutdown().await?;
    progress(bytes);
    Ok(Relayed {
        bytes,
        sha256: hex::encode(hasher.finalize()),
    })
}

/// O relatório do destino confere com o que a central mandou?
///
/// # Errors
///
/// `Validation` com a gravação que falhou ou com a divergência.
pub fn verify(volume: &str, sent: &Relayed, report: &VolumeImportReport) -> AppResult<()> {
    if let Some(error) = &report.error {
        return Err(AppError::validation(format!(
            "O destino não gravou o volume {volume}: {error}"
        )));
    }
    if report.bytes != sent.bytes || !report.sha256.eq_ignore_ascii_case(&sent.sha256) {
        return Err(AppError::validation(format!(
            "O volume {volume} chegou diferente ao destino ({} de {} bytes, SHA-256 divergente)",
            report.bytes, sent.bytes
        )));
    }
    Ok(())
}

/// Copia um volume da origem para o destino e confere o SHA-256.
///
/// Com `cancel`, a cópia para e o destino é avisado do fim: esperar o relatório
/// dele garante que o auxiliar já largou o volume, que então pode sair.
///
/// # Errors
///
/// `503` com a ponte que não abriu; `Validation` com a gravação recusada ou
/// com o conteúdo divergente; `Conflict` com a migração cancelada.
pub async fn copy_volume(
    source: &dyn DockerMaintenance,
    target: &dyn TransferHost,
    transfer: i64,
    copy: &VolumeCopy,
    cancel: &CancellationToken,
    progress: &(dyn Fn(u64) + Send + Sync),
) -> AppResult<Relayed> {
    // A marca da migração: só ela autoriza desfazer (apagar) o volume depois.
    let mut labels = copy.labels.clone();
    labels.insert(TRANSFER_LABEL.to_string(), transfer.to_string());
    let mut archive = source
        .export_volume(&copy.source)
        .await
        .map_err(unavailable)?;
    let mut stream = target
        .open_volume_import(&VolumeImportRequest {
            name: copy.target.clone(),
            labels,
            replace: false,
        })
        .await
        .map_err(unavailable)?;
    let sent = tokio::select! {
        biased;
        () = cancel.cancelled() => None,
        sent = pump(&mut archive.reader, &mut stream, progress) => Some(sent),
    };
    let Some(sent) = sent else {
        drop(archive);
        let _ = stream.shutdown().await;
        let _ = tokio::time::timeout(
            FINISH_GRACE,
            read_tail_json::<VolumeImportReport, _>(&mut stream, "cópia cancelada"),
        )
        .await;
        return Err(interrupted());
    };
    let sent = sent.map_err(|error| {
        AppError::service_unavailable(format!(
            "A cópia do volume {} caiu no meio: {error}",
            copy.source
        ))
    })?;
    let report: VolumeImportReport =
        read_tail_json(&mut stream, "O destino não confirmou a gravação do volume")
            .await
            .map_err(unavailable)?;
    verify(&copy.source, &sent, &report)?;
    Ok(sent)
}

/// Leva uma imagem da origem (`docker save`) ao destino (`docker load`).
///
/// # Errors
///
/// `503` com a ponte que não abriu; `Validation` com o load recusado.
pub async fn copy_image(
    source: &dyn TransferHost,
    target: &dyn ImageHost,
    reference: &str,
    progress: &(dyn Fn(u64) + Send + Sync),
) -> AppResult<Relayed> {
    let mut saved = source
        .open_image_save(&ImageSaveRequest {
            reference: reference.to_string(),
        })
        .await
        .map_err(unavailable)?;
    let mut stream = target
        .open_import(&ImageImportRequest {
            references: vec![reference.to_string()],
        })
        .await
        .map_err(unavailable)?;
    let sent = pump(&mut saved, &mut stream, progress)
        .await
        .map_err(|error| {
            AppError::service_unavailable(format!(
                "O envio da imagem {reference} caiu no meio: {error}"
            ))
        })?;
    let report = read_report(&mut stream).await.map_err(unavailable)?;
    if let Some(error) = report.error {
        return Err(AppError::validation(format!(
            "O destino não carregou a imagem {reference}: {error}"
        )));
    }
    Ok(sent)
}

/// Uma passada do `rsync` de um volume.
pub struct SyncPass<'a> {
    pub transfer: i64,
    /// A imagem do auxiliar na origem (da arquitetura dela).
    pub source_image: &'a str,
    /// A imagem do auxiliar no destino (da arquitetura dele).
    pub target_image: &'a str,
    pub copy: &'a VolumeCopy,
    /// Passada quente (origem no ar): arquivo sumido não é erro.
    pub hot: bool,
}

/// Conta os bytes lidos de uma ponta e relata de tempos em tempos.
struct Counting<'a, S> {
    inner: S,
    bytes: u64,
    last: Instant,
    progress: &'a (dyn Fn(u64) + Send + Sync),
}

impl<S: AsyncRead + Unpin> AsyncRead for Counting<'_, S> {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let polled = std::pin::Pin::new(&mut self.inner).poll_read(cx, buf);
        let read = (buf.filled().len() - before) as u64;
        if read > 0 {
            self.bytes += read;
            if self.last.elapsed() >= PROGRESS_EVERY {
                (self.progress)(self.bytes);
                self.last = Instant::now();
            }
        }
        polled
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Counting<'_, S> {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        std::pin::Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// Liga as duas pontas do `rsync` e copia nos dois sentidos até as duas
/// terminarem. O destino abre primeiro (o servidor espera o cliente). Devolve
/// os bytes que foram da origem ao destino.
///
/// # Errors
///
/// `503` com a ponte que não abriu; `Validation` com o `rsync` que falhou de
/// algum lado (a mensagem dele vem na ponte); `Conflict` com a migração
/// cancelada: largar as pontes encerra os dois auxiliares.
pub async fn sync_volume(
    source: &dyn TransferHost,
    target: &dyn TransferHost,
    pass: &SyncPass<'_>,
    cancel: &CancellationToken,
    progress: &(dyn Fn(u64) + Send + Sync),
) -> AppResult<u64> {
    let request = |name: &str, role: SyncRole| VolumeSyncRequest {
        name: name.to_string(),
        role,
        image: if role == SyncRole::Receiver {
            pass.target_image.to_string()
        } else {
            pass.source_image.to_string()
        },
        transfer: pass.transfer,
        labels: if role == SyncRole::Receiver {
            pass.copy.labels.clone()
        } else {
            std::collections::BTreeMap::new()
        },
        tolerate_vanished: pass.hot,
    };
    // O destino abre primeiro: o servidor espera o cliente.
    let mut receiver = target
        .open_volume_sync(&request(&pass.copy.target, SyncRole::Receiver))
        .await
        .map_err(unavailable)?;
    let mut sender = source
        .open_volume_sync(&request(&pass.copy.source, SyncRole::Sender))
        .await
        .map_err(unavailable)?;
    let mut counted = Counting {
        inner: &mut sender.stream,
        bytes: 0,
        last: Instant::now(),
        progress,
    };
    // As duas pontes são cruas: quando um lado acaba, o fim chega na hora ao
    // outro, que então também acaba.
    let copied = tokio::select! {
        biased;
        () = cancel.cancelled() => return Err(interrupted()),
        copied = tokio::io::copy_bidirectional(&mut counted, &mut receiver.stream) => copied,
    };
    let moved = counted.bytes;
    progress(moved);
    let finish = |tunnel: RawTunnel| async move {
        tokio::time::timeout(FINISH_GRACE, tunnel.finish())
            .await
            .unwrap_or_else(|_| {
                Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "o agente não confirmou o fim do rsync",
                ))
            })
    };
    let (receiver_done, sender_done) = tokio::join!(finish(receiver), finish(sender));
    // A mensagem do rsync (no fim da ponte) explica melhor que a queda da
    // cópia: ela vem primeiro.
    let failure = sender_done
        .err()
        .or_else(|| receiver_done.err())
        .or_else(|| copied.err());
    match failure {
        None => Ok(moved),
        Some(error) => Err(AppError::validation(format!(
            "O rsync do volume {} falhou: {error}",
            pass.copy.source
        ))),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    };

    use super::*;

    #[tokio::test]
    async fn bomba_conta_hasheia_e_fecha_a_escrita() {
        let payload = vec![7_u8; CHUNK * 2 + 10];
        let mut reader = payload.as_slice();
        let (mut ours, mut theirs) = tokio::io::duplex(CHUNK * 4);
        let seen = Arc::new(AtomicU64::new(0));
        let observed = seen.clone();
        let relay = tokio::spawn(async move {
            let mut received = Vec::new();
            theirs.read_to_end(&mut received).await.expect("lido");
            received
        });
        let sent = pump(&mut reader, &mut ours, &move |bytes| {
            observed.store(bytes, Ordering::SeqCst);
        })
        .await
        .expect("copiado");
        let received = relay.await.expect("tarefa");
        assert_eq!(received, payload, "o fim da escrita chegou ao outro lado");
        assert_eq!(sent.bytes, payload.len() as u64);
        assert_eq!(sent.sha256, hex::encode(Sha256::digest(&payload)));
        assert_eq!(seen.load(Ordering::SeqCst), sent.bytes, "andamento final");
    }

    #[test]
    fn relatorio_divergente_e_recusado() {
        let sent = Relayed {
            bytes: 10,
            sha256: "ab".into(),
        };
        let same = VolumeImportReport {
            bytes: 10,
            sha256: "AB".into(),
            error: None,
        };
        assert!(verify("dados", &sent, &same).is_ok());
        let short = VolumeImportReport {
            bytes: 9,
            ..same.clone()
        };
        assert!(verify("dados", &sent, &short).is_err());
        let failed = VolumeImportReport {
            error: Some("sem espaço".into()),
            ..same
        };
        let message = verify("dados", &sent, &failed)
            .expect_err("falhou")
            .to_string();
        assert!(message.contains("sem espaço"), "{message}");
    }
}
