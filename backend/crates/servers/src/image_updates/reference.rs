//! Parser puro de referências de imagem Docker/OCI e normalização de hosts
//! de registry (ADR 030).
//!
//! Exemplos:
//! * `"nginx"` → `docker.io` (`registry-1.docker.io`), `library/nginx`, tag `latest`
//! * `"ghcr.io/acme/api:1.2"` → `ghcr.io`, `acme/api`, tag `1.2`
//! * `"localhost:5000/app:v1"` → `localhost:5000`, `app`, tag `v1`
//! * `"nginx@sha256:..."` → `pinned` (`digest = Some(...)`)

/// Host lógico canônico do Docker Hub.
pub const DOCKER_HUB_REGISTRY: &str = "docker.io";
/// Host da Distribution API v2 do Docker Hub.
pub const DOCKER_HUB_API_HOST: &str = "registry-1.docker.io";

/// Referência de imagem normalizada para consulta de registry e comparação.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ImageRef {
    /// Host lógico (`docker.io`, `ghcr.io`, `localhost:5000`).
    pub registry: String,
    /// Host usado nas requisições HTTP da Distribution API v2.
    pub api_host: String,
    /// Repositório normalizado (`library/nginx`, `acme/api`).
    pub repository: String,
    /// Tag (`latest` por padrão quando sem tag e sem digest).
    pub tag: Option<String>,
    /// Digest fixado (`sha256:<64 hex>`), quando veio `@sha256:...`.
    pub digest: Option<String>,
}

/// Normaliza o host de um registry, unificando os aliases do Docker Hub em
/// `docker.io`.
#[must_use]
pub fn normalize_registry_host(raw: &str) -> String {
    let trimmed = raw
        .trim()
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .trim_end_matches('/')
        .to_ascii_lowercase();
    match trimmed.as_str() {
        ""
        | "docker.io"
        | "index.docker.io"
        | "registry-1.docker.io"
        | "registry.hub.docker.com" => DOCKER_HUB_REGISTRY.to_string(),
        _ => trimmed,
    }
}

/// Confere o formato `sha256:<64 hex minúsculos>`.
#[must_use]
pub fn is_valid_digest(raw: &str) -> bool {
    raw.strip_prefix("sha256:").is_some_and(|hex| {
        hex.len() == 64
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

/// Verdadeiro quando a referência é um ID cru de imagem: `sha256:...` ou o
/// ID abreviado (12 a 64 hex) que a Engine mostra no lugar do nome quando a
/// tag do container deixou de existir (ex.: `3488b4df2f03`).
#[must_use]
pub fn is_image_id(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.starts_with("sha256:") {
        return !trimmed.contains('/');
    }
    (12..=64).contains(&trimmed.len())
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_registry_segment(segment: &str) -> bool {
    segment.eq_ignore_ascii_case("localhost") || segment.contains('.') || segment.contains(':')
}

fn valid_tag(tag: &str) -> bool {
    !tag.is_empty()
        && tag.len() <= 128
        && !tag.starts_with('.')
        && !tag.starts_with('-')
        && tag
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

fn valid_repository(repo: &str) -> bool {
    !repo.is_empty()
        && repo.len() <= 255
        && !repo.starts_with('/')
        && !repo.ends_with('/')
        && !repo.contains("//")
        && repo.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'/' | b'-' | b'_' | b'.')
        })
}

impl ImageRef {
    /// Faz o parse de uma referência de imagem Docker/OCI.
    ///
    /// Retorna `None` para referências vazias, malformadas ou IDs crus
    /// (`sha256:...`).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty()
            || trimmed.len() > 512
            || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
            || is_image_id(trimmed)
        {
            return None;
        }

        let (before_digest, digest) = match trimmed.split_once('@') {
            Some((name, digest)) => {
                if !is_valid_digest(digest) {
                    return None;
                }
                (name, Some(digest.to_string()))
            }
            None => (trimmed, None),
        };
        if before_digest.is_empty() {
            return None;
        }

        let last_slash = before_digest.rfind('/').map_or(0, |idx| idx + 1);
        let (name_part, explicit_tag) = match before_digest[last_slash..].rfind(':') {
            Some(rel) => {
                let split = last_slash + rel;
                let tag = &before_digest[split + 1..];
                if !valid_tag(tag) {
                    return None;
                }
                (&before_digest[..split], Some(tag.to_string()))
            }
            None => (before_digest, None),
        };

        let (registry, repository) = match name_part.split_once('/') {
            Some((first, rest)) if is_registry_segment(first) => {
                let registry = normalize_registry_host(first);
                let rest = rest.to_ascii_lowercase();
                let repo = if registry == DOCKER_HUB_REGISTRY && !rest.contains('/') {
                    format!("library/{rest}")
                } else {
                    rest
                };
                (registry, repo)
            }
            Some(_) => (
                DOCKER_HUB_REGISTRY.to_string(),
                name_part.to_ascii_lowercase(),
            ),
            None => (
                DOCKER_HUB_REGISTRY.to_string(),
                format!("library/{}", name_part.to_ascii_lowercase()),
            ),
        };

        if !valid_repository(&repository) {
            return None;
        }

        let api_host = if registry == DOCKER_HUB_REGISTRY {
            DOCKER_HUB_API_HOST.to_string()
        } else {
            registry.clone()
        };

        let tag = match (explicit_tag, &digest) {
            (Some(tag), _) => Some(tag),
            (None, None) => Some("latest".to_string()),
            (None, Some(_)) => None,
        };

        Some(Self {
            registry,
            api_host,
            repository,
            tag,
            digest,
        })
    }

    /// Imagem do espaço oficial do Docker Hub (`library/*`): é onde cai todo
    /// nome sem registry nem dono (`nextjus-api:prod`). Ninguém além do Docker
    /// publica ali e toda imagem oficial é pública — então uma recusa (401 ou
    /// 404) para uma delas quer dizer que ela nunca foi publicada, não que
    /// falta credencial.
    #[must_use]
    pub fn is_hub_library(&self) -> bool {
        self.registry == DOCKER_HUB_REGISTRY && self.repository.starts_with("library/")
    }

    /// Verdadeiro quando a referência fixa um `@sha256:...`.
    #[must_use]
    pub const fn is_pinned(&self) -> bool {
        self.digest.is_some()
    }

    /// Forma canônica para casar imagens de containers e hooks do CI
    /// (ex.: `docker.io/library/nginx:latest`, `ghcr.io/acme/api:1.2`).
    #[must_use]
    pub fn canonical(&self) -> String {
        match (&self.tag, &self.digest) {
            (_, Some(digest)) => format!("{}/{}@{digest}", self.registry, self.repository),
            (Some(tag), None) => format!("{}/{}:{tag}", self.registry, self.repository),
            (None, None) => format!("{}/{}:latest", self.registry, self.repository),
        }
    }

    /// Extrai o digest de uma entrada de `RepoDigests` (ex.:
    /// `"nginx@sha256:..."` ou `"ghcr.io/acme/api@sha256:..."`) se ela
    /// pertencer ao mesmo registry e repositório desta referência.
    #[must_use]
    pub fn matching_repo_digest<'a>(&self, repo_digest: &'a str) -> Option<&'a str> {
        let (repo_part, digest) = repo_digest.trim().split_once('@')?;
        if !is_valid_digest(digest) {
            return None;
        }
        let parsed = Self::parse(&format!("{repo_part}:latest"))?;
        (parsed.registry == self.registry && parsed.repository == self.repository).then_some(digest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_e_canonico_em_tabela() {
        let digest = format!("sha256:{}", "a".repeat(64));
        let cases = [
            (
                "nginx",
                "docker.io",
                "registry-1.docker.io",
                "library/nginx",
                Some("latest"),
                None,
                "docker.io/library/nginx:latest",
            ),
            (
                "nginx:alpine",
                "docker.io",
                "registry-1.docker.io",
                "library/nginx",
                Some("alpine"),
                None,
                "docker.io/library/nginx:alpine",
            ),
            (
                "index.docker.io/nginx:1.27",
                "docker.io",
                "registry-1.docker.io",
                "library/nginx",
                Some("1.27"),
                None,
                "docker.io/library/nginx:1.27",
            ),
            (
                "registry-1.docker.io/bitnami/redis:7",
                "docker.io",
                "registry-1.docker.io",
                "bitnami/redis",
                Some("7"),
                None,
                "docker.io/bitnami/redis:7",
            ),
            (
                "maxupunk/netmonitor-agent:latest",
                "docker.io",
                "registry-1.docker.io",
                "maxupunk/netmonitor-agent",
                Some("latest"),
                None,
                "docker.io/maxupunk/netmonitor-agent:latest",
            ),
            (
                "ghcr.io/Acme/Api:v2.1",
                "ghcr.io",
                "ghcr.io",
                "acme/api",
                Some("v2.1"),
                None,
                "ghcr.io/acme/api:v2.1",
            ),
            (
                "localhost:5000/app:dev",
                "localhost:5000",
                "localhost:5000",
                "app",
                Some("dev"),
                None,
                "localhost:5000/app:dev",
            ),
            (
                "localhost/team/app",
                "localhost",
                "localhost",
                "team/app",
                Some("latest"),
                None,
                "localhost/team/app:latest",
            ),
            (
                "10.0.0.5:5000/ns/svc:1",
                "10.0.0.5:5000",
                "10.0.0.5:5000",
                "ns/svc",
                Some("1"),
                None,
                "10.0.0.5:5000/ns/svc:1",
            ),
        ];

        for (raw, reg, api, repo, tag, expected_digest, canon) in cases {
            let parsed = ImageRef::parse(raw).unwrap_or_else(|| panic!("falhou para {raw}"));
            assert_eq!(parsed.registry, reg, "{raw}");
            assert_eq!(parsed.api_host, api, "{raw}");
            assert_eq!(parsed.repository, repo, "{raw}");
            assert_eq!(parsed.tag.as_deref(), tag, "{raw}");
            assert_eq!(parsed.digest.as_deref(), expected_digest, "{raw}");
            assert_eq!(parsed.canonical(), canon, "{raw}");
            assert!(!parsed.is_pinned(), "{raw}");
        }

        let pinned_raw = format!("ghcr.io/acme/api@{digest}");
        let pinned = ImageRef::parse(&pinned_raw).expect("pinned");
        assert!(pinned.is_pinned());
        assert_eq!(pinned.tag, None);
        assert_eq!(pinned.digest.as_deref(), Some(digest.as_str()));
        assert_eq!(pinned.canonical(), format!("ghcr.io/acme/api@{digest}"));

        let tag_and_digest = ImageRef::parse(&format!("nginx:alpine@{digest}")).expect("both");
        assert!(tag_and_digest.is_pinned());
        assert_eq!(tag_and_digest.tag.as_deref(), Some("alpine"));
        assert_eq!(
            tag_and_digest.canonical(),
            format!("docker.io/library/nginx@{digest}")
        );
    }

    #[test]
    fn referencias_invalidas_e_ids_crus_retornam_none() {
        let digest = format!("sha256:{}", "b".repeat(64));
        assert!(is_image_id(&digest));
        assert!(is_image_id("3488b4df2f03"));
        assert!(!is_image_id("nginx"));
        assert!(!is_image_id("cafe"));
        for bad in [
            "",
            "   ",
            digest.as_str(),
            "3488b4df2f03",
            "nginx:",
            "nginx@sha256:abc",
            "ghcr.io/acme/api:bad tag",
            "/leading/slash:1",
            "ghcr.io//double:1",
        ] {
            assert!(ImageRef::parse(bad).is_none(), "aceitou {bad}");
        }
    }

    #[test]
    fn casa_repo_digest_com_aliases_do_hub() {
        let digest = format!("sha256:{}", "c".repeat(64));
        let nginx = ImageRef::parse("nginx:alpine").expect("ok");
        assert_eq!(
            nginx.matching_repo_digest(&format!("nginx@{digest}")),
            Some(digest.as_str())
        );
        assert_eq!(
            nginx.matching_repo_digest(&format!("docker.io/library/nginx@{digest}")),
            Some(digest.as_str())
        );
        assert_eq!(nginx.matching_repo_digest(&format!("redis@{digest}")), None);
    }

    #[test]
    fn espaco_oficial_do_hub() {
        assert!(ImageRef::parse("nextjus-api:prod")
            .expect("ok")
            .is_hub_library());
        assert!(ImageRef::parse("docker.io/library/nginx")
            .expect("ok")
            .is_hub_library());
        assert!(!ImageRef::parse("acme/api:1").expect("ok").is_hub_library());
        assert!(!ImageRef::parse("ghcr.io/acme/api:1")
            .expect("ok")
            .is_hub_library());
    }
}
