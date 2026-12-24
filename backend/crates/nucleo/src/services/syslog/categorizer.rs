//! Categoria de cada padrão novo de log, em segundo plano.
//!
//! ```text
//! writer ── padrão inédito? ──try_send──► fila(256) ──► worker ──► Decisor
//!   │ (nunca espera)                                     │
//!   └─ grava a linha com template_hash                   └─► log_templates
//! ```
//!
//! O caminho quente não muda: o escritor só calcula o padrão e, se for
//! inédito, tenta pôr na fila — cheia, descarta e tenta de novo da próxima
//! vez que o padrão aparecer. O worker grava o padrão **mesmo sem Decisor**, para
//! a varredura periódica classificá-lo quando ele for ligado.
//!
//! Só linhas de syslog: os logs da própria aplicação também viram linhas
//! (`app_layer`), e classificar o aviso de que o Decisor falhou geraria outro
//! aviso a classificar.

use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use chrono::Utc;
use loco_rs::app::AppContext;
use sea_orm::{
    sea_query::{Expr, OnConflict},
    ActiveValue::Set,
    ColumnTrait, Condition, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder, QuerySelect,
};
use tokio::sync::mpsc;

use netmonitor_core::classifier::{
    self,
    log_category::{LogPattern, LogVerdict},
    suggestion::DeciderSuggestion,
    ClassifierFeature, Lane,
};

use super::{queue::PendingLog, template::normalize_message};
use crate::{
    models::logs::log_templates,
    services::{events::EventBus, shared::text::truncate_chars},
};

/// Padrões lembrados em memória antes de recomeçar do zero — um padrão
/// esquecido só custa uma consulta ao banco (o upsert não duplica).
const MAX_SEEN: usize = 50_000;
const QUEUE_CAPACITY: usize = 256;
const EXAMPLE_CHARS: usize = 500;
/// A cada minuto, classifica o que ficou sem categoria (Decisor desligado ou
/// fora do ar quando o padrão apareceu).
const BACKFILL_EVERY: Duration = Duration::from_secs(60);
const BACKFILL_BATCH: u64 = 50;
/// A cada quantas dessas passadas a memória dos padrões vistos é refeita pelo
/// banco. A retenção já faz esquecer o que apaga ([`TemplateCatalog::forget`]);
/// isto cobre a que rodou em outro processo.
const REFRESH_SEEN_EVERY: u32 = 60;
/// Intervalo antes de tentar novamente um padrão que o classificador não soube
/// categorizar (`None`), evitando tempestade de chamadas repetidas a cada 60 s.
const RETRY_COOLDOWN_HOURS: i64 = 24;
pub const CLASSIFIED_EVENT: &str = "logs:template_classified";

/// Um padrão a gravar e classificar.
#[derive(Debug, Clone)]
pub struct TemplateJob {
    pub hash: i64,
    pub template: String,
    pub example: String,
    pub app_name: Option<String>,
    pub topics: Option<String>,
    pub severity: Option<i16>,
}

impl TemplateJob {
    fn pattern(&self) -> LogPattern<'_> {
        LogPattern {
            app: self.app_name.as_deref(),
            topics: self.topics.as_deref(),
            severity: self.severity,
            template: &self.template,
            example: &self.example,
        }
    }
}

/// Quem dá a categoria. O classificador do processo em produção (o Decisor,
/// com o assistente); um stub nos testes.
#[async_trait]
pub trait TemplateClassifier: Send + Sync {
    /// Vale a pena tentar agora? Falso com a frente desligada.
    async fn ready(&self) -> bool;
    async fn classify(&self, job: &TemplateJob) -> LogVerdict;
}

/// Pede a categoria ao `Classifier` instalado no processo: o Decisor quando o
/// assistente está montado; sem ele, a heurística (que não dá palpite, e o
/// padrão fica sem categoria).
pub struct ProcessTemplateClassifier {
    ctx: AppContext,
}

impl ProcessTemplateClassifier {
    #[must_use]
    pub const fn new(ctx: AppContext) -> Self {
        Self { ctx }
    }
}

#[async_trait]
impl TemplateClassifier for ProcessTemplateClassifier {
    async fn ready(&self) -> bool {
        classifier::from_context(&self.ctx)
            .min_confidence(&self.ctx, ClassifierFeature::LogEvents)
            .await
            .is_some()
    }

    async fn classify(&self, job: &TemplateJob) -> LogVerdict {
        let classifier = classifier::from_context(&self.ctx);
        let Some(min_confidence) = classifier
            .min_confidence(&self.ctx, ClassifierFeature::LogEvents)
            .await
        else {
            return LogVerdict::Unavailable;
        };
        classifier
            .categorize_log(&self.ctx, Lane::Background, &job.pattern(), min_confidence)
            .await
    }
}

/// Os padrões já vistos e a fila para o worker. Vive com o escritor.
pub struct TemplateCatalog {
    seen: Mutex<HashSet<i64>>,
    jobs: mpsc::Sender<TemplateJob>,
}

impl TemplateCatalog {
    #[must_use]
    pub fn create() -> (Arc<Self>, mpsc::Receiver<TemplateJob>) {
        let (jobs, receiver) = mpsc::channel(QUEUE_CAPACITY);
        let catalog = Self {
            seen: Mutex::new(HashSet::new()),
            jobs,
        };
        (Arc::new(catalog), receiver)
    }

    /// O escritor viu esta linha. Síncrono e sem espera: padrão inédito vai
    /// para a fila se couber; se não couber, é esquecido e volta na próxima.
    pub fn observe(&self, hash: i64, template: &str, log: &PendingLog) {
        let Ok(mut seen) = self.seen.lock() else {
            return;
        };
        if seen.contains(&hash) {
            return;
        }
        if seen.len() >= MAX_SEEN {
            seen.clear();
        }
        let job = TemplateJob {
            hash,
            template: template.to_string(),
            example: truncate_chars(&log.parsed.message, EXAMPLE_CHARS),
            app_name: log.parsed.app_name.clone(),
            topics: log.parsed.topics.clone(),
            severity: log.parsed.severity,
        };
        if self.jobs.try_send(job).is_ok() {
            seen.insert(hash);
        }
    }

    /// Padrões que a retenção apagou: voltam a ser inéditos.
    pub fn forget(&self, hashes: &[i64]) {
        if let Ok(mut seen) = self.seen.lock() {
            for hash in hashes {
                seen.remove(hash);
            }
        }
    }

    /// Troca a memória pelo que está gravado. Padrão ainda na fila sai dela e
    /// pode entrar de novo: a gravação não duplica.
    fn replace_seen(&self, hashes: Vec<i64>) {
        if let Ok(mut seen) = self.seen.lock() {
            *seen = hashes.into_iter().collect();
        }
    }
}

/// O padrão e a chave de uma mensagem, como o escritor grava.
#[must_use]
pub fn template_of(message: &str) -> (String, i64) {
    let template = normalize_message(message);
    let hash = super::template::template_hash(&template);
    (template, hash)
}

/// Grava o padrão se ele ainda não existe. Nos dois bancos, `ON CONFLICT DO
/// NOTHING` sobre a chave primária.
async fn store_template(db: &DatabaseConnection, job: &TemplateJob) {
    let row = log_templates::ActiveModel {
        template_hash: Set(job.hash),
        template: Set(job.template.clone()),
        example: Set(job.example.clone()),
        app_name: Set(job.app_name.clone()),
        first_seen_at: Set(Utc::now().into()),
        ..Default::default()
    };
    let result = log_templates::Entity::insert(row)
        .on_conflict(
            OnConflict::column(log_templates::Column::TemplateHash)
                .do_nothing()
                .to_owned(),
        )
        .exec_without_returning(db)
        .await;
    if let Err(error) = result {
        tracing::debug!(%error, "log_templates: falha ao gravar padrão");
    }
}

/// Grava o palpite. A correção do operador (`user_category`) fica intocada.
async fn store_classification(
    db: &DatabaseConnection,
    hash: i64,
    suggestion: &DeciderSuggestion,
    events: Option<&EventBus>,
) {
    #[allow(clippy::cast_possible_truncation)]
    let confidence = suggestion.confidence.round().clamp(0.0, 100.0) as i16;
    let result = log_templates::Entity::update_many()
        .col_expr(
            log_templates::Column::Category,
            Expr::value(suggestion.value.clone()),
        )
        .col_expr(log_templates::Column::Confidence, Expr::value(confidence))
        .col_expr(
            log_templates::Column::Model,
            Expr::value(suggestion.model.clone()),
        )
        .col_expr(
            log_templates::Column::ClassifiedAt,
            Expr::value(chrono::DateTime::<chrono::FixedOffset>::from(Utc::now())),
        )
        .filter(log_templates::Column::TemplateHash.eq(hash))
        .exec(db)
        .await;
    if let Err(error) = result {
        tracing::warn!(%error, "log_templates: falha ao gravar categoria");
        return;
    }
    // O evento leva o padrão como a tela o conhece (o mesmo da confirmação do
    // operador): um formato só, e a sugestão de alerta já vem junto.
    if let Some(events) = events {
        if let Ok(Some(row)) = log_templates::Entity::find_by_id(hash).one(db).await {
            events.publish_ephemeral(
                CLASSIFIED_EVENT,
                serde_json::to_value(super::templates::info(&row)).unwrap_or_default(),
            );
        }
    }
}

/// Marca que o modelo respondeu sem confiança, para o `backfill` não reenviar
/// o mesmo padrão a cada 60 s. Falha da chamada não marca: o padrão volta na
/// próxima passada, em vez de ficar congelado por [`RETRY_COOLDOWN_HOURS`].
async fn mark_attempted(db: &DatabaseConnection, hash: i64) {
    let result = log_templates::Entity::update_many()
        .col_expr(
            log_templates::Column::ClassifiedAt,
            Expr::value(chrono::DateTime::<chrono::FixedOffset>::from(Utc::now())),
        )
        .filter(log_templates::Column::TemplateHash.eq(hash))
        .exec(db)
        .await;
    if let Err(error) = result {
        tracing::warn!(%error, hash, "log_templates: falha ao marcar tentativa de classificação");
    }
}

async fn handle(
    db: &DatabaseConnection,
    classifier: &dyn TemplateClassifier,
    events: Option<&EventBus>,
    job: &TemplateJob,
) {
    store_template(db, job).await;
    if !classifier.ready().await {
        return;
    }
    match classifier.classify(job).await {
        LogVerdict::Suggested(suggestion) => {
            store_classification(db, job.hash, &suggestion, events).await;
        }
        LogVerdict::Unsure => mark_attempted(db, job.hash).await,
        LogVerdict::Unavailable => {}
    }
}

/// Classifica os padrões que ficaram sem categoria. Devolve quantos ganharam.
pub async fn backfill(
    db: &DatabaseConnection,
    classifier: &dyn TemplateClassifier,
    events: Option<&EventBus>,
    limit: u64,
) -> usize {
    if !classifier.ready().await {
        return 0;
    }
    let retry_before = Utc::now() - chrono::Duration::hours(RETRY_COOLDOWN_HOURS);
    let pending = match log_templates::Entity::find()
        .filter(log_templates::Column::Category.is_null())
        .filter(log_templates::Column::UserCategory.is_null())
        .filter(
            Condition::any()
                .add(log_templates::Column::ClassifiedAt.is_null())
                .add(log_templates::Column::ClassifiedAt.lt(retry_before)),
        )
        .order_by_desc(log_templates::Column::FirstSeenAt)
        .limit(limit)
        .all(db)
        .await
    {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(%error, "log_templates: falha ao listar padrões pendentes");
            return 0;
        }
    };
    let mut classified = 0;
    for row in pending {
        let job = TemplateJob {
            hash: row.template_hash,
            template: row.template,
            example: row.example,
            app_name: row.app_name,
            topics: None,
            severity: None,
        };
        match classifier.classify(&job).await {
            LogVerdict::Suggested(suggestion) => {
                store_classification(db, job.hash, &suggestion, events).await;
                classified += 1;
            }
            LogVerdict::Unsure => mark_attempted(db, job.hash).await,
            // Fora do ar: o resto do lote daria no mesmo.
            LogVerdict::Unavailable => break,
        }
    }
    classified
}

/// Refaz a memória dos padrões vistos com os mais recentes do banco: os já
/// gravados não voltam para a fila, e os apagados pela retenção podem voltar.
async fn refresh_seen(db: &DatabaseConnection, catalog: &TemplateCatalog) {
    match log_templates::Entity::find()
        .select_only()
        .column(log_templates::Column::TemplateHash)
        .order_by_desc(log_templates::Column::FirstSeenAt)
        .limit(MAX_SEEN as u64)
        .into_tuple::<i64>()
        .all(db)
        .await
    {
        Ok(known) => catalog.replace_seen(known),
        Err(error) => tracing::warn!(%error, "log_templates: falha ao carregar padrões"),
    }
}

/// O worker: grava e classifica cada padrão novo; a cada minuto, recupera os
/// que ficaram para trás. Termina quando a fila fecha.
pub async fn run_worker(
    db: DatabaseConnection,
    catalog: Arc<TemplateCatalog>,
    mut jobs: mpsc::Receiver<TemplateJob>,
    classifier: Arc<dyn TemplateClassifier>,
    events: Option<EventBus>,
) {
    // Padrões já gravados não voltam para a fila depois de um restart.
    refresh_seen(&db, &catalog).await;

    let mut tick = tokio::time::interval(BACKFILL_EVERY);
    tick.tick().await;
    let mut ticks = 0_u32;
    loop {
        tokio::select! {
            job = jobs.recv() => match job {
                Some(job) => handle(&db, classifier.as_ref(), events.as_ref(), &job).await,
                None => return,
            },
            _ = tick.tick() => {
                backfill(&db, classifier.as_ref(), events.as_ref(), BACKFILL_BATCH).await;
                ticks += 1;
                if ticks >= REFRESH_SEEN_EVERY {
                    ticks = 0;
                    refresh_seen(&db, &catalog).await;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use sea_orm::{ActiveModelTrait, PaginatorTrait};
    use serial_test::serial;

    use super::*;
    use crate::services::syslog::{db, parser::ParsedLog, queue::LogSource};

    /// Conta as consultas e responde `auth_failure` para tudo.
    struct Stub {
        calls: AtomicUsize,
        ready: bool,
    }

    #[async_trait]
    impl TemplateClassifier for Stub {
        async fn ready(&self) -> bool {
            self.ready
        }

        async fn classify(&self, _job: &TemplateJob) -> LogVerdict {
            if !self.ready {
                return LogVerdict::Unavailable;
            }
            self.calls.fetch_add(1, Ordering::SeqCst);
            LogVerdict::Suggested(DeciderSuggestion {
                value: "auth_failure".into(),
                confidence: 91.0,
                model: "stub".into(),
            })
        }
    }

    fn pending(message: &str) -> PendingLog {
        PendingLog {
            device_id: Some(1),
            source_ip: "10.0.0.1".into(),
            received_at: Utc::now(),
            parsed: ParsedLog {
                message: message.into(),
                ..ParsedLog::default()
            },
            source: LogSource::Syslog,
        }
    }

    async fn banco() -> DatabaseConnection {
        std::env::remove_var("SYSLOG_DB_URL");
        db::connect("sqlite::memory:")
            .await
            .expect("banco de logs")
            .connection()
            .clone()
    }

    async fn drain(
        db: &DatabaseConnection,
        catalog: Arc<TemplateCatalog>,
        receiver: mpsc::Receiver<TemplateJob>,
        stub: Arc<Stub>,
    ) {
        // Fechar o remetente faz o worker processar a fila e sair.
        drop(catalog);
        run_worker(
            db.clone(),
            TemplateCatalog::create().0,
            receiver,
            stub,
            None,
        )
        .await;
    }

    #[tokio::test]
    #[serial]
    async fn um_padrao_uma_classificacao() {
        let db = banco().await;
        let (catalog, receiver) = TemplateCatalog::create();
        for n in 0..200 {
            let message = match n % 3 {
                0 => format!("login failure for user admin from 10.0.0.{n}"),
                1 => format!("ether{n} link down"),
                _ => format!("dhcp lease {n} renewed"),
            };
            let (template, hash) = template_of(&message);
            catalog.observe(hash, &template, &pending(&message));
        }
        let stub = Arc::new(Stub {
            calls: AtomicUsize::new(0),
            ready: true,
        });
        drain(&db, catalog, receiver, Arc::clone(&stub)).await;

        assert_eq!(
            stub.calls.load(Ordering::SeqCst),
            3,
            "uma consulta por padrão"
        );
        assert_eq!(log_templates::Entity::find().count(&db).await.unwrap(), 3);
        let row = log_templates::Entity::find()
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.category.as_deref(), Some("auth_failure"));
        assert_eq!(row.confidence, Some(91));
    }

    #[tokio::test]
    #[serial]
    async fn sem_decider_grava_o_padrao_e_a_varredura_classifica_depois() {
        let db = banco().await;
        let (catalog, receiver) = TemplateCatalog::create();
        let (template, hash) = template_of("ether3 link down");
        catalog.observe(hash, &template, &pending("ether3 link down"));
        let off = Arc::new(Stub {
            calls: AtomicUsize::new(0),
            ready: false,
        });
        drain(&db, catalog, receiver, off).await;

        let row = log_templates::Entity::find_by_id(hash)
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.category, None, "gravado sem categoria");

        let on = Stub {
            calls: AtomicUsize::new(0),
            ready: true,
        };
        assert_eq!(backfill(&db, &on, None, 10).await, 1);
        let row = log_templates::Entity::find_by_id(hash)
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.category.as_deref(), Some("auth_failure"));
    }

    #[tokio::test]
    #[serial]
    async fn correcao_do_operador_nao_e_sobrescrita_nem_reclassificada() {
        let db = banco().await;
        let (template, hash) = template_of("ether3 link down");
        log_templates::ActiveModel {
            template_hash: Set(hash),
            template: Set(template),
            example: Set("ether3 link down".into()),
            user_category: Set(Some("link_change".into())),
            first_seen_at: Set(Utc::now().into()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();
        let stub = Stub {
            calls: AtomicUsize::new(0),
            ready: true,
        };
        assert_eq!(
            backfill(&db, &stub, None, 10).await,
            0,
            "o operador já decidiu"
        );
        let row = log_templates::Entity::find_by_id(hash)
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.effective_category(), Some("link_change"));
    }

    /// Responde sempre o mesmo veredito.
    struct Fixed(LogVerdict);

    #[async_trait]
    impl TemplateClassifier for Fixed {
        async fn ready(&self) -> bool {
            true
        }

        async fn classify(&self, _job: &TemplateJob) -> LogVerdict {
            self.0.clone()
        }
    }

    #[tokio::test]
    #[serial]
    async fn so_a_resposta_sem_confianca_espera_a_proxima_tentativa() {
        let db = banco().await;
        let (template, hash) = template_of("ether3 link down");
        log_templates::ActiveModel {
            template_hash: Set(hash),
            template: Set(template),
            example: Set("ether3 link down".into()),
            first_seen_at: Set(Utc::now().into()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();
        let classified_at = || async {
            log_templates::Entity::find_by_id(hash)
                .one(&db)
                .await
                .unwrap()
                .unwrap()
                .classified_at
        };

        // Modelo fora do ar: o padrão não congela e volta na próxima passada.
        assert_eq!(
            backfill(&db, &Fixed(LogVerdict::Unavailable), None, 10).await,
            0
        );
        assert_eq!(classified_at().await, None);

        // Respondeu sem confiança: espera o intervalo antes de perguntar de novo.
        assert_eq!(backfill(&db, &Fixed(LogVerdict::Unsure), None, 10).await, 0);
        assert!(classified_at().await.is_some());
    }

    #[test]
    fn fila_cheia_nao_trava_o_escritor() {
        let (catalog, _receiver) = TemplateCatalog::create();
        for n in 0..(QUEUE_CAPACITY + 50) {
            // Só letras: dígito vira `#` e todos cairiam no mesmo padrão.
            let word: String = n
                .to_string()
                .bytes()
                .map(|d| char::from(d - b'0' + b'a'))
                .collect();
            let message = format!("evento {word} registrado");
            let (template, hash) = template_of(&message);
            catalog.observe(hash, &template, &pending(&message));
        }
        let seen = catalog.seen.lock().unwrap().len();
        assert_eq!(seen, QUEUE_CAPACITY, "o que não coube volta depois");
    }
}
