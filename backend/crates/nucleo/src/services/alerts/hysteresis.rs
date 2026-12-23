//! Histerese de **disparo** (Fase 5 do roadmap, F3/F7 da análise).
//!
//! `duration_seconds` mede continuidade: a regra só dispara quando a condição
//! se sustenta pelo tempo configurado. Até a Fase 4 essa contagem vivia num
//! `HashMap` estático de `Instant` e morria com o processo — reiniciar o
//! scheduler zerava a tolerância de todo mundo, e o caso "disparou depois da
//! tolerância" era intestável.
//!
//! Duas coisas mudam aqui, e a segunda é a que importa:
//!
//! 1. O relógio passa a ser [`DateTime<Utc>`] injetado, não `Instant`. A
//!    contagem vira testável sem `sleep`.
//! 2. Na primeira observação de um par (regra, alvo) — ou seja, depois de um
//!    restart — a contagem é **reconstruída a partir de `monitor_results`**, e
//!    não recomeçada do zero. O fato bruto já está no banco; o que faltava era
//!    lê-lo.
//!
//! **A reconstrução só afirma o que a observação gravada prova.** Uma linha de
//! `monitor_results` guarda status, duração, latência e o `data` do checker —
//! não as métricas soltas. Uma regra de `packetLoss` não encontra o campo no
//! histórico, a avaliação da linha mais recente já dá `false` e a reconstrução
//! simplesmente não acontece: a contagem começa agora, exatamente como antes.
//! Nenhum caminho aqui inventa continuidade que ninguém observou — é a objeção
//! que manteve o `pending_since` em memória até esta fase, e ela continua
//! valendo. O que a persistência não podia fazer, a leitura do histórico pode.
//!
//! A contagem em memória continua sendo o caminho quente: sem ela, cada
//! checagem de cada monitor saudável viraria escrita no banco. O banco entra
//! só quando a memória não sabe.
//!
//! **A memória é um objeto, não um `static`** (ADR 028): o
//! [`ToleranceTracker`] mora na [`super::memory::AlertMemory`] do processo,
//! instalada no `shared_store`. Cada contexto (cada teste) tem a sua, e quem
//! zera o banco zera a memória pelo mesmo `reset`.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use chrono::{DateTime, Duration, Utc};
use sea_orm::{ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, QueryOrder, QuerySelect};
use serde_json::{json, Value};

use crate::{
    models::{_entities::monitor_results as monitor_results_entity, monitor_results, monitors},
    services::{
        alerts::{
            contracts::AlertFacts,
            evaluator::{self, AlertRuleCondition},
            fields,
        },
        shared::errors::AppResult,
    },
};

/// Quantas observações a reconstrução examina, no máximo.
///
/// Cinquenta cobre com folga qualquer tolerância razoável (uma regra de 30 min
/// sobre um monitor de 60 s usa 30 linhas) e mantém a consulta barata — ela só
/// acontece na primeira observação depois de um restart.
const REBUILD_LIMIT: u64 = 50;

/// Quantos intervalos de checagem podem separar duas observações antes de a
/// continuidade ser considerada rompida.
///
/// Duas linhas que batem a condição, com meia hora de silêncio entre elas, não
/// provam meia hora de problema contínuo — provam duas medições. Três
/// intervalos toleram o atraso normal do agendador sem tolerar um apagão.
const MAX_GAP_INTERVALS: i32 = 3;

/// O mesmo limite para quem não tem monitor (interface, aparelho Wi-Fi,
/// container): o intervalo da coleta não está ao alcance do motor, e quinze
/// minutos cobrem três ciclos de qualquer uma delas.
const UNMONITORED_GAP: Duration = Duration::minutes(15);

/// Depois de quanto tempo sem observação uma entrada em memória é varrida.
///
/// Fecha o vazamento lento (F7): monitor ou regra apagados param de ser
/// avaliados, e a entrada deles ficaria no mapa até o processo morrer.
pub const IDLE_TTL_HOURS: i64 = 24;

/// A condição batendo continuamente desde `since`, vista pela última vez em
/// `last_seen_at`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PendingCondition {
    since: DateTime<Utc>,
    last_seen_at: DateTime<Utc>,
}

/// A chave de uma contagem: (regra, alvo).
type Key = (i64, String);

/// As contagens de tolerância em andamento, por (regra, alvo).
///
/// Clonar compartilha o mesmo mapa: é o que deixa o `shared_store` entregar a
/// mesma memória a todo chamador do processo.
#[derive(Clone, Default)]
pub struct ToleranceTracker {
    pending: Arc<Mutex<HashMap<Key, PendingCondition>>>,
}

impl ToleranceTracker {
    /// Registra que a condição bateu e devolve `true` quando a tolerância da
    /// regra já se cumpriu.
    ///
    /// `monitor_id` é o que permite a reconstrução; alvos sem monitor
    /// (interface, túnel) não têm histórico equivalente e caem no
    /// comportamento anterior — contagem a partir da primeira observação deste
    /// processo.
    ///
    /// # Errors
    ///
    /// Propaga erro do banco na reconstrução.
    #[allow(clippy::too_many_arguments)]
    pub async fn observe<C: ConnectionTrait>(
        &self,
        db: &C,
        rule_id: i64,
        tolerance_seconds: i64,
        scope_key: &str,
        monitor_id: Option<i64>,
        condition: &AlertRuleCondition,
        now: DateTime<Utc>,
    ) -> AppResult<bool> {
        // Sem tolerância não há o que lembrar: a condição batendo já basta.
        if tolerance_seconds <= 0 {
            return Ok(true);
        }
        let tolerance = Duration::seconds(tolerance_seconds);
        let key = (rule_id, scope_key.to_string());

        let max_gap = match self.idle_for(&key, now) {
            // A regra pode tolerar menos que o intervalo do monitor (2 min numa
            // checagem de 5): entre uma leitura e a seguinte sempre passaria
            // "uma tolerância inteira", e o alerta nunca abriria.
            Some(idle) if idle > tolerance => tolerance.max(observation_gap(db, monitor_id).await?),
            _ => tolerance,
        };
        match self.remembered(&key, now, max_gap) {
            Some(since) => Ok(now - since >= tolerance),
            None => {
                // Memória vazia: ou é a primeira ocorrência, ou o processo
                // reiniciou. O histórico sabe a diferença.
                let since = match monitor_id {
                    Some(monitor_id) => rebuilt_since(db, monitor_id, condition, now).await?,
                    None => None,
                }
                .unwrap_or(now);
                self.remember(key, since, now);
                Ok(now - since >= tolerance)
            }
        }
    }

    /// A condição parou de bater (ou a regra disparou e o episódio se
    /// encerrou): a contagem recomeça do zero.
    pub fn forget(&self, rule_id: i64, scope_key: &str) {
        if let Ok(mut map) = self.pending.lock() {
            map.remove(&(rule_id, scope_key.to_string()));
        }
    }

    /// Descarta as contagens que ninguém mais alimenta e devolve quantas
    /// saíram.
    ///
    /// Chamada junto da purga de dados antigos. Uma entrada só envelhece
    /// quando o par (regra, alvo) deixa de ser avaliado — regra apagada,
    /// monitor removido, dispositivo que saiu do inventário.
    #[must_use]
    pub fn sweep(&self, now: DateTime<Utc>, max_idle: Duration) -> usize {
        let Ok(mut map) = self.pending.lock() else {
            return 0;
        };
        let before = map.len();
        map.retain(|_, entry| now - entry.last_seen_at <= max_idle);
        before - map.len()
    }

    /// Esquece todas as contagens: os ids de regra do banco recomeçaram, e
    /// uma contagem antiga passaria a valer para uma regra que não é a mesma.
    pub fn clear(&self) {
        if let Ok(mut map) = self.pending.lock() {
            map.clear();
        }
    }

    /// A contagem em memória, se ainda valer.
    ///
    /// Mais que `max_gap` sem observação rompe a continuidade: o que quer que
    /// tenha acontecido nesse intervalo, ninguém viu. A entrada é descartada e
    /// a contagem recomeça — é a mesma exigência de "continuidade observada"
    /// que a reconstrução aplica ao histórico.
    fn remembered(
        &self,
        key: &Key,
        now: DateTime<Utc>,
        max_gap: Duration,
    ) -> Option<DateTime<Utc>> {
        let mut map = self.pending.lock().ok()?;
        let entry = *map.get(key)?;
        if now - entry.last_seen_at > max_gap {
            map.remove(key);
            return None;
        }
        map.insert(
            key.clone(),
            PendingCondition {
                since: entry.since,
                last_seen_at: now,
            },
        );
        Some(entry.since)
    }

    /// Há quanto tempo a contagem não é alimentada; `None` sem contagem.
    fn idle_for(&self, key: &Key, now: DateTime<Utc>) -> Option<Duration> {
        let map = self.pending.lock().ok()?;
        map.get(key).map(|entry| now - entry.last_seen_at)
    }

    /// Quantas contagens estão em andamento (para os testes da memória).
    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.pending.lock().map_or(0, |map| map.len())
    }

    #[cfg(test)]
    pub(super) fn start(&self, rule_id: i64, scope_key: &str, now: DateTime<Utc>) {
        self.remember((rule_id, scope_key.to_string()), now, now);
    }

    fn remember(&self, key: Key, since: DateTime<Utc>, now: DateTime<Utc>) {
        if let Ok(mut map) = self.pending.lock() {
            map.insert(
                key,
                PendingCondition {
                    since,
                    last_seen_at: now,
                },
            );
        }
    }
}

/// O maior silêncio entre duas observações que ainda é o ritmo normal do alvo.
async fn observation_gap<C: ConnectionTrait>(
    db: &C,
    monitor_id: Option<i64>,
) -> AppResult<Duration> {
    let monitor = match monitor_id {
        Some(id) => monitors::Entity::find_by_id(id).one(db).await?,
        None => None,
    };
    Ok(monitor.map_or(UNMONITORED_GAP, |monitor| {
        max_gap_of(monitor.interval_seconds)
    }))
}

fn max_gap_of(interval_seconds: i32) -> Duration {
    Duration::seconds(i64::from(interval_seconds.max(1)) * i64::from(MAX_GAP_INTERVALS))
}

/// Desde quando a condição bate, segundo o histórico gravado.
///
/// Caminha do resultado mais recente para trás enquanto a condição se sustenta
/// e a distância entre duas observações consecutivas couber em
/// [`MAX_GAP_INTERVALS`] intervalos. Devolve `None` quando a linha mais recente
/// já não satisfaz a condição — o que inclui, de propósito, toda regra cujo
/// campo o histórico não guarda.
async fn rebuilt_since<C: ConnectionTrait>(
    db: &C,
    monitor_id: i64,
    condition: &AlertRuleCondition,
    now: DateTime<Utc>,
) -> AppResult<Option<DateTime<Utc>>> {
    let Some(monitor) = monitors::Entity::find_by_id(monitor_id).one(db).await? else {
        return Ok(None);
    };
    // Ordenado por `started_at`, e não por id: a caminhada é cronológica, e é
    // exatamente o índice `monitor_results_monitor_started_index`.
    let history = monitor_results::Entity::find()
        .filter(monitor_results_entity::Column::MonitorId.eq(monitor_id))
        .order_by_desc(monitor_results_entity::Column::StartedAt)
        .limit(REBUILD_LIMIT)
        .all(db)
        .await?;

    let max_gap = max_gap_of(monitor.interval_seconds);
    let mut since: Option<DateTime<Utc>> = None;
    let mut newer_at = now;

    for row in history {
        let observed_at = row.started_at.with_timezone(&Utc);
        if newer_at - observed_at > max_gap {
            break;
        }
        if !evaluator::evaluate(condition, &historic_dataset(&monitor.r#type, &row)) {
            break;
        }
        since = Some(observed_at);
        newer_at = observed_at;
    }
    Ok(since)
}

/// Os fatos que uma observação **gravada** consegue provar.
///
/// É deliberadamente menor que o dataset do ciclo vivo
/// ([`super::datasets::monitor_result::build`]): `monitor_results` guarda
/// status, duração, latência e o `data` do checker, mas não as métricas soltas.
/// Publicar `latencyMs` como `null` explícito quando a coluna está vazia segue
/// a mesma convenção do dataset vivo — o avaliador distingue "não medido" de
/// "medido zero".
fn historic_dataset(monitor_type: &str, row: &monitor_results::Model) -> AlertFacts {
    let mut dataset = AlertFacts::new();
    dataset.insert(fields::STATUS.into(), json!(row.status));
    dataset.insert("success".into(), json!(row.status == "up"));
    dataset.insert(fields::DURATION_MS.into(), json!(row.duration_ms));
    dataset.insert("type".into(), json!(monitor_type));
    dataset.insert(
        fields::LATENCY_MS.into(),
        row.latency_ms.map_or(Value::Null, |value| json!(value)),
    );
    if let Some(Value::Object(extras)) = &row.data {
        for (key, value) in extras {
            if !dataset.contains_key(key) {
                dataset.insert(key.clone(), value.clone());
            }
        }
    }
    dataset
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn t0() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-08-15T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    fn condicao(field: &str, operator: &str, value: Value) -> AlertRuleCondition {
        AlertRuleCondition::from_json(&json!({
            "field": field, "operator": operator, "value": value
        }))
        .expect("condição válida")
    }

    fn resultado(id: i64, status: &str, segundos_atras: i64) -> monitor_results::Model {
        let at = (t0() - Duration::seconds(segundos_atras)).into();
        monitor_results::Model {
            id,
            monitor_id: 1,
            probe_id: None,
            status: status.into(),
            started_at: at,
            finished_at: at,
            duration_ms: 12,
            latency_ms: Some(30.0),
            message: None,
            data: None,
            created_at: at,
        }
    }

    #[test]
    fn o_historico_prova_status_duracao_e_latencia() {
        let dataset = historic_dataset("ping", &resultado(1, "down", 0));
        assert_eq!(dataset[fields::STATUS], json!("down"));
        assert_eq!(dataset[fields::LATENCY_MS], json!(30.0));
        assert_eq!(dataset[fields::DURATION_MS], json!(12));
        assert_eq!(dataset["success"], json!(false));
        assert_eq!(dataset["type"], json!("ping"));
    }

    #[test]
    fn latencia_ausente_vira_null_explicito_e_nao_chave_faltando() {
        let mut row = resultado(1, "up", 0);
        row.latency_ms = None;
        let dataset = historic_dataset("tcp", &row);
        assert_eq!(dataset.get(fields::LATENCY_MS), Some(&Value::Null));
    }

    #[test]
    fn o_data_do_checker_entra_sem_sobrescrever_o_que_a_coluna_ja_disse() {
        let mut row = resultado(1, "down", 0);
        row.data = Some(json!({ "status": "up", "statusCode": 503 }));
        let dataset = historic_dataset("http", &row);
        // A coluna é a verdade sobre o status; o `data` só acrescenta.
        assert_eq!(dataset[fields::STATUS], json!("down"));
        assert_eq!(dataset["statusCode"], json!(503));
    }

    #[test]
    fn campo_que_o_historico_nao_guarda_nao_reconstroi_nada() {
        // `packetLoss` só existe como métrica solta do ciclo vivo. A avaliação
        // da linha mais recente falha e a contagem recomeça do zero — sem
        // inventar continuidade.
        let dataset = historic_dataset("ping", &resultado(1, "down", 0));
        assert!(!evaluator::evaluate(
            &condicao(fields::PACKET_LOSS, "gt", json!(10)),
            &dataset
        ));
    }

    #[test]
    fn a_condicao_e_avaliada_igual_sobre_o_historico_e_sobre_o_ciclo_vivo() {
        let dataset = historic_dataset("ping", &resultado(1, "down", 0));
        assert!(evaluator::evaluate(
            &condicao(fields::STATUS, "eq", json!("down")),
            &dataset
        ));
        assert!(!evaluator::evaluate(
            &condicao(fields::STATUS, "eq", json!("up")),
            &dataset
        ));
    }

    // --- Contagem em memória --------------------------------------------------
    //
    // Cada teste tem o seu `ToleranceTracker`: nenhum id precisa ser "único"
    // para não colidir com outro teste, e nada precisa ser esquecido no fim.

    fn chave(regra: i64, alvo: &str) -> Key {
        (regra, alvo.to_string())
    }

    #[test]
    fn a_varredura_descarta_so_o_que_ninguem_mais_alimenta() {
        let memoria = ToleranceTracker::default();
        let viva = chave(1, "monitor:1");
        let morta = chave(2, "monitor:2");
        memoria.remember(viva.clone(), t0(), t0());
        memoria.remember(morta.clone(), t0(), t0() - Duration::hours(48));

        assert_eq!(memoria.sweep(t0(), Duration::hours(IDLE_TTL_HOURS)), 1);
        assert!(
            memoria
                .remembered(&viva, t0(), Duration::seconds(300))
                .is_some(),
            "a entrada viva não pode ser varrida"
        );
        assert!(memoria
            .remembered(&morta, t0(), Duration::seconds(300))
            .is_none());
    }

    #[test]
    fn uma_tolerancia_inteira_sem_observacao_reinicia_a_contagem() {
        let memoria = ToleranceTracker::default();
        let alvo = chave(1, "monitor:1");
        let tolerancia = Duration::seconds(300);
        memoria.remember(alvo.clone(), t0(), t0());

        // Dentro da tolerância: a contagem original sobrevive.
        assert_eq!(
            memoria.remembered(&alvo, t0() + Duration::seconds(300), tolerancia),
            Some(t0())
        );
        // Além dela: ninguém viu o que aconteceu no intervalo.
        memoria.remember(alvo.clone(), t0(), t0());
        assert_eq!(
            memoria.remembered(&alvo, t0() + Duration::seconds(301), tolerancia),
            None
        );
    }

    #[test]
    fn a_primeira_ocorrencia_apenas_inicia_a_contagem() {
        // Matriz de paridade #24: `durationSeconds` só dispara depois de a
        // condição se sustentar — a primeira passagem nunca alerta.
        let memoria = ToleranceTracker::default();
        let alvo = chave(1, "monitor:1");
        let tolerancia = Duration::seconds(300);
        assert!(memoria.remembered(&alvo, t0(), tolerancia).is_none());

        memoria.remember(alvo.clone(), t0(), t0());
        let since = memoria
            .remembered(&alvo, t0(), tolerancia)
            .expect("contagem iniciada");
        assert!(t0() - since < tolerancia, "ainda não cumpriu a tolerância");

        // Só com a tolerância inteira cumprida o disparo é liberado.
        let depois = t0() + tolerancia;
        assert!(depois - memoria.remembered(&alvo, depois, tolerancia).unwrap() >= tolerancia);
    }

    #[test]
    fn a_condicao_que_deixa_de_bater_reinicia_a_contagem() {
        let memoria = ToleranceTracker::default();
        let alvo = chave(1, "monitor:1");
        memoria.remember(alvo.clone(), t0(), t0());
        memoria.forget(alvo.0, &alvo.1);
        assert!(
            memoria
                .remembered(&alvo, t0(), Duration::seconds(300))
                .is_none(),
            "esquecer é recomeçar do zero"
        );
    }

    #[test]
    fn a_contagem_e_por_regra_e_por_alvo() {
        let memoria = ToleranceTracker::default();
        let tolerancia = Duration::seconds(300);
        memoria.remember(chave(7, "monitor:10"), t0(), t0());
        assert!(memoria
            .remembered(&chave(7, "monitor:10"), t0(), tolerancia)
            .is_some());
        // Alvo diferente da mesma regra tem contagem própria.
        assert!(memoria
            .remembered(&chave(7, "monitor:11"), t0(), tolerancia)
            .is_none());
        // E regra diferente do mesmo alvo, também.
        assert!(memoria
            .remembered(&chave(8, "monitor:10"), t0(), tolerancia)
            .is_none());
    }

    #[test]
    fn observar_renova_o_ultimo_avistamento_sem_mexer_no_inicio() {
        let memoria = ToleranceTracker::default();
        let alvo = chave(1, "monitor:1");
        memoria.remember(alvo.clone(), t0(), t0());
        let depois = t0() + Duration::seconds(120);
        assert_eq!(
            memoria.remembered(&alvo, depois, Duration::seconds(300)),
            Some(t0())
        );
        // O `last_seen_at` avançou: 300 s depois de `depois` ainda vale.
        assert_eq!(
            memoria.remembered(
                &alvo,
                depois + Duration::seconds(300),
                Duration::seconds(300)
            ),
            Some(t0())
        );
    }

    #[test]
    fn limpar_esquece_tudo_e_os_clones_veem_a_mesma_memoria() {
        // O `shared_store` entrega clones: um `clear` feito por um deles tem
        // de valer para o motor, que segura outro.
        let memoria = ToleranceTracker::default();
        let do_motor = memoria.clone();
        memoria.remember(chave(1, "monitor:1"), t0(), t0());
        assert!(do_motor
            .remembered(&chave(1, "monitor:1"), t0(), Duration::seconds(300))
            .is_some());

        memoria.clear();
        assert!(do_motor
            .remembered(&chave(1, "monitor:1"), t0(), Duration::seconds(300))
            .is_none());
    }

    #[tokio::test]
    async fn tolerancia_menor_que_o_intervalo_do_monitor_ainda_dispara() {
        use crate::test_schema::{MigratorTrait, TestMigrator as Migrator};
        use sea_orm::{ActiveModelTrait, Set};
        let db = sea_orm::Database::connect(
            sea_orm::ConnectOptions::new("sqlite::memory:".to_owned())
                .max_connections(1)
                .min_connections(1)
                .to_owned(),
        )
        .await
        .expect("banco");
        Migrator::up(&db, None).await.expect("migrations");
        let monitor = monitors::ActiveModel {
            r#type: Set("ping".into()),
            name: Set("Alvo".into()),
            configuration: Set(json!({})),
            interval_seconds: Set(300),
            timeout_seconds: Set(5),
            retry_count: Set(0),
            enabled: Set(true),
            status: Set("up".into()),
            created_at: Set(t0().into()),
            updated_at: Set(t0().into()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .expect("monitor");

        // A perda não fica no histórico: só a memória a acompanha.
        let perda = condicao(fields::PACKET_LOSS, "gt", json!(10));
        let memoria = ToleranceTracker::default();
        for (monitor_id, alvo) in [(Some(monitor.id), "monitor:1"), (None, "interface:1")] {
            let observar = |minutos| {
                memoria.observe(
                    &db,
                    1,
                    120,
                    alvo,
                    monitor_id,
                    &perda,
                    t0() + Duration::minutes(minutos),
                )
            };
            assert!(!observar(0).await.unwrap(), "{alvo}: a primeira só conta");
            assert!(observar(5).await.unwrap(), "{alvo}: dez minutos de perda");
            // Um apagão de verdade continua rompendo a continuidade.
            assert!(
                !observar(60).await.unwrap(),
                "{alvo}: ninguém viu a última hora"
            );
        }
    }
}
