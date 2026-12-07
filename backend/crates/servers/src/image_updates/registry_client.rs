//! Cliente da Distribution API v2 para consulta de digests de imagem (ADR 030).
//!
//! * Usa `HEAD /v2/<repo>/manifests/<tag>` com `Accept` para OCI Index,
//!   Docker Manifest List v2, Manifest v2 e OCI Manifest — devolvendo o digest
//!   do index multi-arquitetura, o mesmo gravado em `RepoDigests`.
//! * Trata desafios `Bearer` (com cache de token em memória do cliente) e
//!   `Basic`. `realm` exige `https://` salvo quando `insecure == true` (hosts
//!   explicitamente em `insecureRegistries`).
//! * Fallback `GET` + SHA-256 (limite de 4 MiB) quando o registry omite
//!   `Docker-Content-Digest` no `HEAD`, **nunca no Docker Hub** (onde `GET`
//!   conta como pull).
//! * Timeout de 10 s; nunca vaza credenciais em erros ou logs.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use chrono::{DateTime, Utc};
use futures::StreamExt;
use reqwest::{
    header::{ACCEPT, AUTHORIZATION, RETRY_AFTER, WWW_AUTHENTICATE},
    Client, Response, StatusCode,
};
use serde::Deserialize;
use sha2::{Digest as _, Sha256};

use agent_protocol::docker::stacks::RegistryAuth;

use super::reference::{is_valid_digest, ImageRef, DOCKER_HUB_REGISTRY};

/// Timeout por chamada HTTP ao registry (ADR 030 §2.4 / §8).
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// Teto de bytes do corpo no fallback `GET` (4 MiB, ADR 030 §8).
pub const MAX_FALLBACK_GET_BYTES: usize = 4 * 1024 * 1024;
/// Margem de renovação antes do vencimento do token Bearer.
const TOKEN_SKEW_SECS: i64 = 30;
/// Validade padrão quando o servidor de token omite `expires_in`.
const DEFAULT_TOKEN_TTL_SECS: i64 = 300;

const ACCEPT_MANIFESTS: &str = "application/vnd.oci.image.index.v1+json, \
                                application/vnd.docker.distribution.manifest.list.v2+json, \
                                application/vnd.docker.distribution.manifest.v2+json, \
                                application/vnd.oci.image.manifest.v1+json";
const DOCKER_CONTENT_DIGEST: &str = "docker-content-digest";

/// Digest remoto retornado pelo registry para uma tag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteDigest {
    pub digest: String,
}

/// Erros tipados da consulta ao registry.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RegistryError {
    #[error("O registry recusou a consulta: {0}")]
    Unauthorized(String),
    #[error("Imagem ou tag não encontrada no registry")]
    NotFound,
    #[error("Limite de consultas atingido no registry")]
    RateLimited { retry_after: Option<u64> },
    #[error("Registry inacessível: {0}")]
    Unreachable(String),
    #[error("Resposta inesperada do registry: {0}")]
    Protocol(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct TokenKey {
    api_host: String,
    repository: String,
    username: Option<String>,
}

#[derive(Debug, Clone)]
struct CachedToken {
    token: String,
    expires_at: DateTime<Utc>,
}

/// Desafio extraído de `WWW-Authenticate`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthChallenge {
    Bearer {
        realm: String,
        service: Option<String>,
        scope: Option<String>,
    },
    Basic,
}

/// Interpreta o cabeçalho `WWW-Authenticate` (`Bearer realm="...",...` ou `Basic`).
#[must_use]
pub fn parse_www_authenticate(header: &str) -> Option<AuthChallenge> {
    let trimmed = header.trim();
    let (scheme, rest) = match trimmed.split_once(char::is_whitespace) {
        Some((s, r)) => (s, r.trim()),
        None => (trimmed, ""),
    };
    if scheme.eq_ignore_ascii_case("basic") {
        return Some(AuthChallenge::Basic);
    }
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let mut realm = None;
    let mut service = None;
    let mut scope = None;

    let bytes = rest.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b',') {
            i += 1;
        }
        let key_start = i;
        while i < bytes.len() && bytes[i] != b'=' && bytes[i] != b',' {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            break;
        }
        let key = rest[key_start..i].trim().to_ascii_lowercase();
        i += 1; // '='
        let value = if i < bytes.len() && bytes[i] == b'"' {
            i += 1;
            let mut val = String::new();
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    val.push(bytes[i + 1] as char);
                    i += 2;
                } else if bytes[i] == b'"' {
                    i += 1;
                    break;
                } else {
                    val.push(bytes[i] as char);
                    i += 1;
                }
            }
            val
        } else {
            let val_start = i;
            while i < bytes.len() && bytes[i] != b',' {
                i += 1;
            }
            rest[val_start..i].trim().to_string()
        };
        match key.as_str() {
            "realm" => realm = Some(value),
            "service" => service = Some(value),
            "scope" => scope = Some(value),
            _ => {}
        }
    }
    Some(AuthChallenge::Bearer {
        realm: realm?,
        service,
        scope,
    })
}

/// Interpreta `Retry-After` (segundos inteiros ou data HTTP RFC 2822).
#[must_use]
pub fn parse_retry_after(raw: &str, now: DateTime<Utc>) -> Option<u64> {
    let trimmed = raw.trim();
    if let Ok(secs) = trimmed.parse::<u64>() {
        return Some(secs);
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc2822(trimmed) {
        let delta = (dt.with_timezone(&Utc) - now).num_seconds();
        return Some(u64::try_from(delta.max(0)).unwrap_or(0));
    }
    None
}

#[derive(Deserialize)]
struct BearerTokenResponse {
    token: Option<String>,
    access_token: Option<String>,
    expires_in: Option<i64>,
}

/// Cliente HTTP da Distribution API v2 com cache de tokens Bearer por instância.
#[derive(Clone)]
pub struct RegistryClient {
    http: Client,
    tokens: Arc<Mutex<HashMap<TokenKey, CachedToken>>>,
}

impl Default for RegistryClient {
    fn default() -> Self {
        Self::new(REQUEST_TIMEOUT)
    }
}

impl RegistryClient {
    /// Cria um cliente com timeout configurável (útil em testes com 5 s).
    ///
    /// # Panics
    ///
    /// Apenas se o backend TLS do `reqwest` falhar ao inicializar.
    #[must_use]
    pub fn new(timeout: Duration) -> Self {
        let http = Client::builder()
            .timeout(timeout)
            .redirect(reqwest::redirect::Policy::limited(5))
            .user_agent("NetMonitor/image-updates")
            .build()
            .unwrap_or_else(|_| Client::new());
        Self {
            http,
            tokens: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Consulta o digest publicado para a tag de `image`.
    ///
    /// # Errors
    ///
    /// [`RegistryError`] tipado (nunca inclui segredos).
    pub async fn remote_digest(
        &self,
        image: &ImageRef,
        auth: Option<&RegistryAuth>,
        insecure: bool,
        now: DateTime<Utc>,
    ) -> Result<RemoteDigest, RegistryError> {
        self.query_digest(image, auth, insecure, now)
            .await
            .map_err(|error| explain_refusal(error, auth.is_some()))
    }

    async fn query_digest(
        &self,
        image: &ImageRef,
        auth: Option<&RegistryAuth>,
        insecure: bool,
        now: DateTime<Utc>,
    ) -> Result<RemoteDigest, RegistryError> {
        let tag = image
            .tag
            .as_deref()
            .ok_or_else(|| RegistryError::Protocol("Referência sem tag".into()))?;
        let scheme = if insecure { "http" } else { "https" };
        let url = format!(
            "{scheme}://{}/v2/{}/manifests/{tag}",
            image.api_host, image.repository
        );

        let token_key = TokenKey {
            api_host: image.api_host.clone(),
            repository: image.repository.clone(),
            username: auth.map(|a| a.username.clone()),
        };

        let cached_bearer = self.get_cached_token(&token_key, now);
        let first_auth = cached_bearer.as_deref().map(RequestAuth::Bearer);
        let response = self.send_head(&url, first_auth).await?;

        let (response, active_auth) = if response.status() == StatusCode::UNAUTHORIZED {
            let challenge_header = response
                .headers()
                .get(WWW_AUTHENTICATE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
                .to_string();
            let Some(challenge) = parse_www_authenticate(&challenge_header) else {
                return Err(RegistryError::Unauthorized(
                    "credenciais ausentes ou inválidas".into(),
                ));
            };
            match challenge {
                AuthChallenge::Bearer {
                    realm,
                    service,
                    scope,
                } => {
                    let token = self
                        .fetch_bearer_token(
                            &realm,
                            service.as_deref(),
                            scope.as_deref(),
                            &image.repository,
                            auth,
                            insecure,
                            now,
                        )
                        .await?;
                    self.store_cached_token(token_key, token.clone());
                    let retry = self
                        .send_head(&url, Some(RequestAuth::Bearer(&token.token)))
                        .await?;
                    (retry, Some(OwnedAuth::Bearer(token.token)))
                }
                AuthChallenge::Basic => {
                    let Some(cred) = auth else {
                        return Err(RegistryError::Unauthorized(
                            "registry exige autenticação Basic".into(),
                        ));
                    };
                    let retry = self.send_head(&url, Some(RequestAuth::Basic(cred))).await?;
                    (retry, Some(OwnedAuth::Basic(cred.clone())))
                }
            }
        } else {
            let owned = cached_bearer.map(OwnedAuth::Bearer);
            (response, owned)
        };

        self.resolve_response(&url, image, response, active_auth.as_ref(), now)
            .await
    }

    async fn send_head(
        &self,
        url: &str,
        auth: Option<RequestAuth<'_>>,
    ) -> Result<Response, RegistryError> {
        let mut req = self.http.head(url).header(ACCEPT, ACCEPT_MANIFESTS);
        req = apply_auth(req, auth);
        req.send()
            .await
            .map_err(|error| RegistryError::Unreachable(error.to_string()))
    }

    #[allow(clippy::too_many_arguments)]
    async fn fetch_bearer_token(
        &self,
        realm: &str,
        service: Option<&str>,
        scope: Option<&str>,
        repository: &str,
        auth: Option<&RegistryAuth>,
        insecure: bool,
        now: DateTime<Utc>,
    ) -> Result<CachedToken, RegistryError> {
        let parsed = reqwest::Url::parse(realm)
            .map_err(|_| RegistryError::Protocol("realm Bearer malformado".into()))?;
        let scheme = parsed.scheme();
        if scheme != "https" && !(insecure && scheme == "http") {
            return Err(RegistryError::Protocol(
                "realm Bearer precisa usar https".into(),
            ));
        }

        let mut token_url = parsed;
        {
            let mut pairs = token_url.query_pairs_mut();
            if let Some(svc) = service.filter(|s| !s.is_empty()) {
                pairs.append_pair("service", svc);
            }
            let effective_scope = scope.filter(|s| !s.is_empty()).map_or_else(
                || format!("repository:{repository}:pull"),
                ToString::to_string,
            );
            pairs.append_pair("scope", &effective_scope);
        }

        let mut req = self.http.get(token_url);
        if let Some(cred) = auth {
            req = req.basic_auth(&cred.username, Some(cred.secret.expose()));
        }
        let resp = req
            .send()
            .await
            .map_err(|error| RegistryError::Unreachable(error.to_string()))?;
        match resp.status() {
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                return Err(RegistryError::Unauthorized(
                    "servidor de tokens recusou as credenciais".into(),
                ));
            }
            StatusCode::TOO_MANY_REQUESTS => {
                let retry_after = resp
                    .headers()
                    .get(RETRY_AFTER)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|raw| parse_retry_after(raw, now));
                return Err(RegistryError::RateLimited { retry_after });
            }
            status if !status.is_success() => {
                return Err(RegistryError::Unreachable(format!(
                    "servidor de tokens respondeu HTTP {}",
                    status.as_u16()
                )));
            }
            _ => {}
        }
        let body: BearerTokenResponse = resp
            .json()
            .await
            .map_err(|_| RegistryError::Protocol("resposta de token Bearer inválida".into()))?;
        let token = body
            .token
            .or(body.access_token)
            .filter(|t| !t.trim().is_empty())
            .ok_or_else(|| RegistryError::Protocol("token Bearer vazio".into()))?;
        let ttl = body
            .expires_in
            .unwrap_or(DEFAULT_TOKEN_TTL_SECS)
            .max(TOKEN_SKEW_SECS);
        let expires_at = now + chrono::Duration::seconds(ttl.saturating_sub(TOKEN_SKEW_SECS));
        Ok(CachedToken { token, expires_at })
    }

    async fn resolve_response(
        &self,
        url: &str,
        image: &ImageRef,
        response: Response,
        auth: Option<&OwnedAuth>,
        now: DateTime<Utc>,
    ) -> Result<RemoteDigest, RegistryError> {
        let status = response.status();
        if status.is_success() {
            if let Some(digest) = extract_digest_header(&response) {
                return Ok(RemoteDigest { digest });
            }
            // Fallback GET + SHA-256 — NUNCA no Docker Hub (conta como pull).
            if image.registry == DOCKER_HUB_REGISTRY {
                return Err(RegistryError::Protocol(
                    "Docker Hub omitiu o cabeçalho Docker-Content-Digest".into(),
                ));
            }
            return self.fallback_get_digest(url, auth, now).await;
        }
        Err(map_error_status(&response, now))
    }

    async fn fallback_get_digest(
        &self,
        url: &str,
        auth: Option<&OwnedAuth>,
        now: DateTime<Utc>,
    ) -> Result<RemoteDigest, RegistryError> {
        let mut req = self.http.get(url).header(ACCEPT, ACCEPT_MANIFESTS);
        req = apply_auth(req, auth.map(OwnedAuth::as_ref));
        let response = req
            .send()
            .await
            .map_err(|error| RegistryError::Unreachable(error.to_string()))?;
        if !response.status().is_success() {
            return Err(map_error_status(&response, now));
        }
        if let Some(digest) = extract_digest_header(&response) {
            return Ok(RemoteDigest { digest });
        }
        let mut hasher = Sha256::new();
        let mut total = 0usize;
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|error| RegistryError::Unreachable(error.to_string()))?;
            total = total.saturating_add(chunk.len());
            if total > MAX_FALLBACK_GET_BYTES {
                return Err(RegistryError::Protocol(
                    "Manifest excede o limite de 4 MiB".into(),
                ));
            }
            hasher.update(&chunk);
        }
        let digest = format!("sha256:{}", hex::encode(hasher.finalize()));
        Ok(RemoteDigest { digest })
    }

    fn get_cached_token(&self, key: &TokenKey, now: DateTime<Utc>) -> Option<String> {
        let tokens = self
            .tokens
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        tokens
            .get(key)
            .filter(|entry| entry.expires_at > now)
            .map(|entry| entry.token.clone())
    }

    fn store_cached_token(&self, key: TokenKey, token: CachedToken) {
        self.tokens
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(key, token);
    }
}

enum RequestAuth<'a> {
    Bearer(&'a str),
    Basic(&'a RegistryAuth),
}

enum OwnedAuth {
    Bearer(String),
    Basic(RegistryAuth),
}

impl OwnedAuth {
    fn as_ref(&self) -> RequestAuth<'_> {
        match self {
            Self::Bearer(token) => RequestAuth::Bearer(token),
            Self::Basic(cred) => RequestAuth::Basic(cred),
        }
    }
}

fn apply_auth(
    req: reqwest::RequestBuilder,
    auth: Option<RequestAuth<'_>>,
) -> reqwest::RequestBuilder {
    match auth {
        Some(RequestAuth::Bearer(token)) => req.header(AUTHORIZATION, format!("Bearer {token}")),
        Some(RequestAuth::Basic(cred)) => {
            req.basic_auth(&cred.username, Some(cred.secret.expose()))
        }
        None => req,
    }
}

/// Uma recusa sem credencial não é "credencial recusada": o registry só diz
/// que não entrega a imagem a quem não se identifica — imagem privada ou que
/// não existe ali.
fn explain_refusal(error: RegistryError, sent_credential: bool) -> RegistryError {
    match error {
        RegistryError::Unauthorized(_) if !sent_credential => RegistryError::Unauthorized(
            "a imagem só é entregue com login (privada ou inexistente)".into(),
        ),
        RegistryError::Unauthorized(_) => {
            RegistryError::Unauthorized("a credencial cadastrada não foi aceita".into())
        }
        other => other,
    }
}

fn extract_digest_header(response: &Response) -> Option<String> {
    response
        .headers()
        .get(DOCKER_CONTENT_DIGEST)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|value| is_valid_digest(value))
        .map(ToString::to_string)
}

fn map_error_status(response: &Response, now: DateTime<Utc>) -> RegistryError {
    match response.status() {
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
            RegistryError::Unauthorized(format!("HTTP {}", response.status().as_u16()))
        }
        StatusCode::NOT_FOUND => RegistryError::NotFound,
        StatusCode::TOO_MANY_REQUESTS => {
            let retry_after = response
                .headers()
                .get(RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(|raw| parse_retry_after(raw, now));
            RegistryError::RateLimited { retry_after }
        }
        status if status.is_server_error() => {
            RegistryError::Unreachable(format!("HTTP {}", status.as_u16()))
        }
        status => RegistryError::Protocol(format!("HTTP {}", status.as_u16())),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::{
        extract::State,
        http::HeaderMap,
        response::IntoResponse,
        routing::{get, head},
        Router,
    };
    use base64::Engine as _;
    use tokio::net::TcpListener;

    use agent_protocol::docker::stacks::Secret;

    use super::*;

    const TEST_TIMEOUT: Duration = Duration::from_secs(5);

    async fn serve(app: Router) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        addr.to_string()
    }

    #[test]
    fn parse_www_authenticate_cobre_bearer_e_basic() {
        let bearer = parse_www_authenticate(
            r#"Bearer realm="https://auth.docker.io/token",service="registry.docker.io",scope="repository:library/nginx:pull""#,
        )
        .expect("bearer");
        assert_eq!(
            bearer,
            AuthChallenge::Bearer {
                realm: "https://auth.docker.io/token".into(),
                service: Some("registry.docker.io".into()),
                scope: Some("repository:library/nginx:pull".into()),
            }
        );
        assert_eq!(
            parse_www_authenticate(r#"Basic realm="Registry""#),
            Some(AuthChallenge::Basic)
        );
        assert_eq!(parse_www_authenticate("Digest foo=bar"), None);
    }

    #[tokio::test]
    async fn desafio_bearer_faz_troca_de_token_e_reaproveita_cache() {
        let token_hits = Arc::new(AtomicUsize::new(0));
        let digest = format!("sha256:{}", "a".repeat(64));
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr").to_string();

        let realm = format!("http://{addr}/token");
        let digest_clone = digest.clone();
        let hits = Arc::clone(&token_hits);
        let app = Router::new()
            .route(
                "/v2/acme/api/manifests/latest",
                head(move |headers: HeaderMap| {
                    let realm = realm.clone();
                    let digest = digest_clone.clone();
                    async move {
                        if headers.get(AUTHORIZATION).and_then(|v| v.to_str().ok())
                            == Some("Bearer tok-123")
                        {
                            (
                                StatusCode::OK,
                                [(DOCKER_CONTENT_DIGEST, digest)],
                            )
                                .into_response()
                        } else {
                            (
                                StatusCode::UNAUTHORIZED,
                                [(
                                    WWW_AUTHENTICATE,
                                    format!(
                                        r#"Bearer realm="{realm}",service="local",scope="repository:acme/api:pull""#
                                    ),
                                )],
                            )
                                .into_response()
                        }
                    }
                }),
            )
            .route(
                "/token",
                get(move |State(hits): State<Arc<AtomicUsize>>| async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    axum::Json(serde_json::json!({
                        "token": "tok-123",
                        "expires_in": 300
                    }))
                }),
            )
            .with_state(hits);
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = RegistryClient::new(TEST_TIMEOUT);
        let image = ImageRef::parse(&format!("{addr}/acme/api:latest")).expect("ref");
        let now = Utc::now();

        let first =
            tokio::time::timeout(TEST_TIMEOUT, client.remote_digest(&image, None, true, now))
                .await
                .expect("timeout")
                .expect("digest");
        assert_eq!(first.digest, digest);
        assert_eq!(token_hits.load(Ordering::SeqCst), 1);

        // Segunda consulta usa o token em cache sem chamar `/token` de novo.
        let second = tokio::time::timeout(
            TEST_TIMEOUT,
            client.remote_digest(&image, None, true, now + chrono::Duration::seconds(30)),
        )
        .await
        .expect("timeout")
        .expect("digest");
        assert_eq!(second.digest, digest);
        assert_eq!(token_hits.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn desafio_basic_envia_credencial() {
        let digest = format!("sha256:{}", "b".repeat(64));
        let expected_auth = format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode("bot:segredo")
        );
        let digest_clone = digest.clone();
        let addr = serve(Router::new().route(
            "/v2/team/app/manifests/v1",
            head(move |headers: HeaderMap| {
                let expected = expected_auth.clone();
                let digest = digest_clone.clone();
                async move {
                    if headers.get(AUTHORIZATION).and_then(|v| v.to_str().ok())
                        == Some(expected.as_str())
                    {
                        (StatusCode::OK, [(DOCKER_CONTENT_DIGEST, digest)]).into_response()
                    } else {
                        (StatusCode::UNAUTHORIZED, [(WWW_AUTHENTICATE, "Basic")]).into_response()
                    }
                }
            }),
        ))
        .await;

        let client = RegistryClient::new(TEST_TIMEOUT);
        let image = ImageRef::parse(&format!("{addr}/team/app:v1")).expect("ref");
        let auth = RegistryAuth {
            registry: addr.clone(),
            username: "bot".into(),
            secret: Secret::new("segredo"),
        };

        let result = tokio::time::timeout(
            TEST_TIMEOUT,
            client.remote_digest(&image, Some(&auth), true, Utc::now()),
        )
        .await
        .expect("timeout")
        .expect("ok");
        assert_eq!(result.digest, digest);
    }

    #[tokio::test]
    async fn rate_limit_429_retorna_retry_after() {
        let addr = serve(Router::new().route(
            "/v2/app/manifests/latest",
            head(|| async {
                (StatusCode::TOO_MANY_REQUESTS, [(RETRY_AFTER, "120")]).into_response()
            }),
        ))
        .await;

        let client = RegistryClient::new(TEST_TIMEOUT);
        let image = ImageRef::parse(&format!("{addr}/app:latest")).expect("ref");
        let err = tokio::time::timeout(
            TEST_TIMEOUT,
            client.remote_digest(&image, None, true, Utc::now()),
        )
        .await
        .expect("timeout")
        .expect_err("429");
        assert_eq!(
            err,
            RegistryError::RateLimited {
                retry_after: Some(120),
            }
        );
    }

    #[tokio::test]
    async fn head_sem_digest_faz_fallback_get_e_calcula_sha256() {
        let body =
            r#"{"schemaVersion":2,"mediaType":"application/vnd.oci.image.manifest.v1+json"}"#;
        let expected = format!("sha256:{}", hex::encode(Sha256::digest(body.as_bytes())));
        let addr = serve(Router::new().route(
            "/v2/custom/svc/manifests/stable",
            head(|| async { StatusCode::OK }).get(move || async move { (StatusCode::OK, body) }),
        ))
        .await;

        let client = RegistryClient::new(TEST_TIMEOUT);
        let image = ImageRef::parse(&format!("{addr}/custom/svc:stable")).expect("ref");
        let result = tokio::time::timeout(
            TEST_TIMEOUT,
            client.remote_digest(&image, None, true, Utc::now()),
        )
        .await
        .expect("timeout")
        .expect("ok");
        assert_eq!(result.digest, expected);
    }
}
