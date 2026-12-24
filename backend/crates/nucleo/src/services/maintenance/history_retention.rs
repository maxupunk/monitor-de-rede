//! Os prazos de histórico que o administrador ajusta na tela (Configurações ›
//! Sistema): o histórico por hora dos monitores e os padrões de log que
//! pararam de aparecer.
//!
//! Os outros prazos da purga vêm do ambiente ([`super::data_pruner`]); estes
//! moram em `system_settings`, e a purga os lê a cada passada. Cada tabela tem
//! o seu [`RetentionJob`]: o do histórico por hora fica aqui, o dos padrões de
//! log em [`crate::services::syslog::template_retention`].
//!
//! **Nada sai nos primeiros [`GRACE_DAYS`] dias** depois que esta versão roda
//! pela primeira vez, nem depois de uma restauração: a tela diz quando a
//! limpeza começa e quanto vai sair, a tempo de aumentar o prazo.

use std::sync::{Arc, Weak};

use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};
use loco_rs::app::{AppContext, SharedStore};
use netmonitor_core::{areas::Area, routines::RetentionJob};
use sea_orm::{
    ColumnTrait, Condition, ConnectionTrait, DatabaseConnection, EntityTrait, PaginatorTrait,
    QueryFilter, QuerySelect,
};
use serde::{Deserialize, Serialize};

use super::data_pruner::{BATCH_PAUSE, DELETE_BATCH_SIZE};
use crate::{
    models::{_entities::monitor_results_hourly, system_settings},
    services::{
        alerts::baseline,
        monitoring::heatmap,
        shared::{
            errors::{AppError, AppResult},
            transaction::begin_write,
        },
        syslog::{
            retention::LOGS_RETENTION,
            template_retention::{self, LogTemplateRetention},
            LogsDb,
        },
    },
};

/// Chave em `system_settings`.
pub const STORAGE_KEY: &str = "history_retention";

/// Quando a contagem da carência começou. Chave à parte: mudar o prazo não mexe
/// nela.
pub const GRACE_KEY: &str = "history_retention.grace";
pub const GRACE_DAYS: i64 = 7;

pub const DEFAULT_DAYS: i64 = 120;
pub const MAX_DAYS: i64 = 3_650;

/// Um mês de disponibilidade (`GET /api/monitors/{id}/uptime` vai até 720 h) e
/// de mapa de calor, mais o dia que está saindo da janela.
const MIN_MONITOR_HOURLY_DAYS: i64 = heatmap::MAX_DAYS + 1;
const MIN_LOG_TEMPLATES_DAYS: i64 = 30;

/// Os prazos em vigor, em dias.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryRetention {
    pub monitor_hourly_days: i64,
    pub log_templates_days: i64,
}

impl Default for HistoryRetention {
    fn default() -> Self {
        Self {
            monitor_hourly_days: DEFAULT_DAYS,
            log_templates_days: DEFAULT_DAYS,
        }
    }
}

/// O menor prazo que não quebra quem lê cada tabela.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Minimums {
    pub monitor_hourly_days: i64,
    pub log_templates_days: i64,
}

impl Minimums {
    /// `baseline_days`: a janela da baseline dos alertas. `log_days`: por
    /// quanto tempo a linha de log fica; o padrão dela precisa durar igual, ou
    /// a linha perderia a categoria na tela.
    #[must_use]
    pub fn of(baseline_days: i64, log_days: i64) -> Self {
        Self {
            monitor_hourly_days: MIN_MONITOR_HOURLY_DAYS
                .max(baseline_days.saturating_add(1))
                .min(MAX_DAYS),
            log_templates_days: MIN_LOG_TEMPLATES_DAYS.max(log_days).min(MAX_DAYS),
        }
    }

    /// Os desta instalação.
    #[must_use]
    pub fn current() -> Self {
        Self::of(baseline::window_days(), LOGS_RETENTION.days())
    }
}

/// Quanto a primeira limpeza vai apagar, enquanto a carência não acaba.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingCleanup {
    pub starts_at: DateTime<Utc>,
    pub monitor_hourly_rows: u64,
    pub log_templates: u64,
}

/// O que a tela precisa: os prazos, os limites e a limpeza que vem aí.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryRetentionView {
    #[serde(flatten)]
    pub days: HistoryRetention,
    pub default_days: i64,
    pub min_monitor_hourly_days: i64,
    pub min_log_templates_days: i64,
    pub max_days: i64,
    /// O prazo gravado não pôde ser lido: a limpeza está parada até alguém
    /// salvar de novo, e `days` traz só o padrão.
    pub unreadable: bool,
    /// Presente só durante a carência.
    pub cleanup: Option<PendingCleanup>,
}

impl HistoryRetentionView {
    fn new(
        stored: Option<HistoryRetention>,
        minimums: Minimums,
        cleanup: Option<PendingCleanup>,
    ) -> Self {
        Self {
            days: stored.unwrap_or_else(|| clamped(HistoryRetention::default(), minimums)),
            unreadable: stored.is_none(),
            cleanup,
            default_days: DEFAULT_DAYS,
            min_monitor_hourly_days: minimums.monitor_hourly_days,
            min_log_templates_days: minimums.log_templates_days,
            max_days: MAX_DAYS,
        }
    }
}

/// O gravado fora do limite volta para dentro dele: um prazo curto demais
/// apagaria o que os gráficos ainda leem.
fn clamped(days: HistoryRetention, minimums: Minimums) -> HistoryRetention {
    HistoryRetention {
        monitor_hourly_days: days
            .monitor_hourly_days
            .clamp(minimums.monitor_hourly_days, MAX_DAYS),
        log_templates_days: days
            .log_templates_days
            .clamp(minimums.log_templates_days, MAX_DAYS),
    }
}

fn check(value: i64, min: i64, what: &str) -> AppResult<()> {
    if (min..=MAX_DAYS).contains(&value) {
        Ok(())
    } else {
        Err(AppError::validation(format!(
            "{what} precisa ficar entre {min} e {MAX_DAYS} dias."
        )))
    }
}

async fn stored_text<C: ConnectionTrait>(db: &C, key: &str) -> AppResult<Option<String>> {
    Ok(system_settings::Model::get(db, key)
        .await?
        .and_then(|row| row.value))
}

/// O texto gravado vira prazos: ausente vale o padrão, ilegível é `None`.
fn parse(text: Option<&str>) -> Option<HistoryRetention> {
    text.map_or_else(
        || Some(HistoryRetention::default()),
        |text| serde_json::from_str(text).ok(),
    )
    .map(|days| clamped(days, Minimums::current()))
}

/// Os prazos em vigor; `None` quando o gravado não pode ser lido.
///
/// # Errors
///
/// Erro do banco.
pub async fn read<C: ConnectionTrait>(db: &C) -> AppResult<Option<HistoryRetention>> {
    Ok(parse(stored_text(db, STORAGE_KEY).await?.as_deref()))
}

/// Os prazos em vigor, para quem apaga: supor o padrão no lugar de um prazo
/// ilegível poderia apagar o que alguém mandou guardar.
///
/// # Errors
///
/// Prazo gravado ilegível, ou erro do banco.
pub async fn load<C: ConnectionTrait>(db: &C) -> AppResult<HistoryRetention> {
    read(db).await?.ok_or_else(|| {
        AppError::Internal(anyhow::anyhow!(
            "o prazo de guarda do histórico ({STORAGE_KEY}) está ilegível; nada é apagado até ele \
             ser salvo de novo em Configurações › Sistema"
        ))
    })
}

#[derive(Serialize, Deserialize)]
struct Grace {
    since: DateTime<Utc>,
}

/// O fim da carência que está gravada. Instante no futuro (relógio que estava
/// errado) não vale: seguraria a limpeza sem prazo.
fn parse_grace(text: Option<&str>, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let grace: Grace = serde_json::from_str(text?).ok()?;
    (grace.since <= now).then(|| grace.since + Duration::days(GRACE_DAYS))
}

async fn restart_grace<C: ConnectionTrait>(db: &C, now: DateTime<Utc>) -> AppResult<()> {
    let value = serde_json::to_string(&Grace { since: now })
        .map_err(|error| AppError::Internal(anyhow::Error::new(error)))?;
    system_settings::Model::set(db, GRACE_KEY, Some(value)).await?;
    Ok(())
}

/// Quando a limpeza pode começar. A primeira chamada desta versão começa a
/// carência.
async fn cleanup_start<C: ConnectionTrait>(db: &C, now: DateTime<Utc>) -> AppResult<DateTime<Utc>> {
    if let Some(start) = parse_grace(stored_text(db, GRACE_KEY).await?.as_deref(), now) {
        return Ok(start);
    }
    restart_grace(db, now).await?;
    Ok(now + Duration::days(GRACE_DAYS))
}

/// Qual dos dois prazos.
pub type Pick = fn(HistoryRetention) -> i64;

/// O prazo que a purga deve aplicar agora; `None` durante a carência.
///
/// # Errors
///
/// Prazo ilegível, ou erro do banco: a purga desiste da passada.
pub async fn days_to_apply<C: ConnectionTrait>(
    db: &C,
    now: DateTime<Utc>,
    pick: Pick,
) -> AppResult<Option<i64>> {
    let days = load(db).await?;
    Ok((now >= cleanup_start(db, now).await?).then(|| pick(days)))
}

/// Quanto a limpeza de uma tabela de outro banco espera pelos prazos: uma
/// restauração os segura enquanto espera justamente por essa tabela, e nenhum
/// dos dois bancos enxerga esse impasse.
const SETTINGS_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// O que uma limpeza apaga, e com que prazo isso foi decidido.
pub struct Cleanup<'a> {
    pub now: DateTime<Utc>,
    pub pick: Pick,
    pub days: i64,
    /// Onde estão os prazos, quando a tabela mora em outro banco.
    pub settings: Option<&'a DatabaseConnection>,
}

impl Cleanup<'_> {
    /// Apaga em lotes o que `filter` seleciona; `on_deleted` recebe os ids de
    /// cada lote confirmado.
    ///
    /// Cada lote relê o prazo **depois** de ler as linhas, na mesma transação.
    /// Uma restauração segura as tabelas até o fim dela: ou o lote termina
    /// antes, ou já vê a carência nova e para — nunca apaga o que ela trouxe.
    ///
    /// # Errors
    ///
    /// Erro do banco.
    pub async fn delete<E, F>(
        &self,
        db: &DatabaseConnection,
        id: E::Column,
        filter: Condition,
        mut on_deleted: F,
    ) -> AppResult<u64>
    where
        E: EntityTrait,
        F: FnMut(&[i64]) + Send,
    {
        let mut deleted = 0;
        loop {
            let txn = begin_write(db).await?;
            let ids: Vec<i64> = E::find()
                .select_only()
                .column(id)
                .filter(filter.clone())
                .limit(DELETE_BATCH_SIZE)
                .into_tuple()
                .all(&txn)
                .await?;
            if ids.is_empty() {
                return Ok(deleted);
            }
            let allowed = match self.settings {
                Some(settings) => {
                    let reading = days_to_apply(settings, self.now, self.pick);
                    match tokio::time::timeout(SETTINGS_WAIT, reading).await {
                        Ok(days) => days?,
                        // Fica para a próxima passada.
                        Err(_) => return Ok(deleted),
                    }
                }
                None => days_to_apply(&txn, self.now, self.pick).await?,
            };
            if allowed != Some(self.days) {
                return Ok(deleted);
            }
            deleted += E::delete_many()
                .filter(id.is_in(ids.iter().copied()))
                .exec(&txn)
                .await?
                .rows_affected;
            txn.commit().await?;
            on_deleted(&ids);
            if (ids.len() as u64) < DELETE_BATCH_SIZE {
                return Ok(deleted);
            }
            tokio::time::sleep(BATCH_PAUSE).await;
        }
    }
}

fn hourly_before(cutoff: DateTime<Utc>) -> Condition {
    Condition::all().add(monitor_results_hourly::Column::Bucket.lt(cutoff))
}

/// Os prazos como a tela os mostra, com a limpeza que vem aí.
///
/// # Errors
///
/// Erro do banco.
pub async fn view(ctx: &AppContext, now: DateTime<Utc>) -> AppResult<HistoryRetentionView> {
    let db = &ctx.db;
    let stored = read(db).await?;
    let starts_at = cleanup_start(db, now).await?;
    let cleanup = match stored {
        Some(days) if now < starts_at => {
            let log_templates = match LogsDb::from_context(ctx) {
                Ok(logs) => {
                    template_retention::expired_count(
                        db,
                        logs.connection(),
                        starts_at,
                        days.log_templates_days,
                    )
                    .await?
                }
                Err(_) => 0,
            };
            Some(PendingCleanup {
                starts_at,
                monitor_hourly_rows: monitor_results_hourly::Entity::find()
                    .filter(hourly_before(
                        starts_at - Duration::days(days.monitor_hourly_days),
                    ))
                    .count(db)
                    .await?,
                log_templates,
            })
        }
        _ => None,
    };
    Ok(HistoryRetentionView::new(
        stored,
        Minimums::current(),
        cleanup,
    ))
}

/// Os prazos de antes de uma restauração, que troca `system_settings` inteira.
pub struct BeforeRestore(Option<String>);

impl BeforeRestore {
    /// Lê os prazos antes de a restauração apagá-los.
    ///
    /// # Errors
    ///
    /// Erro do banco.
    pub async fn read<C: ConnectionTrait>(db: &C) -> AppResult<Self> {
        Ok(Self(stored_text(db, STORAGE_KEY).await?))
    }

    /// Depois de gravar o arquivo: fica o maior de cada prazo, e a carência
    /// recomeça. Devolve o aviso para quem restaurou, quando o prazo que valeu
    /// não é o do arquivo.
    ///
    /// # Errors
    ///
    /// Erro do banco.
    pub async fn settle<C: ConnectionTrait>(
        self,
        db: &C,
        now: DateTime<Utc>,
    ) -> AppResult<Option<String>> {
        restart_grace(db, now).await?;
        let from_file = read(db).await?;
        let Some(before) = parse(self.0.as_deref()) else {
            // O de antes já segurava a limpeza por estar ilegível: continua.
            system_settings::Model::set(db, STORAGE_KEY, self.0).await?;
            return Ok(Some(
                "O prazo de guarda do histórico está ilegível e nada será apagado até você \
                 salvá-lo de novo em Configurações › Sistema."
                    .to_owned(),
            ));
        };
        let kept = from_file.map_or(before, |file| HistoryRetention {
            monitor_hourly_days: before.monitor_hourly_days.max(file.monitor_hourly_days),
            log_templates_days: before.log_templates_days.max(file.log_templates_days),
        });
        save(db, kept).await?;
        Ok((from_file != Some(kept)).then(|| {
            format!(
                "Foram mantidos os maiores prazos de guarda do histórico, entre os de antes e os \
                 do backup: {} dias para o histórico por hora dos monitores e {} dias para os \
                 padrões de log.",
                kept.monitor_hourly_days, kept.log_templates_days
            )
        }))
    }
}

/// Confere e grava. A próxima purga já usa os prazos novos.
///
/// # Errors
///
/// `422` com o primeiro prazo fora do limite; erro do banco.
pub async fn save<C: ConnectionTrait>(
    db: &C,
    days: HistoryRetention,
) -> AppResult<HistoryRetention> {
    let minimums = Minimums::current();
    check(
        days.monitor_hourly_days,
        minimums.monitor_hourly_days,
        "O prazo do histórico por hora dos monitores",
    )?;
    check(
        days.log_templates_days,
        minimums.log_templates_days,
        "O prazo dos padrões de log",
    )?;
    let value = serde_json::to_string(&days)
        .map_err(|error| AppError::Internal(anyhow::Error::new(error)))?;
    system_settings::Model::set(db, STORAGE_KEY, Some(value)).await?;
    Ok(days)
}

/// Apaga o histórico por hora dos monitores que passou do prazo.
pub struct MonitorHourlyRetention;

#[async_trait]
impl RetentionJob for MonitorHourlyRetention {
    fn name(&self) -> &'static str {
        "historico_por_hora_dos_monitores"
    }

    fn area(&self) -> Area {
        Area::Core
    }

    async fn prune(&self, db: &DatabaseConnection, now: DateTime<Utc>) -> AppResult<u64> {
        let pick: Pick = |days| days.monitor_hourly_days;
        let Some(days) = days_to_apply(db, now, pick).await? else {
            return Ok(0);
        };
        Cleanup {
            now,
            pick,
            days,
            settings: None,
        }
        .delete::<monitor_results_hourly::Entity, _>(
            db,
            monitor_results_hourly::Column::Id,
            hourly_before(now - Duration::days(days)),
            |_| {},
        )
        .await
    }
}

/// As retenções do núcleo com prazo ajustável. O banco de logs é buscado a
/// cada passada no `store`, por referência fraca: as retenções moram nele.
#[must_use]
pub fn retention(store: Weak<SharedStore>) -> Vec<Arc<dyn RetentionJob>> {
    vec![
        Arc::new(MonitorHourlyRetention),
        Arc::new(LogTemplateRetention::new(store)),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_schema::{MigratorTrait, TestMigrator as Migrator};

    async fn database() -> DatabaseConnection {
        let db = sea_orm::Database::connect(
            sea_orm::ConnectOptions::new("sqlite::memory:".to_owned())
                .max_connections(1)
                .min_connections(1)
                .to_owned(),
        )
        .await
        .expect("banco");
        Migrator::up(&db, None).await.expect("migrations");
        db
    }

    #[test]
    fn o_minimo_cobre_quem_le_o_historico() {
        let padrao = Minimums::of(7, 7);
        assert_eq!(padrao.monitor_hourly_days, 31);
        assert_eq!(padrao.log_templates_days, 30);
        // Baseline mais longa e log guardado por mais tempo puxam o mínimo.
        let longo = Minimums::of(60, 90);
        assert_eq!(longo.monitor_hourly_days, 61);
        assert_eq!(longo.log_templates_days, 90);
        assert_eq!(Minimums::of(i64::MAX, 7).monitor_hourly_days, MAX_DAYS);
    }

    #[test]
    fn prazo_gravado_fora_do_limite_volta_para_dentro() {
        let days = clamped(
            HistoryRetention {
                monitor_hourly_days: 1,
                log_templates_days: 99_999,
            },
            Minimums::of(7, 7),
        );
        assert_eq!(days.monitor_hourly_days, 31);
        assert_eq!(days.log_templates_days, MAX_DAYS);
    }

    #[tokio::test]
    async fn sem_nada_gravado_valem_120_dias_e_o_prazo_curto_e_recusado() {
        let db = database().await;
        assert_eq!(load(&db).await.unwrap(), HistoryRetention::default());
        assert_eq!(HistoryRetention::default().monitor_hourly_days, 120);

        let curto = HistoryRetention {
            monitor_hourly_days: 7,
            ..HistoryRetention::default()
        };
        let error = save(&db, curto).await.expect_err("recusa");
        assert!(format!("{error:?}").contains("histórico por hora"));
        assert_eq!(load(&db).await.unwrap(), HistoryRetention::default());

        let novo = HistoryRetention {
            monitor_hourly_days: 365,
            log_templates_days: 200,
        };
        save(&db, novo).await.unwrap();
        assert_eq!(load(&db).await.unwrap(), novo);

        system_settings::Model::set(&db, STORAGE_KEY, Some("{quebrado".into()))
            .await
            .unwrap();
        // Ilegível não é o padrão: quem apaga desiste.
        assert_eq!(read(&db).await.unwrap(), None);
        assert!(load(&db).await.is_err());
        assert!(MonitorHourlyRetention.prune(&db, Utc::now()).await.is_err());
        // Salvar de novo conserta.
        save(&db, novo).await.unwrap();
        assert_eq!(load(&db).await.unwrap(), novo);
    }

    const PICK: Pick = |days| days.monitor_hourly_days;

    #[tokio::test]
    async fn a_carencia_conta_da_primeira_vez_e_mudar_o_prazo_nao_a_encurta() {
        let db = database().await;
        let first = Utc::now();
        assert_eq!(days_to_apply(&db, first, PICK).await.unwrap(), None);
        let shorter = HistoryRetention {
            monitor_hourly_days: 60,
            ..HistoryRetention::default()
        };
        save(&db, shorter).await.unwrap();
        let almost = first + Duration::days(GRACE_DAYS) - Duration::seconds(1);
        assert_eq!(days_to_apply(&db, almost, PICK).await.unwrap(), None);
        let over = first + Duration::days(GRACE_DAYS);
        assert_eq!(days_to_apply(&db, over, PICK).await.unwrap(), Some(60));
    }

    #[test]
    fn carencia_ilegivel_ou_no_futuro_recomeca() {
        let now = Utc::now();
        let text = |since| serde_json::to_string(&Grace { since }).unwrap();
        assert!(parse_grace(Some(&text(now)), now).is_some());
        assert!(parse_grace(Some(&text(now + Duration::days(1))), now).is_none());
        assert!(parse_grace(Some("{quebrado"), now).is_none());
        assert!(parse_grace(None, now).is_none());
    }

    /// Prazos (monitores, log) depois de restaurar por cima de `before` um
    /// arquivo que traz `file`.
    async fn restored(before: Option<&str>, file: Option<&str>) -> Option<(i64, i64)> {
        let db = database().await;
        let set = |value: Option<&str>| {
            system_settings::Model::set(&db, STORAGE_KEY, value.map(str::to_owned))
        };
        set(before).await.unwrap();
        let kept = BeforeRestore::read(&db).await.unwrap();
        set(file).await.unwrap();
        let now = Utc::now();
        kept.settle(&db, now).await.unwrap();
        assert!(
            now < cleanup_start(&db, now).await.unwrap(),
            "nova carência"
        );
        read(&db)
            .await
            .unwrap()
            .map(|days| (days.monitor_hourly_days, days.log_templates_days))
    }

    #[tokio::test]
    async fn restaurar_fica_com_o_maior_prazo_de_cada_um() {
        let a = r#"{"monitorHourlyDays":365,"logTemplatesDays":60}"#;
        let b = r#"{"monitorHourlyDays":90,"logTemplatesDays":200}"#;
        assert_eq!(restored(Some(a), Some(b)).await, Some((365, 200)));
        assert_eq!(restored(Some(a), None).await, Some((365, 120)));
        assert_eq!(restored(None, Some(b)).await, Some((120, 200)));
        assert_eq!(restored(Some(a), Some("{x")).await, Some((365, 60)));
        // O de antes ilegível continua segurando a limpeza.
        assert_eq!(restored(Some("{x"), Some(b)).await, None);
    }
}
