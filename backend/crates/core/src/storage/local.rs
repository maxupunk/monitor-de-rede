//! Adapter do sistema de arquivos local.
//!
//! A pasta do destino é sempre uma subpasta de [`super::local_root`]: o
//! operador escolhe *qual* subpasta, nunca um caminho qualquer do servidor.
//!
//! ## A barreira de path traversal é a razão de este arquivo existir
//!
//! Todo caminho que chega da API — o `path` do `browse`, a `key` do `DELETE` —
//! passa por [`LocalExplorer::resolve`], que **canonicaliza** e confere que o
//! resultado continua sob a base. Comparar textos antes de resolver não bastaria:
//! `a/../../etc` só se revela depois de normalizado, e num sistema com links
//! simbólicos nem isso basta — daí a canonicalização de verdade quando o alvo
//! existe.

use std::io;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use async_trait::async_trait;
use tokio_util::sync::CancellationToken;

use super::config::LocalConfig;
use super::partial::{ensure_complete, is_abandoned, partial_name};
use super::{
    BucketObject, ListOptions, ListPage, ObjectMetadata, ObjectReader, StorageError,
    StorageExplorer,
};

pub struct LocalExplorer {
    base: PathBuf,
}

impl LocalExplorer {
    /// Cria o adapter sobre `root/basePath`.
    ///
    /// O `basePath` passa pela mesma barreira de componentes das chaves: um
    /// `..` ou um caminho absoluto aqui tiraria o destino de debaixo da raiz,
    /// e com ele o explorador — que lista e apaga.
    ///
    /// # Errors
    ///
    /// [`StorageError::PathTraversal`] quando o `basePath` escapa da raiz.
    pub fn new(config: &LocalConfig, root: &Path) -> Result<Self, StorageError> {
        let jail = Self {
            base: root.to_path_buf(),
        };
        let base = match config
            .base_path
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            Some(relative) => jail.resolve(relative)?,
            None => jail.base,
        };

        Ok(Self { base })
    }

    /// Valida componentes léxicos de um caminho relativo sem tocar no disco.
    fn resolve_lexical(&self, relative: &str) -> Result<PathBuf, StorageError> {
        if relative.contains('\0') || relative.starts_with('/') || relative.starts_with('\\') {
            return Err(StorageError::PathTraversal);
        }

        let mut resolved = self.base.clone();

        for segment in relative.split(['/', '\\']) {
            match segment {
                "" | "." => {}
                ".." => return Err(StorageError::PathTraversal),
                _ if Path::new(segment).is_absolute() => return Err(StorageError::PathTraversal),
                // `C:` no meio do caminho substituiria a raiz no Windows.
                _ if segment.contains(':') => return Err(StorageError::PathTraversal),
                _ => resolved.push(segment),
            }
        }

        Ok(resolved)
    }

    /// Resolve um caminho relativo dentro da base (síncrono, usado no construtor),
    /// verificando o ancestral existente mais profundo contra escapes por symlink.
    fn resolve(&self, relative: &str) -> Result<PathBuf, StorageError> {
        let resolved = self.resolve_lexical(relative)?;

        if let Ok(real_base) = self.base.canonicalize() {
            let mut probe = resolved.as_path();
            while !probe.exists() {
                let Some(parent) = probe.parent() else {
                    break;
                };
                probe = parent;
            }
            if let Ok(real_ancestor) = probe.canonicalize() {
                if !real_ancestor.starts_with(&real_base) {
                    return Err(StorageError::PathTraversal);
                }
            }
        }

        Ok(resolved)
    }

    /// Versão assíncrona de [`Self::resolve`] para operações do `StorageExplorer`:
    /// evita `canonicalize` síncrono na thread do Tokio e impede escape por symlink
    /// mesmo quando o arquivo de destino ainda não existe (`put_file`).
    async fn resolve_async(&self, relative: &str) -> Result<PathBuf, StorageError> {
        let resolved = self.resolve_lexical(relative)?;

        if let Ok(real_base) = tokio::fs::canonicalize(&self.base).await {
            let mut probe = resolved.clone();
            loop {
                match tokio::fs::canonicalize(&probe).await {
                    Ok(real_ancestor) => {
                        if !real_ancestor.starts_with(&real_base) {
                            return Err(StorageError::PathTraversal);
                        }
                        break;
                    }
                    Err(_) => {
                        if !probe.pop() {
                            break;
                        }
                    }
                }
            }
        }

        Ok(resolved)
    }

    /// Caminho relativo à base, com `/`, que é o formato das chaves da API.
    fn key_of(&self, path: &Path) -> String {
        let relative = path.strip_prefix(&self.base).unwrap_or(path);

        relative
            .components()
            .filter_map(|component| match component {
                Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("/")
    }
}

/// O erro do disco na língua de quem opera, com a ação quando há uma.
fn disk_error(action: &str, error: &io::Error) -> StorageError {
    let reason = match error.kind() {
        io::ErrorKind::PermissionDenied => "sem permissão na pasta do destino".to_string(),
        io::ErrorKind::StorageFull => "o disco do destino está cheio".to_string(),
        io::ErrorKind::QuotaExceeded => "a cota de disco do destino acabou".to_string(),
        io::ErrorKind::ReadOnlyFilesystem => {
            "o disco do destino está montado só para leitura".to_string()
        }
        _ => error.to_string(),
    };
    StorageError::Backend(format!("{action}: {reason}"))
}

/// Só a ausência do arquivo é "não encontrado". Uma falha do disco passada
/// como ausência faria a retenção esquecer uma cópia que continua lá.
fn missing_or(what: String, action: &str, error: &io::Error) -> StorageError {
    if error.kind() == io::ErrorKind::NotFound {
        StorageError::NotFound(what)
    } else {
        disk_error(action, error)
    }
}

/// Copia `source` para `destination` sem que o nome final jamais aponte para
/// um arquivo incompleto, nem depois de uma queda de energia: os bytes vão ao
/// disco antes da troca de nome.
fn store(
    source: &Path,
    destination: &Path,
    cancel: &CancellationToken,
) -> Result<(), StorageError> {
    let failed = |error: io::Error| disk_error("Não foi possível gravar no destino", &error);
    let folder = destination.parent().unwrap_or(destination);
    std::fs::create_dir_all(folder).map_err(failed)?;
    remove_abandoned(folder);

    let partial = destination.with_file_name(partial_name());
    let written = copy_durably(source, &partial, cancel)
        .map_err(failed)
        .and_then(|copied| copied.ok_or(StorageError::Cancelled))
        .and_then(|(expected, stored)| ensure_complete(expected, stored))
        .and_then(|()| std::fs::rename(&partial, destination).map_err(failed));
    if written.is_err() {
        let _ = std::fs::remove_file(&partial);
        return written;
    }
    // A própria troca de nome também precisa chegar ao disco. Nem todo sistema
    // de arquivos aceita sincronizar uma pasta (e o Windows não abre uma): o
    // conteúdo já está garantido, então isso não falha o envio.
    if let Ok(folder) = std::fs::File::open(folder) {
        let _ = folder.sync_all();
    }
    Ok(())
}

/// Quanto se copia entre uma conferida e outra no pedido de cancelamento.
const COPY_CHUNK: u64 = 4 * 1024 * 1024;

/// Copia e sincroniza; devolve o tamanho da origem e o que ficou no destino,
/// ou nada quando `cancel` disparou no meio.
fn copy_durably(
    source: &Path,
    partial: &Path,
    cancel: &CancellationToken,
) -> io::Result<Option<(u64, u64)>> {
    let mut from = std::fs::File::open(source)?;
    let origin = from.metadata()?;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut to = options.open(partial)?;
    loop {
        if cancel.is_cancelled() {
            return Ok(None);
        }
        if io::copy(&mut io::Read::take(&mut from, COPY_CHUNK), &mut to)? == 0 {
            break;
        }
    }
    // As permissões da origem, onde o destino as entende (um compartilhamento
    // de rede pode recusar).
    let _ = to.set_permissions(origin.permissions());
    to.sync_all()?;
    Ok(Some((origin.len(), to.metadata()?.len())))
}

/// Apaga o que envios interrompidos deixaram na pasta.
fn remove_abandoned(folder: &Path) {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let modified = entry.metadata().and_then(|meta| meta.modified()).ok();
        if is_abandoned(&entry.file_name().to_string_lossy(), modified, now) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[async_trait]
impl StorageExplorer for LocalExplorer {
    async fn list_objects(
        &self,
        path: &str,
        options: &ListOptions,
    ) -> Result<ListPage, StorageError> {
        let target = self.resolve_async(path).await?;
        let limit = options.effective_limit();

        let mut entries = match tokio::fs::read_dir(&target).await {
            Ok(entries) => entries,
            // Diretório ausente devolve página vazia, e não erro: a interface
            // trata "pasta vazia" e "pasta que não existe" da mesma forma.
            // Qualquer outra falha aparece: uma pasta sem permissão mostrada
            // como vazia diria que não há cópia nenhuma.
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(ListPage::default());
            }
            Err(error) => return Err(disk_error("Não foi possível listar a pasta", &error)),
        };

        let mut objects = Vec::new();

        while let Some(entry) = entries
            .next_entry()
            .await
            .map_err(|error| disk_error("Não foi possível listar a pasta", &error))?
        {
            let name = entry.file_name().to_string_lossy().into_owned();

            if let Some(filter) = options.prefix.as_deref().map(str::trim) {
                if !filter.is_empty() && !name.starts_with(filter) {
                    continue;
                }
            }

            let key = self.key_of(&entry.path());
            if options
                .cursor
                .as_deref()
                .is_some_and(|cursor| key.as_str() <= cursor)
            {
                continue;
            }

            let Ok(metadata) = entry.metadata().await else {
                // Arquivo removido entre o `read_dir` e o `stat`: pular é
                // melhor que derrubar a listagem inteira.
                continue;
            };

            let modified = metadata
                .modified()
                .ok()
                .map(|time| chrono::DateTime::<chrono::Utc>::from(time).to_rfc3339());

            objects.push(if metadata.is_dir() {
                BucketObject::directory(key)
            } else {
                BucketObject::file(
                    key,
                    i64::try_from(metadata.len()).unwrap_or(i64::MAX),
                    modified,
                )
            });
        }

        // Ordem estável: `read_dir` devolve na ordem do sistema de arquivos, e
        // sem ordenar a mesma pasta pagina diferente a cada chamada.
        objects.sort_by(|a, b| a.key.cmp(&b.key));

        let is_truncated = objects.len() > limit;
        objects.truncate(limit);

        let next_cursor = is_truncated
            .then(|| objects.last().map(|object| object.key.clone()))
            .flatten();

        Ok(ListPage {
            objects,
            next_cursor,
            is_truncated,
        })
    }

    async fn object_metadata(&self, key: &str) -> Result<ObjectMetadata, StorageError> {
        let path = self.resolve_async(key).await?;

        let metadata = tokio::fs::metadata(&path).await.map_err(|error| {
            missing_or(
                format!("Arquivo \"{key}\""),
                "Não foi possível consultar o arquivo",
                &error,
            )
        })?;

        Ok(ObjectMetadata {
            key: key.to_string(),
            size: i64::try_from(metadata.len()).unwrap_or(i64::MAX),
            last_modified: metadata
                .modified()
                .ok()
                .map(|time| chrono::DateTime::<chrono::Utc>::from(time).to_rfc3339()),
            content_type: None,
            etag: None,
        })
    }

    async fn delete_object(&self, key: &str, is_directory: bool) -> Result<(), StorageError> {
        let path = self.resolve_async(key).await?;

        // Segunda barreira, depois de resolver: uma chave que se reduz à
        // própria base apagaria a árvore inteira de backups.
        if path == self.base {
            return Err(StorageError::RootDeletion);
        }

        let action = "Não foi possível excluir";
        let label = if is_directory {
            "Diretório"
        } else {
            "Arquivo"
        };
        // `symlink_metadata`: o que se apaga é a entrada, exista ou não o alvo
        // de um link.
        if let Err(error) = tokio::fs::symlink_metadata(&path).await {
            // Sem a pasta do destino não se sabe se o arquivo existe: é o
            // disco que não está montado, e a cópia volta com ele.
            if !tokio::fs::try_exists(&self.base).await.unwrap_or(false) {
                return Err(StorageError::Backend(format!(
                    "{action}: a pasta do destino ({}) não está acessível — confira se o disco \
                     está montado",
                    self.base.display()
                )));
            }
            return Err(missing_or(format!("{label} \"{key}\""), action, &error));
        }

        let removed = if is_directory {
            tokio::fs::remove_dir_all(&path).await
        } else {
            tokio::fs::remove_file(&path).await
        };
        removed.map_err(|error| missing_or(format!("{label} \"{key}\""), action, &error))
    }

    async fn test_connection(&self) -> Result<(), StorageError> {
        // A pasta do destino nasce no teste: num destino local, "a pasta ainda
        // não existe" não é erro do operador, é só o primeiro uso.
        tokio::fs::create_dir_all(&self.base).await.map_err(|err| {
            StorageError::Backend(format!(
                "Não foi possível criar a pasta ({}): {err}",
                self.base.display()
            ))
        })?;
        // Ler o diretório, e não só verificar que ele existe: é a permissão de
        // leitura que o backup vai precisar, e um diretório sem permissão
        // passaria num teste de mera existência.
        let _entries = tokio::fs::read_dir(&self.base).await.map_err(|err| {
            StorageError::Backend(format!(
                "Diretório não acessível ({}): {err}",
                self.base.display()
            ))
        })?;

        Ok(())
    }

    async fn put_file_until(
        &self,
        key: &str,
        source: &Path,
        cancel: &CancellationToken,
    ) -> Result<(), StorageError> {
        let destination = self.resolve_async(key).await?;

        let source = source.to_path_buf();
        let cancel = cancel.clone();
        // Uma tarefa bloqueante vai até o fim mesmo que quem pediu desista: o
        // provisório é sempre concluído ou apagado.
        tokio::task::spawn_blocking(move || store(&source, &destination, &cancel))
            .await
            .map_err(StorageError::backend)?
    }

    async fn read_object(&self, key: &str) -> Result<ObjectReader, StorageError> {
        let path = self.resolve_async(key).await?;

        let action = "Não foi possível abrir o arquivo";
        let missing = || format!("Arquivo \"{key}\"");
        // No Linux, abrir uma pasta dá certo e só a leitura falha: o download
        // começaria e morreria no meio.
        let metadata = tokio::fs::metadata(&path)
            .await
            .map_err(|error| missing_or(missing(), action, &error))?;
        if metadata.is_dir() {
            return Err(StorageError::NotFound(missing()));
        }
        let file = tokio::fs::File::open(&path)
            .await
            .map_err(|error| missing_or(missing(), action, &error))?;

        Ok(Box::pin(file))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn explorer_with_tree() -> (tempfile::TempDir, LocalExplorer) {
        let dir = tempfile::tempdir().expect("diretorio temporario");
        let base = dir.path();

        tokio::fs::create_dir_all(base.join("12"))
            .await
            .expect("cria 12");
        tokio::fs::write(base.join("12/vendas.sql.gz"), b"dump")
            .await
            .expect("cria arquivo");
        tokio::fs::write(base.join("raiz.txt"), b"x")
            .await
            .expect("cria arquivo na raiz");

        let explorer =
            LocalExplorer::new(&LocalConfig { base_path: None }, base).expect("adapter local");

        (dir, explorer)
    }

    #[tokio::test]
    async fn lists_the_root_of_the_destination() {
        let (_dir, explorer) = explorer_with_tree().await;

        let page = explorer
            .list_objects("", &ListOptions::default())
            .await
            .expect("lista");

        let keys: Vec<&str> = page.objects.iter().map(|o| o.key.as_str()).collect();
        assert_eq!(keys, vec!["12", "raiz.txt"]);
        assert!(page.objects[0].is_directory);
        assert_eq!(page.objects[1].size, Some(1));
    }

    #[tokio::test]
    async fn lists_one_level_only() {
        let (_dir, explorer) = explorer_with_tree().await;

        let page = explorer
            .list_objects("12", &ListOptions::default())
            .await
            .expect("lista");

        assert_eq!(page.objects.len(), 1);
        assert_eq!(page.objects[0].key, "12/vendas.sql.gz");
        assert_eq!(page.objects[0].name, "vendas.sql.gz");
    }

    #[tokio::test]
    async fn a_missing_directory_is_an_empty_page_not_an_error() {
        // A interface trata "pasta vazia" e "pasta que nao existe" igual.
        let (_dir, explorer) = explorer_with_tree().await;

        let page = explorer
            .list_objects("nao-existe", &ListOptions::default())
            .await
            .expect("pagina vazia");

        assert!(page.objects.is_empty());
        assert!(!page.is_truncated);
    }

    #[tokio::test]
    async fn refuses_every_shape_of_path_traversal() {
        let (_dir, explorer) = explorer_with_tree().await;

        for escape in [
            "..",
            "../..",
            "12/../..",
            "12\\..\\..",
            "/etc/passwd",
            "C:/Windows",
        ] {
            let listed = explorer.list_objects(escape, &ListOptions::default()).await;
            assert!(
                matches!(listed, Err(StorageError::PathTraversal)),
                "aceitou listar {escape:?}"
            );

            let deleted = explorer.delete_object(escape, false).await;
            assert!(
                matches!(deleted, Err(StorageError::PathTraversal)),
                "aceitou apagar {escape:?}"
            );
        }
    }

    #[tokio::test]
    async fn refuses_to_delete_the_base_itself() {
        // Uma chave que se reduz a' propria base apagaria a arvore inteira.
        let (_dir, explorer) = explorer_with_tree().await;

        for root in [".", "./", "12/.."] {
            let outcome = explorer.delete_object(root, true).await;
            assert!(
                matches!(
                    outcome,
                    Err(StorageError::RootDeletion | StorageError::PathTraversal)
                ),
                "aceitou apagar {root:?}"
            );
        }
    }

    #[tokio::test]
    async fn deletes_a_file_and_then_reports_it_missing() {
        let (_dir, explorer) = explorer_with_tree().await;

        explorer
            .delete_object("12/vendas.sql.gz", false)
            .await
            .expect("remove");

        let again = explorer.delete_object("12/vendas.sql.gz", false).await;
        assert!(matches!(again, Err(StorageError::NotFound(_))));
    }

    #[tokio::test]
    async fn deletes_a_directory_recursively() {
        let (_dir, explorer) = explorer_with_tree().await;

        explorer.delete_object("12", true).await.expect("remove");

        let page = explorer
            .list_objects("", &ListOptions::default())
            .await
            .expect("lista");
        assert_eq!(page.objects.len(), 1);
    }

    #[tokio::test]
    async fn reads_the_metadata_of_a_file() {
        let (_dir, explorer) = explorer_with_tree().await;

        let metadata = explorer
            .object_metadata("12/vendas.sql.gz")
            .await
            .expect("metadados");

        assert_eq!(metadata.size, 4);
        assert!(metadata.last_modified.is_some());
    }

    #[tokio::test]
    async fn a_missing_file_has_no_metadata() {
        let (_dir, explorer) = explorer_with_tree().await;

        assert!(matches!(
            explorer.object_metadata("nao-existe").await,
            Err(StorageError::NotFound(_))
        ));
    }

    #[tokio::test]
    async fn writes_and_reads_an_object_back() {
        use tokio::io::AsyncReadExt;

        let (dir, explorer) = explorer_with_tree().await;
        let source = dir.path().join("origem.sql");
        tokio::fs::write(&source, b"CREATE TABLE t;")
            .await
            .expect("origem");

        explorer
            .put_file("enviados/copia.sql", &source)
            .await
            .expect("envia");

        let mut reader = explorer
            .read_object("enviados/copia.sql")
            .await
            .expect("le de volta");
        let mut content = Vec::new();
        reader.read_to_end(&mut content).await.expect("le tudo");

        assert_eq!(content, b"CREATE TABLE t;");
    }

    #[tokio::test]
    async fn envio_cancelado_nao_deixa_nada_no_destino() {
        let (dir, explorer) = explorer_with_tree().await;
        let source = dir.path().join("raiz.txt");
        let cancel = CancellationToken::new();
        cancel.cancel();
        let result = explorer
            .put_file_until("cancelado/copia.sql.gz", &source, &cancel)
            .await;
        assert!(matches!(result, Err(StorageError::Cancelled)), "{result:?}");
        let left = std::fs::read_dir(dir.path().join("cancelado"))
            .expect("pasta")
            .count();
        assert_eq!(left, 0, "nem o provisório fica");
    }

    #[tokio::test]
    async fn um_envio_deixa_so_o_arquivo_final_e_limpa_os_abandonados() {
        let (dir, explorer) = explorer_with_tree().await;
        let source = dir.path().join("raiz.txt");
        let abandoned = dir.path().join("12").join(partial_name());
        let ongoing = dir.path().join("12").join(partial_name());
        for path in [&abandoned, &ongoing] {
            std::fs::write(path, b"metade").expect("provisório");
        }
        std::fs::File::options()
            .write(true)
            .open(&abandoned)
            .and_then(|file| {
                file.set_modified(SystemTime::now() - std::time::Duration::from_secs(172_800))
            })
            .expect("envelhece");

        // Regravar a mesma chave troca o conteúdo.
        explorer
            .put_file("12/vendas.sql.gz", &source)
            .await
            .expect("envia");

        assert_eq!(
            std::fs::read(dir.path().join("12/vendas.sql.gz")).unwrap(),
            b"x"
        );
        assert!(!abandoned.exists(), "o provisório morto ficou");
        assert!(ongoing.exists(), "apagou um envio em andamento");
        assert_eq!(
            std::fs::read_dir(dir.path().join("12")).unwrap().count(),
            2,
            "o envio deixou um provisório"
        );
    }

    #[tokio::test]
    async fn um_envio_que_falha_nao_deixa_provisorio() {
        let (dir, explorer) = explorer_with_tree().await;
        // O nome final já é uma pasta: a troca de nome falha.
        std::fs::create_dir_all(dir.path().join("12/ocupado/x")).unwrap();
        explorer
            .put_file("12/ocupado", &dir.path().join("raiz.txt"))
            .await
            .expect_err("não substitui uma pasta");
        assert_eq!(std::fs::read_dir(dir.path().join("12")).unwrap().count(), 2);
    }

    #[tokio::test]
    async fn pasta_ilegivel_nao_e_pasta_vazia() {
        // Um arquivo no lugar da pasta: o `read_dir` falha sem ser "ausente".
        let dir = tempfile::tempdir().expect("diretorio temporario");
        std::fs::write(dir.path().join("ocupado"), b"x").unwrap();
        let explorer = LocalExplorer::new(
            &LocalConfig {
                base_path: Some("ocupado".to_string()),
            },
            dir.path(),
        )
        .expect("adapter");

        assert!(matches!(
            explorer.list_objects("", &ListOptions::default()).await,
            Err(StorageError::Backend(_))
        ));
    }

    #[tokio::test]
    async fn disco_desmontado_nao_vira_copia_ja_apagada() {
        // `NotFound` faz a retenção esquecer a linha da cópia.
        let dir = tempfile::tempdir().expect("diretorio temporario");
        let explorer = LocalExplorer::new(
            &LocalConfig {
                base_path: Some("nas".to_string()),
            },
            dir.path(),
        )
        .expect("adapter");

        let error = explorer
            .delete_object("12/vendas.sql.gz", false)
            .await
            .expect_err("a pasta do destino não existe");
        assert!(matches!(error, StorageError::Backend(_)), "{error}");
        assert!(error.message().contains("montado"), "{error}");
    }

    #[tokio::test]
    async fn uma_pasta_nao_abre_como_arquivo() {
        let (_dir, explorer) = explorer_with_tree().await;
        assert!(matches!(
            explorer.read_object("12").await,
            Err(StorageError::NotFound(_))
        ));
    }

    #[tokio::test]
    async fn paginates_with_the_cursor() {
        let dir = tempfile::tempdir().expect("diretorio temporario");
        for index in 0..5 {
            tokio::fs::write(dir.path().join(format!("arquivo-{index}.txt")), b"x")
                .await
                .expect("cria");
        }

        let explorer =
            LocalExplorer::new(&LocalConfig { base_path: None }, dir.path()).expect("adapter");

        let first = explorer
            .list_objects(
                "",
                &ListOptions {
                    limit: Some(2),
                    ..ListOptions::default()
                },
            )
            .await
            .expect("primeira pagina");

        assert_eq!(first.objects.len(), 2);
        assert!(first.is_truncated);

        let second = explorer
            .list_objects(
                "",
                &ListOptions {
                    limit: Some(2),
                    cursor: first.next_cursor.clone(),
                    ..ListOptions::default()
                },
            )
            .await
            .expect("segunda pagina");

        // Sem sobreposicao: a segunda pagina comeca depois da ultima chave da
        // primeira.
        assert_eq!(second.objects.len(), 2);
        assert!(second.objects[0].key > first.objects[1].key);
    }

    #[tokio::test]
    async fn filters_by_prefix_inside_the_directory() {
        let (_dir, explorer) = explorer_with_tree().await;

        let page = explorer
            .list_objects(
                "",
                &ListOptions {
                    prefix: Some("raiz".to_string()),
                    ..ListOptions::default()
                },
            )
            .await
            .expect("lista");

        assert_eq!(page.objects.len(), 1);
        assert_eq!(page.objects[0].key, "raiz.txt");
    }

    #[tokio::test]
    async fn testing_creates_the_destination_folder_under_the_root() {
        let dir = tempfile::tempdir().expect("diretório temporário");
        let explorer = LocalExplorer::new(
            &LocalConfig {
                base_path: Some("nas/backups".to_string()),
            },
            dir.path(),
        )
        .expect("adapter");

        explorer.test_connection().await.expect("cria e lê a pasta");
        assert!(dir.path().join("nas/backups").is_dir());
    }

    #[test]
    fn without_a_base_path_the_destination_is_the_root() {
        let explorer = LocalExplorer::new(
            &LocalConfig {
                base_path: Some("   ".to_string()),
            },
            Path::new("/storage"),
        )
        .expect("adapter");

        assert_eq!(explorer.base, PathBuf::from("/storage"));
    }

    #[test]
    fn the_base_path_cannot_leave_the_root() {
        // Sem esta barreira, `basePath: "../"` apontaria o explorador — que
        // apaga — para a pasta do banco do sistema.
        for escape in ["..", "../data", "a/../../b", "/etc", "C:\\Windows"] {
            assert!(
                matches!(
                    LocalExplorer::new(
                        &LocalConfig {
                            base_path: Some(escape.to_string()),
                        },
                        Path::new("/storage"),
                    ),
                    Err(StorageError::PathTraversal)
                ),
                "aceitou {escape:?}"
            );
        }
    }
}
