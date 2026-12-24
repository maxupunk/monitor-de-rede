//! Cópias da configuração do NetMonitor num destino.
//!
//! O arquivo é o **mesmo** JSON do "Baixar arquivo" ([`backup::export`]): uma
//! cópia tirada do S3 restaura pelo envio de arquivo, e um arquivo baixado pode
//! ser posto no NAS à mão e restaurado daqui.
//!
//! Tudo o que o sistema grava fica em [`BACKUP_DIR`], dentro do prefixo do
//! destino, com nome que carrega o instante e a instalação
//! (`netmonitor-backup-AAAAMMDD-HHMMSS-1a2b3c4d.json`). É o que torna a retenção
//! segura: ela só apaga o que casa com esse padrão, naquela pasta e **desta**
//! instalação — nunca um arquivo que o operador guardou no mesmo bucket, nem as
//! cópias de outro NetMonitor que usa o mesmo destino.

use axum::body::Bytes;
use chrono::{DateTime, Utc};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, Select, Set,
};
use tokio::io::AsyncReadExt;

use super::{
    catalog::BackupScope,
    plan::PLAN_ID,
    restore::{self as file_restore, Preview, Restored},
    running::SystemRun,
    service as backup,
};
use netmonitor_core::{
    agents::identity,
    memory::IdKeyedMemories,
    shared::cancellation::{CancelSwitch, Halted},
};

use crate::{
    models::{
        _entities::{
            database_connections, deploy_applications, devices, monitors, probes, sites,
            vpn_servers,
        },
        system_backup_plan,
    },
    services::{
        events::EventBus,
        monitoring::managed::SYSTEM_HEALTH,
        shared::{
            crypto::{encryption_key, sha256_hex},
            errors::{AppError, AppResult},
            run_guard::RunGuard,
        },
        storage::{
            normalize_path,
            service::{self, Destination},
            ListOptions, StorageError, StorageExplorer, MAX_LIST_LIMIT,
        },
    },
};

/// Pasta das cópias, dentro do prefixo do destino.
pub const BACKUP_DIR: &str = "netmonitor-backups";

const FILE_PREFIX: &str = "netmonitor-backup-";
const FILE_SUFFIX: &str = ".json";
/// `AAAAMMDD-HHMMSS`.
const STAMP_LEN: usize = 15;
/// Dígitos hexadecimais que identificam a instalação no nome.
const TAG_LEN: usize = 8;

/// Teto de leitura de um arquivo de backup. Configuração de milhares de
/// dispositivos ainda cabe com folga; um arquivo maior que isso não é backup
/// deste sistema, e lê-lo inteiro na memória derrubaria o processo.
const MAX_BACKUP_BYTES: u64 = 256 * 1024 * 1024;

pub const STATUS_SUCCESS: &str = "success";
pub const STATUS_FAILED: &str = "failed";
/// O operador cancelou o automático: nem cópia, nem falha.
pub const STATUS_CANCELLED: &str = "cancelled";

/// Escopo da trava de execução (ver [`RunGuard`]): uma cópia do sistema por vez.
pub const RUN_SCOPE: &str = "system-backup";

/// Uma cópia guardada no destino.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupEntry {
    pub key: String,
    pub name: String,
    pub size: Option<i64>,
    pub last_modified: Option<String>,
    /// É desta instalação? `None` numa cópia de antes de o nome dizer.
    pub same_installation: Option<bool>,
}

/// O que uma execução fez.
#[derive(Debug, Clone)]
pub struct RunOutcome {
    pub entry: BackupEntry,
    /// Cópias antigas removidas pela retenção.
    pub pruned: usize,
}

/// Identifica esta instalação no nome das cópias.
///
/// Sai da `ENCRYPTION_KEY`, que é única por instalação e a acompanha numa
/// mudança de servidor. Um id guardado no banco viajaria dentro do próprio
/// backup, e a instalação que o restaurasse passaria a se dizer a outra.
#[must_use]
pub fn installation_tag() -> String {
    let digest = sha256_hex(&format!(
        "netmonitor-backup:{}",
        hex::encode(encryption_key())
    ));
    digest[..TAG_LEN].to_owned()
}

/// Nome do arquivo para um instante.
#[must_use]
pub fn file_name_for(at: DateTime<Utc>, tag: &str) -> String {
    format!(
        "{FILE_PREFIX}{}-{tag}{FILE_SUFFIX}",
        at.format("%Y%m%d-%H%M%S")
    )
}

/// A chave é de uma cópia feita por um NetMonitor, na pasta dele?
///
/// É a barreira da retenção **e** da restauração: o explorador navega o bucket
/// inteiro, mas restaurar só aceita o que tem forma de backup.
#[must_use]
pub fn is_backup_key(key: &str) -> bool {
    let key = normalize_path(key);
    let Some((dir, name)) = key.rsplit_once('/') else {
        return false;
    };
    dir == BACKUP_DIR && parse_name(name).is_some()
}

/// O que o nome de uma cópia diz: o instante e a instalação (as de versões
/// anteriores não a traziam).
fn parse_name(name: &str) -> Option<(&str, Option<&str>)> {
    let rest = name.strip_prefix(FILE_PREFIX)?.strip_suffix(FILE_SUFFIX)?;
    let (stamp, tail) = rest.split_at_checked(STAMP_LEN)?;
    let dated = stamp.bytes().enumerate().all(|(index, byte)| {
        if index == 8 {
            byte == b'-'
        } else {
            byte.is_ascii_digit()
        }
    });
    if !dated {
        return None;
    }
    if tail.is_empty() {
        return Some((stamp, None));
    }
    let tag = tail.strip_prefix('-')?;
    let valid = tag.len() == TAG_LEN
        && tag
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
    valid.then_some((stamp, Some(tag)))
}

/// Envia uma cópia da configuração atual ao destino do plano e aplica a
/// retenção do plano.
///
/// O resultado — sucesso ou a mensagem do erro — fica gravado no plano, que é
/// o que a tela e o agendador leem.
///
/// # Errors
///
/// `409` com outra cópia em andamento ou com esta cancelada; qualquer falha da
/// exportação, do envio ou do banco. A falha da **retenção** não falha o backup: a cópia nova já
/// está lá, e é ela que importa.
pub async fn run(
    db: &DatabaseConnection,
    plan: &system_backup_plan::Model,
    destination: &Destination,
    app_version: String,
    trigger: &str,
    bus: Option<EventBus>,
) -> AppResult<RunOutcome> {
    let _guard = RunGuard::acquire(
        RUN_SCOPE,
        PLAN_ID,
        "Já há um backup do NetMonitor em andamento",
    )?;
    let running = SystemRun::start(bus);
    let started = Utc::now();
    let result = upload(
        db,
        destination,
        plan.backup_retention,
        app_version,
        started,
        &running,
    )
    .await;

    let result = match result {
        Ok(outcome) => Ok(outcome),
        Err(Halted::Failed(error)) => Err(error),
        Err(Halted::Cancelled) => {
            // Só o automático registra: sem isso ele estaria vencido e recomeçaria
            // no minuto seguinte. O manual não adia o próximo nem esconde a falha
            // que ainda está sem conserto.
            if trigger == "scheduled" {
                let mut row: system_backup_plan::ActiveModel = plan.clone().into();
                row.last_backup_at = Set(Some(started.into()));
                row.last_backup_status = Set(Some(STATUS_CANCELLED.to_string()));
                row.last_backup_error = Set(None);
                row.update(db).await?;
            }
            let by = running.switch().requested_by().unwrap_or_default();
            return Err(AppError::conflict(format!("Cancelado por {by}")));
        }
    };

    let mut row: system_backup_plan::ActiveModel = plan.clone().into();
    row.last_backup_at = Set(Some(started.into()));
    match &result {
        Ok(_) => {
            row.last_backup_status = Set(Some(STATUS_SUCCESS.to_string()));
            row.last_backup_error = Set(None);
        }
        Err(error) => {
            row.last_backup_status = Set(Some(STATUS_FAILED.to_string()));
            row.last_backup_error = Set(Some(error.to_string()));
        }
    }
    row.update(db).await?;
    result
}

/// Registra falha quando nem foi possível abrir o destino do plano (ex.: chave
/// ilegível ou destino removido), evitando repetição silenciosa a cada minuto.
///
/// # Errors
///
/// Erro do banco.
pub async fn record_failure(
    db: &DatabaseConnection,
    plan: &system_backup_plan::Model,
    started: DateTime<Utc>,
    error: &str,
) -> AppResult<()> {
    let mut row: system_backup_plan::ActiveModel = plan.clone().into();
    row.last_backup_at = Set(Some(started.into()));
    row.last_backup_status = Set(Some(STATUS_FAILED.to_string()));
    row.last_backup_error = Set(Some(error.to_string()));
    row.update(db).await?;
    Ok(())
}

/// Remove o arquivo temporário no `Drop` (inclusive em cancelamento ou erro).
struct TempFileGuard(std::path::PathBuf);

impl TempFileGuard {
    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Cria um arquivo temporário restrito (`0600` no Unix) com `body` e garante
/// remoção no `Drop`.
async fn write_private_temp(path: std::path::PathBuf, body: Vec<u8>) -> AppResult<TempFileGuard> {
    tokio::task::spawn_blocking(move || -> std::io::Result<TempFileGuard> {
        use std::io::Write;
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&path)?;
        let guard = TempFileGuard(path);
        file.write_all(&body)?;
        file.flush()?;
        Ok(guard)
    })
    .await
    .map_err(|err| AppError::Internal(anyhow::anyhow!("gravar temporário: {err}")))?
    .map_err(|err| AppError::Internal(anyhow::anyhow!("gravar temporário: {err}")))
}

async fn upload(
    db: &DatabaseConnection,
    destination: &Destination,
    retention: i32,
    app_version: String,
    at: DateTime<Utc>,
    running: &SystemRun,
) -> Result<RunOutcome, Halted> {
    let explorer = destination.explorer()?;
    // Instalação recém-refeita, com a chave de antes: as cópias que estão lá
    // são as dela, e é por uma delas que o operador vai voltar. A de um sistema
    // ainda vazio não as empurra para fora.
    let retention = has_registrations(db).await?.then_some(retention);
    let entry = send(
        db,
        destination,
        explorer.as_ref(),
        app_version,
        at,
        running.switch(),
    )
    .await?;
    running.close_cancel();
    let pruned =
        confirm_and_prune(explorer.as_ref(), destination.row.id, &entry, retention).await?;
    Ok(RunOutcome { entry, pruned })
}

/// Há algo que o operador cadastrou, em qualquer área? O que a central cria
/// sozinha no boot não conta: o dispositivo do sistema e a saúde dele, o agente
/// local e o da VPN. (Um peer de VPN sempre tem um dispositivo.)
async fn has_registrations(db: &DatabaseConnection) -> AppResult<bool> {
    let own_device = devices::Entity::find().filter(devices::Column::SystemKey.is_null());
    let own_monitor = monitors::Entity::find().filter(monitors::Column::Type.ne(SYSTEM_HEALTH));
    Ok(any(db, sites::Entity::find()).await?
        || any(db, own_device).await?
        || any(db, own_monitor).await?
        || any(db, vpn_servers::Entity::find()).await?
        || any(db, database_connections::Entity::find()).await?
        || any(db, deploy_applications::Entity::find()).await?
        || probes::Entity::find()
            .all(db)
            .await?
            .iter()
            .any(is_registered_by_operator))
}

async fn any<E: EntityTrait>(db: &DatabaseConnection, query: Select<E>) -> AppResult<bool> {
    Ok(query.one(db).await?.is_some())
}

/// O agente local e o da VPN (`role: vpn`) nascem com a instalação.
fn is_registered_by_operator(probe: &probes::Model) -> bool {
    let role = probe
        .configuration
        .as_ref()
        .and_then(|value| value.get("role"))
        .and_then(serde_json::Value::as_str);
    !identity::is_local(probe) && role != Some("vpn")
}

/// Guarda a configuração de agora no destino, antes de uma restauração a
/// apagar. Não aplica retenção: nada pode sumir do destino neste momento.
/// `None` quando ainda não há nada cadastrado (instalação nova).
///
/// Quem chama já segura a trava de [`RUN_SCOPE`].
///
/// # Errors
///
/// Falha da exportação ou do envio.
pub async fn safety_copy(
    db: &DatabaseConnection,
    destination: &Destination,
    app_version: String,
) -> AppResult<Option<String>> {
    if !has_registrations(db).await? {
        return Ok(None);
    }
    let explorer = destination.explorer()?;
    // Faz parte da restauração, que não se cancela.
    let entry = send(
        db,
        destination,
        explorer.as_ref(),
        app_version,
        Utc::now(),
        &CancelSwitch::default(),
    )
    .await
    .map_err(|halted| match halted {
        Halted::Cancelled => StorageError::Cancelled.into(),
        Halted::Failed(error) => error,
    })?;
    Ok(Some(entry.name))
}

/// Exporta a configuração e a envia. Cancelado por `switch`, não deixa nada no
/// destino nem na pasta temporária.
async fn send(
    db: &DatabaseConnection,
    destination: &Destination,
    explorer: &dyn StorageExplorer,
    app_version: String,
    at: DateTime<Utc>,
    switch: &CancelSwitch,
) -> Result<BackupEntry, Halted> {
    let file = switch.guard(backup::export(db, app_version)).await??;
    let body = tokio::task::spawn_blocking(move || serde_json::to_vec(&file))
        .await
        .map_err(|err| AppError::Internal(anyhow::anyhow!("serializar backup: {err}")))?
        .map_err(|err| AppError::Internal(anyhow::anyhow!("serializar backup: {err}")))?;
    let body_len = body.len();

    let name = file_name_for(at, &installation_tag());
    let key = format!("{BACKUP_DIR}/{name}");
    // O adapter envia a partir de um arquivo (o SFTP e o `opendal` fazem
    // streaming dele). O temporário leva o id do destino e um sufixo aleatório:
    // dois destinos no mesmo segundo não disputam o mesmo arquivo.
    let temp_path = std::env::temp_dir().join(format!(
        "netmonitor-backup-{}-{}.json",
        destination.row.id,
        uuid::Uuid::new_v4()
    ));
    let temp = write_private_temp(temp_path, body).await?;
    service::put_and_remember_until(db, destination, explorer, &key, temp.path(), switch.token())
        .await?;
    drop(temp);

    Ok(BackupEntry {
        key,
        name,
        size: i64::try_from(body_len).ok(),
        last_modified: Some(at.to_rfc3339()),
        same_installation: Some(true),
    })
}

/// Confere no destino a cópia que acabou de subir e só então apaga as antigas
/// (nenhuma, sem `retention`).
///
/// # Errors
///
/// A cópia chegou com outro tamanho: um envio cortado que o destino aceitou.
/// As antigas ficam — a boa mais recente pode ser uma delas — e a cortada sai:
/// na lista ela pareceria restaurável, e contaria na retenção no lugar de uma
/// boa. Não conseguir listar ou apagar não falha o backup: a cópia nova está lá.
async fn confirm_and_prune(
    explorer: &dyn StorageExplorer,
    destination_id: i64,
    sent: &BackupEntry,
    retention: Option<i32>,
) -> AppResult<usize> {
    let entries = match list_with(explorer).await {
        Ok(entries) => entries,
        Err(error) => {
            tracing::warn!(
                destination = destination_id,
                %error,
                "backup enviado, mas a retenção das cópias antigas falhou"
            );
            return Ok(0);
        }
    };
    let Some(stored) = entries.iter().find(|entry| entry.name == sent.name) else {
        tracing::warn!(
            destination = destination_id,
            name = %sent.name,
            "a cópia enviada não apareceu na listagem do destino; as antigas foram mantidas"
        );
        return Ok(0);
    };
    if let (Some(stored), Some(expected)) = (stored.size, sent.size) {
        if stored != expected {
            if let Err(error) = explorer.delete_object(&sent.key, false).await {
                tracing::warn!(key = %sent.key, %error, "cópia incompleta ficou no destino");
            }
            return Err(AppError::business_rule(format!(
                "A cópia chegou incompleta ao destino ({stored} de {expected} bytes). As cópias \
                 anteriores foram mantidas."
            )));
        }
    }
    match retention {
        Some(retention) => Ok(prune(explorer, &entries, retention, &sent.name).await),
        None => Ok(0),
    }
}

/// As cópias guardadas no destino, da mais recente para a mais antiga.
///
/// # Errors
///
/// Falha de listagem do destino.
pub async fn list(destination: &Destination) -> AppResult<Vec<BackupEntry>> {
    let explorer = destination.explorer()?;
    Ok(list_with(explorer.as_ref()).await?)
}

async fn list_with(explorer: &dyn StorageExplorer) -> Result<Vec<BackupEntry>, StorageError> {
    let own_tag = installation_tag();
    let mut entries = Vec::new();
    let mut cursor = None;
    loop {
        let page = explorer
            .list_objects(
                BACKUP_DIR,
                &ListOptions {
                    cursor: cursor.take(),
                    limit: Some(MAX_LIST_LIMIT),
                    prefix: Some(FILE_PREFIX.to_string()),
                },
            )
            .await?;
        entries.extend(
            page.objects
                .into_iter()
                .filter(|object| !object.is_directory && is_backup_key(&object.key))
                .map(|object| BackupEntry {
                    same_installation: parse_name(&object.name)
                        .and_then(|(_, tag)| tag)
                        .map(|tag| tag == own_tag),
                    key: object.key,
                    name: object.name,
                    size: object.size,
                    last_modified: object.last_modified,
                }),
        );
        match page.next_cursor {
            Some(next) if page.is_truncated => cursor = Some(next),
            _ => break,
        }
    }
    // O nome carrega o instante com dígitos de largura fixa: ordem de texto é
    // ordem cronológica, sem depender do `last_modified` de cada provider.
    entries.sort_by(|a, b| b.name.cmp(&a.name));
    Ok(entries)
}

/// As cópias que a retenção pode apagar: as desta instalação além das
/// `retention` mais recentes. `entries` vem da mais recente para a mais antiga.
///
/// `just_sent` nunca entra: com um relógio que já esteve adiantado, o nome dela
/// perde para o de cópias "do futuro", e a retenção apagaria justamente a nova.
fn expired<'a>(
    entries: &'a [BackupEntry],
    retention: i32,
    just_sent: &str,
) -> Vec<&'a BackupEntry> {
    let keep = usize::try_from(retention.max(1)).unwrap_or(1);
    let unnamed_are_ours = unnamed_are_ours(entries);
    entries
        .iter()
        .filter(|entry| entry.same_installation.unwrap_or(unnamed_are_ours))
        .skip(keep)
        .filter(|entry| entry.name != just_sent)
        .collect()
}

/// As cópias sem instalação no nome (de versões anteriores) são daqui?
///
/// Só quando nada indica outro NetMonitor no mesmo destino: uma cópia de outra
/// instalação, ou uma sem nome mais nova que a nossa primeira com nome — esta
/// instalação já não as faz.
fn unnamed_are_ours(entries: &[BackupEntry]) -> bool {
    let first_named = entries
        .iter()
        .filter(|entry| entry.same_installation == Some(true))
        .map(|entry| entry.name.as_str())
        .min();
    entries.iter().all(|entry| match entry.same_installation {
        Some(ours) => ours,
        None => first_named.is_none_or(|first| entry.name.as_str() < first),
    })
}

/// Apaga as cópias vencidas desta instalação e devolve quantas saíram.
async fn prune(
    explorer: &dyn StorageExplorer,
    entries: &[BackupEntry],
    retention: i32,
    just_sent: &str,
) -> usize {
    let mut pruned = 0;
    for old in expired(entries, retention, just_sent) {
        match explorer.delete_object(&old.key, false).await {
            Ok(()) => pruned += 1,
            Err(error) => {
                tracing::warn!(key = %old.key, %error, "falha ao remover cópia antiga do backup");
            }
        }
    }
    pruned
}

/// Baixa uma cópia do destino e confere que é da configuração.
///
/// O arquivo vem inteiro para a memória antes de tocar no banco: um destino
/// lento não segura a transação que já apagou tudo.
///
/// # Errors
///
/// Chave que não é de backup, arquivo grande demais, ausente, incompleto ou que
/// não é um backup da configuração.
async fn read(destination: &Destination, key: &str) -> AppResult<(Bytes, Preview)> {
    let key = normalize_path(key);
    if !is_backup_key(&key) {
        return Err(AppError::validation(
            "Escolha um arquivo de backup da pasta netmonitor-backups",
        ));
    }
    let explorer = destination.explorer()?;
    let reader = explorer.read_object(&key).await?;
    let mut body = Vec::new();
    reader
        .take(MAX_BACKUP_BYTES + 1)
        .read_to_end(&mut body)
        .await
        .map_err(|err| AppError::business_rule(format!("Falha ao ler o backup: {err}")))?;
    if body.len() as u64 > MAX_BACKUP_BYTES {
        return Err(AppError::validation(
            "O arquivo passa de 256 MB — não é um backup deste sistema",
        ));
    }
    let body = Bytes::from(body);
    let preview = file_restore::inspect(std::io::Cursor::new(body.clone())).await?;
    if preview.scope != BackupScope::Config {
        return Err(AppError::validation(
            "Este arquivo é um backup completo: baixe-o e restaure pelo envio de arquivo",
        ));
    }
    Ok((body, preview))
}

/// O que uma cópia contém, sem tocar no banco.
///
/// # Errors
///
/// Cópia que não pode ser lida ou restaurada.
pub async fn preview(destination: &Destination, key: &str) -> AppResult<Preview> {
    Ok(read(destination, key).await?.1)
}

/// Substitui a configuração atual pela da cópia, guardando antes a atual no
/// mesmo destino.
///
/// # Errors
///
/// Ver [`preview`] e [`file_restore::restore`]; o banco fica intocado em
/// qualquer falha.
pub async fn restore(
    db: &DatabaseConnection,
    memories: &IdKeyedMemories,
    destination: &Destination,
    key: &str,
) -> AppResult<Restored> {
    let (body, _) = read(destination, key).await?;
    file_restore::restore(
        db,
        None,
        memories,
        std::io::Cursor::new(body),
        None,
        Some(destination),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::storage::{config::LocalConfig, local::LocalExplorer};
    use chrono::TimeZone;
    use std::path::Path;

    #[test]
    fn o_nome_carrega_o_instante_em_largura_fixa() {
        let at = Utc.with_ymd_and_hms(2026, 3, 7, 4, 5, 6).unwrap();
        let name = file_name_for(at, "1a2b3c4d");
        assert_eq!(name, "netmonitor-backup-20260307-040506-1a2b3c4d.json");
        assert_eq!(
            parse_name(&name),
            Some(("20260307-040506", Some("1a2b3c4d")))
        );
    }

    #[test]
    fn so_e_backup_o_que_esta_na_pasta_e_tem_o_formato() {
        assert!(is_backup_key(
            "netmonitor-backups/netmonitor-backup-20260307-040506.json"
        ));
        // Arquivo do operador no mesmo bucket: a retenção não pode tocá-lo.
        for other in [
            "netmonitor-backups/notas.txt",
            "netmonitor-backups/netmonitor-backup-ontem.json",
            "netmonitor-backup-20260307-040506.json",
            "outra/netmonitor-backups/netmonitor-backup-20260307-040506.json",
            "netmonitor-backups/netmonitor-backup-20260307-040506.json.bak",
            "netmonitor-backups/netmonitor-backup-20260307-040506-antigo.json",
            "netmonitor-backups/netmonitor-backup-20260307-é40506.json",
        ] {
            assert!(!is_backup_key(other), "aceitou {other}");
        }
    }

    async fn explorer_with(names: &[&str]) -> (tempfile::TempDir, LocalExplorer) {
        let dir = tempfile::tempdir().expect("temporário");
        let folder = dir.path().join(BACKUP_DIR);
        tokio::fs::create_dir_all(&folder).await.unwrap();
        for name in names {
            tokio::fs::write(folder.join(name), b"{}").await.unwrap();
        }
        let explorer = LocalExplorer::new(&LocalConfig::default(), dir.path()).unwrap();
        (dir, explorer)
    }

    #[tokio::test]
    async fn a_listagem_vem_da_mais_recente_e_ignora_o_resto() {
        let (_dir, explorer) = explorer_with(&[
            "netmonitor-backup-20260101-000000.json",
            "netmonitor-backup-20260301-000000.json",
            "leia-me.txt",
            "netmonitor-backup-20260201-000000.json",
        ])
        .await;

        let names: Vec<String> = list_with(&explorer)
            .await
            .unwrap()
            .into_iter()
            .map(|entry| entry.name)
            .collect();
        assert_eq!(
            names,
            vec![
                "netmonitor-backup-20260301-000000.json",
                "netmonitor-backup-20260201-000000.json",
                "netmonitor-backup-20260101-000000.json",
            ]
        );
    }

    #[tokio::test]
    async fn a_retencao_apaga_so_as_copias_antigas_do_sistema() {
        let (dir, explorer) = explorer_with(&[
            "netmonitor-backup-20260101-000000.json",
            "netmonitor-backup-20260201-000000.json",
            "netmonitor-backup-20260301-000000.json",
            "leia-me.txt",
        ])
        .await;

        let entries = list_with(&explorer).await.unwrap();
        assert_eq!(prune(&explorer, &entries, 2, "").await, 1);

        let folder = dir.path().join(BACKUP_DIR);
        assert!(!folder
            .join("netmonitor-backup-20260101-000000.json")
            .exists());
        assert!(folder
            .join("netmonitor-backup-20260301-000000.json")
            .exists());
        assert!(
            folder.join("leia-me.txt").exists(),
            "apagou arquivo do operador"
        );
    }

    #[tokio::test]
    async fn uma_pasta_sem_backups_lista_vazio() {
        let dir = tempfile::tempdir().unwrap();
        let explorer = LocalExplorer::new(&LocalConfig::default(), dir.path()).unwrap();
        assert!(list_with(&explorer).await.unwrap().is_empty());
        assert!(Path::new(dir.path()).exists());
    }

    #[test]
    fn so_o_agente_que_o_operador_cadastrou_conta() {
        let agora: sea_orm::prelude::DateTimeWithTimeZone = Utc::now().into();
        let agente = |configuration| probes::Model {
            id: 1,
            site_id: None,
            name: "filial".into(),
            token_hash: String::new(),
            status: "online".into(),
            version: None,
            last_seen_at: None,
            registered_at: None,
            revoked_at: None,
            configuration,
            created_at: agora,
            updated_at: agora,
            device_id: None,
            refused_protocol: None,
            refused_at: None,
        };
        let com = |json| is_registered_by_operator(&agente(Some(json)));
        assert!(com(serde_json::json!({ "role": "agent" })));
        assert!(is_registered_by_operator(&agente(None)));
        assert!(!com(serde_json::json!({ "role": "agent", "local": true })));
        assert!(!com(serde_json::json!({ "role": "vpn" })));
    }

    fn copia(stamp: &str, tag: Option<&str>) -> BackupEntry {
        let name = match tag {
            Some(tag) => format!("{FILE_PREFIX}{stamp}-{tag}{FILE_SUFFIX}"),
            None => format!("{FILE_PREFIX}{stamp}{FILE_SUFFIX}"),
        };
        BackupEntry {
            key: format!("{BACKUP_DIR}/{name}"),
            name,
            size: Some(2),
            last_modified: None,
            same_installation: tag.map(|tag| tag == "aaaaaaaa"),
        }
    }

    fn vencidas(entries: &[BackupEntry], retention: i32, nova: &str) -> Vec<String> {
        expired(entries, retention, nova)
            .into_iter()
            .map(|entry| entry.name.clone())
            .collect()
    }

    /// Dois NetMonitor no mesmo bucket: reter uma cópia aqui não pode apagar
    /// as de lá, nem as antigas de que não se sabe o dono.
    #[test]
    fn a_retencao_nao_toca_nas_copias_de_outra_instalacao() {
        let entries = [
            copia("20260305-000000", Some("aaaaaaaa")),
            copia("20260304-000000", Some("bbbbbbbb")),
            copia("20260303-000000", Some("aaaaaaaa")),
            copia("20260302-000000", None),
        ];
        assert_eq!(
            vencidas(&entries, 1, &entries[0].name),
            vec![entries[2].name.clone()]
        );
    }

    #[test]
    fn as_copias_antigas_sem_instalacao_seguem_na_retencao_quando_sao_daqui() {
        let entries = [
            copia("20260305-000000", Some("aaaaaaaa")),
            copia("20260304-000000", None),
            copia("20260303-000000", None),
        ];
        assert_eq!(
            vencidas(&entries, 2, &entries[0].name),
            vec![entries[2].name.clone()]
        );
        // Uma sem nome mais nova que a nossa: outro NetMonitor, ainda na
        // versão anterior, grava no mesmo destino.
        let dividido = [
            copia("20260306-000000", None),
            copia("20260305-000000", Some("aaaaaaaa")),
            copia("20260304-000000", None),
        ];
        assert!(vencidas(&dividido, 1, &dividido[1].name).is_empty());
    }

    /// O relógio esteve adiantado: a cópia de agora é a "mais antiga" no nome.
    #[test]
    fn a_retencao_nunca_apaga_a_copia_que_acabou_de_subir() {
        let entries = [
            copia("20350101-000000", Some("aaaaaaaa")),
            copia("20260305-000000", Some("aaaaaaaa")),
        ];
        assert!(vencidas(&entries, 1, &entries[1].name).is_empty());
    }

    /// O destino aceitou um envio cortado: não é sucesso, e as boas ficam.
    #[tokio::test]
    async fn copia_que_chega_cortada_falha_e_preserva_as_anteriores() {
        let nova = file_name_for(Utc::now(), &installation_tag());
        let (dir, explorer) =
            explorer_with(&["netmonitor-backup-20260101-000000.json", &nova]).await;
        let sent = BackupEntry {
            key: format!("{BACKUP_DIR}/{nova}"),
            name: nova.clone(),
            size: Some(9_999),
            last_modified: None,
            same_installation: Some(true),
        };
        let erro = confirm_and_prune(&explorer, 1, &sent, Some(1))
            .await
            .unwrap_err();
        assert!(erro.to_string().contains("incompleta"), "{erro}");
        let pasta = dir.path().join(BACKUP_DIR);
        let anterior = pasta.join("netmonitor-backup-20260101-000000.json");
        assert!(anterior.exists());
        assert!(!pasta.join(&nova).exists(), "a cortada não fica na lista");

        // Com o tamanho certo, a retenção segue — menos num sistema vazio.
        tokio::fs::write(pasta.join(&nova), b"{}").await.unwrap();
        let inteira = BackupEntry {
            size: Some(2),
            ..sent
        };
        let vazio = confirm_and_prune(&explorer, 1, &inteira, None).await;
        assert_eq!(vazio.unwrap(), 0);
        assert!(anterior.exists());
        assert_eq!(
            confirm_and_prune(&explorer, 1, &inteira, Some(1))
                .await
                .unwrap(),
            1
        );
    }
}
