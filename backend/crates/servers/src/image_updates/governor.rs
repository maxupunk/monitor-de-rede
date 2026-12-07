//! Cache de digests, concorrência e backoff por registry (ADR 030 / ADR 028).
//!
//! Vive em `ctx.shared_store` (`Clone` + `Arc`, sem `static` de domínio).
//! Todas as decisões de expiração e backoff recebem `now` como parâmetro.

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
};

use chrono::{DateTime, Duration, Utc};
use loco_rs::app::AppContext;
use tokio::sync::Semaphore;

use agent_protocol::docker::{stacks::RegistryAuth, updates::UPDATE_LABEL};

use super::{
    reference::ImageRef,
    registry_client::{RegistryClient, RegistryError, RemoteDigest},
};

/// Consultas simultâneas a registries no processo.
pub const GLOBAL_CONCURRENCY: usize = 8;
/// Consultas simultâneas por host de registry.
pub const PER_REGISTRY_CONCURRENCY: usize = 2;
/// Backoff padrão após um HTTP 429 sem cabeçalho `Retry-After` (15 minutos).
pub const DEFAULT_RATE_LIMIT_BACKOFF_SECS: i64 = 15 * 60;
/// No "Verificar agora" (`force = true`), só pula cache mais antigo que 5 min.
pub const FORCE_CACHE_WINDOW_SECS: i64 = 5 * 60;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CacheKey {
    registry: String,
    repository: String,
    tag: String,
}

impl CacheKey {
    fn from_ref(image: &ImageRef) -> Option<Self> {
        Some(Self {
            registry: image.registry.clone(),
            repository: image.repository.clone(),
            tag: image.tag.clone()?,
        })
    }
}

#[derive(Debug, Clone)]
struct CacheEntry {
    digest: String,
    fetched_at: DateTime<Utc>,
}

struct Inner {
    global: Arc<Semaphore>,
    per_registry: Mutex<HashMap<String, Arc<Semaphore>>>,
    backoff_until: Mutex<HashMap<String, DateTime<Utc>>>,
    cache: Mutex<HashMap<CacheKey, CacheEntry>>,
    checking_hosts: Mutex<HashSet<i64>>,
    update_labels: Mutex<HashMap<(i64, String), String>>,
    client: RegistryClient,
}

impl Default for Inner {
    fn default() -> Self {
        Self {
            global: Arc::new(Semaphore::new(GLOBAL_CONCURRENCY)),
            per_registry: Mutex::new(HashMap::new()),
            backoff_until: Mutex::new(HashMap::new()),
            cache: Mutex::new(HashMap::new()),
            checking_hosts: Mutex::new(HashSet::new()),
            update_labels: Mutex::new(HashMap::new()),
            client: RegistryClient::default(),
        }
    }
}

/// Governador compartilhado de consultas a registries (ADR 028).
#[derive(Clone, Default)]
pub struct RegistryGovernor {
    inner: Arc<Inner>,
}

/// Guarda RAII que marca o host como `checking = true` enquanto a verificação
/// está em curso.
pub struct HostCheckGuard {
    governor: RegistryGovernor,
    probe_id: i64,
}

impl Drop for HostCheckGuard {
    fn drop(&mut self) {
        self.governor.lock_checking().remove(&self.probe_id);
    }
}

/// TTL do cache = 90% do intervalo configurado em horas (ADR 030 §2.4).
#[must_use]
pub fn cache_ttl(interval_hours: u32) -> Duration {
    let total_secs = i64::from(interval_hours.max(1)).saturating_mul(3600);
    Duration::seconds((total_secs * 9) / 10)
}

impl RegistryGovernor {
    /// Instala o governador no `shared_store` do processo (idempotente).
    pub fn install(ctx: &AppContext) -> Self {
        if let Some(existing) = ctx.shared_store.get::<Self>() {
            return existing;
        }
        let governor = Self::default();
        ctx.shared_store.insert(governor.clone());
        governor
    }

    /// Obtém o governador do processo (instala sob demanda em testes).
    #[must_use]
    pub fn from_context(ctx: &AppContext) -> Self {
        ctx.shared_store
            .get::<Self>()
            .unwrap_or_else(|| Self::install(ctx))
    }

    /// Tenta iniciar a verificação de `probe_id`. Devolve `None` se já há uma
    /// em andamento no mesmo host.
    #[must_use]
    pub fn begin_host_check(&self, probe_id: i64) -> Option<HostCheckGuard> {
        if self.lock_checking().insert(probe_id) {
            Some(HostCheckGuard {
                governor: self.clone(),
                probe_id,
            })
        } else {
            None
        }
    }

    /// Há uma verificação em andamento para `probe_id`?
    #[must_use]
    pub fn is_checking(&self, probe_id: i64) -> bool {
        self.lock_checking().contains(&probe_id)
    }

    /// Atualiza as labels soberanas `com.netmonitor.update` observadas no
    /// último inventário de `probe_id` (substitui entradas antigas do host).
    pub fn set_host_update_labels(&self, probe_id: i64, labels: HashMap<String, String>) {
        let mut map = self.lock_update_labels();
        map.retain(|(id, _), _| *id != probe_id);
        for (container_name, value) in labels {
            map.insert((probe_id, container_name), value);
        }
    }

    /// Mapa contendo a label soberana `com.netmonitor.update` do container,
    /// caso observada no último inventário do host.
    #[must_use]
    pub fn container_update_labels(
        &self,
        probe_id: i64,
        container_name: &str,
    ) -> HashMap<String, String> {
        self.lock_update_labels()
            .get(&(probe_id, container_name.to_string()))
            .map(|value| HashMap::from([(UPDATE_LABEL.to_string(), value.clone())]))
            .unwrap_or_default()
    }

    /// Consulta o cache sem fazer rede.
    #[must_use]
    pub fn cached(
        &self,
        image: &ImageRef,
        ttl: Duration,
        force: bool,
        now: DateTime<Utc>,
    ) -> Option<String> {
        let key = CacheKey::from_ref(image)?;
        let cache = self.lock_cache();
        let entry = cache.get(&key)?;
        let age = now - entry.fetched_at;
        let max_age = if force {
            Duration::seconds(FORCE_CACHE_WINDOW_SECS).min(ttl)
        } else {
            ttl
        };
        (age < max_age).then(|| entry.digest.clone())
    }

    /// Grava um digest obtido com sucesso no cache.
    pub fn record_success(&self, image: &ImageRef, digest: String, now: DateTime<Utc>) {
        if let Some(key) = CacheKey::from_ref(image) {
            self.lock_cache().insert(
                key,
                CacheEntry {
                    digest,
                    fetched_at: now,
                },
            );
        }
    }

    /// Invalida o cache de uma imagem específica (antes de um update de CI).
    pub fn invalidate(&self, image: &ImageRef) {
        if let Some(key) = CacheKey::from_ref(image) {
            self.lock_cache().remove(&key);
        }
    }

    /// Registra backoff de rate-limit (429) para `registry`.
    pub fn record_rate_limit(
        &self,
        registry: &str,
        retry_after: Option<u64>,
        now: DateTime<Utc>,
    ) -> DateTime<Utc> {
        let secs = retry_after
            .and_then(|s| i64::try_from(s).ok())
            .filter(|s| *s > 0)
            .unwrap_or(DEFAULT_RATE_LIMIT_BACKOFF_SECS);
        let until = now + Duration::seconds(secs);
        self.lock_backoff().insert(registry.to_string(), until);
        until
    }

    /// Devolve até quando `registry` está em backoff de rate-limit, se ativo.
    #[must_use]
    pub fn rate_limited_until(&self, registry: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        self.lock_backoff()
            .get(registry)
            .copied()
            .filter(|until| *until > now)
    }

    /// Consulta o digest remoto respeitando cache, backoff 429 e semáforos.
    ///
    /// # Errors
    ///
    /// [`RegistryError`] do cliente ou `RateLimited` se o backoff estiver ativo.
    #[allow(clippy::too_many_arguments)]
    pub async fn query(
        &self,
        image: &ImageRef,
        auth: Option<&RegistryAuth>,
        insecure: bool,
        bypass_cache: bool,
        ttl: Duration,
        force: bool,
        now: DateTime<Utc>,
    ) -> Result<RemoteDigest, RegistryError> {
        if !bypass_cache {
            if let Some(digest) = self.cached(image, ttl, force, now) {
                return Ok(RemoteDigest { digest });
            }
        }
        if let Some(until) = self.rate_limited_until(&image.registry, now) {
            let remaining = (until - now).num_seconds().max(1);
            return Err(RegistryError::RateLimited {
                retry_after: u64::try_from(remaining).ok(),
            });
        }

        let _global = self
            .inner
            .global
            .acquire()
            .await
            .map_err(|_| RegistryError::Unreachable("semáforo global fechado".into()))?;
        let reg_sem = self.registry_semaphore(&image.registry);
        let _reg = reg_sem
            .acquire()
            .await
            .map_err(|_| RegistryError::Unreachable("semáforo do registry fechado".into()))?;

        match self
            .inner
            .client
            .remote_digest(image, auth, insecure, now)
            .await
        {
            Ok(result) => {
                self.record_success(image, result.digest.clone(), now);
                Ok(result)
            }
            Err(RegistryError::RateLimited { retry_after }) => {
                self.record_rate_limit(&image.registry, retry_after, now);
                Err(RegistryError::RateLimited { retry_after })
            }
            Err(error) => Err(error),
        }
    }

    fn registry_semaphore(&self, registry: &str) -> Arc<Semaphore> {
        let mut map = self
            .inner
            .per_registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Arc::clone(
            map.entry(registry.to_string())
                .or_insert_with(|| Arc::new(Semaphore::new(PER_REGISTRY_CONCURRENCY))),
        )
    }

    fn lock_cache(&self) -> std::sync::MutexGuard<'_, HashMap<CacheKey, CacheEntry>> {
        self.inner
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn lock_backoff(&self) -> std::sync::MutexGuard<'_, HashMap<String, DateTime<Utc>>> {
        self.inner
            .backoff_until
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn lock_checking(&self) -> std::sync::MutexGuard<'_, HashSet<i64>> {
        self.inner
            .checking_hosts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn lock_update_labels(&self) -> std::sync::MutexGuard<'_, HashMap<(i64, String), String>> {
        self.inner
            .update_labels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    fn at(secs: i64) -> DateTime<Utc> {
        Utc.timestamp_opt(1_765_000_000 + secs, 0)
            .single()
            .expect("ts")
    }

    #[test]
    fn cache_respeita_ttl_de_90_por_cento_e_force_pula_apos_cinco_minutos() {
        let gov = RegistryGovernor::default();
        let img = ImageRef::parse("nginx:alpine").expect("ref");
        let ttl = cache_ttl(6); // 5h24m = 19440s
        assert_eq!(ttl.num_seconds(), 19_440);

        let digest = format!("sha256:{}", "a".repeat(64));
        gov.record_success(&img, digest.clone(), at(0));

        assert_eq!(
            gov.cached(&img, ttl, false, at(19_439)),
            Some(digest.clone())
        );
        assert_eq!(gov.cached(&img, ttl, false, at(19_440)), None);

        // `force = true` usa cache recente (< 5 min), mas pula se >= 5 min.
        assert_eq!(gov.cached(&img, ttl, true, at(299)), Some(digest));
        assert_eq!(gov.cached(&img, ttl, true, at(300)), None);

        gov.invalidate(&img);
        assert_eq!(gov.cached(&img, ttl, false, at(1)), None);
    }

    #[test]
    fn backoff_429_usa_retry_after_ou_quinze_minutos() {
        let gov = RegistryGovernor::default();
        let until_default = gov.record_rate_limit("docker.io", None, at(100));
        assert_eq!(until_default, at(100 + DEFAULT_RATE_LIMIT_BACKOFF_SECS));
        assert_eq!(
            gov.rate_limited_until("docker.io", at(500)),
            Some(until_default)
        );
        assert_eq!(gov.rate_limited_until("docker.io", until_default), None);

        let until_custom = gov.record_rate_limit("ghcr.io", Some(90), at(100));
        assert_eq!(until_custom, at(190));
    }

    #[test]
    fn guarda_de_host_impede_verificacao_duplicada() {
        let gov = RegistryGovernor::default();
        assert!(!gov.is_checking(12));
        let guard = gov.begin_host_check(12).expect("primeiro entra");
        assert!(gov.is_checking(12));
        assert!(gov.begin_host_check(12).is_none());
        drop(guard);
        assert!(!gov.is_checking(12));
    }

    #[test]
    fn labels_soberanas_sao_substituidas_por_host() {
        let gov = RegistryGovernor::default();
        gov.set_host_update_labels(
            12,
            HashMap::from([
                ("web".into(), "notify".into()),
                ("old".into(), "disabled".into()),
            ]),
        );
        gov.set_host_update_labels(99, HashMap::from([("other".into(), "notify".into())]));

        assert_eq!(
            gov.container_update_labels(12, "web")
                .get(UPDATE_LABEL)
                .map(String::as_str),
            Some("notify")
        );

        // Novo inventário no host 12 remove `old` sem tocar no host 99.
        gov.set_host_update_labels(12, HashMap::from([("web".into(), "notify".into())]));
        assert!(gov.container_update_labels(12, "old").is_empty());
        assert_eq!(
            gov.container_update_labels(99, "other")
                .get(UPDATE_LABEL)
                .map(String::as_str),
            Some("notify")
        );
    }
}
