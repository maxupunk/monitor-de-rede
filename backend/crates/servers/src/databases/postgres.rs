//! PostgreSQL: dump pelo catálogo e `COPY`, restauração numa transação.
//!
//! ## A ordem do arquivo é a ordem que o restore precisa
//!
//! Esquemas → extensões → tipos → sequências → funções → tabelas (sem
//! restrições) → **dados** → valores das sequências → chaves e checks →
//! índices → chaves estrangeiras → views → regras, triggers e segurança de
//! linha ([`objects`] tem o que cerca as tabelas). Criar índices e FKs só
//! depois dos dados é o que o `pg_dump` faz e pelo mesmo motivo: carregar
//! numa tabela sem índice é ordens de grandeza mais rápido, e a FK não precisa
//! de ordem entre as tabelas.
//!
//! A definição de cada objeto vem do próprio servidor (`pg_get_*def`,
//! `format_type`, `pg_get_expr`), e os nomes saem citados por `format('%I')` —
//! nada de SQL é reconstruído à mão aqui.
//!
//! ## Foto consistente
//!
//! O dump inteiro roda numa transação `REPEATABLE READ READ ONLY`: o banco
//! continua recebendo escrita, mas o arquivo é uma foto de um instante só. As
//! tabelas são travadas para leitura **antes** da foto: um `TRUNCATE` ou
//! `ALTER TABLE` no meio do dump não respeita a foto, e a tabela sairia vazia.
//!
//! ## Nome sempre com esquema
//!
//! O servidor omite o esquema do que está no `search_path`. O dump lê o
//! catálogo com ele vazio, para todo nome sair completo: um projeto com
//! `ALTER DATABASE … SET search_path` restauraria num banco sem esse ajuste.
//!
//! ## O que fica de fora (e vira aviso)
//!
//! Dono e permissões (como `--no-owner --no-acl`), tabelas estrangeiras,
//! objetos grandes, operadores, conversões, publicações e triggers de evento.
//! Cada um que existir no banco vira um aviso no histórico do backup. Ao
//! substituir um banco, dono e permissões que ele já tinha voltam ([`access`]).

mod access;
mod objects;

use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};

use async_trait::async_trait;
use futures::TryStreamExt;
use sqlx::{
    postgres::{PgConnectOptions, PgSslMode},
    AssertSqlSafe, Connection, PgConnection, Row,
};

use super::{
    connect_with_timeout,
    dump::{DumpStats, DumpWriter},
    restore::{apply_script, LineReader, RestoreSession, RestoreStats},
    sql::{order::dependency_order, quote_ident, quote_literal, validate_existing_name},
    unless_cancelled, within, DatabaseEngine, DatabaseError, DatabaseTarget, Driver, EngineFamily,
    Probe, Progress, RestoreMode, SslMode, CLEANUP_STEP, LONG_STEP,
};
use netmonitor_core::shared::cancellation::CancelWindow;

const FAMILY: EngineFamily = EngineFamily::Postgres;

/// Banco de manutenção, para listar e criar bancos.
const MAINTENANCE_DATABASE: &str = "postgres";

/// Versão mínima: `prokind` (11), `attgenerated` (12).
const MIN_VERSION_NUM: i32 = 120_000;

/// Esquemas do usuário (o alias do `pg_namespace` é `n`).
const USER_NAMESPACES: &str = "n.nspname NOT IN ('pg_catalog', 'information_schema') \
                               AND n.nspname NOT LIKE 'pg\\_%'";

/// Objeto que não pertence a uma extensão (a extensão o recria).
fn not_from_extension(catalog: &str, oid: &str) -> String {
    format!(
        "NOT EXISTS (SELECT 1 FROM pg_depend dx WHERE dx.classid = '{catalog}'::regclass \
         AND dx.objid = {oid} AND dx.deptype = 'e')"
    )
}

pub struct PostgresDriver;

async fn connect(target: &DatabaseTarget, database: &str) -> Result<PgConnection, DatabaseError> {
    let options = PgConnectOptions::new()
        .host(&target.host)
        .port(target.port)
        .username(&target.username)
        .password(&target.password)
        .database(database)
        .application_name("netmonitor-backup")
        .ssl_mode(match target.ssl_mode {
            SslMode::Disable => PgSslMode::Disable,
            SslMode::Prefer => PgSslMode::Prefer,
            SslMode::Require => PgSslMode::Require,
        });
    connect_with_timeout(target, PgConnection::connect_with(&options)).await
}

fn maintenance(target: &DatabaseTarget) -> &str {
    target.database.as_deref().unwrap_or(MAINTENANCE_DATABASE)
}

async fn exec(conn: &mut PgConnection, sql: &str) -> Result<u64, DatabaseError> {
    sqlx::raw_sql(AssertSqlSafe(sql.to_string()))
        .execute(conn)
        .await
        .map(|done| done.rows_affected())
        .map_err(|error| DatabaseError::query(&error))
}

async fn rows(
    conn: &mut PgConnection,
    sql: &str,
) -> Result<Vec<sqlx::postgres::PgRow>, DatabaseError> {
    sqlx::query(AssertSqlSafe(sql.to_string()))
        .fetch_all(conn)
        .await
        .map_err(|error| DatabaseError::query(&error))
}

fn get<'r, T: sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres>>(
    row: &'r sqlx::postgres::PgRow,
    column: &str,
) -> Result<T, DatabaseError> {
    row.try_get(column)
        .map_err(|error| DatabaseError::Query(format!("coluna {column}: {error}")))
}

async fn database_exists(conn: &mut PgConnection, name: &str) -> Result<bool, DatabaseError> {
    sqlx::query("SELECT 1 FROM pg_database WHERE datname = $1")
        .bind(name)
        .fetch_optional(conn)
        .await
        .map(|row| row.is_some())
        .map_err(|error| DatabaseError::query(&error))
}

#[async_trait]
impl Driver for PostgresDriver {
    async fn probe(&self, target: &DatabaseTarget) -> Result<Probe, DatabaseError> {
        let started = std::time::Instant::now();
        let mut conn = connect(target, maintenance(target)).await?;
        let version: String = sqlx::query_scalar("SHOW server_version")
            .fetch_one(&mut conn)
            .await
            .map_err(|error| DatabaseError::query(&error))?;
        let latency_ms = i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX);
        let databases: Vec<String> = sqlx::query_scalar(
            "SELECT datname FROM pg_database \
             WHERE NOT datistemplate AND datallowconn \
             AND has_database_privilege(datname, 'CONNECT') ORDER BY datname",
        )
        .fetch_all(&mut conn)
        .await
        .map_err(|error| DatabaseError::query(&error))?;
        let _ = conn.close().await;
        Ok(Probe {
            latency_ms,
            version: format!("PostgreSQL {version}"),
            databases,
        })
    }

    async fn dump(
        &self,
        target: &DatabaseTarget,
        database: &str,
        out: &mut DumpWriter,
        progress: &dyn Progress,
    ) -> Result<DumpStats, DatabaseError> {
        let mut conn = connect(target, database).await?;
        let version_num: i32 =
            sqlx::query_scalar("SELECT current_setting('server_version_num')::int")
                .fetch_one(&mut conn)
                .await
                .map_err(|error| DatabaseError::query(&error))?;
        if version_num < MIN_VERSION_NUM {
            return Err(DatabaseError::Unsupported(
                "O backup nativo pede PostgreSQL 12 ou mais novo".to_string(),
            ));
        }
        let row = sqlx::query(
            "SELECT current_setting('server_version') AS version, \
             current_setting('search_path') AS search_path, \
             current_setting('server_encoding') = 'SQL_ASCII' AS raw_text",
        )
        .fetch_one(&mut conn)
        .await
        .map_err(|error| DatabaseError::query(&error))?;
        let version: String = get(&row, "version")?;
        let search_path: String = get(&row, "search_path")?;
        let raw_text: bool = get(&row, "raw_text")?;

        begin_snapshot(&mut conn, version_num).await?;

        let mut dumper = Dumper {
            conn: &mut conn,
            out,
            progress,
            stats: DumpStats::default(),
            version_num,
            search_path,
            raw_text,
            sequences: Vec::new(),
            columns_by_table: HashMap::new(),
        };
        dumper
            .out
            .header(DatabaseEngine::Postgres, &version, database)
            .await?;
        dumper.run().await?;
        let stats = dumper.stats;

        let _ = exec(&mut conn, "COMMIT").await;
        let _ = conn.close().await;
        Ok(stats)
    }

    async fn restore(
        &self,
        target: &DatabaseTarget,
        database: &str,
        mode: RestoreMode,
        input: &mut LineReader,
        progress: &dyn Progress,
    ) -> Result<RestoreStats, DatabaseError> {
        let name = validate_existing_name(FAMILY, database)?;
        let quoted = quote_ident(FAMILY, name);

        let (mut admin, exists) = unless_cancelled(progress, async {
            let mut admin = connect(target, maintenance(target)).await?;
            let exists = database_exists(&mut admin, name).await?;
            Ok((admin, exists))
        })
        .await
        .map_err(DatabaseError::untouched)?;
        match (mode, exists) {
            (RestoreMode::NewDatabase, true) => {
                return Err(DatabaseError::Conflict(format!(
                    "Já existe um banco \"{name}\" — escolha outro nome ou substitua o existente"
                )))
            }
            (RestoreMode::Replace, false) => {
                return Err(DatabaseError::Conflict(format!(
                    "O banco \"{name}\" não existe para ser substituído"
                )))
            }
            (RestoreMode::NewDatabase, false) => {
                let create = format!("CREATE DATABASE {quoted}");
                within(LONG_STEP, exec(&mut admin, &create)).await?;
            }
            (RestoreMode::Replace, true) => {}
        }
        // Parada pelas horas da restauração, ela cairia; a faxina abre outra.
        let _ = tokio::time::timeout(CLEANUP_STEP, admin.close()).await;

        // Cancelar descarta a conexão, e a transação dela se desfaz.
        let mut backend = None;
        let result = unless_cancelled(
            progress,
            restore_into(target, name, mode, input, progress, &mut backend),
        )
        .await;
        let Err(cause) = result else {
            return result;
        };
        // Banco criado só para esta restauração: não fica lixo para trás.
        let discard = (mode == RestoreMode::NewDatabase).then_some(quoted.as_str());
        let cleanup = clean_up(target, backend, discard).await;
        if discard.is_some() {
            return Err(cause.after_cleanup(name, cleanup));
        }
        if let Err(error) = cleanup {
            tracing::warn!(%error, "sessão da restauração interrompida não foi encerrada no servidor");
        }
        Err(cause)
    }
}

/// Desfaz no servidor o que uma restauração interrompida deixou: a sessão e,
/// quando era um banco novo, ele.
async fn clean_up(
    target: &DatabaseTarget,
    backend: Option<i32>,
    discard: Option<&str>,
) -> Result<(), DatabaseError> {
    let mut admin = connect(target, maintenance(target)).await?;
    if let Some(pid) = backend {
        let ended = within(CLEANUP_STEP, end_session(&mut admin, pid)).await;
        if discard.is_none() {
            ended?;
        } else if let Err(error) = ended {
            // O `DROP` a seguir diz melhor o que ficou.
            tracing::warn!(%error, "sessão da restauração interrompida não foi encerrada");
        }
    }
    if let Some(quoted) = discard {
        let drop = format!("DROP DATABASE IF EXISTS {quoted}");
        // Congelado, o servidor é descoberto aqui; vivo, apagar um banco grande
        // demora, e desistir mandaria apagar à mão o que ele já está apagando.
        within(CLEANUP_STEP, exec(&mut admin, "SELECT 1")).await?;
        within(LONG_STEP, exec(&mut admin, &drop)).await?;
    }
    let _ = tokio::time::timeout(CLEANUP_STEP, admin.close()).await;
    Ok(())
}

/// Quanto esperar por uma tabela que outra sessão segura com exclusividade.
const LOCK_WAIT: &str = "120s";

/// Trava as tabelas para leitura e abre a transação da foto.
///
/// `LOCK TABLE` não tira a foto; a primeira consulta depois dele, sim — então
/// tudo o que o dump lê é posterior às travas, e nada reescreve as tabelas até
/// o fim. A segurança de linha fica desligada: com ela valendo para o usuário
/// do backup, o servidor devolveria só parte das linhas, sem erro nenhum.
async fn begin_snapshot(conn: &mut PgConnection, version_num: i32) -> Result<(), DatabaseError> {
    exec(
        conn,
        "SELECT pg_catalog.set_config('search_path', '', false); SET row_security = off",
    )
    .await?;
    let list = rows(
        conn,
        &format!(
            "SELECT format('%I.%I', n.nspname, c.relname) AS q, row_security_active(c.oid) AS filtered \
             FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE c.relkind IN ('r', 'p') AND {USER_NAMESPACES} AND {} ORDER BY c.oid",
            not_from_extension("pg_class", "c.oid")
        ),
    )
    .await?;
    let mut tables = Vec::with_capacity(list.len());
    for row in &list {
        let name: String = get(row, "q")?;
        if get::<bool>(row, "filtered")? {
            return Err(DatabaseError::Query(format!(
                "a tabela {name} tem segurança de linha (RLS) e o usuário do backup só veria \
                 parte das linhas — use um superusuário ou um papel com BYPASSRLS"
            )));
        }
        tables.push(format!("ONLY {name}"));
    }
    let transaction_timeout = if version_num >= 170_000 {
        "SET LOCAL transaction_timeout = 0; "
    } else {
        ""
    };
    exec(
        conn,
        &format!(
            "BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY; {transaction_timeout}\
             SET LOCAL statement_timeout = 0; SET LOCAL lock_timeout = '{LOCK_WAIT}'; \
             SET LOCAL idle_in_transaction_session_timeout = 0; \
             SET LOCAL extra_float_digits = 3; \
             SET LOCAL DateStyle = ISO; SET LOCAL IntervalStyle = postgres"
        ),
    )
    .await?;
    for chunk in tables.chunks(200) {
        exec(
            conn,
            &format!("LOCK TABLE {} IN ACCESS SHARE MODE", chunk.join(", ")),
        )
        .await
        .map_err(|error| explain_lock("ler as tabelas", error))?;
    }
    Ok(())
}

/// A espera por uma trava esgotou, ou faltou privilégio para ela: diz o que
/// se tentava fazer, que a mensagem do servidor não conta.
fn explain_lock(action: &str, error: DatabaseError) -> DatabaseError {
    match error {
        DatabaseError::Query(message) => DatabaseError::Query(format!(
            "não foi possível {action}: {message} — se outra aplicação está usando o banco, \
             feche-a e tente de novo"
        )),
        other => other,
    }
}

/// Encerra no servidor a sessão de uma restauração interrompida e espera ela
/// sair. Quem chama põe o teto.
///
/// O PostgreSQL só nota que o cliente foi embora ao falar com ele de novo: no
/// meio de um `CREATE INDEX` grande, a sessão seguraria por muito tempo as
/// travas do banco substituído — e impediria apagar o banco novo.
async fn end_session(admin: &mut PgConnection, pid: i32) -> Result<(), DatabaseError> {
    exec(admin, &format!("SELECT pg_terminate_backend({pid})")).await?;
    loop {
        let alive = sqlx::query("SELECT 1 FROM pg_stat_activity WHERE pid = $1")
            .bind(pid)
            .fetch_optional(&mut *admin)
            .await
            .map_err(|error| DatabaseError::query(&error))?;
        if alive.is_none() {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// Restaura numa transação só: ou o banco fica inteiro com o backup, ou fica
/// como estava — inclusive no modo substituir, porque apagar os esquemas
/// antigos faz parte da mesma transação.
async fn restore_into(
    target: &DatabaseTarget,
    database: &str,
    mode: RestoreMode,
    input: &mut LineReader,
    progress: &dyn Progress,
    backend: &mut Option<i32>,
) -> Result<RestoreStats, DatabaseError> {
    let mut conn = connect(target, database).await?;
    *backend = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_optional(&mut conn)
        .await
        .map_err(|error| DatabaseError::query(&error))?;
    // Os prazos do banco ou do papel valem para a aplicação, não para carregar
    // uma tabela de milhões de linhas; já a espera por trava tem teto — uma
    // sessão esquecida aberta seguraria a restauração para sempre.
    exec(
        &mut conn,
        &format!(
            "SET statement_timeout = 0; SET idle_in_transaction_session_timeout = 0; \
             SET lock_timeout = '{LOCK_WAIT}'; BEGIN"
        ),
    )
    .await?;

    let mut access = Vec::new();
    if mode == RestoreMode::Replace {
        progress.stage("Apagando o conteúdo atual");
        access = access::capture(&mut conn).await?;
        let schemas: Vec<String> = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT format('%I', n.nspname) FROM pg_namespace n WHERE {USER_NAMESPACES} \
             AND {} ORDER BY n.nspname",
            not_from_extension("pg_namespace", "n.oid")
        )))
        .fetch_all(&mut conn)
        .await
        .map_err(|error| DatabaseError::query(&error))?;
        for schema in schemas {
            exec(&mut conn, &format!("DROP SCHEMA {schema} CASCADE"))
                .await
                .map_err(|error| explain_lock("apagar o conteúdo atual", error))?;
        }
    }

    let mut session = PgSession { conn };
    let mut stats = apply_script(&mut session, FAMILY, input, progress).await?;
    stats.warnings = access::reapply(&mut session.conn, &access).await?;
    // Interromper o `COMMIT` deixaria sem saber se ele valeu.
    progress.enter(CancelWindow::Closed)?;
    within(LONG_STEP, exec(&mut session.conn, "COMMIT")).await?;
    let _ = tokio::time::timeout(CLEANUP_STEP, session.conn.close()).await;
    Ok(stats)
}

struct PgSession {
    conn: PgConnection,
}

/// Tamanho do lote enviado ao `COPY FROM`.
const COPY_BATCH_BYTES: usize = 256 * 1024;

#[async_trait]
impl RestoreSession for PgSession {
    async fn execute(&mut self, statement: &str) -> Result<u64, DatabaseError> {
        exec(&mut self.conn, statement).await
    }

    async fn copy_from(
        &mut self,
        statement: &str,
        input: &mut LineReader,
        progress: &dyn Progress,
    ) -> Result<u64, DatabaseError> {
        let mut copy = self
            .conn
            .copy_in_raw(statement)
            .await
            .map_err(|error| DatabaseError::query(&error))?;
        let mut batch = Vec::with_capacity(COPY_BATCH_BYTES);
        let mut rows = 0_u64;
        let mut batch_rows = 0_u64;
        loop {
            let Some(line) = input.next_line_ref().await? else {
                let _ = copy.abort("fim do arquivo dentro de um COPY").await;
                return Err(DatabaseError::Io(
                    "o arquivo acabou no meio dos dados de uma tabela".to_string(),
                ));
            };
            let trimmed = line.strip_suffix('\r').unwrap_or(line);
            if trimmed == "\\." {
                break;
            }
            batch.extend_from_slice(trimmed.as_bytes());
            batch.push(b'\n');
            rows += 1;
            batch_rows += 1;
            if batch.len() >= COPY_BATCH_BYTES {
                // `send` copia para o buffer da conexão: o lote é reaproveitado.
                copy.send(batch.as_slice())
                    .await
                    .map_err(|error| DatabaseError::query(&error))?;
                batch.clear();
                progress.rows(batch_rows);
                progress.bytes(input.bytes());
                batch_rows = 0;
            }
        }
        if !batch.is_empty() {
            copy.send(batch.as_slice())
                .await
                .map_err(|error| DatabaseError::query(&error))?;
        }
        if batch_rows > 0 {
            progress.rows(batch_rows);
            progress.bytes(input.bytes());
        }
        copy.finish()
            .await
            .map_err(|error| DatabaseError::query(&error))?;
        Ok(rows)
    }
}

/// Sequência avulsa/serial em cache para evitar 3 consultas idênticas ao catálogo.
struct SequenceInfo {
    qname: String,
    owned_by: Option<String>,
}

/// Coluna de tabela em cache (evita 2*N consultas `pg_attribute` no dump).
struct TableColumn {
    quoted_name: String,
    definition: String,
    generated: bool,
    /// Default de coluna comum (nem gerada, nem de identidade).
    default: Option<String>,
    notnull: bool,
    /// A tabela cujo tipo de linha a coluna usa.
    row_type_of: Option<i64>,
}

/// Um dump em andamento.
struct Dumper<'a> {
    conn: &'a mut PgConnection,
    out: &'a mut DumpWriter,
    progress: &'a dyn Progress,
    stats: DumpStats,
    version_num: i32,
    /// O `search_path` da origem, que as funções restauradas esperam.
    search_path: String,
    /// Banco `SQL_ASCII`: o servidor não garante que o texto é UTF-8.
    raw_text: bool,
    sequences: Vec<SequenceInfo>,
    columns_by_table: HashMap<i64, Vec<TableColumn>>,
}

/// Tabela a copiar.
struct TableInfo {
    oid: i64,
    qname: String,
    kind: String,
    sql: String,
    /// Tabelas que precisam existir antes: a mãe da partição.
    parents: Vec<i64>,
    is_partition: bool,
}

/// Uma função e de quem ela depende.
struct FunctionInfo {
    oid: i64,
    sql: String,
    /// Outras funções (default de argumento, corpo `BEGIN ATOMIC`).
    functions: Vec<i64>,
    relations: Vec<i64>,
    phase: FunctionPhase,
}

/// Quando a função pode nascer: antes das tabelas (o default de uma coluna a
/// chama), depois delas (`RETURNS SETOF clientes`) ou junto das views que usa.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum FunctionPhase {
    BeforeTables,
    AfterTables,
    WithViews,
}

/// View ou função que nasce no meio delas.
struct ViewItem {
    oid: i64,
    /// `None` para função.
    view: Option<ViewKind>,
    sql: String,
    qname: String,
    relations: Vec<i64>,
    functions: Vec<i64>,
}

struct ViewKind {
    materialized: bool,
    populated: bool,
}

impl Dumper<'_> {
    async fn run(&mut self) -> Result<(), DatabaseError> {
        for statement in [
            "SET statement_timeout = 0",
            "SET client_encoding = 'UTF8'",
            "SET standard_conforming_strings = on",
            "SET check_function_bodies = false",
            "SET client_min_messages = warning",
        ] {
            self.out.statement(statement).await?;
        }
        let search_path = quote_literal(FAMILY, &self.search_path);
        self.out
            .statement(&format!(
                "SELECT pg_catalog.set_config('search_path', {search_path}, false)"
            ))
            .await?;

        self.schemas().await?;
        self.extensions().await?;
        self.collations().await?;
        self.types().await?;
        self.text_search().await?;
        self.sequences_create().await?;
        let functions = self.load_functions().await?;
        self.functions(&functions, FunctionPhase::BeforeTables)
            .await?;
        self.domain_rules().await?;
        let tables = self.tables().await?;
        self.functions(&functions, FunctionPhase::AfterTables)
            .await?;
        self.aggregates().await?;
        self.data(&tables).await?;
        self.sequence_values().await?;
        self.constraints(false).await?;
        self.indexes("'r', 'p'").await?;
        self.constraints(true).await?;
        self.sequences_owned().await?;
        self.statistics().await?;
        self.views(functions).await?;
        self.rules().await?;
        self.triggers().await?;
        self.row_security().await?;
        self.comments().await?;
        self.warnings().await?;
        self.progress.bytes(self.out.bytes());
        Ok(())
    }

    async fn schemas(&mut self) -> Result<(), DatabaseError> {
        self.progress.stage("Esquemas");
        let list = rows(
            self.conn,
            &format!(
                "SELECT format('%I', n.nspname) AS q FROM pg_namespace n \
                 WHERE {USER_NAMESPACES} AND {} ORDER BY n.nspname",
                not_from_extension("pg_namespace", "n.oid")
            ),
        )
        .await?;
        self.out.section("Esquemas").await?;
        for row in &list {
            let name: String = get(row, "q")?;
            self.out
                .statement(&format!("CREATE SCHEMA IF NOT EXISTS {name}"))
                .await?;
        }
        Ok(())
    }

    async fn extensions(&mut self) -> Result<(), DatabaseError> {
        let list = rows(
            self.conn,
            "SELECT format('%I', e.extname) AS q, format('%I', n.nspname) AS s \
             FROM pg_extension e JOIN pg_namespace n ON n.oid = e.extnamespace \
             WHERE e.extname <> 'plpgsql' ORDER BY e.oid",
        )
        .await?;
        if list.is_empty() {
            return Ok(());
        }
        self.out.section("Extensões").await?;
        for row in &list {
            let name: String = get(row, "q")?;
            let schema: String = get(row, "s")?;
            self.out
                .statement(&format!(
                    "CREATE EXTENSION IF NOT EXISTS {name} WITH SCHEMA {schema}"
                ))
                .await?;
        }
        Ok(())
    }

    /// Sequências avulsas e de `serial` (as de identidade nascem com a coluna).
    fn sequences_query(&self) -> String {
        format!(
            "SELECT format('%I.%I', n.nspname, c.relname) AS q, \
             format_type(s.seqtypid, NULL) AS data_type, s.seqstart AS start, \
             s.seqmin AS min, s.seqmax AS max, s.seqincrement AS inc, \
             s.seqcache AS cache, s.seqcycle AS cycle, \
             (SELECT format('%I.%I', tn.nspname, tc.relname) || '.' || quote_ident(a.attname) \
              FROM pg_depend d JOIN pg_class tc ON tc.oid = d.refobjid \
              JOIN pg_namespace tn ON tn.oid = tc.relnamespace \
              JOIN pg_attribute a ON a.attrelid = tc.oid AND a.attnum = d.refobjsubid \
              WHERE d.classid = 'pg_class'::regclass AND d.objid = c.oid \
              AND d.refclassid = 'pg_class'::regclass AND d.deptype = 'a' \
              AND d.refobjsubid > 0 LIMIT 1) AS owned_by \
             FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
             JOIN pg_sequence s ON s.seqrelid = c.oid \
             WHERE c.relkind = 'S' AND {USER_NAMESPACES} AND {} \
             AND NOT EXISTS (SELECT 1 FROM pg_depend d WHERE d.classid = 'pg_class'::regclass \
               AND d.objid = c.oid AND d.deptype = 'i') ORDER BY c.oid",
            not_from_extension("pg_class", "c.oid")
        )
    }

    async fn sequences_create(&mut self) -> Result<(), DatabaseError> {
        let list = rows(self.conn, &self.sequences_query()).await?;
        self.sequences = Vec::with_capacity(list.len());
        if list.is_empty() {
            return Ok(());
        }
        self.out.section("Sequências").await?;
        for row in &list {
            let name: String = get(row, "q")?;
            let owned_by: Option<String> = get(row, "owned_by")?;
            let data_type: String = get(row, "data_type")?;
            let cycle = if get::<bool>(row, "cycle")? {
                "CYCLE"
            } else {
                "NO CYCLE"
            };
            self.out
                .statement(&format!(
                    "CREATE SEQUENCE IF NOT EXISTS {name} AS {data_type} INCREMENT BY {} \
                     MINVALUE {} MAXVALUE {} START WITH {} CACHE {} {cycle}",
                    get::<i64>(row, "inc")?,
                    get::<i64>(row, "min")?,
                    get::<i64>(row, "max")?,
                    get::<i64>(row, "start")?,
                    get::<i64>(row, "cache")?,
                ))
                .await?;
            self.sequences.push(SequenceInfo {
                qname: name,
                owned_by,
            });
        }
        Ok(())
    }

    /// Valor atual de cada sequência, depois dos dados.
    async fn sequence_values(&mut self) -> Result<(), DatabaseError> {
        let identity = rows(
            self.conn,
            &format!(
                "SELECT format('%I.%I', sn.nspname, s.relname) AS seq, \
                 format('%I.%I', n.nspname, c.relname) AS tbl, a.attname::text AS col \
                 FROM pg_class s JOIN pg_namespace sn ON sn.oid = s.relnamespace \
                 JOIN pg_depend d ON d.classid = 'pg_class'::regclass AND d.objid = s.oid \
                   AND d.deptype = 'i' AND d.refclassid = 'pg_class'::regclass \
                 JOIN pg_class c ON c.oid = d.refobjid \
                 JOIN pg_namespace n ON n.oid = c.relnamespace \
                 JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum = d.refobjsubid \
                 WHERE s.relkind = 'S' AND {USER_NAMESPACES} ORDER BY s.oid"
            ),
        )
        .await?;
        if self.sequences.is_empty() && identity.is_empty() {
            return Ok(());
        }
        self.out.section("Valores das sequências").await?;
        let standalone_names: Vec<String> =
            self.sequences.iter().map(|s| s.qname.clone()).collect();
        for name in &standalone_names {
            let (value, called) = self.sequence_state(name).await?;
            self.out
                .statement(&format!(
                    "SELECT pg_catalog.setval({}, {value}, {called})",
                    quote_literal(FAMILY, name)
                ))
                .await?;
        }
        for row in &identity {
            let sequence: String = get(row, "seq")?;
            let table: String = get(row, "tbl")?;
            let column: String = get(row, "col")?;
            let (value, called) = self.sequence_state(&sequence).await?;
            self.out
                .statement(&format!(
                    "SELECT pg_catalog.setval(pg_catalog.pg_get_serial_sequence({}, {}), {value}, {called})",
                    quote_literal(FAMILY, &table),
                    quote_literal(FAMILY, &column)
                ))
                .await?;
        }
        Ok(())
    }

    async fn sequence_state(&mut self, qname: &str) -> Result<(i64, bool), DatabaseError> {
        let row = sqlx::query(AssertSqlSafe(format!(
            "SELECT last_value, is_called FROM {qname}"
        )))
        .fetch_one(&mut *self.conn)
        .await
        .map_err(|error| DatabaseError::query(&error))?;
        Ok((get(&row, "last_value")?, get(&row, "is_called")?))
    }

    async fn sequences_owned(&mut self) -> Result<(), DatabaseError> {
        let owned: Vec<(String, String)> = self
            .sequences
            .iter()
            .filter_map(|seq| Some((seq.qname.clone(), seq.owned_by.clone()?)))
            .collect();
        for (name, owner) in owned {
            self.out
                .statement(&format!("ALTER SEQUENCE {name} OWNED BY {owner}"))
                .await?;
        }
        Ok(())
    }

    /// Todas as funções e procedures, na ordem em que dependem umas das outras.
    async fn load_functions(&mut self) -> Result<Vec<FunctionInfo>, DatabaseError> {
        // As construtoras de um tipo de intervalo (`deptype = 'i'`) nascem com ele.
        // O tipo de linha de uma tabela conta como a tabela, inclusive em
        // array (`clientes[]`); tipo composto avulso (`relkind = 'c'`), não.
        let list = rows(
            self.conn,
            &format!(
                "SELECT p.oid::bigint AS oid, pg_get_functiondef(p.oid) AS def, \
                 ARRAY(SELECT d.refobjid::bigint FROM pg_depend d \
                   WHERE d.classid = 'pg_proc'::regclass AND d.objid = p.oid \
                   AND d.refclassid = 'pg_proc'::regclass) AS functions, \
                 ARRAY(SELECT c.oid::bigint FROM pg_depend d \
                   LEFT JOIN pg_type t ON d.refclassid = 'pg_type'::regclass AND t.oid = d.refobjid \
                   LEFT JOIN pg_type e ON e.oid = t.typelem AND t.typcategory = 'A' \
                   JOIN pg_class c ON c.oid = CASE WHEN d.refclassid = 'pg_class'::regclass \
                     THEN d.refobjid ELSE coalesce(e.typrelid, t.typrelid) END \
                   WHERE d.classid = 'pg_proc'::regclass AND d.objid = p.oid \
                   AND c.relkind NOT IN ('c', 'S')) AS relations, \
                 EXISTS (SELECT 1 FROM pg_depend d \
                   LEFT JOIN pg_type t ON d.refclassid = 'pg_type'::regclass AND t.oid = d.refobjid \
                   LEFT JOIN pg_type e ON e.oid = t.typelem AND t.typcategory = 'A' \
                   JOIN pg_class c ON c.oid = CASE WHEN d.refclassid = 'pg_class'::regclass \
                     THEN d.refobjid ELSE coalesce(e.typrelid, t.typrelid) END \
                   WHERE d.classid = 'pg_proc'::regclass AND d.objid = p.oid \
                   AND c.relkind IN ('v', 'm')) AS uses_views \
                 FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace \
                 WHERE {USER_NAMESPACES} AND p.prokind IN ('f', 'p') AND {} \
                 AND NOT EXISTS (SELECT 1 FROM pg_depend di WHERE di.classid = 'pg_proc'::regclass \
                   AND di.objid = p.oid AND di.deptype = 'i') ORDER BY p.oid",
                not_from_extension("pg_proc", "p.oid")
            ),
        )
        .await?;
        let mut functions = Vec::with_capacity(list.len());
        for row in &list {
            let relations: Vec<i64> = get(row, "relations")?;
            functions.push(FunctionInfo {
                oid: get(row, "oid")?,
                sql: get(row, "def")?,
                functions: get(row, "functions")?,
                phase: if get::<bool>(row, "uses_views")? {
                    FunctionPhase::WithViews
                } else if relations.is_empty() {
                    FunctionPhase::BeforeTables
                } else {
                    FunctionPhase::AfterTables
                },
                relations,
            });
        }
        let mut functions = ordered_by(functions, |f| f.oid, |f| f.functions.clone());
        // Quem usa uma função que nasce depois também espera.
        let mut phases: HashMap<i64, FunctionPhase> = HashMap::new();
        for function in &mut functions {
            let needed = function.functions.iter().filter_map(|oid| phases.get(oid));
            function.phase = needed.copied().fold(function.phase, Ord::max);
            phases.insert(function.oid, function.phase);
        }
        Ok(functions)
    }

    async fn functions(
        &mut self,
        functions: &[FunctionInfo],
        phase: FunctionPhase,
    ) -> Result<(), DatabaseError> {
        let list: Vec<&FunctionInfo> = functions.iter().filter(|f| f.phase == phase).collect();
        if list.is_empty() {
            return Ok(());
        }
        self.progress.stage("Funções");
        self.out
            .section(if phase == FunctionPhase::BeforeTables {
                "Funções"
            } else {
                "Funções que usam tabelas"
            })
            .await?;
        for function in list {
            self.out.statement(&function.sql).await?;
        }
        Ok(())
    }

    async fn tables(&mut self) -> Result<Vec<TableInfo>, DatabaseError> {
        let list = rows(
            self.conn,
            &format!(
                "SELECT c.oid::bigint AS oid, format('%I.%I', n.nspname, c.relname) AS q, \
                 c.relkind::text AS kind, c.relpersistence::text AS persistence, \
                 c.relispartition AS is_partition, \
                 CASE WHEN c.relkind = 'p' THEN pg_get_partkeydef(c.oid) END AS partkey, \
                 CASE WHEN c.relispartition THEN (SELECT format('%I.%I', pn.nspname, pc.relname) \
                   FROM pg_inherits i JOIN pg_class pc ON pc.oid = i.inhparent \
                   JOIN pg_namespace pn ON pn.oid = pc.relnamespace WHERE i.inhrelid = c.oid) END AS parent, \
                 CASE WHEN c.relispartition THEN pg_get_expr(c.relpartbound, c.oid) END AS bound, \
                 c.reloptions AS options, \
                 ARRAY(SELECT i.inhparent::bigint FROM pg_inherits i WHERE i.inhrelid = c.oid \
                   ORDER BY i.inhseqno) AS parents \
                 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE c.relkind IN ('r', 'p') AND {USER_NAMESPACES} AND {} \
                 ORDER BY c.relispartition, c.oid",
                not_from_extension("pg_class", "c.oid")
            ),
        )
        .await?;
        self.load_all_columns().await?;
        self.out.section("Tabelas").await?;
        let mut tables = Vec::with_capacity(list.len());
        for row in &list {
            let mut table = TableInfo {
                oid: get(row, "oid")?,
                qname: get(row, "q")?,
                kind: get(row, "kind")?,
                sql: String::new(),
                parents: get(row, "parents")?,
                is_partition: get(row, "is_partition")?,
            };
            let unlogged = get::<String>(row, "persistence")? == "u";
            let create = if unlogged {
                "CREATE UNLOGGED TABLE"
            } else {
                "CREATE TABLE"
            };
            let mut sql = if table.is_partition {
                let parent: String = get(row, "parent")?;
                let bound: String = get(row, "bound")?;
                format!("{create} {} PARTITION OF {parent} {bound}", table.qname)
            } else {
                let columns: Vec<&str> = self
                    .columns_by_table
                    .get(&table.oid)
                    .map(|cols| cols.iter().map(|c| c.definition.as_str()).collect())
                    .unwrap_or_default();
                format!(
                    "{create} {} (\n    {}\n)",
                    table.qname,
                    columns.join(",\n    ")
                )
            };
            // Uma partição também pode ser particionada.
            if let Some(partkey) = get::<Option<String>>(row, "partkey")? {
                sql.push_str(&format!(" PARTITION BY {partkey}"));
            }
            sql.push_str(&objects::with_options(get(row, "options")?));
            table.sql = sql;
            tables.push(table);
        }

        // Partição depois da mãe, e coluna do tipo de linha de outra tabela
        // depois dela — a ordem de criação não garante nenhuma das duas.
        let row_types: HashMap<i64, Vec<i64>> = self
            .columns_by_table
            .iter()
            .map(|(oid, columns)| (*oid, columns.iter().filter_map(|c| c.row_type_of).collect()))
            .collect();
        let tables = ordered_by(
            tables,
            |table| table.oid,
            |table| {
                let mut deps = if table.is_partition {
                    table.parents.clone()
                } else {
                    Vec::new()
                };
                deps.extend(row_types.get(&table.oid).into_iter().flatten());
                deps
            },
        );
        for table in &tables {
            self.progress
                .stage(&format!("Estrutura de {}", table.qname));
            self.out.statement(&table.sql).await?;
            self.stats.tables += 1;
        }
        self.inheritance(&tables).await?;
        Ok(tables)
    }

    /// O que a partição tem de diferente da mãe, e a herança (`INHERITS`) das
    /// tabelas comuns. Antes dos dados, com as tabelas ainda vazias.
    async fn inheritance(&mut self, tables: &[TableInfo]) -> Result<(), DatabaseError> {
        let names: HashMap<i64, &str> = tables.iter().map(|t| (t.oid, t.qname.as_str())).collect();
        let mut statements = Vec::new();
        for table in tables {
            if !table.is_partition {
                for parent in table.parents.iter().filter_map(|oid| names.get(oid)) {
                    statements.push(format!("ALTER TABLE {} INHERIT {parent}", table.qname));
                }
                continue;
            }
            let columns = self.columns_by_table.get(&table.oid);
            let parent = table
                .parents
                .first()
                .and_then(|oid| self.columns_by_table.get(oid));
            let (Some(columns), Some(parent)) = (columns, parent) else {
                continue;
            };
            let inherited: HashMap<&str, &TableColumn> = parent
                .iter()
                .map(|column| (column.quoted_name.as_str(), column))
                .collect();
            for column in columns {
                let Some(from) = inherited.get(column.quoted_name.as_str()) else {
                    continue;
                };
                let alter = format!(
                    "ALTER TABLE ONLY {} ALTER COLUMN {}",
                    table.qname, column.quoted_name
                );
                if column.default != from.default {
                    statements.push(match &column.default {
                        Some(default) => format!("{alter} SET DEFAULT {default}"),
                        None => format!("{alter} DROP DEFAULT"),
                    });
                }
                if column.notnull && !from.notnull {
                    statements.push(format!("{alter} SET NOT NULL"));
                }
            }
        }
        for statement in statements {
            self.out.statement(&statement).await?;
        }
        Ok(())
    }

    /// Carrega todas as colunas de todas as tabelas de usuário numa única
    /// consulta (evita 2*N round-trips ao catálogo no túnel do agente).
    async fn load_all_columns(&mut self) -> Result<(), DatabaseError> {
        let list = rows(
            self.conn,
            &format!(
                "SELECT a.attrelid::bigint AS oid, quote_ident(a.attname) AS q, \
                 format_type(a.atttypid, a.atttypmod) AS typ, \
                 a.attnotnull AND NOT EXISTS (SELECT 1 FROM pg_constraint nn \
                   WHERE nn.conrelid = a.attrelid AND nn.contype = 'n' AND NOT nn.convalidated \
                   AND a.attnum = ANY(nn.conkey)) AS notnull, \
                 pg_get_expr(ad.adbin, ad.adrelid) AS def, \
                 (SELECT coalesce(NULLIF(e.typrelid, 0), NULLIF(t.typrelid, 0))::bigint \
                   FROM (SELECT 1) one LEFT JOIN pg_type e ON e.oid = t.typelem AND t.typcategory = 'A') \
                   AS row_type_of, \
                 CASE WHEN a.attidentity <> '' THEN (SELECT format('SEQUENCE NAME %I.%I START WITH %s \
                     INCREMENT BY %s MINVALUE %s MAXVALUE %s CACHE %s %s', sn.nspname, sc.relname, \
                     s.seqstart, s.seqincrement, s.seqmin, s.seqmax, s.seqcache, \
                     CASE WHEN s.seqcycle THEN 'CYCLE' ELSE 'NO CYCLE' END) \
                   FROM pg_depend d JOIN pg_sequence s ON s.seqrelid = d.objid \
                   JOIN pg_class sc ON sc.oid = s.seqrelid JOIN pg_namespace sn ON sn.oid = sc.relnamespace \
                   WHERE d.classid = 'pg_class'::regclass AND d.deptype = 'i' \
                   AND d.refclassid = 'pg_class'::regclass AND d.refobjid = a.attrelid \
                   AND d.refobjsubid = a.attnum LIMIT 1) END AS identity_options, \
                 a.attidentity::text AS identity, a.attgenerated::text AS generated, \
                 CASE WHEN a.attcollation <> 0 AND a.attcollation <> t.typcollation THEN \
                   (SELECT format('%I.%I', cn.nspname, co.collname) FROM pg_collation co \
                    JOIN pg_namespace cn ON cn.oid = co.collnamespace WHERE co.oid = a.attcollation) \
                 END AS collation \
                 FROM pg_attribute a \
                 JOIN pg_class c ON c.oid = a.attrelid \
                 JOIN pg_namespace n ON n.oid = c.relnamespace \
                 JOIN pg_type t ON t.oid = a.atttypid \
                 LEFT JOIN pg_attrdef ad ON ad.adrelid = a.attrelid AND ad.adnum = a.attnum \
                 WHERE c.relkind IN ('r', 'p') AND {USER_NAMESPACES} AND {} \
                 AND a.attnum > 0 AND NOT a.attisdropped \
                 ORDER BY a.attrelid, a.attnum",
                not_from_extension("pg_class", "c.oid")
            ),
        )
        .await?;

        self.columns_by_table.clear();
        for row in &list {
            let oid: i64 = get(row, "oid")?;
            let quoted_name: String = get(row, "q")?;
            let mut column = format!("{quoted_name} {}", get::<String>(row, "typ")?);
            if let Some(collation) = get::<Option<String>>(row, "collation")? {
                column.push_str(&format!(" COLLATE {collation}"));
            }
            let def: Option<String> = get(row, "def")?;
            let generated_kind: String = get(row, "generated")?;
            let identity_kind: String = get(row, "identity")?;
            // Os limites da sequência vão juntos: com os padrões, o valor atual
            // de uma identidade negativa ou decrescente seria recusado.
            let identity_options = get::<Option<String>>(row, "identity_options")?
                .map(|options| format!(" ({options})"))
                .unwrap_or_default();
            let mut default = None;
            match (generated_kind.as_str(), identity_kind.as_str()) {
                ("", "a") => {
                    column.push_str(&format!(" GENERATED ALWAYS AS IDENTITY{identity_options}"))
                }
                ("", "d") => column.push_str(&format!(
                    " GENERATED BY DEFAULT AS IDENTITY{identity_options}"
                )),
                ("", _) => {
                    if let Some(def) = &def {
                        column.push_str(&format!(" DEFAULT {def}"));
                    }
                    default = def;
                }
                // `v` é a coluna virtual do PostgreSQL 18.
                (kind, _) => column.push_str(&format!(
                    " GENERATED ALWAYS AS ({}) {}",
                    def.unwrap_or_default(),
                    if kind == "v" { "VIRTUAL" } else { "STORED" }
                )),
            }
            let notnull: bool = get(row, "notnull")?;
            if notnull {
                column.push_str(" NOT NULL");
            }
            self.columns_by_table
                .entry(oid)
                .or_default()
                .push(TableColumn {
                    quoted_name,
                    definition: column,
                    generated: !generated_kind.is_empty(),
                    default,
                    notnull,
                    row_type_of: get(row, "row_type_of")?,
                });
        }
        Ok(())
    }

    async fn data(&mut self, tables: &[TableInfo]) -> Result<(), DatabaseError> {
        self.out.section("Dados").await?;
        let mut not_utf8: HashSet<&str> = HashSet::new();
        for table in tables.iter().filter(|table| table.kind == "r") {
            let columns: Vec<String> = self
                .columns_by_table
                .get(&table.oid)
                .map(|cols| {
                    cols.iter()
                        .filter(|c| !c.generated)
                        .map(|c| c.quoted_name.clone())
                        .collect()
                })
                .unwrap_or_default();
            if columns.is_empty() {
                continue;
            }
            self.progress.stage(&format!("Dados de {}", table.qname));
            let list = columns.join(", ");
            self.out
                .line(&format!("COPY {} ({list}) FROM stdin;", table.qname))
                .await?;

            let mut stream = self
                .conn
                .copy_out_raw(&format!("COPY {} ({list}) TO STDOUT", table.qname))
                .await
                .map_err(|error| DatabaseError::query(&error))?;
            let mut rows = 0_u64;
            while let Some(chunk) = stream
                .try_next()
                .await
                .map_err(|error| DatabaseError::query(&error))?
            {
                let lines = chunk.iter().filter(|byte| **byte == b'\n').count() as u64;
                rows += lines;
                if self.raw_text && std::str::from_utf8(&chunk).is_err() {
                    not_utf8.insert(&table.qname);
                }
                self.out.write(&chunk).await?;
                self.progress.rows(lines);
                self.progress.bytes(self.out.bytes());
            }
            drop(stream);
            self.out.line("\\.").await?;
            self.stats.rows += rows;
        }
        if !not_utf8.is_empty() {
            let mut names: Vec<&str> = not_utf8.into_iter().collect();
            names.sort_unstable();
            self.stats.warnings.push(format!(
                "o banco é SQL_ASCII e há texto fora de UTF-8 em {}: esta cópia só restaura \
                 com o psql, num banco SQL_ASCII",
                names.join(", ")
            ));
        }
        Ok(())
    }

    /// Chaves primárias, únicas, exclusão e checks — ou só as FKs.
    async fn constraints(&mut self, foreign: bool) -> Result<(), DatabaseError> {
        // `NOT NULL NOT VALID` (18+): a coluna ainda pode ter nulos, então entra
        // depois dos dados, como foi criada.
        let kinds = if foreign {
            "co.contype = 'f'"
        } else {
            "(co.contype IN ('p', 'u', 'x', 'c') OR (co.contype = 'n' AND NOT co.convalidated))"
        };
        let list = rows(
            self.conn,
            &format!(
                "SELECT format('%I.%I', n.nspname, cl.relname) AS tbl, \
                 (cl.relkind = 'p' OR (co.contype = 'c' AND cl.relhassubclass)) AS descends, \
                 quote_ident(co.conname) AS q, pg_get_constraintdef(co.oid) AS def \
                 FROM pg_constraint co JOIN pg_class cl ON cl.oid = co.conrelid \
                 JOIN pg_namespace n ON n.oid = cl.relnamespace \
                 WHERE {kinds} AND cl.relkind IN ('r', 'p') \
                 AND co.conparentid = 0 AND co.conislocal \
                 AND {USER_NAMESPACES} AND {} \
                 ORDER BY CASE co.contype WHEN 'p' THEN 0 WHEN 'u' THEN 1 WHEN 'x' THEN 2 ELSE 3 END, co.oid",
                not_from_extension("pg_class", "cl.oid")
            ),
        )
        .await?;
        if list.is_empty() {
            return Ok(());
        }
        self.progress.stage(if foreign {
            "Chaves estrangeiras"
        } else {
            "Chaves e checks"
        });
        self.out
            .section(if foreign {
                "Chaves estrangeiras"
            } else {
                "Chaves e checks"
            })
            .await?;
        for row in &list {
            // Em tabela particionada (ou mãe, no caso do check) a restrição
            // precisa descer às filhas; `ONLY` a deixaria só no pai.
            let only = if get::<bool>(row, "descends")? {
                ""
            } else {
                "ONLY "
            };
            self.out
                .statement(&format!(
                    "ALTER TABLE {only}{} ADD CONSTRAINT {} {}",
                    get::<String>(row, "tbl")?,
                    get::<String>(row, "q")?,
                    get::<String>(row, "def")?
                ))
                .await?;
        }
        Ok(())
    }

    /// Índices que não sustentam uma restrição (esses nascem com ela).
    async fn indexes(&mut self, relkinds: &str) -> Result<(), DatabaseError> {
        let list = rows(
            self.conn,
            &format!(
                "SELECT pg_get_indexdef(i.indexrelid) AS def, \
                 format('INDEX %I ON ', ic.relname) AS head FROM pg_index i \
                 JOIN pg_class ic ON ic.oid = i.indexrelid \
                 JOIN pg_class tc ON tc.oid = i.indrelid \
                 JOIN pg_namespace n ON n.oid = tc.relnamespace \
                 WHERE tc.relkind IN ({relkinds}) AND {USER_NAMESPACES} AND {} \
                 AND NOT EXISTS (SELECT 1 FROM pg_constraint co WHERE co.conindid = i.indexrelid \
                   AND co.contype IN ('p', 'u', 'x')) \
                 AND (i.indisvalid OR tc.relkind = 'p') \
                 AND NOT EXISTS (SELECT 1 FROM pg_inherits inh WHERE inh.inhrelid = i.indexrelid) \
                 ORDER BY ic.oid",
                not_from_extension("pg_class", "tc.oid")
            ),
        )
        .await?;
        if list.is_empty() {
            return Ok(());
        }
        self.progress.stage("Índices");
        self.out.section("Índices").await?;
        for row in &list {
            // O servidor descreve o índice de tabela particionada com `ON ONLY`,
            // que o criaria só na mãe, inválido e sem os das partições.
            let head: String = get(row, "head")?;
            let def = get::<String>(row, "def")?.replacen(&format!("{head}ONLY "), &head, 1);
            self.out.statement(&def).await?;
        }
        Ok(())
    }

    /// Views e as funções que as usam (`RETURNS SETOF minha_view`), numa ordem
    /// só: uma pode depender da outra nos dois sentidos.
    async fn views(&mut self, functions: Vec<FunctionInfo>) -> Result<(), DatabaseError> {
        let list = rows(
            self.conn,
            &format!(
                "SELECT c.oid::bigint AS oid, format('%I.%I', n.nspname, c.relname) AS q, \
                 c.relkind::text AS kind, c.relispopulated AS populated, \
                 pg_get_viewdef(c.oid) AS def, c.reloptions AS options, \
                 ARRAY(SELECT DISTINCT d.refobjid::bigint FROM pg_rewrite r \
                   JOIN pg_depend d ON d.classid = 'pg_rewrite'::regclass AND d.objid = r.oid \
                   AND d.refclassid = 'pg_class'::regclass \
                   WHERE r.ev_class = c.oid AND d.refobjid <> c.oid) AS relations, \
                 ARRAY(SELECT DISTINCT d.refobjid::bigint FROM pg_rewrite r \
                   JOIN pg_depend d ON d.classid = 'pg_rewrite'::regclass AND d.objid = r.oid \
                   AND d.refclassid = 'pg_proc'::regclass WHERE r.ev_class = c.oid) AS functions \
                 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE c.relkind IN ('v', 'm') AND {USER_NAMESPACES} AND {} ORDER BY c.oid",
                not_from_extension("pg_class", "c.oid")
            ),
        )
        .await?;
        let mut items = Vec::with_capacity(list.len());
        for row in &list {
            let qname: String = get(row, "q")?;
            let def: String = get(row, "def")?;
            let body = def.trim().trim_end_matches(';');
            let options = objects::with_options(get(row, "options")?);
            let materialized = get::<String>(row, "kind")? == "m";
            items.push(ViewItem {
                oid: get(row, "oid")?,
                sql: if materialized {
                    format!("CREATE MATERIALIZED VIEW {qname}{options} AS\n{body}\nWITH NO DATA")
                } else {
                    format!("CREATE VIEW {qname}{options} AS\n{body}")
                },
                view: Some(ViewKind {
                    materialized,
                    populated: get(row, "populated")?,
                }),
                qname,
                relations: get(row, "relations")?,
                functions: get(row, "functions")?,
            });
        }
        items.extend(
            functions
                .into_iter()
                .filter(|function| function.phase == FunctionPhase::WithViews)
                .map(|function| ViewItem {
                    oid: function.oid,
                    view: None,
                    sql: function.sql,
                    qname: String::new(),
                    relations: function.relations,
                    functions: function.functions,
                }),
        );
        if items.is_empty() {
            return Ok(());
        }
        // Oid só é único dentro do próprio catálogo.
        let items = ordered_by(
            items,
            |item| (item.view.is_some(), item.oid),
            |item| {
                let relations = item.relations.iter().map(|oid| (true, *oid));
                relations
                    .chain(item.functions.iter().map(|oid| (false, *oid)))
                    .collect()
            },
        );

        self.progress.stage("Views");
        self.out.section("Views").await?;
        for item in &items {
            self.out.statement(&item.sql).await?;
        }
        self.indexes("'m'").await?;
        for item in &items {
            if item
                .view
                .as_ref()
                .is_some_and(|view| view.materialized && view.populated)
            {
                self.out
                    .statement(&format!("REFRESH MATERIALIZED VIEW {}", item.qname))
                    .await?;
            }
        }
        Ok(())
    }

    async fn triggers(&mut self) -> Result<(), DatabaseError> {
        // Partições herdam o trigger do pai (PostgreSQL 13+): o clone não vai.
        let clone_filter = if self.version_num >= 130_000 {
            "AND t.tgparentid = 0"
        } else {
            ""
        };
        let list = rows(
            self.conn,
            &format!(
                "SELECT pg_get_triggerdef(t.oid) AS def, quote_ident(t.tgname) AS q, \
                 format('%I.%I', n.nspname, c.relname) AS tbl, t.tgenabled::text AS enabled \
                 FROM pg_trigger t \
                 JOIN pg_class c ON c.oid = t.tgrelid JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE NOT t.tgisinternal {clone_filter} AND {USER_NAMESPACES} AND {} ORDER BY t.oid",
                not_from_extension("pg_class", "c.oid")
            ),
        )
        .await?;
        if list.is_empty() {
            return Ok(());
        }
        self.out.section("Triggers").await?;
        for row in &list {
            let def: String = get(row, "def")?;
            self.out.statement(&def).await?;
            self.firing_mode(
                "TRIGGER",
                &get::<String>(row, "tbl")?,
                &get::<String>(row, "q")?,
                &get::<String>(row, "enabled")?,
            )
            .await?;
        }
        Ok(())
    }

    /// Conta o que existe e o dump não leva.
    async fn warnings(&mut self) -> Result<(), DatabaseError> {
        let row = sqlx::query(AssertSqlSafe(format!(
            "SELECT \
             (SELECT count(*) FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace \
              WHERE p.prokind = 'w' AND {USER_NAMESPACES} AND {proc}) AS window_functions, \
             (SELECT count(*) FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
              WHERE c.relkind = 'f' AND {USER_NAMESPACES}) AS foreign_tables, \
             (SELECT count(*) FROM pg_operator o JOIN pg_namespace n ON n.oid = o.oprnamespace \
              WHERE {USER_NAMESPACES} AND {operator}) AS operators, \
             (SELECT count(*) FROM pg_cast ca WHERE ca.oid >= 16384 AND {cast}) AS casts, \
             (SELECT count(*) FROM pg_event_trigger e WHERE {event}) AS event_triggers, \
             (SELECT count(*) FROM pg_publication) AS publications, \
             (SELECT count(*) FROM pg_index i JOIN pg_class c ON c.oid = i.indrelid \
              JOIN pg_namespace n ON n.oid = c.relnamespace \
              WHERE NOT i.indisvalid AND c.relkind <> 'p' AND {USER_NAMESPACES}) AS invalid_indexes, \
             (SELECT count(*) FROM pg_largeobject_metadata) AS large_objects",
            proc = not_from_extension("pg_proc", "p.oid"),
            operator = not_from_extension("pg_operator", "o.oid"),
            cast = not_from_extension("pg_cast", "ca.oid"),
            event = not_from_extension("pg_event_trigger", "e.oid"),
        )))
        .fetch_one(&mut *self.conn)
        .await
        .map_err(|error| DatabaseError::query(&error))?;

        for (column, label) in [
            ("window_functions", "função(ões) de janela em C"),
            ("foreign_tables", "tabela(s) estrangeira(s)"),
            ("operators", "operador(es) próprio(s)"),
            ("casts", "conversão(ões) de tipo (CREATE CAST)"),
            ("event_triggers", "trigger(s) de evento"),
            ("publications", "publicação(ões) de replicação"),
            ("invalid_indexes", "índice(s) inválido(s)"),
            ("large_objects", "objeto(s) grande(s) (large objects)"),
        ] {
            let count: i64 = get(&row, column)?;
            if count > 0 {
                self.stats
                    .warnings
                    .push(format!("{count} {label} não entram no backup"));
            }
        }
        Ok(())
    }
}

/// [`dependency_order`] por chave: `deps` devolve as chaves de que o item
/// depende; as que não estão na lista são ignoradas.
fn ordered_by<T, K: Eq + std::hash::Hash>(
    items: Vec<T>,
    key: impl Fn(&T) -> K,
    deps: impl Fn(&T) -> Vec<K>,
) -> Vec<T> {
    let index: HashMap<K, usize> = items
        .iter()
        .enumerate()
        .map(|(position, item)| (key(item), position))
        .collect();
    let deps: Vec<Vec<usize>> = items
        .iter()
        .map(|item| {
            deps(item)
                .iter()
                .filter_map(|dep| index.get(dep).copied())
                .collect()
        })
        .collect();
    dependency_order(items, |position| deps[position].clone())
}
