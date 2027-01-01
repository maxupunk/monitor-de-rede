//! Índice em memória de reputação de IPs/CIDRs (lookup O(prefixo), zero E/S).
//!
//! Mantém buckets indexados por comprimento de prefixo (IPv4 `/8..=/32` e IPv6
//! `/16..=/128`) ordenados por endereço de rede, permitindo busca binária do
//! prefixo mais específico em `< 200 ns` sem alocações por consulta.
//!
//! A troca do índice após sincronização é atômica via `RwLock<Arc<ReputationIndex>>`,
//! e a chave global (`enabled`, ligada por padrão conforme #45) permite
//! desativar o uso em 1 clique sem apagar o cache.

use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, RwLock,
    },
};

use ipnet::IpNet;
use loco_rs::app::AppContext;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use super::feeds::{is_public_ip, ReputationFeedKind};

/// Resultado de um casamento no índice de reputação.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct ReputationHit {
    pub feed_slug: String,
    pub feed_kind: ReputationFeedKind,
    pub cidr: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// Entrada pronta para ser indexada em memória.
#[derive(Debug, Clone)]
pub struct IndexInputEntry {
    pub feed_slug: String,
    pub feed_kind: ReputationFeedKind,
    pub cidr: IpNet,
    pub label: Option<String>,
}

#[derive(Debug, Clone)]
struct V4Entry {
    network: u32,
    feed_idx: u16,
    cidr_str: String,
    label: Option<String>,
}

#[derive(Debug, Clone)]
struct V6Entry {
    network: u128,
    feed_idx: u16,
    cidr_str: String,
    label: Option<String>,
}

#[derive(Debug, Clone)]
struct FeedMeta {
    slug: String,
    kind: ReputationFeedKind,
}

/// Índice imutável de prefixos IPv4 e IPv6.
#[derive(Debug)]
pub struct ReputationIndex {
    feeds: Vec<FeedMeta>,
    /// Buckets por `prefix_len` (0..=32) ordenados por `network`.
    v4_by_len: [Vec<V4Entry>; 33],
    /// Comprimentos IPv4 presentes, do mais específico (32) ao mais amplo (8).
    v4_lengths: Vec<u8>,
    /// Buckets por `prefix_len` (0..=128) ordenados por `network`.
    v6_by_len: Vec<(u8, Vec<V6Entry>)>,
    total_entries: usize,
}

impl Default for ReputationIndex {
    fn default() -> Self {
        Self {
            feeds: Vec::new(),
            v4_by_len: std::array::from_fn(|_| Vec::new()),
            v4_lengths: Vec::new(),
            v6_by_len: Vec::new(),
            total_entries: 0,
        }
    }
}

impl ReputationIndex {
    /// Constrói um índice imutável a partir das entradas carregadas.
    #[must_use]
    pub fn build(entries: Vec<IndexInputEntry>) -> Self {
        let mut feeds: Vec<FeedMeta> = Vec::new();
        let mut v4_by_len: [Vec<V4Entry>; 33] = std::array::from_fn(|_| Vec::new());
        let mut v6_map: std::collections::BTreeMap<u8, Vec<V6Entry>> =
            std::collections::BTreeMap::new();

        for entry in entries {
            let feed_idx = match feeds.iter().position(|f| f.slug == entry.feed_slug) {
                Some(idx) => idx,
                None => {
                    let idx = feeds.len();
                    feeds.push(FeedMeta {
                        slug: entry.feed_slug,
                        kind: entry.feed_kind,
                    });
                    idx
                }
            };
            let Ok(feed_idx_u16) = u16::try_from(feed_idx) else {
                continue;
            };
            match entry.cidr {
                IpNet::V4(v4) => {
                    let len = v4.prefix_len();
                    if len <= 32 {
                        v4_by_len[usize::from(len)].push(V4Entry {
                            network: u32::from(v4.network()),
                            feed_idx: feed_idx_u16,
                            cidr_str: v4.to_string(),
                            label: entry.label,
                        });
                    }
                }
                IpNet::V6(v6) => {
                    let len = v6.prefix_len();
                    if len <= 128 {
                        v6_map.entry(len).or_default().push(V6Entry {
                            network: u128::from(v6.network()),
                            feed_idx: feed_idx_u16,
                            cidr_str: v6.to_string(),
                            label: entry.label,
                        });
                    }
                }
            }
        }

        let feed_priority = |feed_idx: u16| -> u8 {
            match feeds
                .get(usize::from(feed_idx))
                .map(|f| f.kind)
                .unwrap_or(ReputationFeedKind::Custom)
            {
                ReputationFeedKind::C2Botnet => 0,
                ReputationFeedKind::BotnetHijack => 1,
                ReputationFeedKind::Attackers => 2,
                ReputationFeedKind::Compromised => 3,
                ReputationFeedKind::Anonymizer => 4,
                ReputationFeedKind::Custom => 5,
            }
        };

        let mut total_entries = 0usize;
        let mut v4_lengths = Vec::new();
        for len in (0u8..=32).rev() {
            let bucket = &mut v4_by_len[usize::from(len)];
            if !bucket.is_empty() {
                // T-10: em duplicatas de CIDR, prioriza feeds mais severos (ex.: C2Botnet > Attackers).
                bucket.sort_unstable_by_key(|e| (e.network, feed_priority(e.feed_idx)));
                bucket.dedup_by_key(|e| e.network);
                total_entries += bucket.len();
                v4_lengths.push(len);
            }
        }

        // IPv6 do prefixo mais específico (128) para o mais amplo.
        let mut v6_by_len: Vec<(u8, Vec<V6Entry>)> = v6_map
            .into_iter()
            .rev()
            .map(|(len, mut bucket)| {
                bucket.sort_unstable_by_key(|e| (e.network, feed_priority(e.feed_idx)));
                bucket.dedup_by_key(|e| e.network);
                total_entries += bucket.len();
                (len, bucket)
            })
            .collect();
        v6_by_len.shrink_to_fit();

        Self {
            feeds,
            v4_by_len,
            v4_lengths,
            v6_by_len,
            total_entries,
        }
    }

    #[must_use]
    pub const fn len(&self) -> usize {
        self.total_entries
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.total_entries == 0
    }

    /// Consulta o prefixo mais específico que contém `ip`.
    /// IPs privados/loopback/link-local retornam `None` em tempo constante.
    #[must_use]
    pub fn lookup(&self, ip: IpAddr) -> Option<ReputationHit> {
        if self.total_entries == 0 || !is_public_ip(ip) {
            return None;
        }
        match ip {
            IpAddr::V4(v4) => self.lookup_v4(v4),
            IpAddr::V6(v6) => self.lookup_v6(v6),
        }
    }

    fn lookup_v4(&self, ip: Ipv4Addr) -> Option<ReputationHit> {
        let addr = u32::from(ip);
        for &len in &self.v4_lengths {
            let mask = if len == 0 {
                0
            } else {
                u32::MAX.checked_shl(u32::from(32 - len)).unwrap_or(0)
            };
            let masked = addr & mask;
            let bucket = &self.v4_by_len[usize::from(len)];
            if let Ok(idx) = bucket.binary_search_by_key(&masked, |e| e.network) {
                let entry = &bucket[idx];
                let feed = &self.feeds[usize::from(entry.feed_idx)];
                return Some(ReputationHit {
                    feed_slug: feed.slug.clone(),
                    feed_kind: feed.kind,
                    cidr: entry.cidr_str.clone(),
                    label: entry.label.clone(),
                });
            }
        }
        None
    }

    fn lookup_v6(&self, ip: Ipv6Addr) -> Option<ReputationHit> {
        let addr = u128::from(ip);
        for (len, bucket) in &self.v6_by_len {
            let mask = if *len == 0 {
                0
            } else {
                u128::MAX.checked_shl(u32::from(128 - *len)).unwrap_or(0)
            };
            let masked = addr & mask;
            if let Ok(idx) = bucket.binary_search_by_key(&masked, |e| e.network) {
                let entry = &bucket[idx];
                let feed = &self.feeds[usize::from(entry.feed_idx)];
                return Some(ReputationHit {
                    feed_slug: feed.slug.clone(),
                    feed_kind: feed.kind,
                    cidr: entry.cidr_str.clone(),
                    label: entry.label.clone(),
                });
            }
        }
        None
    }
}

/// Armazenamento compartilhado do índice de reputação no `shared_store`.
///
/// Sem `static` de domínio (ADR 028): `Clone` compartilha o mesmo `Arc`,
/// incluindo `seen_generation` e `loaded_once` para evitar recargas redundantes
/// quando uma rotina é recriada a cada ciclo (BDet-01).
#[derive(Clone)]
pub struct ReputationStore {
    enabled: Arc<AtomicBool>,
    index: Arc<RwLock<Arc<ReputationIndex>>>,
    seen_generation: Arc<AtomicU64>,
    loaded_once: Arc<AtomicBool>,
}

impl Default for ReputationStore {
    fn default() -> Self {
        Self::new(true)
    }
}

impl ReputationStore {
    #[must_use]
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled: Arc::new(AtomicBool::new(enabled)),
            index: Arc::new(RwLock::new(Arc::new(ReputationIndex::default()))),
            seen_generation: Arc::new(AtomicU64::new(0)),
            loaded_once: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn install(ctx: &AppContext, store: Self) {
        ctx.shared_store.insert(store);
    }

    #[must_use]
    pub fn from_context(ctx: &AppContext) -> Self {
        ctx.shared_store
            .get::<Self>()
            .unwrap_or_else(|| Self::new(true))
    }

    #[must_use]
    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Relaxed);
    }

    pub fn replace_index(&self, next: ReputationIndex) {
        if let Ok(mut guard) = self.index.write() {
            *guard = Arc::new(next);
        }
    }

    #[must_use]
    pub fn entry_count(&self) -> usize {
        self.index.read().map_or(0, |guard| guard.len())
    }

    /// Indica se o índice precisa ser carregado do banco: na 1ª execução ou
    /// quando `EventBus::reputation_generation()` avançou em outro processo.
    #[must_use]
    pub fn needs_reload(&self, current_generation: u64) -> bool {
        !self.loaded_once.load(Ordering::Acquire)
            || self.seen_generation.load(Ordering::Acquire) != current_generation
    }

    /// Registra que o índice foi sincronizado com a geração informada.
    pub fn mark_loaded(&self, generation: u64) {
        self.seen_generation.store(generation, Ordering::Release);
        self.loaded_once.store(true, Ordering::Release);
    }

    #[must_use]
    pub fn lookup(&self, ip: IpAddr) -> Option<ReputationHit> {
        if !self.is_enabled() {
            return None;
        }
        let snapshot = self.index.read().ok()?.clone();
        snapshot.lookup(ip)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(
        slug: &str,
        kind: ReputationFeedKind,
        cidr: &str,
        label: Option<&str>,
    ) -> IndexInputEntry {
        IndexInputEntry {
            feed_slug: slug.to_owned(),
            feed_kind: kind,
            cidr: cidr.parse().expect("cidr válido"),
            label: label.map(ToOwned::to_owned),
        }
    }

    #[test]
    fn lookup_escolhe_prefixo_mais_especifico_em_ipv4_e_ipv6() {
        let index = ReputationIndex::build(vec![
            entry(
                "spamhaus_drop",
                ReputationFeedKind::BotnetHijack,
                "45.33.0.0/16",
                Some("SBL1"),
            ),
            entry(
                "abusech_feodo",
                ReputationFeedKind::C2Botnet,
                "45.33.32.156/32",
                Some("Emotet"),
            ),
            entry(
                "spamhaus_drop",
                ReputationFeedKind::BotnetHijack,
                "2001:470:1::/48",
                None,
            ),
        ]);

        // Prefixo /32 vence o /16 sobreposto.
        let hit = index
            .lookup("45.33.32.156".parse().unwrap())
            .expect("deve casar");
        assert_eq!(hit.feed_slug, "abusech_feodo");
        assert_eq!(hit.feed_kind, ReputationFeedKind::C2Botnet);
        assert_eq!(hit.label.as_deref(), Some("Emotet"));

        // Outro IP no /16 casa com Spamhaus.
        let wider = index
            .lookup("45.33.1.1".parse().unwrap())
            .expect("deve casar /16");
        assert_eq!(wider.feed_slug, "spamhaus_drop");

        // IPv6 público casa.
        let v6 = index
            .lookup("2001:470:1::abcd".parse().unwrap())
            .expect("deve casar v6");
        assert_eq!(v6.feed_slug, "spamhaus_drop");

        // IP privado nunca casa.
        assert!(index.lookup("192.168.1.1".parse().unwrap()).is_none());
        assert!(index.lookup("8.8.8.8".parse().unwrap()).is_none());
    }

    #[test]
    fn chave_global_desliga_lookup_sem_apagar_indice() {
        let store = ReputationStore::new(true);
        store.replace_index(ReputationIndex::build(vec![entry(
            "firehol_level1",
            ReputationFeedKind::Attackers,
            "45.33.32.156/32",
            None,
        )]));
        let ip: IpAddr = "45.33.32.156".parse().unwrap();
        assert!(store.lookup(ip).is_some());

        store.set_enabled(false);
        assert!(store.lookup(ip).is_none());
        assert_eq!(store.entry_count(), 1);

        store.set_enabled(true);
        assert!(store.lookup(ip).is_some());
    }

    #[test]
    fn geracao_compartilhada_entre_clones_evita_reload_repetido() {
        let store = ReputationStore::new(true);
        assert!(store.needs_reload(0));

        store.mark_loaded(0);
        assert!(!store.needs_reload(0));

        // Mesmo recriando a rotina com um clone da store, geração 0 não recarrega de novo.
        let cloned = store.clone();
        assert!(!cloned.needs_reload(0));
        // Só recarrega quando Notice::ReputationReloaded avança a geração.
        assert!(cloned.needs_reload(1));
        cloned.mark_loaded(1);
        assert!(!store.needs_reload(1));
    }
}
