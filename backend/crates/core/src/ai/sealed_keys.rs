//! As chaves de API da IA dentro do JSON de `system_settings`.
//!
//! No banco cada chave mora cifrada com a `ENCRYPTION_KEY`, em
//! `<campo>Encrypted`; em memória, em `<campo>`. O nome diferente é o que
//! separa os dois formatos: o campo sem o sufixo é uma chave em claro, de antes
//! da cifra ou de um backup antigo restaurado, e [`seal_stored`] a cifra no
//! lugar. Quando a `ENCRYPTION_KEY` não abre o valor, a leitura marca
//! `<campo>Unreadable` em vez de falhar, e [`seal`] mantém o criptograma
//! gravado: devolvida a chave de cifra antiga, a chave de API volta.
//!
//! Mora no núcleo porque a migration e a conferência do boot
//! ([`crate::shared::secret_audit`]) também precisam saber onde elas estão.

use sea_orm::{
    sea_query::{Alias, Expr, ExprTrait, Query},
    ConnectionTrait,
};
use serde_json::{Map, Value};

use crate::shared::{
    crypto,
    errors::{AppError, AppResult},
};

/// Chave das configurações da IA em `system_settings`.
pub const STORAGE_KEY: &str = "ai.settings";

const DECIDER: &str = "decider";
/// O nome do Decisor nas configurações gravadas antes do renome.
const DECIDER_OLD_NAME: &str = "laya";

/// `(objeto que contém a chave, campo)`; `None` é a raiz.
const KEYS: [(Option<&str>, &str); 4] = [
    (None, "opencodeApiKey"),
    (None, "openrouterApiKey"),
    (None, "googleApiKey"),
    (Some(DECIDER), "apiKey"),
];

fn sealed_name(field: &str) -> String {
    format!("{field}Encrypted")
}

fn unreadable_name(field: &str) -> String {
    format!("{field}Unreadable")
}

fn parent<'a>(settings: &'a Value, name: Option<&str>) -> Option<&'a Map<String, Value>> {
    name.map_or(Some(settings), |name| settings.get(name))?
        .as_object()
}

fn parent_mut<'a>(
    settings: &'a mut Value,
    name: Option<&str>,
) -> Option<&'a mut Map<String, Value>> {
    match name {
        Some(name) => settings.get_mut(name)?,
        None => settings,
    }
    .as_object_mut()
}

fn text(fields: &Map<String, Value>, name: &str) -> Option<String> {
    fields
        .get(name)?
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

/// O JSON gravado, com o Decisor no nome de hoje. `None`: não é um objeto JSON.
fn parse(stored: &str) -> Option<Value> {
    let mut settings: Value = serde_json::from_str(stored).ok()?;
    let fields = settings.as_object_mut()?;
    if !fields.contains_key(DECIDER) {
        if let Some(decider) = fields.remove(DECIDER_OLD_NAME) {
            fields.insert(DECIDER.to_owned(), decider);
        }
    }
    Some(settings)
}

/// O JSON gravado com as chaves em claro, para uso em memória. `None`: o texto
/// não é um objeto JSON.
#[must_use]
pub fn open(stored: &str) -> Option<Value> {
    let mut settings = parse(stored)?;
    for (name, field) in KEYS {
        let Some(fields) = parent_mut(&mut settings, name) else {
            continue;
        };
        fields.remove(&unreadable_name(field));
        let sealed = fields.remove(&sealed_name(field));
        // Em claro ao lado da cifrada: foi gravada depois, por quem não cifrava.
        if text(fields, field).is_some() {
            continue;
        }
        let Some(sealed) = sealed.as_ref().and_then(Value::as_str) else {
            continue;
        };
        match crypto::decrypt(sealed) {
            Ok(key) => fields.insert(field.to_owned(), Value::String(key)),
            Err(_) => fields.insert(unreadable_name(field), Value::Bool(true)),
        };
    }
    Some(settings)
}

/// O texto a gravar, com as chaves cifradas. A chave marcada como ilegível
/// mantém o criptograma de `stored`, o texto gravado até agora.
///
/// # Errors
///
/// Falha ao cifrar ou ao serializar. Nada foi gravado.
pub fn seal(mut settings: Value, stored: Option<&str>) -> AppResult<String> {
    let stored = stored.and_then(parse);
    for (name, field) in KEYS {
        let Some(fields) = parent_mut(&mut settings, name) else {
            continue;
        };
        let key = text(fields, field);
        fields.remove(field);
        let unreadable = fields.remove(&unreadable_name(field)) == Some(Value::Bool(true));
        let sealed = match key {
            Some(key) => Some(crypto::encrypt(&key)?),
            None if unreadable => stored
                .as_ref()
                .and_then(|stored| parent(stored, name))
                .and_then(|fields| text(fields, &sealed_name(field))),
            None => None,
        };
        if let Some(sealed) = sealed {
            fields.insert(sealed_name(field), Value::String(sealed));
        }
    }
    serde_json::to_string(&settings).map_err(|error| AppError::Internal(error.into()))
}

fn has_plain_key(stored: &str) -> bool {
    parse(stored).is_some_and(|settings| {
        KEYS.iter().any(|(name, field)| {
            parent(&settings, *name).is_some_and(|fields| text(fields, field).is_some())
        })
    })
}

/// Quantas chaves gravadas a `ENCRYPTION_KEY` deste processo não abre.
///
/// # Errors
///
/// Erro do banco.
pub async fn count_unreadable<C: ConnectionTrait>(db: &C) -> AppResult<usize> {
    let Some(settings) = stored_text(db).await?.as_deref().and_then(open) else {
        return Ok(0);
    };
    Ok(KEYS
        .iter()
        .filter(|(name, field)| {
            parent(&settings, *name)
                .is_some_and(|fields| fields.contains_key(&unreadable_name(field)))
        })
        .count())
}

/// Cifra no lugar as chaves gravadas em claro. Devolve se havia alguma.
///
/// Pode rodar a qualquer hora e quantas vezes for: é um `UPDATE` só, que não
/// muda nada se outra gravação chegou antes — o que está no banco é sempre a
/// chave em claro ou a cifrada, nunca nenhuma das duas.
///
/// # Errors
///
/// Falha ao cifrar ou erro do banco. O valor gravado fica como estava.
pub async fn seal_stored<C: ConnectionTrait>(db: &C) -> AppResult<bool> {
    let Some(stored) = stored_text(db).await? else {
        return Ok(false);
    };
    if !has_plain_key(&stored) {
        return Ok(false);
    }
    let Some(settings) = open(&stored) else {
        return Ok(false);
    };
    let sealed = seal(settings, Some(&stored))?;
    let update = Query::update()
        .table(Alias::new("system_settings"))
        .value(Alias::new("value"), sealed)
        .and_where(Expr::col(Alias::new("key")).eq(STORAGE_KEY))
        .and_where(Expr::col(Alias::new("value")).eq(stored))
        .to_owned();
    Ok(db.execute(&update).await?.rows_affected() > 0)
}

/// Só a coluna lida: a migration roda antes de qualquer coluna futura da tabela.
async fn stored_text<C: ConnectionTrait>(db: &C) -> AppResult<Option<String>> {
    let select = Query::select()
        .column(Alias::new("value"))
        .from(Alias::new("system_settings"))
        .and_where(Expr::col(Alias::new("key")).eq(STORAGE_KEY))
        .to_owned();
    Ok(match db.query_one(&select).await? {
        Some(row) => row.try_get("", "value")?,
        None => None,
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn foreign() -> String {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode([7_u8; 64])
    }

    #[test]
    fn a_chave_vai_cifrada_e_volta_em_claro() {
        let settings = json!({
            "enabled": true,
            "opencodeApiKey": "sk-oc",
            "openrouterApiKey": null,
            "decider": { "model": "m", "apiKey": "sk-dec" }
        });
        let stored = seal(settings, None).unwrap();
        assert!(!stored.contains("sk-oc") && !stored.contains("sk-dec"));

        let opened = open(&stored).unwrap();
        assert_eq!(opened["opencodeApiKey"], "sk-oc");
        assert_eq!(opened["decider"]["apiKey"], "sk-dec");
        assert_eq!(opened["decider"]["model"], "m");
        assert!(opened.get("openrouterApiKey").is_none());
        assert!(!has_plain_key(&stored));
    }

    #[test]
    fn chave_em_claro_de_antes_e_lida_inclusive_com_o_nome_antigo_do_decisor() {
        let antiga = r#"{"openrouterApiKey":"sk-or","laya":{"apiKey":"sk-laya"}}"#;
        assert!(has_plain_key(antiga));
        let opened = open(antiga).unwrap();
        assert_eq!(opened["openrouterApiKey"], "sk-or");
        assert_eq!(opened["decider"]["apiKey"], "sk-laya");
        assert!(opened.get("laya").is_none());
    }

    #[test]
    fn chave_de_outra_encryption_key_e_marcada_e_o_criptograma_sobrevive() {
        let stored = json!({ "enabled": true, "opencodeApiKeyEncrypted": foreign() }).to_string();
        let opened = open(&stored).unwrap();
        assert_eq!(opened["enabled"], true, "o resto continua valendo");
        assert_eq!(opened["opencodeApiKeyUnreadable"], true);
        assert!(opened.get("opencodeApiKey").is_none());

        let kept: Value = serde_json::from_str(&seal(opened, Some(&stored)).unwrap()).unwrap();
        assert_eq!(kept["opencodeApiKeyEncrypted"], foreign());
        assert!(kept.get("opencodeApiKeyUnreadable").is_none());

        // Digitada de novo, a nova substitui a ilegível.
        let trocada = seal(json!({ "opencodeApiKey": "nova" }), Some(&stored)).unwrap();
        assert_eq!(open(&trocada).unwrap()["opencodeApiKey"], "nova");
        // Removida de propósito, sai do banco.
        let removida = seal(json!({ "opencodeApiKey": "" }), Some(&stored)).unwrap();
        assert_eq!(removida, "{}");
    }

    #[test]
    fn texto_que_nao_e_configuracao_nao_derruba() {
        assert!(open("{nada").is_none());
        assert!(open("[]").is_none());
        assert!(!has_plain_key("{nada"));
    }
}
