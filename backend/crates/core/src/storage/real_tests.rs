//! Provas dos adapters remotos contra servidores de verdade.
//!
//! Ficam fora da suíte normal: precisam de servidores descartáveis. Com um
//! MinIO, um `atmoz/sftp` e um Azurite locais:
//!
//! ```text
//! docker run -d --name nm-minio -p 127.0.0.1:15521:9000 \
//!   -e MINIO_ROOT_USER=nmtest -e MINIO_ROOT_PASSWORD=nmtest-secret-1 \
//!   quay.io/minio/minio server /data
//! docker run -d --name nm-sftp -p 127.0.0.1:15522:22 \
//!   --tmpfs /home/nmuser/cheio:size=20m,mode=1777 \
//!   atmoz/sftp:alpine nmuser:nmpass:1001:100:dados
//! docker run -d --name nm-azurite -p 127.0.0.1:15523:10000 \
//!   mcr.microsoft.com/azure-storage/azurite azurite-blob --blobHost 0.0.0.0
//! ```
//!
//! crie o bucket e o container `nm-bkst` e rode com
//! `NM_TEST_S3_PORT=15521 NM_TEST_SFTP_PORT=15522 NM_TEST_AZURE_PORT=15523
//! cargo test -p netmonitor-core --lib storage::real_tests -- --ignored`.

use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicU64, AtomicUsize, Ordering},
    Arc,
};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use super::{
    cloud::CloudExplorer,
    config::{AzureConfig, S3Config, SftpConfig, StorageConfig},
    sftp::SftpExplorer,
    ListOptions, StorageError, StorageExplorer, StorageProvider,
};

fn port(variable: &str) -> u16 {
    std::env::var(variable)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or_else(|| panic!("defina {variable} com a porta do servidor de teste"))
}

fn s3_config(port: u16) -> S3Config {
    S3Config {
        bucket: "nm-bkst".into(),
        endpoint: Some(format!("http://127.0.0.1:{port}")),
        access_key_id: "nmtest".into(),
        secret_access_key: Some("nmtest-secret-1".into()),
        prefix: Some(format!("/teste {}/", uuid::Uuid::new_v4().simple())),
        ..S3Config::default()
    }
}

fn s3(config: S3Config) -> CloudExplorer {
    CloudExplorer::new(&StorageConfig::S3(config), Some(StorageProvider::Minio)).expect("s3")
}

fn sftp_config(port: u16, folder: &str) -> SftpConfig {
    SftpConfig {
        host: "127.0.0.1".into(),
        port: Some(port),
        username: "nmuser".into(),
        password: Some("nmpass".into()),
        base_path: Some(format!("{folder}/{}", uuid::Uuid::new_v4().simple())),
        ..SftpConfig::default()
    }
}

/// Um arquivo local de `size` bytes que não se repetem por bloco.
fn source(dir: &Path, size: usize) -> (PathBuf, Vec<u8>) {
    let body: Vec<u8> = (0..size)
        .map(|index| (index.wrapping_mul(31) ^ (index >> 12)) as u8)
        .collect();
    let path = dir.join(format!("origem-{size}"));
    std::fs::write(&path, &body).expect("origem");
    (path, body)
}

async fn read_all(explorer: &dyn StorageExplorer, key: &str) -> Vec<u8> {
    let mut body = Vec::new();
    explorer
        .read_object(key)
        .await
        .expect("abre")
        .read_to_end(&mut body)
        .await
        .expect("lê");
    body
}

async fn list_all(explorer: &dyn StorageExplorer, path: &str, limit: usize) -> Vec<String> {
    let mut keys = Vec::new();
    let mut cursor = None;
    for _ in 0..50 {
        let page = explorer
            .list_objects(
                path,
                &ListOptions {
                    cursor: cursor.take(),
                    limit: Some(limit),
                    prefix: None,
                },
            )
            .await
            .expect("lista");
        assert!(page.objects.len() <= limit);
        keys.extend(page.objects.into_iter().map(|object| object.key));
        match page.next_cursor {
            Some(next) => cursor = Some(next),
            None => return keys,
        }
    }
    panic!("a paginação não termina ({} chaves)", keys.len());
}

/// Envio, leitura, listagem e remoção, com nome cheio de armadilhas.
async fn full_cycle(explorer: &dyn StorageExplorer) {
    let dir = tempfile::tempdir().expect("temporário");
    let (path, body) = source(dir.path(), 12 * 1024 * 1024 + 7);
    let key = "pasta com ç/cópia 100% + á#1?.sql.gz";

    // Duas vezes: regravar a mesma chave troca o conteúdo, não falha.
    explorer.put_file(key, &path).await.expect("envia");
    explorer.put_file(key, &path).await.expect("regrava");
    assert_eq!(
        explorer.object_metadata(key).await.expect("stat").size,
        body.len() as i64
    );
    assert!(read_all(explorer, key).await == body, "conteúdo difere");

    // Nada além do arquivo: nenhum temporário ficou para trás.
    assert_eq!(list_all(explorer, "pasta com ç", 100).await, vec![key]);
    assert_eq!(list_all(explorer, "", 100).await, vec!["pasta com ç"]);

    explorer.delete_object(key, false).await.expect("apaga");
    assert!(matches!(
        explorer.object_metadata(key).await,
        Err(StorageError::NotFound(_))
    ));
    assert!(matches!(
        explorer.read_object(key).await,
        Err(StorageError::NotFound(_))
    ));

    let (small, _) = source(dir.path(), 10);
    for name in ["arvore/a", "arvore/b/c", "arvore-irma/d"] {
        explorer.put_file(name, &small).await.expect("envia");
    }
    explorer
        .delete_object("arvore", true)
        .await
        .expect("apaga a pasta");
    assert!(list_all(explorer, "arvore", 100).await.is_empty());
    assert_eq!(
        list_all(explorer, "arvore-irma", 100).await,
        vec!["arvore-irma/d"],
        "apagou a pasta vizinha de nome parecido"
    );
    explorer
        .delete_object("arvore-irma", true)
        .await
        .expect("limpa");
}

/// Pastas e arquivos misturados: cada item sai uma vez, em ordem.
async fn pagination(explorer: &dyn StorageExplorer, folders: usize, files: usize) {
    use futures::StreamExt;

    let dir = tempfile::tempdir().expect("temporário");
    let (path, _) = source(dir.path(), 3);
    let mut expected: Vec<String> = (0..files).map(|n| format!("lista/a{n:05}")).collect();
    let keys: Vec<String> = expected
        .iter()
        .cloned()
        .chain((0..folders).map(|n| format!("lista/z{n:05}/x")))
        .collect();
    expected.extend((0..folders).map(|n| format!("lista/z{n:05}")));

    futures::stream::iter(keys)
        .for_each_concurrent(16, |key| {
            let path = path.clone();
            async move { explorer.put_file(&key, &path).await.expect("envia") }
        })
        .await;

    for limit in [100, 1000] {
        assert_eq!(list_all(explorer, "lista", limit).await, expected);
    }
    explorer
        .delete_object("lista", true)
        .await
        .expect("limpa a listagem");
}

/// Ponte TCP que derruba as `cuts` primeiras conexões que passarem de
/// `bytes` enviados ao servidor.
async fn cutting_proxy(target: u16, bytes: u64, cuts: usize) -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("ponte");
    let port = listener.local_addr().expect("endereço").port();
    let left = Arc::new(AtomicUsize::new(cuts));
    let sent = Arc::new(AtomicU64::new(0));
    tokio::spawn(async move {
        while let Ok((client, _)) = listener.accept().await {
            let (left, sent) = (Arc::clone(&left), Arc::clone(&sent));
            tokio::spawn(async move {
                let Ok(server) = TcpStream::connect(("127.0.0.1", target)).await else {
                    return;
                };
                let (mut from_client, mut to_client) = client.into_split();
                let (mut from_server, mut to_server) = server.into_split();
                let up = async {
                    let mut buffer = vec![0_u8; 16 * 1024];
                    while let Ok(read) = from_client.read(&mut buffer).await {
                        if read == 0 {
                            break;
                        }
                        let total = sent.fetch_add(read as u64, Ordering::SeqCst) + read as u64;
                        if total > bytes
                            && left
                                .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                                    n.checked_sub(1)
                                })
                                .is_ok()
                        {
                            break;
                        }
                        if to_server.write_all(&buffer[..read]).await.is_err() {
                            break;
                        }
                    }
                };
                tokio::select! {
                    () = up => {}
                    _ = tokio::io::copy(&mut from_server, &mut to_client) => {}
                }
            });
        }
    });
    port
}

#[tokio::test]
#[ignore = "precisa de um MinIO em NM_TEST_S3_PORT"]
async fn s3_envia_le_lista_e_apaga() {
    full_cycle(&s3(s3_config(port("NM_TEST_S3_PORT")))).await;
}

#[tokio::test]
#[ignore = "precisa de um MinIO em NM_TEST_S3_PORT"]
async fn s3_pagina_sem_repetir_nem_esconder() {
    pagination(&s3(s3_config(port("NM_TEST_S3_PORT"))), 150, 1100).await;
}

#[tokio::test]
#[ignore = "precisa de um MinIO em NM_TEST_S3_PORT"]
async fn s3_queda_no_meio_do_envio_e_refeita() {
    let target = port("NM_TEST_S3_PORT");
    let config = s3_config(target);
    let proxied = S3Config {
        endpoint: Some(format!(
            "http://127.0.0.1:{}",
            cutting_proxy(target, 8 * 1024 * 1024, 1).await
        )),
        ..config.clone()
    };
    let dir = tempfile::tempdir().expect("temporário");
    let (path, body) = source(dir.path(), 20 * 1024 * 1024);

    s3(proxied)
        .put_file("grande.gz", &path)
        .await
        .expect("a parte interrompida é reenviada");
    assert!(read_all(&s3(config.clone()), "grande.gz").await == body);
    s3(config)
        .delete_object("grande.gz", false)
        .await
        .expect("limpa");
}

#[tokio::test]
#[ignore = "precisa de um MinIO em NM_TEST_S3_PORT"]
async fn s3_diz_o_que_esta_errado() {
    let good = s3_config(port("NM_TEST_S3_PORT"));
    let failure = |config: S3Config| async move {
        s3(config)
            .test_connection()
            .await
            .expect_err("devia falhar")
            .message()
    };

    let bucket = failure(S3Config {
        bucket: "nm-nao-existe".into(),
        ..good.clone()
    })
    .await;
    assert!(bucket.contains("não existe"), "{bucket}");

    let secret = failure(S3Config {
        secret_access_key: Some("errada".into()),
        ..good.clone()
    })
    .await;
    assert!(secret.contains("Secret Access Key"), "{secret}");

    let key = failure(S3Config {
        access_key_id: "outra".into(),
        ..good
    })
    .await;
    assert!(key.contains("Access Key ID"), "{key}");
}

/// O emulador do Azure não aceita `start_after`: a listagem anda pelo cursor
/// do próprio adapter.
#[tokio::test]
#[ignore = "precisa de um Azurite em NM_TEST_AZURE_PORT"]
async fn azure_envia_lista_e_apaga() {
    let explorer = CloudExplorer::new(
        &StorageConfig::AzureBlob(AzureConfig {
            connection_string: Some(format!(
                "DefaultEndpointsProtocol=http;AccountName=devstoreaccount1;AccountKey=\
                 Eby8vdM02xNOcqFlqUwJPLlmEtlCDXJ1OUzFT50uSRZ6IFsuFq2UVErCz4I6tq/K1SZFPTOtr/KBHBeksoGMGw==;\
                 BlobEndpoint=http://127.0.0.1:{}/devstoreaccount1;",
                port("NM_TEST_AZURE_PORT")
            )),
            container: "nm-bkst".into(),
            prefix: Some(uuid::Uuid::new_v4().simple().to_string()),
        }),
        Some(StorageProvider::AzureBlob),
    )
    .expect("azure");
    full_cycle(&explorer).await;
    pagination(&explorer, 150, 120).await;
}

#[tokio::test]
#[ignore = "precisa de um SFTP em NM_TEST_SFTP_PORT"]
async fn sftp_envia_le_lista_e_apaga() {
    let explorer = SftpExplorer::new(&sftp_config(port("NM_TEST_SFTP_PORT"), "dados"));
    explorer
        .test_connection()
        .await
        .expect("a pasta nasce no teste");
    full_cycle(&explorer).await;
}

#[tokio::test]
#[ignore = "precisa de um SFTP em NM_TEST_SFTP_PORT"]
async fn sftp_queda_no_meio_nao_deixa_copia_pela_metade() {
    let target = port("NM_TEST_SFTP_PORT");
    let config = sftp_config(target, "dados");
    let proxied = SftpConfig {
        port: Some(cutting_proxy(target, 3 * 1024 * 1024, 1).await),
        ..config.clone()
    };
    let dir = tempfile::tempdir().expect("temporário");
    let (path, _) = source(dir.path(), 8 * 1024 * 1024);

    SftpExplorer::new(&proxied)
        .put_file("12/copia.gz", &path)
        .await
        .expect_err("a conexão caiu");
    let direct = SftpExplorer::new(&config);
    assert!(
        !list_all(&direct, "12", 100)
            .await
            .contains(&"12/copia.gz".to_string()),
        "a metade ficou com o nome da cópia"
    );
}

/// Ponte TCP que, depois de `bytes`, segura a conexão aberta e emudece.
async fn mute_proxy(target: u16, bytes: usize) -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("ponte");
    let port = listener.local_addr().expect("endereço").port();
    tokio::spawn(async move {
        let (mut client, _) = listener.accept().await.expect("cliente");
        let mut server = TcpStream::connect(("127.0.0.1", target))
            .await
            .expect("servidor");
        let (mut from_client, mut to_client) = client.split();
        let (mut from_server, mut to_server) = server.split();
        let up = async {
            let mut buffer = vec![0_u8; 16 * 1024];
            let mut total = 0;
            while total < bytes {
                let read = from_client.read(&mut buffer).await.expect("lê");
                to_server.write_all(&buffer[..read]).await.expect("envia");
                total += read;
            }
        };
        tokio::select! {
            () = up => {}
            _ = tokio::io::copy(&mut from_server, &mut to_client) => {}
        }
        std::future::pending::<()>().await;
    });
    port
}

/// Leva uns dois minutos: é o prazo que está sendo provado.
#[tokio::test]
#[ignore = "precisa de um SFTP em NM_TEST_SFTP_PORT"]
async fn sftp_servidor_que_emudece_nao_trava_o_envio() {
    let config = sftp_config(port("NM_TEST_SFTP_PORT"), "dados");
    let explorer = SftpExplorer::new(&SftpConfig {
        port: Some(mute_proxy(port("NM_TEST_SFTP_PORT"), 2 * 1024 * 1024).await),
        ..config
    });
    let dir = tempfile::tempdir().expect("temporário");
    let (path, _) = source(dir.path(), 8 * 1024 * 1024);
    tokio::time::timeout(
        std::time::Duration::from_secs(240),
        explorer.put_file("12/copia.gz", &path),
    )
    .await
    .expect("ficou esperando o servidor mudo")
    .expect_err("não há como concluir");
}

#[tokio::test]
#[ignore = "precisa de um MinIO e de um SFTP"]
async fn arquivo_grande_vai_e_volta_inteiro() {
    let dir = tempfile::tempdir().expect("temporário");
    let (path, body) = source(dir.path(), 300 * 1024 * 1024 + 1);
    let cloud = s3(s3_config(port("NM_TEST_S3_PORT")));
    let sftp = SftpExplorer::new(&sftp_config(port("NM_TEST_SFTP_PORT"), "dados"));
    for explorer in [&cloud as &dyn StorageExplorer, &sftp] {
        explorer.put_file("grande.gz", &path).await.expect("envia");
        assert!(read_all(explorer, "grande.gz").await == body);
        explorer
            .delete_object("grande.gz", false)
            .await
            .expect("limpa");
    }
}

#[tokio::test]
#[ignore = "precisa de um SFTP em NM_TEST_SFTP_PORT"]
async fn sftp_disco_cheio_falha_e_nao_deixa_nada() {
    let explorer = SftpExplorer::new(&sftp_config(port("NM_TEST_SFTP_PORT"), "cheio"));
    let dir = tempfile::tempdir().expect("temporário");
    let (path, _) = source(dir.path(), 30 * 1024 * 1024);

    explorer
        .put_file("12/copia.gz", &path)
        .await
        .expect_err("não cabe");
    assert!(list_all(&explorer, "12", 100).await.is_empty());
}

#[tokio::test]
#[ignore = "precisa de um SFTP em NM_TEST_SFTP_PORT"]
async fn sftp_recusa_outra_identidade_e_diz_a_falha() {
    let config = sftp_config(port("NM_TEST_SFTP_PORT"), "dados");
    let error = SftpExplorer::new(&SftpConfig {
        host_key_fingerprint: Some("SHA256:outra".into()),
        ..config.clone()
    })
    .test_connection()
    .await
    .expect_err("identidade diferente");
    assert!(error.message().contains("identidade"), "{error}");

    let denied = SftpExplorer::new(&SftpConfig {
        // A raiz do chroot é do root: o usuário não cria pasta nela.
        base_path: Some("sem-permissao".into()),
        ..config
    })
    .test_connection()
    .await
    .expect_err("sem permissão");
    assert!(
        denied
            .message()
            .contains("criar a pasta \"/sem-permissao\""),
        "{denied}"
    );
}
