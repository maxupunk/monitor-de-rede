//! Importar para o histórico uma cópia baixada antes ("Baixar .sql.gz").
//!
//! O operador baixa a cópia, guarda onde quiser e, mais tarde, a devolve pela
//! tela. O arquivo entra no armazenamento da conexão e ganha uma linha no
//! histórico (`trigger = imported`) — dali em diante ele é uma cópia como as
//! outras: a restauração é a mesma ([`super::backups::start_restore`]), com a
//! mesma confirmação, a mesma soma conferida e o mesmo andamento pelo SSE.
//!
//! Só entra o arquivo que o próprio NetMonitor gerou: o cabeçalho diz de qual
//! SGBD e de qual banco ele é ([`DumpHeader`]). Um dump de outra ferramenta
//! (`pg_dump`, `mysqldump`) traz comandos do cliente (`\connect`, `DELIMITER`)
//! que a restauração daqui não executa, e falharia só no meio do caminho.
//!
//! O corpo chega em fluxo e vai para um temporário privado (apagado no fim):
//! nada do arquivo fica na memória. A leitura confere o gzip e o UTF-8 inteiros
//! **antes** de gravar no armazenamento, e a soma calculada nela é a que a
//! restauração confere depois.
//!
//! A importação não aplica a retenção: ela só acrescenta. A cópia importada
//! entra com a data da importação, então o próximo backup não a descarta antes
//! das cópias que já estavam lá.

use chrono::{DateTime, Utc};
use sea_orm::{ActiveModelTrait, DatabaseConnection, Set};
use tokio::io::{AsyncRead, AsyncWriteExt};

use super::{
    backups::{destination_of, object_key, open_local, STATUS_SUCCESS},
    dump::{create_private, TempFile},
    restore::LineReader,
    service,
    sql::validate_database_name,
    DatabaseEngine, DatabaseError,
};
use netmonitor_core::{
    models::database_backups,
    shared::errors::{AppError, AppResult},
    storage::ObjectReader,
};

/// `trigger` da linha de uma cópia importada.
pub const TRIGGER_IMPORTED: &str = "imported";

/// Quantas linhas do começo do arquivo podem trazer o cabeçalho.
const HEADER_LINES: usize = 8;

const ENGINE_PREFIX: &str = "-- NetMonitor — dump nativo de ";
const SERVER_PREFIX: &str = "-- Servidor: ";
const DATABASE_PREFIX: &str = "-- Banco: ";
const GENERATED_PREFIX: &str = "-- Gerado em: ";
/// Seção a partir da qual só há dados: `CREATE TABLE` depois dela não conta.
const DATA_SECTION: &str = "-- Dados";

/// O que o cabeçalho de um dump do NetMonitor conta sobre ele.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DumpHeader {
    pub engine: DatabaseEngine,
    pub server_version: Option<String>,
    pub database: String,
    pub generated_at: Option<DateTime<Utc>>,
}

/// Lê o cabeçalho escrito por [`super::dump::DumpWriter::header`].
///
/// `None` quando as primeiras linhas não são de um dump do NetMonitor.
#[must_use]
pub fn parse_header<S: AsRef<str>>(lines: &[S]) -> Option<DumpHeader> {
    let mut engine = None;
    let mut server_version = None;
    let mut database = None;
    let mut generated_at = None;
    for line in lines.iter().map(AsRef::as_ref) {
        let line = line.trim_end_matches('\r');
        if let Some(label) = line.strip_prefix(ENGINE_PREFIX) {
            engine = DatabaseEngine::ALL
                .into_iter()
                .find(|engine| engine.label() == label.trim());
        } else if let Some(value) = line.strip_prefix(SERVER_PREFIX) {
            server_version = Some(value.trim().to_string()).filter(|v| !v.is_empty());
        } else if let Some(value) = line.strip_prefix(DATABASE_PREFIX) {
            database = Some(value.trim().to_string()).filter(|v| !v.is_empty());
        } else if let Some(value) = line.strip_prefix(GENERATED_PREFIX) {
            generated_at = DateTime::parse_from_rfc3339(value.trim())
                .ok()
                .map(|at| at.with_timezone(&Utc));
        }
    }
    Some(DumpHeader {
        engine: engine?,
        server_version,
        database: database?,
        generated_at,
    })
}

/// `CREATE TABLE` (ou `CREATE UNLOGGED TABLE`) no começo da linha.
fn is_create_table(line: &str) -> bool {
    line.starts_with("CREATE TABLE ") || line.starts_with("CREATE UNLOGGED TABLE ")
}

/// O arquivo lido de ponta a ponta.
#[derive(Debug, Clone)]
pub struct Inspected {
    pub header: DumpHeader,
    pub tables: u32,
    /// SHA-256 do SQL descompactado — a mesma soma do backup.
    pub checksum: String,
}

/// Lê o `.sql.gz` inteiro: confere o gzip e o texto, lê o cabeçalho, conta as
/// tabelas e calcula a soma.
///
/// # Errors
///
/// Arquivo que não é gzip, não é texto ou não é um dump do NetMonitor.
pub async fn inspect(reader: ObjectReader) -> AppResult<Inspected> {
    let unreadable = |error: DatabaseError| {
        AppError::validation(format!(
            "O arquivo não é uma cópia .sql.gz legível — {error}"
        ))
    };
    let mut lines = LineReader::gzip(reader, None);
    let mut head: Vec<String> = Vec::with_capacity(HEADER_LINES);
    let mut tables = 0_u32;
    let mut in_data = false;
    while let Some(line) = lines.next_line_ref().await.map_err(unreadable)? {
        if head.len() < HEADER_LINES {
            head.push(line.to_string());
        }
        if in_data {
            continue;
        }
        if line == DATA_SECTION {
            in_data = true;
        } else if is_create_table(line) {
            tables = tables.saturating_add(1);
        }
    }
    let header = parse_header(&head).ok_or_else(|| {
        AppError::validation(
            "Este arquivo não é uma cópia de banco gerada pelo NetMonitor — \
             importe o .sql.gz baixado do histórico de cópias",
        )
    })?;
    Ok(Inspected {
        header,
        tables,
        checksum: lines.checksum(),
    })
}

/// A cópia de um SGBD só entra numa conexão do mesmo protocolo — é onde ela
/// vai poder ser restaurada.
///
/// # Errors
///
/// Protocolos diferentes, com os dois nomes.
pub fn ensure_compatible(
    file: DatabaseEngine,
    connection: DatabaseEngine,
    connection_name: &str,
) -> AppResult<()> {
    if file.family() == connection.family() {
        return Ok(());
    }
    Err(AppError::validation(format!(
        "Esta cópia é de {} e a conexão \"{connection_name}\" é {} — importe-a numa conexão de {}",
        file.label(),
        connection.label(),
        file.label()
    )))
}

/// Chave da cópia importada: a mesma pasta das cópias do banco, com o sufixo
/// que a distingue de um backup feito no mesmo segundo e um marcador próprio
/// (`unique`) para duas importações no mesmo segundo não se sobrescreverem.
fn imported_key(
    connection: &netmonitor_core::models::database_connections::Model,
    database: &str,
    at: DateTime<Utc>,
    unique: &str,
) -> String {
    let key = object_key(connection, database, at);
    let stem = key.strip_suffix(".sql.gz").unwrap_or(&key);
    format!("{stem}-importado-{unique}.sql.gz")
}

/// O que a importação gravou, e a conexão onde entrou.
pub struct Imported {
    pub row: database_backups::Model,
    pub header: DumpHeader,
    pub connection: netmonitor_core::models::database_connections::Model,
}

/// Importa o arquivo enviado para o histórico da conexão.
///
/// # Errors
///
/// Conexão inexistente ou sem armazenamento, arquivo vazio, ilegível, de
/// outro SGBD ou que não é do NetMonitor; falha ao gravar no armazenamento.
pub async fn import_copy(
    db: &DatabaseConnection,
    connection_id: i64,
    body: impl AsyncRead + Send + Unpin,
    now: DateTime<Utc>,
) -> AppResult<Imported> {
    let connection = service::load(db, connection_id).await?;
    let destination = destination_of(db, &connection).await?;

    let temp = TempFile(std::env::temp_dir().join(format!(
        "netmonitor-import-{connection_id}-{}.sql.gz",
        uuid::Uuid::new_v4()
    )));
    let size = receive(body, &temp).await?;
    if size == 0 {
        return Err(AppError::validation("O arquivo enviado está vazio"));
    }

    let inspected = inspect(open_local(&temp.0).await?).await?;
    ensure_compatible(
        inspected.header.engine,
        connection.engine,
        &connection.row.name,
    )?;
    let database = validate_database_name(inspected.header.database.trim())
        .map_err(AppError::from)?
        .to_string();

    let unique = uuid::Uuid::new_v4().simple().to_string();
    let key = imported_key(&connection.row, &database, now, &unique[..8]);
    let explorer = destination.explorer()?;
    explorer
        .put_file(&key, &temp.0)
        .await
        .map_err(AppError::from)?;

    let row = database_backups::ActiveModel {
        connection_id: Set(connection.row.id),
        database_name: Set(database),
        storage_destination_id: Set(Some(destination.row.id)),
        object_key: Set(Some(key.clone())),
        size_bytes: Set(i64::try_from(size).ok()),
        checksum: Set(Some(inspected.checksum)),
        tables: Set(i32::try_from(inspected.tables).unwrap_or(i32::MAX)),
        rows: Set(0),
        duration_ms: Set(0),
        status: Set(STATUS_SUCCESS.to_string()),
        warnings: Set(serde_json::json!([])),
        trigger: Set(TRIGGER_IMPORTED.to_string()),
        started_at: Set(now.into()),
        finished_at: Set(Some(now.into())),
        ..Default::default()
    }
    .insert(db)
    .await;
    let row = match row {
        Ok(row) => row,
        Err(error) => {
            // Sem a linha no histórico o arquivo ficaria órfão no armazenamento.
            if let Err(cleanup) = explorer.delete_object(&key, false).await {
                tracing::warn!(%cleanup, key, "cópia importada ficou no armazenamento sem histórico");
            }
            return Err(error.into());
        }
    };
    Ok(Imported {
        row,
        header: inspected.header,
        connection: connection.row,
    })
}

/// Grava o corpo no temporário privado; devolve quantos bytes chegaram.
async fn receive(mut body: impl AsyncRead + Send + Unpin, temp: &TempFile) -> AppResult<u64> {
    let io = |error: std::io::Error| AppError::from(DatabaseError::io(error));
    let mut file = create_private(&temp.0).await.map_err(io)?;
    let size = tokio::io::copy(&mut body, &mut file).await.map_err(io)?;
    file.flush().await.map_err(io)?;
    Ok(size)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::databases::dump::DumpWriter;
    use chrono::TimeZone;

    const HEADER: [&str; 5] = [
        "-- NetMonitor — dump nativo de PostgreSQL",
        "-- Servidor: PostgreSQL 16.2",
        "-- Banco: vendas",
        "-- Gerado em: 2026-10-07T03:00:09+00:00",
        "-- Sem dono nem permissões: os objetos ficam com quem restaurar.",
    ];

    #[test]
    fn le_o_cabecalho_do_dump_do_netmonitor() {
        let header = parse_header(&HEADER).expect("cabeçalho");
        assert_eq!(header.engine, DatabaseEngine::Postgres);
        assert_eq!(header.server_version.as_deref(), Some("PostgreSQL 16.2"));
        assert_eq!(header.database, "vendas");
        assert_eq!(
            header.generated_at,
            Some(Utc.with_ymd_and_hms(2026, 10, 7, 3, 0, 9).unwrap())
        );
    }

    #[test]
    fn arquivo_sem_o_cabecalho_nao_e_do_netmonitor() {
        assert!(parse_header(&["-- PostgreSQL database dump", "SET x = 1;"]).is_none());
        assert!(parse_header(&HEADER[1..]).is_none(), "sem o SGBD");
        assert!(
            parse_header(&["-- NetMonitor — dump nativo de Oracle", "-- Banco: x"]).is_none(),
            "SGBD desconhecido"
        );
    }

    #[test]
    fn copia_de_outro_protocolo_e_recusada_com_os_dois_nomes() {
        assert!(ensure_compatible(DatabaseEngine::Mariadb, DatabaseEngine::Mysql, "ERP").is_ok());
        let error =
            ensure_compatible(DatabaseEngine::Postgres, DatabaseEngine::Mysql, "ERP").unwrap_err();
        let text = error.to_string();
        assert!(
            text.contains("PostgreSQL") && text.contains("MySQL"),
            "{text}"
        );
        assert!(text.contains("\"ERP\""), "{text}");
    }

    #[test]
    fn a_chave_da_importada_nao_colide_com_a_do_backup() {
        let now = Utc::now().into();
        let connection = netmonitor_core::models::database_connections::Model {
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
        let at = Utc.with_ymd_and_hms(2026, 12, 4, 10, 0, 0).unwrap();
        assert_eq!(
            imported_key(&connection, "vendas", at, "a1b2c3d4"),
            "database-backups/erp-7/vendas/vendas-20261204-100000-importado-a1b2c3d4.sql.gz"
        );
    }

    /// O arquivo que o backup grava volta pela inspeção com a mesma soma.
    #[tokio::test]
    async fn o_dump_gravado_pelo_backup_volta_com_a_mesma_soma_e_as_tabelas() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("copia.sql.gz");
        let mut writer = DumpWriter::create(&path).await.unwrap();
        writer
            .header(DatabaseEngine::Mysql, "8.0.36", "loja")
            .await
            .unwrap();
        writer.section("Tabelas").await.unwrap();
        writer
            .statement("CREATE TABLE `clientes` (id int)")
            .await
            .unwrap();
        writer
            .statement("CREATE TABLE `pedidos` (id int)")
            .await
            .unwrap();
        writer.section("Dados").await.unwrap();
        writer.line("CREATE TABLE não conta: é dado").await.unwrap();
        let file = writer.finish().await.unwrap();

        let inspected = inspect(open_local(&path).await.unwrap()).await.unwrap();
        assert_eq!(inspected.header.engine, DatabaseEngine::Mysql);
        assert_eq!(inspected.header.database, "loja");
        assert_eq!(inspected.tables, 2);
        assert_eq!(inspected.checksum, file.checksum);
    }

    #[tokio::test]
    async fn arquivo_que_nao_e_gzip_e_recusado_com_explicacao() {
        let reader: ObjectReader = Box::pin(std::io::Cursor::new(b"SELECT 1;".to_vec()));
        let error = inspect(reader).await.unwrap_err();
        assert!(error.to_string().contains(".sql.gz"), "{error}");
    }
}
