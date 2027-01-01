//! Memória de processo dos detectores de ameaça (ADR 028).
//!
//! Zero `static` de domínio: [`ThreatDetectionMemory`] é composta dentro de
//! [`crate::memory::FirewallMemory`] via [`crate::memory::FirewallMemory::attach`]
//! e limpa integralmente em `IdKeyedMemories::invalidate` (restore de backup,
//! truncate ou reset).
//!
//! Todas as estruturas possuem teto rígido de cardinalidade para impedir
//! exaustão de RAM sob DDoS.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    net::IpAddr,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use chrono::{DateTime, Utc};
use netmonitor_core::memory::IdKeyedMemory;

use super::types::ThreatKind;

/// Teto de origens rastreadas por alvo na janela de varredura de portas.
pub const MAX_SCAN_SOURCES_PER_TARGET: usize = 2_048;
/// Teto global de origens rastreadas em `fleet_scan` (sweep horizontal multi-alvo).
pub const MAX_FLEET_SCAN_SOURCES: usize = 4_096;
/// Teto de pares `(src_ip, port)` por alvo na janela de força bruta.
pub const MAX_BRUTE_KEYS_PER_TARGET: usize = 1_024;
/// Teto global de tuplas de beaconing mantidas em memória.
pub const MAX_BEACON_TUPLES: usize = 4_096;
/// Tamanho do anel circular de timestamps por tupla de beaconing.
/// 256 amostras permitem cobrir > 30 min mesmo para beacons rápidos de 10 s–60 s (T-07a).
pub const BEACON_RING_CAPACITY: usize = 256;
/// Teto de entradas no cache de baseline horária (TTL 1 h).
pub const MAX_HOURLY_BASELINE_CACHE: usize = 2_048;
/// TTL do cache de baseline horária e do conjunto GeoIP/ASN conhecidos.
pub const BASELINE_CACHE_TTL_SECS: u64 = 3_600;
/// Teto de alertas individuais abertos por `(target_id, threat_kind)` antes de
/// colapsar em alerta distribuído (`distributed_collapse_guard`).
pub const MAX_PER_IP_OPEN_ALERTS_PER_TARGET: usize = 10;
/// TTL (10 min) para expirar entradas inativas da guarda de colapso distribuído,
/// evitando que alvos fiquem presos em modo distribuído após incidentes antigos.
pub const DISTRIBUTED_COLLAPSE_TTL_SECS: i64 = 600;

/// Estado de uma origem em varredura de portas num alvo.
#[derive(Debug, Clone, Default)]
pub struct ScanSourceState {
    pub ports: HashSet<u16>,
    pub stealth_hits: u32,
    pub total_hits: u64,
    pub first_seen: Option<DateTime<Utc>>,
    pub last_seen: Option<DateTime<Utc>>,
}

/// Estado de uma origem em força bruta num alvo.
#[derive(Debug, Clone, Default)]
pub struct BruteSourceState {
    pub attempts: VecDeque<DateTime<Utc>>,
    pub services: HashSet<String>,
    pub users: HashSet<String>,
    pub last_burst_at: Option<DateTime<Utc>>,
}

/// Estado de sustentação de flood por `(target_id, flood_kind)`.
#[derive(Debug, Clone, Default)]
pub struct FloodSustainState {
    pub consecutive_above: u32,
    pub consecutive_below: u32,
    pub active: bool,
    /// `true` apenas no tick em que o flood transita de `active = true` para `false`.
    pub just_recovered: bool,
    pub last_updated: Option<DateTime<Utc>>,
}

/// Anel de observações outbound para detecção de beaconing.
#[derive(Debug, Clone, Default)]
pub struct BeaconTupleState {
    pub timestamps: VecDeque<DateTime<Utc>>,
    pub bytes_out_samples: VecDeque<u64>,
    pub last_seen: Option<DateTime<Utc>>,
}

impl BeaconTupleState {
    pub fn record(&mut self, at: DateTime<Utc>, bytes_out: u64, max_window_secs: i64) {
        let cutoff = at - chrono::Duration::seconds(max_window_secs);
        while let Some(&front) = self.timestamps.front() {
            if front < cutoff {
                self.timestamps.pop_front();
                self.bytes_out_samples.pop_front();
            } else {
                break;
            }
        }
        // Evita duplicata exata no mesmo segundo.
        if self.timestamps.back().is_some_and(|&last| last >= at) {
            return;
        }
        if self.timestamps.len() >= BEACON_RING_CAPACITY {
            self.timestamps.pop_front();
            self.bytes_out_samples.pop_front();
        }
        self.timestamps.push_back(at);
        self.bytes_out_samples.push_back(bytes_out);
        self.last_seen = Some(at);
    }
}

/// Estatísticas cacheadas de um slot horário `(target_id, metric, day_kind, hour)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CachedHourlySlot {
    pub median: f64,
    pub scaled_mad: f64,
    pub sample_count: usize,
    pub fetched_at: Instant,
}

/// Confirmação de drift em duas leituras consecutivas.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriftConfirmState {
    pub last_observed_hash: String,
    pub consecutive_mismatches: u32,
    pub first_mismatch_at: DateTime<Utc>,
}

/// Registro recente de log de alteração de configuração (correlação de drift).
#[derive(Debug, Clone)]
pub struct RecentConfigLog {
    pub at: DateTime<Utc>,
    pub user: Option<String>,
    pub message: String,
}

/// Perfil histórico conhecido de países e ASNs por alvo (janela em memória com aquecimento).
#[derive(Debug, Clone)]
pub struct KnownGeoAsnEntry {
    pub countries: HashSet<String>,
    pub asns: HashSet<u32>,
    /// Instante em que este perfil começou a ser observado em memória (anti-tempestade pós-restart).
    pub started_at: Instant,
    pub fetched_at: Instant,
}

#[derive(Debug, Default)]
struct Inner {
    /// `(target_id, src_ip) -> ScanSourceState`
    scan_windows: HashMap<i64, HashMap<IpAddr, ScanSourceState>>,
    /// `src_ip -> (target_id -> last_seen)` para sweep horizontal multi-alvo.
    fleet_scan: HashMap<IpAddr, HashMap<i64, DateTime<Utc>>>,
    /// `(target_id, src_ip, port) -> BruteSourceState`
    brute_windows: HashMap<i64, HashMap<(IpAddr, u16), BruteSourceState>>,
    /// `(target_id, flood_kind) -> FloodSustainState`
    flood_sustained: HashMap<(i64, String), FloodSustainState>,
    /// `(target_id, src_ip, dst_ip, dst_port) -> BeaconTupleState`
    beacon_tracker: HashMap<(i64, IpAddr, IpAddr, u16), BeaconTupleState>,
    /// `(target_id, metric, is_weekend, hour) -> CachedHourlySlot`
    hourly_baseline_cache: HashMap<(i64, String, bool, u8), CachedHourlySlot>,
    /// `target_id -> KnownGeoAsnEntry`
    known_geo_asn_cache: HashMap<i64, KnownGeoAsnEntry>,
    /// `target_id -> DriftConfirmState`
    drift_confirm_state: HashMap<i64, DriftConfirmState>,
    /// `device_id -> VecDeque<RecentConfigLog>`
    recent_config_logs: HashMap<i64, VecDeque<RecentConfigLog>>,
    /// `(target_id, threat_kind) -> HashMap<scope_suffix, last_seen>` (teto de 10 individuais, TTL 10 min).
    distributed_collapse_guard: HashMap<(i64, ThreatKind), HashMap<String, DateTime<Utc>>>,
}

/// Memória compartilhada dos detectores de ameaça (ADR 028).
#[derive(Clone, Default)]
pub struct ThreatDetectionMemory {
    inner: Arc<Mutex<Inner>>,
}

impl ThreatDetectionMemory {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registra uma porta sondada por `src_ip` em `target_id`, retornando o
    /// estado atualizado (após expirar origens fora da janela de 60 s).
    pub fn record_scan_hit(
        &self,
        target_id: i64,
        src_ip: IpAddr,
        dst_port: Option<u16>,
        is_stealth: bool,
        now: DateTime<Utc>,
    ) -> (ScanSourceState, usize) {
        let mut inner = self.lock();
        let cutoff_60s = now - chrono::Duration::seconds(60);
        let target_map = inner.scan_windows.entry(target_id).or_default();

        if target_map.len() >= MAX_SCAN_SOURCES_PER_TARGET && !target_map.contains_key(&src_ip) {
            target_map.retain(|_, st| st.last_seen.is_some_and(|t| t >= cutoff_60s));
            if target_map.len() >= MAX_SCAN_SOURCES_PER_TARGET {
                if let Some(oldest_ip) = target_map
                    .iter()
                    .min_by_key(|(_, st)| st.last_seen)
                    .map(|(ip, _)| *ip)
                {
                    target_map.remove(&oldest_ip);
                }
            }
        }

        let state = target_map.entry(src_ip).or_default();
        if state.last_seen.is_some_and(|t| t < cutoff_60s) {
            *state = ScanSourceState::default();
        }
        if state.first_seen.is_none() {
            state.first_seen = Some(now);
        }
        state.last_seen = Some(now);
        state.total_hits += 1;
        if let Some(port) = dst_port {
            state.ports.insert(port);
        }
        if is_stealth {
            state.stealth_hits += 1;
        }
        let cloned = state.clone();

        // Atualiza rastreamento de sweep horizontal multi-alvo (janela 120 s)
        // com poda e teto rígido de cardinalidade contra OOM sob SYN flood (T-06).
        let cutoff_120s = now - chrono::Duration::seconds(120);
        if inner.fleet_scan.len() >= MAX_FLEET_SCAN_SOURCES
            && !inner.fleet_scan.contains_key(&src_ip)
        {
            inner.fleet_scan.retain(|_, targets_map| {
                targets_map.retain(|_, seen| *seen >= cutoff_120s);
                !targets_map.is_empty()
            });
            if inner.fleet_scan.len() >= MAX_FLEET_SCAN_SOURCES {
                if let Some(oldest_ip) = inner
                    .fleet_scan
                    .iter()
                    .min_by_key(|(_, targets_map)| targets_map.values().copied().max())
                    .map(|(ip, _)| *ip)
                {
                    inner.fleet_scan.remove(&oldest_ip);
                }
            }
        }
        let fleet_entry = inner.fleet_scan.entry(src_ip).or_default();
        fleet_entry.retain(|_, seen| *seen >= cutoff_120s);
        fleet_entry.insert(target_id, now);
        let fleet_targets = fleet_entry.len();

        (cloned, fleet_targets)
    }

    /// Registra uma falha de autenticação na janela deslizante de 300 s.
    #[allow(clippy::too_many_arguments)]
    pub fn record_brute_attempt(
        &self,
        target_id: i64,
        src_ip: IpAddr,
        dst_port: u16,
        service: Option<&str>,
        user: Option<&str>,
        now: DateTime<Utc>,
        window_secs: i64,
    ) -> usize {
        let mut inner = self.lock();
        let cutoff = now - chrono::Duration::seconds(window_secs);
        let target_map = inner.brute_windows.entry(target_id).or_default();

        let key = (src_ip, dst_port);
        if target_map.len() >= MAX_BRUTE_KEYS_PER_TARGET && !target_map.contains_key(&key) {
            target_map.retain(|_, st| st.attempts.back().is_some_and(|&t| t >= cutoff));
            if target_map.len() >= MAX_BRUTE_KEYS_PER_TARGET {
                if let Some(oldest_key) = target_map
                    .iter()
                    .min_by_key(|(_, st)| st.attempts.back().copied())
                    .map(|(k, _)| *k)
                {
                    target_map.remove(&oldest_key);
                }
            }
        }

        let state = target_map.entry(key).or_default();
        while state.attempts.front().is_some_and(|&t| t < cutoff) {
            state.attempts.pop_front();
        }
        state.attempts.push_back(now);
        if let Some(svc) = service {
            state.services.insert(svc.to_owned());
        }
        if let Some(u) = user {
            if state.users.len() < 32 {
                state.users.insert(u.to_owned());
            }
        }
        let count = state.attempts.len();
        if count >= 5 {
            state.last_burst_at = Some(now);
        }
        count
    }

    /// Verifica se `src_ip` teve rajada recente de falhas (últimos 15 min) em
    /// `target_id` — usado para escalar login bem-sucedido como possível
    /// comprometimento.
    #[must_use]
    pub fn had_recent_brute_burst(
        &self,
        target_id: i64,
        src_ip: IpAddr,
        now: DateTime<Utc>,
    ) -> bool {
        let inner = self.lock();
        let cutoff = now - chrono::Duration::seconds(900);
        inner.brute_windows.get(&target_id).is_some_and(|map| {
            map.iter().any(|((ip, _), st)| {
                *ip == src_ip && st.last_burst_at.is_some_and(|at| at >= cutoff)
            })
        })
    }

    /// Conta tentativas distribuídas na mesma porta nos últimos `window_secs`.
    #[must_use]
    pub fn distributed_brute_stats(
        &self,
        target_id: i64,
        dst_port: u16,
        now: DateTime<Utc>,
        window_secs: i64,
    ) -> (usize, usize) {
        let inner = self.lock();
        let cutoff = now - chrono::Duration::seconds(window_secs);
        let Some(map) = inner.brute_windows.get(&target_id) else {
            return (0, 0);
        };
        let mut distinct_ips = 0usize;
        let mut total_attempts = 0usize;
        for ((_, port), st) in map {
            if *port != dst_port {
                continue;
            }
            let recent = st.attempts.iter().filter(|&&t| t >= cutoff).count();
            if recent > 0 {
                distinct_ips += 1;
                total_attempts += recent;
            }
        }
        (distinct_ips, total_attempts)
    }

    /// Atualiza o estado de sustentação/histerese de um tipo de flood.
    pub fn update_flood_state(
        &self,
        target_id: i64,
        flood_kind: &str,
        above_trigger: bool,
        below_release: bool,
        required_consecutive: u32,
        now: DateTime<Utc>,
    ) -> FloodSustainState {
        let mut inner = self.lock();
        let state = inner
            .flood_sustained
            .entry((target_id, flood_kind.to_owned()))
            .or_default();
        let was_active = state.active;
        state.just_recovered = false;
        if above_trigger {
            state.consecutive_above += 1;
            state.consecutive_below = 0;
            if state.consecutive_above >= required_consecutive.max(1) {
                state.active = true;
            }
        } else if below_release {
            state.consecutive_below += 1;
            state.consecutive_above = 0;
            if state.active && state.consecutive_below >= 2 {
                state.active = false;
                state.just_recovered = was_active;
            }
        } else {
            state.consecutive_above = 0;
            state.consecutive_below = 0;
        }
        state.last_updated = Some(now);
        state.clone()
    }

    /// Registra uma ou mais observações de fluxo outbound para análise de beaconing.
    #[allow(clippy::too_many_arguments)]
    pub fn record_beacon_samples(
        &self,
        target_id: i64,
        src_ip: IpAddr,
        dst_ip: IpAddr,
        dst_port: u16,
        timestamps: &[DateTime<Utc>],
        bytes_per_conn: u64,
        now: DateTime<Utc>,
    ) -> BeaconTupleState {
        let mut inner = self.lock();
        let key = (target_id, src_ip, dst_ip, dst_port);
        let cutoff = now - chrono::Duration::seconds(7_200);

        if inner.beacon_tracker.len() >= MAX_BEACON_TUPLES
            && !inner.beacon_tracker.contains_key(&key)
        {
            inner
                .beacon_tracker
                .retain(|_, st| st.last_seen.is_some_and(|t| t >= cutoff));
            if inner.beacon_tracker.len() >= MAX_BEACON_TUPLES {
                if let Some(oldest) = inner
                    .beacon_tracker
                    .iter()
                    .min_by_key(|(_, st)| st.last_seen)
                    .map(|(k, _)| *k)
                {
                    inner.beacon_tracker.remove(&oldest);
                }
            }
        }

        let state = inner.beacon_tracker.entry(key).or_default();
        for &ts in timestamps {
            state.record(ts, bytes_per_conn, 7_200);
        }
        state.clone()
    }

    /// Quantos hosts internos distintos de `target_id` falaram com `(dst_ip, dst_port)`
    /// recentemente (fator de prevalência anti-falso positivo no beaconing).
    #[must_use]
    pub fn internal_host_prevalence(
        &self,
        target_id: i64,
        dst_ip: IpAddr,
        dst_port: u16,
        now: DateTime<Utc>,
    ) -> usize {
        let inner = self.lock();
        let cutoff = now - chrono::Duration::seconds(7_200);
        inner
            .beacon_tracker
            .iter()
            .filter(|((tid, _, dip, dport), st)| {
                *tid == target_id
                    && *dip == dst_ip
                    && *dport == dst_port
                    && st.last_seen.is_some_and(|t| t >= cutoff)
            })
            .count()
    }

    /// Atualiza e retorna a contagem de divergências consecutivas de drift.
    pub fn record_drift_observation(
        &self,
        target_id: i64,
        observed_hash: &str,
        expected_hash: &str,
        now: DateTime<Utc>,
    ) -> u32 {
        let mut inner = self.lock();
        if observed_hash == expected_hash {
            inner.drift_confirm_state.remove(&target_id);
            return 0;
        }
        let state = inner
            .drift_confirm_state
            .entry(target_id)
            .or_insert_with(|| DriftConfirmState {
                last_observed_hash: observed_hash.to_owned(),
                consecutive_mismatches: 0,
                first_mismatch_at: now,
            });
        state.last_observed_hash = observed_hash.to_owned();
        state.consecutive_mismatches += 1;
        state.consecutive_mismatches
    }

    /// Registra uma linha de syslog de alteração de configuração (janela de 10 min).
    pub fn record_config_log(
        &self,
        device_id: i64,
        user: Option<String>,
        message: String,
        now: DateTime<Utc>,
    ) {
        let mut inner = self.lock();
        let cutoff = now - chrono::Duration::seconds(600);
        let queue = inner.recent_config_logs.entry(device_id).or_default();
        while queue.front().is_some_and(|item| item.at < cutoff) {
            queue.pop_front();
        }
        if queue.len() >= 16 {
            queue.pop_front();
        }
        queue.push_back(RecentConfigLog {
            at: now,
            user,
            message,
        });
    }

    /// Busca o log de alteração de configuração mais recente (até 10 min).
    #[must_use]
    pub fn latest_config_log(&self, device_id: i64, now: DateTime<Utc>) -> Option<RecentConfigLog> {
        let inner = self.lock();
        let cutoff = now - chrono::Duration::seconds(600);
        inner
            .recent_config_logs
            .get(&device_id)?
            .iter()
            .rev()
            .find(|item| item.at >= cutoff)
            .cloned()
    }

    /// Cache da baseline horária com `now` injetado (ADR 028).
    #[must_use]
    pub fn get_hourly_slot(
        &self,
        target_id: i64,
        metric: &str,
        is_weekend: bool,
        hour: u8,
        now: Instant,
    ) -> Option<CachedHourlySlot> {
        let inner = self.lock();
        let entry =
            inner
                .hourly_baseline_cache
                .get(&(target_id, metric.to_owned(), is_weekend, hour))?;
        if now.saturating_duration_since(entry.fetched_at)
            < Duration::from_secs(BASELINE_CACHE_TTL_SECS)
        {
            Some(*entry)
        } else {
            None
        }
    }

    pub fn put_hourly_slot(
        &self,
        target_id: i64,
        metric: &str,
        is_weekend: bool,
        hour: u8,
        slot: CachedHourlySlot,
        now: Instant,
    ) {
        let mut inner = self.lock();
        let ttl = Duration::from_secs(BASELINE_CACHE_TTL_SECS);
        if inner.hourly_baseline_cache.len() >= MAX_HOURLY_BASELINE_CACHE {
            inner
                .hourly_baseline_cache
                .retain(|_, v| now.saturating_duration_since(v.fetched_at) < ttl);
            if inner.hourly_baseline_cache.len() >= MAX_HOURLY_BASELINE_CACHE {
                if let Some(oldest) = inner
                    .hourly_baseline_cache
                    .iter()
                    .min_by_key(|(_, v)| v.fetched_at)
                    .map(|(k, _)| k.clone())
                {
                    inner.hourly_baseline_cache.remove(&oldest);
                }
            }
        }
        inner
            .hourly_baseline_cache
            .insert((target_id, metric.to_owned(), is_weekend, hour), slot);
    }

    /// Guarda o conjunto de países/ASNs vistos por alvo, preservando `started_at`
    /// para evitar re-aquecimento/tempestade de falsos positivos em janelas ociosas (T-09).
    pub fn put_known_geo_asn(
        &self,
        target_id: i64,
        countries: HashSet<String>,
        asns: HashSet<u32>,
        now: Instant,
    ) {
        let mut inner = self.lock();
        let started_at = inner
            .known_geo_asn_cache
            .get(&target_id)
            .map_or(now, |existing| existing.started_at);
        if inner.known_geo_asn_cache.len() >= 256
            && !inner.known_geo_asn_cache.contains_key(&target_id)
        {
            if let Some(oldest) = inner
                .known_geo_asn_cache
                .iter()
                .min_by_key(|(_, v)| v.fetched_at)
                .map(|(k, _)| *k)
            {
                inner.known_geo_asn_cache.remove(&oldest);
            }
        }
        inner.known_geo_asn_cache.insert(
            target_id,
            KnownGeoAsnEntry {
                countries,
                asns,
                started_at,
                fetched_at: now,
            },
        );
    }

    #[must_use]
    pub fn get_known_geo_asn(&self, target_id: i64, _now: Instant) -> Option<KnownGeoAsnEntry> {
        let inner = self.lock();
        inner.known_geo_asn_cache.get(&target_id).cloned()
    }

    /// Aplica a guarda de colapso distribuído: até 10 alertas individuais
    /// (`MAX_PER_IP_OPEN_ALERTS_PER_TARGET`) ativos nos últimos
    /// [`DISTRIBUTED_COLLAPSE_TTL_SECS`] (10 min) por `(target_id, kind)`.
    /// Entradas mais antigas expiram automaticamente antes da contagem; acima
    /// do teto, retorna `true` indicando colapso no escopo `"distributed"`.
    pub fn should_collapse_distributed(
        &self,
        target_id: i64,
        kind: ThreatKind,
        scope_suffix: &str,
        now: DateTime<Utc>,
    ) -> bool {
        let mut inner = self.lock();
        let cutoff = now - chrono::Duration::seconds(DISTRIBUTED_COLLAPSE_TTL_SECS);
        let entries = inner
            .distributed_collapse_guard
            .entry((target_id, kind))
            .or_default();
        entries.retain(|_, last_seen| *last_seen >= cutoff);
        if let Some(last_seen) = entries.get_mut(scope_suffix) {
            *last_seen = now;
            return false;
        }
        if entries.len() >= MAX_PER_IP_OPEN_ALERTS_PER_TARGET {
            return true;
        }
        entries.insert(scope_suffix.to_owned(), now);
        false
    }

    /// Libera uma entrada da guarda quando o alerta fecha/resolve.
    pub fn release_distributed_slot(&self, target_id: i64, kind: ThreatKind, scope_suffix: &str) {
        let mut inner = self.lock();
        if let Some(entries) = inner.distributed_collapse_guard.get_mut(&(target_id, kind)) {
            entries.remove(scope_suffix);
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl IdKeyedMemory for ThreatDetectionMemory {
    fn name(&self) -> &'static str {
        "firewall_detection"
    }

    fn reset(&self) {
        let mut inner = self.lock();
        *inner = Inner::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reset_limpa_todas_as_janelas_e_guarda_distribuida() {
        let mem = ThreatDetectionMemory::new();
        let now = Utc::now();
        let ip: IpAddr = "45.33.32.156".parse().unwrap();
        mem.record_scan_hit(1, ip, Some(22), false, now);
        mem.record_brute_attempt(1, ip, 22, Some("ssh"), Some("root"), now, 300);
        assert!(!mem.should_collapse_distributed(1, ThreatKind::PortScan, "45.33.32.156", now));

        mem.reset();

        // Após reset, a contagem recomeça limpa.
        let (st, fleet) = mem.record_scan_hit(1, ip, Some(80), false, now);
        assert_eq!(st.ports.len(), 1);
        assert_eq!(fleet, 1);
    }

    #[test]
    fn guarda_distribuida_colapsa_apos_dez_origens_e_expira_por_ttl() {
        let mem = ThreatDetectionMemory::new();
        let now = Utc::now();
        for i in 1..=10 {
            assert!(!mem.should_collapse_distributed(
                1,
                ThreatKind::PortScan,
                &format!("45.33.1.{i}"),
                now,
            ));
        }
        // Origem já aberta continua individual.
        assert!(!mem.should_collapse_distributed(1, ThreatKind::PortScan, "45.33.1.1", now));
        // 11ª origem distinta na janela de 10 min colapsa para distribuído.
        assert!(mem.should_collapse_distributed(1, ThreatKind::PortScan, "45.33.1.11", now));

        // Após expirar o TTL (> 10 min), origens antigas saem e novo IP não fica preso em colapso.
        let later = now + chrono::Duration::seconds(DISTRIBUTED_COLLAPSE_TTL_SECS + 1);
        assert!(!mem.should_collapse_distributed(1, ThreatKind::PortScan, "45.33.1.99", later));
    }

    #[test]
    fn t06_fleet_scan_respeita_teto_de_cardinalidade_e_expira_entradas() {
        let mem = ThreatDetectionMemory::new();
        let now = Utc::now();
        for i in 0..(MAX_FLEET_SCAN_SOURCES as u32 + 250) {
            let ip = IpAddr::V4(std::net::Ipv4Addr::from(0x2D_21_00_00 + i));
            mem.record_scan_hit(1, ip, Some(22), false, now);
        }
        assert!(
            mem.lock().fleet_scan.len() <= MAX_FLEET_SCAN_SOURCES,
            "fleet_scan não pode ultrapassar MAX_FLEET_SCAN_SOURCES"
        );
    }
}
