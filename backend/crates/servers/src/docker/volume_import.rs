//! Grava um volume a partir de um tar e exporta imagens: as duas pontas de
//! uma migração entre servidores (ADR 026) que tocam a Engine.
//!
//! Roda **no agente**, dono do socket. O tar chega pela ponte (a central o
//! retransmite do `VolumeExport` da origem) e entra num container auxiliar
//! efêmero com o volume montado — o mesmo arranjo da exportação, ao
//! contrário. Ao fim, o agente escreve pela própria ponte o
//! [`VolumeImportReport`]: os bytes que chegaram e o SHA-256 deles.
//!
//! A gravação nunca mistura dados: um volume que já existe e tem conteúdo é
//! recusado, a não ser que o pedido diga `replace` — e então ele é removido e
//! criado de novo (a Engine recusa se algum container o usa).

use std::sync::{Arc, Mutex};

use bollard::{
    container::{Config, CreateContainerOptions, DownloadFromContainerOptions},
    models::{HostConfig, Mount, MountTypeEnum},
    volume::CreateVolumeOptions,
};
use futures::StreamExt;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use agent_protocol::{
    docker::transfers::{ImageSaveRequest, VolumeImportReport, VolumeImportRequest},
    tunnel::TunnelStream,
};

use super::{
    call, client, engine, helper_call, remove_helper,
    source::LocalEngine,
    volume_export::{ensure_image, EXPORT_IMAGE},
    DockerError,
};

const MOUNT_POINT: &str = "/volume";
/// Teto de uma gravação: o maior volume que se espera, com folga.
const IMPORT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(12 * 60 * 60);

/// Abre a gravação do volume pedido. Escreve-se o tar, fecha-se a escrita e
/// lê-se o relatório.
///
/// # Errors
///
/// `Validation` com o pedido inválido; `Unavailable` sem a Engine.
pub fn import(request: VolumeImportRequest) -> Result<TunnelStream, DockerError> {
    request.validate()?;
    let client = client()?;
    let (agent_side, ours) = tokio::io::duplex(256 * 1024);
    let (reader, mut writer) = tokio::io::split(ours);
    tokio::spawn(async move {
        let report =
            match tokio::time::timeout(IMPORT_TIMEOUT, write(&client, &request, reader)).await {
                Ok(report) => report,
                Err(_) => VolumeImportReport {
                    error: Some("A gravação do volume passou do tempo limite".into()),
                    ..VolumeImportReport::default()
                },
            };
        if let Ok(json) = serde_json::to_vec(&report) {
            let _ = writer.write_all(&json).await;
        }
        let _ = writer.shutdown().await;
    });
    Ok(Box::new(agent_side))
}

/// Prepara o volume, grava o tar e devolve o relatório. Nunca falha: o erro
/// vai no relatório, que é o que a central lê.
async fn write<R>(
    client: &bollard::Docker,
    request: &VolumeImportRequest,
    reader: R,
) -> VolumeImportReport
where
    R: tokio::io::AsyncRead + Send + Unpin + 'static,
{
    let failure = |error: String| VolumeImportReport {
        error: Some(error),
        ..VolumeImportReport::default()
    };
    if let Err(error) = prepare_volume(client, request).await {
        return failure(error);
    }
    if ensure_image(client).await.is_err() {
        return failure(format!(
            "O agente não conseguiu a imagem auxiliar {EXPORT_IMAGE}"
        ));
    }
    let helper = match helper_container(client, &request.name, false).await {
        Ok(id) => id,
        Err(error) => return failure(format!("Container auxiliar não foi criado: {error}")),
    };
    let report = upload(client, &helper, reader).await;
    remove_helper(&helper).await;
    report
}

/// O volume pronto para receber o tar: criado, ou vazio, ou recriado com
/// `replace`.
async fn prepare_volume(
    client: &bollard::Docker,
    request: &VolumeImportRequest,
) -> Result<(), String> {
    let exists = match engine::inspect_volume(&LocalEngine, &request.name).await {
        Ok(_) => true,
        Err(DockerError::NotFound) => false,
        Err(error) => return Err(error.to_string()),
    };
    if exists {
        if !request.replace {
            if has_data(client, &request.name).await? {
                return Err(format!(
                    "O volume {} já existe neste servidor e tem dados",
                    request.name
                ));
            }
            return Ok(());
        }
        engine::remove_volume(&LocalEngine, &request.name, false)
            .await
            .map_err(|error| match error {
                DockerError::Conflict => format!(
                    "O volume {} está em uso por um container deste servidor",
                    request.name
                ),
                other => other.to_string(),
            })?;
    }
    helper_call(
        client.create_volume(CreateVolumeOptions {
            name: request.name.clone(),
            driver: "local".to_string(),
            labels: request
                .labels
                .iter()
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect(),
            ..Default::default()
        }),
    )
    .await
    .map(|_| ())
    .map_err(|error| format!("O volume {} não foi criado: {error}", request.name))
}

/// O volume tem algo além da própria raiz? Lê só o começo do tar dele: o
/// primeiro cabeçalho é o diretório `volume/` (tamanho zero); se o bloco
/// seguinte não é o fim do arquivo (zeros), há conteúdo.
pub(crate) async fn has_data(client: &bollard::Docker, name: &str) -> Result<bool, String> {
    ensure_image(client)
        .await
        .map_err(|_| format!("O agente não conseguiu a imagem auxiliar {EXPORT_IMAGE}"))?;
    let helper = helper_container(client, name, true)
        .await
        .map_err(|error| format!("Container auxiliar não foi criado: {error}"))?;
    let stream = client
        .download_from_container(
            &helper,
            Some(DownloadFromContainerOptions {
                path: MOUNT_POINT.to_string(),
            }),
        )
        .map(|chunk| chunk.map_err(|_| std::io::Error::other("falha ao ler o volume")));
    let mut reader = tokio_util::io::StreamReader::new(stream);
    let mut head = vec![0_u8; 1024];
    let mut read = 0;
    while read < head.len() {
        match reader.read(&mut head[read..]).await {
            Ok(0) => break,
            Ok(n) => read += n,
            Err(error) => {
                remove_helper(&helper).await;
                return Err(error.to_string());
            }
        }
    }
    drop(reader);
    remove_helper(&helper).await;
    Ok(tar_has_second_entry(&head[..read]))
}

/// O segundo bloco de 512 bytes de um tar é um cabeçalho (não é zero)?
#[must_use]
pub fn tar_has_second_entry(head: &[u8]) -> bool {
    head.len() >= 1024 && head[512..1024].iter().any(|byte| *byte != 0)
}

async fn helper_container(
    client: &bollard::Docker,
    volume: &str,
    read_only: bool,
) -> Result<String, DockerError> {
    let created = helper_call(client.create_container(
        Some(CreateContainerOptions {
            name: format!("netmonitor-volume-import-{}", uuid::Uuid::new_v4()),
            platform: None,
        }),
        Config {
            image: Some(EXPORT_IMAGE.to_string()),
            cmd: Some(vec!["true".to_string()]),
            host_config: Some(HostConfig {
                mounts: Some(vec![Mount {
                    target: Some(MOUNT_POINT.to_string()),
                    source: Some(volume.to_string()),
                    typ: Some(MountTypeEnum::VOLUME),
                    read_only: Some(read_only),
                    ..Default::default()
                }]),
                ..Default::default()
            }),
            ..Default::default()
        },
    ))
    .await?;
    if created.id.is_empty() {
        return Err(DockerError::Engine);
    }
    Ok(created.id)
}

/// O tar da ponte vai ao `PUT /containers/{id}/archive` na raiz do
/// container: o `volume/` do tar cai no ponto de montagem. A Engine preserva
/// dono e permissões do tar (o banco continua dono dos arquivos dele).
async fn upload<R>(client: &bollard::Docker, helper: &str, reader: R) -> VolumeImportReport
where
    R: tokio::io::AsyncRead + Send + Unpin + 'static,
{
    let digest = Arc::new(Mutex::new((Sha256::new(), 0_u64)));
    let read_error = Arc::new(Mutex::new(None::<String>));
    let body = {
        let digest = digest.clone();
        let read_error = read_error.clone();
        tokio_util::io::ReaderStream::with_capacity(reader, 64 * 1024).filter_map(move |chunk| {
            let digest = digest.clone();
            let read_error = read_error.clone();
            async move {
                match chunk {
                    Ok(bytes) => {
                        if let Ok(mut state) = digest.lock() {
                            state.0.update(&bytes);
                            state.1 += bytes.len() as u64;
                        }
                        Some(bytes)
                    }
                    Err(error) => {
                        if let Ok(mut slot) = read_error.lock() {
                            *slot = Some(format!("A transferência do volume caiu: {error}"));
                        }
                        None
                    }
                }
            }
        })
    };
    let uploaded = client
        .upload_to_container_streaming(
            helper,
            Some(bollard::container::UploadToContainerOptions {
                path: "/".to_string(),
                ..Default::default()
            }),
            body,
        )
        .await;
    let (hasher, bytes) = digest
        .lock()
        .map(|state| (state.0.clone(), state.1))
        .unwrap_or_else(|poisoned| {
            let state = poisoned.into_inner();
            (state.0.clone(), state.1)
        });
    let mut error = read_error.lock().ok().and_then(|mut slot| slot.take());
    if error.is_none() {
        if let Err(failure) = uploaded {
            error = Some(format!("A Engine recusou o conteúdo do volume: {failure}"));
        }
    }
    VolumeImportReport {
        bytes,
        sha256: hex::encode(hasher.finalize()),
        error,
    }
}

/// O `docker save` de uma imagem deste host, só de ida.
///
/// # Errors
///
/// `Validation` com a referência inválida; `NotFound` sem a imagem.
pub async fn save_image(request: &ImageSaveRequest) -> Result<TunnelStream, DockerError> {
    request.validate()?;
    let client = client()?;
    call(client.inspect_image(&request.reference)).await?;
    let stream = client
        .export_image(&request.reference)
        .map(|chunk| chunk.map_err(|_| std::io::Error::other("falha ao exportar a imagem")));
    let reader = tokio_util::io::StreamReader::new(stream);
    Ok(Box::new(tokio::io::join(reader, tokio::io::sink())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_so_com_a_raiz_e_vazio() {
        let mut head = vec![0_u8; 1024];
        head[0] = b'v';
        assert!(!tar_has_second_entry(&head), "só o diretório volume/");
        head[512] = b'v';
        assert!(tar_has_second_entry(&head), "um arquivo depois da raiz");
        assert!(
            !tar_has_second_entry(&head[..600]),
            "tar curto não tem segundo"
        );
    }

    /// Um volume de verdade vai e volta pela Engine local: o que a origem
    /// exporta, o destino grava, com o SHA-256 batendo e o dono dos arquivos
    /// preservado. Precisa de Docker: `cargo test -p netmonitor-servers
    /// volume_ida_e_volta -- --ignored`.
    #[tokio::test]
    #[ignore = "precisa da Docker Engine local"]
    async fn volume_ida_e_volta_pela_engine() {
        use bollard::container::{
            Config, CreateContainerOptions, StartContainerOptions, WaitContainerOptions,
        };

        let client = client().expect("Docker");
        ensure_image(&client).await.expect("alpine");
        let suffix = uuid::Uuid::new_v4().simple().to_string();
        let source = format!("nm-teste-origem-{suffix}");
        let target = format!("nm-teste-destino-{suffix}");
        call(client.create_volume(CreateVolumeOptions {
            name: source.clone(),
            ..Default::default()
        }))
        .await
        .expect("volume de origem");
        let writer = call(client.create_container(
            Some(CreateContainerOptions {
                name: format!("nm-teste-escreve-{suffix}"),
                platform: None,
            }),
            Config {
                image: Some(EXPORT_IMAGE.to_string()),
                cmd: Some(vec![
                    "sh".into(),
                    "-c".into(),
                    "echo oi > /volume/a.txt && mkdir -p /volume/d && echo x > /volume/d/b                      && chown 999:999 /volume/a.txt"
                        .into(),
                ]),
                host_config: Some(HostConfig {
                    mounts: Some(vec![Mount {
                        target: Some(MOUNT_POINT.into()),
                        source: Some(source.clone()),
                        typ: Some(MountTypeEnum::VOLUME),
                        ..Default::default()
                    }]),
                    ..Default::default()
                }),
                ..Default::default()
            },
        ))
        .await
        .expect("container que escreve");
        client
            .start_container(&writer.id, None::<StartContainerOptions<String>>)
            .await
            .expect("start");
        let _ = client
            .wait_container(&writer.id, None::<WaitContainerOptions<String>>)
            .collect::<Vec<_>>()
            .await;
        remove_helper(&writer.id).await;

        let mut exported = super::super::volume_export::export(&source)
            .await
            .expect("exportado");
        let mut stream = import(VolumeImportRequest {
            name: target.clone(),
            labels: std::collections::BTreeMap::from([(
                "com.docker.compose.project".to_string(),
                "teste".to_string(),
            )]),
            replace: false,
        })
        .expect("importação aberta");
        let mut tar = Vec::new();
        exported.read_to_end(&mut tar).await.expect("tar");
        stream.write_all(&tar).await.expect("enviado");
        stream.shutdown().await.expect("fim");
        let report: VolumeImportReport =
            crate::docker::read_tail_json(&mut stream, "sem relatório")
                .await
                .expect("relatório");
        assert_eq!(report.error, None);
        assert_eq!(report.bytes, tar.len() as u64);
        assert_eq!(report.sha256, hex::encode(Sha256::digest(&tar)));
        assert!(has_data(&client, &target).await.expect("lido"));

        // O destino tem o mesmo conteúdo: o tar dele é o mesmo, byte a byte
        // nos nomes, dono e conteúdo.
        let mut again = super::super::volume_export::export(&target)
            .await
            .expect("exportado de novo");
        let mut copy = Vec::new();
        again.read_to_end(&mut copy).await.expect("tar do destino");
        let names = |raw: &[u8]| {
            let mut names = Vec::new();
            let mut offset = 0;
            while offset + 512 <= raw.len() && raw[offset..offset + 512].iter().any(|b| *b != 0) {
                let header = &raw[offset..offset + 512];
                let name = String::from_utf8_lossy(&header[..100])
                    .trim_end_matches(' ')
                    .to_string();
                let uid = String::from_utf8_lossy(&header[108..115]).to_string();
                let size = usize::from_str_radix(
                    String::from_utf8_lossy(&header[124..135]).trim_matches([' ', ' ']),
                    8,
                )
                .unwrap_or(0);
                names.push(format!("{name}:{uid}"));
                offset += 512 + size.div_ceil(512) * 512;
            }
            names.sort();
            names
        };
        assert_eq!(names(&copy), names(&tar));
        assert!(
            names(&tar)
                .iter()
                .any(|entry| entry.starts_with("volume/a.txt:0001747")),
            "{:?}",
            names(&tar)
        );

        // Um volume com dados nunca é misturado.
        let mut refused = import(VolumeImportRequest {
            name: target.clone(),
            labels: std::collections::BTreeMap::new(),
            replace: false,
        })
        .expect("aberta");
        refused.write_all(&tar).await.ok();
        refused.shutdown().await.ok();
        let report: VolumeImportReport =
            crate::docker::read_tail_json(&mut refused, "sem relatório")
                .await
                .expect("relatório");
        assert!(
            report
                .error
                .as_deref()
                .unwrap_or_default()
                .contains("tem dados"),
            "{report:?}"
        );

        // Os auxiliares da exportação saem em segundo plano ao soltar o leitor:
        // espera eles soltarem os volumes antes de removê-los.
        drop(exported);
        drop(again);
        for volume in [&source, &target] {
            for _ in 0..20 {
                if call(client.remove_volume(volume, None)).await.is_ok() {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            }
        }
    }
}
