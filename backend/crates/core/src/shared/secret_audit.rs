//! A `ENCRYPTION_KEY` deste processo abre os segredos já gravados?
//!
//! Uma chave trocada (volume dos segredos recriado, valor novo no `.env`) não
//! impede o boot: cada tela falha sozinha dias depois, e nesse meio tempo novos
//! segredos são cifrados com a chave errada. A conferência usa os próprios
//! cadastros, sem marca guardada à parte: cadastrada a credencial de novo, o
//! aviso some.

use sea_orm::{ConnectionTrait, Statement};

use super::{crypto, errors::AppResult};
use crate::ai::sealed_keys;

/// `(tabela, coluna, como o operador chama)` dos segredos em uso.
pub const LIVE_SECRETS: [(&str, &str, &str); 12] = [
    (
        "snmp_profiles",
        "community_encrypted",
        "comunidades de credenciais SNMP",
    ),
    (
        "snmp_profiles",
        "auth_key_encrypted",
        "senhas de autenticação SNMPv3",
    ),
    (
        "snmp_profiles",
        "priv_key_encrypted",
        "senhas de privacidade SNMPv3",
    ),
    (
        "device_credentials",
        "secret_encrypted",
        "senhas de equipamentos",
    ),
    (
        "storage_destinations",
        "config_encrypted",
        "armazenamentos de backup",
    ),
    (
        "database_connections",
        "password_encrypted",
        "senhas de bancos de dados",
    ),
    ("vpn_servers", "private_key_encrypted", "chaves da VPN"),
    (
        "vpn_peers",
        "preshared_key_encrypted",
        "chaves pré-compartilhadas da VPN",
    ),
    (
        "deploy_credentials",
        "secret_encrypted",
        "credenciais de registry",
    ),
    (
        "deploy_github_connections",
        "private_key_encrypted",
        "chave do GitHub App",
    ),
    (
        "deploy_github_connections",
        "webhook_secret_encrypted",
        "segredo do webhook do GitHub",
    ),
    (
        "deploy_build_secrets",
        "value_encrypted",
        "segredos de compilação",
    ),
];

/// As chaves de API da IA, que moram dentro de um JSON de `system_settings`
/// ([`sealed_keys`]) e não numa coluna `*_encrypted`.
pub const AI_KEYS_LABEL: &str = "chaves de API da IA";

/// Tabelas de histórico: ninguém cadastra de novo uma linha delas, e o aviso
/// ficaria aceso para sempre depois de o operador refazer as credenciais.
pub const HISTORY_TABLES: [&str; 2] = ["deploy_env_versions", "docker_transfers"];

/// Quantas linhas conferir de cada coluna.
const SAMPLE: u32 = 50;

/// Os segredos que esta chave não abre: `(descrição, quantos)`.
///
/// # Errors
///
/// Erro do banco.
pub async fn unreadable<C: ConnectionTrait>(db: &C) -> AppResult<Vec<(&'static str, usize)>> {
    let mut found = Vec::new();
    for (table, column, label) in LIVE_SECRETS {
        let statement = Statement::from_string(
            db.get_database_backend(),
            format!(
                "SELECT {column} FROM {table} WHERE {column} IS NOT NULL AND {column} <> '' \
                 ORDER BY id LIMIT {SAMPLE}"
            ),
        );
        let mut count = 0;
        for row in db.query_all_raw(statement).await? {
            let secret: String = row.try_get("", column)?;
            if crypto::decrypt(&secret).is_err() {
                count += 1;
            }
        }
        if count > 0 {
            found.push((label, count));
        }
    }
    let ai_keys = sealed_keys::count_unreadable(db).await?;
    if ai_keys > 0 {
        found.push((AI_KEYS_LABEL, ai_keys));
    }
    Ok(found)
}
