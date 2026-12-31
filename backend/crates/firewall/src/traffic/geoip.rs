//! Enriquecimento GeoIP / ASN offline com DB-IP Lite (CC BY 4.0).
//!
//! - **Ligado por padrão** (decisão #45), com chave para desligar em
//!   `system_settings` (`firewall.geoip.enabled`) ou `FIREWALL_GEOIP_ENABLED=false`.
//! - **Rust puro + `flate2` (zero crate nova):** lê os arquivos oficiais
//!   DB-IP Lite `.csv.gz` (`dbip-country-lite-YYYY-MM.csv.gz` e
//!   `dbip-asn-lite-YYYY-MM.csv.gz`) em tabelas ordenadas IPv4 (`u32`) e IPv6
//!   (`u128`) com busca binária `O(log N)` (< 200 ns por lookup) e cache LRU
//!   em memória.
//! - **Zero chamada externa no caminho quente:** o download acontece apenas no
//!   líder (`sync_now` / rotina periódica) com validação **anti-SSRF**
//!   (exige `https://`, resolve DNS e recusa IPs privados/loopback/CGNAT/ULA)
//!   e **fail-open** offline (sem internet o sistema segue operando sem erro).
//! - **Fora do backup:** arquivos em `GEOIP_DIR` são base pública substituível.

use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Read},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
    time::Duration,
};

use chrono::{DateTime, Datelike, Utc};
use flate2::read::GzDecoder;
use netmonitor_core::{
    models::system_settings,
    shared::{
        errors::{AppError, AppResult},
        transaction::begin_write,
    },
};
use sea_orm::{ConnectionTrait, DatabaseConnection};

use super::model::{GeoInfo, GeoIpStatusDto};

pub const GEOIP_SETTING_KEY: &str = "firewall.geoip.enabled";
pub const GEOIP_PROVIDER: &str = "DB-IP Lite";
pub const GEOIP_ATTRIBUTION_TEXT: &str = "IP Geolocation by DB-IP (CC BY 4.0)";
pub const GEOIP_ATTRIBUTION_URL: &str = "https://db-ip.com";

/// Teto de download por arquivo `.csv.gz` (proteção contra resposta gigante).
const MAX_DOWNLOAD_BYTES: usize = 48 * 1024 * 1024;
/// Teto de leitura descomprimida (proteção contra gzip bomb).
const MAX_DECOMPRESSED_BYTES: u64 = 256 * 1024 * 1024;
/// Teto de faixas por base (proteção contra exaustão de memória).
const MAX_GEOIP_ENTRIES: usize = 1_500_000;
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(90);
const CACHE_CAPACITY: usize = 2_048;

#[derive(Debug, Clone, PartialEq, Eq)]
struct CountryV4 {
    start: u32,
    end: u32,
    code: [u8; 2],
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CountryV6 {
    start: u128,
    end: u128,
    code: [u8; 2],
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AsnV4 {
    start: u32,
    end: u32,
    asn: u32,
    org_idx: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AsnV6 {
    start: u128,
    end: u128,
    asn: u32,
    org_idx: u32,
}

#[derive(Debug, Default)]
struct GeoTables {
    countries_v4: Vec<CountryV4>,
    countries_v6: Vec<CountryV6>,
    asns_v4: Vec<AsnV4>,
    asns_v6: Vec<AsnV6>,
    orgs: Vec<String>,
}

impl GeoTables {
    fn is_loaded(&self) -> bool {
        !self.countries_v4.is_empty()
            || !self.countries_v6.is_empty()
            || !self.asns_v4.is_empty()
            || !self.asns_v6.is_empty()
    }

    fn lookup_country(&self, ip: IpAddr) -> Option<String> {
        match ip {
            IpAddr::V4(v4) => {
                let target = u32::from(v4);
                let idx = self
                    .countries_v4
                    .partition_point(|range| range.start <= target);
                let entry = idx.checked_sub(1).and_then(|i| self.countries_v4.get(i))?;
                (target <= entry.end).then(|| String::from_utf8_lossy(&entry.code).into_owned())
            }
            IpAddr::V6(v6) => {
                let target = u128::from(v6);
                let idx = self
                    .countries_v6
                    .partition_point(|range| range.start <= target);
                let entry = idx.checked_sub(1).and_then(|i| self.countries_v6.get(i))?;
                (target <= entry.end).then(|| String::from_utf8_lossy(&entry.code).into_owned())
            }
        }
    }

    fn lookup_asn(&self, ip: IpAddr) -> Option<(u32, Option<String>)> {
        match ip {
            IpAddr::V4(v4) => {
                let target = u32::from(v4);
                let idx = self.asns_v4.partition_point(|range| range.start <= target);
                let entry = idx.checked_sub(1).and_then(|i| self.asns_v4.get(i))?;
                (target <= entry.end)
                    .then(|| (entry.asn, self.orgs.get(entry.org_idx as usize).cloned()))
            }
            IpAddr::V6(v6) => {
                let target = u128::from(v6);
                let idx = self.asns_v6.partition_point(|range| range.start <= target);
                let entry = idx.checked_sub(1).and_then(|i| self.asns_v6.get(i))?;
                (target <= entry.end)
                    .then(|| (entry.asn, self.orgs.get(entry.org_idx as usize).cloned()))
            }
        }
    }

    fn lookup(&self, ip: IpAddr) -> Option<GeoInfo> {
        let country = self.lookup_country(ip);
        let (asn, asn_org) = match self.lookup_asn(ip) {
            Some((a, org)) => (Some(a), org),
            None => (None, None),
        };
        if country.is_none() && asn.is_none() {
            None
        } else {
            Some(GeoInfo {
                country,
                asn,
                asn_org,
            })
        }
    }
}

#[derive(Debug)]
struct GeoIpState {
    enabled: bool,
    tables: GeoTables,
    cache: HashMap<IpAddr, Option<GeoInfo>>,
    last_synced_at: Option<DateTime<Utc>>,
    last_error: Option<String>,
    data_dir: PathBuf,
}

/// Serviço único de enriquecimento GeoIP/ASN (compartilhado via `Arc`/clone).
#[derive(Clone)]
pub struct GeoIpEnricher {
    inner: Arc<RwLock<GeoIpState>>,
}

impl Default for GeoIpEnricher {
    fn default() -> Self {
        Self::new(default_geoip_dir(), default_enabled_from_env())
    }
}

impl GeoIpEnricher {
    #[must_use]
    pub fn new(data_dir: PathBuf, enabled: bool) -> Self {
        Self {
            inner: Arc::new(RwLock::new(GeoIpState {
                enabled,
                tables: GeoTables::default(),
                cache: HashMap::with_capacity(256),
                last_synced_at: None,
                last_error: None,
                data_dir,
            })),
        }
    }

    /// Tenta carregar arquivos `.csv.gz` já existentes em disco (`GEOIP_DIR`).
    /// Fail-open: arquivos ausentes ou corrompidos apenas registram aviso.
    pub fn load_from_disk(&self) -> bool {
        let dir = match self.inner.read() {
            Ok(state) => state.data_dir.clone(),
            Err(_) => return false,
        };
        let country_path = dir.join("dbip-country-lite.csv.gz");
        let asn_path = dir.join("dbip-asn-lite.csv.gz");

        let mut tables = GeoTables::default();
        if country_path.exists() {
            match load_country_gz(&country_path, &mut tables) {
                Ok(n) => tracing::info!(faixas = n, "GeoIP DB-IP Lite Country carregado do disco"),
                Err(err) => tracing::warn!(%err, "falha ao ler dbip-country-lite.csv.gz"),
            }
        }
        if asn_path.exists() {
            match load_asn_gz(&asn_path, &mut tables) {
                Ok(n) => tracing::info!(faixas = n, "GeoIP DB-IP Lite ASN carregado do disco"),
                Err(err) => tracing::warn!(%err, "falha ao ler dbip-asn-lite.csv.gz"),
            }
        }

        let loaded = tables.is_loaded();
        if loaded {
            if let Ok(mut state) = self.inner.write() {
                state.tables = tables;
                state.cache.clear();
            }
        }
        loaded
    }

    /// Carrega tabelas diretamente a partir de CSVs em texto/bytes (útil para
    /// testes unitários e fixtures sem rede).
    pub fn load_csv_bytes(
        &self,
        country_csv: Option<&[u8]>,
        asn_csv: Option<&[u8]>,
    ) -> AppResult<()> {
        let mut tables = GeoTables::default();
        if let Some(bytes) = country_csv {
            parse_country_csv(BufReader::new(bytes), &mut tables)?;
        }
        if let Some(bytes) = asn_csv {
            parse_asn_csv(BufReader::new(bytes), &mut tables)?;
        }
        sort_tables(&mut tables);
        if let Ok(mut state) = self.inner.write() {
            state.tables = tables;
            state.cache.clear();
            state.last_synced_at = Some(Utc::now());
            state.last_error = None;
        }
        Ok(())
    }

    #[must_use]
    pub fn is_available(&self) -> bool {
        self.inner
            .read()
            .is_ok_and(|s| s.enabled && s.tables.is_loaded())
    }

    #[must_use]
    pub fn is_enabled(&self) -> bool {
        self.inner.read().is_ok_and(|s| s.enabled)
    }

    pub fn set_enabled_in_memory(&self, enabled: bool) {
        if let Ok(mut state) = self.inner.write() {
            state.enabled = enabled;
            if !enabled {
                state.cache.clear();
            }
        }
    }

    #[must_use]
    pub fn status(&self) -> GeoIpStatusDto {
        match self.inner.read() {
            Ok(state) => GeoIpStatusDto {
                enabled: state.enabled,
                available: state.enabled && state.tables.is_loaded(),
                provider: GEOIP_PROVIDER.to_string(),
                attribution_text: GEOIP_ATTRIBUTION_TEXT.to_string(),
                attribution_url: GEOIP_ATTRIBUTION_URL.to_string(),
                last_synced_at: state.last_synced_at.map(|dt| dt.to_rfc3339()),
                last_error: state.last_error.clone(),
            },
            Err(_) => GeoIpStatusDto {
                enabled: false,
                available: false,
                provider: GEOIP_PROVIDER.to_string(),
                attribution_text: GEOIP_ATTRIBUTION_TEXT.to_string(),
                attribution_url: GEOIP_ATTRIBUTION_URL.to_string(),
                last_synced_at: None,
                last_error: Some("estado GeoIP indisponível".into()),
            },
        }
    }

    /// Consulta país/ASN/organização de um IP.
    /// Curto-circuita IPs privados/loopback/CGNAT/link-local/ULA antes de tocar
    /// no índice.
    #[must_use]
    pub fn lookup(&self, ip: IpAddr) -> Option<GeoInfo> {
        if is_non_public_ip(ip) {
            return None;
        }
        // Fast path sob lock de leitura (cache hit).
        if let Ok(state) = self.inner.read() {
            if !state.enabled || !state.tables.is_loaded() {
                return None;
            }
            if let Some(cached) = state.cache.get(&ip) {
                return cached.clone();
            }
        } else {
            return None;
        }

        // Cache miss: resolve via busca binária e memoriza até `CACHE_CAPACITY`.
        let mut state = self.inner.write().ok()?;
        if !state.enabled || !state.tables.is_loaded() {
            return None;
        }
        if let Some(cached) = state.cache.get(&ip) {
            return cached.clone();
        }
        let info = state.tables.lookup(ip);
        if state.cache.len() >= CACHE_CAPACITY {
            state.cache.clear();
        }
        state.cache.insert(ip, info.clone());
        info
    }

    /// Sincroniza DB-IP Lite Country e ASN no líder (fail-open offline, anti-SSRF).
    pub async fn sync_now(&self, now: DateTime<Utc>) -> GeoIpStatusDto {
        if !self.is_enabled() {
            return self.status();
        }
        let (country_url, asn_url) = configured_dbip_urls(now);
        let dir = match self.inner.read() {
            Ok(state) => state.data_dir.clone(),
            Err(_) => return self.status(),
        };

        let result = self
            .download_and_install(&dir, &country_url, &asn_url, now)
            .await;

        if let Err(err) = result {
            tracing::warn!(%err, "sincronização GeoIP DB-IP Lite falhou (fail-open)");
            if let Ok(mut state) = self.inner.write() {
                state.last_error = Some(err.to_string());
            }
        }
        self.status()
    }

    async fn download_and_install(
        &self,
        dir: &Path,
        country_url: &str,
        asn_url: &str,
        now: DateTime<Utc>,
    ) -> AppResult<()> {
        let (country_host, country_addrs) = validate_public_https_url(country_url).await?;
        let (asn_host, asn_addrs) = validate_public_https_url(asn_url).await?;

        // Fixa os IPs validados no cliente HTTP para eliminar TOCTOU / DNS rebinding.
        let mut builder = reqwest::Client::builder()
            .timeout(DOWNLOAD_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("NetMonitor/GeoIP-Sync");
        if country_host.parse::<IpAddr>().is_err() {
            builder = builder.resolve_to_addrs(&country_host, &country_addrs);
        }
        if asn_host != country_host && asn_host.parse::<IpAddr>().is_err() {
            builder = builder.resolve_to_addrs(&asn_host, &asn_addrs);
        }
        let client = builder
            .build()
            .map_err(|e| AppError::Internal(anyhow::anyhow!("erro ao criar cliente HTTP: {e}")))?;

        let country_gz = download_bounded(&client, country_url).await?;
        let asn_gz = download_bounded(&client, asn_url).await?;

        // Parseia em memória (spawn_blocking) com limite contra gzip bomb antes
        // de tocar no disco ou na tabela ativa.
        let tables =
            tokio::task::spawn_blocking(move || -> AppResult<(GeoTables, Vec<u8>, Vec<u8>)> {
                let mut tables = GeoTables::default();
                parse_country_csv(
                    BufReader::new(
                        GzDecoder::new(country_gz.as_slice()).take(MAX_DECOMPRESSED_BYTES),
                    ),
                    &mut tables,
                )?;
                parse_asn_csv(
                    BufReader::new(GzDecoder::new(asn_gz.as_slice()).take(MAX_DECOMPRESSED_BYTES)),
                    &mut tables,
                )?;
                sort_tables(&mut tables);
                Ok((tables, country_gz, asn_gz))
            })
            .await
            .map_err(|e| AppError::Internal(anyhow::anyhow!("erro ao decodificar DB-IP: {e}")))??;

        let (tables, country_gz, asn_gz) = tables;

        // Persiste atomicamente em disco (melhor esforço: se o volume for RO, ainda usa em RAM).
        if tokio::fs::create_dir_all(dir).await.is_ok() {
            let _ = write_atomic(&dir.join("dbip-country-lite.csv.gz"), &country_gz).await;
            let _ = write_atomic(&dir.join("dbip-asn-lite.csv.gz"), &asn_gz).await;
        }

        if let Ok(mut state) = self.inner.write() {
            state.tables = tables;
            state.cache.clear();
            state.last_synced_at = Some(now);
            state.last_error = None;
        }
        Ok(())
    }
}

/// Lê a preferência `firewall.geoip.enabled` de `system_settings` (padrão `true`
/// salvo env `FIREWALL_GEOIP_ENABLED=false`).
pub async fn load_enabled_setting<C: ConnectionTrait>(db: &C) -> bool {
    if !default_enabled_from_env() {
        return false;
    }
    let row = system_settings::Model::get(db, GEOIP_SETTING_KEY)
        .await
        .ok()
        .flatten();
    row.and_then(|m| m.value).is_none_or(|raw| {
        !matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "false" | "0" | "no" | "off"
        )
    })
}

/// Persiste a chave `firewall.geoip.enabled` em `system_settings` via
/// `begin_write` + upsert atômico (`system_settings::Model::set`, `AGENTS.md §3`)
/// e atualiza o enricher em memória.
pub async fn set_enabled(
    db: &DatabaseConnection,
    enricher: &GeoIpEnricher,
    enabled: bool,
) -> AppResult<GeoIpStatusDto> {
    let encoded = if enabled { "true" } else { "false" }.to_string();
    let txn = begin_write(db).await?;
    system_settings::Model::set(&txn, GEOIP_SETTING_KEY, Some(encoded)).await?;
    txn.commit().await?;

    enricher.set_enabled_in_memory(enabled);
    Ok(enricher.status())
}

/// Retorna `true` para IPs privados, loopback, link-local, CGNAT, RFC 2544
/// (`198.18.0.0/15`), multicast, broadcast ou ULA IPv6 — nunca consultados no
/// GeoIP e sempre recusados no validador anti-SSRF.
#[must_use]
pub fn is_non_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, _, _] = v4.octets();
            v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_broadcast()
                || v4.is_multicast()
                || v4.is_unspecified()
                || (a == 100 && (64..=127).contains(&b)) // RFC 6598 CGNAT
                || (a == 192 && b == 0) // 192.0.0.0/24 / TEST-NET-1
                || (a == 198 && (b == 18 || b == 19)) // RFC 2544 benchmark
                || a == 0
                || a >= 240
        }
        IpAddr::V6(v6) => {
            let seg0 = v6.segments()[0];
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (seg0 & 0xfe00) == 0xfc00 // ULA fc00::/7
                || (seg0 & 0xffc0) == 0xfe80 // link-local fe80::/10
                || v6
                    .to_ipv4_mapped()
                    .is_some_and(|v4| is_non_public_ip(IpAddr::V4(v4)))
        }
    }
}

/// Validação anti-SSRF: exige `https://`, proíbe credenciais/host privado literal
/// e resolve o DNS confirmando que todos os endereços são públicos.
/// Retorna `(host, addrs)` para fixação no `reqwest::ClientBuilder::resolve_to_addrs`.
pub async fn validate_public_https_url(raw: &str) -> AppResult<(String, Vec<SocketAddr>)> {
    let url = reqwest::Url::parse(raw).map_err(|_| AppError::validation("URL GeoIP inválida"))?;
    if url.scheme() != "https" {
        return Err(AppError::validation(
            "URL GeoIP deve usar exclusivamente HTTPS",
        ));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(AppError::validation(
            "URL GeoIP não pode conter credenciais embutidas",
        ));
    }
    let host = url
        .host_str()
        .ok_or_else(|| AppError::validation("URL GeoIP sem host"))?;
    if host.eq_ignore_ascii_case("localhost")
        || host.ends_with(".local")
        || host.ends_with(".internal")
    {
        return Err(AppError::validation("Host local recusado (anti-SSRF)"));
    }
    let port = url.port_or_known_default().unwrap_or(443);
    if let Ok(ip) = host.parse::<IpAddr>() {
        if is_non_public_ip(ip) {
            return Err(AppError::validation(
                "Endereço IP não-público recusado (anti-SSRF)",
            ));
        }
        return Ok((host.to_string(), vec![SocketAddr::new(ip, port)]));
    }
    let resolved = tokio::net::lookup_host((host, port))
        .await
        .map_err(|e| AppError::validation(format!("DNS da URL GeoIP falhou: {e}")))?;
    let mut addrs = Vec::new();
    for addr in resolved {
        if is_non_public_ip(addr.ip()) {
            return Err(AppError::validation(
                "URL GeoIP resolveu para IP interno/privado (anti-SSRF)",
            ));
        }
        addrs.push(addr);
    }
    if addrs.is_empty() {
        return Err(AppError::validation("URL GeoIP sem endereços DNS"));
    }
    Ok((host.to_string(), addrs))
}

async fn download_bounded(client: &reqwest::Client, url: &str) -> AppResult<Vec<u8>> {
    use futures::StreamExt;
    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| AppError::Internal(anyhow::anyhow!("falha no download GeoIP: {e}")))?;
    if !resp.status().is_success() {
        return Err(AppError::Internal(anyhow::anyhow!(
            "download GeoIP retornou HTTP {}",
            resp.status()
        )));
    }
    let mut out = Vec::new();
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk
            .map_err(|e| AppError::Internal(anyhow::anyhow!("erro lendo corpo GeoIP: {e}")))?;
        if out.len().saturating_add(chunk.len()) > MAX_DOWNLOAD_BYTES {
            return Err(AppError::validation(
                "arquivo GeoIP excedeu o limite máximo de 48 MiB",
            ));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

async fn write_atomic(target: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = target.with_extension("tmp");
    tokio::fs::write(&tmp, bytes).await?;
    tokio::fs::rename(&tmp, target).await
}

#[must_use]
pub fn default_geoip_dir() -> PathBuf {
    if let Some(dir) = std::env::var("GEOIP_DIR")
        .ok()
        .filter(|v| !v.trim().is_empty())
    {
        return PathBuf::from(dir);
    }
    if let Some(root) = std::env::var("STORAGE_LOCAL_ROOT")
        .ok()
        .filter(|v| !v.trim().is_empty())
    {
        return PathBuf::from(root).join("geoip");
    }
    let data_dir = Path::new("/data");
    if data_dir.is_dir() {
        return data_dir.join("geoip");
    }
    std::env::temp_dir().join("netmonitor-geoip")
}

#[must_use]
pub fn default_enabled_from_env() -> bool {
    !matches!(
        std::env::var("FIREWALL_GEOIP_ENABLED")
            .ok()
            .as_deref()
            .map(|s| s.trim().to_ascii_lowercase())
            .as_deref(),
        Some("false" | "0" | "no" | "off")
    )
}

#[must_use]
pub fn configured_dbip_urls(now: DateTime<Utc>) -> (String, String) {
    let ym = format!("{:04}-{:02}", now.year(), now.month());
    let country = std::env::var("GEOIP_COUNTRY_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| {
            format!("https://download.db-ip.com/free/dbip-country-lite-{ym}.csv.gz")
        });
    let asn = std::env::var("GEOIP_ASN_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("https://download.db-ip.com/free/dbip-asn-lite-{ym}.csv.gz"));
    (country, asn)
}

fn load_country_gz(path: &Path, tables: &mut GeoTables) -> AppResult<usize> {
    let file = std::fs::File::open(path)
        .map_err(|e| AppError::Internal(anyhow::anyhow!("erro abrindo {path:?}: {e}")))?;
    let before = tables.countries_v4.len() + tables.countries_v6.len();
    parse_country_csv(
        BufReader::new(GzDecoder::new(file).take(MAX_DECOMPRESSED_BYTES)),
        tables,
    )?;
    sort_tables(tables);
    Ok((tables.countries_v4.len() + tables.countries_v6.len()).saturating_sub(before))
}

fn load_asn_gz(path: &Path, tables: &mut GeoTables) -> AppResult<usize> {
    let file = std::fs::File::open(path)
        .map_err(|e| AppError::Internal(anyhow::anyhow!("erro abrindo {path:?}: {e}")))?;
    let before = tables.asns_v4.len() + tables.asns_v6.len();
    parse_asn_csv(
        BufReader::new(GzDecoder::new(file).take(MAX_DECOMPRESSED_BYTES)),
        tables,
    )?;
    sort_tables(tables);
    Ok((tables.asns_v4.len() + tables.asns_v6.len()).saturating_sub(before))
}

/// Parseia CSV DB-IP Lite Country: `start_ip,end_ip,CC`.
fn parse_country_csv<R: BufRead>(reader: R, tables: &mut GeoTables) -> AppResult<()> {
    for line in reader.lines() {
        let Ok(line) = line else { break };
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if tables
            .countries_v4
            .len()
            .saturating_add(tables.countries_v6.len())
            >= MAX_GEOIP_ENTRIES
        {
            return Err(AppError::validation(
                "base GeoIP Country excedeu o limite máximo de faixas",
            ));
        }
        let mut parts = trimmed.splitn(3, ',');
        let (Some(start_s), Some(end_s), Some(cc_s)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let cc = cc_s.trim().trim_matches('"');
        if cc.len() != 2 || cc.eq_ignore_ascii_case("ZZ") {
            continue;
        }
        let bytes = cc.as_bytes();
        let code = [bytes[0].to_ascii_uppercase(), bytes[1].to_ascii_uppercase()];
        if let (Ok(s), Ok(e)) = (
            start_s.trim().parse::<Ipv4Addr>(),
            end_s.trim().parse::<Ipv4Addr>(),
        ) {
            tables.countries_v4.push(CountryV4 {
                start: u32::from(s),
                end: u32::from(e),
                code,
            });
        } else if let (Ok(s), Ok(e)) = (
            start_s.trim().parse::<Ipv6Addr>(),
            end_s.trim().parse::<Ipv6Addr>(),
        ) {
            tables.countries_v6.push(CountryV6 {
                start: u128::from(s),
                end: u128::from(e),
                code,
            });
        }
    }
    Ok(())
}

/// Parseia CSV DB-IP Lite ASN: `start_ip,end_ip,asn,"Organization Name"`.
fn parse_asn_csv<R: BufRead>(reader: R, tables: &mut GeoTables) -> AppResult<()> {
    let mut org_intern: HashMap<String, u32> = HashMap::new();
    for (idx, org) in tables.orgs.iter().enumerate() {
        if let Ok(i) = u32::try_from(idx) {
            org_intern.insert(org.clone(), i);
        }
    }

    for line in reader.lines() {
        let Ok(line) = line else { break };
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if tables.asns_v4.len().saturating_add(tables.asns_v6.len()) >= MAX_GEOIP_ENTRIES {
            return Err(AppError::validation(
                "base GeoIP ASN excedeu o limite máximo de faixas",
            ));
        }
        let mut parts = trimmed.splitn(4, ',');
        let (Some(start_s), Some(end_s), Some(asn_s), Some(org_s)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let Ok(asn) = asn_s.trim().parse::<u32>() else {
            continue;
        };
        if asn == 0 {
            continue;
        }
        let org_clean = org_s.trim().trim_matches('"').replace("\"\"", "\"");
        let org_idx = if let Some(&idx) = org_intern.get(&org_clean) {
            idx
        } else {
            let Ok(idx) = u32::try_from(tables.orgs.len()) else {
                continue;
            };
            tables.orgs.push(org_clean.clone());
            org_intern.insert(org_clean, idx);
            idx
        };

        if let (Ok(s), Ok(e)) = (
            start_s.trim().parse::<Ipv4Addr>(),
            end_s.trim().parse::<Ipv4Addr>(),
        ) {
            tables.asns_v4.push(AsnV4 {
                start: u32::from(s),
                end: u32::from(e),
                asn,
                org_idx,
            });
        } else if let (Ok(s), Ok(e)) = (
            start_s.trim().parse::<Ipv6Addr>(),
            end_s.trim().parse::<Ipv6Addr>(),
        ) {
            tables.asns_v6.push(AsnV6 {
                start: u128::from(s),
                end: u128::from(e),
                asn,
                org_idx,
            });
        }
    }
    Ok(())
}

fn sort_tables(tables: &mut GeoTables) {
    tables.countries_v4.sort_unstable_by_key(|r| r.start);
    tables.countries_v6.sort_unstable_by_key(|r| r.start);
    tables.asns_v4.sort_unstable_by_key(|r| r.start);
    tables.asns_v6.sort_unstable_by_key(|r| r.start);
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use flate2::{write::GzEncoder, Compression};

    use super::*;

    #[test]
    fn lookup_dbip_csv_resolve_pais_asn_e_curto_circuita_privados() {
        let country_csv = b"1.1.1.0,1.1.1.255,AU\n8.8.8.0,8.8.8.255,US\n2606:4700::,2606:4700:ffff:ffff:ffff:ffff:ffff:ffff,US\n";
        let asn_csv =
            b"1.1.1.0,1.1.1.255,13335,\"Cloudflare, Inc.\"\n8.8.8.0,8.8.8.255,15169,Google LLC\n";

        let enricher = GeoIpEnricher::new(std::env::temp_dir(), true);
        enricher
            .load_csv_bytes(Some(country_csv), Some(asn_csv))
            .expect("carrega");
        assert!(enricher.is_available());

        let cf = enricher.lookup("1.1.1.1".parse().unwrap()).expect("cf");
        assert_eq!(cf.country.as_deref(), Some("AU"));
        assert_eq!(cf.asn, Some(13335));
        assert_eq!(cf.asn_org.as_deref(), Some("Cloudflare, Inc."));

        let v6 = enricher
            .lookup("2606:4700:4700::1111".parse().unwrap())
            .expect("v6");
        assert_eq!(v6.country.as_deref(), Some("US"));

        // Privados/CGNAT/loopback sempre retornam None.
        assert_eq!(enricher.lookup("192.168.1.1".parse().unwrap()), None);
        assert_eq!(enricher.lookup("10.8.0.1".parse().unwrap()), None);
        assert_eq!(enricher.lookup("100.64.0.1".parse().unwrap()), None);
        assert_eq!(enricher.lookup("127.0.0.1".parse().unwrap()), None);

        // Desligar limpa disponibilidade imediatamente.
        enricher.set_enabled_in_memory(false);
        assert!(!enricher.is_available());
        assert_eq!(enricher.lookup("1.1.1.1".parse().unwrap()), None);
    }

    #[test]
    fn carrega_dbip_gzip_do_disco_e_expoe_atribuicao_cc_by_4() {
        let dir = tempfile::tempdir().expect("tempdir");
        let write_gz = |name: &str, data: &[u8]| {
            let mut enc = GzEncoder::new(Vec::new(), Compression::fast());
            enc.write_all(data).unwrap();
            let gz = enc.finish().unwrap();
            std::fs::write(dir.path().join(name), gz).unwrap();
        };
        write_gz(
            "dbip-country-lite.csv.gz",
            b"200.160.0.0,200.160.255.255,BR\n",
        );
        write_gz(
            "dbip-asn-lite.csv.gz",
            b"200.160.0.0,200.160.255.255,22548,\"NIC.br\"\n",
        );

        let enricher = GeoIpEnricher::new(dir.path().to_path_buf(), true);
        assert!(enricher.load_from_disk());
        let br = enricher.lookup("200.160.2.3".parse().unwrap()).expect("br");
        assert_eq!(br.country.as_deref(), Some("BR"));
        assert_eq!(br.asn, Some(22548));
        assert_eq!(br.asn_org.as_deref(), Some("NIC.br"));

        let status = enricher.status();
        assert!(status.enabled);
        assert!(status.available);
        assert_eq!(status.provider, GEOIP_PROVIDER);
        assert!(status.attribution_text.contains("CC BY 4.0"));
    }

    #[tokio::test]
    async fn anti_ssrf_recusa_http_localhost_e_ips_privados() {
        assert!(validate_public_https_url("http://download.db-ip.com/a.gz")
            .await
            .is_err());
        assert!(validate_public_https_url("https://localhost/a.gz")
            .await
            .is_err());
        assert!(validate_public_https_url("https://127.0.0.1/a.gz")
            .await
            .is_err());
        assert!(validate_public_https_url("https://10.0.0.1/a.gz")
            .await
            .is_err());
        assert!(validate_public_https_url("https://169.254.169.254/latest")
            .await
            .is_err());
        assert!(validate_public_https_url("https://198.18.0.1/a.gz")
            .await
            .is_err());
        assert!(validate_public_https_url("https://user:pass@1.1.1.1/a.gz")
            .await
            .is_err());
        let (host, addrs) = validate_public_https_url("https://1.1.1.1/a.gz")
            .await
            .expect("ip publico valido");
        assert_eq!(host, "1.1.1.1");
        assert_eq!(addrs.len(), 1);
    }
}
