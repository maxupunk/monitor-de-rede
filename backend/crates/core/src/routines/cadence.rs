//! Gerenciador de cadência periódica em memória para as rotinas do ciclo do
//! scheduler — as do núcleo e as que as áreas contribuem. Cada rotina guarda
//! a própria cadência (a constante mora com ela).
//!
//! Duas memórias, de naturezas diferentes:
//!
//! * a das **rotinas** ([`is_due`]), chaveada pelo nome fixo da rotina — é
//!   estado do processo e fica num `static`;
//! * a da **coleta SNMP por dispositivo** ([`DeviceCadence`]), chaveada por
//!   id do banco — é objeto no `shared_store` e esquece tudo quando os ids
//!   deixam de valer (ADR 028).

use std::{
    collections::HashMap,
    hash::Hash,
    sync::{
        atomic::{AtomicI64, Ordering},
        Arc, Mutex, OnceLock, PoisonError,
    },
};

use chrono::{DateTime, Utc};
use loco_rs::app::AppContext;

use crate::memory::IdKeyedMemory;

/// Acima deste volume, o mapa de dispositivos expurga entradas vencidas há mais
/// de 24 h para evitar crescimento ilimitado após exclusões em massa.
const DEVICE_MAP_SWEEP_THRESHOLD: usize = 1_024;
const STALE_DEVICE_TTL_HOURS: i64 = 24;
/// Intervalo mínimo entre duas varreduras: com o mapa acima do limiar, varrer
/// a cada chamada custaria O(n) por dispositivo — O(n²) por ciclo.
const DEVICE_MAP_SWEEP_INTERVAL_SECONDS: i64 = 3_600;

/// Próximo instante de cada tarefa periódica do ciclo.
fn next_run_at() -> &'static Mutex<HashMap<&'static str, DateTime<Utc>>> {
    static NEXT: OnceLock<Mutex<HashMap<&'static str, DateTime<Utc>>>> = OnceLock::new();
    NEXT.get_or_init(|| Mutex::new(HashMap::new()))
}

/// `true` quando a chave venceu; já reserva o próximo horário no mapa.
fn reserve<K: Eq + Hash>(
    map: &Mutex<HashMap<K, DateTime<Utc>>>,
    key: K,
    interval_seconds: i64,
    now: DateTime<Utc>,
    last_sweep_at: Option<&AtomicI64>,
) -> bool {
    let mut next = map.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(last_sweep_at) = last_sweep_at {
        sweep_if_due(&mut next, last_sweep_at, now);
    }
    let interval = chrono::Duration::seconds(interval_seconds);
    match next.get(&key) {
        // Marcado para além de um intervalo: o relógio recuou (ou o intervalo
        // encurtou), e esperar o horário antigo pararia a rotina.
        Some(scheduled) if now < *scheduled && *scheduled - now <= interval => false,
        _ => {
            next.insert(key, now + interval);
            true
        }
    }
}

/// Expurga as entradas vencidas há mais de 24 h, no máximo uma vez por
/// [`DEVICE_MAP_SWEEP_INTERVAL_SECONDS`] e só acima do limiar.
fn sweep_if_due<K: Eq + Hash>(
    next: &mut HashMap<K, DateTime<Utc>>,
    last_sweep_at: &AtomicI64,
    now: DateTime<Utc>,
) {
    if next.len() <= DEVICE_MAP_SWEEP_THRESHOLD {
        return;
    }
    let now_secs = now.timestamp();
    let last = last_sweep_at.load(Ordering::Relaxed);
    if now_secs.saturating_sub(last) < DEVICE_MAP_SWEEP_INTERVAL_SECONDS {
        return;
    }
    last_sweep_at.store(now_secs, Ordering::Relaxed);
    let cutoff = now - chrono::Duration::hours(STALE_DEVICE_TTL_HOURS);
    next.retain(|_, scheduled| *scheduled >= cutoff);
}

/// `true` quando a tarefa venceu; já reserva o próximo horário no mapa.
pub fn is_due(key: &'static str, interval_seconds: i64, now: DateTime<Utc>) -> bool {
    reserve(next_run_at(), key, interval_seconds, now, None)
}

/// A próxima coleta SNMP de cada dispositivo sem monitor SNMP que a agende.
///
/// Clonar compartilha o mesmo mapa: é o que deixa o `shared_store` entregar a
/// mesma memória a todo chamador do processo.
#[derive(Clone)]
pub struct DeviceCadence {
    next: Arc<Mutex<HashMap<i64, DateTime<Utc>>>>,
    /// Instante (Unix, segundos) da última varredura do mapa.
    last_sweep_at: Arc<AtomicI64>,
}

impl Default for DeviceCadence {
    fn default() -> Self {
        Self {
            next: Arc::default(),
            last_sweep_at: Arc::new(AtomicI64::new(i64::MIN)),
        }
    }
}

impl DeviceCadence {
    /// Registra a cadência do processo no `shared_store`.
    pub fn install(ctx: &AppContext) -> Self {
        let cadence = Self::default();
        ctx.shared_store.insert(cadence.clone());
        cadence
    }

    /// A cadência do processo. Todo processo a instala no boot
    /// (`process_deps`); se faltar, ela é instalada aqui — uma cadência nova a
    /// cada chamada coletaria todo dispositivo em todo ciclo.
    #[must_use]
    pub fn from_context(ctx: &AppContext) -> Self {
        ctx.shared_store
            .get::<Self>()
            .unwrap_or_else(|| Self::install(ctx))
    }

    /// `true` quando a coleta SNMP do dispositivo venceu pelo intervalo dele;
    /// já reserva a próxima.
    pub fn is_due(&self, device_id: i64, interval_seconds: i64, now: DateTime<Utc>) -> bool {
        reserve(
            &self.next,
            device_id,
            interval_seconds.max(1),
            now,
            Some(&self.last_sweep_at),
        )
    }

    /// Remove a cadência de um dispositivo excluído.
    pub fn forget(&self, device_id: i64) {
        self.next
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&device_id);
    }
}

impl IdKeyedMemory for DeviceCadence {
    fn name(&self) -> &'static str {
        "cadência SNMP por dispositivo"
    }

    fn reset(&self) {
        self.next
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_coleta_do_dispositivo_respeita_o_intervalo_dele() {
        let cadencia = DeviceCadence::default();
        let inicio = Utc::now();
        assert!(cadencia.is_due(1, 15, inicio));
        assert!(!cadencia.is_due(1, 15, inicio + chrono::Duration::seconds(5)));
        assert!(!cadencia.is_due(1, 15, inicio + chrono::Duration::seconds(14)));
        assert!(cadencia.is_due(1, 15, inicio + chrono::Duration::seconds(15)));
    }

    #[test]
    fn relogio_que_recua_nao_para_a_rotina() {
        let cadencia = DeviceCadence::default();
        let adiantado = Utc::now();
        assert!(cadencia.is_due(1, 60, adiantado));
        let certo = adiantado - chrono::Duration::hours(3);
        assert!(cadencia.is_due(1, 60, certo));
        assert!(!cadencia.is_due(1, 60, certo + chrono::Duration::seconds(30)));
        assert!(cadencia.is_due(1, 60, certo + chrono::Duration::seconds(60)));
    }

    #[test]
    fn esquecer_o_dispositivo_ou_zerar_libera_a_coleta_na_hora() {
        let cadencia = DeviceCadence::default();
        let do_ciclo = cadencia.clone();
        let inicio = Utc::now();
        assert!(cadencia.is_due(1, 300, inicio));
        assert!(cadencia.is_due(2, 300, inicio));

        cadencia.forget(1);
        assert!(
            do_ciclo.is_due(1, 300, inicio),
            "dispositivo excluído recomeça"
        );
        assert!(!do_ciclo.is_due(2, 300, inicio));

        // Ids que deixaram de valer: o dispositivo 2 restaurado não herda a
        // espera do dispositivo 2 de antes.
        cadencia.reset();
        assert!(do_ciclo.is_due(2, 300, inicio));
    }

    #[test]
    fn a_varredura_do_mapa_e_periodica() {
        let inicio = Utc::now();
        let ultima = AtomicI64::new(i64::MIN);
        let antigo = inicio - chrono::Duration::hours(STALE_DEVICE_TTL_HOURS + 1);
        let mut mapa: HashMap<i64, DateTime<Utc>> = (0..=i64::try_from(DEVICE_MAP_SWEEP_THRESHOLD)
            .unwrap())
            .map(|id| (id, antigo))
            .collect();
        sweep_if_due(&mut mapa, &ultima, inicio);
        assert!(mapa.is_empty(), "a primeira varredura expurga os vencidos");

        mapa = (0..=i64::try_from(DEVICE_MAP_SWEEP_THRESHOLD).unwrap())
            .map(|id| (id, antigo))
            .collect();
        sweep_if_due(&mut mapa, &ultima, inicio + chrono::Duration::seconds(60));
        assert_eq!(
            mapa.len(),
            DEVICE_MAP_SWEEP_THRESHOLD + 1,
            "dentro do intervalo, não varre de novo"
        );
        sweep_if_due(
            &mut mapa,
            &ultima,
            inicio + chrono::Duration::seconds(DEVICE_MAP_SWEEP_INTERVAL_SECONDS),
        );
        assert!(mapa.is_empty());
    }
}
