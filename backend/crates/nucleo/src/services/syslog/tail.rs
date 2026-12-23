//! O filtro do live tail: o que uma conexão de `/api/logs/stream` recebe.
//!
//! Espelha o da consulta ([`super::repository`]) — dispositivo, severidade,
//! texto e categoria —, para o tempo real não mostrar o que a tabela filtrada
//! esconderia.

use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

use sea_orm::DatabaseConnection;

use super::{search::plain_words, template::parse_hash_hex, templates};
use crate::dtos::logs::{LogEntry, LogStreamQuery};

/// Por quanto tempo a categoria de um padrão vale sem reconsultar o banco: ela
/// muda quando o operador corrige ou o Decisor responde.
const CATEGORY_TTL: Duration = Duration::from_secs(30);

/// Teto de padrões lembrados por conexão.
const MAX_PATTERNS: usize = 4_096;

/// O filtro de uma conexão, com as categorias que ela já consultou.
pub struct TailFilter {
    device_id: Option<i64>,
    severity: Option<i16>,
    search: Option<String>,
    category: Option<String>,
    patterns: HashMap<i64, (bool, Instant)>,
}

fn filled(value: Option<String>) -> Option<String> {
    value
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
}

/// A mensagem casa com a busca (já em minúsculas)? A frase em qualquer lugar,
/// como no `LIKE` da tabela, ou todas as palavras em qualquer ordem, a última
/// por prefixo, como no índice de texto.
fn mentions(message: &str, search: &str) -> bool {
    let message = message.to_lowercase();
    if message.contains(search) {
        return true;
    }
    let Some(words) = plain_words(search) else {
        return false;
    };
    let tokens: HashSet<&str> = message
        .split(|c: char| !c.is_alphanumeric())
        .filter(|token| !token.is_empty())
        .collect();
    words.split_last().is_some_and(|(last, others)| {
        others.iter().all(|word| tokens.contains(word))
            && tokens.iter().any(|token| token.starts_with(*last))
    })
}

impl TailFilter {
    #[must_use]
    pub fn new(query: LogStreamQuery) -> Self {
        Self {
            device_id: query.device_id,
            severity: query.severity,
            search: filled(query.q).map(|text| text.to_lowercase()),
            category: filled(query.category),
            patterns: HashMap::new(),
        }
    }

    /// A linha passa por tudo que se decide sem ir ao banco?
    #[must_use]
    pub fn matches(&self, entry: &LogEntry) -> bool {
        if self.device_id.is_some() && entry.device_id != self.device_id {
            return false;
        }
        // Linha sem severidade não é escondida por um filtro de severidade:
        // ela sumiria da tela sem o operador entender por quê.
        if let (Some(limit), Some(current)) = (self.severity, entry.severity) {
            if current > limit {
                return false;
            }
        }
        self.search
            .as_ref()
            .is_none_or(|text| mentions(&entry.message, text))
    }

    /// A linha vai para esta conexão? A categoria mora em `log_templates` e só
    /// é consultada quando a tela filtra por ela.
    pub async fn admits(&mut self, logs: &DatabaseConnection, entry: &LogEntry) -> bool {
        if !self.matches(entry) {
            return false;
        }
        let Some(wanted) = self.category.clone() else {
            return true;
        };
        let Some(hash) = entry.template_hash.as_deref().and_then(parse_hash_hex) else {
            return false;
        };
        if let Some((fits, checked_at)) = self.patterns.get(&hash) {
            if checked_at.elapsed() < CATEGORY_TTL {
                return *fits;
            }
        }
        let fits = match templates::infos_for(logs, HashSet::from([hash])).await {
            Ok(infos) => infos
                .iter()
                .any(|info| info.category.as_deref() == Some(wanted.as_str())),
            Err(error) => {
                tracing::debug!(%error, "live tail: categoria do padrão indisponível");
                return false;
            }
        };
        if self.patterns.len() >= MAX_PATTERNS {
            self.patterns.clear();
        }
        self.patterns.insert(hash, (fits, Instant::now()));
        fits
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        models::logs::log_templates,
        services::syslog::{db, template::hash_hex},
    };
    use sea_orm::{ActiveModelTrait, ActiveValue::Set};
    use serial_test::serial;

    fn entry(device_id: Option<i64>, severity: Option<i16>) -> LogEntry {
        LogEntry {
            id: 1,
            device_id,
            device_name: None,
            source_ip: "10.0.0.1".into(),
            received_at: "2026-08-15T12:00:00Z".into(),
            device_time: None,
            facility: None,
            severity,
            severity_label: None,
            hostname: None,
            app_name: None,
            pid: None,
            topics: Vec::new(),
            message: "Interface ether1 LINK down".into(),
            template_hash: None,
        }
    }

    fn filter(query: LogStreamQuery) -> TailFilter {
        TailFilter::new(query)
    }

    #[test]
    fn sem_filtro_tudo_passa_no_tail() {
        let sem = filter(LogStreamQuery::default());
        assert!(sem.matches(&entry(None, None)));
        assert!(sem.matches(&entry(Some(7), Some(6))));
    }

    #[test]
    fn o_tail_respeita_o_dispositivo() {
        let por_dispositivo = filter(LogStreamQuery {
            device_id: Some(7),
            ..LogStreamQuery::default()
        });
        assert!(por_dispositivo.matches(&entry(Some(7), None)));
        assert!(!por_dispositivo.matches(&entry(Some(8), None)));
        assert!(!por_dispositivo.matches(&entry(None, None)));
    }

    #[test]
    fn o_tail_filtra_severidade_do_nivel_para_baixo() {
        let erros = filter(LogStreamQuery {
            severity: Some(3),
            ..LogStreamQuery::default()
        });
        assert!(erros.matches(&entry(None, Some(2))), "crítico");
        assert!(erros.matches(&entry(None, Some(3))), "erro");
        assert!(!erros.matches(&entry(None, Some(6))), "info");
        // Sem severidade não é escondido: sumiria sem explicação.
        assert!(erros.matches(&entry(None, None)));
    }

    #[test]
    fn o_tail_respeita_a_busca_sem_distinguir_caixa() {
        let busca = |texto: &str| {
            filter(LogStreamQuery {
                q: Some(texto.into()),
                ..LogStreamQuery::default()
            })
        };
        assert!(busca(" link ").matches(&entry(None, None)));
        assert!(!busca("pppoe").matches(&entry(None, None)));
        assert!(busca("   ").matches(&entry(None, None)), "vazio não filtra");
    }

    #[test]
    fn o_tail_aceita_as_palavras_em_qualquer_ordem_como_a_tabela() {
        // A mensagem é "Interface ether1 LINK down".
        let casa = |texto: &str| {
            filter(LogStreamQuery {
                q: Some(texto.into()),
                ..LogStreamQuery::default()
            })
            .matches(&entry(None, None))
        };
        assert!(casa("link ether1"));
        assert!(casa("down Interf"), "a última palavra vale por prefixo");
        assert!(!casa("interf down"), "só a última");
        assert!(!casa("link ether2"), "todas precisam estar na mensagem");
        // Com pontuação vale só a frase.
        assert!(!casa("link, ether1"));
    }

    #[tokio::test]
    #[serial]
    async fn o_tail_respeita_a_categoria_do_padrao() {
        std::env::remove_var("SYSLOG_DB_URL");
        let logs = db::connect("sqlite::memory:").await.expect("banco").0;
        for (hash, category) in [(1_i64, "link_change"), (2, "dhcp")] {
            log_templates::ActiveModel {
                template_hash: Set(hash),
                template: Set("x".into()),
                example: Set("x".into()),
                category: Set(Some(category.into())),
                first_seen_at: Set(chrono::Utc::now().into()),
                ..Default::default()
            }
            .insert(&logs)
            .await
            .expect("padrão");
        }
        let mut enlace = filter(LogStreamQuery {
            category: Some("link_change".into()),
            ..LogStreamQuery::default()
        });
        let com_hash = |hash: i64| LogEntry {
            template_hash: Some(hash_hex(hash)),
            ..entry(None, None)
        };
        assert!(enlace.admits(&logs, &com_hash(1)).await);
        assert!(!enlace.admits(&logs, &com_hash(2)).await);
        assert!(!enlace.admits(&logs, &com_hash(3)).await, "sem padrão");
        assert!(!enlace.admits(&logs, &entry(None, None)).await);
    }
}
