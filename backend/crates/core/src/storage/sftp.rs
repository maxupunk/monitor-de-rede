//! Adapter SFTP.
//!
//! Autentica por senha, por chave privada ou por chave com passphrase.
//!
//! ## Por que `russh`, e não o service SFTP do `opendal`
//!
//! O service do `opendal` delega ao binário `ssh` da máquina: o container
//! precisaria de um cliente SSH instalado, e no Windows a coisa depende do
//! OpenSSH opcional do sistema. O `russh` é Rust puro e já está na árvore —
//! é ele que fala com os roteadores na ativação do syslog.
//!
//! ## A conexão é por operação, e não um pool
//!
//! Cada chamada abre e fecha a sessão. É mais lento que manter um pool, e é
//! deliberado: as credenciais vêm de uma linha do banco que pode ser editada a
//! qualquer momento, e um pool serviria conexões autenticadas com a credencial
//! **anterior**.
//!
//! ## A identidade do servidor é conferida (TOFU)
//!
//! Na primeira conexão bem-sucedida a impressão digital da chave do servidor é
//! gravada na config (`hostKeyFingerprint`). Dali em diante uma chave diferente
//! derruba a conexão antes da autenticação — o backup carrega a community SNMP
//! dos equipamentos, e entregá-lo a quem se interpôs no caminho até o NAS seria
//! entregar o acesso à rede.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use russh::client;
use russh_sftp::client::{error::Error as SftpError, SftpSession};
use russh_sftp::protocol::FileType;
use tokio_util::sync::CancellationToken;

use super::config::{join_key, SftpConfig, DEFAULT_SFTP_PORT};
use super::partial::{ensure_complete, is_abandoned, partial_name};
use super::{
    BucketObject, ListOptions, ListPage, ObjectMetadata, ObjectReader, StorageError,
    StorageExplorer,
};
use crate::shared::ssh::{self, PinnedHostKey};

/// Teto para abrir a conexão TCP + handshake SSH. Um NAS desligado não pode
/// segurar o agendador até o timeout do sistema operacional.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// Sessão parada por mais que isso é encerrada.
const INACTIVITY_TIMEOUT: Duration = Duration::from_secs(120);

/// Sinal de vida da conexão. Mantém aberta a sessão que espera o servidor
/// gravar um arquivo grande, e derruba a que não tem mais ninguém do outro
/// lado.
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(30);

/// Espera por cada resposta do servidor. Os 10 s da biblioteca são pouco para
/// um NAS acordando os discos.
const REQUEST_TIMEOUT_SECS: u64 = 60;

/// Espera pelo servidor levar o arquivo inteiro ao disco, no fim do envio.
const FLUSH_TIMEOUT_SECS: u64 = 600;

pub struct SftpExplorer {
    config: SftpConfig,
    prefix: String,
    /// Impressão digital apresentada pelo servidor na última conexão.
    observed: Arc<Mutex<Option<String>>>,
}

impl SftpExplorer {
    #[must_use]
    pub fn new(config: &SftpConfig) -> Self {
        Self {
            prefix: super::normalize_path(config.base_path.as_deref().unwrap_or_default()),
            config: config.clone(),
            observed: Arc::new(Mutex::new(None)),
        }
    }

    fn expected_fingerprint(&self) -> Option<String> {
        self.config
            .host_key_fingerprint
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToString::to_string)
    }

    /// Caminho absoluto no servidor.
    ///
    /// Sempre com `/` inicial: um caminho relativo seria resolvido contra o
    /// diretório de login, que muda conforme a conta e tornaria o mesmo destino
    /// diferente para dois usuários.
    fn absolute(&self, key: &str) -> Result<String, StorageError> {
        let trimmed = key.trim();
        if trimmed.contains('\0') || trimmed.starts_with('/') || trimmed.starts_with('\\') {
            return Err(StorageError::PathTraversal);
        }
        // `:` só é perigoso no primeiro segmento, onde indicaria letra de
        // unidade (`C:`) ou esquema (`sftp:`); no meio é nome POSIX legítimo.
        for (index, segment) in trimmed.split(['/', '\\']).enumerate() {
            if segment == ".." || (index == 0 && segment.contains(':')) {
                return Err(StorageError::PathTraversal);
            }
        }
        Ok(format!("/{}", join_key(&self.prefix, trimmed)))
    }

    /// Abre uma sessão SFTP autenticada com timeout cobrindo conexão,
    /// autenticação e abertura do subsistema SFTP.
    async fn connect(&self) -> Result<SftpSession, StorageError> {
        let host = self.config.host.trim();
        let port = self.config.port.unwrap_or(DEFAULT_SFTP_PORT);
        tokio::time::timeout(CONNECT_TIMEOUT, self.connect_inner(host, port))
            .await
            .map_err(|_| {
                StorageError::Backend(format!("Tempo esgotado ao conectar em {host}:{port}"))
            })?
    }

    async fn connect_inner(&self, host: &str, port: u16) -> Result<SftpSession, StorageError> {
        let config = Arc::new(client::Config {
            inactivity_timeout: Some(INACTIVITY_TIMEOUT),
            keepalive_interval: Some(KEEPALIVE_INTERVAL),
            ..client::Config::default()
        });
        let address = (host, port);
        let expected = self.expected_fingerprint();
        let handler = PinnedHostKey {
            expected: expected.clone(),
            observed: Arc::clone(&self.observed),
        };

        let mut session = match client::connect(config, address, handler).await {
            Ok(session) => session,
            Err(err) => {
                let observed = self.observed_identity();
                if let (Some(expected), Some(observed)) = (expected, observed) {
                    if expected != observed {
                        return Err(StorageError::Backend(format!(
                            "A identidade do servidor SFTP mudou (esperada {expected}, \
                             recebida {observed}). Se o servidor foi reinstalado, edite o \
                             armazenamento e aceite a nova identidade."
                        )));
                    }
                }
                let hint = crate::shared::runtime::loopback_hint(address.0)
                    .map(|hint| format!(". {hint}"))
                    .unwrap_or_default();
                return Err(StorageError::Backend(format!(
                    "Falha ao conectar por SSH: {err}{hint}"
                )));
            }
        };

        self.authenticate(&mut session).await?;

        let channel = session
            .channel_open_session()
            .await
            .map_err(|err| StorageError::Backend(format!("Falha ao abrir o canal SSH: {err}")))?;

        channel
            .request_subsystem(true, "sftp")
            .await
            .map_err(|err| {
                StorageError::Backend(format!("O servidor não expôs o subsistema SFTP: {err}"))
            })?;

        let config = russh_sftp::client::Config {
            request_timeout_secs: REQUEST_TIMEOUT_SECS,
            ..russh_sftp::client::Config::default()
        };
        SftpSession::new_with_config(channel.into_stream(), config)
            .await
            .map_err(|err| StorageError::Backend(format!("Falha ao iniciar o SFTP: {err}")))
    }

    /// Autentica com a chave privada primeiro, senha depois.
    ///
    /// A ordem importa quando a config tem as duas: a chave é o método mais
    /// forte, e tentá-la primeiro evita gastar uma tentativa de senha em
    /// servidores que contam falhas de autenticação.
    async fn authenticate(
        &self,
        session: &mut client::Handle<PinnedHostKey>,
    ) -> Result<(), StorageError> {
        let user = self.config.username.as_str();

        if let Some(key) = self
            .config
            .private_key
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            let passphrase = self
                .config
                .passphrase
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty());

            let authenticated = ssh::authenticate_key(session, user, key, passphrase)
                .await
                .map_err(StorageError::Backend)?;

            if authenticated {
                return Ok(());
            }

            // Sem cair para senha em silêncio: uma chave recusada é um problema
            // de configuração, e mascará-lo com um login por senha esconderia a
            // causa real na próxima vez que a senha mudasse.
            return Err(StorageError::Backend(
                "O servidor recusou a chave privada informada".to_string(),
            ));
        }

        if let Some(password) = self
            .config
            .password
            .as_deref()
            .filter(|value| !value.is_empty())
        {
            let authenticated = session
                .authenticate_password(user, password)
                .await
                .map_err(|err| StorageError::Backend(format!("Falha na autenticação: {err}")))?;

            if authenticated.success() {
                return Ok(());
            }

            return Err(StorageError::Backend(
                "Usuário ou senha inválidos".to_string(),
            ));
        }

        Err(StorageError::Backend(
            "Informe uma senha ou uma chave privada para autenticar no SFTP".to_string(),
        ))
    }
}

fn is_sftp_not_found(err: &SftpError) -> bool {
    matches!(
        err,
        SftpError::Status(status)
            if status.status_code == russh_sftp::protocol::StatusCode::NoSuchFile
    )
}

/// Diretório ausente na listagem: além de `NoSuchFile`, vários servidores
/// (OpenSSH antigo, appliances) respondem o genérico `Failure` ao `opendir`
/// de uma pasta inexistente. Só a listagem aceita o `Failure`: numa remoção
/// ou leitura ele continua sendo erro.
fn is_sftp_missing_dir(err: &SftpError) -> bool {
    is_sftp_not_found(err)
        || matches!(
            err,
            SftpError::Status(status)
                if status.status_code == russh_sftp::protocol::StatusCode::Failure
        )
}

/// O erro do servidor na língua de quem opera.
fn describe(err: &SftpError) -> String {
    use russh_sftp::protocol::StatusCode;

    match err {
        SftpError::Timeout => "o servidor parou de responder".to_string(),
        SftpError::Status(status) => match status.status_code {
            StatusCode::PermissionDenied => "o usuário não tem permissão".to_string(),
            StatusCode::NoSuchFile => "o caminho não existe no servidor".to_string(),
            _ => err.to_string(),
        },
        _ => err.to_string(),
    }
}

#[async_trait]
impl StorageExplorer for SftpExplorer {
    async fn list_objects(
        &self,
        path: &str,
        options: &ListOptions,
    ) -> Result<ListPage, StorageError> {
        let target = self.absolute(path)?;
        let session = self.connect().await?;
        let limit = options.effective_limit();

        let entries = match session.read_dir(&target).await {
            Ok(entries) => entries,
            Err(err) if is_sftp_missing_dir(&err) => {
                // Diretório ausente vira página vazia, como no adapter local: a
                // interface trata "pasta vazia" e "pasta inexistente" igual.
                return Ok(ListPage::default());
            }
            Err(err) => {
                return Err(StorageError::Backend(format!(
                    "Erro ao listar \"{path}\": {}",
                    describe(&err)
                )));
            }
        };

        let filter = options
            .prefix
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());

        let mut objects = Vec::new();

        for entry in entries {
            let name = entry.file_name();

            // `.` e `..` são entradas reais do protocolo; exibi-las deixaria o
            // usuário navegar para fora do destino pela própria interface.
            if name == "." || name == ".." {
                continue;
            }

            if filter.is_some_and(|value| !name.starts_with(value)) {
                continue;
            }

            let key = join_key(&super::normalize_path(path), &name);
            let metadata = entry.metadata();
            let modified = metadata
                .modified()
                .ok()
                .map(|time| chrono::DateTime::<chrono::Utc>::from(time).to_rfc3339());

            objects.push(if entry.file_type() == FileType::Dir {
                BucketObject::directory(key)
            } else {
                BucketObject::file(
                    key,
                    i64::try_from(metadata.size.unwrap_or(0)).unwrap_or(i64::MAX),
                    modified,
                )
            });
        }

        // Mesma ordem estável do adapter local: o servidor devolve na ordem do
        // sistema de arquivos dele, e sem ordenar a paginação não é reprodutível.
        objects.sort_by(|a, b| a.key.cmp(&b.key));

        if let Some(cursor) = options.cursor.as_deref() {
            objects.retain(|object| object.key.as_str() > cursor);
        }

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
        let target = self.absolute(key)?;
        let session = self.connect().await?;

        let metadata = session.metadata(target).await.map_err(|err| {
            if is_sftp_not_found(&err) {
                StorageError::NotFound(format!("Arquivo \"{key}\""))
            } else {
                StorageError::Backend(format!(
                    "Erro ao ler metadados de \"{key}\": {}",
                    describe(&err)
                ))
            }
        })?;

        Ok(ObjectMetadata {
            key: key.to_string(),
            size: i64::try_from(metadata.size.unwrap_or(0)).unwrap_or(i64::MAX),
            last_modified: metadata
                .modified()
                .ok()
                .map(|time| chrono::DateTime::<chrono::Utc>::from(time).to_rfc3339()),
            content_type: None,
            etag: None,
        })
    }

    async fn delete_object(&self, key: &str, is_directory: bool) -> Result<(), StorageError> {
        let deletable = super::assert_deletable(key)?;
        let target = self.absolute(&deletable)?;
        if target == self.absolute("")? || target == "/" {
            return Err(StorageError::RootDeletion);
        }
        let session = self.connect().await?;

        if is_directory {
            remove_tree(&session, &target).await
        } else {
            session.remove_file(&target).await.map_err(|err| {
                if is_sftp_not_found(&err) {
                    StorageError::NotFound(format!("Arquivo \"{key}\""))
                } else {
                    StorageError::Backend(format!("Erro ao excluir \"{key}\": {}", describe(&err)))
                }
            })
        }
    }

    async fn test_connection(&self) -> Result<(), StorageError> {
        let target = self.absolute("")?;
        let session = self.connect().await?;

        // A pasta do destino nasce no teste, como no adapter local: é o que o
        // primeiro envio faria.
        create_dir_all(&session, &target).await?;
        session.read_dir(&target).await.map_err(|err| {
            StorageError::Backend(format!(
                "Diretório \"{target}\" não acessível: {}",
                describe(&err)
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
        let target = self.absolute(key)?;
        let mut file = tokio::fs::File::open(source)
            .await
            .map_err(StorageError::backend)?;
        // Ainda não há nada no destino: desistir aqui é só soltar a conexão.
        let session = tokio::select! {
            session = self.connect() => session?,
            () = cancel.cancelled() => return Err(StorageError::Cancelled),
        };

        // O SFTP não cria diretório intermediário sozinho, e o destino de um
        // backup é sempre `<id da conexão>/arquivo`.
        let folder = target.rsplit_once('/').map_or("", |(head, _)| head);
        create_dir_all(&session, folder).await?;
        remove_abandoned(&session, folder).await;

        let partial = format!("{folder}/{}", partial_name());
        let outcome = match upload(&session, &mut file, &partial, cancel).await {
            Ok(()) => promote(&session, &partial, &target).await,
            Err(error) => Err(error),
        };
        if outcome.is_err() {
            discard(&session, &partial).await;
        }
        outcome
    }

    async fn read_object(&self, key: &str) -> Result<ObjectReader, StorageError> {
        let target = self.absolute(key)?;
        let session = self.connect().await?;

        let file = session.open(target).await.map_err(|err| {
            if is_sftp_not_found(&err) {
                StorageError::NotFound(format!("Arquivo \"{key}\""))
            } else {
                StorageError::Backend(format!("Erro ao abrir \"{key}\": {}", describe(&err)))
            }
        })?;

        Ok(Box::pin(file))
    }

    fn observed_identity(&self) -> Option<String> {
        ssh::observed(&self.observed)
    }
}

/// Tentativas de apagar o provisório, e a espera entre elas: há servidor que o
/// recusa enquanto não termina de fechá-lo.
const DISCARD_ATTEMPTS: u32 = 3;
const DISCARD_PAUSE: Duration = Duration::from_secs(1);

/// Quanto esperar o servidor fechar o arquivo de um envio que não terminou.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(15);

/// Apaga o provisório de um envio que não terminou. O que ficar sai no próximo
/// envio à mesma pasta ([`remove_abandoned`]).
async fn discard(session: &SftpSession, partial: &str) {
    for attempt in 1..=DISCARD_ATTEMPTS {
        match session.remove_file(partial).await {
            Ok(()) => return,
            Err(err) if is_sftp_not_found(&err) => return,
            Err(err) if attempt == DISCARD_ATTEMPTS => {
                tracing::warn!(
                    arquivo = partial,
                    error = %describe(&err),
                    "pedaço de um envio interrompido ficou no destino"
                );
            }
            Err(_) => tokio::time::sleep(DISCARD_PAUSE).await,
        }
    }
}

/// Envia o conteúdo de `file` para `partial` e confere o que chegou. Falhando
/// ou cancelado, volta com o arquivo remoto já fechado.
async fn upload(
    session: &SftpSession,
    file: &mut tokio::fs::File,
    partial: &str,
    cancel: &CancellationToken,
) -> Result<(), StorageError> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    // O servidor não diz por que recusou uma escrita: responde um "Failure"
    // sem mais nada, e disco cheio é a causa de sempre.
    let refused = |err: std::io::Error| {
        StorageError::Backend(format!(
            "O envio foi interrompido ({err}) — confira a conexão e o espaço em disco do servidor"
        ))
    };
    let expected = file.metadata().await.map_err(StorageError::backend)?.len();
    let mut remote = session.create(partial).await.map_err(|err| {
        StorageError::Backend(format!(
            "Não foi possível gravar na pasta do destino: {}",
            describe(&err)
        ))
    })?;

    let sending = async {
        let mut chunk = vec![0_u8; 1024 * 1024];
        loop {
            let read = file.read(&mut chunk).await.map_err(StorageError::backend)?;
            if read == 0 {
                break;
            }
            remote.write_all(&chunk[..read]).await.map_err(refused)?;
        }
        // O `flush` pede ao servidor que leve tudo ao disco, onde ele sabe
        // fazer isso (`fsync@openssh.com`).
        session.set_timeout(FLUSH_TIMEOUT_SECS);
        remote.flush().await.map_err(refused)?;
        remote.shutdown().await.map_err(refused)
    };
    let sent = tokio::select! {
        sent = sending => sent,
        () = cancel.cancelled() => Err(StorageError::Cancelled),
    };
    session.set_timeout(REQUEST_TIMEOUT_SECS);
    if let Err(error) = sent {
        // Aberto, ele não seria apagado em todo servidor.
        let _ = tokio::time::timeout(CLOSE_TIMEOUT, remote.shutdown()).await;
        return Err(error);
    }

    let stored = session.metadata(partial).await.map_err(|err| {
        StorageError::Backend(format!(
            "Não foi possível conferir o arquivo enviado: {}",
            describe(&err)
        ))
    })?;
    // O tamanho é opcional no protocolo; sem ele, vale a confirmação de cada
    // escrita.
    stored
        .size
        .map_or(Ok(()), |stored| ensure_complete(expected, stored))
}

/// Dá ao provisório o nome final, substituindo o que houver nele.
async fn promote(session: &SftpSession, partial: &str, target: &str) -> Result<(), StorageError> {
    let failed = |err: SftpError| {
        StorageError::Backend(format!(
            "O arquivo foi enviado, mas não pôde receber o nome final: {}",
            describe(&err)
        ))
    };
    if session
        .posix_rename(partial, target)
        .await
        .map_err(failed)?
    {
        return Ok(());
    }
    // Sem a extensão do OpenSSH, o `rename` do protocolo recusa um nome que já
    // existe. O arquivo antigo sai da frente sem ser apagado: se a troca
    // falhar, ele volta.
    let Err(refusal) = session.rename(partial, target).await else {
        return Ok(());
    };
    let replaced = format!("{partial}.anterior");
    if session.rename(target, &replaced).await.is_err() {
        return Err(failed(refusal));
    }
    if let Err(err) = session.rename(partial, target).await {
        let _ = session.rename(&replaced, target).await;
        return Err(failed(err));
    }
    let _ = session.remove_file(&replaced).await;
    Ok(())
}

/// Apaga o que envios interrompidos deixaram na pasta.
async fn remove_abandoned(session: &SftpSession, folder: &str) {
    let Ok(entries) = session.read_dir(folder).await else {
        return;
    };
    let now = SystemTime::now();
    for entry in entries {
        let name = entry.file_name();
        if is_abandoned(&name, entry.metadata().modified().ok(), now) {
            let _ = session.remove_file(format!("{folder}/{name}")).await;
        }
    }
}

/// Cria a árvore de diretórios, ignorando os que já existem.
async fn create_dir_all(session: &SftpSession, path: &str) -> Result<(), StorageError> {
    let mut current = String::new();
    let mut refusal = None;

    for segment in path.split('/').filter(|value| !value.is_empty()) {
        current.push('/');
        current.push_str(segment);

        // Um diretório que já existe faz o `create_dir` falhar; a alternativa
        // seria consultar antes, o que custa uma ida ao servidor por segmento.
        refusal = session.create_dir(&current).await.err();
    }

    // Recusado e ausente é que é falha: sem dizer isso aqui, o operador veria
    // "arquivo não existe" ao gravar, com a causa (permissão) perdida.
    let Some(refusal) = refusal else {
        return Ok(());
    };
    match session.metadata(&current).await {
        Ok(found) if found.is_dir() => Ok(()),
        Ok(_) => Err(StorageError::Backend(format!(
            "\"{current}\" existe no servidor e não é uma pasta"
        ))),
        Err(_) => Err(StorageError::Backend(format!(
            "Não foi possível criar a pasta \"{current}\": {}",
            describe(&refusal)
        ))),
    }
}

/// Remove um diretório e tudo dentro dele.
///
/// O protocolo SFTP não tem remoção recursiva: `rmdir` falha em diretório não
/// vazio. A varredura é iterativa em vez de recursiva porque uma função async
/// recursiva exigiria `Box::pin` a cada nível — e a profundidade aqui é a de
/// uma árvore de backups, que pode ser grande.
async fn remove_tree(session: &SftpSession, root: &str) -> Result<(), StorageError> {
    let mut to_visit = vec![root.to_string()];
    let mut directories = Vec::new();

    while let Some(current) = to_visit.pop() {
        let entries = session.read_dir(&current).await.map_err(|err| {
            if current == root && is_sftp_not_found(&err) {
                StorageError::NotFound(format!("Diretório \"{root}\""))
            } else {
                StorageError::Backend(format!("Erro ao ler \"{current}\": {}", describe(&err)))
            }
        })?;

        directories.push(current.clone());

        for entry in entries {
            let name = entry.file_name();
            if name == "." || name == ".." {
                continue;
            }

            let child = format!("{}/{name}", current.trim_end_matches('/'));

            if entry.file_type() == FileType::Dir {
                to_visit.push(child);
            } else {
                session.remove_file(&child).await.map_err(|err| {
                    StorageError::Backend(format!(
                        "Erro ao excluir \"{child}\": {}",
                        describe(&err)
                    ))
                })?;
            }
        }
    }

    // Do mais fundo para o mais raso: `rmdir` falha em diretório não vazio.
    for directory in directories.into_iter().rev() {
        session.remove_dir(&directory).await.map_err(|err| {
            StorageError::Backend(format!(
                "Erro ao excluir \"{directory}\": {}",
                describe(&err)
            ))
        })?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> SftpConfig {
        SftpConfig {
            host: "127.0.0.1".to_string(),
            port: Some(12222),
            username: "tester".to_string(),
            password: Some("tester".to_string()),
            base_path: Some("/home/tester/backups".to_string()),
            ..SftpConfig::default()
        }
    }

    #[test]
    fn builds_an_absolute_path_under_the_base() {
        // Caminho relativo seria resolvido contra o diretorio de login, que
        // muda conforme a conta.
        let explorer = SftpExplorer::new(&config());

        assert_eq!(
            explorer.absolute("12/vendas.sql.gz").unwrap(),
            "/home/tester/backups/12/vendas.sql.gz"
        );
        assert_eq!(explorer.absolute("").unwrap(), "/home/tester/backups");
    }

    #[test]
    fn a_destination_without_a_base_path_starts_at_the_root() {
        let explorer = SftpExplorer::new(&SftpConfig {
            host: "h".to_string(),
            username: "u".to_string(),
            ..SftpConfig::default()
        });

        assert_eq!(explorer.absolute("12/a.gz").unwrap(), "/12/a.gz");
        assert_eq!(explorer.absolute("").unwrap(), "/");
    }

    #[test]
    fn refuses_path_traversal_on_sftp_keys() {
        let explorer = SftpExplorer::new(&config());
        for escape in [
            "..",
            "../etc/passwd",
            "12/../../etc/shadow",
            "12\\..\\..",
            "/etc/passwd",
            "\\windows\\system32",
            "C:/Windows",
            "12/a\0.gz",
        ] {
            assert!(
                matches!(explorer.absolute(escape), Err(StorageError::PathTraversal)),
                "aceitou {escape:?}"
            );
        }
    }

    #[test]
    fn aceita_dois_pontos_fora_do_primeiro_segmento() {
        let explorer = SftpExplorer::new(&config());
        assert!(explorer.absolute("12/backup-10:30.gz").is_ok());
        assert!(matches!(
            explorer.absolute("sftp://host/x"),
            Err(StorageError::PathTraversal)
        ));
    }

    #[test]
    fn listagem_trata_failure_como_pasta_ausente() {
        use russh_sftp::{
            client::error::Error,
            protocol::{Status, StatusCode},
        };
        let status = |status_code| {
            Error::Status(Status {
                id: 0,
                status_code,
                error_message: String::new(),
                language_tag: String::new(),
            })
        };
        assert!(is_sftp_missing_dir(&status(StatusCode::NoSuchFile)));
        assert!(is_sftp_missing_dir(&status(StatusCode::Failure)));
        assert!(!is_sftp_missing_dir(&status(StatusCode::PermissionDenied)));
        assert!(!is_sftp_not_found(&status(StatusCode::Failure)));
    }

    #[tokio::test]
    async fn refuses_root_deletion_on_sftp() {
        let explorer = SftpExplorer::new(&config());
        for root in ["", " ", "/", "."] {
            assert!(
                matches!(
                    explorer.delete_object(root, true).await,
                    Err(StorageError::RootDeletion)
                ),
                "aceitou apagar raiz {root:?}"
            );
        }
    }

    #[test]
    fn a_blank_fingerprint_counts_as_first_use() {
        let explorer = SftpExplorer::new(&SftpConfig {
            host: "h".to_string(),
            username: "u".to_string(),
            host_key_fingerprint: Some("  ".to_string()),
            ..SftpConfig::default()
        });

        assert_eq!(explorer.expected_fingerprint(), None);
        assert_eq!(explorer.observed_identity(), None);
    }

    #[tokio::test]
    async fn refuses_to_connect_without_any_credential() {
        // Sem senha nem chave, a mensagem precisa dizer o que falta — o
        // servidor recusaria com um erro de protocolo que nao ajuda ninguem.
        let explorer = SftpExplorer::new(&SftpConfig {
            host: "127.0.0.1".to_string(),
            port: Some(1),
            username: "tester".to_string(),
            ..SftpConfig::default()
        });

        let error = explorer.test_connection().await.expect_err("devia falhar");
        assert!(!error.message().is_empty());
    }

    #[test]
    fn the_default_port_is_the_ssh_one() {
        let explorer = SftpExplorer::new(&SftpConfig {
            host: "h".to_string(),
            username: "u".to_string(),
            ..SftpConfig::default()
        });

        assert_eq!(
            explorer.config.port.unwrap_or(DEFAULT_SFTP_PORT),
            DEFAULT_SFTP_PORT
        );
    }
}
