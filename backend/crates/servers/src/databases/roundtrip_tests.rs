//! Ida e volta contra servidores de verdade com um esquema **difícil**: o que
//! um dump incompleto perderia em silêncio, ou o que impediria a restauração.
//!
//! Complementa `tests/requests/database_roundtrip.rs` (o esquema comum, direto
//! e pela ponte) e usa as mesmas variáveis (`host:porta:usuário:senha`, só
//! alvo local); sem elas o teste passa sem fazer nada:
//!
//! ```text
//! NETMONITOR_TEST_POSTGRES=127.0.0.1:55432:postgres:senha
//! NETMONITOR_TEST_MYSQL=127.0.0.1:53307:root:senha
//! NETMONITOR_TEST_MARIADB=127.0.0.1:53306:root:senha
//! ```

use std::path::Path;

use sqlx::{AssertSqlSafe, Connection, MySqlConnection, PgConnection, Row};

use super::{
    dump::{DumpFile, DumpStats, DumpWriter},
    jobs::{DatabaseJobKind, Job},
    restore::{LineReader, RestoreStats},
    sql::quote_ident,
    DatabaseEngine, DatabaseError, DatabaseTarget, EngineFamily, NoProgress, RestoreMode, SslMode,
};
use netmonitor_core::shared::cancellation::CancelWindow;

fn target_from_env(variable: &str, engine: DatabaseEngine) -> Option<DatabaseTarget> {
    let raw = std::env::var(variable).ok()?;
    let mut parts = raw.splitn(4, ':');
    let host = parts.next()?.to_string();
    assert!(
        host == "127.0.0.1" || host == "localhost",
        "{variable}: só alvo local"
    );
    Some(DatabaseTarget {
        engine,
        host,
        port: parts.next()?.parse().ok()?,
        username: parts.next()?.to_string(),
        password: parts.next()?.to_string(),
        ssl_mode: SslMode::Disable,
        database: None,
        via: None,
    })
}

fn unique(prefix: &str) -> String {
    format!(
        "{prefix}_{}",
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    )
}

async fn dump(
    target: &DatabaseTarget,
    source: &str,
    path: &Path,
) -> Result<(DumpStats, DumpFile), DatabaseError> {
    let mut writer = DumpWriter::create(path).await?;
    let stats = target
        .engine
        .driver()
        .dump(target, source, &mut writer, &NoProgress)
        .await?;
    Ok((stats, writer.finish().await?))
}

async fn restore(
    target: &DatabaseTarget,
    file: &DumpFile,
    destination: &str,
    mode: RestoreMode,
) -> Result<RestoreStats, DatabaseError> {
    let reader = tokio::fs::File::open(&file.path).await.unwrap();
    let mut lines = LineReader::gzip(Box::pin(reader), Some(file.checksum.clone()));
    target
        .engine
        .driver()
        .restore(target, destination, mode, &mut lines, &NoProgress)
        .await
}

// --- PostgreSQL --------------------------------------------------------------

async fn pg_as(target: &DatabaseTarget, user: &str, database: &str) -> PgConnection {
    PgConnection::connect(&format!(
        "postgres://{user}:{}@{}:{}/{database}",
        target.password, target.host, target.port
    ))
    .await
    .unwrap()
}

async fn pg(target: &DatabaseTarget, database: &str) -> PgConnection {
    pg_as(target, &target.username, database).await
}

async fn pg_run(conn: &mut PgConnection, sql: &str) {
    sqlx::raw_sql(AssertSqlSafe(sql.to_string()))
        .execute(conn)
        .await
        .unwrap_or_else(|error| panic!("{error}\n{sql}"));
}

const PG_FIXTURE: &str = r#"
CREATE SCHEMA app;
CREATE COLLATION app.sem_caixa (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
CREATE TYPE app.endereco AS (rua text, numero int);
CREATE TYPE app.situacao AS ENUM ('ativo', 'd''água');
CREATE DOMAIN app.positivo AS int DEFAULT 1 CHECK (VALUE > 0);
CREATE TYPE app.faixa AS RANGE (subtype = float8, subtype_diff = float8mi);
CREATE TEXT SEARCH CONFIGURATION app.pt (COPY = pg_catalog.portuguese);
CREATE FUNCTION app.dobra(x int) RETURNS int IMMUTABLE LANGUAGE sql AS 'SELECT x * 2';
CREATE TABLE base (
  id int GENERATED ALWAYS AS IDENTITY (START WITH -10 INCREMENT BY -10) PRIMARY KEY,
  nome text COLLATE sem_caixa,
  casa endereco,
  faixa faixa,
  situacao situacao DEFAULT 'd''água',
  qtd positivo,
  fixo int GENERATED ALWAYS AS (dobra(qtd)) STORED,
  binario bytea,
  quando timestamptz,
  numero double precision,
  busca tsvector GENERATED ALWAYS AS (to_tsvector('app.pt', coalesce(nome, ''))) STORED,
  CONSTRAINT nome_curto CHECK (length(nome) < 100)
) WITH (fillfactor = 70);
COMMENT ON TABLE base IS 'tabela d''água';
COMMENT ON COLUMN base.nome IS 'o nome';
INSERT INTO base (nome, casa, faixa, qtd, binario, quando, numero) VALUES
  ('Ação', ROW('Rua "A", 1', 5), '[1.5,2.5)', 2, '\x00ff5c0a', 'infinity', 'NaN'),
  (E'\\.', NULL, 'empty', 1, '', '0044-03-15 12:00:00+00 BC', '-Infinity'),
  (E'a\r\nb\\N\t', NULL, NULL, 3, NULL, NULL, 0.1);
CREATE INDEX base_busca ON base USING gin (busca);
CREATE STATISTICS base_stat (ndistinct) ON situacao, qtd FROM base;

CREATE TABLE filha (extra text) INHERITS (base);
INSERT INTO filha (nome, extra) OVERRIDING SYSTEM VALUE SELECT 'filha', 'x' WHERE false;
ALTER TABLE filha ALTER COLUMN id SET DEFAULT 7;
INSERT INTO filha (nome, qtd, extra) VALUES ('da filha', 4, 'x');

CREATE TABLE eventos (id int NOT NULL, dia date NOT NULL, texto text) PARTITION BY RANGE (dia);
CREATE TABLE eventos_2026_a (id int NOT NULL, dia date NOT NULL, texto text DEFAULT 'da partição');
CREATE TABLE eventos_2026 PARTITION OF eventos FOR VALUES FROM ('2026-01-01') TO ('2027-01-01') PARTITION BY RANGE (dia);
ALTER TABLE eventos_2026 ATTACH PARTITION eventos_2026_a FOR VALUES FROM ('2026-01-01') TO ('2026-07-01');
CREATE INDEX eventos_texto ON eventos (texto);
CREATE UNIQUE INDEX eventos_unico ON eventos (id, dia);
INSERT INTO eventos VALUES (1, '2026-02-01', 'x');

CREATE VIEW ativos AS SELECT id, nome FROM base WHERE qtd > 1 WITH LOCAL CHECK OPTION;
CREATE VIEW segura WITH (security_invoker = true) AS SELECT id FROM ativos;
CREATE FUNCTION lista_ativos() RETURNS SETOF ativos LANGUAGE sql STABLE AS 'SELECT * FROM app.ativos';
CREATE FUNCTION varias(b base[]) RETURNS int LANGUAGE sql AS 'SELECT cardinality(b)';
CREATE FUNCTION atomica(x int) RETURNS bigint LANGUAGE SQL
  BEGIN ATOMIC
    SELECT 1;
    SELECT CASE WHEN x > 0 THEN count(*) ELSE 0 END FROM base;
  END;
CREATE FUNCTION fuso() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END; $$;
CREATE TRIGGER desligado BEFORE INSERT ON base FOR EACH ROW EXECUTE FUNCTION fuso();
ALTER TABLE base DISABLE TRIGGER desligado;
CREATE RULE sem_apagar AS ON DELETE TO eventos DO INSTEAD NOTHING;
CREATE AGGREGATE soma_dobro(int) (SFUNC = int4pl, STYPE = int, INITCOND = '0');
CREATE VIEW agregada AS SELECT soma_dobro(qtd) AS total FROM base;

CREATE TABLE secreta (id int PRIMARY KEY, dono text);
INSERT INTO secreta VALUES (1, 'a'), (2, 'b');
ALTER TABLE secreta ENABLE ROW LEVEL SECURITY;
CREATE POLICY so_meu ON secreta FOR SELECT USING (dono = current_user);
CREATE TABLE duplicada (v int);
INSERT INTO duplicada VALUES (1), (1);
"#;

/// O que a cópia precisa ter igual à origem.
const PG_PROBES: [&str; 17] = [
    "SELECT string_agg(b::text, '|' ORDER BY id) FROM ONLY app.base b",
    "SELECT string_agg(f::text, '|' ORDER BY id) FROM app.filha f",
    "SELECT count(*)::text FROM app.base",
    "SELECT string_agg(i.indexrelid::regclass || ':' || i.indisvalid || ':' || pg_get_indexdef(i.indexrelid), E'\\n' ORDER BY i.indexrelid::regclass::text) FROM pg_index i WHERE i.indrelid::regclass::text LIKE 'app.%' AND i.indisvalid",
    "SELECT string_agg(CASE WHEN contype = 'n' THEN '' ELSE conname END || pg_get_constraintdef(oid), E'\\n' ORDER BY conrelid::regclass::text, contype, CASE WHEN contype = 'n' THEN pg_get_constraintdef(oid) ELSE conname END) FROM pg_constraint WHERE connamespace = 'app'::regnamespace",
    "SELECT string_agg(relname || coalesce(reloptions::text, '') || relrowsecurity || relpersistence, E'\\n' ORDER BY relname) FROM pg_class WHERE relnamespace = 'app'::regnamespace AND relkind IN ('r','p','v')",
    "SELECT string_agg(p::text, '|') FROM pg_policies p WHERE schemaname = 'app'",
    "SELECT string_agg(tgname || tgenabled, '|') FROM pg_trigger WHERE NOT tgisinternal",
    "SELECT string_agg(rulename || definition, '|') FROM pg_rules WHERE schemaname = 'app'",
    "SELECT string_agg(attrelid::regclass || '.' || attname || ':' || atttypid::regtype || attnotnull || attidentity || attgenerated || coalesce(pg_get_expr(adbin, adrelid), ''), E'\\n' ORDER BY attrelid::regclass::text, attname) FROM pg_attribute LEFT JOIN pg_attrdef ON adrelid = attrelid AND adnum = attnum JOIN pg_class c ON c.oid = attrelid WHERE relnamespace = 'app'::regnamespace AND relkind IN ('r','p') AND attnum > 0",
    "SELECT string_agg(s::text, '|' ORDER BY sequencename) FROM (SELECT sequencename, start_value, min_value, max_value, increment_by, last_value FROM pg_sequences) s",
    "SELECT string_agg(pg_get_statisticsobjdef(oid), '|') FROM pg_statistic_ext",
    "SELECT string_agg(description, '|' ORDER BY description) FROM pg_description WHERE objoid IN (SELECT oid FROM pg_class WHERE relnamespace = 'app'::regnamespace)",
    "SELECT app.atomica(1)::text || (SELECT count(*) FROM app.lista_ativos())::text",
    "SELECT total::text FROM app.agregada",
    "SELECT string_agg(dono, '|') FROM app.secreta",
    "SELECT app.varias(ARRAY[]::app.base[])::text || '1'::app.positivo::text",
];

async fn pg_state(conn: &mut PgConnection) -> Vec<String> {
    let mut out = Vec::new();
    pg_run(conn, "SET search_path = pg_catalog").await;
    for probe in PG_PROBES {
        let value: Result<Option<String>, _> = sqlx::query_scalar(AssertSqlSafe(probe.to_string()))
            .fetch_one(&mut *conn)
            .await;
        out.push(format!("{probe}\n  = {value:?}"));
    }
    out
}

#[tokio::test]
async fn postgres_esquema_dificil_volta_igual() {
    let Some(target) = target_from_env("NETMONITOR_TEST_POSTGRES", DatabaseEngine::Postgres) else {
        return;
    };
    let (source, copy) = (unique("nm_src"), unique("nm_dst"));
    let mut admin = pg(&target, "postgres").await;
    pg_run(&mut admin, &format!("CREATE DATABASE {source}")).await;
    // O `search_path` do projeto não é o padrão: nome sem esquema no dump não
    // existiria no banco restaurado.
    pg_run(
        &mut admin,
        &format!("ALTER DATABASE {source} SET search_path = app, public"),
    )
    .await;
    let mut conn = pg(&target, &source).await;
    pg_run(&mut conn, PG_FIXTURE).await;
    let version: i32 = sqlx::query_scalar("SELECT current_setting('server_version_num')::int")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    if version >= 180_000 {
        pg_run(
            &mut conn,
            "ALTER TABLE duplicada ADD COLUMN virtual int GENERATED ALWAYS AS (v + 1) VIRTUAL; \
             ALTER TABLE duplicada ADD COLUMN n int; \
             ALTER TABLE duplicada ADD CONSTRAINT depois NOT NULL n NOT VALID",
        )
        .await;
    }
    // Um índice que não terminou de nascer (CONCURRENTLY com repetidos) não
    // vai: criá-lo de novo falharia e derrubaria a restauração inteira.
    let failed = sqlx::raw_sql("CREATE UNIQUE INDEX CONCURRENTLY quebrado ON duplicada (v)")
        .execute(&mut conn)
        .await;
    assert!(failed.is_err());
    let expected = pg_state(&mut conn).await;

    let dir = tempfile::tempdir().unwrap();
    let (stats, file) = dump(&target, &source, &dir.path().join("d.gz"))
        .await
        .unwrap();
    restore(&target, &file, &copy, RestoreMode::NewDatabase)
        .await
        .unwrap_or_else(|error| panic!("restauração: {error}\navisos: {:?}", stats.warnings));
    let mut restored = pg(&target, &copy).await;
    let actual = pg_state(&mut restored).await;
    for (expected, actual) in expected.iter().zip(&actual) {
        assert_eq!(expected, actual);
    }
    restore(&target, &file, &copy, RestoreMode::Replace)
        .await
        .unwrap();
    assert_eq!(pg_state(&mut restored).await, expected);

    if std::env::var("NETMONITOR_TEST_KEEP").is_err() {
        for database in [&source, &copy] {
            pg_run(
                &mut admin,
                &format!("DROP DATABASE {database} WITH (FORCE)"),
            )
            .await;
        }
    }
}

/// Usuário sujeito à segurança de linha: o servidor devolveria só parte das
/// linhas, e a cópia sairia "com sucesso" incompleta. Tem de falhar.
#[tokio::test]
async fn postgres_seguranca_de_linha_nao_gera_copia_parcial() {
    let Some(target) = target_from_env("NETMONITOR_TEST_POSTGRES", DatabaseEngine::Postgres) else {
        return;
    };
    let source = unique("nm_rls");
    let role = unique("nm_leitor");
    let mut admin = pg(&target, "postgres").await;
    pg_run(&mut admin, &format!("CREATE DATABASE {source}")).await;
    let mut conn = pg(&target, &source).await;
    pg_run(
        &mut conn,
        &format!(
            "CREATE ROLE {role} LOGIN PASSWORD '{}'; CREATE TABLE t (id int, dono text); \
             INSERT INTO t VALUES (1, '{role}'), (2, 'outro'); GRANT SELECT ON t TO {role}; \
             ALTER TABLE t ENABLE ROW LEVEL SECURITY; \
             CREATE POLICY p ON t USING (dono = current_user)",
            target.password
        ),
    )
    .await;
    let limited = DatabaseTarget {
        username: role.clone(),
        ..target.clone()
    };
    let dir = tempfile::tempdir().unwrap();
    let result = dump(&limited, &source, &dir.path().join("d.gz")).await;
    let _ = conn.close().await;
    pg_run(&mut admin, &format!("DROP DATABASE {source} WITH (FORCE)")).await;
    pg_run(&mut admin, &format!("DROP ROLE {role}")).await;
    let error = result.map(|(stats, _)| stats.rows).unwrap_err().to_string();
    assert!(error.contains("BYPASSRLS"), "{error}");
}

/// Nome que o SGBD aceita e que a cópia precisa poder devolver ao lugar.
const ODD_NAME: &str = "1 Produção.2026 \"x`y;";

#[tokio::test]
async fn postgres_banco_de_nome_incomum_volta_ao_lugar() {
    let Some(target) = target_from_env("NETMONITOR_TEST_POSTGRES", DatabaseEngine::Postgres) else {
        return;
    };
    let name = format!("{ODD_NAME}{}", unique(""));
    let quoted = quote_ident(EngineFamily::Postgres, &name);
    let mut admin = pg(&target, "postgres").await;
    pg_run(&mut admin, &format!("CREATE DATABASE {quoted}")).await;
    let options = sqlx::postgres::PgConnectOptions::new()
        .host(&target.host)
        .port(target.port)
        .username(&target.username)
        .password(&target.password)
        .database(&name);
    let mut conn = PgConnection::connect_with(&options).await.unwrap();
    pg_run(&mut conn, "CREATE TABLE t AS SELECT 7 AS v").await;
    let dir = tempfile::tempdir().unwrap();
    let (_, file) = dump(&target, &name, &dir.path().join("d.gz"))
        .await
        .unwrap();
    pg_run(&mut conn, "UPDATE t SET v = 0").await;
    restore(&target, &file, &name, RestoreMode::Replace)
        .await
        .unwrap();
    let value: i32 = sqlx::query_scalar("SELECT v FROM t")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    pg_run(&mut admin, &format!("DROP DATABASE {quoted} WITH (FORCE)")).await;
    assert_eq!(value, 7);
}

/// Substituir apaga os esquemas e, com eles, os `GRANT`: a aplicação que
/// conecta com outro papel ficava sem acesso depois da restauração.
#[tokio::test]
async fn postgres_substituir_mantem_dono_e_permissoes() {
    let Some(target) = target_from_env("NETMONITOR_TEST_POSTGRES", DatabaseEngine::Postgres) else {
        return;
    };
    let source = unique("nm_acl");
    let (owner, app) = (unique("nm_dono"), unique("nm_app"));
    let mut admin = pg(&target, "postgres").await;
    pg_run(
        &mut admin,
        &format!(
            "CREATE ROLE {owner} LOGIN PASSWORD '{0}'; CREATE ROLE {app} LOGIN PASSWORD '{0}'",
            target.password
        ),
    )
    .await;
    pg_run(
        &mut admin,
        &format!("CREATE DATABASE {source} OWNER {owner}"),
    )
    .await;
    let mut conn = pg_as(&target, &owner, &source).await;
    pg_run(
        &mut conn,
        &format!(
            "CREATE TYPE cor AS ENUM ('a'); CREATE TABLE t (id serial PRIMARY KEY, cor cor, segredo text); \
             INSERT INTO t (cor) VALUES ('a'); \
             CREATE FUNCTION f() RETURNS int LANGUAGE sql AS 'SELECT 1'; \
             REVOKE ALL ON FUNCTION f() FROM PUBLIC; \
             GRANT SELECT (id, cor), UPDATE (cor) ON t TO {app}; GRANT INSERT ON t TO {app}; \
             GRANT USAGE ON SEQUENCE t_id_seq TO {app}; \
             ALTER DEFAULT PRIVILEGES IN SCHEMA public GRANT SELECT ON TABLES TO {app}"
        ),
    )
    .await;
    let access = "SELECT string_agg(x, E'\\n' ORDER BY x) FROM ( \
        SELECT relname || relowner::regrole || coalesce((SELECT string_agg(a::text, ',' ORDER BY a::text) FROM unnest(relacl) a), '') AS x \
          FROM pg_class WHERE relnamespace = 'public'::regnamespace AND relkind IN ('r', 'S') \
        UNION ALL SELECT attname || attacl::text FROM pg_attribute WHERE attrelid = 't'::regclass AND attacl IS NOT NULL \
        UNION ALL SELECT proname || proowner::regrole || (SELECT count(*) FROM aclexplode(proacl) WHERE grantee = 0) FROM pg_proc WHERE proname = 'f' \
        UNION ALL SELECT typname || typowner::regrole FROM pg_type WHERE typname = 'cor' \
        UNION ALL SELECT 'padrao' || defaclacl::text FROM pg_default_acl \
        UNION ALL SELECT 'public ' || nspowner::regrole || has_schema_privilege('public', oid, 'USAGE') FROM pg_namespace WHERE nspname = 'public') s";
    let before: Option<String> = sqlx::query_scalar(access)
        .fetch_one(&mut conn)
        .await
        .unwrap();

    let dir = tempfile::tempdir().unwrap();
    let (_, file) = dump(&target, &source, &dir.path().join("d.gz"))
        .await
        .unwrap();
    let mut results = Vec::new();
    // Pelo superusuário e pelo próprio dono do banco, que não é superusuário.
    for username in [&target.username, &owner] {
        let by = DatabaseTarget {
            username: username.clone(),
            ..target.clone()
        };
        let stats = restore(&by, &file, &source, RestoreMode::Replace).await;
        let after: Option<String> = sqlx::query_scalar(access)
            .fetch_one(&mut conn)
            .await
            .unwrap();
        results.push((stats.map(|stats| stats.warnings), after));
    }
    let mut client = pg_as(&target, &app, &source).await;
    let read = sqlx::raw_sql("SELECT id, cor FROM t; INSERT INTO t (cor) VALUES ('a')")
        .execute(&mut client)
        .await;

    pg_run(&mut admin, &format!("DROP DATABASE {source} WITH (FORCE)")).await;
    pg_run(&mut admin, &format!("DROP ROLE {owner}, {app}")).await;
    for (warnings, after) in results {
        assert_eq!(warnings.unwrap(), Vec::<String>::new());
        assert_eq!(after, before);
    }
    read.unwrap();
}

// --- MySQL / MariaDB ---------------------------------------------------------

async fn my(target: &DatabaseTarget, database: Option<&str>) -> MySqlConnection {
    MySqlConnection::connect(&format!(
        "mysql://{}:{}@{}:{}/{}",
        target.username,
        target.password,
        target.host,
        target.port,
        database.unwrap_or_default()
    ))
    .await
    .unwrap()
}

async fn my_run(conn: &mut MySqlConnection, sql: &str) {
    sqlx::raw_sql(AssertSqlSafe(sql.to_string()))
        .execute(conn)
        .await
        .unwrap_or_else(|error| panic!("{error}\n{sql}"));
}

async fn my_text(conn: &mut MySqlConnection, sql: &str) -> String {
    let rows = sqlx::raw_sql(AssertSqlSafe(sql.to_string()))
        .fetch_all(conn)
        .await;
    match rows {
        Err(error) => format!("erro: {error}"),
        Ok(rows) => rows
            .iter()
            .map(|row| {
                (0..row.len())
                    .map(|i| match row.try_get_unchecked::<Option<Vec<u8>>, _>(i) {
                        Ok(Some(bytes)) => String::from_utf8_lossy(&bytes).into_owned(),
                        other => format!("{other:?}"),
                    })
                    .collect::<Vec<_>>()
                    .join(",")
            })
            .collect::<Vec<_>>()
            .join("\n"),
    }
}

const MY_FIXTURE: [&str; 13] = [
    "SET SESSION sql_mode = ''",
    "CREATE TABLE misto (
       id int NOT NULL AUTO_INCREMENT PRIMARY KEY,
       latino varchar(50) CHARACTER SET latin1,
       grego varchar(50) CHARACTER SET greek,
       geral varchar(50) CHARACTER SET utf8mb4 COLLATE utf8mb4_general_ci,
       unico varchar(50) CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci,
       bits bit(12), f float, d double, dec_ decimal(30,10), a year, h time(6),
       dt datetime(6), ts timestamp(6) NULL, conj set('a','b c'), j json,
       bin_ binary(4), b varbinary(20), g point,
       gerada int GENERATED ALWAYS AS (a * 2) STORED
     )",
    "INSERT INTO misto (id, latino, grego, geral, unico, bits, f, d, dec_, a, h, dt, ts, conj, j, bin_, b, g) VALUES
       (0, 'ação', 'αβγ', 'x\\'\\\\\\n\\r\\0\\Z\"', '🚀', b'101010101010', 16777217, 0.1, '12345678901234567890.0123456789', 2026, '-838:59:58.000001', '2026-01-01 00:00:00.123456', '2026-01-01 00:00:00.123456', 'a,b c', '{\"a\": \"b\\\\\"c\"}', 0x00010203, '', ST_GeomFromText('POINT(1 2)'))",
    "INSERT INTO misto (id, f, d, dt) VALUES (5, 1.234567, 1.7976931348623157e308, '0000-00-00')",
    "CREATE TABLE grande (id int PRIMARY KEY, foto longblob, texto longtext)",
    "INSERT INTO grande VALUES (1, REPEAT(0x00FF, 5000000), 'fim'), (2, REPEAT(0x41, 300000), REPEAT('ç', 300000))",
    "CREATE TABLE sumida (id int)",
    "CREATE VIEW quebrada AS SELECT id FROM sumida",
    "DROP TABLE sumida",
    "SET SESSION sql_mode = 'PIPES_AS_CONCAT,STRICT_TRANS_TABLES'",
    "CREATE FUNCTION junta(a varchar(10), b varchar(10)) RETURNS varchar(20) DETERMINISTIC RETURN a || b",
    "CREATE TRIGGER misto_ins BEFORE INSERT ON misto FOR EACH ROW SET NEW.geral = NEW.geral || '!' -- fim",
    "SET SESSION sql_mode = DEFAULT",
];

const MY_PROBES: [&str; 5] = [
    "SELECT id, HEX(CONVERT(latino USING utf8mb4)), HEX(CONVERT(grego USING utf8mb4)), HEX(geral), HEX(unico), HEX(bits), f + 0E0, d, dec_, a, h, dt, ts, conj, j, HEX(bin_), HEX(b), ST_AsText(g), gerada FROM misto ORDER BY id",
    "SELECT id, LENGTH(foto), MD5(foto), LENGTH(texto), MD5(texto) FROM grande ORDER BY id",
    "SELECT junta('a', 'b')",
    "SELECT TRIGGER_NAME, SQL_MODE FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE()",
    "SELECT ROUTINE_NAME, SQL_MODE FROM information_schema.ROUTINES WHERE ROUTINE_SCHEMA = DATABASE()",
];

async fn my_state(conn: &mut MySqlConnection, extra: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    for probe in MY_PROBES.iter().chain(extra) {
        out.push(format!("{probe}\n  = {}", my_text(conn, probe).await));
    }
    out
}

async fn mysql_dificil(target: &DatabaseTarget) {
    let (source, copy) = (unique("nm_src"), unique("nm_dst"));
    let mut admin = my(target, None).await;
    my_run(
        &mut admin,
        &format!("CREATE DATABASE {source} CHARACTER SET latin1 COLLATE latin1_general_ci"),
    )
    .await;
    let mut conn = my(target, Some(&source)).await;
    for statement in MY_FIXTURE {
        my_run(&mut conn, statement).await;
    }
    let mut extra = Vec::new();
    if target.engine == DatabaseEngine::Mariadb {
        for statement in [
            "CREATE SEQUENCE pedido_seq START WITH 100 INCREMENT BY 5",
            "CREATE TABLE com_seq (id bigint DEFAULT (NEXT VALUE FOR pedido_seq), v int)",
            "INSERT INTO com_seq (v) VALUES (1), (2)",
        ] {
            my_run(&mut conn, statement).await;
        }
        extra.push("SELECT id, v FROM com_seq ORDER BY v");
        extra.push("SELECT increment, start_value FROM pedido_seq");
    }
    let expected = my_state(&mut conn, &extra).await;

    let dir = tempfile::tempdir().unwrap();
    let (stats, file) = dump(target, &source, &dir.path().join("d.gz"))
        .await
        .unwrap();
    assert!(
        stats.warnings.iter().any(|w| w.contains("quebrada")),
        "a view quebrada vira aviso: {:?}",
        stats.warnings
    );
    restore(target, &file, &copy, RestoreMode::NewDatabase)
        .await
        .unwrap_or_else(|error| panic!("restauração: {error}\navisos: {:?}", stats.warnings));
    let mut restored = my(target, Some(&copy)).await;
    for (expected, actual) in expected.iter().zip(&my_state(&mut restored, &extra).await) {
        assert_eq!(expected, actual);
    }
    if target.engine == DatabaseEngine::Mariadb {
        my_run(&mut restored, "INSERT INTO com_seq (v) VALUES (3)").await;
        let id = my_text(&mut restored, "SELECT MAX(id) FROM com_seq WHERE v = 3").await;
        assert!(id.parse::<i64>().unwrap() > 105, "{id}");
    }

    // Substituir mantém o charset que o banco já tinha.
    my_run(
        &mut restored,
        &format!("ALTER DATABASE {copy} CHARACTER SET latin1 COLLATE latin1_general_ci"),
    )
    .await;
    restore(target, &file, &copy, RestoreMode::Replace)
        .await
        .unwrap();
    let collation = my_text(
        &mut admin,
        &format!("SELECT DEFAULT_COLLATION_NAME FROM information_schema.SCHEMATA WHERE SCHEMA_NAME = '{copy}'"),
    )
    .await;
    assert_eq!(collation, "latin1_general_ci");
    if std::env::var("NETMONITOR_TEST_KEEP").is_err() {
        for database in [&source, &copy] {
            my_run(&mut admin, &format!("DROP DATABASE {database}")).await;
        }
    }
}

#[tokio::test]
async fn mysql_esquema_dificil_volta_igual() {
    if let Some(target) = target_from_env("NETMONITOR_TEST_MYSQL", DatabaseEngine::Mysql) {
        mysql_dificil(&target).await;
    }
}

#[tokio::test]
async fn mariadb_esquema_dificil_volta_igual() {
    if let Some(target) = target_from_env("NETMONITOR_TEST_MARIADB", DatabaseEngine::Mariadb) {
        mysql_dificil(&target).await;
    }
}

#[tokio::test]
async fn mysql_banco_de_nome_incomum_volta_ao_lugar() {
    for (variable, engine) in [
        ("NETMONITOR_TEST_MYSQL", DatabaseEngine::Mysql),
        ("NETMONITOR_TEST_MARIADB", DatabaseEngine::Mariadb),
    ] {
        let Some(target) = target_from_env(variable, engine) else {
            continue;
        };
        let name = format!("{ODD_NAME}{}", unique(""));
        let quoted = quote_ident(EngineFamily::Mysql, &name);
        let mut admin = my(&target, None).await;
        my_run(&mut admin, &format!("CREATE DATABASE {quoted}")).await;
        my_run(
            &mut admin,
            &format!("CREATE TABLE {quoted}.t AS SELECT 7 AS v"),
        )
        .await;
        let dir = tempfile::tempdir().unwrap();
        let (_, file) = dump(&target, &name, &dir.path().join("d.gz"))
            .await
            .unwrap();
        my_run(&mut admin, &format!("UPDATE {quoted}.t SET v = 0")).await;
        restore(&target, &file, &name, RestoreMode::Replace)
            .await
            .unwrap();
        let value = my_text(&mut admin, &format!("SELECT v FROM {quoted}.t")).await;
        my_run(&mut admin, &format!("DROP DATABASE {quoted}")).await;
        assert_eq!(value, "7");
    }
}

/// Restaura em `database` um script que demora um minuto no meio e cancela
/// logo depois de ele começar.
async fn cancel_midway(
    target: &DatabaseTarget,
    database: &str,
    mode: RestoreMode,
    slow: &str,
) -> (DatabaseError, Job) {
    let job = Job::start(None, DatabaseJobKind::Restore, 1, 1);
    // Como no dump: a restauração do PostgreSQL esvazia o `search_path` e, ao
    // substituir, apaga os esquemas que o próprio arquivo recria.
    let (prelude, schema) = match target.engine {
        DatabaseEngine::Postgres => ("CREATE SCHEMA IF NOT EXISTS public;\n", "public."),
        DatabaseEngine::Mysql | DatabaseEngine::Mariadb => ("", ""),
    };
    let sql = format!(
        "{prelude}CREATE TABLE {schema}novo (a int);\n{slow};\n\
         CREATE TABLE {schema}outro (a int);\n"
    );
    let mut input = LineReader::plain(Box::pin(std::io::Cursor::new(sql.into_bytes())), None);
    let asked = async {
        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
        let window = job.snapshot().cancel;
        assert!(job.switch().request("Ana", window));
    };
    let restoring = target
        .engine
        .driver()
        .restore(target, database, mode, &mut input, &job);
    let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(40), async {
        tokio::join!(restoring, asked)
    })
    .await
    .expect("cancelar não espera o comando em curso terminar");
    (result.expect_err("foi cancelada"), job)
}

/// No PostgreSQL cancelar desfaz a transação: o banco substituído fica como
/// estava, sem trava presa, e o banco novo some.
#[tokio::test]
async fn postgres_cancelar_desfaz_a_substituicao_e_apaga_o_banco_novo() {
    let Some(target) = target_from_env("NETMONITOR_TEST_POSTGRES", DatabaseEngine::Postgres) else {
        return;
    };
    let (current, new) = (unique("nm_cancel"), unique("nm_novo"));
    let mut admin = pg(&target, "postgres").await;
    pg_run(&mut admin, &format!("CREATE DATABASE {current}")).await;
    let mut conn = pg(&target, &current).await;
    pg_run(&mut conn, "CREATE TABLE valioso AS SELECT 7 AS v").await;

    let slow = "SELECT pg_sleep(60)";
    let (error, _) = cancel_midway(&target, &current, RestoreMode::Replace, slow).await;
    assert!(matches!(error, DatabaseError::Cancelled), "{error}");
    pg_run(&mut conn, "SET lock_timeout = '2s'").await;
    let value: i32 = sqlx::query_scalar("SELECT v FROM valioso")
        .fetch_one(&mut conn)
        .await
        .expect("o conteúdo continua, sem trava");
    assert_eq!(value, 7);

    let (error, _) = cancel_midway(&target, &new, RestoreMode::NewDatabase, slow).await;
    assert!(matches!(error, DatabaseError::Cancelled), "{error}");
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM pg_database WHERE datname = $1")
        .bind(&new)
        .fetch_one(&mut admin)
        .await
        .unwrap();
    pg_run(&mut admin, &format!("DROP DATABASE {current} WITH (FORCE)")).await;
    assert_eq!(left, 0);
}

/// No MySQL e no MariaDB o banco novo some; no que é substituído, o driver
/// avisa que passou do ponto sem volta — quem o chamou devolve o conteúdo.
#[tokio::test]
async fn mysql_cancelar_apaga_o_banco_novo_e_marca_o_ponto_sem_volta() {
    for (variable, engine) in [
        ("NETMONITOR_TEST_MYSQL", DatabaseEngine::Mysql),
        ("NETMONITOR_TEST_MARIADB", DatabaseEngine::Mariadb),
    ] {
        let Some(target) = target_from_env(variable, engine) else {
            continue;
        };
        let (current, new) = (unique("nm_cancel"), unique("nm_novo"));
        let mut admin = my(&target, None).await;
        my_run(&mut admin, &format!("CREATE DATABASE {current}")).await;

        let slow = "DO SLEEP(60)";
        let (error, _) = cancel_midway(&target, &new, RestoreMode::NewDatabase, slow).await;
        assert!(matches!(error, DatabaseError::Cancelled), "{error}");
        let left = my_text(
            &mut admin,
            &format!(
                "SELECT CAST(COUNT(*) AS CHAR) FROM information_schema.SCHEMATA \
                 WHERE SCHEMA_NAME = '{new}'"
            ),
        )
        .await;
        assert_eq!(left, "0");

        let (error, job) = cancel_midway(&target, &current, RestoreMode::Replace, slow).await;
        assert!(matches!(error, DatabaseError::Cancelled), "{error}");
        assert_eq!(job.snapshot().cancel, CancelWindow::PutsBack);
        my_run(&mut admin, &format!("DROP DATABASE {current}")).await;
    }
}

/// Encerrar a sessão largada espera ela sair de verdade: só então a trava do
/// banco está livre para quem devolve o conteúdo.
#[tokio::test]
async fn mysql_sessao_largada_solta_a_trava_do_banco() {
    for (variable, engine) in [
        ("NETMONITOR_TEST_MYSQL", DatabaseEngine::Mysql),
        ("NETMONITOR_TEST_MARIADB", DatabaseEngine::Mariadb),
    ] {
        let Some(target) = target_from_env(variable, engine) else {
            continue;
        };
        let name = unique("nm_trava");
        let mut admin = my(&target, None).await;
        my_run(&mut admin, &format!("CREATE DATABASE {name}")).await;
        my_run(&mut admin, &format!("CREATE TABLE {name}.t (id int)")).await;
        let mut stuck = my(&target, Some(&name)).await;
        let id = super::mysql::connection_id(&mut stuck).await.expect("id");
        // Aberta, a transação segura a trava de metadados da tabela.
        my_run(&mut stuck, "START TRANSACTION").await;
        my_run(&mut stuck, "INSERT INTO t VALUES (1)").await;
        super::mysql::end_session(&mut admin, id).await.unwrap();
        my_run(&mut admin, "SET SESSION lock_wait_timeout = 2").await;
        my_run(&mut admin, &format!("DROP DATABASE {name}")).await;
        // Já saiu: encerrar de novo não é erro.
        super::mysql::end_session(&mut admin, id).await.unwrap();
    }
}
