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
//! restauração falhar no meio. Se for a central que cai, a marca de
//! [`super::safety`] diz ao operador onde está o conteúdo de antes.
//!
//! O operador pode cancelar as duas. O backup para em qualquer ponto e apaga o
//! que tinha feito do banco em curso. A restauração para limpo enquanto o banco
//! não mudou — no PostgreSQL e no banco novo, até o último passo — e, depois do
//! `DROP DATABASE`, cancelar é devolver o conteúdo anterior pelo mesmo caminho
//! da falha. Cancelar não é falha: não avisa ninguém nem conta como cópia.
//!
//! As duas operações rodam em segundo plano: a rota devolve o andamento inicial
//! e o resto chega pelo SSE ([`super::jobs`]). A vez ([`super::turn`]) é pega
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
    jobs::{DatabaseJobKind, DatabaseJobSnapshot, DatabaseJobStatus, Job, Unstoppable},
    notify::{self, FailureKind},
    reach::{reach, Reached},
    restore::{LineReader, RestoreStats},
    safety,
    service::{self, Connection},
    sql::{validate_database_name, validate_existing_name},
    turn, unless_cancelled, DatabaseError, DatabaseTarget, EngineFamily, Progress, RestoreMode,
};
use netmonitor_core::{
    events::EventBus,
    models::{database_backups, database_connections},
    shared::{
        cancellation::{Cancelled, Halted},
        errors::{AppError, AppResult},
    },
    storage::{self, service::Destination},
};

/// Um backup por conexão de cada vez.
pub const BACKUP_SCOPE: &str = "database-backup";
/// Uma restauração por conexão de cada vez.
pub const RESTORE_SCOPE: &str = "database-restore";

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
    let _turn = turn::acquire_removal(db, id).await?;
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

/// Teto de proteção, folgado de propósito: a retenção é por banco, e uma cópia
/// guardada que não aparece no histórico não tem como ser restaurada.
const HISTORY_LIMIT: u64 = 5_000;

pub const STATUS_RUNNING: &str = "running";
pub const STATUS_SUCCESS: &str = "success";
pub const STATUS_FAILED: &str = "failed";
/// O operador cancelou: nem cópia, nem falha.
pub const STATUS_CANCELLED: &str = "cancelled";

/// Começo da falha de envio ao armazenamento. É o que a separa, no resumo da
/// conexão, da falha de alcançar o banco ([`follow::is_unreachable_message`]).
pub const STORAGE_FAILURE: &str = "a cópia não chegou ao destino";

/// Pasta dos dumps dentro do armazenamento.
pub const BACKUP_DIR: &str = "database-backups";

/// Falhas e cancelamentos guardados no histórico por banco — eles não têm
/// arquivo, e só os recentes ajudam a diagnosticar.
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
    let guard = turn::acquire(&ctx.db, DatabaseJobKind::Backup, connection_id).await?;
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
    let _guard = turn::acquire(&ctx.db, DatabaseJobKind::Backup, connection_id).await?;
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
    let (outcome, followed) = copy_all(ctx, connection, destination, job, trigger).await;
    if let (Ok(summary), Some(note)) = (&outcome, job.cancelled_note()) {
        // Um banco que falhou de verdade antes do pedido segue sendo falha.
        if summary.interrupted && summary.failures.is_empty() {
            return record_cancelled(
                ctx,
                connection,
                job,
                trigger,
                cancelled_backup(&note, summary),
            )
            .await;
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
        Ok(summary) => {
            let mut message = summary.failures.join("; ");
            if let (true, Some(note)) = (summary.interrupted, job.cancelled_note()) {
                message.push_str(&format!(". {note} antes de copiar o resto"));
            }
            (false, message)
        }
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

/// Copia os bancos e, se nenhum respondeu, reencontra o contêiner e tenta de
/// novo. Cancelado no caminho, o resumo volta como interrompido.
async fn copy_all(
    ctx: &AppContext,
    connection: &Connection,
    destination: &Destination,
    job: &Job,
    trigger: Trigger,
) -> (AppResult<Summary>, Followed) {
    let Ok((target, followed)) = job
        .switch()
        .guard(follow::follow(ctx, connection, job))
        .await
    else {
        return (Ok(Summary::interrupted()), Followed::NotLinked);
    };
    let outcome = backup_all(ctx, connection, target, destination, job, trigger).await;
    if !matches!(followed, Followed::Unchanged) || !never_reached(&outcome) {
        return (outcome, followed);
    }
    match job
        .switch()
        .guard(follow::recover_after_unreachable(ctx, connection, job))
        .await
    {
        Ok(Some((target, recovered))) => (
            backup_all(ctx, connection, target, destination, job, trigger).await,
            recovered,
        ),
        // Cancelado na segunda chance: o resultado é a falha da primeira.
        Ok(None) | Err(Cancelled) => (outcome, followed),
    }
}

/// "Cancelado por Ana", com o que já estava copiado antes disso.
fn cancelled_backup(note: &str, summary: &Summary) -> String {
    let mut message = note.to_string();
    if !summary.copied.is_empty() {
        message.push_str(&format!(
            ". {} já {}",
            list_names(&summary.copied),
            if summary.copied.len() == 1 {
                "estava copiado"
            } else {
                "estavam copiados"
            }
        ));
    }
    message
}

/// Encerra um backup cancelado, sem aviso de falha.
///
/// A conexão só registra o cancelamento do automático: sem isso ele estaria
/// vencido e recomeçaria no minuto seguinte. O de um backup pedido à mão não
/// muda nada nela — nem adia o próximo automático, nem esconde a falha que
/// ainda está sem conserto.
async fn record_cancelled(
    ctx: &AppContext,
    connection: &Connection,
    job: &Job,
    trigger: Trigger,
    message: String,
) {
    if trigger == Trigger::Scheduled {
        let mut row: database_connections::ActiveModel = connection.row.clone().into();
        row.last_backup_at = Set(Some(Utc::now().into()));
        row.last_backup_status = Set(Some(STATUS_CANCELLED.to_string()));
        row.last_backup_error = Set(None);
        if let Err(error) = row.update(&ctx.db).await {
            tracing::warn!(%error, "não foi possível gravar o cancelamento do backup de banco");
        }
    }
    job.finish_cancelled(message);
    service::publish_updated(ctx).await;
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
#[derive(Default)]
struct Summary {
    copied: Vec<String>,
    /// `"vendas: mensagem"`.
    failures: Vec<String>,
    /// O operador cancelou antes do último banco.
    interrupted: bool,
}

impl Summary {
    fn interrupted() -> Self {
        Self {
            interrupted: true,
            ..Self::default()
        }
    }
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
    let opened = job
        .switch()
        .guard(async {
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
            AppResult::Ok((reached, databases))
        })
        .await;
    // A ponte (se houver) vive até o último banco ser copiado.
    let (reached, databases) = match opened {
        Ok(opened) => opened?,
        Err(Cancelled) => return Ok(Summary::interrupted()),
    };
    if databases.is_empty() {
        return Err(AppError::business_rule(
            "Nenhum banco encontrado nesta conexão",
        ));
    }
    job.total(u32::try_from(databases.len()).unwrap_or(u32::MAX));

    let mut summary = Summary::default();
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
        if job.switch().is_requested() {
            summary.interrupted = true;
            break;
        }
        job.begin_database(database);
        match backup_one(&run, database).await {
            Ok(_) => summary.copied.push(database.clone()),
            Err(Halted::Cancelled) => {
                summary.interrupted = true;
                break;
            }
            Err(Halted::Failed(error)) => summary.failures.push(format!("{database}: {error}")),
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

async fn backup_one(run: &Run<'_>, database: &str) -> Result<Copied, Halted> {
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
    .await
    .map_err(AppError::from)?;

    // Apagado ao sair de escopo, inclusive se a rotina for interrompida.
    let temp = TempFile(std::env::temp_dir().join(format!(
        "netmonitor-db-{}-{}.sql.gz",
        connection.row.id,
        uuid::Uuid::new_v4()
    )));
    let result = async {
        // Cada tentativa recria o arquivo: refazer é começar do zero.
        // Cancelar descarta o dump, e com ele a conexão com o banco.
        let attempted = unless_cancelled(
            job,
            reached.retrying(job, || {
                job.reset_database_progress();
                dump_to(connection, &reached.target, database, &temp.0, job)
            }),
        )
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
        storage::service::put_and_remember_until(
            db,
            destination,
            explorer,
            &key,
            &file.path,
            job.switch().token(),
        )
        .await
        .map_err(|error| match error {
            storage::StorageError::Cancelled => Halted::Cancelled,
            error => Halted::Failed(AppError::business_rule(format!(
                "{STORAGE_FAILURE} \"{}\": {error}",
                destination.row.name
            ))),
        })?;
        Ok::<_, Halted>((stats, file, key))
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
                    return Err(AppError::from(error).into());
                }
            };
            // A cópia de segurança não apaga nada: a mais antiga pode ser
            // justamente a que o operador está restaurando.
            if trigger != Trigger::PreRestore {
                if let Err(error) = prune(db, connection, database).await {
                    tracing::warn!(%error, database, "retenção dos backups de banco falhou");
                }
            }
            Ok(Copied { row, local: temp })
        }
        Err(error) => {
            let (status, reason) = match &error {
                Halted::Cancelled => (
                    STATUS_CANCELLED,
                    job.cancelled_note().unwrap_or_else(|| "Cancelado".into()),
                ),
                Halted::Failed(error) => (STATUS_FAILED, error.to_string()),
            };
            row.status = Set(status.to_string());
            row.error = Set(Some(reason));
            row.update(db).await.map_err(AppError::from)?;
            // Aqui também, e não só no sucesso: um servidor fora do ar falha a
            // cada hora, e o histórico viraria uma lista de falhas.
            if let Err(error) = prune_failures(db, connection.row.id, database).await {
                tracing::warn!(%error, database, "falhas antigas do histórico não removidas");
            }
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
    let dump = connection
        .engine
        .driver()
        .dump(target, database, &mut writer, job);
    let stats = while_moving(job, DUMP_STALL, dump).await?;
    Ok((stats, writer.finish().await?))
}

/// Executa `work` enquanto o job avança; parado por `limit`, desiste dele.
async fn while_moving<T>(
    job: &Job,
    limit: Duration,
    work: impl std::future::Future<Output = Result<T, DatabaseError>>,
) -> Result<T, DatabaseError> {
    tokio::select! {
        done = work => done,
        () = stalled(job, limit) => Err(DatabaseError::Dropped(format!(
            "o servidor ficou {} minutos sem responder",
            limit.as_secs() / 60
        ))),
    }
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
///
/// As cópias com tabelas e as vazias são contadas à parte. Juntas, um banco que
/// perdeu as tabelas (ou o usuário do backup, o acesso a elas) trocaria em
/// poucos dias as cópias que servem por cópias de nada. As vazias também têm
/// teto: o banco `postgres` de todo servidor é vazio e entra em cada ciclo.
async fn prune(db: &DatabaseConnection, connection: &Connection, database: &str) -> AppResult<()> {
    let keep = usize::try_from(connection.row.backup_retention.max(1)).unwrap_or(1);
    let successes = database_backups::Entity::find()
        .filter(database_backups::Column::ConnectionId.eq(connection.row.id))
        .filter(database_backups::Column::DatabaseName.eq(database))
        .filter(database_backups::Column::Status.eq(STATUS_SUCCESS))
        .order_by_desc(database_backups::Column::StartedAt)
        .all(db)
        .await?;

    let mut explorers: HashMap<i64, OldStorage> = HashMap::new();
    let mut delete_ids: Vec<i64> = Vec::new();
    let (with_tables, empty): (Vec<_>, Vec<_>) =
        successes.into_iter().partition(|row| row.tables > 0);
    let expired = with_tables
        .into_iter()
        .skip(keep)
        .chain(empty.into_iter().skip(keep))
        .filter(|old| !safety::awaits_restore(old));
    for old in expired {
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
    delete_rows(db, delete_ids).await?;
    prune_failures(db, connection.row.id, database).await
}

/// Esquece as falhas e os cancelamentos deste banco além das [`KEEP_FAILED`] mais recentes.
async fn prune_failures(
    db: &DatabaseConnection,
    connection_id: i64,
    database: &str,
) -> AppResult<()> {
    let failures: Vec<i64> = database_backups::Entity::find()
        .select_only()
        .column(database_backups::Column::Id)
        .filter(database_backups::Column::ConnectionId.eq(connection_id))
        .filter(database_backups::Column::DatabaseName.eq(database))
        .filter(database_backups::Column::Status.is_in([STATUS_FAILED, STATUS_CANCELLED]))
        .order_by_desc(database_backups::Column::StartedAt)
        .into_tuple()
        .all(db)
        .await?;
    delete_rows(db, failures.into_iter().skip(KEEP_FAILED).collect()).await
}

async fn delete_rows(db: &DatabaseConnection, ids: Vec<i64>) -> AppResult<()> {
    for chunk in ids.chunks(500) {
        database_backups::Entity::delete_many()
            .filter(database_backups::Column::Id.is_in(chunk.iter().copied()))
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

/// Marca linhas `running` órfãs (sem operação viva na conexão, em nenhum
/// processo) como `failed`, evitando histórico preso após queda ou reinício.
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
        let Some(_turn) = turn::acquire_abandoned(db, row.connection_id).await? else {
            continue;
        };
        // Lida antes da vez: quem a rodava pode ter acabado nesse meio-tempo.
        let Some(row) = database_backups::Entity::find_by_id(row.id)
            .filter(database_backups::Column::Status.eq(STATUS_RUNNING))
            .one(db)
            .await?
        else {
            continue;
        };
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
    let database = restore_name(
        request.mode,
        target.engine.family(),
        database,
        &backup.database_name,
    )
    .map_err(AppError::from)?
    .to_string();
    let destination_id = backup
        .storage_destination_id
        .ok_or_else(|| AppError::business_rule("O armazenamento desta cópia foi removido"))?;
    let destination = storage::service::load(&ctx.db, destination_id).await?;

    let guard = turn::acquire(&ctx.db, DatabaseJobKind::Restore, target.row.id).await?;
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
            Err(stopped) => {
                if let (Some(note), Some(left)) =
                    (job.cancelled_note(), stopped.after_cancel(database))
                {
                    job.finish_cancelled(format!("{note}. {left}"));
                    service::publish_updated(&ctx).await;
                    return;
                }
                let message = stopped.error.to_string();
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

/// O nome do banco que vai receber a cópia, conferido.
///
/// O que o operador inventa segue a regra estrita. O de um banco que existe, e
/// o de onde a cópia saiu, o servidor já aceitou — e é com este que se recria o
/// banco que uma substituição interrompida deixou apagado.
fn restore_name<'a>(
    mode: RestoreMode,
    family: EngineFamily,
    database: &'a str,
    source: &str,
) -> Result<&'a str, DatabaseError> {
    if mode == RestoreMode::Replace || database == source {
        validate_existing_name(family, database)
    } else {
        validate_database_name(database)
    }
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

/// A cópia conferida e o caminho até o servidor, prontos para restaurar.
struct ReadyRestore {
    explorer: Box<dyn storage::StorageExplorer>,
    local: TempFile,
    reached: Reached,
}

/// Como o servidor ficou depois de uma restauração que não terminou.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Aftermath {
    /// O que existia continua como estava.
    Untouched,
    /// O banco novo, criado só para ela, foi apagado.
    Discarded,
    /// O banco novo não pôde ser apagado; a frase diz o que fazer.
    Leftover(String),
    /// O banco substituído voltou ao conteúdo de antes.
    PutBack,
    /// O conteúdo de antes não pôde ser devolvido.
    Unfinished,
}

/// Uma restauração que não terminou.
#[derive(Debug)]
struct Stopped {
    error: AppError,
    left: Aftermath,
    /// Foi o cancelamento que a parou, e não uma falha com ele pendente.
    cancelled: bool,
}

impl Stopped {
    /// O que dizer a quem cancelou. `None` quando o banco não ficou inteiro:
    /// aí é falha, com aviso, não importa quem a provocou. Nem quando ela
    /// falhou sozinha.
    fn after_cancel(&self, database: &str) -> Option<String> {
        if !self.cancelled {
            return None;
        }
        match &self.left {
            Aftermath::Untouched => Some("Nada foi alterado".to_string()),
            Aftermath::Discarded => Some(format!(
                "O banco novo \"{database}\" foi apagado do servidor"
            )),
            Aftermath::Leftover(advice) => Some(advice.clone()),
            Aftermath::PutBack => Some(format!(
                "O banco \"{database}\" foi devolvido ao conteúdo anterior"
            )),
            Aftermath::Unfinished => None,
        }
    }

    /// A falha de um caminho em que o que existia não muda antes do fim: a
    /// transação do PostgreSQL ou o banco novo.
    fn contained(error: DatabaseError, mode: RestoreMode) -> Self {
        let left = match (&error, mode) {
            // Nem chegou a criar o banco, ou o nome já era de outro.
            _ if error.before_changes() => Aftermath::Untouched,
            (DatabaseError::Leftover { .. }, _) => Aftermath::Leftover(error.to_string()),
            (_, RestoreMode::NewDatabase) => Aftermath::Discarded,
            (_, RestoreMode::Replace) => Aftermath::Untouched,
        };
        Self {
            cancelled: error.is_cancelled(),
            error: error.into(),
            left,
        }
    }
}

/// O motivo, para quem lê saber que o banco continua como estava.
fn nothing_changed(reason: impl std::fmt::Display) -> Stopped {
    Stopped {
        error: AppError::business_rule(format!("Nada foi alterado: {reason}")),
        left: Aftermath::Untouched,
        cancelled: false,
    }
}

/// Parou antes de mexer no banco, por falha ou porque o operador cancelou.
fn untouched(error: DatabaseError) -> Stopped {
    Stopped {
        cancelled: error.is_cancelled(),
        ..nothing_changed(error)
    }
}

/// Nada toca no banco antes de a cópia estar inteira aqui e conferida: gzip,
/// soma e SGBD. Ler do temporário também evita que o armazenamento feche a
/// leitura enquanto o servidor passa minutos num comando.
async fn prepare_restore(
    ctx: &AppContext,
    plan: &RestorePlan,
    job: &Job,
) -> AppResult<ReadyRestore> {
    let RestorePlan {
        key,
        checksum,
        destination,
        target,
        mode,
        ..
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
            "não foi possível conferir se o endereço salvo ainda é do contêiner desta \
             conexão ({reason}). Reencontre o endereço ou desvincule o contêiner antes de \
             substituir o banco"
        )));
    }
    if target.row.via_probe_id.is_some() {
        job.milestone("Abrindo a ponte pelo agente");
    }
    let reached = reach(ctx, address, target.row.via_probe_id).await?;
    Ok(ReadyRestore {
        explorer,
        local,
        reached,
    })
}

async fn run_restore(
    ctx: &AppContext,
    plan: &RestorePlan,
    job: &Job,
) -> Result<RestoreStats, Stopped> {
    let RestorePlan {
        checksum,
        destination,
        target,
        database,
        mode,
        ..
    } = plan;
    let ReadyRestore {
        explorer,
        local,
        reached,
    } = job
        .switch()
        .guard(prepare_restore(ctx, plan, job))
        .await
        .map_err(|Cancelled| untouched(DatabaseError::Cancelled))?
        .map_err(nothing_changed)?;
    let driver = target.engine.driver();
    if *mode == RestoreMode::NewDatabase || target.engine.family() == EngineFamily::Postgres {
        let reader = open_local(&local.0).await.map_err(nothing_changed)?;
        let mut lines = LineReader::gzip(reader, checksum.clone());
        let stats = driver
            .restore(&reached.target, database, *mode, &mut lines, job)
            .await
            .map_err(|error| Stopped::contained(error, *mode))?;
        // Pode ser o banco que uma substituição interrompida tinha apagado.
        safety::settle(&ctx.db, target.row.id, database).await;
        return Ok(stats);
    }

    let existing = unless_cancelled(job, driver.probe(&reached.target))
        .await
        .map_err(untouched)?
        .databases;
    if !existing
        .iter()
        .any(|name| name.eq_ignore_ascii_case(database))
    {
        return Err(nothing_changed(format!(
            "o banco \"{database}\" não existe para ser substituído"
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
    let copied = backup_one(&run, database)
        .await
        .map_err(|halted| match halted {
            Halted::Cancelled => untouched(DatabaseError::Cancelled),
            Halted::Failed(error) => nothing_changed(format!(
                "não foi possível guardar o conteúdo atual antes de substituir ({error}). Para \
                 restaurar sem mexer nele, use um banco novo"
            )),
        })?;
    job.reset_database_progress();
    let reader = open_local(&local.0).await.map_err(nothing_changed)?;
    let mut lines = LineReader::gzip(reader, checksum.clone());
    safety::begin(&ctx.db, copied.row.id)
        .await
        .map_err(nothing_changed)?;
    match driver
        .restore(&reached.target, database, *mode, &mut lines, job)
        .await
    {
        Ok(stats) => {
            safety::settle(&ctx.db, target.row.id, database).await;
            Ok(stats)
        }
        Err(error) if error.before_changes() => {
            safety::release(&ctx.db, copied.row.id).await;
            Err(untouched(error))
        }
        Err(cause) => {
            let cancelled = cause.is_cancelled();
            let outcome = put_back(&reached, target, database, &copied, job, cancelled).await;
            let left = if outcome.is_ok() {
                safety::release(&ctx.db, copied.row.id).await;
                Aftermath::PutBack
            } else {
                safety::unfinished(&ctx.db, copied.row.id).await;
                Aftermath::Unfinished
            };
            let note = cancelled.then(|| job.cancelled_note()).flatten();
            let cause = note.unwrap_or_else(|| cause.to_string());
            Err(Stopped {
                error: explain_put_back(&cause, outcome.err(), database, copied.row.id),
                left,
                cancelled,
            })
        }
    }
}

/// Quantas vezes pedir a trava do banco para devolver o conteúdo; cada uma já
/// espera por ela dois minutos no servidor.
const PUT_BACK_ATTEMPTS: u32 = 4;

/// Repete `attempt` enquanto outra sessão segura o banco.
async fn while_busy<T, Fut>(
    progress: &dyn Progress,
    attempts: u32,
    mut attempt: impl FnMut() -> Fut,
) -> Result<T, DatabaseError>
where
    Fut: std::future::Future<Output = Result<T, DatabaseError>>,
{
    let mut tried = 1;
    loop {
        match attempt().await {
            Err(error) if error.is_busy() && tried < attempts => {
                tried += 1;
                tracing::warn!(%error, tentativa = tried, "banco em uso ao devolver o conteúdo");
                progress.stage(&format!(
                    "Outra conexão segura o banco — tentando de novo ({tried}/{attempts})"
                ));
            }
            other => return other,
        }
    }
}

/// Devolve ao banco o que ele tinha antes da restauração que falhou ou foi
/// cancelada. Isto não se cancela: parar aqui deixaria o banco pela metade.
async fn put_back(
    reached: &Reached,
    target: &Connection,
    database: &str,
    copied: &Copied,
    job: &Job,
    cancelled: bool,
) -> Result<(), DatabaseError> {
    job.close_cancel();
    job.milestone(if cancelled {
        "Cancelando — devolvendo o conteúdo anterior"
    } else {
        "A restauração falhou — devolvendo o conteúdo anterior"
    });
    let progress = &Unstoppable(job);
    let driver = target.engine.driver();
    let attempt = |mode: RestoreMode| async move {
        let reader = tokio::fs::File::open(&copied.local.0)
            .await
            .map_err(DatabaseError::io)?;
        let mut lines = LineReader::gzip(Box::pin(reader), copied.row.checksum.clone());
        driver
            .restore(&reached.target, database, mode, &mut lines, progress)
            .await
    };
    let work = reached.retrying(progress, || {
        while_busy(progress, PUT_BACK_ATTEMPTS, || async {
            match attempt(RestoreMode::Replace).await {
                // A falha foi entre apagar e recriar: o banco nem existe.
                Err(DatabaseError::Conflict(_)) => attempt(RestoreMode::NewDatabase).await,
                other => other,
            }
        })
    });
    // Ninguém pode cancelar isto: num servidor congelado, só a vigia o solta.
    while_moving(job, DUMP_STALL, work).await.map(|_| ())
}

/// A falha da restauração e como o banco ficou depois dela.
fn explain_put_back(
    cause: &str,
    failed: Option<DatabaseError>,
    database: &str,
    backup_id: i64,
) -> AppError {
    AppError::business_rule(match failed {
        None => format!("{cause} — o banco \"{database}\" foi devolvido ao conteúdo anterior"),
        Some(error) => format!(
            "{cause} — e não foi possível devolver o conteúdo anterior ({error}). Ele está \
             guardado no histórico desta conexão, na cópia #{backup_id}: restaure-a assim que o \
             servidor responder"
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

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
                interrupted: false,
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

    async fn database() -> (DatabaseConnection, Connection) {
        use crate::migrations::{MigratorTrait, TestMigrator};
        let mut options = sea_orm::ConnectOptions::new("sqlite::memory:".to_owned());
        options.max_connections(1);
        let db = sea_orm::Database::connect(options).await.unwrap();
        TestMigrator::up(&db, None).await.unwrap();
        let row = database_connections::ActiveModel {
            name: Set("Loja".into()),
            engine: Set("mysql".into()),
            host: Set("db".into()),
            port: Set(3306),
            username: Set("u".into()),
            password_encrypted: Set(netmonitor_core::shared::crypto::encrypt("x").unwrap()),
            ssl_mode: Set("prefer".into()),
            databases: Set(serde_json::json!([])),
            backup_enabled: Set(false),
            backup_interval_hours: Set(24),
            backup_retention: Set(2),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();
        (db, service::open(row).unwrap())
    }

    /// A linha `n`, uma hora depois da anterior; sem armazenamento, a retenção
    /// só tem a linha a apagar.
    async fn copy(
        db: &DatabaseConnection,
        connection: &Connection,
        n: i64,
        status: &str,
        trigger: Trigger,
    ) -> i64 {
        let base = Utc.with_ymd_and_hms(2026, 12, 1, 0, 0, 0).unwrap();
        database_backups::ActiveModel {
            connection_id: Set(connection.row.id),
            database_name: Set("loja".into()),
            status: Set(status.into()),
            warnings: Set(serde_json::json!([])),
            trigger: Set(trigger.as_str().into()),
            started_at: Set((base + chrono::Duration::hours(n)).into()),
            tables: Set(3),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap()
        .id
    }

    async fn empty_copy(db: &DatabaseConnection, connection: &Connection, n: i64) -> i64 {
        let id = copy(db, connection, n, STATUS_SUCCESS, Trigger::Scheduled).await;
        database_backups::Entity::update_many()
            .col_expr(
                database_backups::Column::Tables,
                sea_orm::sea_query::Expr::value(0),
            )
            .filter(database_backups::Column::Id.eq(id))
            .exec(db)
            .await
            .unwrap();
        id
    }

    async fn left(db: &DatabaseConnection) -> Vec<i64> {
        database_backups::Entity::find()
            .order_by_asc(database_backups::Column::Id)
            .all(db)
            .await
            .unwrap()
            .into_iter()
            .map(|row| row.id)
            .collect()
    }

    /// A central caiu entre apagar o banco e devolvê-lo: a cópia de segurança
    /// é a única com o conteúdo de antes, e a retenção não pode levá-la.
    #[tokio::test]
    async fn a_copia_de_uma_substituicao_pela_metade_nao_sai_pela_retencao() {
        let (db, connection) = database().await;
        let old = copy(&db, &connection, 1, STATUS_SUCCESS, Trigger::Manual).await;
        let guard = copy(&db, &connection, 2, STATUS_SUCCESS, Trigger::PreRestore).await;
        safety::begin(&db, guard).await.unwrap();
        let third = copy(&db, &connection, 3, STATUS_SUCCESS, Trigger::Scheduled).await;
        let fourth = copy(&db, &connection, 4, STATUS_SUCCESS, Trigger::Scheduled).await;
        prune(&db, &connection, "loja").await.unwrap();
        assert_eq!(left(&db).await, vec![guard, third, fourth], "{old} saiu");

        // O banco voltou inteiro: a cópia passa a valer como as outras.
        safety::settle(&db, connection.row.id, "loja").await;
        prune(&db, &connection, "loja").await.unwrap();
        assert_eq!(left(&db).await, vec![third, fourth]);
    }

    /// O banco perdeu as tabelas por mais ciclos que a retenção e depois ganhou
    /// uma: nem as vazias nem a nova levam as cópias de antes, e as vazias não
    /// se acumulam.
    #[tokio::test]
    async fn copias_vazias_tem_teto_proprio_e_nao_empurram_as_boas() {
        let (db, connection) = database().await;
        let mut good = Vec::new();
        for n in 0..2 {
            good.push(copy(&db, &connection, n, STATUS_SUCCESS, Trigger::Scheduled).await);
        }
        let mut empty = Vec::new();
        for n in 2..7 {
            empty.push(empty_copy(&db, &connection, n).await);
            prune(&db, &connection, "loja").await.unwrap();
        }
        assert_eq!(left(&db).await, vec![good[0], good[1], empty[3], empty[4]]);

        let back = copy(&db, &connection, 7, STATUS_SUCCESS, Trigger::Scheduled).await;
        prune(&db, &connection, "loja").await.unwrap();
        assert_eq!(left(&db).await, vec![good[1], empty[3], empty[4], back]);
    }

    #[tokio::test]
    async fn as_falhas_repetidas_nao_escondem_as_copias_do_historico() {
        let (db, connection) = database().await;
        let good = copy(&db, &connection, 0, STATUS_SUCCESS, Trigger::Scheduled).await;
        let mut failures = Vec::new();
        for n in 1..=15 {
            // Cancelar repetidas vezes também não enche o histórico.
            let status = if n % 2 == 0 {
                STATUS_CANCELLED
            } else {
                STATUS_FAILED
            };
            failures.push(copy(&db, &connection, n, status, Trigger::Scheduled).await);
        }
        prune_failures(&db, connection.row.id, "loja")
            .await
            .unwrap();
        let mut expected = vec![good];
        expected.extend(&failures[5..]);
        assert_eq!(left(&db).await, expected);
    }

    #[test]
    fn o_banco_de_origem_pode_ser_recriado_com_o_nome_que_tinha() {
        let name = |mode, database| {
            restore_name(mode, EngineFamily::Mysql, database, "erp.2026 ação").is_ok()
        };
        assert!(name(RestoreMode::NewDatabase, "erp.2026 ação"));
        assert!(name(RestoreMode::NewDatabase, "erp_novo"));
        assert!(!name(RestoreMode::NewDatabase, "outro.nome"));
        assert!(name(RestoreMode::Replace, "outro.nome"));
    }

    #[test]
    fn a_falha_da_restauracao_diz_como_o_banco_ficou() {
        let cause = "comando 7 falhou";
        let back = explain_put_back(cause, None, "loja", 9).to_string();
        assert!(back.contains("devolvido ao conteúdo anterior"), "{back}");
        let lost = explain_put_back(
            cause,
            Some(DatabaseError::Dropped("reset".into())),
            "loja",
            9,
        )
        .to_string();
        assert!(lost.contains("cópia #9"), "{lost}");
    }

    /// Só o banco inteiro é "cancelado"; o que não voltou é falha, com aviso.
    #[test]
    fn cancelar_diz_como_o_banco_ficou_e_nao_esconde_o_que_se_perdeu() {
        let after = |left| {
            Stopped {
                error: AppError::business_rule("x"),
                left,
                cancelled: true,
            }
            .after_cancel("loja")
        };
        assert_eq!(
            after(Aftermath::Untouched).as_deref(),
            Some("Nada foi alterado")
        );
        assert!(after(Aftermath::PutBack)
            .unwrap()
            .contains("devolvido ao conteúdo anterior"));
        assert_eq!(after(Aftermath::Unfinished), None);

        let left = |error, mode| Stopped::contained(error, mode).left;
        assert_eq!(
            left(DatabaseError::Cancelled, RestoreMode::Replace),
            Aftermath::Untouched
        );
        assert_eq!(
            left(DatabaseError::Cancelled, RestoreMode::NewDatabase),
            Aftermath::Discarded
        );
        let leftover = DatabaseError::Leftover {
            database: "loja".into(),
            reason: "em uso".into(),
            cancelled: true,
        };
        assert!(matches!(
            left(leftover, RestoreMode::NewDatabase),
            Aftermath::Leftover(advice) if advice.contains("Apague-o à mão")
        ));
    }

    /// A soma que não confere com um pedido pendente é falha, e avisa.
    #[test]
    fn falha_com_cancelamento_pendente_continua_falha() {
        let failed = DatabaseError::Query("comando 7 falhou".into());
        let stopped = Stopped::contained(failed, RestoreMode::Replace);
        assert_eq!(stopped.after_cancel("loja"), None);
        assert_eq!(
            untouched(DatabaseError::Checksum).after_cancel("loja"),
            None
        );
        assert!(untouched(DatabaseError::Cancelled.untouched())
            .after_cancel("loja")
            .is_some());
    }

    #[tokio::test]
    async fn banco_em_uso_ao_devolver_e_tentado_de_novo_com_teto() {
        use std::sync::atomic::{AtomicU32, Ordering};
        let calls = AtomicU32::new(0);
        let run = |busy_until: u32| {
            calls.store(0, Ordering::SeqCst);
            let calls = &calls;
            while_busy(&crate::databases::NoProgress, 4, move || {
                let call = calls.fetch_add(1, Ordering::SeqCst) + 1;
                async move {
                    if call < busy_until {
                        Err(DatabaseError::Busy("1205".into()).untouched())
                    } else {
                        Ok(call)
                    }
                }
            })
        };
        assert_eq!(run(3).await.unwrap(), 3);
        assert!(run(99).await.unwrap_err().is_busy());
        assert_eq!(calls.load(Ordering::SeqCst), 4);
    }

    #[tokio::test]
    async fn servidor_congelado_solta_o_job_pela_vigia() {
        let job = Job::start(None, DatabaseJobKind::Restore, 1, 1);
        let work = std::future::pending::<Result<(), DatabaseError>>();
        let stopped = while_moving(&job, Duration::from_millis(50), work).await;
        assert!(matches!(stopped, Err(DatabaseError::Dropped(_))));
    }

    #[test]
    fn o_cancelamento_do_backup_conta_o_que_ja_estava_copiado() {
        let summary = Summary {
            copied: vec!["erp".into(), "rh".into()],
            ..Summary::interrupted()
        };
        assert_eq!(
            cancelled_backup("Cancelado por Ana", &summary),
            "Cancelado por Ana. erp e rh já estavam copiados"
        );
        assert_eq!(
            cancelled_backup("Cancelado por Ana", &Summary::interrupted()),
            "Cancelado por Ana"
        );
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
