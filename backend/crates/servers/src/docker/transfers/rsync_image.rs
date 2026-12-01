//! A imagem auxiliar do `rsync` (`netmonitor-rsync`), entregue pela central
//! a cada host que vai sincronizar um volume (ADR 026).
//!
//! A imagem da central traz, para cada arquitetura, o sistema de arquivos de
//! um Alpine com `rsync` (`RSYNC_ROOTFS_DIR/<arquitetura>.tar`, montados no
//! Dockerfile com `apk --root --arch`, sem executar binário de outra
//! arquitetura). Aqui ele vira um arquivo que o `docker load` lê —
//! `manifest.json`, a configuração e uma camada —, e vai ao host pelo mesmo
//! `ImageImport` das imagens: o host não precisa de internet. A tag é o
//! começo do SHA-256 da camada: se a central trouxer um `rsync` novo, a tag
//! muda e o host recebe a imagem nova.
//!
//! Cada host recebe a imagem da arquitetura dele (`Info.Architecture`); a
//! origem e o destino podem ser de arquiteturas diferentes. Sem o tar da
//! arquitetura de um host, a conferência bloqueia o `rsync` nele.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

use netmonitor_core::shared::errors::{AppError, AppResult};

use crate::docker::{
    builds::{read_report, ImageImportRequest},
    hosts::DockerHost,
};

/// Onde a imagem da central guarda os sistemas de arquivos do auxiliar, um
/// `<arquitetura>.tar` por arquitetura.
const DEFAULT_ROOTFS_DIR: &str = "/app/rsync";
const REPOSITORY: &str = "netmonitor-rsync";

/// O arquivo pronto para o `docker load`, com a referência que ele carrega.
#[derive(Debug)]
pub struct RsyncImage {
    pub reference: String,
    pub archive: Vec<u8>,
}

/// A plataforma como o manifesto de imagem escreve, a partir do nome que a
/// Engine informa (`uname -m`): `x86_64` → `amd64`, `armv7l` → `arm` v7.
fn oci_platform(arch: &str) -> (&str, Option<&str>) {
    match arch {
        "x86_64" => ("amd64", None),
        "aarch64" => ("arm64", None),
        "armv7l" => ("arm", Some("v7")),
        "armv6l" => ("arm", Some("v6")),
        other => (other, None),
    }
}

fn append(builder: &mut tar::Builder<Vec<u8>>, path: &str, data: &[u8]) -> std::io::Result<()> {
    let mut header = tar::Header::new_gnu();
    header.set_size(data.len() as u64);
    header.set_mode(0o644);
    header.set_mtime(0);
    header.set_cksum();
    builder.append_data(&mut header, path, data)
}

/// Monta o arquivo do `docker load` a partir do tar do sistema de arquivos.
/// Puro: a mesma camada sempre dá a mesma tag.
///
/// # Errors
///
/// Tar vazio.
pub fn build(rootfs: &[u8], arch: &str) -> AppResult<RsyncImage> {
    if rootfs.len() < 1024 {
        return Err(AppError::validation(
            "O sistema de arquivos do auxiliar do rsync está vazio",
        ));
    }
    let layer = hex::encode(Sha256::digest(rootfs));
    let reference = format!("{REPOSITORY}:{}", &layer[..12]);
    let (architecture, variant) = oci_platform(arch);
    let mut config = json!({
        "architecture": architecture,
        "os": "linux",
        "config": {
            "Env": ["PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"],
            "Cmd": ["rsync", "--version"],
            "Labels": { "com.netmonitor.helper": "rsync" }
        },
        "rootfs": { "type": "layers", "diff_ids": [format!("sha256:{layer}")] },
        "history": [{ "created_by": "NetMonitor: auxiliar do rsync (ADR 026)" }]
    });
    if let Some(variant) = variant {
        config["variant"] = json!(variant);
    }
    let config = serde_json::to_vec(&config)
        .map_err(|error| AppError::Internal(anyhow::anyhow!("configuração da imagem: {error}")))?;
    let config_name = format!("{}.json", hex::encode(Sha256::digest(&config)));
    let layer_name = format!("{layer}/layer.tar");
    let manifest = serde_json::to_vec(&json!([{
        "Config": config_name,
        "RepoTags": [reference],
        "Layers": [layer_name],
    }]))
    .map_err(|error| AppError::Internal(anyhow::anyhow!("manifest da imagem: {error}")))?;
    let mut builder = tar::Builder::new(Vec::with_capacity(rootfs.len() + 8192));
    let written = append(&mut builder, "manifest.json", &manifest)
        .and_then(|()| append(&mut builder, &config_name, &config))
        .and_then(|()| append(&mut builder, &layer_name, rootfs))
        .and_then(|()| builder.into_inner());
    let archive = written
        .map_err(|error| AppError::Internal(anyhow::anyhow!("arquivo da imagem: {error}")))?;
    Ok(RsyncImage { reference, archive })
}

static CACHE: Mutex<Option<HashMap<String, Arc<RsyncImage>>>> = Mutex::new(None);

fn rootfs_dir() -> String {
    std::env::var("RSYNC_ROOTFS_DIR")
        .ok()
        .filter(|path| !path.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_ROOTFS_DIR.to_string())
}

/// Arquitetura como nome de arquivo seguro (`x86_64`, `aarch64`).
fn valid_architecture(arch: &str) -> bool {
    !arch.is_empty()
        && arch.len() <= 32
        && arch
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// A imagem para a arquitetura `arch` (`Info.Architecture` do host), montada
/// uma vez por processo.
///
/// # Errors
///
/// `Validation` quando a central não tem o sistema de arquivos do auxiliar
/// para essa arquitetura (fora do container oficial, sem
/// `RSYNC_ROOTFS_DIR`, ou uma arquitetura que a imagem não traz).
pub fn available(arch: &str) -> AppResult<Arc<RsyncImage>> {
    if !valid_architecture(arch) {
        return Err(AppError::validation(format!(
            "Arquitetura do servidor desconhecida ({arch:?}) para o rsync"
        )));
    }
    let mut cache = CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let cache = cache.get_or_insert_with(HashMap::new);
    // A chave é o arquivo, não só a arquitetura: outra pasta é outra imagem.
    let path = format!("{}/{arch}.tar", rootfs_dir().trim_end_matches('/'));
    if let Some(image) = cache.get(&path) {
        return Ok(image.clone());
    }
    let rootfs = std::fs::read(&path).map_err(|_| {
        AppError::validation(format!(
            "A central não tem a imagem do rsync para {arch} ({path}): use a imagem oficial do \
             NetMonitor ou aponte RSYNC_ROOTFS_DIR para a pasta dos tars"
        ))
    })?;
    let image = Arc::new(build(&rootfs, arch)?);
    cache.insert(path, image.clone());
    Ok(image)
}

/// A arquitetura que a Engine do host informa.
///
/// # Errors
///
/// `503` sem resposta da Engine.
pub async fn architecture_of(host: &DockerHost) -> AppResult<String> {
    let status = host
        .engine
        .status_raw()
        .await
        .map_err(|error| AppError::service_unavailable(error.to_string()))?;
    status
        .info
        .get("Architecture")
        .and_then(serde_json::Value::as_str)
        .map(ToString::to_string)
        .ok_or_else(|| {
            AppError::service_unavailable("A Engine do servidor não informou a arquitetura")
        })
}

/// Garante a imagem no host: se ele já a tem, nada; senão, a central a
/// entrega pelo `ImageImport`. Devolve se precisou entregar.
///
/// # Errors
///
/// `503` com a ponte que não abriu; `Validation` com o load recusado.
pub async fn ensure_on(host: &DockerHost, image: &RsyncImage) -> AppResult<bool> {
    if host
        .engine
        .inspect_image_raw(&image.reference)
        .await
        .is_ok()
    {
        return Ok(false);
    }
    let unavailable =
        |error: crate::docker::DockerError| AppError::service_unavailable(error.to_string());
    let mut stream = host
        .images
        .open_import(&ImageImportRequest {
            references: vec![image.reference.clone()],
        })
        .await
        .map_err(unavailable)?;
    stream
        .write_all(&image.archive)
        .await
        .map_err(|error| AppError::service_unavailable(format!("envio do rsync caiu: {error}")))?;
    stream
        .shutdown()
        .await
        .map_err(|error| AppError::service_unavailable(format!("envio do rsync caiu: {error}")))?;
    let report = read_report(&mut stream).await.map_err(unavailable)?;
    if let Some(error) = report.error {
        return Err(AppError::validation(format!(
            "O servidor não carregou a imagem do rsync: {error}"
        )));
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rootfs() -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        append(&mut builder, "bin/rsync", &[7_u8; 4096]).unwrap();
        builder.into_inner().unwrap()
    }

    #[test]
    fn arquivo_tem_manifesto_config_e_camada() {
        let image = build(&rootfs(), "x86_64").expect("montada");
        assert!(image.reference.starts_with("netmonitor-rsync:"));
        assert_eq!(image.reference.len(), "netmonitor-rsync:".len() + 12);
        let mut archive = tar::Archive::new(image.archive.as_slice());
        let mut names = Vec::new();
        let mut manifest = Vec::new();
        for entry in archive.entries().unwrap() {
            let mut entry = entry.unwrap();
            let name = entry.path().unwrap().display().to_string();
            if name == "manifest.json" {
                std::io::Read::read_to_end(&mut entry, &mut manifest).unwrap();
            }
            names.push(name);
        }
        assert_eq!(names.len(), 3, "{names:?}");
        let manifest: serde_json::Value = serde_json::from_slice(&manifest).unwrap();
        assert_eq!(manifest[0]["RepoTags"][0], image.reference);
        assert!(names.contains(&manifest[0]["Config"].as_str().unwrap().to_string()));
        assert!(names.contains(&manifest[0]["Layers"][0].as_str().unwrap().to_string()));
    }

    #[test]
    fn plataforma_do_manifesto_vem_do_nome_da_engine() {
        assert_eq!(oci_platform("x86_64"), ("amd64", None));
        assert_eq!(oci_platform("aarch64"), ("arm64", None));
        assert_eq!(oci_platform("armv7l"), ("arm", Some("v7")));
        assert_eq!(oci_platform("armv6l"), ("arm", Some("v6")));
        assert_eq!(oci_platform("riscv64"), ("riscv64", None));
        let config = |arch: &str| {
            let image = build(&rootfs(), arch).unwrap();
            let mut archive = tar::Archive::new(image.archive.as_slice());
            archive
                .entries()
                .unwrap()
                .map(Result::unwrap)
                .find_map(|mut entry| {
                    let path = entry.path().unwrap().to_string_lossy().to_string();
                    (path.ends_with(".json") && path != "manifest.json").then(|| {
                        let mut text = String::new();
                        std::io::Read::read_to_string(&mut entry, &mut text).unwrap();
                        serde_json::from_str::<serde_json::Value>(&text).unwrap()
                    })
                })
                .unwrap()
        };
        let arm = config("armv7l");
        assert_eq!(
            (arm["architecture"].as_str(), arm["variant"].as_str()),
            (Some("arm"), Some("v7"))
        );
        assert!(config("aarch64").get("variant").is_none());
    }

    #[test]
    #[serial_test::serial]
    fn outra_pasta_e_outra_imagem_mesmo_com_cache() {
        let previous = std::env::var("RSYNC_ROOTFS_DIR").ok();
        let dir = |mark: u8| {
            let dir = std::env::temp_dir().join(format!(
                "nm-teste-rsync-cache-{}",
                uuid::Uuid::new_v4().simple()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let mut tar = rootfs();
            tar[0] = mark;
            std::fs::write(dir.join("x86_64.tar"), tar).unwrap();
            dir
        };
        let (a, b) = (dir(b'a'), dir(b'b'));
        std::env::set_var("RSYNC_ROOTFS_DIR", &a);
        let first = available("x86_64").unwrap();
        std::env::set_var("RSYNC_ROOTFS_DIR", &b);
        let second = available("x86_64").unwrap();
        match previous {
            Some(value) => std::env::set_var("RSYNC_ROOTFS_DIR", value),
            None => std::env::remove_var("RSYNC_ROOTFS_DIR"),
        }
        let _ = std::fs::remove_dir_all(&a);
        let _ = std::fs::remove_dir_all(&b);
        assert_ne!(
            first.reference, second.reference,
            "o cache não serve a imagem da outra pasta"
        );
    }

    #[test]
    fn arquitetura_vira_nome_de_arquivo_seguro() {
        assert!(valid_architecture("x86_64"));
        assert!(valid_architecture("aarch64"));
        assert!(!valid_architecture("../etc"));
        assert!(!valid_architecture(""));
        assert!(available("../../etc/passwd").is_err());
    }

    #[test]
    fn mesma_camada_mesma_tag_e_vazio_e_recusado() {
        let a = build(&rootfs(), "aarch64").unwrap();
        let b = build(&rootfs(), "aarch64").unwrap();
        assert_eq!(a.reference, b.reference);
        assert_eq!(a.archive, b.archive, "determinístico");
        assert!(build(&[], "x86_64").is_err());
    }
}
