//! Adapter de armazenamento de objetos — S3, GCS e Azure.
//!
//! Os três são **um** arquivo porque, com o `opendal`, a diferença entre eles
//! é o mapa de configuração — o resto da lógica (listar com delimitador, montar
//! chave com prefixo, traduzir erro) é idêntica.
//!
//! ## A tradução da config é o que exige atenção
//!
//! Cada provider nomeia as mesmas coisas de forma diferente, e dois casos não
//! são um simples `rename`:
//!
//! - **Azure** guarda uma *connection string* (`AccountName=…;AccountKey=…`),
//!   e o `opendal` quer os campos separados. Daí [`parse_azure_connection_string`];
//! - **GCS** guarda o JSON da service account; o `opendal` aceita esse JSON no
//!   campo `credential`, mas em **base64**. Passar o JSON cru faz a autenticação
//!   falhar com uma mensagem que não menciona codificação nenhuma.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::LazyLock;
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine;
use futures::{StreamExt, TryStreamExt};
use opendal::layers::{RetryEvent, RetryLayer};
use opendal::{EntryMode, HttpTransporter, OperationContext, Operator};
use regex::Regex;
use tokio_util::sync::CancellationToken;

use super::config::{join_key, StorageConfig};
use super::http_deadline::DeadlineTransport;
use super::partial::ensure_complete;
use super::provider::StorageProvider;
use super::{
    BucketObject, ListOptions, ListPage, ObjectMetadata, ObjectReader, StorageError,
    StorageExplorer,
};

/// Teto do teste de conexão, com as repetições: quem testa está olhando a tela.
const TEST_TIMEOUT: Duration = Duration::from_secs(45);

/// Teto de cada passo da faxina de um envio que não terminou: o serviço fora do
/// ar não pode prender quem cancelou.
const ABORT_TIMEOUT: Duration = Duration::from_secs(30);

/// Tamanho de cada parte do envio, e o mínimo que o S3 aceita.
const MIN_PART_BYTES: u64 = 5 * 1024 * 1024;

/// O S3 aceita até 10.000 partes por objeto. A folga cobre o arredondamento.
const MAX_PARTS: u64 = 9_000;

pub struct CloudExplorer {
    operator: Operator,
    /// Prefixo configurado, já normalizado. Fica fora do `root` do `opendal`
    /// porque as chaves da API são **absolutas dentro do destino** — a
    /// interface exibe `dumps/12/x.gz`, e não `12/x.gz`.
    prefix: String,
    /// Descreve o destino nas mensagens de erro, sem revelar credencial.
    label: &'static str,
}

impl CloudExplorer {
    pub fn new(
        config: &StorageConfig,
        provider: Option<StorageProvider>,
    ) -> Result<Self, StorageError> {
        install_http_transport();

        // Construtor **tipado** (`from_iter::<services::S3>`), e não o
        // `via_iter("s3", …)` por nome de scheme. O segundo depende de um
        // registro global que só existe com a feature `auto-register-services`;
        // sem ela a chamada compila e falha em tempo de execução com "scheme is
        // not registered". Com o construtor tipado, é o compilador que garante
        // que o service está na build.
        let (operator, label) = match config {
            StorageConfig::S3(s3) => (
                Operator::from_iter::<opendal::services::S3>(s3_map(s3, provider)?)
                    .map_err(|err| invalid("S3", &err))?,
                "S3",
            ),
            StorageConfig::Gcs(gcs) => (
                Operator::from_iter::<opendal::services::Gcs>(gcs_map(gcs)?)
                    .map_err(|err| invalid("GCS", &err))?,
                "GCS",
            ),
            StorageConfig::AzureBlob(azure) => (
                Operator::from_iter::<opendal::services::Azblob>(azure_map(azure)?)
                    .map_err(|err| invalid("Azure Blob", &err))?,
                "Azure Blob",
            ),
            _ => return Err(StorageError::InvalidConfig),
        };

        Ok(Self {
            operator: resilient(operator),
            prefix: config.prefix(),
            label,
        })
    }

    /// Caminho absoluto no destino, com o prefixo aplicado.
    ///
    /// O `opendal` distingue diretório de arquivo pela **barra final**: sem ela
    /// um `list` de pasta devolve nada em vez de erro, que é o pior desfecho —
    /// a interface mostraria a pasta vazia.
    fn absolute(&self, key: &str, directory: bool) -> String {
        let joined = join_key(&self.prefix, key);

        if joined.is_empty() {
            return "/".to_string();
        }

        if directory {
            format!("{joined}/")
        } else {
            joined
        }
    }

    /// Converte um caminho do `opendal` de volta em chave relativa ao prefixo do destino.
    ///
    /// Sem retirar `self.prefix`, uma chave devolvida por `list_objects`
    /// (`dumps/12/a.gz`) receberia o prefixo de novo em `read_object`,
    /// `delete_object` e `next_cursor` (`dumps/dumps/12/a.gz`).
    fn to_key(&self, path: &str) -> String {
        let normalized = super::normalize_path(path);
        if !self.prefix.is_empty() && normalized == self.prefix {
            return String::new();
        }
        super::config::strip_prefix(&self.prefix, &normalized)
    }

    fn describe(&self, error: &opendal::Error) -> StorageError {
        describe(self.label, error)
    }

    /// Confere o que ficou no destino. Uma credencial que só grava não pode
    /// consultar o objeto: aí vale a confirmação do próprio envio.
    async fn verify(&self, key: &str, expected: u64) -> Result<(), StorageError> {
        match self.object_metadata(key).await {
            Ok(stored) => ensure_complete(expected, stored.size.unsigned_abs()),
            Err(StorageError::NotFound(_)) => Err(StorageError::Backend(format!(
                "{}: o serviço confirmou o envio, mas o arquivo não está lá",
                self.label
            ))),
            Err(error) => {
                tracing::warn!(%error, "não foi possível conferir o arquivo enviado");
                Ok(())
            }
        }
    }
}

impl CloudExplorer {
    /// Apaga o que um envio que não valeu pode ter deixado com o nome final.
    async fn discard(&self, key: &str) {
        match tokio::time::timeout(ABORT_TIMEOUT, self.delete_object(key, false)).await {
            Ok(Ok(()) | Err(StorageError::NotFound(_))) => {}
            Ok(Err(error)) => {
                tracing::warn!(key, %error, "cópia incompleta pode ter ficado no destino");
            }
            Err(_) => {
                tracing::warn!(
                    key,
                    "o destino não respondeu; uma cópia incompleta pode ter ficado lá"
                );
            }
        }
    }
}

#[async_trait]
impl StorageExplorer for CloudExplorer {
    async fn list_objects(
        &self,
        path: &str,
        options: &ListOptions,
    ) -> Result<ListPage, StorageError> {
        let limit = options.effective_limit();
        let target = self.absolute(path, true);
        let normalized_target = super::normalize_path(&target);

        let mut request = self.operator.lister_with(&target).recursive(false);
        let cursor = options.cursor.as_deref().filter(|value| !value.is_empty());

        // O cursor é a chave crua do último item. Onde o serviço sabe começar
        // dela, começa; o filtro abaixo vale para todos, porque o GCS devolve
        // de novo o próprio item e o Azure ignora o ponto de partida.
        let resumes = self.operator.info().capability().list_with_start_after;
        if let Some(cursor) = cursor.filter(|_| resumes) {
            request = request.start_after(cursor);
        }

        let mut lister = request.await.map_err(|err| self.describe(&err))?;

        let filter = options
            .prefix
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty());
        let mut page = SmallestKeys::new(limit);

        while let Some(entry) = lister.try_next().await.map_err(|err| self.describe(&err))? {
            let raw_path = entry.path();
            let normalized_entry = super::normalize_path(raw_path);
            let is_file = entry.metadata().mode() != EntryMode::DIR;

            // O próprio diretório consultado volta na lista em alguns
            // backends; incluí-lo faria a interface exibir uma pasta dentro
            // dela mesma.
            if normalized_entry.is_empty()
                || normalized_entry == normalized_target
                || cursor.is_some_and(|cursor| raw_path <= cursor)
            {
                continue;
            }

            let key = self.to_key(&normalized_entry);
            let name = super::leaf_name(&key);
            if !key.is_empty() && filter.is_none_or(|value| name.starts_with(value)) {
                let metadata = entry.metadata();
                let object = if is_file {
                    let mut file = BucketObject::file(
                        key,
                        i64::try_from(metadata.content_length()).unwrap_or(i64::MAX),
                        metadata.last_modified().map(|time| time.to_string()),
                    );
                    file.etag = metadata.etag().map(ToString::to_string);
                    file
                } else {
                    BucketObject::directory(key)
                };
                page.insert(raw_path.to_string(), object);
            }

            if is_file && page.is_settled_at(raw_path) {
                break;
            }
        }

        Ok(page.into_page())
    }

    async fn object_metadata(&self, key: &str) -> Result<ObjectMetadata, StorageError> {
        let metadata = self
            .operator
            .stat_with(&self.absolute(key, false))
            .await
            .map_err(|err| self.describe(&err))?;

        Ok(ObjectMetadata {
            key: key.to_string(),
            size: i64::try_from(metadata.content_length()).unwrap_or(i64::MAX),
            last_modified: metadata.last_modified().map(|time| time.to_string()),
            content_type: metadata.content_type().map(ToString::to_string),
            etag: metadata.etag().map(ToString::to_string),
        })
    }

    async fn delete_object(&self, key: &str, is_directory: bool) -> Result<(), StorageError> {
        let deletable = super::assert_deletable(key)?;
        let target = self.absolute(&deletable, is_directory);

        if is_directory {
            // `remove_all` apaga a árvore. Num bucket não existe "pasta": o que
            // some é todo objeto sob o prefixo, que é exatamente o que a
            // interface promete ao pedir a remoção de uma pasta.
            self.operator
                .delete_with(&target)
                .recursive(true)
                .await
                .map_err(|err| self.describe(&err))
        } else {
            self.operator
                .delete_with(&target)
                .await
                .map_err(|err| self.describe(&err))
        }
    }

    async fn test_connection(&self) -> Result<(), StorageError> {
        tokio::time::timeout(TEST_TIMEOUT, self.operator.check())
            .await
            .map_err(|_| StorageError::Backend(format!("{}: {UNREACHABLE}", self.label)))?
            .map_err(|err| self.describe(&err))
    }

    async fn put_file_until(
        &self,
        key: &str,
        source: &Path,
        cancel: &CancellationToken,
    ) -> Result<(), StorageError> {
        use tokio::io::AsyncReadExt;

        let mut file = tokio::fs::File::open(source)
            .await
            .map_err(StorageError::backend)?;
        let file_len = file.metadata().await.map_err(StorageError::backend)?.len();
        let buf_cap = part_bytes(file_len);

        let mut writer = self
            .operator
            .writer_with(&self.absolute(key, false))
            .await
            .map_err(|err| self.describe(&err))?;

        // Move o `Vec<u8>` lido direto para o writer (sem segunda cópia via
        // `.to_vec()`), e aborta o multipart upload se qualquer etapa falhar.
        let upload = async {
            loop {
                let mut chunk = Vec::with_capacity(buf_cap);
                let mut filled = 0;
                while filled < buf_cap {
                    let read = file
                        .read_buf(&mut chunk)
                        .await
                        .map_err(StorageError::backend)?;
                    if read == 0 {
                        break;
                    }
                    filled += read;
                }
                if chunk.is_empty() {
                    break;
                }
                if cancel.is_cancelled() {
                    return Err(StorageError::Cancelled);
                }
                writer
                    .write(chunk)
                    .await
                    .map_err(|err| self.describe(&err))?;
            }

            // `close` é o que finaliza o multipart upload. Sem ele o objeto não
            // aparece no bucket, e nenhum erro é levantado.
            if cancel.is_cancelled() {
                return Err(StorageError::Cancelled);
            }
            writer.close().await.map_err(|err| self.describe(&err))?;
            Ok(())
        };
        let upload_result = {
            tokio::pin!(upload);
            tokio::select! {
                result = &mut upload => result,
                // O pedido em curso termina antes: largar a criação do envio em
                // partes perderia o id dele, e ninguém mais o abortaria. O
                // próximo passo já vê o cancelamento e para.
                () = cancel.cancelled() => {
                    match tokio::time::timeout(ABORT_TIMEOUT, &mut upload).await {
                        Ok(Ok(())) => Ok(()),
                        Ok(Err(_)) | Err(_) => Err(StorageError::Cancelled),
                    }
                }
            }
        };

        if let Err(err) = upload_result {
            match tokio::time::timeout(ABORT_TIMEOUT, writer.abort()).await {
                Ok(Ok(())) => {}
                Ok(Err(abort)) => {
                    let error = self.describe(&abort);
                    tracing::warn!(key, %error, "partes de um envio interrompido podem ter ficado no destino");
                }
                Err(_) => {
                    tracing::warn!(key, "o destino não respondeu ao abortar o envio; partes dele podem ter ficado lá");
                }
            }
            if matches!(err, StorageError::Cancelled) {
                // A conclusão pode ter sido largada a caminho.
                self.discard(key).await;
            }
            return Err(err);
        }

        let verified = self.verify(key, file_len).await;
        if verified.is_err() {
            // Truncado e com o nome de uma cópia, seria tomado por uma.
            self.discard(key).await;
        }
        verified
    }

    async fn read_object(&self, key: &str) -> Result<ObjectReader, StorageError> {
        let reader = self
            .operator
            .reader_with(&self.absolute(key, false))
            .await
            .map_err(|err| self.describe(&err))?;

        let label = self.label;
        let mut stream = reader
            .into_stream(..)
            .await
            .map_err(|err| self.describe(&err))?
            .map_err(move |err| describe(label, &err));
        // A requisição só sai na primeira leitura. Fazê-la aqui devolve o
        // "não encontrado" como erro da abertura, e não no meio do download.
        let first = stream.try_next().await?;
        let stream = futures::stream::iter(first.map(Ok))
            .chain(stream)
            .map_err(std::io::Error::other);

        Ok(Box::pin(tokio_util::io::StreamReader::new(stream)))
    }
}

/// Garante o transporte HTTP (reqwest) padrão do `opendal` no processo.
///
/// Desde o 0.59 o transporte não vem embutido: quem o instala é o ctor da
/// feature `auto-register-services`, desligada aqui (`default-features =
/// false`, pelo mesmo motivo do construtor tipado acima). Sem esta chamada
/// todo service HTTP falha já na primeira requisição com `ConfigInvalid`
/// ("call HttpTransporter::install_default before using HTTP services") — que
/// chega ao operador como "confira bucket, região e endpoint", mesmo com os
/// dados corretos.
///
/// Fica no adapter, e não no `after_context`, porque é requisito do `opendal`:
/// quem usa um [`StorageExplorer`] não precisa saber disso, e vale em todo
/// processo (servidor, `task`, testes de unidade). A chamada é idempotente
/// (*first-wins* no transporte, `Once` no registro), então repeti-la a cada
/// destino montado custa só uma checagem atômica.
fn install_http_transport() {
    opendal::install_default();
}

/// Prazo em cada requisição e nova tentativa no que é passageiro.
///
/// Sem repetir, um soluço da rede na última parte joga fora horas de envio.
fn resilient(operator: Operator) -> Operator {
    let transport = DeadlineTransport::new(HttpTransporter::default());
    operator
        .with_context(OperationContext::new().with_http_transport(HttpTransporter::new(transport)))
        .layer(
            RetryLayer::new()
                .with_max_times(3)
                .with_max_delay(Duration::from_secs(5))
                .with_jitter()
                .with_notify(|event: RetryEvent<'_>| {
                    tracing::debug!(
                        error = %without_queries(&event.err.to_string()),
                        "repetindo a operação no armazenamento de objetos"
                    );
                }),
        )
}

/// Tamanho de cada parte de um envio de `file_len` bytes.
///
/// Todas têm o mesmo tamanho (o R2 exige), e ele cresce com o arquivo: com
/// partes fixas de 5 MiB, um dump de 50 GB passaria do limite de partes depois
/// de enviar quase tudo.
fn part_bytes(file_len: u64) -> usize {
    let size = file_len
        .clamp(4096, MIN_PART_BYTES)
        .max(file_len.div_ceil(MAX_PARTS));
    usize::try_from(size).unwrap_or(usize::MAX)
}

/// As menores chaves de uma listagem, em ordem.
///
/// Os serviços paginam em ordem de chave, mas **dentro** de cada página o
/// `opendal` entrega primeiro as pastas e depois os arquivos. Cortar no meio
/// dela e continuar da última chave vista escondia os arquivos que vinham
/// antes, na ordem, das pastas já mostradas — e repetia as pastas que vinham
/// depois.
struct SmallestKeys {
    limit: usize,
    /// Até `limit + 1` itens: o excedente é o que prova que há mais.
    items: BTreeMap<String, BucketObject>,
}

impl SmallestKeys {
    const fn new(limit: usize) -> Self {
        Self {
            limit,
            items: BTreeMap::new(),
        }
    }

    fn insert(&mut self, path: String, object: BucketObject) {
        self.items.insert(path, object);
        if self.items.len() > self.limit + 1 {
            self.items.pop_last();
        }
    }

    /// Lido o arquivo `path`, nada do que falta ler pode entrar nesta página?
    ///
    /// Depois de um arquivo só vêm arquivos maiores que ele ou páginas
    /// seguintes, cujas chaves são todas maiores. Depois de uma pasta ainda
    /// podem vir arquivos menores, e por isso só arquivo decide.
    fn is_settled_at(&self, path: &str) -> bool {
        self.items.len() > self.limit
            && self
                .items
                .last_key_value()
                .is_some_and(|(last, _)| last.as_str() <= path)
    }

    fn into_page(mut self) -> ListPage {
        let is_truncated = self.items.len() > self.limit;
        if is_truncated {
            self.items.pop_last();
        }
        ListPage {
            next_cursor: self
                .items
                .last_key_value()
                .filter(|_| is_truncated)
                .map(|(path, _)| path.clone()),
            objects: self.items.into_values().collect(),
            is_truncated,
        }
    }
}

fn describe(label: &str, error: &opendal::Error) -> StorageError {
    let text = without_queries(&error.to_string());
    let reason = known_reason(&text);
    // Um bucket que não existe também responde 404. Tratá-lo como "o
    // objeto não existe" faria a retenção dar por apagado o que ela não
    // alcançou.
    if error.kind() == opendal::ErrorKind::NotFound && reason.is_none() {
        return StorageError::NotFound(format!("Arquivo em {label}"));
    }
    tracing::warn!(error = %text, "falha no armazenamento de objetos");
    let message = reason.map_or_else(|| friendly(error, &text), ToString::to_string);
    StorageError::Backend(format!("{label}: {message}"))
}

static URL_QUERY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(https?://[^\s?"',]+)\?[^\s"',]*"#).expect("regex de URL"));

/// O texto sem a query das URLs: é nela que viaja a assinatura SAS do Azure, e
/// o erro do `opendal` traz a URL inteira.
fn without_queries(text: &str) -> String {
    URL_QUERY.replace_all(text, "$1").into_owned()
}

const UNREACHABLE: &str = "não foi possível falar com o serviço — confira o endpoint e se este \
                           servidor alcança a internet";

/// O que o próprio serviço disse, pelo código do erro. A primeira que aparecer
/// no texto vale: são respostas que o `opendal` junta num mesmo tipo e que
/// pedem ações diferentes de quem opera.
const REASONS: [(&str, &str); 14] = [
    (
        "NoSuchBucket",
        "o bucket não existe — confira o nome e a região",
    ),
    (
        "The specified bucket does not exist",
        "o bucket não existe — confira o nome",
    ),
    (
        "ContainerNotFound",
        "o container não existe — confira o nome",
    ),
    (
        "InvalidAccessKeyId",
        "o serviço não reconhece o Access Key ID informado",
    ),
    (
        "SignatureDoesNotMatch",
        "a Secret Access Key não confere com o Access Key ID",
    ),
    ("RequestTimeTooSkewed", CLOCK),
    ("RequestExpired", CLOCK),
    ("invalid_grant", CLOCK_OR_KEY),
    ("AuthorizationHeaderMalformed", REGION),
    ("PermanentRedirect", REGION),
    ("IllegalLocationConstraintException", REGION),
    ("XMinioStorageFull", FULL),
    ("QuotaExceeded", FULL),
    ("InsufficientStorage", FULL),
];
const CLOCK: &str = "o relógio deste servidor está errado — acerte a data e a hora dele";
const CLOCK_OR_KEY: &str =
    "a conta de serviço foi recusada — confira o JSON e a data e a hora deste servidor";
const REGION: &str = "o bucket fica em outra região — corrija a região do destino";
const FULL: &str = "o armazenamento está sem espaço";

fn known_reason(text: &str) -> Option<&'static str> {
    REASONS
        .iter()
        .find(|(code, _)| text.contains(code))
        .map(|(_, reason)| *reason)
}

/// O que dizer ao operador sobre uma falha do `opendal`.
///
/// O texto cru do `opendal` carrega a operação, a URL inteira (duas vezes) e a
/// cadeia de causas — um parágrafo que, no cartão do armazenamento, esconde o
/// que interessa. Os casos que o operador resolve sozinho viram uma frase com
/// a ação; o resto mantém o começo da mensagem original, que é onde o serviço
/// diz o que recusou. O texto completo vai para o log.
fn friendly(error: &opendal::Error, text: &str) -> String {
    match error.kind() {
        opendal::ErrorKind::PermissionDenied => {
            "acesso negado — confira a chave de acesso e as permissões do bucket".to_string()
        }
        opendal::ErrorKind::ConfigInvalid => {
            "o serviço recusou a configuração — confira bucket, região e endpoint".to_string()
        }
        opendal::ErrorKind::RateLimited => {
            "o serviço pediu para esperar (limite de requisições); tente de novo em instantes"
                .to_string()
        }
        opendal::ErrorKind::Unexpected if error.is_temporary() => UNREACHABLE.to_string(),
        _ => crate::shared::text::truncate_chars(text, 160),
    }
}

fn invalid(label: &str, error: &opendal::Error) -> StorageError {
    StorageError::Backend(format!("Configuração de {label} inválida: {error}"))
}

/// Mapa de configuração do S3 e compatíveis.
fn s3_map(
    config: &super::config::S3Config,
    provider: Option<StorageProvider>,
) -> Result<HashMap<String, String>, StorageError> {
    if config.bucket.trim().is_empty() {
        return Err(StorageError::InvalidConfig);
    }

    let mut map = HashMap::from([
        ("bucket".to_string(), config.bucket.trim().to_string()),
        (
            "region".to_string(),
            super::config::resolve_s3_region(config, provider),
        ),
        (
            "access_key_id".to_string(),
            config.access_key_id.trim().to_string(),
        ),
        (
            "secret_access_key".to_string(),
            // Colada com uma quebra de linha no fim, a chave assina errado e
            // o serviço responde como se ela não conferisse.
            config
                .secret_access_key
                .as_deref()
                .unwrap_or_default()
                .trim()
                .to_string(),
        ),
    ]);

    if let Some(endpoint) = config
        .endpoint
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        map.insert("endpoint".to_string(), endpoint.to_string());
        // MinIO e R2 não têm DNS por bucket: sem o path style, a requisição vai
        // para `https://meu-bucket.localhost:9000` e nem resolve.
        map.insert("enable_virtual_host_style".to_string(), "false".to_string());
    }

    if config.force_path_style == Some(false) {
        map.insert("enable_virtual_host_style".to_string(), "true".to_string());
    }

    Ok(map)
}

fn gcs_map(config: &super::config::GcsConfig) -> Result<HashMap<String, String>, StorageError> {
    if config.bucket.trim().is_empty() {
        return Err(StorageError::InvalidConfig);
    }

    let mut map = HashMap::from([("bucket".to_string(), config.bucket.trim().to_string())]);

    if let Some(credentials) = config
        .credentials_json
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        // O `opendal` espera o JSON da service account em base64. Passá-lo cru
        // faz a autenticação falhar com uma mensagem que não menciona
        // codificação nenhuma — meia hora de diagnóstico por um detalhe.
        map.insert(
            "credential".to_string(),
            base64::engine::general_purpose::STANDARD.encode(credentials),
        );
    }

    Ok(map)
}

fn azure_map(config: &super::config::AzureConfig) -> Result<HashMap<String, String>, StorageError> {
    if config.container.trim().is_empty() {
        return Err(StorageError::InvalidConfig);
    }

    let parsed =
        parse_azure_connection_string(config.connection_string.as_deref().unwrap_or_default());

    let mut map = HashMap::from([("container".to_string(), config.container.trim().to_string())]);

    if let Some(account) = parsed.account_name {
        map.insert(
            "endpoint".to_string(),
            parsed
                .endpoint
                .unwrap_or_else(|| format!("https://{account}.blob.core.windows.net")),
        );
        map.insert("account_name".to_string(), account);
    } else if let Some(endpoint) = parsed.endpoint {
        map.insert("endpoint".to_string(), endpoint);
    }

    if let Some(key) = parsed.account_key {
        map.insert("account_key".to_string(), key);
    }

    if let Some(token) = parsed.sas_token {
        map.insert("sas_token".to_string(), token);
    }

    Ok(map)
}

/// Campos extraídos de uma connection string do Azure.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct AzureConnection {
    pub account_name: Option<String>,
    pub account_key: Option<String>,
    pub endpoint: Option<String>,
    pub sas_token: Option<String>,
}

/// Quebra `AccountName=…;AccountKey=…;EndpointSuffix=…` nos campos que o
/// `opendal` pede.
///
/// As chaves são comparadas sem diferenciar caixa porque o portal do Azure gera
/// `AccountName` e a CLI gera `accountname` — e uma comparação sensível a caixa
/// aceitaria uma e recusaria a outra, sem nenhum erro que apontasse para isso.
///
/// O valor **não** é cortado no primeiro `=`: uma `AccountKey` em base64
/// termina em `=` de padding, e cortar ali produziria uma chave inválida.
#[must_use]
pub fn parse_azure_connection_string(raw: &str) -> AzureConnection {
    let mut parsed = AzureConnection::default();
    let mut protocol = None;
    let mut suffix = None;

    for part in raw.split(';') {
        let Some((key, value)) = part.split_once('=') else {
            continue;
        };

        let value = value.trim().to_string();
        if value.is_empty() {
            continue;
        }

        match key.trim().to_ascii_lowercase().as_str() {
            "accountname" => parsed.account_name = Some(value),
            "accountkey" => parsed.account_key = Some(value),
            "blobendpoint" => parsed.endpoint = Some(value),
            "sharedaccesssignature" => parsed.sas_token = Some(value),
            "defaultendpointsprotocol" => protocol = Some(value),
            "endpointsuffix" => suffix = Some(value),
            _ => {}
        }
    }

    // `BlobEndpoint` explícito ganha; senão o endpoint é montado a partir do
    // protocolo, da conta e do sufixo, como o SDK oficial faz.
    if parsed.endpoint.is_none() {
        if let (Some(account), Some(suffix)) = (parsed.account_name.as_ref(), suffix) {
            let protocol = protocol.unwrap_or_else(|| "https".to_string());
            parsed.endpoint = Some(format!("{protocol}://{account}.blob.{suffix}"));
        }
    }

    parsed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::config::{AzureConfig, GcsConfig, S3Config};

    #[test]
    fn minio_disables_virtual_host_style() {
        // Sem isto a requisicao vai para `https://meu-bucket.localhost:9000`,
        // que nem resolve.
        let map = s3_map(
            &S3Config {
                bucket: "backups".to_string(),
                endpoint: Some("http://127.0.0.1:19000".to_string()),
                access_key_id: "k".to_string(),
                secret_access_key: Some("s".to_string()),
                ..S3Config::default()
            },
            Some(StorageProvider::Minio),
        )
        .expect("mapa");

        assert_eq!(
            map.get("enable_virtual_host_style").map(String::as_str),
            Some("false")
        );
        assert_eq!(
            map.get("endpoint").map(String::as_str),
            Some("http://127.0.0.1:19000")
        );
        assert_eq!(map.get("region").map(String::as_str), Some("us-east-1"));
    }

    #[test]
    fn aws_without_an_endpoint_keeps_the_default_addressing() {
        let map = s3_map(
            &S3Config {
                bucket: "backups".to_string(),
                region: Some("sa-east-1".to_string()),
                ..S3Config::default()
            },
            Some(StorageProvider::AwsS3),
        )
        .expect("mapa");

        assert!(!map.contains_key("endpoint"));
        assert!(!map.contains_key("enable_virtual_host_style"));
        assert_eq!(map.get("region").map(String::as_str), Some("sa-east-1"));
    }

    #[test]
    fn a_bucketless_config_is_refused_before_reaching_the_network() {
        assert!(matches!(
            s3_map(&S3Config::default(), None),
            Err(StorageError::InvalidConfig)
        ));
        assert!(matches!(
            gcs_map(&GcsConfig::default()),
            Err(StorageError::InvalidConfig)
        ));
        assert!(matches!(
            azure_map(&AzureConfig::default()),
            Err(StorageError::InvalidConfig)
        ));
    }

    #[test]
    fn the_gcs_service_account_is_encoded_in_base64() {
        // Passar o JSON cru faz a autenticacao falhar com uma mensagem que nao
        // menciona codificacao nenhuma.
        let json = r#"{"type":"service_account","project_id":"x"}"#;
        let map = gcs_map(&GcsConfig {
            bucket: "backups".to_string(),
            credentials_json: Some(json.to_string()),
            ..GcsConfig::default()
        })
        .expect("mapa");

        let encoded = map.get("credential").expect("credencial");
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .expect("base64 valido");

        assert_eq!(String::from_utf8(decoded).expect("utf-8"), json);
    }

    #[test]
    fn gcs_without_credentials_omits_the_field() {
        // Deixar `credential` vazio faria o `opendal` tentar autenticar com uma
        // string vazia em vez de cair no fluxo de credencial de ambiente.
        let map = gcs_map(&GcsConfig {
            bucket: "backups".to_string(),
            credentials_json: Some("   ".to_string()),
            ..GcsConfig::default()
        })
        .expect("mapa");

        assert!(!map.contains_key("credential"));
    }

    #[test]
    fn splits_an_azure_connection_string() {
        let parsed = parse_azure_connection_string(
            "DefaultEndpointsProtocol=https;AccountName=conta;AccountKey=c2VncmVkbw==;EndpointSuffix=core.windows.net",
        );

        assert_eq!(parsed.account_name.as_deref(), Some("conta"));
        // A chave termina em `=` de padding: cortar no primeiro `=` produziria
        // uma credencial invalida.
        assert_eq!(parsed.account_key.as_deref(), Some("c2VncmVkbw=="));
        assert_eq!(
            parsed.endpoint.as_deref(),
            Some("https://conta.blob.core.windows.net")
        );
    }

    #[test]
    fn the_connection_string_keys_are_case_insensitive() {
        // O portal do Azure gera `AccountName`; a CLI gera `accountname`.
        let parsed = parse_azure_connection_string("accountname=conta;accountkey=abc");

        assert_eq!(parsed.account_name.as_deref(), Some("conta"));
        assert_eq!(parsed.account_key.as_deref(), Some("abc"));
    }

    #[test]
    fn an_explicit_blob_endpoint_wins_over_the_suffix() {
        let parsed = parse_azure_connection_string(
            "AccountName=conta;BlobEndpoint=http://127.0.0.1:10000/conta;EndpointSuffix=core.windows.net",
        );

        assert_eq!(
            parsed.endpoint.as_deref(),
            Some("http://127.0.0.1:10000/conta")
        );
    }

    #[test]
    fn a_garbage_connection_string_yields_nothing_instead_of_panicking() {
        // A config vem do banco e pode estar corrompida.
        let parsed = parse_azure_connection_string("isso;nao;e;uma;connection;string");
        assert_eq!(parsed, AzureConnection::default());
    }

    #[test]
    fn the_azure_map_carries_the_account_and_the_key() {
        let map = azure_map(&AzureConfig {
            connection_string: Some(
                "DefaultEndpointsProtocol=https;AccountName=conta;AccountKey=abc;EndpointSuffix=core.windows.net"
                    .to_string(),
            ),
            container: "backups".to_string(),
            prefix: None,
        })
        .expect("mapa");

        assert_eq!(map.get("container").map(String::as_str), Some("backups"));
        assert_eq!(map.get("account_name").map(String::as_str), Some("conta"));
        assert_eq!(map.get("account_key").map(String::as_str), Some("abc"));
    }

    #[test]
    fn the_explorer_refuses_a_config_of_another_family() {
        // O enum ja' impede na origem; o `_ =>` existe para o dia em que um
        // provider novo entrar sem passar pela fabrica.
        let sftp = StorageConfig::Sftp(crate::storage::config::SftpConfig::default());
        assert!(matches!(
            CloudExplorer::new(&sftp, None),
            Err(StorageError::InvalidConfig)
        ));
    }

    #[tokio::test]
    async fn an_unreachable_endpoint_is_not_reported_as_an_invalid_config() {
        // Regressão: sem o transporte HTTP instalado, o `opendal` recusava
        // toda requisição com `ConfigInvalid` antes de sair do processo, e o
        // operador via "confira bucket, região e endpoint" com dados corretos.
        // A porta 1 recusa a conexão: o erro tem de ser de rede.
        let explorer = CloudExplorer::new(
            &StorageConfig::S3(S3Config {
                bucket: "backups".to_string(),
                endpoint: Some("http://127.0.0.1:1".to_string()),
                access_key_id: "chave".to_string(),
                secret_access_key: Some("segredo".to_string()),
                ..S3Config::default()
            }),
            Some(StorageProvider::CloudflareR2),
        )
        .expect("adapter");

        let error = explorer
            .test_connection()
            .await
            .expect_err("a porta 1 não aceita conexão");

        assert!(
            !error.to_string().contains("recusou a configuração"),
            "falha de rede reportada como configuração inválida: {error}"
        );
    }

    #[test]
    fn a_directory_path_keeps_its_trailing_slash() {
        // O `opendal` distingue pasta de arquivo pela barra final; sem ela o
        // `list` devolve nada em vez de erro, e a interface mostra a pasta
        // vazia.
        let explorer = CloudExplorer::new(
            &StorageConfig::S3(S3Config {
                bucket: "backups".to_string(),
                prefix: Some("dumps".to_string()),
                ..S3Config::default()
            }),
            Some(StorageProvider::AwsS3),
        )
        .expect("adapter");

        assert_eq!(explorer.absolute("12", true), "dumps/12/");
        assert_eq!(explorer.absolute("12/a.gz", false), "dumps/12/a.gz");
        // A raiz do destino com prefixo vazio precisa de um caminho valido.
        assert_eq!(explorer.absolute("", false), "dumps");
    }

    #[test]
    fn the_root_of_a_prefixless_destination_is_a_slash() {
        let explorer = CloudExplorer::new(
            &StorageConfig::S3(S3Config {
                bucket: "backups".to_string(),
                ..S3Config::default()
            }),
            None,
        )
        .expect("adapter");

        assert_eq!(explorer.absolute("", true), "/");
    }

    fn page_of(limit: usize, order: &[&str]) -> (ListPage, usize) {
        let mut page = SmallestKeys::new(limit);
        for (read, path) in order.iter().enumerate() {
            let is_file = !path.ends_with('/');
            let object = if is_file {
                BucketObject::file(*path, 1, None)
            } else {
                BucketObject::directory(*path)
            };
            page.insert((*path).to_string(), object);
            if is_file && page.is_settled_at(path) {
                return (page.into_page(), read + 1);
            }
        }
        (page.into_page(), order.len())
    }

    #[test]
    fn a_pagina_sai_em_ordem_mesmo_com_as_pastas_na_frente() {
        // A ordem em que o `opendal` entrega uma página do S3.
        let (page, _) = page_of(2, &["m/", "z/", "a", "b", "n"]);
        let keys: Vec<&str> = page.objects.iter().map(|o| o.key.as_str()).collect();
        assert_eq!(keys, vec!["a", "b"]);
        assert_eq!(page.next_cursor.as_deref(), Some("b"));

        // Só arquivos: para de ler assim que a página está decidida.
        let (page, read) = page_of(2, &["a", "b", "c", "d", "e"]);
        assert_eq!(page.objects.len(), 2);
        assert_eq!(read, 3);

        let (page, _) = page_of(5, &["m/", "a"]);
        assert_eq!(page.objects.len(), 2);
        assert!(!page.is_truncated && page.next_cursor.is_none());
    }

    #[test]
    fn as_partes_crescem_com_o_arquivo() {
        assert_eq!(part_bytes(0), 4096);
        assert_eq!(part_bytes(MIN_PART_BYTES * 3), MIN_PART_BYTES as usize);
        let huge = 2 * 1024 * 1024 * 1024 * 1024_u64;
        assert!(huge.div_ceil(part_bytes(huge) as u64) <= 10_000);
    }

    #[test]
    fn a_assinatura_da_url_nao_vai_para_o_log_nem_para_a_tela() {
        let raw = "send http request, context: { url: https://c.blob.core.windows.net/x?sv=1&sig=SEGREDO, called: y }";
        let clean = without_queries(raw);
        assert!(!clean.contains("SEGREDO"), "{clean}");
        assert!(clean.contains("windows.net/x, called: y"), "{clean}");
    }

    #[test]
    fn o_bucket_que_nao_existe_nao_e_um_arquivo_ausente() {
        let explorer = CloudExplorer::new(
            &StorageConfig::S3(S3Config {
                bucket: "backups".to_string(),
                ..S3Config::default()
            }),
            None,
        )
        .expect("adapter");
        let not_found = |text: &str| {
            explorer.describe(&opendal::Error::new(opendal::ErrorKind::NotFound, text))
        };

        assert!(matches!(not_found("NoSuchKey"), StorageError::NotFound(_)));
        for code in ["ContainerNotFound", "The specified bucket does not exist."] {
            assert!(
                matches!(not_found(code), StorageError::Backend(_)),
                "a retenção daria a cópia por apagada: {code}"
            );
        }
    }

    #[test]
    fn to_key_strips_destination_prefix_to_prevent_double_prefixing() {
        let explorer = CloudExplorer::new(
            &StorageConfig::S3(S3Config {
                bucket: "backups".to_string(),
                prefix: Some("dumps".to_string()),
                ..S3Config::default()
            }),
            Some(StorageProvider::AwsS3),
        )
        .expect("adapter");

        let key = explorer.to_key("dumps/12/a.gz");
        assert_eq!(key, "12/a.gz");
        assert_eq!(explorer.absolute(&key, false), "dumps/12/a.gz");
        assert_eq!(explorer.to_key("dumps/"), "");
    }
}
