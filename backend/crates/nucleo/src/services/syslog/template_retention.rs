//! Retenção dos padrões de log (`log_templates`) que pararam de aparecer.
//!
//! O padrão só guarda quando apareceu pela **primeira** vez, e a linha que o
//! usou sai do banco em poucos dias. Por isso a purga anota, a cada passada, o
//! último dia em que cada padrão apareceu, lendo só as linhas que chegaram
//! desde a passada anterior — e roda **antes** da purga das linhas. As
//! anotações moram em `system_settings` ([`SIGHTINGS_KEY`]).
//!
//! Padrão sem anotação nem linha recente começa a contar hoje: sem prova de
//! que parou há tempo, não se apaga.
//!
//! **O que nunca é apagado**, por mais antigo que seja:
//!
//! - o que uma pessoa classificou ou confirmou (`user_category`);
//! - o que casa com alguma regra de alerta de log, ligada ou não — ou **pode**
//!   casar: o banco guarda só o começo de uma linha comprida e um exemplo dos
//!   números ([`may_use`]). Na dúvida, fica.
//!
//! O palpite automático do Decisor não segura o padrão: quase todos têm um, e
//! ele é refeito se o padrão voltar.

use std::{
    collections::{BTreeMap, HashMap},
    sync::{LazyLock, Weak},
};

use async_trait::async_trait;
use chrono::{DateTime, Duration, NaiveDate, Utc};
use loco_rs::app::SharedStore;
use netmonitor_core::{areas::Area, routines::RetentionJob};
use regex::Regex;
use sea_orm::{
    prelude::DateTimeWithTimeZone, ColumnTrait, Condition, DatabaseConnection, EntityTrait,
    QueryFilter, QuerySelect,
};
use serde::{Deserialize, Serialize};

use super::{
    categorizer::TemplateCatalog,
    matcher::{PatternRule, RULE_TYPE},
    retention::LOGS_RETENTION,
    template::{hash_hex, parse_hash_hex},
    LogsDb, SyslogService,
};
use crate::{
    models::{
        alert_rules,
        logs::{device_logs, log_templates},
        system_settings,
    },
    services::{
        maintenance::{
            data_pruner::BATCH_PAUSE,
            history_retention::{days_to_apply, Cleanup, Pick},
        },
        shared::errors::{AppError, AppResult},
    },
};

/// Chave das anotações em `system_settings`.
pub const SIGHTINGS_KEY: &str = "syslog.template_sightings";

/// Releitura do fim da passada anterior: a linha é gravada em lote, um pouco
/// depois de recebida.
const OVERLAP_MINUTES: i64 = 60;

/// Hashes por consulta: folgado para o limite de parâmetros do SQLite.
const CHUNK: usize = 500;

/// O último dia em que cada padrão apareceu.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Sightings {
    /// Até onde as linhas de log já foram lidas.
    checked_until: Option<DateTime<Utc>>,
    /// Pelo hash em hexadecimal, como na API.
    last_seen: BTreeMap<String, NaiveDate>,
}

impl Sightings {
    async fn load(db: &DatabaseConnection) -> AppResult<Self> {
        Ok(system_settings::Model::get(db, SIGHTINGS_KEY)
            .await?
            .and_then(|row| row.value)
            .and_then(|value| serde_json::from_str(&value).ok())
            .unwrap_or_default())
    }

    async fn save(&self, db: &DatabaseConnection) -> AppResult<()> {
        let value = serde_json::to_string(self)
            .map_err(|error| AppError::Internal(anyhow::Error::new(error)))?;
        system_settings::Model::set(db, SIGHTINGS_KEY, Some(value)).await?;
        Ok(())
    }

    /// Junta o que esta passada viu.
    ///
    /// `known` são os padrões que podem envelhecer e o dia em que nasceram;
    /// `seen`, o último dia de cada padrão nas linhas lidas agora. `blind`: as
    /// linhas entre as duas passadas podem já ter saído do banco, e quem não
    /// apareceu recomeça a contagem.
    fn advance(
        &self,
        known: &[(i64, NaiveDate)],
        seen: &HashMap<i64, NaiveDate>,
        blind: bool,
        now: DateTime<Utc>,
    ) -> Self {
        let today = now.date_naive();
        let last_seen = known
            .iter()
            .map(|(hash, born)| {
                let key = hash_hex(*hash);
                let remembered = self.last_seen.get(&key).copied().filter(|_| !blind);
                let last = remembered
                    .max(seen.get(hash).copied())
                    .map_or(today, |day| day.max(*born));
                (key, last)
            })
            .collect();
        Self {
            checked_until: Some(now),
            last_seen,
        }
    }

    /// Os padrões que não aparecem desde antes de `cutoff`.
    fn silent_since(&self, cutoff: NaiveDate) -> Vec<i64> {
        self.last_seen
            .iter()
            .filter(|(_, last)| **last < cutoff)
            .filter_map(|(key, _)| parse_hash_hex(key))
            .collect()
    }
}

/// O que uma pessoa classificou ou confirmou não envelhece.
fn unclaimed() -> Condition {
    Condition::all()
        .add(log_templates::Column::UserCategory.is_null())
        .add(log_templates::Column::ConfirmedAt.is_null())
}

/// Os padrões que podem envelhecer e o dia em que cada um apareceu.
async fn known_templates(logs: &DatabaseConnection) -> AppResult<Vec<(i64, NaiveDate)>> {
    let rows: Vec<(i64, DateTimeWithTimeZone)> = log_templates::Entity::find()
        .select_only()
        .column(log_templates::Column::TemplateHash)
        .column(log_templates::Column::FirstSeenAt)
        .filter(unclaimed())
        .into_tuple()
        .all(logs)
        .await?;
    Ok(rows
        .into_iter()
        .map(|(hash, first)| (hash, first.with_timezone(&Utc).date_naive()))
        .collect())
}

/// O último dia de cada padrão nas linhas recebidas desde `since` (todas,
/// quando `None`).
async fn seen_since(
    logs: &DatabaseConnection,
    since: Option<DateTime<Utc>>,
) -> AppResult<HashMap<i64, NaiveDate>> {
    let mut query = device_logs::Entity::find()
        .select_only()
        .column(device_logs::Column::TemplateHash)
        .column_as(device_logs::Column::ReceivedAt.max(), "last_seen")
        .filter(device_logs::Column::TemplateHash.is_not_null())
        .group_by(device_logs::Column::TemplateHash);
    if let Some(since) = since {
        query = query.filter(device_logs::Column::ReceivedAt.gte(since));
    }
    let rows: Vec<(i64, DateTimeWithTimeZone)> = query.into_tuple().all(logs).await?;
    Ok(rows
        .into_iter()
        .map(|(hash, last)| (hash, last.with_timezone(&Utc).date_naive()))
        .collect())
}

/// O pedaço da linha que não foi guardado termina assim.
const CUT: char = '…';

/// A expressão com os números trocados por "qualquer número": o exemplo guarda
/// os de **uma** linha, e a regra pode procurar os de outra. `None` quando não
/// dá para trocar com segurança.
fn any_number(pattern: &str) -> Option<Regex> {
    static HEX_PAIR: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new("[0-9A-Fa-f]{2}[:-][0-9A-Fa-f]{2}").ok());
    // MAC: as letras também variam.
    if HEX_PAIR.as_ref()?.is_match(pattern) {
        return None;
    }
    let mut out = String::with_capacity(pattern.len());
    let mut chars = pattern.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                out.push(c);
                out.extend(chars.next());
            }
            // Repetição (`{2,}`): os números dela não são texto.
            '{' => {
                out.push(c);
                for inner in chars.by_ref() {
                    out.push(inner);
                    if inner == '}' {
                        break;
                    }
                }
            }
            '[' => {
                let mut class = String::from(c);
                for inner in chars.by_ref() {
                    class.push(inner);
                    if inner == ']' {
                        break;
                    }
                }
                if class.contains(|c: char| c.is_ascii_digit()) {
                    out.push('.');
                } else {
                    out.push_str(&class);
                }
            }
            c if c.is_ascii_digit() => {
                while chars.next_if(char::is_ascii_digit).is_some() {}
                out.push_str("[0-9]+");
            }
            c => out.push(c),
        }
    }
    Regex::new(&out).ok()
}

/// A regra usa este padrão, ou não dá para garantir que não usa?
fn may_use(rule: &Regex, template: &str, example: &str) -> bool {
    if template.ends_with(CUT) || example.ends_with(CUT) {
        return true;
    }
    let matches = |regex: &Regex| regex.is_match(example) || regex.is_match(template);
    matches(rule)
        || (template.contains('#')
            && any_number(rule.as_str()).is_none_or(|relaxed| matches(&relaxed)))
}

/// Tira da lista os padrões que alguma regra de log procura.
async fn without_alert_rules(
    db: &DatabaseConnection,
    logs: &DatabaseConnection,
    silent: Vec<i64>,
) -> AppResult<Vec<i64>> {
    let rules: Vec<PatternRule> = alert_rules::Entity::find()
        .filter(alert_rules::Column::Type.eq(RULE_TYPE))
        .all(db)
        .await?
        .iter()
        .filter_map(PatternRule::from_rule)
        .collect();
    if rules.is_empty() {
        return Ok(silent);
    }
    let mut free = Vec::with_capacity(silent.len());
    for chunk in silent.chunks(CHUNK) {
        let rows: Vec<(i64, String, String)> = log_templates::Entity::find()
            .select_only()
            .column(log_templates::Column::TemplateHash)
            .column(log_templates::Column::Template)
            .column(log_templates::Column::Example)
            .filter(log_templates::Column::TemplateHash.is_in(chunk.iter().copied()))
            .into_tuple()
            .all(logs)
            .await?;
        free.extend(
            rows.into_iter()
                .filter(|(_, template, example)| {
                    !rules
                        .iter()
                        .any(|rule| may_use(&rule.regex, template, example))
                })
                .map(|(hash, _, _)| hash),
        );
    }
    Ok(free)
}

/// Quantos padrões uma limpeza em `at` apagaria, pelo que já foi anotado.
///
/// # Errors
///
/// Erro de um dos bancos.
pub async fn expired_count(
    db: &DatabaseConnection,
    logs: &DatabaseConnection,
    at: DateTime<Utc>,
    days: i64,
) -> AppResult<u64> {
    let silent = Sightings::load(db)
        .await?
        .silent_since((at - Duration::days(days)).date_naive());
    Ok(without_alert_rules(db, logs, silent).await?.len() as u64)
}

/// Anota o que apareceu e, passada a carência, apaga o que está calado há mais
/// tempo que o prazo. O `catalog` esquece os apagados: se um deles voltar a
/// aparecer, é gravado de novo.
///
/// # Errors
///
/// Prazo ilegível, ou erro de um dos bancos.
pub async fn prune(
    db: &DatabaseConnection,
    logs: &DatabaseConnection,
    catalog: Option<&TemplateCatalog>,
    now: DateTime<Utc>,
) -> AppResult<u64> {
    let previous = Sightings::load(db).await?;
    // Parada mais longa que a guarda das linhas: o que apareceu nesse meio
    // tempo pode ter saído do banco sem ninguém anotar.
    let blind = previous
        .checked_until
        .is_none_or(|at| now - at > Duration::days(LOGS_RETENTION.days()));
    let since = previous
        .checked_until
        .filter(|_| !blind)
        .map(|at| at - Duration::minutes(OVERLAP_MINUTES));

    let known = known_templates(logs).await?;
    let seen = seen_since(logs, since).await?;
    let current = previous.advance(&known, &seen, blind, now);
    current.save(db).await?;

    let pick: Pick = |days| days.log_templates_days;
    let Some(days) = days_to_apply(db, now, pick).await? else {
        return Ok(0);
    };
    let silent = current.silent_since((now - Duration::days(days)).date_naive());
    if silent.is_empty() {
        return Ok(0);
    }
    let expired = without_alert_rules(db, logs, silent).await?;
    let cleanup = Cleanup {
        now,
        pick,
        days,
        settings: Some(db),
    };
    let mut deleted = 0;
    for (index, chunk) in expired.chunks(CHUNK).enumerate() {
        if index > 0 {
            tokio::time::sleep(BATCH_PAUSE).await;
        }
        // A condição vai de novo: alguém pode ter confirmado o padrão agora.
        deleted += cleanup
            .delete::<log_templates::Entity, _>(
                logs,
                log_templates::Column::TemplateHash,
                unclaimed().add(log_templates::Column::TemplateHash.is_in(chunk.iter().copied())),
                |hashes| {
                    if let Some(catalog) = catalog {
                        catalog.forget(hashes);
                    }
                },
            )
            .await?;
    }
    Ok(deleted)
}

/// A retenção no registro da purga. O banco de logs abre depois do registro;
/// a referência é fraca porque esta retenção mora no próprio `shared_store`.
pub struct LogTemplateRetention(Weak<SharedStore>);

impl LogTemplateRetention {
    #[must_use]
    pub const fn new(store: Weak<SharedStore>) -> Self {
        Self(store)
    }
}

#[async_trait]
impl RetentionJob for LogTemplateRetention {
    fn name(&self) -> &'static str {
        "padroes_de_log"
    }

    fn area(&self) -> Area {
        Area::Core
    }

    async fn prune(&self, db: &DatabaseConnection, now: DateTime<Utc>) -> AppResult<u64> {
        // Sem banco de logs não há o que envelhecer.
        let Some(store) = self.0.upgrade() else {
            return Ok(0);
        };
        let Some(logs) = store.get::<LogsDb>() else {
            return Ok(0);
        };
        let catalog = store
            .get::<SyslogService>()
            .and_then(|service| service.templates.upgrade());
        prune(db, logs.connection(), catalog.as_deref(), now).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(text: &str) -> NaiveDate {
        text.parse().unwrap()
    }

    fn at(text: &str) -> DateTime<Utc> {
        format!("{text}T12:00:00Z").parse().unwrap()
    }

    #[test]
    fn padrao_sem_anotacao_comeca_a_contar_hoje() {
        let known = [(1, day("2026-01-01"))];
        let first = Sightings::default().advance(&known, &HashMap::new(), true, at("2026-12-23"));
        assert_eq!(first.last_seen[&hash_hex(1)], day("2026-12-23"));
        assert!(first.silent_since(day("2026-08-25")).is_empty());
    }

    #[test]
    fn calado_mantem_o_dia_e_o_que_volta_a_aparecer_recomeca() {
        let known = [(1, day("2026-01-01")), (2, day("2026-01-01"))];
        let before = Sightings {
            checked_until: Some(at("2026-12-22")),
            last_seen: BTreeMap::from([
                (hash_hex(1), day("2026-03-01")),
                (hash_hex(2), day("2026-03-01")),
                // Já apagado: sai das anotações.
                (hash_hex(3), day("2026-03-01")),
            ]),
        };
        let seen = HashMap::from([(2, day("2026-12-23"))]);
        let after = before.advance(&known, &seen, false, at("2026-12-23"));
        assert_eq!(after.last_seen.len(), 2);
        assert_eq!(after.silent_since(day("2026-08-25")), vec![1]);
        // O dia do corte ainda está no prazo.
        assert!(after.silent_since(day("2026-03-01")).is_empty());
    }

    #[test]
    fn purga_parada_por_muito_tempo_nao_condena_ninguem() {
        let known = [(1, day("2026-01-01"))];
        let before = Sightings {
            checked_until: Some(at("2026-10-01")),
            last_seen: BTreeMap::from([(hash_hex(1), day("2026-03-01"))]),
        };
        let after = before.advance(&known, &HashMap::new(), true, at("2026-12-23"));
        assert_eq!(after.last_seen[&hash_hex(1)], day("2026-12-23"));
    }

    #[test]
    fn regra_protege_o_que_usa_e_o_que_pode_usar() {
        let uses = |rule: &str, template: &str, example: &str| {
            may_use(&Regex::new(rule).unwrap(), template, example)
        };
        // A linha foi cortada: a regra pode procurar o que ficou de fora.
        assert!(uses("disk failure", "kernel: #…", "kernel: 1"));
        assert!(uses("disk failure", "kernel panic", "kernel panic…"));
        // O exemplo guardou outro número que o procurado.
        let template = "login failure from # via ssh";
        let example = "login failure from 10.0.0.9 via ssh";
        assert!(uses(r"from 192\.168\.1\.5 ", template, example));
        assert!(uses("from [2-5]", template, example));
        assert!(uses("from AA:BB", template, example));
        // Com certeza é outro assunto: pode sair.
        assert!(!uses("link down 2 times", template, example));
        assert!(!uses("(?i)LINK down", template, example));
        assert!(!uses("port 5", "fan stopped", "fan stopped"));
    }
}
