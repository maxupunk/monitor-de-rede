//! Detector 5: Desvio de baseline por horário (`hourly_baseline_deviation`).
//!
//! Evolui o modelo estatístico de `services/alerts/baseline.rs` e
//! `services/monitoring/heatmap.rs` (`get_hourly_pattern`): estratifica por
//! `(target_id, metric, DayKind::{Weekday, Weekend}, local_hour 0..23)` usando
//! **mediana + MAD escalado** ($1{,}4826 \times \text{MAD}$) com piso de
//! variância e piso absoluto de volume, evitando tanto falsos positivos no
//! horário de pico quanto cegueira para exfiltração na madrugada.

use chrono::{DateTime, Datelike, FixedOffset, Timelike, Utc, Weekday};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map};
use ts_rs::TS;

use crate::{
    detection::{
        suppressions::{is_suppressed, SuppressionRule, SuppressionSubject},
        types::{SuggestedAction, ThreatFinding, ThreatKind, ThreatSeverity},
    },
    model::QuickBlockDirection,
};

/// Mínimo de amostras históricas fechadas do mesmo slot `(day_kind, hour)`.
pub const MIN_SAME_HOUR_SAMPLES: usize = 4;
/// Multiplicador do MAD para escala compatível com desvio padrão normal.
pub const MAD_NORMAL_SCALE: f64 = 1.4826;
/// Limiar padrão de Z-Score robusto.
pub const BASELINE_Z_THRESHOLD: f64 = 3.5;
/// Limiar de saída (histerese de recuperação).
pub const BASELINE_RECOVERY_Z: f64 = 2.5;
/// Razão mínima em relação à mediana (`atual >= 3.0× mediana`).
pub const BASELINE_RATIO_THRESHOLD: f64 = 3.0;

/// Piso absoluto na janela de 15 min projetada por hora:
/// 25 MiB em 15 min ≈ 100 MiB/h; 1.000 conexões em 15 min ≈ 4.000/h; 2.000 drops ≈ 8.000/h.
pub const MIN_ABS_BYTES_PER_HOUR: f64 = 100.0 * 1_048_576.0;
pub const MIN_ABS_NEW_CONNS_PER_HOUR: f64 = 4_000.0;
pub const MIN_ABS_DROPPED_CONNS_PER_HOUR: f64 = 8_000.0;

/// Métrica horária monitorada pela baseline estratificada.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum HourlyMetric {
    BytesOut,
    BytesIn,
    NewConns,
    DroppedConns,
}

impl HourlyMetric {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BytesOut => "bytes_out",
            Self::BytesIn => "bytes_in",
            Self::NewConns => "new_conns",
            Self::DroppedConns => "dropped_conns",
        }
    }

    #[must_use]
    pub const fn label_pt(self) -> &'static str {
        match self {
            Self::BytesOut => "tráfego de saída (bytes/h)",
            Self::BytesIn => "tráfego de entrada (bytes/h)",
            Self::NewConns => "novas conexões/h",
            Self::DroppedConns => "conexões bloqueadas/h",
        }
    }

    #[must_use]
    pub fn variance_floor(self, median: f64) -> f64 {
        let base: f64 = match self {
            Self::BytesOut | Self::BytesIn => 2.0 * 1_048_576.0, // 2 MiB/h
            Self::NewConns | Self::DroppedConns => 100.0,
        };
        base.max(0.15 * median)
    }

    #[must_use]
    pub const fn absolute_relevance_floor(self) -> f64 {
        match self {
            Self::BytesOut | Self::BytesIn => MIN_ABS_BYTES_PER_HOUR,
            Self::NewConns => MIN_ABS_NEW_CONNS_PER_HOUR,
            Self::DroppedConns => MIN_ABS_DROPPED_CONNS_PER_HOUR,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum DayKind {
    Weekday,
    Weekend,
}

impl DayKind {
    #[must_use]
    pub const fn from_weekday(w: Weekday) -> Self {
        match w {
            Weekday::Sat | Weekday::Sun => Self::Weekend,
            _ => Self::Weekday,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Weekday => "weekday",
            Self::Weekend => "weekend",
        }
    }
}

/// Bucket horário histórico de `firewall_traffic_hourly`.
#[derive(Debug, Clone, Copy)]
pub struct HourlyBucketSample {
    pub bucket_utc: DateTime<Utc>,
    pub bytes_in: u64,
    pub bytes_out: u64,
    pub new_conns: u64,
    pub dropped_conns: u64,
}

impl HourlyBucketSample {
    #[must_use]
    pub const fn value_of(&self, metric: HourlyMetric) -> f64 {
        match metric {
            HourlyMetric::BytesOut => self.bytes_out as f64,
            HourlyMetric::BytesIn => self.bytes_in as f64,
            HourlyMetric::NewConns => self.new_conns as f64,
            HourlyMetric::DroppedConns => self.dropped_conns as f64,
        }
    }
}

/// Estatística robusta de um slot `(day_kind, local_hour)`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HourlySlotStats {
    pub day_kind: DayKind,
    pub local_hour: u8,
    pub sample_count: usize,
    pub median: f64,
    pub scaled_mad: f64,
    pub upper_band: f64,
}

/// Calcula mediana e MAD escalado para um vetor de amostras.
#[must_use]
pub fn compute_slot_stats(
    day_kind: DayKind,
    local_hour: u8,
    metric: HourlyMetric,
    values: &[f64],
) -> Option<HourlySlotStats> {
    if values.len() < MIN_SAME_HOUR_SAMPLES {
        return None;
    }
    let median = median_of(values)?;
    let abs_devs: Vec<f64> = values.iter().map(|v| (v - median).abs()).collect();
    let mad = median_of(&abs_devs).unwrap_or(0.0);
    let scaled_mad = MAD_NORMAL_SCALE * mad;
    let effective_spread = scaled_mad.max(metric.variance_floor(median));
    let upper_band = median + BASELINE_Z_THRESHOLD * effective_spread;

    Some(HourlySlotStats {
        day_kind,
        local_hour,
        sample_count: values.len(),
        median,
        scaled_mad,
        upper_band,
    })
}

/// Extrai todas as amostras do mesmo `(day_kind, local_hour)` no fuso `tz`,
/// excluindo a hora em curso (`current_hour_start_utc`) para nunca contaminar
/// a baseline com a própria anomalia (mesmo princípio de `baseline.rs`).
#[must_use]
pub fn compute_stats_from_buckets(
    buckets: &[HourlyBucketSample],
    metric: HourlyMetric,
    tz: FixedOffset,
    now_utc: DateTime<Utc>,
) -> Option<HourlySlotStats> {
    let local_now = now_utc.with_timezone(&tz);
    let target_day_kind = DayKind::from_weekday(local_now.weekday());
    let target_hour = local_now.hour() as u8;
    let current_hour_floor = now_utc
        .with_minute(0)
        .and_then(|t| t.with_second(0))
        .and_then(|t| t.with_nanosecond(0))
        .unwrap_or(now_utc);

    let values: Vec<f64> = buckets
        .iter()
        .filter(|b| b.bucket_utc < current_hour_floor)
        .filter(|b| {
            let local = b.bucket_utc.with_timezone(&tz);
            DayKind::from_weekday(local.weekday()) == target_day_kind
                && (local.hour() as u8) == target_hour
        })
        .map(|b| b.value_of(metric))
        .collect();

    compute_slot_stats(target_day_kind, target_hour, metric, &values)
}

/// Entrada de avaliação do detector de baseline horária.
#[derive(Debug, Clone)]
pub struct HourlyBaselineEvaluationInput {
    pub target_id: i64,
    pub target_name: String,
    pub site_id: Option<i64>,
    pub device_id: Option<i64>,
    pub metric: HourlyMetric,
    /// Taxa atual projetada para 1 h (ex.: soma dos últimos 15 min × 4).
    pub current_hourly_rate: f64,
    /// Volume real já transferido na janela atual (para checar ≥ 100 MiB na madrugada).
    pub current_window_bytes: u64,
    /// `true` quando há backup de banco, migração Docker ou janela de manutenção ativa.
    pub explained_by_maintenance_or_backup: bool,
    /// Destino externo dominante (se 1 IP responde por ≥ 70% do desvio).
    pub dominant_dest_ip: Option<String>,
}

/// Avalia se `current_hourly_rate` viola a baseline do slot horário atual.
#[must_use]
pub fn evaluate_hourly_baseline(
    input: &HourlyBaselineEvaluationInput,
    stats: Option<HourlySlotStats>,
    suppressions: &[SuppressionRule],
    now: DateTime<Utc>,
) -> Option<ThreatFinding> {
    if input.explained_by_maintenance_or_backup {
        return None;
    }
    let stats = stats?;
    let slot_label = format!("{}:{:02}", stats.day_kind.as_str(), stats.local_hour);

    let subject = SuppressionSubject {
        target_id: input.target_id,
        threat_kind: Some(ThreatKind::HourlyBaselineDeviation),
        hourly_slot: Some(&slot_label),
        ..Default::default()
    };
    if is_suppressed(&subject, suppressions, now) {
        return None;
    }

    let floor = input.metric.variance_floor(stats.median);
    let effective_spread = stats.scaled_mad.max(floor);
    let z_robust = (input.current_hourly_rate - stats.median) / effective_spread;
    let ratio = input.current_hourly_rate / stats.median.max(1.0);

    // T-08: emite recuperação explícita quando retorna abaixo da banda 2.5σ,
    // permitindo ao motor de alertas resolver o alerta aberto deste slot horário.
    if z_robust < BASELINE_RECOVERY_Z {
        let z_rounded = (z_robust * 100.0).round() / 100.0;
        let mut metric_facts = Map::new();
        metric_facts.insert("firewallBaselineZScore".into(), json!(z_rounded));
        let mut evidence = Map::new();
        evidence.insert("metric".into(), json!(input.metric.as_str()));
        evidence.insert("dayKind".into(), json!(stats.day_kind.as_str()));
        evidence.insert("localHour".into(), json!(stats.local_hour));
        evidence.insert("zRobust".into(), json!(z_rounded));
        return Some(ThreatFinding {
            kind: ThreatKind::HourlyBaselineDeviation,
            target_id: input.target_id,
            target_name: input.target_name.clone(),
            site_id: input.site_id,
            device_id: input.device_id,
            scope_suffix: format!("{}:{:02}", input.metric.as_str(), stats.local_hour),
            is_fleet_scope: false,
            severity: ThreatSeverity::Info,
            score: 0.0,
            message: format!(
                "Volume normalizado às {:02}h em {} ({}, {z_rounded:.1}σ).",
                stats.local_hour,
                input.target_name,
                input.metric.label_pt()
            ),
            source_ip: None,
            dest_ip: None,
            dest_port: None,
            proto: None,
            country: None,
            asn: None,
            asn_org: None,
            reputation_feed: None,
            metric_facts,
            evidence,
            suggested_actions: Vec::new(),
            recovered: true,
            refresh_open: false,
            detected_at: now,
        });
    }

    let meets_trigger = z_robust >= BASELINE_Z_THRESHOLD
        && ratio >= BASELINE_RATIO_THRESHOLD
        && input.current_hourly_rate >= input.metric.absolute_relevance_floor();

    if !meets_trigger {
        return None;
    }

    // Saída anômala em horário historicamente ocioso (mediana < 20 MiB/h) com Z ≥ 5 e ≥ 100 MiB -> CRITICAL.
    let nocturnal_exfiltration = input.metric == HourlyMetric::BytesOut
        && stats.median < 20.0 * 1_048_576.0
        && z_robust >= 5.0
        && input.current_window_bytes >= 100 * 1_048_576;

    let severity = if nocturnal_exfiltration {
        ThreatSeverity::Critical
    } else {
        ThreatSeverity::Warning
    };
    let score = if nocturnal_exfiltration {
        0.95
    } else {
        (z_robust / 6.0).clamp(0.70, 0.89)
    };

    let z_rounded = (z_robust * 100.0).round() / 100.0;
    let ratio_rounded = (ratio * 10.0).round() / 10.0;

    let mut metric_facts = Map::new();
    metric_facts.insert("firewallBaselineZScore".into(), json!(z_rounded));

    let mut evidence = Map::new();
    evidence.insert("metric".into(), json!(input.metric.as_str()));
    evidence.insert("dayKind".into(), json!(stats.day_kind.as_str()));
    evidence.insert("localHour".into(), json!(stats.local_hour));
    evidence.insert("sampleCount".into(), json!(stats.sample_count));
    evidence.insert("baselineMedian".into(), json!(stats.median.round()));
    evidence.insert(
        "currentHourlyRate".into(),
        json!(input.current_hourly_rate.round()),
    );
    evidence.insert("zRobust".into(), json!(z_rounded));
    evidence.insert("ratio".into(), json!(ratio_rounded));
    evidence.insert(
        "nocturnalExfiltration".into(),
        json!(nocturnal_exfiltration),
    );

    let mut actions = vec![SuggestedAction::filter_traffic(
        input.target_id,
        input.dominant_dest_ip.as_deref(),
    )];
    if let Some(dom_ip) = &input.dominant_dest_ip {
        actions.push(SuggestedAction::quick_block_ip(
            dom_ip.clone(),
            QuickBlockDirection::Egress,
            Some(3_600),
            false,
        ));
    }
    actions.push(SuggestedAction::AddSuppression {
        label: format!("Tráfego previsto neste horário ({:02}h)", stats.local_hour),
        requires_admin: true,
        match_type: "hourly_slot".to_owned(),
        match_value: slot_label,
    });

    let message = format!(
        "Desvio de baseline às {:02}h em {} ({}): {:.1}× acima da mediana histórica ({z_rounded:.1}σ).",
        stats.local_hour,
        input.target_name,
        input.metric.label_pt(),
        ratio_rounded
    );

    Some(ThreatFinding {
        kind: ThreatKind::HourlyBaselineDeviation,
        target_id: input.target_id,
        target_name: input.target_name.clone(),
        site_id: input.site_id,
        device_id: input.device_id,
        scope_suffix: format!("{}:{:02}", input.metric.as_str(), stats.local_hour),
        is_fleet_scope: false,
        severity,
        score: (score * 100.0).round() / 100.0,
        message,
        source_ip: None,
        dest_ip: input.dominant_dest_ip.clone(),
        dest_port: None,
        proto: None,
        country: None,
        asn: None,
        asn_org: None,
        reputation_feed: None,
        metric_facts,
        evidence,
        suggested_actions: actions,
        recovered: false,
        refresh_open: true,
        detected_at: now,
    })
}

/// Constrói o perfil de 24 horas (0..23) de um alvo para a ferramenta IA
/// `get_firewall_hourly_pattern`.
#[must_use]
pub fn build_hourly_pattern_profile(
    buckets: &[HourlyBucketSample],
    metric: HourlyMetric,
    day_kind: DayKind,
    tz: FixedOffset,
) -> Vec<Option<HourlySlotStats>> {
    let mut by_hour: [Vec<f64>; 24] = std::array::from_fn(|_| Vec::new());
    for b in buckets {
        let local = b.bucket_utc.with_timezone(&tz);
        if DayKind::from_weekday(local.weekday()) == day_kind {
            by_hour[local.hour() as usize].push(b.value_of(metric));
        }
    }
    (0u8..24)
        .map(|h| compute_slot_stats(day_kind, h, metric, &by_hour[usize::from(h)]))
        .collect()
}

pub(crate) fn median_of(values: &[f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let mut sorted: Vec<f64> = values.iter().copied().filter(|v| v.is_finite()).collect();
    if sorted.is_empty() {
        return None;
    }
    sorted.sort_by(f64::total_cmp);
    let mid = sorted.len() / 2;
    if sorted.len() % 2 == 1 {
        Some(sorted[mid])
    } else {
        Some((sorted[mid - 1] + sorted[mid]) / 2.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detecta_exfiltracao_na_madrugada_e_ignora_backup_ou_poucas_amostras() {
        let now = Utc::now();
        // Menos de 4 amostras -> None (learning).
        assert!(compute_slot_stats(
            DayKind::Weekday,
            3,
            HourlyMetric::BytesOut,
            &[1.0, 2.0, 3.0]
        )
        .is_none());

        // Madrugada historicamente calma (~5 MiB/h), com 1 outlier antigo de 500 MiB/h (MAD resiste!).
        let mib = 1_048_576.0;
        let stats = compute_slot_stats(
            DayKind::Weekday,
            3,
            HourlyMetric::BytesOut,
            &[4.0 * mib, 5.0 * mib, 5.5 * mib, 6.0 * mib, 500.0 * mib],
        )
        .expect("slot calculado");
        assert!((stats.median - 5.5 * mib).abs() < 1.0);

        // Exfiltração de 200 MiB às 03h -> CRITICAL!
        let input = HourlyBaselineEvaluationInput {
            target_id: 1,
            target_name: "srv-db".into(),
            site_id: Some(1),
            device_id: Some(1),
            metric: HourlyMetric::BytesOut,
            current_hourly_rate: 800.0 * mib,
            current_window_bytes: 200 * 1_048_576,
            explained_by_maintenance_or_backup: false,
            dominant_dest_ip: Some("45.33.32.88".into()),
        };
        let hit = evaluate_hourly_baseline(&input, Some(stats), &[], now).expect("deve disparar");
        assert_eq!(hit.severity, ThreatSeverity::Critical);
        assert_eq!(hit.evidence["nocturnalExfiltration"], json!(true));

        // Mesmo pico durante backup agendado -> silenciado (sem falso positivo).
        let mut during_backup = input.clone();
        during_backup.explained_by_maintenance_or_backup = true;
        assert!(evaluate_hourly_baseline(&during_backup, Some(stats), &[], now).is_none());

        // Pico pequeno abaixo do piso absoluto (ex.: 5 MiB -> 25 MiB/h) -> ignorado.
        let mut small = input;
        small.current_hourly_rate = 25.0 * mib;
        small.current_window_bytes = 6 * 1_048_576;
        assert!(evaluate_hourly_baseline(&small, Some(stats), &[], now).is_none());
    }
}
