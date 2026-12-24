//! Cálculo de baseline móvel e detecção de anomalias estatísticas.
//!
//! A baseline estatística compreende a média histórica ($\mu$), desvio padrão
//! ($\sigma$), Z-Scores ($z$) e bandas de confiança calculados ao longo de uma
//! janela deslizante (padrão 7 dias). Ela é calculada a partir dos buckets
//! horários de `monitor_results_hourly`, evitando varrer a tabela bruta a cada
//! ciclo.
//!
//! **Só horas já agregadas, de propósito.** Ao contrário do uptime e dos
//! gráficos (`rollup::hourly_buckets`), a baseline não lê o bruto ainda não
//! agregado: o resultado avaliado agora já está gravado, e incluí-lo puxaria a
//! média para a própria anomalia que ela deve detectar. Uma hora a menos numa
//! referência de dias não pesa.
//!
//! O resultado é publicado no dataset de alertas como campos auxiliares; o
//! avaliador continua usando operadores simples (`gt`, `gte`), o que mantém a
//! compatibilidade com regras manuais e com o catálogo.
//!
//! **O cache é um objeto, não um `static`** (ADR 028): o [`BaselineCache`]
//! mora na [`super::memory::AlertMemory`] do processo. A decisão de validade
//! recebe o instante (`now`) de quem chama e é testável sem banco e sem
//! esperar o TTL passar.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use chrono::Utc;
use sea_orm::{ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, QueryOrder};
use serde::{Deserialize, Serialize};

use crate::{
    models::{monitor_results, monitor_results_hourly},
    services::shared::errors::{AppError, AppResult},
};

/// Janela padrão de baseline, em dias. Pode ser sobrescrita por
/// `BASELINE_WINDOW_DAYS`.
pub const DEFAULT_WINDOW_DAYS: i64 = 7;

/// Número mínimo de buckets horários para que uma baseline seja considerada
/// confiável. Menos que isso, os campos de baseline não são publicados.
pub const MIN_BUCKETS_FOR_BASELINE: usize = 6;

/// Piso de variância mínima para cálculo numérico estável do Z-Score em latência (ms).
pub const MIN_LATENCY_VARIANCE_FLOOR_MS: f64 = 0.5;

/// Piso de variância mínima para cálculo de Z-Score de percentual (perda / uptime).
pub const MIN_PERCENT_VARIANCE_FLOOR: f64 = 0.5;

/// Multiplicador de sigma ($\sigma$) para a banda superior/inferior de anomalia (regra 3-sigma / 99.7%).
pub const SIGMA_ANOMALY_MULTIPLIER: f64 = 3.0;

/// TTL do cache em memória, em segundos. A baseline muda lentamente (só quando
/// fecha um novo bucket), então 1h é suficiente e barato.
const CACHE_TTL_SECONDS: u64 = 3_600;
const MAX_CACHE_ENTRIES: usize = 4_096;

/// Métricas de baseline estatística calculadas para um monitor.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MonitorBaseline {
    // Latência
    pub latency_baseline_ms: Option<f64>,
    pub latency_stddev_ms: Option<f64>,
    pub latency_deviation_percent: Option<f64>,
    pub latency_z_score: Option<f64>,
    pub latency_upper_band_ms: Option<f64>,
    pub latency_lower_band_ms: Option<f64>,
    pub is_latency_anomaly: Option<bool>,

    // Perda de pacotes
    pub packet_loss_baseline_percent: Option<f64>,
    pub packet_loss_stddev_percent: Option<f64>,
    pub packet_loss_deviation_percent: Option<f64>,
    pub packet_loss_z_score: Option<f64>,
    pub packet_loss_upper_band_percent: Option<f64>,
    pub is_packet_loss_anomaly: Option<bool>,

    // Uptime
    pub uptime_baseline_percent: Option<f64>,
    pub uptime_stddev_percent: Option<f64>,
    pub uptime_deviation_percent: Option<f64>,
    pub uptime_z_score: Option<f64>,

    // Metadados
    pub sample_count: usize,
    pub window_days: i64,
}

impl MonitorBaseline {
    /// `true` quando não há baseline disponível.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.latency_baseline_ms.is_none()
            && self.packet_loss_baseline_percent.is_none()
            && self.uptime_baseline_percent.is_none()
    }
}

/// Entrada do cache de baseline.
#[derive(Debug, Clone)]
struct CacheEntry {
    baseline: MonitorBaseline,
    fetched_at: Instant,
}

/// A chave do cache: (monitor, janela em dias).
type CacheKey = (i64, i64);

/// As baselines já calculadas, por monitor e janela, válidas por
/// [`CACHE_TTL_SECONDS`].
///
/// Clonar compartilha o mesmo mapa: é o que deixa o `shared_store` entregar a
/// mesma memória a todo chamador do processo.
#[derive(Clone, Default)]
pub struct BaselineCache {
    entries: Arc<Mutex<HashMap<CacheKey, CacheEntry>>>,
}

impl BaselineCache {
    /// Lê a baseline de um monitor, usando o cache quando possível.
    ///
    /// # Errors
    ///
    /// Propaga erro do banco.
    pub async fn for_monitor<C>(&self, db: &C, monitor_id: i64) -> AppResult<MonitorBaseline>
    where
        C: ConnectionTrait,
    {
        let days = window_days();
        let key = (monitor_id, days);
        if let Some(baseline) = self.fresh(key, Instant::now())? {
            return Ok(baseline);
        }
        let baseline = compute_for_monitor(db, monitor_id, days).await?;
        self.store(key, baseline, Instant::now())?;
        Ok(baseline)
    }

    /// A baseline do monitor comparada com a checagem mais recente.
    ///
    /// # Errors
    ///
    /// Propaga erro do banco.
    pub async fn snapshot<C>(&self, db: &C, monitor_id: i64) -> AppResult<BaselineSnapshot>
    where
        C: ConnectionTrait,
    {
        let baseline = self.for_monitor(db, monitor_id).await?;
        let latest = monitor_results::Entity::find()
            .filter(monitor_results::Column::MonitorId.eq(monitor_id))
            .order_by_desc(monitor_results::Column::StartedAt)
            .one(db)
            .await?;
        let current = CurrentReading::from_result(latest.as_ref());
        let enriched = with_current_value(
            &baseline,
            current.latency_ms,
            current.packet_loss_percent,
            current.uptime_percent,
        );
        Ok(BaselineSnapshot {
            baseline,
            enriched,
            current,
            latest,
        })
    }

    /// Esquece todas as baselines: os ids de monitor do banco recomeçaram, e a
    /// baseline do monitor 1 de antes não pode valer para o monitor 1 de agora.
    pub fn clear(&self) {
        if let Ok(mut entries) = self.entries.lock() {
            entries.clear();
        }
    }

    /// A baseline guardada para `key`, se ainda estiver dentro do TTL em `now`.
    fn fresh(&self, key: CacheKey, now: Instant) -> AppResult<Option<MonitorBaseline>> {
        let entries = self.lock()?;
        Ok(entries
            .get(&key)
            .filter(|entry| is_fresh(entry, now))
            .map(|entry| entry.baseline))
    }

    /// Guarda a baseline de `key` calculada em `now`.
    ///
    /// Cheio, o cache primeiro descarta o que venceu e, se ainda assim não
    /// couber, a entrada mais antiga — nunca cresce além de
    /// [`MAX_CACHE_ENTRIES`].
    fn store(&self, key: CacheKey, baseline: MonitorBaseline, now: Instant) -> AppResult<()> {
        let mut entries = self.lock()?;
        if entries.len() >= MAX_CACHE_ENTRIES && !entries.contains_key(&key) {
            entries.retain(|_, entry| is_fresh(entry, now));
            if entries.len() >= MAX_CACHE_ENTRIES {
                if let Some(oldest) = entries
                    .iter()
                    .min_by_key(|(_, entry)| entry.fetched_at)
                    .map(|(key, _)| *key)
                {
                    entries.remove(&oldest);
                }
            }
        }
        entries.insert(
            key,
            CacheEntry {
                baseline,
                fetched_at: now,
            },
        );
        Ok(())
    }

    /// Quantas baselines estão guardadas (para os testes da memória).
    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.lock().map_or(0, |entries| entries.len())
    }

    #[cfg(test)]
    pub(super) fn put(&self, monitor_id: i64, baseline: MonitorBaseline) {
        self.store((monitor_id, DEFAULT_WINDOW_DAYS), baseline, Instant::now())
            .expect("guardar baseline");
    }

    fn lock(&self) -> AppResult<std::sync::MutexGuard<'_, HashMap<CacheKey, CacheEntry>>> {
        self.entries
            .lock()
            .map_err(|error| AppError::Internal(anyhow::anyhow!(error.to_string())))
    }
}

fn is_fresh(entry: &CacheEntry, now: Instant) -> bool {
    now.saturating_duration_since(entry.fetched_at) < Duration::from_secs(CACHE_TTL_SECONDS)
}

pub(crate) fn window_days() -> i64 {
    std::env::var("BASELINE_WINDOW_DAYS")
        .ok()
        .and_then(|value| value.trim().parse::<i64>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(DEFAULT_WINDOW_DAYS)
}

/// Calcula a média aritmética de um vetor de valores.
fn calculate_mean(values: &[f64]) -> Option<f64> {
    if values.is_empty() {
        None
    } else {
        let sum: f64 = values.iter().sum();
        Some(sum / values.len() as f64)
    }
}

/// Calcula o desvio padrão amostral a partir da média fornecida.
fn calculate_sample_stddev(values: &[f64], mean: f64) -> f64 {
    if values.len() <= 1 {
        0.0
    } else {
        let variance_sum: f64 = values.iter().map(|&x| (x - mean).powi(2)).sum();
        (variance_sum / (values.len() - 1) as f64).sqrt()
    }
}

/// Calcula a baseline estatística a partir dos buckets horários da janela.
async fn compute_for_monitor<C>(db: &C, monitor_id: i64, days: i64) -> AppResult<MonitorBaseline>
where
    C: ConnectionTrait,
{
    let since = Utc::now() - chrono::Duration::days(days);
    let buckets = monitor_results_hourly::Entity::find()
        .filter(monitor_results_hourly::Column::MonitorId.eq(monitor_id))
        .filter(monitor_results_hourly::Column::Bucket.gte(since))
        .order_by_asc(monitor_results_hourly::Column::Bucket)
        .all(db)
        .await?;

    if buckets.len() < MIN_BUCKETS_FOR_BASELINE {
        return Ok(MonitorBaseline::default());
    }

    let mut latencies = Vec::with_capacity(buckets.len());
    let mut packet_losses = Vec::with_capacity(buckets.len());
    let mut uptimes = Vec::with_capacity(buckets.len());

    for bucket in &buckets {
        if let Some(avg) = bucket
            .avg_latency_ms
            .filter(|value| value.is_finite() && *value >= 0.0)
        {
            latencies.push(avg);
        }

        if bucket.total_checks > 0 {
            let decisive = bucket.up_checks + bucket.down_checks;
            if decisive > 0 {
                let uptime = f64::from(bucket.up_checks) * 100.0 / f64::from(decisive);
                uptimes.push(uptime);
            }

            let loss = f64::from(bucket.down_checks) * 100.0 / f64::from(bucket.total_checks);
            packet_losses.push(loss);
        }
    }

    if latencies.is_empty() && uptimes.is_empty() && packet_losses.is_empty() {
        return Ok(MonitorBaseline::default());
    }

    let (latency_baseline_ms, latency_stddev_ms, latency_upper_band_ms, latency_lower_band_ms) =
        if let Some(mean) = calculate_mean(&latencies) {
            let stddev = calculate_sample_stddev(&latencies, mean);
            let upper = mean + SIGMA_ANOMALY_MULTIPLIER * stddev;
            let lower = (mean - SIGMA_ANOMALY_MULTIPLIER * stddev).max(0.0);
            (Some(mean), Some(stddev), Some(upper), Some(lower))
        } else {
            (None, None, None, None)
        };

    let (packet_loss_baseline_percent, packet_loss_stddev_percent, packet_loss_upper_band_percent) =
        if let Some(mean) = calculate_mean(&packet_losses) {
            let stddev = calculate_sample_stddev(&packet_losses, mean);
            let upper = (mean + SIGMA_ANOMALY_MULTIPLIER * stddev).min(100.0);
            (Some(mean), Some(stddev), Some(upper))
        } else {
            (None, None, None)
        };

    let (uptime_baseline_percent, uptime_stddev_percent) =
        if let Some(mean) = calculate_mean(&uptimes) {
            let stddev = calculate_sample_stddev(&uptimes, mean);
            (Some(mean), Some(stddev))
        } else {
            (None, None)
        };

    Ok(MonitorBaseline {
        latency_baseline_ms,
        latency_stddev_ms,
        latency_deviation_percent: None,
        latency_z_score: None,
        latency_upper_band_ms,
        latency_lower_band_ms,
        is_latency_anomaly: None,
        packet_loss_baseline_percent,
        packet_loss_stddev_percent,
        packet_loss_deviation_percent: None,
        packet_loss_z_score: None,
        packet_loss_upper_band_percent,
        is_packet_loss_anomaly: None,
        uptime_baseline_percent,
        uptime_stddev_percent,
        uptime_deviation_percent: None,
        uptime_z_score: None,
        sample_count: buckets.len(),
        window_days: days,
    })
}

/// Enriquece uma baseline já calculada com os desvios e Z-Scores em relação ao
/// valor atual.
#[must_use]
pub fn with_current_value(
    baseline: &MonitorBaseline,
    latency_ms: Option<f64>,
    packet_loss_percent: Option<f64>,
    uptime_percent: Option<f64>,
) -> MonitorBaseline {
    let latency_z = calculate_z_score(
        latency_ms,
        baseline.latency_baseline_ms,
        baseline.latency_stddev_ms,
        MIN_LATENCY_VARIANCE_FLOOR_MS,
    );
    let packet_loss_z = calculate_z_score(
        packet_loss_percent,
        baseline.packet_loss_baseline_percent,
        baseline.packet_loss_stddev_percent,
        MIN_PERCENT_VARIANCE_FLOOR,
    );
    let uptime_z = calculate_uptime_z_score(
        uptime_percent,
        baseline.uptime_baseline_percent,
        baseline.uptime_stddev_percent,
        MIN_PERCENT_VARIANCE_FLOOR,
    );

    let is_latency_anomaly = latency_z.map(|z| z >= SIGMA_ANOMALY_MULTIPLIER);
    let is_packet_loss_anomaly = packet_loss_z.map(|z| z >= SIGMA_ANOMALY_MULTIPLIER);

    MonitorBaseline {
        latency_baseline_ms: baseline.latency_baseline_ms,
        latency_stddev_ms: baseline.latency_stddev_ms,
        latency_deviation_percent: deviation_percent(latency_ms, baseline.latency_baseline_ms),
        latency_z_score: latency_z,
        latency_upper_band_ms: baseline.latency_upper_band_ms,
        latency_lower_band_ms: baseline.latency_lower_band_ms,
        is_latency_anomaly,
        packet_loss_baseline_percent: baseline.packet_loss_baseline_percent,
        packet_loss_stddev_percent: baseline.packet_loss_stddev_percent,
        packet_loss_deviation_percent: absolute_deviation_percent(
            packet_loss_percent,
            baseline.packet_loss_baseline_percent,
        ),
        packet_loss_z_score: packet_loss_z,
        packet_loss_upper_band_percent: baseline.packet_loss_upper_band_percent,
        is_packet_loss_anomaly,
        uptime_baseline_percent: baseline.uptime_baseline_percent,
        uptime_stddev_percent: baseline.uptime_stddev_percent,
        uptime_deviation_percent: uptime_deviation_percent(
            uptime_percent,
            baseline.uptime_baseline_percent,
        ),
        uptime_z_score: uptime_z,
        sample_count: baseline.sample_count,
        window_days: baseline.window_days,
    }
}

/// Calcula o Z-Score para métricas onde aumento indica degradação.
fn calculate_z_score(
    current: Option<f64>,
    baseline_mean: Option<f64>,
    baseline_stddev: Option<f64>,
    variance_floor: f64,
) -> Option<f64> {
    match (current, baseline_mean, baseline_stddev) {
        (Some(current), Some(mean), Some(stddev))
            if current.is_finite() && mean.is_finite() && stddev.is_finite() =>
        {
            let effective_sigma = stddev.max(variance_floor);
            Some((current - mean) / effective_sigma)
        }
        _ => None,
    }
}

/// Calcula o Z-Score de queda de uptime (onde valor abaixo da baseline indica degradação).
fn calculate_uptime_z_score(
    current: Option<f64>,
    baseline_mean: Option<f64>,
    baseline_stddev: Option<f64>,
    variance_floor: f64,
) -> Option<f64> {
    match (current, baseline_mean, baseline_stddev) {
        (Some(current), Some(mean), Some(stddev))
            if current.is_finite() && mean.is_finite() && stddev.is_finite() =>
        {
            let effective_sigma = stddev.max(variance_floor);
            Some(((mean - current).max(0.0)) / effective_sigma)
        }
        _ => None,
    }
}

fn deviation_percent(current: Option<f64>, baseline: Option<f64>) -> Option<f64> {
    match (current, baseline) {
        (Some(current), Some(baseline)) if baseline > 0.0 && current.is_finite() => {
            Some(((current - baseline) / baseline) * 100.0)
        }
        _ => None,
    }
}

fn absolute_deviation_percent(current: Option<f64>, baseline: Option<f64>) -> Option<f64> {
    match (current, baseline) {
        (Some(current), Some(baseline)) if current.is_finite() && baseline.is_finite() => {
            Some((current - baseline).abs())
        }
        _ => None,
    }
}

fn uptime_deviation_percent(current: Option<f64>, baseline: Option<f64>) -> Option<f64> {
    match (current, baseline) {
        (Some(current), Some(baseline)) if current.is_finite() && baseline.is_finite() => {
            Some((baseline - current).max(0.0))
        }
        _ => None,
    }
}

/// O que a última checagem representa em latência, perda e disponibilidade.
///
/// A checagem isolada não mede perda: `down` conta como 100%, `warning` como
/// degradação parcial (20%) e o resto como 0%.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct CurrentReading {
    pub latency_ms: Option<f64>,
    pub packet_loss_percent: Option<f64>,
    pub uptime_percent: Option<f64>,
}

impl CurrentReading {
    #[must_use]
    pub fn from_result(result: Option<&monitor_results::Model>) -> Self {
        let Some(result) = result else {
            return Self::default();
        };
        let loss = match result.status.as_str() {
            "down" => 100.0,
            "warning" => 20.0,
            _ => 0.0,
        };
        let uptime = if result.status == "up" { 100.0 } else { 0.0 };
        Self {
            latency_ms: result.latency_ms,
            packet_loss_percent: Some(loss),
            uptime_percent: Some(uptime),
        }
    }
}

/// Baseline do monitor comparada com a checagem mais recente.
#[derive(Debug, Clone)]
pub struct BaselineSnapshot {
    /// Baseline pura, como sai do histórico.
    pub baseline: MonitorBaseline,
    /// Baseline com desvios e Z-Scores do valor atual.
    pub enriched: MonitorBaseline,
    pub current: CurrentReading,
    pub latest: Option<monitor_results::Model>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn checagem(status: &str, latency: Option<f64>) -> monitor_results::Model {
        let now = Utc::now().into();
        monitor_results::Model {
            id: 1,
            monitor_id: 1,
            probe_id: None,
            status: status.into(),
            started_at: now,
            finished_at: now,
            duration_ms: 10,
            latency_ms: latency,
            message: None,
            data: None,
            created_at: now,
        }
    }

    #[test]
    fn leitura_atual_traduz_o_status_da_ultima_checagem() {
        assert_eq!(CurrentReading::from_result(None), CurrentReading::default());

        let up = CurrentReading::from_result(Some(&checagem("up", Some(12.0))));
        assert_eq!(up.latency_ms, Some(12.0));
        assert_eq!(up.packet_loss_percent, Some(0.0));
        assert_eq!(up.uptime_percent, Some(100.0));

        let warning = CurrentReading::from_result(Some(&checagem("warning", Some(90.0))));
        assert_eq!(warning.packet_loss_percent, Some(20.0));
        assert_eq!(warning.uptime_percent, Some(0.0));

        let down = CurrentReading::from_result(Some(&checagem("down", None)));
        assert_eq!(down.packet_loss_percent, Some(100.0));
    }

    #[test]
    fn desvio_percentual_acima_da_baseline() {
        let baseline = MonitorBaseline {
            latency_baseline_ms: Some(100.0),
            latency_stddev_ms: Some(10.0),
            ..Default::default()
        };
        let enriched = with_current_value(&baseline, Some(150.0), None, None);
        assert_eq!(enriched.latency_deviation_percent, Some(50.0));
        assert_eq!(enriched.latency_z_score, Some(5.0));
        assert_eq!(enriched.is_latency_anomaly, Some(true));
    }

    #[test]
    fn z_score_com_piso_de_variancia() {
        // Quando stddev é 0.0 (todos os buckets idênticos a 20 ms), o piso de 0.5 ms evita divisão por zero.
        let baseline = MonitorBaseline {
            latency_baseline_ms: Some(20.0),
            latency_stddev_ms: Some(0.0),
            ..Default::default()
        };
        let enriched = with_current_value(&baseline, Some(22.0), None, None);
        // (22 - 20) / 0.5 = 4.0
        assert_eq!(enriched.latency_z_score, Some(4.0));
        assert_eq!(enriched.is_latency_anomaly, Some(true));

        let stable = with_current_value(&baseline, Some(20.5), None, None);
        // (20.5 - 20) / 0.5 = 1.0 -> não anômalo (< 3.0)
        assert_eq!(stable.latency_z_score, Some(1.0));
        assert_eq!(stable.is_latency_anomaly, Some(false));
    }

    #[test]
    fn desvio_de_perda_e_absoluto_e_z_score() {
        let baseline = MonitorBaseline {
            packet_loss_baseline_percent: Some(2.0),
            packet_loss_stddev_percent: Some(1.0),
            ..Default::default()
        };
        let enriched = with_current_value(&baseline, None, Some(6.0), None);
        assert_eq!(enriched.packet_loss_deviation_percent, Some(4.0));
        assert_eq!(enriched.packet_loss_z_score, Some(4.0));
        assert_eq!(enriched.is_packet_loss_anomaly, Some(true));
    }

    #[test]
    fn desvio_de_uptime_e_queda_em_relacao_a_baseline() {
        let baseline = MonitorBaseline {
            uptime_baseline_percent: Some(99.9),
            uptime_stddev_percent: Some(0.5),
            ..Default::default()
        };
        let enriched = with_current_value(&baseline, None, None, Some(98.0));
        assert!(enriched
            .uptime_deviation_percent
            .is_some_and(|value| (value - 1.9).abs() < 0.001));
        assert!(enriched
            .uptime_z_score
            .is_some_and(|value| (value - 3.8).abs() < 0.001));

        let above_baseline = with_current_value(&baseline, None, None, Some(100.0));
        assert_eq!(above_baseline.uptime_deviation_percent, Some(0.0));
        assert_eq!(above_baseline.uptime_z_score, Some(0.0));
    }

    #[test]
    fn baseline_vazia_quando_sem_dados_suficientes() {
        let empty = MonitorBaseline::default();
        assert!(empty.is_empty());
        let enriched = with_current_value(&empty, Some(150.0), Some(5.0), Some(98.0));
        assert!(enriched.is_empty());
        assert_eq!(enriched.is_latency_anomaly, None);
    }

    // --- Cache em memória ------------------------------------------------------
    //
    // A validade recebe o instante de quem chama: o TTL de uma hora é testado
    // sem esperar uma hora.

    fn com_latencia(ms: f64) -> MonitorBaseline {
        MonitorBaseline {
            latency_baseline_ms: Some(ms),
            ..MonitorBaseline::default()
        }
    }

    #[test]
    fn a_baseline_guardada_vale_ate_o_ttl_e_nao_depois() {
        let cache = BaselineCache::default();
        let t0 = Instant::now();
        let ttl = Duration::from_secs(CACHE_TTL_SECONDS);
        cache.store((1, 7), com_latencia(20.0), t0).unwrap();

        assert_eq!(
            cache
                .fresh((1, 7), t0 + ttl - Duration::from_secs(1))
                .unwrap(),
            Some(com_latencia(20.0))
        );
        assert_eq!(cache.fresh((1, 7), t0 + ttl).unwrap(), None);
    }

    #[test]
    fn a_janela_faz_parte_da_chave() {
        // Trocar `BASELINE_WINDOW_DAYS` não pode servir a baseline de 7 dias
        // como se fosse a de 30.
        let cache = BaselineCache::default();
        let t0 = Instant::now();
        cache.store((1, 7), com_latencia(20.0), t0).unwrap();
        assert_eq!(cache.fresh((1, 30), t0).unwrap(), None);
    }

    #[test]
    fn cheio_o_cache_descarta_primeiro_o_vencido_e_depois_o_mais_antigo() {
        let cache = BaselineCache::default();
        let t0 = Instant::now();
        let ttl = Duration::from_secs(CACHE_TTL_SECONDS);
        let total = i64::try_from(MAX_CACHE_ENTRIES).unwrap();
        // A entrada 0 é a mais antiga; as outras nascem um segundo depois.
        cache.store((0, 7), com_latencia(1.0), t0).unwrap();
        for monitor in 1..total {
            cache
                .store((monitor, 7), com_latencia(1.0), t0 + Duration::from_secs(1))
                .unwrap();
        }

        // Ninguém venceu: sai a mais antiga para a nova caber.
        cache
            .store((total, 7), com_latencia(2.0), t0 + Duration::from_secs(2))
            .unwrap();
        assert_eq!(cache.lock().unwrap().len(), MAX_CACHE_ENTRIES);
        assert_eq!(
            cache.fresh((0, 7), t0 + Duration::from_secs(2)).unwrap(),
            None
        );

        // Todas venceram: a varredura abre espaço sem descartar a esmo.
        let depois = t0 + ttl + Duration::from_secs(10);
        cache
            .store((total + 1, 7), com_latencia(3.0), depois)
            .unwrap();
        assert_eq!(cache.lock().unwrap().len(), 1);
    }

    #[test]
    fn limpar_esquece_tudo_e_os_clones_veem_o_mesmo_cache() {
        let cache = BaselineCache::default();
        let do_motor = cache.clone();
        let t0 = Instant::now();
        cache.store((1, 7), com_latencia(20.0), t0).unwrap();
        assert!(do_motor.fresh((1, 7), t0).unwrap().is_some());

        cache.clear();
        assert_eq!(do_motor.fresh((1, 7), t0).unwrap(), None);
    }
}
