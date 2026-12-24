//! Busca na mensagem, atrás de um trait com três implementações.
//!
//! **`LIKE` e índice de texto são complementares, não substitutos.** Medido no
//! SPIKE-06 com 1 M de linhas e janela de 7 dias:
//!
//! | termo | `LIKE` | FTS5 |
//! |---|---|---|
//! | denso (casa em 12% das linhas) | 567 µs | **450 ms** |
//! | esparso (não casa com nada) | **847 ms** | 164 µs |
//!
//! Os dois perdem em lados opostos, e o motivo é o mesmo nos dois casos: o
//! `LIMIT 51`. Com termo denso, o `LIKE` percorre `received_at` ao contrário e
//! enche a página nas primeiras linhas — sai cedo; o índice de texto, não:
//! ele precisa materializar as 125 mil linhas que casam antes de ordenar. Com
//! termo esparso é o inverso: o `LIKE` só prova a ausência varrendo a janela
//! inteira, enquanto a sondagem do índice responde "vazio" de imediato.
//!
//! Daí a sonda ter um teto: até [`DENSITY_LIMIT`] casamentos os ids do índice
//! entram no filtro; acima disso o termo é denso e fica só o `LIKE`.
//!
//! **O índice casa por token, e a resposta dele sozinha não basta**: `sda1` não
//! acha `/dev/sda1`, e no PostgreSQL `10.0.0.5` acha "from 10.0.0.5 via ssh" mas
//! não "10.0.0.5:53". Por isso o `LIKE` confere sempre o texto completo, e os
//! ids do índice só somam o que ele não vê (os mesmos pedaços em outra ordem).
//! O preço é varrer a janela quando o termo é raro. O índice de trigramas
//! (`pg_trgm`) evitaria isso, mas dobra o espaço e o tempo de gravação dos logs:
//! medido e recusado em 2026-12-24.
//!
//! **A escolha é feita em tempo de execução**, não em compilação: o índice pode
//! não existir (SQLite sem FTS5, banco anterior à migration, Postgres sem
//! permissão). O `LIKE` é o fundo do poço que sempre funciona.

use std::sync::atomic::{AtomicU8, Ordering};

use async_trait::async_trait;
use sea_orm::{
    sea_query::{Expr, ExprTrait, SimpleExpr},
    ConnectionTrait, DatabaseBackend, DatabaseConnection, Statement,
};

use crate::{models::logs::device_logs, services::shared::sql_like};

/// Acima de quantos casamentos o termo é considerado denso.
///
/// Dez mil ids ainda representam um conjunto que o banco filtra rápido; acima
/// disso, quem sai na frente é o `LIKE`. A lista vai fatiada em blocos de
/// [`IN_CHUNK_SIZE`], então o teto de parâmetros dos dialetos não pesa aqui.
pub const DENSITY_LIMIT: usize = 10_000;

/// Tamanho máximo de cada sub-cláusula `IN (...)`.
const IN_CHUNK_SIZE: usize = 1_000;

const CAP_UNKNOWN: u8 = 0;
const CAP_UNAVAILABLE: u8 = 1;
const CAP_AVAILABLE: u8 = 2;

static SQLITE_FTS_CAP: AtomicU8 = AtomicU8::new(CAP_UNKNOWN);
static POSTGRES_GIN_CAP: AtomicU8 = AtomicU8::new(CAP_UNKNOWN);

/// Limpa o cache de detecção do índice textual (chamado ao abrir um novo banco
/// de logs ou em testes que trocam o esquema em memória).
pub(crate) fn clear_capability_cache() {
    SQLITE_FTS_CAP.store(CAP_UNKNOWN, Ordering::Relaxed);
    POSTGRES_GIN_CAP.store(CAP_UNKNOWN, Ordering::Relaxed);
}

/// Como uma busca textual vira condição SQL.
#[async_trait]
pub trait LogSearch: Send + Sync {
    /// Nome curto, para log e diagnóstico.
    fn name(&self) -> &'static str;

    /// A condição que filtra pela mensagem.
    ///
    /// Recebe a conexão porque a estratégia do índice precisa sondar antes de
    /// decidir — ver a nota do módulo.
    async fn condition(&self, db: &DatabaseConnection, termo: &str) -> SimpleExpr;
}

/// `LIKE '%termo%'` — vale nos dois dialetos, sem índice nenhum.
pub struct LikeSearch;

impl LikeSearch {
    /// A mensagem contém o termo — ou, sendo só palavras, todas elas em qualquer
    /// ordem, como no índice —, sem distinguir caixa e com `%` e `_` do
    /// usuário escapados. O índice também ignora a caixa: se o `LIKE` puro do
    /// PostgreSQL entrasse no termo denso, procurar `Link` esconderia todos os
    /// `link` — e só quando houvesse muitos.
    #[must_use]
    pub fn expr(termo: &str) -> SimpleExpr {
        if let Some(palavras) = plain_words(termo) {
            return palavras
                .into_iter()
                .map(Self::contains_ignore_case)
                .reduce(ExprTrait::and)
                .unwrap_or_else(|| Expr::val(1).eq(1));
        }
        let sem_caixa = Self::contains_ignore_case(termo);
        if termo.is_ascii() {
            return sem_caixa;
        }
        // O `LOWER` do SQLite não dobra acentos: o termo como foi digitado
        // continua valendo.
        sem_caixa.or(sql_like::contains(device_logs::Column::Message, termo))
    }

    /// Substring sem caixa na mensagem ([`sql_like::contains_ignore_case`]).
    /// Só é exata para termo ASCII, então quem chama deve usá-la como
    /// pré-filtro apenas nesse caso.
    #[must_use]
    pub fn contains_ignore_case(termo: &str) -> SimpleExpr {
        sql_like::contains_ignore_case(device_logs::Column::Message, termo)
    }
}

#[async_trait]
impl LogSearch for LikeSearch {
    fn name(&self) -> &'static str {
        "like"
    }

    async fn condition(&self, _db: &DatabaseConnection, termo: &str) -> SimpleExpr {
        Self::expr(termo)
    }
}

/// FTS5 de conteúdo externo (SQLite), com desvio para `LIKE` em termo denso.
pub struct Fts5Search;

#[async_trait]
impl LogSearch for Fts5Search {
    fn name(&self) -> &'static str {
        "fts5"
    }

    async fn condition(&self, db: &DatabaseConnection, termo: &str) -> SimpleExpr {
        let sql = format!(
            "SELECT rowid FROM device_logs_fts WHERE device_logs_fts MATCH {} LIMIT {}",
            literal(&frase_fts5(termo)),
            DENSITY_LIMIT + 1
        );
        pela_sonda(sonda_ids(db, DatabaseBackend::Sqlite, &sql).await, termo)
    }
}

/// `tsvector` + índice GIN (PostgreSQL), com a mesma decisão por densidade.
pub struct TsVectorSearch;

#[async_trait]
impl LogSearch for TsVectorSearch {
    fn name(&self) -> &'static str {
        "tsvector"
    }

    async fn condition(&self, db: &DatabaseConnection, termo: &str) -> SimpleExpr {
        // `simple`, e não `portuguese`: a configuração de idioma aplica
        // *stemming*, e mensagem de roteador é vocabulário técnico em inglês
        // misturado com identificadores.
        let sql = format!(
            "SELECT id FROM device_logs \
             WHERE to_tsvector('simple', message) @@ {} LIMIT {}",
            tsquery(termo),
            DENSITY_LIMIT + 1
        );
        pela_sonda(sonda_ids(db, DatabaseBackend::Postgres, &sql).await, termo)
    }
}

/// A consulta do termo ao `tsvector`. Palavras simples aceitam prefixo no
/// último token (`:*`), como o FTS5 no SQLite; com pontuação (um IP, `ether1:`)
/// quem separa os tokens é o próprio PostgreSQL, sem prefixo.
fn tsquery(termo: &str) -> String {
    match tsquery_prefix(termo) {
        Some(prefixo) => format!("to_tsquery('simple', {})", literal(&prefixo)),
        None => format!("plainto_tsquery('simple', {})", literal(termo)),
    }
}

/// As palavras de um termo só de letras e números ASCII separados por espaço —
/// o que o índice procura em qualquer ordem. `None` com pontuação ou vazio.
pub(super) fn plain_words(termo: &str) -> Option<Vec<&str>> {
    let simples = termo
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c.is_ascii_whitespace());
    let words: Vec<&str> = termo.split_ascii_whitespace().collect();
    (simples && !words.is_empty()).then_some(words)
}

/// Monta uma expressão `to_tsquery` com busca por prefixo (`:*`) quando o termo
/// só tem [`plain_words`].
fn tsquery_prefix(termo: &str) -> Option<String> {
    let tokens = plain_words(termo)?;
    let last = tokens.len() - 1;
    let parts: Vec<String> = tokens
        .into_iter()
        .enumerate()
        .map(|(idx, token)| {
            if idx == last {
                format!("{token}:*")
            } else {
                token.to_owned()
            }
        })
        .collect();
    Some(parts.join(" & "))
}

/// O texto completo e, quando são poucos, os ids que o índice achou (ver a nota
/// do módulo).
fn pela_sonda(ids: Option<Vec<i64>>, termo: &str) -> SimpleExpr {
    let texto = LikeSearch::expr(termo);
    match ids {
        Some(ids) if !ids.is_empty() && ids.len() <= DENSITY_LIMIT => texto.or(id_in(ids)),
        _ => texto,
    }
}

/// Lista de ids como condição. Vazia vira `1 = 0` — sem isso, um `IN ()` seria
/// SQL inválido em vez de "nenhum resultado". Fatiada em blocos de
/// [`IN_CHUNK_SIZE`] para manter o número de parâmetros sob controle.
fn id_in(ids: Vec<i64>) -> SimpleExpr {
    if ids.is_empty() {
        return Expr::val(1).eq(0);
    }
    ids.chunks(IN_CHUNK_SIZE)
        .map(|chunk| Expr::col(device_logs::Column::Id).is_in(chunk.iter().copied()))
        .reduce(ExprTrait::or)
        .unwrap_or_else(|| Expr::val(1).eq(0))
}

/// Sonda o índice. `None` quando a consulta falha — o chamador cai no `LIKE`.
async fn sonda_ids(
    db: &DatabaseConnection,
    backend: DatabaseBackend,
    sql: &str,
) -> Option<Vec<i64>> {
    let linhas = db
        .query_all_raw(Statement::from_string(backend, sql.to_owned()))
        .await
        .ok()?;
    Some(
        linhas
            .iter()
            .filter_map(|linha| {
                linha
                    .try_get_by_index::<i64>(0)
                    .ok()
                    .or_else(|| linha.try_get_by_index::<i32>(0).ok().map(i64::from))
            })
            .collect(),
    )
}

/// Literal SQL com aspas simples escapadas.
///
/// A sondagem é montada como texto porque o `MATCH` do FTS5 não aceita
/// parâmetro em toda posição. O termo vem do usuário, então o escape aqui é o
/// que separa uma busca de uma injeção.
fn literal(valor: &str) -> String {
    format!("'{}'", valor.replace('\'', "''"))
}

/// Transforma o termo do usuário numa consulta FTS5.
///
/// Duas decisões embutidas:
///
/// **Aspas.** A sintaxe do `MATCH` tem operadores (`AND`, `OR`, `NOT`, `*`,
/// `:`, `-`) e um termo cru pode virar consulta inválida. Entre aspas, tudo
/// vira frase literal; aspas internas são dobradas, que é o escape da
/// linguagem.
///
/// **`*` no fim.** O índice casa por **token**, não por substring: sem o
/// prefixo, procurar `pppo` não acharia `pppoe`, e quem digita meia palavra
/// concluiria que não há nada.
#[must_use]
pub fn frase_fts5(termo: &str) -> String {
    format!("\"{}\"*", termo.replace('"', "\"\""))
}

/// Escolhe a melhor busca disponível para esta conexão.
///
/// Sonda o catálogo em vez de confiar na migration: o índice pode ter falhado
/// silenciosamente na criação (SQLite sem FTS5), e nesse caso usar a consulta
/// otimizada produziria erro de SQL em toda busca.
pub async fn select(db: &DatabaseConnection) -> Box<dyn LogSearch> {
    match db.get_database_backend() {
        DatabaseBackend::Sqlite if tem_tabela_fts_cached(db).await => Box::new(Fts5Search),
        DatabaseBackend::Postgres if tem_indice_gin_cached(db).await => Box::new(TsVectorSearch),
        _ => Box::new(LikeSearch),
    }
}

async fn tem_tabela_fts_cached(db: &DatabaseConnection) -> bool {
    match SQLITE_FTS_CAP.load(Ordering::Relaxed) {
        CAP_AVAILABLE => true,
        CAP_UNAVAILABLE => false,
        // Só a resposta do catálogo vai para o cache: um erro transitório
        // (conexão caída, pool esgotado) cai no `LIKE` desta vez e volta a
        // sondar na próxima, em vez de desligar o índice até o restart.
        _ => match tem_tabela_fts(db).await {
            Some(ok) => {
                SQLITE_FTS_CAP.store(
                    if ok { CAP_AVAILABLE } else { CAP_UNAVAILABLE },
                    Ordering::Relaxed,
                );
                ok
            }
            None => false,
        },
    }
}

async fn tem_indice_gin_cached(db: &DatabaseConnection) -> bool {
    match POSTGRES_GIN_CAP.load(Ordering::Relaxed) {
        CAP_AVAILABLE => true,
        CAP_UNAVAILABLE => false,
        // Só a resposta do catálogo vai para o cache: um erro transitório
        // (conexão caída, pool esgotado) cai no `LIKE` desta vez e volta a
        // sondar na próxima, em vez de desligar o índice até o restart.
        _ => match tem_indice_gin(db).await {
            Some(ok) => {
                POSTGRES_GIN_CAP.store(
                    if ok { CAP_AVAILABLE } else { CAP_UNAVAILABLE },
                    Ordering::Relaxed,
                );
                ok
            }
            None => false,
        },
    }
}

async fn tem_tabela_fts(db: &DatabaseConnection) -> Option<bool> {
    consulta_existe(
        db,
        DatabaseBackend::Sqlite,
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'device_logs_fts'",
    )
    .await
}

async fn tem_indice_gin(db: &DatabaseConnection) -> Option<bool> {
    consulta_existe(
        db,
        DatabaseBackend::Postgres,
        "SELECT indexname FROM pg_indexes WHERE indexname = 'device_logs_message_fts_index'",
    )
    .await
}

/// `Some(existe)` quando o catálogo respondeu; `None` em erro do banco.
async fn consulta_existe(
    db: &DatabaseConnection,
    backend: DatabaseBackend,
    sql: &str,
) -> Option<bool> {
    db.query_one_raw(Statement::from_string(backend, sql))
        .await
        .ok()
        .map(|linha| linha.is_some())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{models::logs::device_logs, services::syslog::db};
    use sea_orm::{ActiveModelTrait, ActiveValue::Set, EntityTrait, QueryFilter};
    use serial_test::serial;

    async fn banco_com(mensagens: &[&str]) -> DatabaseConnection {
        std::env::remove_var("SYSLOG_DB_URL");
        let db = db::connect("sqlite::memory:")
            .await
            .expect("banco")
            .connection()
            .clone();
        for mensagem in mensagens {
            device_logs::ActiveModel {
                source_ip: Set("10.0.0.1".into()),
                received_at: Set(chrono::Utc::now().into()),
                message: Set((*mensagem).to_owned()),
                ..Default::default()
            }
            .insert(&db)
            .await
            .expect("insere");
        }
        db
    }

    async fn quantas(db: &DatabaseConnection, termo: &str) -> usize {
        let condicao = select(db).await.condition(db, termo).await;
        device_logs::Entity::find()
            .filter(condicao)
            .all(db)
            .await
            .expect("busca")
            .len()
    }

    #[test]
    fn a_frase_do_fts5_neutraliza_a_sintaxe_de_consulta() {
        // Sem as aspas, `NOT` e `*` seriam operadores e `a: b` seria erro de
        // sintaxe — a busca falharia com erro de SQL em vez de não achar nada.
        assert_eq!(frase_fts5("erro"), "\"erro\"*");
        assert_eq!(frase_fts5("login NOT admin"), "\"login NOT admin\"*");
        assert_eq!(frase_fts5("campo: valor"), "\"campo: valor\"*");
        assert_eq!(frase_fts5("diz \"ok\""), "\"diz \"\"ok\"\"\"*");
    }

    #[test]
    fn o_literal_escapa_a_aspa_simples() {
        // É o que separa uma busca de uma injeção: a sondagem é montada como
        // texto porque o `MATCH` não aceita parâmetro em toda posição.
        assert_eq!(literal("erro"), "'erro'");
        assert_eq!(literal("o'brien"), "'o''brien'");
        assert_eq!(
            literal("'; DROP TABLE device_logs; --"),
            "'''; DROP TABLE device_logs; --'"
        );
    }

    #[tokio::test]
    #[serial]
    async fn o_sqlite_migrado_escolhe_fts5() {
        let db = banco_com(&[]).await;
        assert_eq!(select(&db).await.name(), "fts5");
    }

    #[tokio::test]
    #[serial]
    async fn sem_o_indice_a_busca_cai_no_like() {
        clear_capability_cache();
        // Banco sem a migration do índice: a escolha degrada sozinha, senão
        // toda busca viraria erro de SQL.
        let db = sea_orm::Database::connect(
            sea_orm::ConnectOptions::new("sqlite::memory:".to_owned())
                .max_connections(1)
                .min_connections(1)
                .to_owned(),
        )
        .await
        .expect("banco cru");
        assert_eq!(select(&db).await.name(), "like");
    }

    #[tokio::test]
    #[serial]
    async fn o_indice_casa_por_token_e_por_prefixo() {
        let db = banco_com(&[
            "interface ether1 link down",
            "pppoe-client desconectado",
            "login failure for admin",
        ])
        .await;

        assert_eq!(quantas(&db, "ether1").await, 1, "token inteiro");
        assert_eq!(quantas(&db, "ethe").await, 1, "prefixo");
        assert_eq!(quantas(&db, "pppoe").await, 1);
        assert_eq!(quantas(&db, "login failure").await, 1, "frase");
        // O caso que custava 847 ms com `LIKE` numa janela larga.
        assert_eq!(quantas(&db, "inexistente").await, 0);
    }

    #[tokio::test]
    #[serial]
    async fn o_pedaco_no_meio_do_token_tambem_e_achado() {
        // O índice responde "nada" para um pedaço que não começa o token; a
        // tela diria "nenhum log" com o log lá.
        let db = banco_com(&["erro em /dev/xsda1", "consulta de WWW.Google.com"]).await;
        assert_eq!(quantas(&db, "sda1").await, 1);
        assert_eq!(quantas(&db, "oogle").await, 1, "e sem distinguir caixa");
    }

    #[tokio::test]
    #[serial]
    async fn achar_no_indice_nao_esconde_o_que_so_o_texto_tem() {
        let db = banco_com(&[
            "sda1 montado",
            "erro em /dev/xsda1",
            "link de ether1 caiu: down",
            "down: uplink",
        ])
        .await;
        assert_eq!(quantas(&db, "sda1").await, 2);
        assert_eq!(quantas(&db, "link down").await, 2, "em qualquer ordem");
    }

    #[test]
    fn no_postgres_o_ip_tambem_passa_pelo_indice() {
        // A busca mais comum: direto no `LIKE` ela varreria a janela inteira.
        assert_eq!(tsquery("10.0.0.5"), "plainto_tsquery('simple', '10.0.0.5')");
        assert_eq!(tsquery("o'brien"), "plainto_tsquery('simple', 'o''brien')");
        assert_eq!(tsquery("link do"), "to_tsquery('simple', 'link & do:*')");
    }

    #[test]
    fn o_texto_completo_e_sempre_conferido() {
        use sea_orm::QueryTrait;
        let sql = |ids: Option<Vec<i64>>| {
            device_logs::Entity::find()
                .filter(pela_sonda(ids, "10.0.0"))
                .build(DatabaseBackend::Postgres)
                .to_string()
        };
        let poucos = sql(Some(vec![7]));
        assert!(
            poucos.contains("%10.0.0%") && poucos.contains("IN (7)"),
            "{poucos}"
        );
        assert!(sql(Some(Vec::new())).contains("%10.0.0%"));
        assert!(sql(None).contains("%10.0.0%"));
        let denso = i64::try_from(DENSITY_LIMIT).unwrap() + 1;
        let denso = sql(Some((0..denso).collect()));
        assert!(denso.contains("%10.0.0%") && !denso.contains(" IN "));
    }

    #[test]
    fn o_like_ignora_a_caixa_como_o_indice() {
        use sea_orm::QueryTrait;
        let sql = device_logs::Entity::find()
            .filter(LikeSearch::expr("Link"))
            .build(DatabaseBackend::Postgres)
            .to_string();
        assert!(sql.contains("LOWER("), "{sql}");
        assert!(sql.contains("%link%"), "{sql}");
    }

    #[tokio::test]
    #[serial]
    async fn a_injecao_pelo_termo_de_busca_nao_passa() {
        let db = banco_com(&["linha viva"]).await;
        // Se o escape falhasse, a tabela sumiria e a asserção seguinte
        // explodiria em vez de contar zero.
        assert_eq!(quantas(&db, "'; DROP TABLE device_logs; --").await, 0);
        assert_eq!(quantas(&db, "viva").await, 1, "a tabela continua de pé");
    }

    #[tokio::test]
    #[serial]
    async fn termo_denso_volta_para_o_like_sem_mudar_o_resultado() {
        // Acima do teto de densidade a estratégia troca. O que o usuário vê
        // não pode mudar por causa disso — só a velocidade.
        let mensagens: Vec<String> = (0..(DENSITY_LIMIT + 50))
            .map(|indice| format!("recorrente {indice}"))
            .collect();
        let refs: Vec<&str> = mensagens.iter().map(String::as_str).collect();
        let db = banco_com(&refs).await;

        let total = quantas(&db, "recorrente").await;
        assert_eq!(
            total,
            DENSITY_LIMIT + 50,
            "o desvio para o LIKE perdeu linhas"
        );
    }
}
