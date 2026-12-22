//! Uma execução de backup de banco, e a restauração a partir dela.
//!
//! Backup: para cada banco da conexão, dump num arquivo temporário → envio ao
//! armazenamento → uma linha em `database_backups` → retenção. Um banco que
//! falha não impede os outros; o resumo vai para o cadastro da conexão.
//!
//! Pela ponte de um agente, o dump que perde o canal é refeito do zero
//! ([`Reached::retrying`]) na mesma linha do histórico. A restauração não:
//! reaplicar um arquivo pela metade não é seguro, e ela falha com a causa.
//!
//! Substituir um banco no PostgreSQL é uma transação: ou entra tudo, ou nada
//! muda. No MySQL/MariaDB o `DROP DATABASE` não volta atrás, então o conteúdo
//! atual é copiado antes ([`Trigger::PreRestore`]) e devolvido se a
//! restauração falhar no meio.
//!
//! As duas operações rodam em segundo plano: a rota devolve o andamento inicial
//! e o resto chega pelo SSE ([`super::jobs`]). A trava ([`RunGuard`]) é pega
//! **antes** de devolver, para o segundo clique receber `409` na hora, e não
//! um job que falha depois.

use std::{
    collections::HashMap,
    path::Path,
    time::{Duration, Instant, SystemTime},
};

use chrono::{DateTime, Utc};
use loco_rs::app::AppContext;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder,
    QuerySelect, Set,
};
use tokio::io::AsyncWriteExt;

use super::{
    dump::{create_private, DumpFile, DumpStats, DumpWriter, TempFile},
    follow::{self, Followed},
    import::{ensure_compatible, inspect},
    jobs::{DatabaseJobKind, DatabaseJobSnapshot, DatabaseJobStatus, Job},
    notify::{self, FailureKind},
    reach::{reach, Reached},
    restore::{LineReader, RestoreStats},
    service::{self, Connection},
    sql::{validate_database_name, validate_existing_name},
    DatabaseError, DatabaseTarget, EngineFamily, RestoreMode,
};
use netmonitor_core::{
    events::EventBus,
    models::{database_backups, database_connections},
    shared::{
        errors::{AppError, AppResult},
        run_guard::RunGuard,
    },
    storage::{self, service::Destination},
};

/// Um backup por conexão de cada vez.
pub const BACKUP_SCOPE: &str = "database-backup";
/// Uma restauração por conexão de cada vez.
pub const RESTORE_SCOPE: &str = "database-restore";

const BACKUP_BUSY: &str = "Já há um backup em andamento para esta conexão";
const RESTORE_BUSY: &str = "Já há uma restauração em andamento nesta conexão";

/// Backup e restauração também se excluem na mesma conexão: um `Replace`
/// apagando o banco no meio do dump gravaria uma cópia pela metade, e o dump
/// leria o banco a meio caminho da restauração. A trava é por conexão, não por
/// banco: o backup cobre todos os bancos dela, e com a lista vazia só descobre
/// quais são depois de conectar.
///
/// Cada lado pega a própria vez **antes** de olhar a do outro: com as duas
/// inserções feitas sob o mesmo mutex, pelo menos um dos dois vê o outro, e
/// nunca os dois seguem juntos. A mensagem diz o que está em curso.
///
/// # Errors
///
/// `409` com a operação em curso.
pub fn acquire_exclusive(kind: DatabaseJobKind, connection_id: i64) -> AppResult<RunGuard> {
    let (own, own_busy, other, other_busy) = match kind {
        DatabaseJobKind::Backup => (
            BACKUP_SCOPE,
            BACKUP_BUSY,
            RESTORE_SCOPE,
            "Há uma restauração em andamento nesta conexão — aguarde terminar para fazer o backup",
        ),
        DatabaseJobKind::Restore => (
            RESTORE_SCOPE,
            RESTORE_BUSY,
            BACKUP_SCOPE,
            "Há um backup em andamento nesta conexão — aguarde terminar para restaurar",
        ),
    };
    let guard = RunGuard::acquire(own, connection_id, own_busy)?;
    if RunGuard::is_running(other, connection_id) {
        return Err(AppError::conflict(other_busy));
    }
    Ok(guard)
}

/// Remove a conexão e o histórico dela, se nada estiver em curso.
///
/// Apagá-la no meio de um backup deixaria no armazenamento um arquivo que
/// nenhuma linha do histórico conhece; no meio de uma restauração, um banco
/// pela metade sem a tela que o explica.
///
/// # Errors
///
/// `409` com a operação em curso; `404`; erro do banco.
pub async fn delete_connection(
    db: &DatabaseConnection,
    id: i64,
) -> AppResult<database_connections::Model> {
    let _backup = RunGuard::acquire(
        BACKUP_SCOPE,
        id,
        "Há um backup em andamento nesta conexão — aguarde terminar para removê-la",
    )?;
    let _restore = RunGuard::acquire(
        RESTORE_SCOPE,
        id,
        "Há uma restauração em andamento nesta conexão — aguarde terminar para removê-la",
    )?;
    service::delete(db, id).await
}

/// Sem um byte novo do servidor por este tempo, a conexão morreu sem avisar
/// (NAT, VPN ou cabo): sem o teto, o dump esperaria para sempre — e, com ele,
/// a fila dos backups automáticos de todas as conexões.
const DUMP_STALL: Duration = Duration::from_secs(15 * 60);

/// Temporário mais velho que isto é resto de um processo que morreu.
const TEMP_MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);

const TEMP_PREFIXES: [&str; 3] = [
    "netmonitor-db-",
    "netmonitor-restore-",
    "netmonitor-import-",
];

const HISTORY_LIMIT: u64 = 500;

pub const STATUS_RUNNING: &str = "running";
pub const STATUS_SUCCESS: &str = "success";
pub const STATUS_FAILED: &str = "failed";

/// Pasta dos dumps dentro do armazenamento.
pub const BACKUP_DIR: &str = "database-backups";

/// Falhas guardadas no histórico por banco — elas não têm arquivo, e só as
/// recentes ajudam a diagnosticar.
const KEEP_FAILED: usize = 10;

/// Quem disparou.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    Manual,
    Scheduled,
    /// Antes de um deploy contínuo (ADR 021).
    PreDeploy,
    /// O conteúdo de um banco MySQL/MariaDB logo antes de ser substituído.
    PreRestore,
}

impl Trigger {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Scheduled => "scheduled",
            Self::PreDeploy => "pre_deploy",
            Self::PreRestore => "pre_restore",
        }
    }
}

/// Trecho de caminho seguro: minúsculas, dígitos e `-`.
#[must_use]
pub fn slug(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    let out = out.trim_matches('-').to_string();
    if out.is_empty() {
        "banco".to_string()
    } else {
        out
    }
}

/// Chave do arquivo no armazenamento.
///
/// Leva o id da conexão além do nome: renomear a conexão não pode misturar as
/// cópias com as de outra que passe a ter o nome antigo.
#[must_use]
pub fn object_key(
    connection: &database_connections::Model,
    database: &str,
    at: DateTime<Utc>,
) -> String {
    let db = slug(database);
    format!(
        "{BACKUP_DIR}/{}-{}/{db}/{db}-{}.sql.gz",
        slug(&connection.name),
        connection.id,
        at.format("%Y%m%d-%H%M%S")
    )
}

/// [`object_key`] com um sufixo antes da extensão.
///
/// O backup usa o id da linha do histórico: `vendas_2026` e `vendas-2026` têm
/// a mesma pasta e, copiados no mesmo segundo, teriam o mesmo arquivo — um
/// sobrescreveria o outro.
#[must_use]
pub fn object_key_with(
    connection: &database_connections::Model,
    database: &str,
    at: DateTime<Utc>,
    suffix: &str,
) -> String {
    let key = object_key(connection, database, at);
    let stem = key.strip_suffix(".sql.gz").unwrap_or(&key);
    format!("{stem}-{suffix}.sql.gz")
}

/// Inicia o backup de uma conexão em segundo plano.
///
/// # Errors
///
/// `409` com outro backup da mesma conexão em andamento; conexão sem
/// armazenamento; armazenamento ou senha ilegíveis.
pub async fn start_backup(
    ctx: &AppContext,
    connection_id: i64,
    trigger: Trigger,
) -> AppResult<DatabaseJobSnapshot> {
    let guard = acquire_exclusive(DatabaseJobKind::Backup, connection_id)?;
    let connection = service::load(&ctx.db, connection_id).await?;
    let destination = destination_of(&ctx.db, &connection).await?;
    let job = Job::start(
        EventBus::from_context(ctx).ok(),
        DatabaseJobKind::Backup,
        connection_id,
        u32::try_from(connection.databases.len()).unwrap_or(0),
    );
    let snapshot = job.snapshot();
    let ctx = ctx.clone();
    tokio::spawn(async move {
        let _guard = guard;
        run_backup(&ctx, &connection, &destination, &job, trigger).await;
    });
    Ok(snapshot)
}

/// Backup antes de um deploy (ADR 021): só volta quando terminou, com os
/// ids das cópias feitas. O deploy só segue se **todos** os bancos foram
/// copiados — atualizar sem a cópia é justamente o que a opção evita.
///
/// # Errors
///
/// `409` com outro backup da conexão em andamento; o motivo da falha.
pub async fn backup_before_deploy(ctx: &AppContext, connection_id: i64) -> AppResult<Vec<i64>> {
    let _guard = acquire_exclusive(DatabaseJobKind::Backup, connection_id)?;
    let connection = service::load(&ctx.db, connection_id).await?;
    let destination = destination_of(&ctx.db, &connection).await?;
    let job = Job::start(
        EventBus::from_context(ctx).ok(),
        DatabaseJobKind::Backup,
        connection_id,
        u32::try_from(connection.databases.len()).unwrap_or(0),
    );
    let started = Utc::now();
    run_backup(ctx, &connection, &destination, &job, Trigger::PreDeploy).await;
    let snapshot = job.snapshot();
    if snapshot.status != DatabaseJobStatus::Success {
        return Err(AppError::validation(
            snapshot
                .message
                .unwrap_or_else(|| "o backup não terminou".to_string()),
        ));
    }
    Ok(
        copies_since(&ctx.db, connection_id, Trigger::PreDeploy, started, None)
            .await?
            .into_iter()
            .map(|row| row.id)
            .collect(),
    )
}

/// As cópias de um gatilho numa janela de tempo — as feitas antes de um
/// deploy, para a tela oferecer a restauração.
///
/// # Errors
///
/// Banco.
pub async fn copies_since(
    db: &DatabaseConnection,
    connection_id: i64,
    trigger: Trigger,
    since: DateTime<Utc>,
    until: Option<DateTime<Utc>>,
) -> AppResult<Vec<database_backups::Model>> {
    let mut query = database_backups::Entity::find()
        .filter(database_backups::Column::ConnectionId.eq(connection_id))
        .filter(database_backups::Column::Trigger.eq(trigger.as_str()))
        .filter(database_backups::Column::StartedAt.gte(since))
        .order_by_asc(database_backups::Column::Id);
    if let Some(until) = until {
        query = query.filter(database_backups::Column::StartedAt.lte(until));
    }
    Ok(query.all(db).await?)
}

/// O armazenamento para onde a conexão manda as cópias.
///
/// # Errors
///
/// Conexão sem armazenamento, ou armazenamento que não abre.
pub async fn destination_of(
    db: &DatabaseConnection,
    connection: &Connection,
) -> AppResult<Destination> {
    let id = connection.row.storage_destination_id.ok_or_else(|| {
        AppError::validation(format!(
            "A conexão \"{}\" não tem armazenamento — edite-a e escolha para onde vão as cópias",
            connection.row.name
        ))
    })?;
    storage::service::load(db, id).await
}

/// Executa o backup de todos os bancos da conexão e grava o resumo nela.
///
/// Não devolve erro: cada falha fica no histórico do banco e no resumo da
/// conexão, que é o que a tela e o agendador leem.
pub async fn run_backup(
    ctx: &AppContext,
    connection: &Connection,
    destination: &Destination,
    job: &Job,
    trigger: Trigger,
) {
    let db = &ctx.db;
    let (target, mut followed) = follow::follow(ctx, connection, job).await;
    let mut outcome = backup_all(ctx, connection, target, destination, job, trigger).await;
    if matches!(followed, Followed::Unchanged) && never_reached(&outcome) {
        if let Some((recovered_target, recovered)) =
            follow::recover_after_unreachable(ctx, connection, job).await
        {
            followed = recovered;
            outcome =
                backup_all(ctx, connection, recovered_target, destination, job, trigger).await;
        }
    }

    let (ok, message) = match &outcome {
        Ok(summary) if summary.failures.is_empty() => (
            true,
            format!(
                "{} {} para {}",
                list_names(&summary.copied),
                if summary.copied.len() == 1 {
                    "copiado"
                } else {
                    "copiados"
                },
                destination.row.name
            ),
        ),
        Ok(summary) => (false, summary.failures.join("; ")),
        Err(error) => (false, error.to_string()),
    };
    let message = with_note(message, &followed);
    let mut row: database_connections::ActiveModel = connection.row.clone().into();
    row.last_backup_at = Set(Some(Utc::now().into()));
    row.last_backup_status = Set(Some(
        if ok { STATUS_SUCCESS } else { STATUS_FAILED }.to_string(),
    ));
    row.last_backup_error = Set((!ok).then(|| message.clone()));
    if let Err(error) = row.update(db).await {
        tracing::warn!(%error, "não foi possível gravar o resultado do backup de banco");
    }
    // A tela sai do "em andamento" antes dos avisos externos, que podem demorar.
    job.finish(ok, message.clone());
    service::publish_updated(ctx).await;
    if !ok {
        notify::send_failure(
            ctx,
            FailureKind::Backup,
            &connection.row.name,
            connection.row.id,
            Some(&destination.row.name),
            Some(trigger.as_str()),
            &message,
        )
        .await;
    }
}

/// Nada foi copiado e tudo falhou por rede: reencontrar o endereço do contêiner
/// pode salvar a execução. Com a lista de bancos escolhida, a falha de cada um
/// vem no resumo, não como erro da execução.
fn never_reached(outcome: &AppResult<Summary>) -> bool {
    match outcome {
        Err(error) => follow::is_unreachable_message(&error.to_string()),
        Ok(summary) => {
            summary.copied.is_empty()
                && !summary.failures.is_empty()
                && summary
                    .failures
                    .iter()
                    .all(|failure| follow::is_unreachable_message(failure))
        }
    }
}

/// O resumo com o que o acompanhamento do contêiner fez, quando fez algo.
fn with_note(message: String, followed: &Followed) -> String {
    match followed.note() {
        Some(note) => format!("{message} — {note}"),
        None => message,
    }
}

/// "vendas", "vendas e estoque", "vendas, estoque e mais 3".
fn list_names(names: &[String]) -> String {
    match names {
        [] => "Nenhum banco".to_string(),
        [one] => one.clone(),
        [a, b] => format!("{a} e {b}"),
        [a, b, rest @ ..] => format!("{a}, {b} e mais {}", rest.len()),
    }
}

/// O que uma execução fez, banco a banco.
struct Summary {
    copied: Vec<String>,
    /// `"vendas: mensagem"`.
    failures: Vec<String>,
}

/// `Err` só quando nem deu para começar; falha de um banco vai no resumo.
async fn backup_all(
    ctx: &AppContext,
    connection: &Connection,
    target: DatabaseTarget,
    destination: &Destination,
    job: &Job,
    trigger: Trigger,
) -> AppResult<Summary> {
    let db = &ctx.db;
    let explorer = destination.explorer()?;
    if connection.row.via_probe_id.is_some() {
        job.milestone("Abrindo a ponte pelo agente");
    }
    // A ponte (se houver) vive até o último banco ser copiado.
    let reached = reach(ctx, target, connection.row.via_probe_id).await?;
    let databases = if connection.databases.is_empty() {
        let driver = connection.engine.driver();
        reached
            .retrying(job, || driver.probe(&reached.target))
            .await?
            .value
            .databases
    } else {
        connection.databases.clone()
    };
    if databases.is_empty() {
        return Err(AppError::business_rule(
            "Nenhum banco encontrado nesta conexão",
        ));
    }
    job.total(u32::try_from(databases.len()).unwrap_or(u32::MAX));

    let mut summary = Summary {
        copied: Vec::new(),
        failures: Vec::new(),
    };
    let run = Run {
        db,
        connection,
        destination,
        explorer: explorer.as_ref(),
        reached: &reached,
        job,
        trigger,
    };
    for database in &databases {
        job.begin_database(database);
        match backup_one(&run, database).await {
            Ok(_) => summary.copied.push(database.clone()),
            Err(error) => summary.failures.push(format!("{database}: {error}")),
        }
        job.database_done();
    }
    Ok(summary)
}

/// O que é igual para todos os bancos de uma execução.
struct Run<'a> {
    db: &'a DatabaseConnection,
    connection: &'a Connection,
    destination: &'a Destination,
    explorer: &'a dyn storage::StorageExplorer,
    /// Já resolvido: direto ou a ponta local da ponte do agente.
    reached: &'a Reached,
    job: &'a Job,
    trigger: Trigger,
}

/// Uma cópia feita, com o arquivo local ainda à mão.
struct Copied {
    row: database_backups::Model,
    local: TempFile,
}

async fn backup_one(run: &Run<'_>, database: &str) -> AppResult<Copied> {
    let Run {
        db,
        connection,
        destination,
        explorer,
        reached,
        job,
        trigger,
    } = *run;
    let started = Utc::now();
    let history = database_backups::ActiveModel {
        connection_id: Set(connection.row.id),
        database_name: Set(database.to_string()),
        storage_destination_id: Set(Some(destination.row.id)),
        status: Set(STATUS_RUNNING.to_string()),
        warnings: Set(serde_json::json!([])),
        trigger: Set(trigger.as_str().to_string()),
        started_at: Set(started.into()),
        ..Default::default()
    }
    .insert(db)
    .await?;

    // Apagado ao sair de escopo, inclusive se a rotina for interrompida.
    let temp = TempFile(std::env::temp_dir().join(format!(
        "netmonitor-db-{}-{}.sql.gz",
        connection.row.id,
        uuid::Uuid::new_v4()
    )));
    let result = async {
        // Cada tentativa recria o arquivo: refazer é começar do zero.
        let attempted = reached
            .retrying(job, || {
                job.reset_database_progress();
                dump_to(connection, &reached.target, database, &temp.0, job)
            })
            .await?;
        let (mut stats, file) = attempted.value;
        if attempted.attempts > 1 {
            stats.warnings.push(format!(
                "O canal com o agente caiu durante a cópia; ela foi refeita do zero e \
                 concluída na tentativa {}",
                attempted.attempts
            ));
        }
        if stats.tables == 0 {
            stats.warnings.push(
                "nenhuma tabela encontrada — confira se é o banco certo e se o usuário do \
                 backup enxerga as tabelas dele"
                    .to_string(),
            );
        }
        job.milestone("Enviando ao armazenamento");
        let key = object_key_with(&connection.row, database, started, &history.id.to_string());
        storage::service::put_and_remember(db, destination, explorer, &key, &file.path).await?;
        Ok::<_, AppError>((stats, file, key))
    }
    .await;

    let elapsed = (Utc::now() - started).num_milliseconds();
    let mut row: database_backups::ActiveModel = history.into();
    row.duration_ms = Set(elapsed);
    row.finished_at = Set(Some(Utc::now().into()));
    match result {
        Ok((stats, file, key)) => {
            row.status = Set(STATUS_SUCCESS.to_string());
            // Um ciclo de recuperação noutro processo pode ter anotado
            // "interrompido" nesta linha.
            row.error = Set(None);
            row.object_key = Set(Some(key.clone()));
            row.size_bytes = Set(i64::try_from(file.size).ok());
            row.checksum = Set(Some(file.checksum));
            row.tables = Set(i32::try_from(stats.tables).unwrap_or(i32::MAX));
            row.rows = Set(i64::try_from(stats.rows).unwrap_or(i64::MAX));
            row.warnings = Set(serde_json::json!(stats.warnings));
            let row = match row.update(db).await {
                Ok(row) => row,
                Err(error) => {
                    // Sem a linha, o arquivo ficaria fora do histórico e da retenção.
                    if let Err(cleanup) = explorer.delete_object(&key, false).await {
                        tracing::warn!(%cleanup, key, "cópia ficou no armazenamento sem histórico");
                    }
                    return Err(error.into());
                }
            };
            // A cópia de segurança não empurra outra para fora: pode ser
            // justamente a que o operador está restaurando.
            if trigger != Trigger::PreRestore {
                if let Err(error) = prune(db, connection, database).await {
                    tracing::warn!(%error, database, "retenção dos backups de banco falhou");
                }
            }
            Ok(Copied { row, local: temp })
        }
        Err(error) => {
            row.status = Set(STATUS_FAILED.to_string());
            row.error = Set(Some(error.to_string()));
            row.update(db).await?;
            Err(error)
        }
    }
}

/// Uma tentativa de dump de `database` em `path`.
async fn dump_to(
    connection: &Connection,
    target: &DatabaseTarget,
    database: &str,
    path: &std::path::Path,
    job: &Job,
) -> Result<(DumpStats, DumpFile), DatabaseError> {
    let mut writer = DumpWriter::create(path).await?;
    let stats = tokio::select! {
        stats = connection.engine.driver().dump(target, database, &mut writer, job) => stats?,
        () = stalled(job, DUMP_STALL) => {
            return Err(DatabaseError::Dropped(format!(
                "o servidor ficou {} minutos sem enviar nada",
                DUMP_STALL.as_secs() / 60
            )))
        }
    };
    Ok((stats, writer.finish().await?))
}

/// Volta quando o job passa `limit` sem nenhum avanço.
async fn stalled(job: &Job, limit: Duration) {
    loop {
        let idle = job.idle_for(Instant::now());
        if idle >= limit {
            return;
        }
        tokio::time::sleep(limit - idle).await;
    }
}

/// Apaga da pasta temporária os dumps que um processo morto deixou: levam os
/// dados do banco e ocupam disco.
pub fn sweep_temp_files(dir: &Path, now: SystemTime) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.ends_with(".sql.gz") && TEMP_PREFIXES.iter().any(|p| name.starts_with(p))
        })
        .filter(|entry| {
            entry
                .metadata()
                .and_then(|meta| meta.modified())
                .ok()
                .and_then(|modified| now.duration_since(modified).ok())
                .is_some_and(|age| age > TEMP_MAX_AGE)
        })
        .filter(|entry| std::fs::remove_file(entry.path()).is_ok())
        .count()
}

/// Apaga as cópias além da retenção — o arquivo e a linha.
///
/// O arquivo é apagado do armazenamento **em que foi gravado**, que pode não
/// ser o atual da conexão: trocar de destino não pode deixar órfãs as cópias
/// antigas.
async fn prune(db: &DatabaseConnection, connection: &Connection, database: &str) -> AppResult<()> {
    let keep = usize::try_from(connection.row.backup_retention.max(1)).unwrap_or(1);
    let history = database_backups::Entity::find()
        .filter(database_backups::Column::ConnectionId.eq(connection.row.id))
        .filter(database_backups::Column::DatabaseName.eq(database))
        .order_by_desc(database_backups::Column::StartedAt)
        .all(db)
        .await?;
    let (successes, failures): (Vec<_>, Vec<_>) = history
        .into_iter()
        .filter(|row| row.status != STATUS_RUNNING)
        .partition(|row| row.status == STATUS_SUCCESS);

    let mut explorers: HashMap<i64, OldStorage> = HashMap::new();
    let mut delete_ids: Vec<i64> = Vec::new();
    for old in successes.into_iter().skip(keep) {
        let mut can_delete_row = true;
        if let (Some(destination_id), Some(key)) = (old.storage_destination_id, &old.object_key) {
            if let std::collections::hash_map::Entry::Vacant(slot) = explorers.entry(destination_id)
            {
                let opened = storage::service::load(db, destination_id)
                    .await
                    .and_then(|destination| destination.explorer());
                slot.insert(OldStorage::classify(destination_id, opened));
            }
            match explorers.get(&destination_id) {
                Some(OldStorage::Ready(explorer)) => {
                    match explorer.delete_object(key, false).await {
                        Ok(()) | Err(storage::StorageError::NotFound(_)) => {}
                        Err(error) => {
                            tracing::warn!(%error, backup_id = old.id, key, "falha ao remover cópia antiga do armazenamento; mantendo registro para próxima retenção");
                            can_delete_row = false;
                        }
                    }
                }
                Some(OldStorage::Unavailable) => can_delete_row = false,
                Some(OldStorage::Gone) | None => {}
            }
        }
        if can_delete_row {
            delete_ids.push(old.id);
        }
    }
    delete_ids.extend(failures.into_iter().skip(KEEP_FAILED).map(|old| old.id));
    if !delete_ids.is_empty() {
        database_backups::Entity::delete_many()
            .filter(database_backups::Column::Id.is_in(delete_ids))
            .exec(db)
            .await?;
    }
    Ok(())
}

/// O armazenamento de uma cópia além da retenção.
enum OldStorage {
    Ready(Box<dyn storage::StorageExplorer>),
    /// O cadastro foi removido: o arquivo ficou inalcançável, a linha pode ir.
    Gone,
    /// Existe mas não abriu agora (banco, chave, configuração): a linha fica
    /// para a próxima retenção, senão o arquivo vira órfão fora dela.
    Unavailable,
}

impl OldStorage {
    fn classify(destination_id: i64, opened: AppResult<Box<dyn storage::StorageExplorer>>) -> Self {
        match opened {
            Ok(explorer) => Self::Ready(explorer),
            Err(AppError::NotFound(_)) => Self::Gone,
            Err(error) => {
                tracing::warn!(%error, destination_id, "armazenamento da cópia antiga não abre; mantendo registro para próxima retenção");
                Self::Unavailable
            }
        }
    }
}

const INTERRUPTED: &str = "Interrompido por reinício do servidor antes de concluir";

/// Marca linhas `running` órfãs (sem `RunGuard` ativo no processo) como
/// `failed`, evitando histórico preso após queda ou reinício do servidor.
///
/// A conexão também fica como falha: a agenda espera a janela de nova tentativa
/// em vez de recomeçar a cada subida — um dump que derruba o processo entraria
/// em laço —, e a tela não mostra o sucesso antigo como se fosse o último.
///
/// # Errors
///
/// Erro do banco.
pub async fn recover_stuck_running(db: &DatabaseConnection) -> AppResult<u64> {
    let stuck = database_backups::Entity::find()
        .filter(database_backups::Column::Status.eq(STATUS_RUNNING))
        .all(db)
        .await?;
    let now = Utc::now();
    let mut recovered = 0_u64;
    for row in stuck {
        if RunGuard::is_running(BACKUP_SCOPE, row.connection_id) {
            continue;
        }
        if row.trigger != Trigger::PreRestore.as_str() {
            mark_interrupted(db, row.connection_id, row.started_at.into(), now).await?;
        }
        let mut active: database_backups::ActiveModel = row.into();
        active.status = Set(STATUS_FAILED.to_string());
        active.error = Set(Some(INTERRUPTED.to_string()));
        active.finished_at = Set(Some(now.into()));
        active.update(db).await?;
        recovered += 1;
    }
    Ok(recovered)
}

async fn mark_interrupted(
    db: &DatabaseConnection,
    connection_id: i64,
    started: DateTime<Utc>,
    now: DateTime<Utc>,
) -> AppResult<()> {
    let connection = service::find(db, connection_id).await?;
    if connection.last_backup_at.is_some_and(|at| at > started) {
        return Ok(());
    }
    let mut active: database_connections::ActiveModel = connection.into();
    active.last_backup_at = Set(Some(now.into()));
    active.last_backup_status = Set(Some(STATUS_FAILED.to_string()));
    active.last_backup_error = Set(Some(INTERRUPTED.to_string()));
    active.update(db).await?;
    Ok(())
}

/// Histórico de uma conexão, mais recentes primeiro.
///
/// # Errors
///
/// Erro do banco.
pub async fn history(
    db: &DatabaseConnection,
    connection_id: i64,
) -> AppResult<Vec<database_backups::Model>> {
    Ok(database_backups::Entity::find()
        .filter(database_backups::Column::ConnectionId.eq(connection_id))
        .order_by_desc(database_backups::Column::StartedAt)
        .limit(HISTORY_LIMIT)
        .all(db)
        .await?)
}

/// Baixa a cópia para um temporário local privado, apagado quando o
/// [`TempFile`] devolvido sair de escopo.
async fn download_private(
    explorer: &dyn storage::StorageExplorer,
    key: &str,
    connection_id: i64,
    job: &Job,
) -> AppResult<TempFile> {
    job.milestone("Baixando a cópia");
    let temp = TempFile(std::env::temp_dir().join(format!(
        "netmonitor-restore-{connection_id}-{}.sql.gz",
        uuid::Uuid::new_v4()
    )));
    let mut reader = explorer.read_object(key).await.map_err(AppError::from)?;
    let mut file = create_private(&temp.0)
        .await
        .map_err(|error| AppError::from(DatabaseError::io(error)))?;
    tokio::io::copy(&mut reader, &mut file)
        .await
        .map_err(|error| AppError::from(DatabaseError::io(error)))?;
    file.flush()
        .await
        .map_err(|error| AppError::from(DatabaseError::io(error)))?;
    Ok(temp)
}

pub(crate) async fn open_local(path: &std::path::Path) -> AppResult<storage::ObjectReader> {
    let file = tokio::fs::File::open(path)
        .await
        .map_err(|error| AppError::from(DatabaseError::io(error)))?;
    Ok(Box::pin(file))
}

/// O que a restauração precisa saber.
pub struct RestoreRequest {
    pub backup_id: i64,
    pub target_connection_id: i64,
    pub database: String,
    pub mode: RestoreMode,
}

/// Inicia a restauração de uma cópia em segundo plano.
///
/// # Errors
///
/// Cópia sem arquivo, SGBD diferente, nome inválido, armazenamento removido ou
/// outra restauração na mesma conexão.
pub async fn start_restore(
    ctx: &AppContext,
    request: RestoreRequest,
) -> AppResult<DatabaseJobSnapshot> {
    let backup = database_backups::Entity::find_by_id(request.backup_id)
        .one(&ctx.db)
        .await?
        .ok_or_else(|| AppError::not_found("Backup não encontrado"))?;
    let (Some(key), STATUS_SUCCESS) = (backup.object_key.clone(), backup.status.as_str()) else {
        return Err(AppError::validation(
            "Só uma cópia concluída pode ser restaurada",
        ));
    };
    let source = service::find(&ctx.db, backup.connection_id).await?;
    let target = service::load(&ctx.db, request.target_connection_id).await?;
    let source_engine = super::DatabaseEngine::parse(&source.engine)?;
    if source_engine.family() != target.engine.family() {
        let label = source_engine.label();
        return Err(AppError::validation(format!(
            "Uma cópia de {label} só restaura em {label}"
        )));
    }
    let database = request.database.trim();
    let database = match request.mode {
        RestoreMode::NewDatabase => validate_database_name(database),
        // Existe: o servidor já aceitou o nome, e o driver confere que está lá.
        RestoreMode::Replace => validate_existing_name(target.engine.family(), database),
    }
    .map_err(AppError::from)?
    .to_string();
    let destination_id = backup
        .storage_destination_id
        .ok_or_else(|| AppError::business_rule("O armazenamento desta cópia foi removido"))?;
    let destination = storage::service::load(&ctx.db, destination_id).await?;

    let guard = acquire_exclusive(DatabaseJobKind::Restore, target.row.id)?;
    let job = Job::start(
        EventBus::from_context(ctx).ok(),
        DatabaseJobKind::Restore,
        target.row.id,
        1,
    );
    job.begin_database(&database);
    let snapshot = job.snapshot();
    let plan = RestorePlan {
        key,
        checksum: backup.checksum.clone(),
        destination,
        target,
        database,
        mode: request.mode,
    };
    let ctx = ctx.clone();
    tokio::spawn(async move {
        let _guard = guard;
        let result = run_restore(&ctx, &plan, &job).await;
        let RestorePlan {
            destination,
            target,
            database,
            ..
        } = &plan;
        match result {
            Ok(stats) => {
                job.database_done();
                let mut message = format!(
                    "Banco \"{database}\" restaurado: {} comandos, {} linhas",
                    stats.statements, stats.rows
                );
                for warning in &stats.warnings {
                    message.push_str(". Atenção: ");
                    message.push_str(warning);
                }
                job.finish(true, message);
            }
            Err(error) => {
                let message = error.to_string();
                job.finish(false, message.clone());
                notify::send_failure(
                    &ctx,
                    FailureKind::Restore,
                    &target.row.name,
                    target.row.id,
                    Some(&destination.row.name),
                    Some("manual"),
                    &message,
                )
                .await;
            }
        }
        // A cópia de segurança pode ter entrado no histórico.
        service::publish_updated(&ctx).await;
    });
    Ok(snapshot)
}

/// Uma restauração já validada e com a vez garantida.
struct RestorePlan {
    key: String,
    checksum: Option<String>,
    destination: Destination,
    target: Connection,
    database: String,
    mode: RestoreMode,
}

/// Nada toca no banco antes de a cópia estar inteira aqui e conferida: gzip,
/// soma e SGBD. Ler do temporário também evita que o armazenamento feche a
/// leitura enquanto o servidor passa minutos num comando.
async fn run_restore(ctx: &AppContext, plan: &RestorePlan, job: &Job) -> AppResult<RestoreStats> {
    let RestorePlan {
        key,
        checksum,
        destination,
        target,
        database,
        mode,
    } = plan;
    let explorer = destination.explorer()?;
    let local = download_private(explorer.as_ref(), key, target.row.id, job).await?;
    job.milestone("Verificando integridade do backup");
    let inspected = inspect(open_local(&local.0).await?).await?;
    if checksum
        .as_ref()
        .is_some_and(|expected| *expected != inspected.checksum)
    {
        return Err(DatabaseError::Checksum.into());
    }
    ensure_compatible(inspected.header.engine, target.engine, &target.row.name)?;

    let (address, followed) = follow::follow(ctx, target, job).await;
    if let (RestoreMode::Replace, Followed::Unavailable(reason)) = (mode, &followed) {
        // O endereço salvo pode já ser de outro contêiner.
        return Err(AppError::business_rule(format!(
            "Nada foi alterado: não foi possível conferir se o endereço salvo ainda é do \
             contêiner desta conexão ({reason}). Reencontre o endereço ou desvincule o \
             contêiner antes de substituir o banco"
        )));
    }
    if target.row.via_probe_id.is_some() {
        job.milestone("Abrindo a ponte pelo agente");
    }
    let reached = reach(ctx, address, target.row.via_probe_id).await?;
    let driver = target.engine.driver();
    if *mode == RestoreMode::NewDatabase || target.engine.family() == EngineFamily::Postgres {
        let mut lines = LineReader::gzip(open_local(&local.0).await?, checksum.clone());
        return Ok(driver
            .restore(&reached.target, database, *mode, &mut lines, job)
            .await?);
    }

    let existing = driver.probe(&reached.target).await?.databases;
    if !existing
        .iter()
        .any(|name| name.eq_ignore_ascii_case(database))
    {
        return Err(AppError::conflict(format!(
            "O banco \"{database}\" não existe para ser substituído"
        )));
    }
    let run = Run {
        db: &ctx.db,
        connection: target,
        destination,
        explorer: explorer.as_ref(),
        reached: &reached,
        job,
        trigger: Trigger::PreRestore,
    };
    let safety = backup_one(&run, database).await.map_err(|error| {
        AppError::business_rule(format!(
            "Nada foi alterado: não foi possível guardar o conteúdo atual antes de substituir \
             ({error}). Para restaurar sem mexer nele, use um banco novo"
        ))
    })?;
    job.reset_database_progress();
    let mut lines = LineReader::gzip(open_local(&local.0).await?, checksum.clone());
    match driver
        .restore(&reached.target, database, *mode, &mut lines, job)
        .await
    {
        Ok(stats) => Ok(stats),
        Err(error) if error.before_changes() => Err(error.into()),
        Err(error) => Err(put_back(&reached, target, database, &safety, error, job).await),
    }
}

/// Devolve ao banco o que ele tinha antes da restauração que falhou, e diz no
/// erro como ficou.
async fn put_back(
    reached: &Reached,
    target: &Connection,
    database: &str,
    safety: &Copied,
    cause: DatabaseError,
    job: &Job,
) -> AppError {
    job.milestone("A restauração falhou — devolvendo o conteúdo anterior");
    let driver = target.engine.driver();
    let attempt = |mode: RestoreMode| async move {
        let reader = tokio::fs::File::open(&safety.local.0)
            .await
            .map_err(DatabaseError::io)?;
        let mut lines = LineReader::gzip(Box::pin(reader), safety.row.checksum.clone());
        driver
            .restore(&reached.target, database, mode, &mut lines, job)
            .await
    };
    let outcome = reached
        .retrying(job, || async {
            match attempt(RestoreMode::Replace).await {
                // A falha foi entre apagar e recriar: o banco nem existe.
                Err(DatabaseError::Conflict(_)) => attempt(RestoreMode::NewDatabase).await,
                other => other,
            }
        })
        .await;
    AppError::business_rule(match outcome {
        Ok(_) => format!("{cause} — o banco \"{database}\" foi devolvido ao conteúdo anterior"),
        Err(error) => format!(
            "{cause} — e não foi possível devolver o conteúdo anterior ({error}). Ele está \
             guardado no histórico desta conexão, na cópia #{}: restaure-a assim que o servidor \
             responder",
            safety.row.id
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn backup_e_restauracao_se_excluem_na_mesma_conexao_com_a_mensagem_certa() {
        let id = -9_001;
        let backup = acquire_exclusive(DatabaseJobKind::Backup, id).unwrap();
        let busy = acquire_exclusive(DatabaseJobKind::Restore, id).unwrap_err();
        assert!(busy.to_string().contains("backup em andamento"), "{busy}");
        assert!(
            !RunGuard::is_running(RESTORE_SCOPE, id),
            "a recusa solta a vez"
        );
        let again = acquire_exclusive(DatabaseJobKind::Backup, id).unwrap_err();
        assert!(again.to_string().contains("Já há um backup"), "{again}");
        assert!(acquire_exclusive(DatabaseJobKind::Restore, id - 1).is_ok());
        drop(backup);

        let restore = acquire_exclusive(DatabaseJobKind::Restore, id).unwrap();
        let busy = acquire_exclusive(DatabaseJobKind::Backup, id).unwrap_err();
        assert!(
            busy.to_string().contains("restauração em andamento"),
            "{busy}"
        );
        drop(restore);
        assert!(acquire_exclusive(DatabaseJobKind::Backup, id).is_ok());
    }

    #[tokio::test]
    async fn dump_parado_estoura_o_prazo_e_o_que_anda_nao() {
        let job = Job::start(None, DatabaseJobKind::Backup, 1, 1);
        let limit = Duration::from_millis(120);
        for _ in 0..4 {
            tokio::select! {
                () = stalled(&job, limit) => panic!("havia avanço"),
                () = tokio::time::sleep(Duration::from_millis(50)) => {}
            }
            crate::databases::Progress::rows(&job, 1);
        }
        tokio::time::timeout(Duration::from_secs(5), stalled(&job, limit))
            .await
            .expect("sem avanço, volta");
    }

    #[test]
    fn so_o_resto_antigo_de_processo_morto_sai_do_temporario() {
        let dir = tempfile::tempdir().unwrap();
        for name in [
            "netmonitor-db-1-x.sql.gz",
            "outro.sql.gz",
            "netmonitor-db-1.txt",
        ] {
            std::fs::write(dir.path().join(name), b"x").unwrap();
        }
        let now = SystemTime::now();
        assert_eq!(sweep_temp_files(dir.path(), now), 0, "ainda em uso");
        assert_eq!(sweep_temp_files(dir.path(), now + TEMP_MAX_AGE * 2), 1);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn falha_de_rede_em_todos_os_bancos_escolhidos_pede_o_endereco_de_novo() {
        let summary = |copied: &[&str], failures: &[&str]| {
            Ok(Summary {
                copied: copied.iter().map(ToString::to_string).collect(),
                failures: failures.iter().map(ToString::to_string).collect(),
            })
        };
        let refused = "erp: Servidor inalcançável — não foi possível conectar: recusada";
        assert!(never_reached(&summary(&[], &[refused])));
        assert!(!never_reached(&summary(&["rh"], &[refused])));
        assert!(!never_reached(&summary(
            &[],
            &[refused, "rh: senha errada"]
        )));
        assert!(!never_reached(&summary(&[], &[])));
        assert!(never_reached(&Err(AppError::business_rule(refused))));
    }

    #[test]
    fn a_retencao_so_esquece_a_linha_quando_o_armazenamento_sumiu() {
        let gone = OldStorage::classify(1, Err(AppError::not_found("removido")));
        assert!(matches!(gone, OldStorage::Gone));
        let broken = OldStorage::classify(1, Err(AppError::validation("config inválida")));
        assert!(matches!(broken, OldStorage::Unavailable));
    }

    #[test]
    fn resume_a_lista_de_bancos_copiados() {
        let names = |list: &[&str]| list.iter().map(ToString::to_string).collect::<Vec<_>>();
        assert_eq!(list_names(&names(&["erp"])), "erp");
        assert_eq!(list_names(&names(&["erp", "rh"])), "erp e rh");
        assert_eq!(list_names(&names(&["a", "b", "c", "d"])), "a, b e mais 2");
    }

    #[test]
    fn slug_so_tem_minusculas_digitos_e_hifen() {
        assert_eq!(slug("ERP Produção"), "erp-produ-o");
        assert_eq!(slug("vendas_2026"), "vendas-2026");
        assert_eq!(slug("../.."), "banco");
    }

    #[test]
    fn a_chave_separa_conexao_e_banco_e_carrega_o_instante() {
        let now = Utc::now().into();
        let connection = database_connections::Model {
            id: 7,
            name: "ERP".into(),
            engine: "postgres".into(),
            host: "db".into(),
            port: 5432,
            username: "u".into(),
            password_encrypted: String::new(),
            ssl_mode: "prefer".into(),
            databases: serde_json::json!([]),
            storage_destination_id: None,
            via_probe_id: None,
            backup_enabled: false,
            backup_interval_hours: 24,
            backup_retention: 7,
            last_backup_at: None,
            last_backup_status: None,
            last_backup_error: None,
            created_at: now,
            updated_at: now,
            container_host_key: None,
            container_name: None,
            container_project: None,
            container_service: None,
            address_verified_at: None,
        };
        let at = Utc.with_ymd_and_hms(2026, 10, 7, 3, 0, 9).unwrap();
        assert_eq!(
            object_key(&connection, "Vendas", at),
            "database-backups/erp-7/vendas/vendas-20261007-030009.sql.gz"
        );
        // Mesma pasta e mesmo segundo: o id do histórico separa os arquivos.
        assert_ne!(
            object_key_with(&connection, "vendas_2026", at, "41"),
            object_key_with(&connection, "vendas-2026", at, "42")
        );
    }
}
