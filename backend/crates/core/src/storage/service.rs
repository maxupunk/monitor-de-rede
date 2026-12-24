//! Cadastro dos armazenamentos.
//!
//! A credencial vive cifrada em `config_encrypted` (XChaCha20, a mesma
//! `ENCRYPTION_KEY` das chaves da VPN) e só é decifrada para montar o adapter.
//! A tela nunca a recebe de volta: ver [`StorageConfig::redacted`].

use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, EntityTrait, PaginatorTrait, QueryFilter,
    QueryOrder, QuerySelect, Set,
};
use tokio::io::AsyncReadExt;
use tokio_util::sync::CancellationToken;

use super::{
    config::{S3Config, StorageConfig},
    explorer_for, local_root, StorageError, StorageExplorer, StorageProvider,
};
use crate::{
    models::{database_backups, storage_destinations},
    shared::{
        crypto,
        errors::{AppError, AppResult},
    },
};

/// O que o formulário envia para criar ou editar um destino.
#[derive(Debug, Clone)]
pub struct StorageInput {
    pub name: String,
    pub provider: StorageProvider,
    pub config: StorageConfig,
}

/// Um armazenamento com a config já decifrada.
pub struct Destination {
    pub row: storage_destinations::Model,
    pub provider: StorageProvider,
    pub config: StorageConfig,
}

impl Destination {
    /// Adapter que fala com este destino.
    ///
    /// # Errors
    ///
    /// Config que o adapter recusa.
    pub fn explorer(&self) -> AppResult<Box<dyn StorageExplorer>> {
        Ok(explorer_for(&self.config, self.provider, &local_root())?)
    }
}

/// Lê e decifra uma linha.
///
/// # Errors
///
/// Provider desconhecido, ou config que não decifra (a `ENCRYPTION_KEY` mudou)
/// ou não casa com o formato esperado.
pub fn open(row: storage_destinations::Model) -> AppResult<Destination> {
    let provider = StorageProvider::parse(&row.provider)?;
    let plain = crypto::decrypt(&row.config_encrypted).map_err(|_| {
        AppError::business_rule(format!(
            "Não foi possível ler a credencial de \"{}\" — a ENCRYPTION_KEY mudou desde o cadastro? \
             Edite o armazenamento e informe a credencial de novo.",
            row.name
        ))
    })?;
    let config: StorageConfig = serde_json::from_str(&plain)
        .map_err(|err| AppError::Internal(anyhow::anyhow!("config de armazenamento: {err}")))?;
    Ok(Destination {
        row,
        provider,
        config,
    })
}

/// Todos os armazenamentos, por nome.
///
/// # Errors
///
/// Erro do banco.
pub async fn list<C: ConnectionTrait>(db: &C) -> AppResult<Vec<storage_destinations::Model>> {
    Ok(storage_destinations::Entity::find()
        .order_by_asc(storage_destinations::Column::Name)
        .all(db)
        .await?)
}

/// Um armazenamento pelo id.
///
/// # Errors
///
/// `404` quando não existe.
pub async fn find<C: ConnectionTrait>(db: &C, id: i64) -> AppResult<storage_destinations::Model> {
    storage_destinations::Entity::find_by_id(id)
        .one(db)
        .await?
        .ok_or_else(|| AppError::not_found("Armazenamento não encontrado"))
}

/// Um armazenamento pelo id, já decifrado.
///
/// # Errors
///
/// `404` quando não existe; ver [`open`].
pub async fn load<C: ConnectionTrait>(db: &C, id: i64) -> AppResult<Destination> {
    open(find(db, id).await?)
}

/// A config gravada, ou `None` quando a credencial não pode mais ser lida.
///
/// Ler sem falhar é o que permite consertar: quem edita um destino ilegível
/// está justamente reinformando a credencial.
#[must_use]
pub fn readable_config(row: &storage_destinations::Model) -> Option<StorageConfig> {
    open(row.clone()).ok().map(|destination| destination.config)
}

/// Cadastra um armazenamento.
///
/// # Errors
///
/// Validação do formulário ou nome repetido.
pub async fn create<C: ConnectionTrait>(
    db: &C,
    input: StorageInput,
) -> AppResult<storage_destinations::Model> {
    let input = normalize(input)?;
    ensure_unique_name(db, &input.name, None).await?;

    let name_for_conflict = input.name.clone();
    let row = storage_destinations::ActiveModel {
        name: Set(input.name),
        provider: Set(input.provider.as_str().to_string()),
        config_encrypted: Set(seal(&input.config)?),
        ..Default::default()
    }
    .insert(db)
    .await
    .map_err(|err| map_unique_name_error(err, &name_for_conflict))?;
    Ok(row)
}

/// Edita um armazenamento. Segredo em branco mantém o gravado.
///
/// # Errors
///
/// `404`, validação do formulário, nome repetido ou mudança de lugar que
/// deixaria as cópias dos bancos para trás.
pub async fn update<C: ConnectionTrait>(
    db: &C,
    id: i64,
    mut input: StorageInput,
) -> AppResult<storage_destinations::Model> {
    let current = find(db, id).await?;
    let stored = readable_config(&current);
    if let Some(stored) = &stored {
        inherit_secrets(&mut input.config, stored)?;
    }
    let input = normalize(input)?;
    ensure_unique_name(db, &input.name, Some(id)).await?;
    if stored.is_some_and(|stored| stored.location() != input.config.location()) {
        ensure_copies_followed(db, id, &input).await?;
    }

    let name_for_conflict = input.name.clone();
    let mut row: storage_destinations::ActiveModel = current.into();
    row.name = Set(input.name);
    row.provider = Set(input.provider.as_str().to_string());
    row.config_encrypted = Set(seal(&input.config)?);
    row.update(db)
        .await
        .map_err(|err| map_unique_name_error(err, &name_for_conflict))
}

/// Completa a config do formulário com os segredos gravados.
fn inherit_secrets(config: &mut StorageConfig, stored: &StorageConfig) -> AppResult<()> {
    let had_password = |config: &StorageConfig| matches!(config, StorageConfig::Sftp(sftp) if sftp.password.is_some());
    config.keep_secrets_from(stored);
    let StorageConfig::Sftp(sftp) = &*config else {
        return Ok(());
    };
    if config.moved_server(stored)
        && had_password(stored)
        && blank(sftp.password.as_deref())
        && blank(sftp.private_key.as_deref())
    {
        return Err(AppError::validation(
            "O endereço do servidor SFTP mudou: informe a senha de novo. A gravada não é enviada \
             a outro servidor.",
        ));
    }
    Ok(())
}

/// Quantas cópias recentes procurar no lugar novo.
const COPIES_TO_LOOK_FOR: u64 = 3;

/// Mudar a pasta, o bucket ou o servidor de um destino que já guarda cópias de
/// bancos só vale se elas estiverem no lugar novo.
///
/// O histórico guarda o caminho **relativo** ao destino. Trocar o lugar sem
/// levar os arquivos deixaria todas as cópias sem como restaurar, e a retenção,
/// não as achando, esqueceria os arquivos que continuam no lugar antigo.
async fn ensure_copies_followed<C: ConnectionTrait>(
    db: &C,
    id: i64,
    input: &StorageInput,
) -> AppResult<()> {
    let keys: Vec<String> = database_backups::Entity::find()
        .select_only()
        .column(database_backups::Column::ObjectKey)
        .filter(database_backups::Column::StorageDestinationId.eq(id))
        .filter(database_backups::Column::ObjectKey.is_not_null())
        .order_by_desc(database_backups::Column::StartedAt)
        .limit(COPIES_TO_LOOK_FOR)
        .into_tuple()
        .all(db)
        .await?;
    if keys.is_empty() {
        return Ok(());
    }

    let explorer = explorer_for(&input.config, input.provider, &local_root())?;
    let mut reason = "nenhuma das cópias recentes está lá".to_string();
    for key in &keys {
        match explorer.object_metadata(key).await {
            // Uma basta: as outras podem ter sido apagadas à mão.
            Ok(_) => return Ok(()),
            Err(StorageError::NotFound(_)) => {}
            Err(error) => {
                reason = error.message();
                break;
            }
        }
    }
    Err(AppError::conflict(format!(
        "Este destino guarda cópias de bancos, e elas não foram encontradas no lugar novo \
         ({reason}). Mova os arquivos antes de mudar o destino, ou cadastre um destino novo e \
         mantenha este para as cópias antigas."
    )))
}

fn blank(value: Option<&str>) -> bool {
    value.is_none_or(|value| value.trim().is_empty())
}

fn map_unique_name_error(err: sea_orm::DbErr, name: &str) -> AppError {
    if crate::shared::db_errors::is_unique_violation(&err) {
        return AppError::conflict(format!("Já existe um armazenamento chamado \"{name}\""));
    }
    AppError::from(err)
}

/// Remove o cadastro. Os arquivos que estão no destino ficam onde estão.
///
/// # Errors
///
/// `404` ou erro do banco.
pub async fn delete<C: ConnectionTrait>(db: &C, id: i64) -> AppResult<storage_destinations::Model> {
    let row = find(db, id).await?;
    storage_destinations::Entity::delete_by_id(id)
        .exec(db)
        .await?;
    Ok(row)
}

/// Resultado de um teste de conexão.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestOutcome {
    pub ok: bool,
    pub message: String,
    /// Identidade do servidor (SFTP), para a tela mostrar o que vai gravar.
    pub host_key_fingerprint: Option<String>,
}

/// Testa uma config que ainda está no formulário.
///
/// Com `id`, os segredos em branco vêm do cadastro — é o "Testar" da edição,
/// em que o operador não redigitou a senha.
///
/// # Errors
///
/// Só falhas **daqui** (cadastro inexistente). O
/// destino que não responde é um resultado do teste, com `ok: false`.
pub async fn test_draft<C: ConnectionTrait>(
    db: &C,
    id: Option<i64>,
    provider: StorageProvider,
    mut config: StorageConfig,
) -> AppResult<TestOutcome> {
    let inherited = match id {
        Some(id) => readable_config(&find(db, id).await?)
            .map_or(Ok(()), |stored| inherit_secrets(&mut config, &stored)),
        None => Ok(()),
    };
    if let Err(error) = inherited.and_then(|()| validate_config(provider, &config)) {
        return Ok(TestOutcome {
            ok: false,
            message: error.to_string(),
            host_key_fingerprint: None,
        });
    }
    let explorer = match explorer_for(&config, provider, &local_root()) {
        Ok(explorer) => explorer,
        Err(error) => {
            return Ok(TestOutcome {
                ok: false,
                message: error.message(),
                host_key_fingerprint: None,
            })
        }
    };
    Ok(run_test(explorer.as_ref()).await)
}

/// Testa um armazenamento já cadastrado e, no SFTP, grava a identidade do
/// servidor se ainda não houver uma.
///
/// # Errors
///
/// `404` ou credencial que não decifra.
pub async fn test_saved<C: ConnectionTrait>(db: &C, id: i64) -> AppResult<TestOutcome> {
    let destination = load(db, id).await?;
    let explorer = destination.explorer()?;
    let outcome = run_test(explorer.as_ref()).await;
    if outcome.ok {
        remember_identity(db, &destination, explorer.as_ref()).await?;
    }
    Ok(outcome)
}

async fn run_test(explorer: &dyn StorageExplorer) -> TestOutcome {
    let result = match explorer.test_connection().await {
        Ok(()) => probe_cycle(explorer).await,
        Err(error) => Err(error.message()),
    };
    match result {
        Ok(()) => TestOutcome {
            ok: true,
            message: "Conexão estabelecida: gravar, ler e apagar funcionam.".to_string(),
            host_key_fingerprint: explorer.observed_identity(),
        },
        // Sem a identidade vista: num teste recusado porque ela mudou, a tela
        // a guardaria no lugar da fixada, e salvar aceitaria o intruso.
        Err(message) => TestOutcome {
            ok: false,
            message,
            host_key_fingerprint: None,
        },
    }
}

/// Grava, lê e apaga um arquivo de teste — o que um backup e a retenção dele
/// vão precisar fazer. Só listar aprovaria uma credencial de leitura, e a falha
/// apareceria de madrugada, no agendamento.
async fn probe_cycle(explorer: &dyn StorageExplorer) -> Result<(), String> {
    let id = uuid::Uuid::new_v4().simple().to_string();
    let key = format!(".netmonitor-teste-{id}.txt");
    let source = std::env::temp_dir().join(format!("netmonitor-teste-{id}.txt"));
    let sent = match tokio::fs::write(&source, &id).await {
        Ok(()) => explorer
            .put_file(&key, &source)
            .await
            .map_err(|error| format!("Conectou, mas não gravou: {}", error.message())),
        Err(error) => Err(format!("Falha ao preparar o arquivo de teste: {error}")),
    };
    let _ = tokio::fs::remove_file(&source).await;
    sent?;

    let read = read_probe(explorer, &key, &id).await;
    // Apaga mesmo com a leitura recusada: o teste não deixa nada no destino.
    explorer.delete_object(&key, false).await.map_err(|error| {
        format!(
            "Gravou, mas não apagou o arquivo de teste \"{key}\": {}. Sem poder apagar, as \
             cópias antigas se acumulam.",
            error.message()
        )
    })?;
    read
}

async fn read_probe(
    explorer: &dyn StorageExplorer,
    key: &str,
    expected: &str,
) -> Result<(), String> {
    let refused = |reason: String| format!("Gravou, mas não leu de volta: {reason}");
    let reader = explorer
        .read_object(key)
        .await
        .map_err(|error| refused(error.message()))?;
    let mut content = String::new();
    reader
        .take(expected.len() as u64 + 1)
        .read_to_string(&mut content)
        .await
        .map_err(|error| refused(error.to_string()))?;
    if content != expected {
        return Err(refused("o conteúdo voltou diferente".to_string()));
    }
    Ok(())
}

/// Grava a identidade do servidor SFTP vista numa conexão bem-sucedida, se o
/// destino ainda não tinha uma (primeiro uso).
///
/// # Errors
///
/// Erro do banco ou da cifra.
pub async fn remember_identity<C: ConnectionTrait>(
    db: &C,
    destination: &Destination,
    explorer: &dyn StorageExplorer,
) -> AppResult<()> {
    let StorageConfig::Sftp(sftp) = &destination.config else {
        return Ok(());
    };
    if sftp
        .host_key_fingerprint
        .as_deref()
        .is_some_and(|value| !value.trim().is_empty())
    {
        return Ok(());
    }
    let Some(observed) = explorer.observed_identity() else {
        return Ok(());
    };
    let mut sftp = sftp.clone();
    sftp.host_key_fingerprint = Some(observed);
    // Só sobre a config que foi usada: um envio leva horas, e quem editou o
    // destino nesse meio-tempo não pode ver a senha nova trocada pela antiga.
    storage_destinations::Entity::update_many()
        .col_expr(
            storage_destinations::Column::ConfigEncrypted,
            seal(&StorageConfig::Sftp(sftp))?.into(),
        )
        .filter(storage_destinations::Column::Id.eq(destination.row.id))
        .filter(storage_destinations::Column::ConfigEncrypted.eq(&destination.row.config_encrypted))
        .exec(db)
        .await?;
    Ok(())
}

/// Envia o arquivo e, no primeiro uso de um SFTP, fixa a identidade vista.
///
/// Não conseguir gravar a identidade não falha o envio: o arquivo já está lá,
/// e dá-lo por perdido o deixaria órfão no destino. O próximo envio tenta de
/// novo.
///
/// # Errors
///
/// O destino recusou o arquivo.
pub async fn put_and_remember<C: ConnectionTrait>(
    db: &C,
    destination: &Destination,
    explorer: &dyn StorageExplorer,
    key: &str,
    source: &std::path::Path,
) -> AppResult<()> {
    put_and_remember_until(
        db,
        destination,
        explorer,
        key,
        source,
        &CancellationToken::new(),
    )
    .await?;
    Ok(())
}

/// [`put_and_remember`] que para quando `cancel` dispara, sem deixar pedaço do
/// arquivo no destino.
///
/// # Errors
///
/// O destino recusou o arquivo, ou o envio foi cancelado.
pub async fn put_and_remember_until<C: ConnectionTrait>(
    db: &C,
    destination: &Destination,
    explorer: &dyn StorageExplorer,
    key: &str,
    source: &std::path::Path,
    cancel: &CancellationToken,
) -> Result<(), StorageError> {
    explorer.put_file_until(key, source, cancel).await?;
    if let Err(error) = remember_identity(db, destination, explorer).await {
        tracing::warn!(
            %error,
            destination_id = destination.row.id,
            "arquivo enviado, mas a identidade do servidor não foi gravada"
        );
    }
    Ok(())
}

/// Avisa as telas abertas que a lista mudou (cadastro ou resultado de backup).
pub async fn publish_updated(ctx: &loco_rs::app::AppContext) {
    if let Ok(bus) = crate::events::EventBus::from_context(ctx) {
        if let Err(error) = bus
            .publish(&ctx.db, "storages:updated", serde_json::json!({}))
            .await
        {
            tracing::warn!(%error, "falha ao publicar storages:updated");
        }
    }
}

fn seal(config: &StorageConfig) -> AppResult<String> {
    let plain = serde_json::to_string(config)
        .map_err(|err| AppError::Internal(anyhow::anyhow!("serializar config: {err}")))?;
    crypto::encrypt(&plain)
}

async fn ensure_unique_name<C: ConnectionTrait>(
    db: &C,
    name: &str,
    except: Option<i64>,
) -> AppResult<()> {
    let mut query =
        storage_destinations::Entity::find().filter(storage_destinations::Column::Name.eq(name));
    if let Some(id) = except {
        query = query.filter(storage_destinations::Column::Id.ne(id));
    }
    if query.count(db).await? > 0 {
        return Err(AppError::conflict(format!(
            "Já existe um armazenamento chamado \"{name}\""
        )));
    }
    Ok(())
}

/// Apara o formulário e confere as regras que não dependem do banco.
fn normalize(mut input: StorageInput) -> AppResult<StorageInput> {
    input.name = input.name.trim().to_string();
    if input.name.is_empty() {
        return Err(AppError::validation("Informe um nome para o armazenamento"));
    }
    if input.name.chars().count() > 120 {
        return Err(AppError::validation(
            "O nome pode ter no máximo 120 caracteres",
        ));
    }
    validate_config(input.provider, &input.config)?;
    Ok(input)
}

/// Campos obrigatórios de cada provider.
///
/// Conferidos aqui, e não só no primeiro backup: um destino sem bucket
/// cadastrado em silêncio só se revelaria de madrugada, no agendamento.
///
/// # Errors
///
/// O primeiro campo obrigatório ausente, nomeado como a tela o rotula.
pub fn validate_config(provider: StorageProvider, config: &StorageConfig) -> AppResult<()> {
    if !provider.accepts(config) {
        return Err(AppError::validation(format!(
            "Os campos enviados não são de um armazenamento {}",
            provider.label()
        )));
    }
    let missing = |label: &str| {
        Err(AppError::validation(format!(
            "Informe {label} do armazenamento {}",
            provider.label()
        )))
    };

    match config {
        StorageConfig::Local(local) => {
            super::local::LocalExplorer::new(local, &local_root()).map_err(|_| {
                AppError::validation(
                    "A pasta precisa ficar dentro da raiz dos armazenamentos locais \
                     (sem \"..\" nem caminho absoluto)",
                )
            })?;
        }
        StorageConfig::S3(s3) => {
            if s3.bucket.trim().is_empty() {
                return missing("o bucket");
            }
            if needs_endpoint(provider, s3) {
                return missing("o endpoint");
            }
            if s3.access_key_id.trim().is_empty() {
                return missing("o Access Key ID");
            }
            if blank(s3.secret_access_key.as_deref()) {
                return missing("a Secret Access Key");
            }
        }
        StorageConfig::Gcs(gcs) => {
            if gcs.bucket.trim().is_empty() {
                return missing("o bucket");
            }
            if blank(gcs.credentials_json.as_deref()) {
                return missing("o JSON da conta de serviço");
            }
        }
        StorageConfig::AzureBlob(azure) => {
            if azure.container.trim().is_empty() {
                return missing("o container");
            }
            if blank(azure.connection_string.as_deref()) {
                return missing("a connection string");
            }
        }
        StorageConfig::Sftp(sftp) => {
            if sftp.host.trim().is_empty() {
                return missing("o servidor");
            }
            if sftp.username.trim().is_empty() {
                return missing("o usuário");
            }
            if blank(sftp.password.as_deref()) && blank(sftp.private_key.as_deref()) {
                return missing("a senha ou a chave privada");
            }
        }
    }
    Ok(())
}

/// MinIO, R2 e "outro S3" não têm endereço implícito como a AWS.
fn needs_endpoint(provider: StorageProvider, s3: &S3Config) -> bool {
    provider != StorageProvider::AwsS3
        && s3
            .endpoint
            .as_deref()
            .is_none_or(|value| value.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::migrations::{CoreMigrator, MigratorTrait};
    use crate::storage::{
        config::{LocalConfig, SftpConfig},
        ListOptions, ListPage, ObjectMetadata, ObjectReader,
    };

    /// Servidor SFTP de mentira: apresenta a identidade e cai no teste.
    struct Impostor;

    #[async_trait::async_trait]
    impl StorageExplorer for Impostor {
        async fn list_objects(&self, _: &str, _: &ListOptions) -> Result<ListPage, StorageError> {
            Err(StorageError::InvalidConfig)
        }
        async fn object_metadata(&self, _: &str) -> Result<ObjectMetadata, StorageError> {
            Err(StorageError::InvalidConfig)
        }
        async fn delete_object(&self, _: &str, _: bool) -> Result<(), StorageError> {
            Err(StorageError::InvalidConfig)
        }
        async fn test_connection(&self) -> Result<(), StorageError> {
            Err(StorageError::Backend("a identidade mudou".into()))
        }
        async fn put_file_until(
            &self,
            key: &str,
            _: &std::path::Path,
            _: &CancellationToken,
        ) -> Result<(), StorageError> {
            match key {
                "aceita" => Ok(()),
                _ => Err(StorageError::InvalidConfig),
            }
        }
        async fn read_object(&self, _: &str) -> Result<ObjectReader, StorageError> {
            Err(StorageError::InvalidConfig)
        }
        fn observed_identity(&self) -> Option<String> {
            Some("SHA256:vista".into())
        }
    }

    #[tokio::test]
    async fn o_teste_recusado_nao_entrega_a_identidade_do_intruso() {
        let outcome = run_test(&Impostor).await;
        assert!(!outcome.ok);
        assert_eq!(outcome.host_key_fingerprint, None);
    }

    #[tokio::test]
    async fn gravar_a_identidade_nao_desfaz_uma_edicao_feita_durante_o_envio() {
        let mut options = sea_orm::ConnectOptions::new("sqlite::memory:".to_owned());
        options.max_connections(1);
        let db = sea_orm::Database::connect(options).await.unwrap();
        CoreMigrator::up(&db, None).await.unwrap();
        let sealed = |password: &str| {
            seal(&StorageConfig::Sftp(SftpConfig {
                host: "nas".into(),
                username: "backup".into(),
                password: Some(password.into()),
                ..SftpConfig::default()
            }))
            .unwrap()
        };
        let row = storage_destinations::ActiveModel {
            name: Set("NAS".into()),
            provider: Set("sftp".into()),
            config_encrypted: Set(sealed("antiga")),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();
        let in_use = open(row.clone()).unwrap();
        let stored = || async {
            let StorageConfig::Sftp(sftp) = load(&db, row.id).await.unwrap().config else {
                panic!("mudou de variante");
            };
            (sftp.password.unwrap(), sftp.host_key_fingerprint)
        };

        // Um envio recusado não fixa a identidade de ninguém.
        let source = std::path::Path::new("copia.gz");
        put_and_remember(&db, &in_use, &Impostor, "recusa", source)
            .await
            .unwrap_err();
        assert_eq!(stored().await, ("antiga".to_string(), None));

        // Sem edição no meio, a identidade é gravada.
        put_and_remember(&db, &in_use, &Impostor, "aceita", source)
            .await
            .unwrap();
        assert_eq!(
            stored().await,
            ("antiga".to_string(), Some("SHA256:vista".to_string()))
        );

        let mut edited: storage_destinations::ActiveModel = row.clone().into();
        edited.config_encrypted = Set(sealed("nova"));
        edited.update(&db).await.unwrap();
        remember_identity(&db, &in_use, &Impostor).await.unwrap();
        assert_eq!(stored().await, ("nova".to_string(), None));
    }

    #[tokio::test]
    async fn o_teste_grava_le_apaga_e_nao_deixa_nada() {
        let dir = tempfile::tempdir().unwrap();
        let explorer =
            super::super::local::LocalExplorer::new(&LocalConfig::default(), dir.path()).unwrap();
        let outcome = run_test(&explorer).await;
        assert!(outcome.ok, "{}", outcome.message);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    fn input(provider: StorageProvider, config: StorageConfig) -> StorageInput {
        StorageInput {
            name: "  NAS do escritório  ".into(),
            provider,
            config,
        }
    }

    #[test]
    fn o_nome_e_aparado() {
        let ok = normalize(input(
            StorageProvider::Local,
            StorageConfig::Local(LocalConfig::default()),
        ))
        .unwrap();
        assert_eq!(ok.name, "NAS do escritório");
    }

    #[test]
    fn minio_sem_endpoint_e_recusado_e_aws_nao_precisa() {
        let s3 = S3Config {
            bucket: "backups".into(),
            access_key_id: "AKIA".into(),
            secret_access_key: Some("segredo".into()),
            ..S3Config::default()
        };
        let config = StorageConfig::S3(s3);
        assert!(validate_config(StorageProvider::AwsS3, &config).is_ok());
        let error = validate_config(StorageProvider::Minio, &config).unwrap_err();
        assert!(error.to_string().contains("endpoint"), "{error}");
    }

    #[test]
    fn sftp_precisa_de_senha_ou_chave() {
        let config = StorageConfig::Sftp(SftpConfig {
            host: "nas".into(),
            username: "backup".into(),
            ..SftpConfig::default()
        });
        assert!(validate_config(StorageProvider::Sftp, &config).is_err());

        let with_key = StorageConfig::Sftp(SftpConfig {
            host: "nas".into(),
            username: "backup".into(),
            private_key: Some("-----BEGIN OPENSSH PRIVATE KEY-----".into()),
            ..SftpConfig::default()
        });
        assert!(validate_config(StorageProvider::Sftp, &with_key).is_ok());
    }

    #[test]
    fn pasta_local_fora_da_raiz_e_recusada_no_cadastro() {
        let config = StorageConfig::Local(LocalConfig {
            base_path: Some("../data".into()),
        });
        assert!(validate_config(StorageProvider::Local, &config).is_err());
        let ok = StorageConfig::Local(LocalConfig {
            base_path: Some("nas/copias".into()),
        });
        assert!(validate_config(StorageProvider::Local, &ok).is_ok());
    }

    #[test]
    fn provider_que_nao_casa_com_a_config_e_recusado() {
        let config = StorageConfig::Local(LocalConfig::default());
        assert!(validate_config(StorageProvider::Sftp, &config).is_err());
    }
}
