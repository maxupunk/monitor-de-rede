//! Classificação de erros do banco que valem nos dois dialetos (PostgreSQL e
//! SQLite), sem acoplar o serviço ao driver.

use sea_orm::{DbErr, RuntimeErr, SqlErr};

/// Violação de unicidade em PostgreSQL (23505) e SQLite
/// (`SQLITE_CONSTRAINT_UNIQUE`).
///
/// Primeiro pelo `SqlErr` do `sea-orm`, que lê o código do driver; o texto é
/// a rede de segurança para o erro que chega já convertido em mensagem
/// (`DbErr::Custom`, erro embrulhado por outra camada).
#[must_use]
pub fn is_unique_violation(error: &DbErr) -> bool {
    if matches!(error.sql_err(), Some(SqlErr::UniqueConstraintViolation(_))) {
        return true;
    }
    let message = error.to_string().to_lowercase();
    message.contains("23505")
        || message.contains("sqlite_constraint_unique")
        || message.contains("unique constraint")
        || message.contains("duplicate key")
}

/// O banco recusou **este dado** (formato, tamanho, restrição): repetir a mesma
/// gravação daria no mesmo. Disco cheio, banco só leitura, trava, conexão e o
/// que mais não for do dado devolvem `false`.
#[must_use]
pub fn is_content_error(error: &DbErr) -> bool {
    let (DbErr::Conn(runtime) | DbErr::Exec(runtime) | DbErr::Query(runtime)) = error else {
        return matches!(error, DbErr::Type(_) | DbErr::Json(_));
    };
    let RuntimeErr::SqlxError(error) = runtime else {
        return false;
    };
    match error.as_ref() {
        sea_orm::sqlx::Error::Database(error) => {
            error.code().as_deref().is_some_and(is_content_code)
        }
        sea_orm::sqlx::Error::Encode(_) => true,
        _ => false,
    }
}

/// SQLSTATE (cinco posições) das classes 22, dado inválido, e 23, restrição; no
/// SQLite, o código primário `TOOBIG`, `CONSTRAINT` ou `MISMATCH`.
fn is_content_code(code: &str) -> bool {
    if code.len() == 5 {
        return code.starts_with("22") || code.starts_with("23");
    }
    code.parse::<u32>()
        .is_ok_and(|code| matches!(code & 0xff, 18..=20))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconhece_colisao_de_unicidade_nos_dois_bancos() {
        assert!(is_unique_violation(&DbErr::Custom(
            "error returned from database: (code: 2067) UNIQUE constraint failed: devices.ip_address"
                .into()
        )));
        assert!(is_unique_violation(&DbErr::Custom(
            "duplicate key value violates unique constraint (23505)".into()
        )));
    }

    #[test]
    fn so_dado_e_restricao_sao_erro_do_conteudo() {
        for code in [
            "22021", "22P05", "22003", "23503", "23505", "19", "787", "2067", "18", "20",
        ] {
            assert!(is_content_code(code), "{code}");
        }
        // Disco cheio, só leitura, reinício, trava, tabela ausente; e no
        // SQLite: trava, só leitura, E/S, disco cheio.
        for code in [
            "53100", "25006", "57P01", "40001", "42P01", "5", "8", "10", "13", "1",
        ] {
            assert!(!is_content_code(code), "{code}");
        }
    }

    #[tokio::test]
    async fn erro_real_do_sqlite_e_classificado_pelo_codigo() {
        use sea_orm::{ConnectOptions, ConnectionTrait, Database};
        let mut options = ConnectOptions::new("sqlite::memory:");
        options.max_connections(1);
        let db = Database::connect(options).await.expect("banco");
        db.execute_unprepared("CREATE TABLE t (id INTEGER NOT NULL)")
            .await
            .expect("tabela");
        let null = db
            .execute_unprepared("INSERT INTO t VALUES (NULL)")
            .await
            .expect_err("restrição");
        assert!(is_content_error(&null), "{null:?}");

        db.execute_unprepared("PRAGMA query_only = ON")
            .await
            .expect("só leitura");
        db.ping().await.expect("a leitura continua no ar");
        let readonly = db
            .execute_unprepared("INSERT INTO t VALUES (1)")
            .await
            .expect_err("só leitura");
        assert!(!is_content_error(&readonly), "{readonly:?}");
    }

    #[test]
    fn erro_comum_de_banco_nao_e_confundido_com_colisao() {
        assert!(!is_unique_violation(&DbErr::Custom(
            "connection closed".into()
        )));
        assert!(!is_unique_violation(&DbErr::RecordNotFound("sumiu".into())));
    }
}
