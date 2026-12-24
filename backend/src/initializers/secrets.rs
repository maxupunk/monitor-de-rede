//! Avisa no boot quando a `ENCRYPTION_KEY` não é a que cifrou os segredos do
//! banco — enquanto a chave antiga ainda pode ser devolvida.
//!
//! Não impede o boot: quem perdeu a chave de vez precisa da interface para
//! cadastrar as credenciais de novo. A regra mora em
//! [`netmonitor_core::shared::secret_audit`].

use async_trait::async_trait;
use loco_rs::{
    app::{AppContext, Initializer},
    environment::Environment,
    Result,
};
use netmonitor_core::shared::secret_audit;

pub struct SecretsInitializer;

#[async_trait]
impl Initializer for SecretsInitializer {
    fn name(&self) -> String {
        "secrets".to_string()
    }

    async fn before_run(&self, ctx: &AppContext) -> Result<()> {
        if ctx.environment == Environment::Test {
            return Ok(());
        }
        match secret_audit::unreadable(&ctx.db).await {
            Ok(found) if !found.is_empty() => tracing::error!("{}", warning(&found)),
            Ok(_) => {}
            Err(error) => {
                tracing::warn!(%error, "não foi possível conferir a chave de cifra");
            }
        }
        Ok(())
    }
}

fn warning(found: &[(&'static str, usize)]) -> String {
    let list = found
        .iter()
        .map(|(label, count)| format!("{label} ({count})"))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "A ENCRYPTION_KEY em uso não abre segredos já gravados: {list}. Se ela foi trocada, \
         devolva a anterior (ENCRYPTION_KEY no .env; o netmonitor-init guarda a substituída em \
         encryption_key.anterior-*, no volume netmonitor-secrets) e rode `docker compose up -d`. \
         Se a antiga se perdeu, cadastre essas credenciais de novo pela interface."
    )
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use netmonitor_core::{
        ai::sealed_keys,
        migrations::MigratorTrait,
        models::system_settings,
        shared::{
            crypto,
            secret_audit::{unreadable, AI_KEYS_LABEL, HISTORY_TABLES, LIVE_SECRETS},
        },
    };
    use sea_orm::{ConnectionTrait, DatabaseConnection, Statement};

    use super::warning;
    use crate::migrator::Migrator;

    async fn schema() -> DatabaseConnection {
        let mut options = sea_orm::ConnectOptions::new("sqlite::memory:");
        options.max_connections(1);
        let db = sea_orm::Database::connect(options).await.expect("banco");
        Migrator::up(&db, None).await.expect("migrations");
        db
    }

    async fn column(db: &DatabaseConnection, sql: &str) -> Vec<String> {
        db.query_all_raw(Statement::from_string(db.get_database_backend(), sql))
            .await
            .expect("consulta")
            .iter()
            .map(|row| row.try_get_by_index(0).expect("texto"))
            .collect()
    }

    /// Tabela nova com segredo entra na conferência (ou é declarada histórico).
    #[tokio::test]
    async fn toda_coluna_cifrada_do_esquema_esta_na_conferencia() {
        let db = schema().await;
        let mut missing = BTreeSet::new();
        for table in column(&db, "SELECT name FROM sqlite_master WHERE type = 'table'").await {
            let sql = format!(
                "SELECT name FROM pragma_table_info('{table}') WHERE name LIKE '%\\_encrypted' ESCAPE '\\'"
            );
            for name in column(&db, &sql).await {
                let known = HISTORY_TABLES.contains(&table.as_str())
                    || LIVE_SECRETS
                        .iter()
                        .any(|(t, c, _)| *t == table && *c == name);
                if !known {
                    missing.insert(format!("{table}.{name}"));
                }
            }
        }
        assert!(missing.is_empty(), "faltam em LIVE_SECRETS: {missing:?}");
    }

    #[tokio::test]
    async fn segredo_de_outra_chave_e_apontado_e_o_desta_nao() {
        let db = schema().await;
        assert!(unreadable(&db).await.expect("vazio").is_empty());

        let mine = crypto::encrypt("community").expect("cifra");
        // Mesmo formato, autenticação de outra chave.
        let foreign = {
            use base64::Engine as _;
            base64::engine::general_purpose::STANDARD.encode([7_u8; 64])
        };
        for (name, secret) in [("minha", mine), ("alheia", foreign)] {
            db.execute_raw(Statement::from_sql_and_values(
                db.get_database_backend(),
                "INSERT INTO storage_destinations (name, provider, config_encrypted) \
                 VALUES ($1, 'local', $2)",
                [name.into(), secret.into()],
            ))
            .await
            .expect("insere");
        }

        let found = unreadable(&db).await.expect("confere");
        assert_eq!(found, [("armazenamentos de backup", 1)]);
        let text = warning(&found);
        assert!(text.contains("armazenamentos de backup (1)"), "{text}");
    }

    /// As chaves de API da IA moram num JSON, fora das colunas `*_encrypted`.
    #[tokio::test]
    async fn chave_de_api_da_ia_de_outra_chave_e_apontada() {
        use base64::Engine as _;
        let db = schema().await;
        let mine = crypto::encrypt("sk-minha").expect("cifra");
        let foreign = base64::engine::general_purpose::STANDARD.encode([7_u8; 64]);
        let value = format!(
            r#"{{"opencodeApiKeyEncrypted":"{mine}","decider":{{"apiKeyEncrypted":"{foreign}"}}}}"#
        );
        system_settings::Model::set(&db, sealed_keys::STORAGE_KEY, Some(value))
            .await
            .expect("grava");
        assert_eq!(
            unreadable(&db).await.expect("confere"),
            [(AI_KEYS_LABEL, 1)]
        );
    }
}
