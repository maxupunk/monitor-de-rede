//! MySQL e MariaDB: dump por `SHOW CREATE` e `INSERT` estendido.
//!
//! ## A estrutura é a do próprio servidor
//!
//! `SHOW CREATE TABLE/VIEW/PROCEDURE/FUNCTION/TRIGGER` devolve o DDL exato, e é
//! ele que vai para o arquivo. A conexão do dump usa o banco como padrão: assim
//! o servidor omite o nome do banco nas views e rotinas, e o dump restaura em
//! um banco de outro nome. O `DEFINER` sai — ele amarraria o objeto a um
//! usuário que pode não existir no servidor de destino.
//!
//! ## Os valores são citados pelo servidor
//!
//! Cada coluna volta já pronta para o `VALUES`: `QUOTE(coluna)` para texto,
//! número, data e JSON. Nenhum tipo é convertido aqui — e por isso não há tipo
//! que este módulo "não conheça". `QUOTE(NULL)` já devolve o texto `NULL`; um
//! nulo de verdade é o servidor dizendo que o valor citado passou do
//! `max_allowed_packet`, e o dump **falha**: juntar as colunas no servidor
//! (`CONCAT_WS`) pulava o nulo em silêncio, e a linha saía sem a coluna.
//!
//! Binário e geometria vêm crus e viram literal aqui ([`binary_literal`]):
//! `HEX()` no servidor dobraria o valor e bateria no mesmo limite.
//!
//! ## Foto consistente
//!
//! `START TRANSACTION WITH CONSISTENT SNAPSHOT` em `REPEATABLE READ`: tabelas
//! InnoDB saem de um instante só, sem travar a escrita (é o `--single-transaction`
//! do `mysqldump`). MyISAM não tem transação — é o mesmo limite do `mysqldump`.

use std::{collections::HashMap, time::Duration};

use async_trait::async_trait;
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use futures::TryStreamExt;
use sqlx::{
    mysql::{MySqlConnectOptions, MySqlDatabaseError, MySqlRow, MySqlSslMode},
    AssertSqlSafe, Connection, MySqlConnection, Row,
};

use super::{
    connect_with_timeout,
    dump::{DumpStats, DumpWriter},
    restore::{apply_script, LineReader, RestoreSession, RestoreStats},
    sql::{order::dependency_order, quote_ident, validate_existing_name},
    unless_cancelled, within, DatabaseEngine, DatabaseError, DatabaseTarget, Driver, EngineFamily,
    Probe, Progress, RestoreMode, SslMode, CLEANUP_STEP, LONG_STEP,
};
use netmonitor_core::shared::cancellation::CancelWindow;

const FAMILY: EngineFamily = EngineFamily::Mysql;

/// Bancos do próprio servidor, fora da lista.
const SYSTEM_DATABASES: [&str; 4] = ["information_schema", "mysql", "performance_schema", "sys"];

/// Teto de um `INSERT` estendido. Bem abaixo do `max_allowed_packet` padrão
/// (4 MB nos servidores antigos): o restore não pode esbarrar nele.
const INSERT_BATCH_BYTES: usize = 512 * 1024;

/// A partir daqui o binário vai em base64 (1,33×) e não em hexa (2×): é o que
/// ainda cabe no `max_allowed_packet` de quem restaura.
const BASE64_THRESHOLD: usize = 1024 * 1024;

/// O `sql_mode` da restauração, fora das rotinas.
const RESTORE_SQL_MODE: &str = "NO_AUTO_VALUE_ON_ZERO";

pub struct MysqlDriver;

async fn connect(
    target: &DatabaseTarget,
    database: Option<&str>,
) -> Result<MySqlConnection, DatabaseError> {
    let mut options = MySqlConnectOptions::new()
        .host(&target.host)
        .port(target.port)
        .username(&target.username)
        .password(&target.password)
        .charset("utf8mb4")
        .ssl_mode(match target.ssl_mode {
            SslMode::Disable => MySqlSslMode::Disabled,
            SslMode::Prefer => MySqlSslMode::Preferred,
            SslMode::Require => MySqlSslMode::Required,
        });
    if let Some(database) = database {
        options = options.database(database);
    }
    connect_with_timeout(target, MySqlConnection::connect_with(&options)).await
}

async fn exec(conn: &mut MySqlConnection, sql: &str) -> Result<u64, DatabaseError> {
    sqlx::raw_sql(AssertSqlSafe(sql.to_string()))
        .execute(conn)
        .await
        .map(|done| done.rows_affected())
        .map_err(|error| DatabaseError::query(&error))
}

/// Apaga o banco que vai ser substituído.
///
/// O servidor confere o privilégio e pega a trava de todas as tabelas antes de
/// apagar a primeira: recusado por um desses motivos, o banco está inteiro.
/// Devolvê-lo da cópia de segurança desfaria o que a aplicação gravou desde ela.
async fn drop_for_replace(conn: &mut MySqlConnection, quoted: &str) -> Result<(), DatabaseError> {
    let sql = format!("DROP DATABASE {quoted}");
    let Err(error) = sqlx::raw_sql(AssertSqlSafe(sql)).execute(conn).await else {
        return Ok(());
    };
    let code = error
        .as_database_error()
        .and_then(|db| db.try_downcast_ref::<MySqlDatabaseError>())
        .map(MySqlDatabaseError::number);
    let error = DatabaseError::query(&error);
    Err(match code {
        Some(LOCK_WAIT_TIMEOUT) => DatabaseError::Busy(error.to_string()).untouched(),
        Some(code) if is_refused_up_front(code) => error.untouched(),
        _ => error,
    })
}

/// A trava não veio no prazo de `lock_wait_timeout`.
const LOCK_WAIT_TIMEOUT: u16 = 1205;

/// Sem privilégio (1044, 1227), trava que não veio no prazo ou servidor só de
/// leitura (1290, 1792, 1836).
const fn is_refused_up_front(code: u16) -> bool {
    matches!(code, 1044 | LOCK_WAIT_TIMEOUT | 1227 | 1290 | 1792 | 1836)
}

/// Ajuste que só um dos dois servidores conhece: a recusa não importa.
async fn try_exec(conn: &mut MySqlConnection, sql: &str) -> Result<(), DatabaseError> {
    match exec(conn, sql).await {
        Err(error) if error.is_transient() => Err(error),
        _ => Ok(()),
    }
}

/// Texto de uma coluna. O MySQL devolve parte do `information_schema` e do
/// `SHOW CREATE` como binário conforme a versão; os dois chegam aqui.
fn text(row: &MySqlRow, index: usize) -> Result<Option<String>, DatabaseError> {
    if let Ok(value) = row.try_get::<Option<String>, _>(index) {
        return Ok(value);
    }
    row.try_get::<Option<Vec<u8>>, _>(index)
        .map(|value| value.map(|bytes| String::from_utf8_lossy(&bytes).into_owned()))
        .map_err(|error| DatabaseError::Query(format!("coluna {index}: {error}")))
}

fn required_text(row: &MySqlRow, index: usize) -> Result<String, DatabaseError> {
    text(row, index)?.ok_or_else(|| {
        DatabaseError::Query("o servidor não devolveu a definição — falta privilégio?".to_string())
    })
}

#[async_trait]
impl Driver for MysqlDriver {
    async fn probe(&self, target: &DatabaseTarget) -> Result<Probe, DatabaseError> {
        let started = std::time::Instant::now();
        let mut conn = connect(target, target.database.as_deref()).await?;
        let row = sqlx::query("SELECT VERSION()")
            .fetch_one(&mut conn)
            .await
            .map_err(|error| DatabaseError::query(&error))?;
        let version = required_text(&row, 0)?;
        let latency_ms = i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX);
        let list = sqlx::query("SHOW DATABASES")
            .fetch_all(&mut conn)
            .await
            .map_err(|error| DatabaseError::query(&error))?;
        let databases = list
            .iter()
            .filter_map(|row| text(row, 0).ok().flatten())
            .filter(|name| !SYSTEM_DATABASES.contains(&name.as_str()))
            .collect();
        let _ = conn.close().await;
        let label = if version.to_ascii_lowercase().contains("mariadb") {
            "MariaDB"
        } else {
            "MySQL"
        };
        Ok(Probe {
            latency_ms,
            version: format!("{label} {version}"),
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
        let mut conn = connect(target, Some(database)).await?;
        let row = sqlx::query("SELECT VERSION()")
            .fetch_one(&mut conn)
            .await
            .map_err(|error| DatabaseError::query(&error))?;
        let version = required_text(&row, 0)?;
        // `sql_mode` previsível: com ANSI_QUOTES o `SHOW CREATE` citaria com
        // aspas duplas, e o arquivo não restauraria num servidor sem ele.
        exec(
            &mut conn,
            "SET SESSION sql_mode = 'NO_ENGINE_SUBSTITUTION', time_zone = '+00:00'",
        )
        .await?;
        exec(
            &mut conn,
            "SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ",
        )
        .await?;
        // O teto de duração de consulta é para a aplicação; uma tabela grande
        // passa dele. MySQL e MariaDB, nesta ordem.
        try_exec(&mut conn, "SET SESSION max_execution_time = 0").await?;
        try_exec(&mut conn, "SET SESSION max_statement_time = 0").await?;
        let row = sqlx::query("SELECT CAST(@@max_allowed_packet AS CHAR), DATABASE()")
            .fetch_one(&mut conn)
            .await
            .map_err(|error| DatabaseError::query(&error))?;
        let max_packet = required_text(&row, 0)?.parse().unwrap_or(usize::MAX);
        let current_database = required_text(&row, 1)?;
        exec(&mut conn, "START TRANSACTION WITH CONSISTENT SNAPSHOT").await?;

        let engine = if version.to_ascii_lowercase().contains("mariadb") {
            DatabaseEngine::Mariadb
        } else {
            DatabaseEngine::Mysql
        };
        out.header(engine, &version, database).await?;
        let mut dumper = Dumper {
            conn: &mut conn,
            out,
            progress,
            stats: DumpStats::default(),
            max_packet,
            database: current_database,
            columns_by_table: HashMap::new(),
        };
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
        let Opened {
            mut admin,
            admin_id,
            mut session,
            session_id,
            existing,
        } = unless_cancelled(progress, open(target, name))
            .await
            .map_err(DatabaseError::untouched)?;
        match (mode, existing) {
            (RestoreMode::NewDatabase, Some(_)) => {
                return Err(DatabaseError::Conflict(format!(
                    "Já existe um banco \"{name}\" — escolha outro nome ou substitua o existente"
                )))
            }
            (RestoreMode::Replace, None) => {
                return Err(DatabaseError::Conflict(format!(
                    "O banco \"{name}\" não existe para ser substituído"
                )))
            }
            (RestoreMode::Replace, Some(Charset { charset, collation })) => {
                // DDL no MySQL não volta atrás: substituir é apagar de fato. A
                // tela diz isso e exige que o operador digite o nome. Daqui em
                // diante, cancelar é devolver o conteúdo pela cópia de segurança.
                progress.stage("Apagando o conteúdo atual");
                progress
                    .enter(CancelWindow::PutsBack)
                    .map_err(DatabaseError::untouched)?;
                let replaced = async {
                    within(LONG_STEP, drop_for_replace(&mut admin, &quoted)).await?;
                    let create = format!(
                        "CREATE DATABASE {quoted} CHARACTER SET {charset} COLLATE {collation}"
                    );
                    within(LONG_STEP, exec(&mut admin, &create)).await
                }
                .await;
                if let Err(cause) = replaced {
                    if cause.is_transient() {
                        end_abandoned(target, admin, admin_id).await;
                    }
                    return Err(cause);
                }
            }
            (RestoreMode::NewDatabase, None) => {
                let create = format!("CREATE DATABASE {quoted} CHARACTER SET utf8mb4");
                within(LONG_STEP, exec(&mut admin, &create)).await?;
            }
        }
        // Parada pelas horas da restauração, ela cairia; a faxina abre outra.
        let _ = tokio::time::timeout(CLEANUP_STEP, admin.close()).await;

        let quoted_name = quoted.clone();
        let result = unless_cancelled(progress, async move {
            exec(&mut session.conn, &format!("USE {quoted_name}")).await?;
            let stats = apply_script(&mut session, FAMILY, input, progress).await?;
            progress.enter(CancelWindow::Closed)?;
            let _ = tokio::time::timeout(CLEANUP_STEP, session.conn.close()).await;
            Ok(stats)
        })
        .await;
        let Err(cause) = result else {
            return result;
        };
        let discard = (mode == RestoreMode::NewDatabase).then_some(quoted.as_str());
        let cleanup = clean_up(target, session_id, discard).await;
        if discard.is_some() {
            return Err(cause.after_cleanup(name, cleanup));
        }
        if let Err(error) = cleanup {
            // Quem devolve o conteúdo espera a trava dela, se ainda houver.
            tracing::warn!(%error, "sessão da restauração interrompida não foi encerrada no servidor");
        }
        Err(cause)
    }
}

/// Como o banco que vai ser substituído guarda texto.
struct Charset {
    charset: String,
    collation: String,
}

/// O que a restauração precisa ter à mão antes de mexer em qualquer coisa.
struct Opened {
    admin: MySqlConnection,
    admin_id: Option<u64>,
    /// Aberta já aqui: depois do `DROP DATABASE`, não conseguir conectar
    /// deixaria o banco vazio.
    session: MysqlSession,
    session_id: Option<u64>,
    /// O banco, quando ele existe.
    existing: Option<Charset>,
}

async fn open(target: &DatabaseTarget, name: &str) -> Result<Opened, DatabaseError> {
    let mut admin = connect(target, None).await?;
    // Uma transação esquecida aberta seguraria o `DROP DATABASE` pelo prazo
    // padrão do servidor, que é de um ano.
    exec(&mut admin, "SET SESSION lock_wait_timeout = 120").await?;
    let mut session = MysqlSession {
        conn: connect(target, None).await?,
    };
    let session_id = connection_id(&mut session.conn).await;
    let row = sqlx::query(
        "SELECT DEFAULT_CHARACTER_SET_NAME, DEFAULT_COLLATION_NAME \
         FROM information_schema.SCHEMATA WHERE SCHEMA_NAME = ?",
    )
    .bind(name)
    .fetch_optional(&mut admin)
    .await
    .map_err(|error| DatabaseError::query(&error))?;
    let existing = row
        .map(|row| {
            Ok::<_, DatabaseError>(Charset {
                charset: required_text(&row, 0)?,
                collation: required_text(&row, 1)?,
            })
        })
        .transpose()?;
    Ok(Opened {
        admin_id: connection_id(&mut admin).await,
        admin,
        session,
        session_id,
        existing,
    })
}

/// O id da sessão no servidor, como texto: o tipo da função muda entre MySQL e
/// MariaDB. Sem ele, só não há como encerrá-la se a restauração parar.
pub(super) async fn connection_id(conn: &mut MySqlConnection) -> Option<u64> {
    let row = sqlx::query("SELECT CAST(CONNECTION_ID() AS CHAR)")
        .fetch_one(conn)
        .await
        .ok()?;
    text(&row, 0).ok().flatten()?.parse().ok()
}

/// Encerra a sessão administrativa largada no meio de um `DROP DATABASE`, e
/// espera ela sair.
///
/// O servidor continuaria apagando: quem devolve o conteúdo disputaria a trava
/// com ela, ou recriaria o banco para ela apagar em seguida.
async fn end_abandoned(target: &DatabaseTarget, admin: MySqlConnection, id: Option<u64>) {
    drop(admin);
    let Some(id) = id else {
        return;
    };
    let ended = async {
        let mut conn = connect(target, None).await?;
        within(LONG_STEP, end_session(&mut conn, id)).await?;
        let _ = tokio::time::timeout(CLEANUP_STEP, conn.close()).await;
        Ok::<_, DatabaseError>(())
    };
    if let Err(error) = ended.await {
        tracing::warn!(%error, "sessão que apagava o banco não foi encerrada no servidor");
    }
}

/// Desfaz no servidor o que uma restauração interrompida deixou: a sessão e,
/// quando era um banco novo, ele.
async fn clean_up(
    target: &DatabaseTarget,
    session_id: Option<u64>,
    discard: Option<&str>,
) -> Result<(), DatabaseError> {
    let mut admin = connect(target, None).await?;
    if let Some(id) = session_id {
        let ended = within(CLEANUP_STEP, end_session(&mut admin, id)).await;
        if discard.is_none() {
            ended?;
        } else if let Err(error) = ended {
            // O `DROP` a seguir espera por ela e diz melhor o que ficou.
            tracing::warn!(%error, "sessão da restauração interrompida não foi encerrada");
        }
    }
    if let Some(quoted) = discard {
        // Congelado, o servidor é descoberto aqui; vivo, apagar um banco grande
        // demora, e desistir mandaria apagar à mão o que ele já está apagando.
        let set = exec(&mut admin, "SET SESSION lock_wait_timeout = 120");
        within(CLEANUP_STEP, set).await?;
        let drop = format!("DROP DATABASE IF EXISTS {quoted}");
        within(LONG_STEP, exec(&mut admin, &drop)).await?;
    }
    let _ = tokio::time::timeout(CLEANUP_STEP, admin.close()).await;
    Ok(())
}

/// Encerra a sessão no servidor e espera ela sair. Quem chama põe o teto.
///
/// O servidor termina o comando em curso antes de notar que o cliente se foi,
/// e até lá ela segura a trava que o `DROP DATABASE` seguinte pede. O `KILL`
/// só marca a sessão: ela ainda desfaz o que estava fazendo.
pub(super) async fn end_session(admin: &mut MySqlConnection, id: u64) -> Result<(), DatabaseError> {
    // Recusado quando ela já saiu: quem responde é a lista abaixo.
    let killed = exec(admin, &format!("KILL {id}")).await;
    loop {
        let alive = sqlx::query("SELECT 1 FROM information_schema.PROCESSLIST WHERE ID = ?")
            .bind(id)
            .fetch_optional(&mut *admin)
            .await
            .map_err(|error| DatabaseError::query(&error))?;
        if alive.is_none() {
            return Ok(());
        }
        if killed.is_err() {
            return killed.map(|_| ());
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

struct MysqlSession {
    conn: MySqlConnection,
}

#[async_trait]
impl RestoreSession for MysqlSession {
    async fn execute(&mut self, statement: &str) -> Result<u64, DatabaseError> {
        exec(&mut self.conn, statement).await
    }
}

struct ColumnMeta {
    name: String,
    data_type: String,
    extra: String,
}

struct Dumper<'a> {
    conn: &'a mut MySqlConnection,
    out: &'a mut DumpWriter,
    progress: &'a dyn Progress,
    stats: DumpStats,
    /// `max_allowed_packet` do servidor de origem.
    max_packet: usize,
    /// O banco em curso, como o servidor o escreve.
    database: String,
    columns_by_table: HashMap<String, Vec<ColumnMeta>>,
}

impl Dumper<'_> {
    async fn run(&mut self) -> Result<(), DatabaseError> {
        for statement in [
            "SET NAMES utf8mb4",
            "SET TIME_ZONE = '+00:00'",
            "SET FOREIGN_KEY_CHECKS = 0",
            "SET UNIQUE_CHECKS = 0",
            "SET SQL_NOTES = 0",
        ] {
            self.out.statement(statement).await?;
        }
        self.sql_mode(RESTORE_SQL_MODE).await?;

        let objects = sqlx::query(
            "SELECT TABLE_NAME, TABLE_TYPE FROM information_schema.TABLES \
             WHERE TABLE_SCHEMA = DATABASE() ORDER BY TABLE_NAME",
        )
        .fetch_all(&mut *self.conn)
        .await
        .map_err(|error| DatabaseError::query(&error))?;
        let mut tables = Vec::new();
        let mut views = Vec::new();
        let mut sequences = Vec::new();
        let mut versioned = 0;
        for row in &objects {
            let name = required_text(row, 0)?;
            match required_text(row, 1)?.as_str() {
                "BASE TABLE" => tables.push(name),
                "SYSTEM VERSIONED" => {
                    versioned += 1;
                    tables.push(name);
                }
                "SEQUENCE" => sequences.push(name),
                "VIEW" => views.push(name),
                // Temporária de outra sessão, view do sistema: nada a copiar.
                _ => {}
            }
        }
        if versioned > 0 {
            self.stats.warnings.push(format!(
                "{versioned} tabela(s) com histórico (SYSTEM VERSIONING): só as linhas atuais \
                 entram no backup"
            ));
        }

        // Antes das tabelas: o default de uma coluna pode ser a sequência.
        if !sequences.is_empty() {
            self.out.section("Sequências").await?;
        }
        for sequence in &sequences {
            let row = self.show_create("SEQUENCE", sequence).await?;
            self.out.statement(&required_text(&row, 1)?).await?;
        }
        // O MariaDB escreve o banco no default (`nextval(`loja`.`seq`)`): numa
        // cópia com outro nome, a coluna usaria a sequência do banco original.
        let qualified = format!("nextval({}.", quote_ident(FAMILY, &self.database));

        self.out.section("Tabelas").await?;
        for table in &tables {
            self.progress.stage(&format!("Estrutura de {table}"));
            let row = self.show_create("TABLE", table).await?;
            let ddl = required_text(&row, 1)?;
            let ddl = if sequences.is_empty() {
                ddl
            } else {
                ddl.replace(&qualified, "nextval(")
            };
            self.out.statement(&ddl).await?;
            self.stats.tables += 1;
        }

        self.load_all_columns().await?;
        self.out.section("Dados").await?;
        for table in &tables {
            self.table_data(table).await?;
        }
        for sequence in &sequences {
            self.sequence_value(sequence).await?;
        }

        self.routines().await?;
        self.views(&views).await?;
        self.triggers().await?;
        self.events_warning().await?;

        self.out.section("Fim").await?;
        self.out.statement("SET FOREIGN_KEY_CHECKS = 1").await?;
        self.out.statement("SET UNIQUE_CHECKS = 1").await?;
        self.progress.bytes(self.out.bytes());
        Ok(())
    }

    async fn show_create(&mut self, kind: &str, name: &str) -> Result<MySqlRow, DatabaseError> {
        sqlx::query(AssertSqlSafe(format!(
            "SHOW CREATE {kind} {}",
            quote_ident(FAMILY, name)
        )))
        .fetch_one(&mut *self.conn)
        .await
        .map_err(|error| DatabaseError::query(&error))
    }

    async fn load_all_columns(&mut self) -> Result<(), DatabaseError> {
        let rows = sqlx::query(
            "SELECT TABLE_NAME, COLUMN_NAME, DATA_TYPE, EXTRA FROM information_schema.COLUMNS \
             WHERE TABLE_SCHEMA = DATABASE() ORDER BY TABLE_NAME, ORDINAL_POSITION",
        )
        .fetch_all(&mut *self.conn)
        .await
        .map_err(|error| DatabaseError::query(&error))?;
        self.columns_by_table.clear();
        let mut spatial_columns = 0_usize;
        for row in &rows {
            let table = required_text(row, 0)?;
            let name = required_text(row, 1)?;
            let data_type = required_text(row, 2)?;
            let extra = text(row, 3)?.unwrap_or_default();
            if is_spatial_type(&data_type) {
                spatial_columns += 1;
            }
            self.columns_by_table
                .entry(table)
                .or_default()
                .push(ColumnMeta {
                    name,
                    data_type,
                    extra,
                });
        }
        if spatial_columns > 0 {
            self.stats.warnings.push(format!(
                "{spatial_columns} coluna(s) espacial(is) (GEOMETRY/POINT): verifique a restauração em MySQL 8+"
            ));
        }
        Ok(())
    }

    /// Valor da sequência (MariaDB), lido depois dos dados: ela não respeita a
    /// foto, e adiantada não repete número.
    async fn sequence_value(&mut self, name: &str) -> Result<(), DatabaseError> {
        let quoted = quote_ident(FAMILY, name);
        let row = sqlx::query(AssertSqlSafe(format!(
            "SELECT CAST(next_not_cached_value AS CHAR) FROM {quoted}"
        )))
        .fetch_one(&mut *self.conn)
        .await
        .map_err(|error| DatabaseError::query(&error))?;
        let next = required_text(&row, 0)?;
        self.out
            .statement(&format!("SELECT SETVAL({quoted}, {next}, 0)"))
            .await
    }

    async fn table_data(&mut self, table: &str) -> Result<(), DatabaseError> {
        let Some(columns) = self.columns_by_table.get(table) else {
            return Ok(());
        };
        let mut names = Vec::new();
        let mut selected = Vec::new();
        let mut raw = Vec::new();
        for col in columns {
            if is_generated(&col.extra) {
                continue;
            }
            let quoted = quote_ident(FAMILY, &col.name);
            let expression = value_expression(&quoted, &col.data_type);
            raw.push(expression.is_none());
            selected.push(expression.unwrap_or_else(|| quoted.clone()));
            names.push(quoted);
        }
        if names.is_empty() {
            return Ok(());
        }

        self.progress.stage(&format!("Dados de {table}"));
        let qtable = quote_ident(FAMILY, table);
        let insert = format!("INSERT INTO {qtable} ({}) VALUES", names.join(", "));
        let select = format!("SELECT {} FROM {qtable}", selected.join(", "));

        let mut batch = String::new();
        let mut in_batch = 0_u64;
        let mut largest = 0_usize;
        let mut tuple = String::new();
        let mut stream = sqlx::query(AssertSqlSafe(select)).fetch(&mut *self.conn);
        while let Some(row) = stream
            .try_next()
            .await
            .map_err(|error| DatabaseError::query(&error))?
        {
            tuple.clear();
            tuple.push('(');
            for (index, raw) in raw.iter().enumerate() {
                if index > 0 {
                    tuple.push(',');
                }
                push_value(&mut tuple, &row, index, *raw).map_err(|problem| {
                    DatabaseError::Query(format!(
                        "tabela {table}, coluna {}: {problem}",
                        names[index]
                    ))
                })?;
            }
            tuple.push(')');
            // Uma linha enorme vai sozinha: somada ao lote, passaria do limite
            // de quem restaura sem necessidade.
            if !batch.is_empty() && batch.len() + tuple.len() > INSERT_BATCH_BYTES {
                self.out.statement(&batch).await?;
                self.stats.rows += in_batch;
                self.progress.rows(in_batch);
                self.progress.bytes(self.out.bytes());
                batch.clear();
                in_batch = 0;
            }
            if batch.is_empty() {
                batch.push_str(&insert);
                batch.push('\n');
            } else {
                batch.push_str(",\n");
            }
            batch.push_str(&tuple);
            largest = largest.max(batch.len());
            in_batch += 1;
        }
        drop(stream);
        if !batch.is_empty() {
            self.out.statement(&batch).await?;
            self.stats.rows += in_batch;
            self.progress.rows(in_batch);
            self.progress.bytes(self.out.bytes());
        }
        if largest >= self.max_packet {
            self.stats.warnings.push(format!(
                "a tabela {table} tem linha de {} MB: para restaurar, o servidor precisa de \
                 max_allowed_packet maior que isso",
                largest.div_ceil(1024 * 1024)
            ));
        }
        Ok(())
    }

    async fn sql_mode(&mut self, mode: &str) -> Result<(), DatabaseError> {
        self.out
            .statement(&format!("SET SQL_MODE = '{}'", portable_sql_mode(mode)))
            .await
    }

    async fn routines(&mut self) -> Result<(), DatabaseError> {
        let list = sqlx::query(
            "SELECT ROUTINE_NAME, ROUTINE_TYPE FROM information_schema.ROUTINES \
             WHERE ROUTINE_SCHEMA = DATABASE() ORDER BY ROUTINE_TYPE, ROUTINE_NAME",
        )
        .fetch_all(&mut *self.conn)
        .await
        .map_err(|error| DatabaseError::query(&error))?;
        if list.is_empty() {
            return Ok(());
        }
        self.progress.stage("Procedures e funções");
        self.out.section("Procedures e funções").await?;
        for row in &list {
            let name = required_text(row, 0)?;
            let kind = required_text(row, 1)?;
            let create = self.show_create(&kind, &name).await?;
            match text(&create, 2)? {
                Some(sql) => {
                    // O modo com que a rotina foi criada decide como ela é lida
                    // (`||` concatena?) e como roda (modo estrito).
                    self.sql_mode(&text(&create, 1)?.unwrap_or_default())
                        .await?;
                    self.delimited(&strip_definer(&sql)).await?;
                }
                None => self.stats.warnings.push(format!(
                    "{} {name}: sem privilégio para ler a definição",
                    kind.to_lowercase()
                )),
            }
        }
        self.sql_mode(RESTORE_SQL_MODE).await
    }

    async fn views(&mut self, names: &[String]) -> Result<(), DatabaseError> {
        if names.is_empty() {
            return Ok(());
        }
        self.progress.stage("Views");
        let mut views = Vec::with_capacity(names.len());
        for name in names {
            // View que cita tabela ou coluna que não existe mais: o servidor a
            // descreve, mas recusa criá-la — e a restauração inteira pararia.
            let usable = exec(
                self.conn,
                &format!("SELECT 1 FROM {} LIMIT 0", quote_ident(FAMILY, name)),
            )
            .await;
            if let Err(error) = usable {
                if error.is_transient() {
                    return Err(error);
                }
                self.stats.warnings.push(format!(
                    "view {name} não funciona na origem e ficou de fora: {error}"
                ));
                continue;
            }
            let row = self.show_create("VIEW", name).await?;
            views.push((name.clone(), strip_definer(&required_text(&row, 1)?)));
        }
        // Sem catálogo de dependências portável entre MySQL e MariaDB: uma view
        // depende da outra se a cita pelo nome.
        let cited: Vec<String> = views
            .iter()
            .map(|(name, _)| quote_ident(FAMILY, name))
            .collect();
        let deps: Vec<Vec<usize>> = views
            .iter()
            .map(|(_, sql)| {
                let body = sql
                    .split_once(" AS ")
                    .map_or(sql.as_str(), |(_, body)| body);
                cited
                    .iter()
                    .enumerate()
                    .filter(|(_, quoted)| body.contains(quoted.as_str()))
                    .map(|(index, _)| index)
                    .collect()
            })
            .collect();
        let views = dependency_order(views, |index| deps[index].clone());

        self.out.section("Views").await?;
        for (_, sql) in &views {
            self.out.statement(sql).await?;
        }
        Ok(())
    }

    async fn triggers(&mut self) -> Result<(), DatabaseError> {
        let list = sqlx::query(
            "SELECT TRIGGER_NAME FROM information_schema.TRIGGERS \
             WHERE TRIGGER_SCHEMA = DATABASE() ORDER BY EVENT_OBJECT_TABLE, ACTION_ORDER",
        )
        .fetch_all(&mut *self.conn)
        .await
        .map_err(|error| DatabaseError::query(&error))?;
        if list.is_empty() {
            return self.trigger_privilege_warning().await;
        }
        self.out.section("Triggers").await?;
        for row in &list {
            let name = required_text(row, 0)?;
            let create = self.show_create("TRIGGER", &name).await?;
            self.sql_mode(&text(&create, 1)?.unwrap_or_default())
                .await?;
            self.delimited(&strip_definer(&required_text(&create, 2)?))
                .await?;
        }
        self.sql_mode(RESTORE_SQL_MODE).await
    }

    /// Sem o privilégio `TRIGGER` o servidor responde "nenhum trigger", e não
    /// um erro: o operador precisa saber que a lista vazia pode não ser vazia.
    async fn trigger_privilege_warning(&mut self) -> Result<(), DatabaseError> {
        let grants = sqlx::query("SHOW GRANTS")
            .fetch_all(&mut *self.conn)
            .await
            .map_err(|error| DatabaseError::query(&error))?;
        let grants: Vec<String> = grants
            .iter()
            .filter_map(|row| text(row, 0).ok().flatten())
            .collect();
        if !may_see_triggers(&grants) {
            self.stats.warnings.push(
                "o usuário do backup não tem o privilégio TRIGGER: se houver triggers, eles \
                 não entram no backup"
                    .to_string(),
            );
        }
        Ok(())
    }

    async fn events_warning(&mut self) -> Result<(), DatabaseError> {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM information_schema.EVENTS WHERE EVENT_SCHEMA = DATABASE()",
        )
        .fetch_one(&mut *self.conn)
        .await
        .unwrap_or(0);
        if count > 0 {
            self.stats.warnings.push(format!(
                "{count} evento(s) agendado(s) não entram no backup"
            ));
        }
        Ok(())
    }

    /// Corpo com `;` dentro: entre `DELIMITER ;;` e `DELIMITER ;`, como o
    /// cliente `mysql` espera.
    async fn delimited(&mut self, sql: &str) -> Result<(), DatabaseError> {
        self.out.line("DELIMITER ;;").await?;
        // Em linha própria: depois de um comentário no fim do corpo, o `;;` na
        // mesma linha faria parte dele.
        self.out.line(sql.trim_end()).await?;
        self.out.line(";;").await?;
        self.out.line("DELIMITER ;").await
    }
}

/// Coluna gerada: o servidor a calcula, e um `INSERT` com valor nela falha.
///
/// O MySQL 8 também marca `DEFAULT_GENERATED` em coluna com default por
/// expressão (`CURRENT_TIMESTAMP`) — essa tem dado próprio e precisa ir.
#[must_use]
pub fn is_generated(extra: &str) -> bool {
    let extra = extra.to_ascii_uppercase();
    [
        "VIRTUAL GENERATED",
        "STORED GENERATED",
        "PERSISTENT GENERATED",
    ]
    .iter()
    .any(|marker| extra.contains(marker))
}

/// Expressão SQL que transforma a coluna num literal pronto para o `VALUES`;
/// `None` para o binário, que vem cru e vira literal em [`binary_literal`].
#[must_use]
pub fn value_expression(column: &str, data_type: &str) -> Option<String> {
    let data_type = data_type.to_ascii_lowercase();
    match data_type.as_str() {
        "binary" | "varbinary" | "tinyblob" | "blob" | "mediumblob" | "longblob" | "vector"
        | "raw" => None,
        spatial if is_spatial_type(spatial) => None,
        "bit" => Some(format!(
            "CASE WHEN {column} IS NULL THEN 'NULL' ELSE CONCAT('0x', HEX({column})) END"
        )),
        // `FLOAT` sai com 6 algarismos; como `DOUBLE`, com os que ele tem.
        "float" => Some(format!("QUOTE({column} + 0E0)")),
        "char" | "varchar" | "tinytext" | "text" | "mediumtext" | "longtext" | "enum" | "set" => {
            Some(format!("QUOTE(CONVERT({column} USING utf8mb4))"))
        }
        _ => Some(format!("QUOTE({column})")),
    }
}

/// Acrescenta o valor da coluna `index` a `out`, como literal.
fn push_value(out: &mut String, row: &MySqlRow, index: usize, raw: bool) -> Result<(), String> {
    if raw {
        return match row.try_get_unchecked::<Option<&[u8]>, _>(index) {
            Ok(Some(bytes)) => {
                out.push_str(&binary_literal(bytes));
                Ok(())
            }
            Ok(None) => {
                out.push_str("NULL");
                Ok(())
            }
            Err(error) => Err(error.to_string()),
        };
    }
    match row.try_get_unchecked::<Option<&str>, _>(index) {
        Ok(Some(literal)) => {
            out.push_str(literal);
            Ok(())
        }
        Ok(None) => Err(
            "o valor passa do max_allowed_packet do servidor — aumente-o para fazer o backup"
                .to_string(),
        ),
        Err(error) => Err(error.to_string()),
    }
}

/// Literal de um valor binário.
#[must_use]
pub fn binary_literal(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        // `0x` sozinho não é literal válido.
        "''".to_string()
    } else if bytes.len() > BASE64_THRESHOLD {
        format!("FROM_BASE64('{}')", BASE64.encode(bytes))
    } else {
        format!("0x{}", hex::encode_upper(bytes))
    }
}

/// O `sql_mode` sem o que o MySQL 8 não aceita mais — são modos que só mudavam
/// o texto do `SHOW CREATE` ou o `GRANT`.
#[must_use]
pub fn portable_sql_mode(mode: &str) -> String {
    const REMOVED: [&str; 4] = [
        "NO_AUTO_CREATE_USER",
        "NO_FIELD_OPTIONS",
        "NO_KEY_OPTIONS",
        "NO_TABLE_OPTIONS",
    ];
    mode.split(',')
        .map(str::trim)
        .filter(|item| {
            item.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') && !REMOVED.contains(item)
        })
        .collect::<Vec<_>>()
        .join(",")
}

/// O `SHOW GRANTS` permite ver triggers? Papel (`GRANT `papel`@`%` TO …`)
/// conta como sim: o que ele dá não aparece aqui.
#[must_use]
pub fn may_see_triggers(grants: &[String]) -> bool {
    grants.iter().any(|grant| {
        let upper = grant.to_ascii_uppercase();
        let privileges = upper.split(" ON ").next().unwrap_or_default();
        !upper.contains(" ON ")
            || privileges.contains("ALL PRIVILEGES")
            || privileges.contains("TRIGGER")
    })
}

fn is_spatial_type(data_type: &str) -> bool {
    matches!(
        data_type.to_ascii_lowercase().as_str(),
        "geometry"
            | "point"
            | "linestring"
            | "polygon"
            | "multipoint"
            | "multilinestring"
            | "multipolygon"
            | "geometrycollection"
            | "geomcollection"
    )
}

/// Tira o `DEFINER=...` (ou `DEFINER = ...`) do cabeçalho de um `CREATE`.
#[must_use]
pub fn strip_definer(sql: &str) -> String {
    let upper = sql.to_ascii_uppercase();
    // Limita a busca ao cabeçalho `CREATE ...` antes do tipo de objeto para
    // nunca mexer em texto literal dentro do corpo da view/routine/trigger.
    let header_end = [
        " VIEW ",
        " PROCEDURE ",
        " FUNCTION ",
        " TRIGGER ",
        " EVENT ",
    ]
    .iter()
    .filter_map(|kw| upper.find(kw))
    .min()
    .unwrap_or(upper.len());
    let header = &upper[..header_end];
    let Some(start) = header.find("DEFINER") else {
        return sql.to_string();
    };
    let bytes = sql.as_bytes();
    let mut after_kw = start + "DEFINER".len();
    while after_kw < header_end && bytes[after_kw].is_ascii_whitespace() {
        after_kw += 1;
    }
    if after_kw >= header_end || bytes[after_kw] != b'=' {
        return sql.to_string();
    }
    let mut end = after_kw + 1;
    while end < header_end && bytes[end].is_ascii_whitespace() {
        end += 1;
    }
    let mut quote: Option<u8> = None;
    while end < bytes.len() {
        let byte = bytes[end];
        match quote {
            Some(open) if byte == open => quote = None,
            Some(_) => {}
            None if byte == b'`' || byte == b'\'' || byte == b'"' => quote = Some(byte),
            None if byte.is_ascii_whitespace() => break,
            None => {}
        }
        end += 1;
    }
    let rest = sql[end..].trim_start();
    format!("{}{rest}", &sql[..start])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coluna_gerada_fica_fora_mas_default_por_expressao_fica() {
        assert!(is_generated("VIRTUAL GENERATED"));
        assert!(is_generated("STORED GENERATED"));
        assert!(is_generated("PERSISTENT GENERATED"));
        assert!(!is_generated("DEFAULT_GENERATED"));
        assert!(!is_generated(
            "DEFAULT_GENERATED on update CURRENT_TIMESTAMP"
        ));
        assert!(!is_generated("auto_increment"));
    }

    #[test]
    fn binario_vem_cru_e_o_resto_pelo_quote_do_servidor() {
        for binary in ["LONGBLOB", "varbinary", "point", "geomcollection"] {
            assert_eq!(value_expression("`foto`", binary), None);
        }
        assert_eq!(
            value_expression("`nome`", "varchar").unwrap(),
            "QUOTE(CONVERT(`nome` USING utf8mb4))"
        );
        assert_eq!(value_expression("`n`", "int").unwrap(), "QUOTE(`n`)");
        assert_eq!(
            value_expression("`f`", "float").unwrap(),
            "QUOTE(`f` + 0E0)",
            "FLOAT perderia algarismos"
        );
        assert!(value_expression("`b`", "bit").unwrap().contains("HEX(`b`)"));
    }

    #[test]
    fn drop_recusado_nao_pede_para_devolver_o_conteudo() {
        for code in [1044, 1205, 1227, 1290, 1836] {
            assert!(is_refused_up_front(code), "{code}");
        }
        // Pasta do banco com arquivo estranho: as tabelas já saíram.
        assert!(!is_refused_up_front(1010));

        let error = DatabaseError::Dropped("reset".into()).untouched();
        assert!(error.before_changes());
        assert!(error.is_transient(), "a causa ainda decide a repetição");
        assert!(!DatabaseError::Query("x".into()).untouched().is_transient());
    }

    #[test]
    fn literal_binario_vazio_curto_e_grande() {
        assert_eq!(binary_literal(b""), "''");
        assert_eq!(binary_literal(&[0, 0xff]), "0x00FF");
        let big = binary_literal(&vec![7; BASE64_THRESHOLD + 1]);
        assert!(big.starts_with("FROM_BASE64('"));
        assert!(big.len() < BASE64_THRESHOLD * 3 / 2);
    }

    #[test]
    fn sql_mode_fica_so_com_o_que_todo_servidor_aceita() {
        assert_eq!(
            portable_sql_mode("STRICT_TRANS_TABLES,NO_AUTO_CREATE_USER,ANSI_QUOTES"),
            "STRICT_TRANS_TABLES,ANSI_QUOTES"
        );
        assert_eq!(portable_sql_mode(""), "");
        assert_eq!(portable_sql_mode("X'; DROP"), "");
    }

    #[test]
    fn sem_o_privilegio_trigger_a_lista_vazia_nao_e_confiavel() {
        let grants = |list: &[&str]| list.iter().map(ToString::to_string).collect::<Vec<_>>();
        assert!(!may_see_triggers(&grants(&[
            "GRANT USAGE ON *.* TO `b`@`%`",
            "GRANT SELECT, SHOW VIEW ON `loja`.* TO `b`@`%`"
        ])));
        assert!(may_see_triggers(&grants(&[
            "GRANT SELECT, TRIGGER ON `loja`.* TO `b`@`%`"
        ])));
        assert!(may_see_triggers(&grants(&[
            "GRANT ALL PRIVILEGES ON *.* TO `root`@`%`"
        ])));
        assert!(may_see_triggers(&grants(&[
            "GRANT `leitor`@`%` TO `b`@`%`"
        ])));
    }

    #[test]
    fn tira_o_definer_em_todas_as_formas() {
        assert_eq!(
            strip_definer("CREATE ALGORITHM=UNDEFINED DEFINER=`root`@`%` SQL SECURITY DEFINER VIEW `v` AS select 1"),
            "CREATE ALGORITHM=UNDEFINED SQL SECURITY DEFINER VIEW `v` AS select 1"
        );
        assert_eq!(
            strip_definer("CREATE DEFINER=`app user`@`localhost` PROCEDURE `p`() BEGIN END"),
            "CREATE PROCEDURE `p`() BEGIN END"
        );
        assert_eq!(
            strip_definer("CREATE DEFINER=root@localhost TRIGGER t BEFORE INSERT ON x FOR EACH ROW SET @a = 1"),
            "CREATE TRIGGER t BEFORE INSERT ON x FOR EACH ROW SET @a = 1"
        );
        assert_eq!(
            strip_definer("CREATE DEFINER = `root`@`%` VIEW `v` AS SELECT 'DEFINER=x'"),
            "CREATE VIEW `v` AS SELECT 'DEFINER=x'"
        );
        assert_eq!(
            strip_definer("CREATE VIEW `v` AS SELECT 'DEFINER=root@localhost'"),
            "CREATE VIEW `v` AS SELECT 'DEFINER=root@localhost'"
        );
        assert_eq!(
            strip_definer("CREATE TABLE t (a int)"),
            "CREATE TABLE t (a int)"
        );
    }
}
