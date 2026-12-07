//! Atualização de imagens e recriação de containers (ADR 030).
//!
//! A verificação de "há versão nova?" roda **na central** (HEAD de manifest,
//! sem nova permissão no agente). O agente só puxa e recria pela operação
//! fechada `DockerCall::UpdateContainer` (e `DockerCall::PullImage`), ambas sob
//! `Permission::Update`, recebendo a credencial só no momento do pull pelo
//! cabeçalho `X-Registry-Auth` (nunca em disco) e só quando o registry da
//! credencial corresponde ao da imagem.

use serde::{Deserialize, Serialize};

use super::{
    stacks::{validate_env_secret, validate_registry, RegistryAuth},
    DockerError,
};

/// Label do container que restringe a central (o host é soberano):
/// `"disabled"` (excluído) ou `"notify"` (nunca automático).
pub const UPDATE_LABEL: &str = "com.netmonitor.update";

/// `DockerCall::UpdateContainer`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContainerUpdateRequest {
    pub id: String,
    /// Login só deste pull, que vai à Engine em `X-Registry-Auth` (nunca em
    /// disco).
    #[serde(default)]
    pub registry: Option<RegistryAuth>,
    /// `sha256:<64 hex>` de uma imagem LOCAL: reetiqueta para a tag do
    /// container e recria sem pull.
    #[serde(default)]
    pub revert_to: Option<String>,
}

impl ContainerUpdateRequest {
    #[must_use]
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            registry: None,
            revert_to: None,
        }
    }

    /// Vale dos dois lados: a central não manda o que o agente recusaria.
    ///
    /// # Errors
    ///
    /// `Validation` com o primeiro problema encontrado.
    pub fn validate(&self) -> Result<(), DockerError> {
        let id = self.id.trim();
        if id.is_empty() || id.len() > 255 || self.id.chars().any(char::is_control) {
            return Err(invalid("Container inválido"));
        }
        if let Some(auth) = &self.registry {
            validate_registry_auth(auth)?;
        }
        if let Some(revert_to) = &self.revert_to {
            validate_image_id(revert_to)?;
        }
        Ok(())
    }
}

/// Resposta de `DockerCall::UpdateContainer`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContainerUpdateOutcome {
    pub name: String,
    /// A tag do container (`Config.Image`).
    pub image: String,
    /// `false` quando já estava na versão mais recente (ou na imagem pedida).
    pub changed: bool,
    pub previous_image_id: String,
    pub image_id: String,
    /// `RepoDigests` da imagem nova.
    #[serde(default)]
    pub repo_digests: Vec<String>,
    pub message: String,
}

/// Confere os campos de uma credencial de registry (`RegistryAuth`).
///
/// # Errors
///
/// `Validation` para registry, usuário ou segredo inválidos.
pub fn validate_registry_auth(auth: &RegistryAuth) -> Result<(), DockerError> {
    validate_registry(&auth.registry)?;
    if auth.username.trim().is_empty() || auth.username.chars().any(char::is_control) {
        return Err(invalid("Informe um usuário válido para o registry"));
    }
    validate_env_secret("Senha do registry", &auth.secret)
}

/// Id completo de imagem local: `sha256:<64 hex minúsculos>`.
///
/// # Errors
///
/// `Validation` fora do formato.
pub fn validate_image_id(id: &str) -> Result<(), DockerError> {
    let valid = id.strip_prefix("sha256:").is_some_and(|hex| {
        hex.len() == 64
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    });
    if valid {
        Ok(())
    } else {
        Err(invalid(format!(
            "Id de imagem para reversão inválido: '{id}' (esperado sha256:<64 hex>)"
        )))
    }
}

/// O host de registry de uma referência de imagem (`nginx:alpine` → `docker.io`,
/// `ghcr.io/acme/api:1` → `ghcr.io`, `registry.local:5000/app` →
/// `registry.local:5000`).
#[must_use]
pub fn image_registry(image: &str) -> Option<&str> {
    let image = image.trim();
    if image.is_empty() {
        return None;
    }
    let without_digest = image.split_once('@').map_or(image, |(head, _)| head);
    match without_digest.split_once('/') {
        Some((first, _))
            if first.contains('.')
                || first.contains(':')
                || first.eq_ignore_ascii_case("localhost") =>
        {
            Some(first)
        }
        _ => Some("docker.io"),
    }
}

/// Normaliza o host de um registry para comparação (minúsculas, sem esquema ou
/// caminho, unificando os apelidos do Docker Hub em `docker.io`).
#[must_use]
pub fn normalize_registry(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let without_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(trimmed);
    let host = without_scheme
        .split('/')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    if host.is_empty() {
        return None;
    }
    let canonical = match host.as_str() {
        "docker.io" | "index.docker.io" | "registry-1.docker.io" | "registry.hub.docker.com" => {
            "docker.io"
        }
        other => other,
    };
    Some(canonical.to_string())
}

/// `registry` da credencial == host do registry da imagem
/// (`docker.io` ≡ `index.docker.io` ≡ `registry-1.docker.io`).
#[must_use]
pub fn registry_matches(image: &str, registry: &str) -> bool {
    let Some(image_host) = image_registry(image).and_then(normalize_registry) else {
        return false;
    };
    let Some(cred_host) = normalize_registry(registry) else {
        return false;
    };
    image_host == cred_host
}

fn invalid(message: impl Into<String>) -> DockerError {
    DockerError::Validation(message.into())
}

#[cfg(test)]
mod tests {
    use super::super::stacks::Secret;
    use super::*;

    fn auth(registry: &str) -> RegistryAuth {
        RegistryAuth {
            registry: registry.into(),
            username: "bot".into(),
            secret: Secret::new("ghp_segredo_super_confidencial"),
        }
    }

    #[test]
    fn pedido_faz_ida_e_volta_e_debug_esconde_segredo() {
        let digest = format!("sha256:{}", "a".repeat(64));
        let request = ContainerUpdateRequest {
            id: "web".into(),
            registry: Some(auth("ghcr.io")),
            revert_to: Some(digest.clone()),
        };
        request.validate().unwrap();
        let value = serde_json::to_value(&request).unwrap();
        assert_eq!(value["id"], "web");
        assert_eq!(value["revertTo"], digest);
        assert_eq!(value["registry"]["registry"], "ghcr.io");
        let again: ContainerUpdateRequest = serde_json::from_value(value).unwrap();
        assert_eq!(again, request);
        let debug = format!("{request:?}");
        assert!(!debug.contains("ghp_segredo_super_confidencial"), "{debug}");
        assert!(debug.contains("<oculto>"));
    }

    #[test]
    fn validacao_recusa_id_vazio_credencial_ruim_e_revert_fora_do_padrao() {
        assert!(ContainerUpdateRequest::new("  ").validate().is_err());
        assert!(ContainerUpdateRequest::new("web\n").validate().is_err());

        for bad in [
            "",
            "abc",
            "sha256:abc",
            &format!("sha256:{}", "A".repeat(64)),
            &format!("sha256:{}", "g".repeat(64)),
            &format!("sha256:{}", "0".repeat(63)),
            &format!("sha256:{}", "0".repeat(65)),
        ] {
            let req = ContainerUpdateRequest {
                id: "web".into(),
                registry: None,
                revert_to: Some(bad.into()),
            };
            assert!(req.validate().is_err(), "aceitou revertTo '{bad}'");
        }

        let bad_user = ContainerUpdateRequest {
            id: "web".into(),
            registry: Some(RegistryAuth {
                registry: "ghcr.io".into(),
                username: " ".into(),
                secret: Secret::new("ok"),
            }),
            revert_to: None,
        };
        assert!(bad_user.validate().is_err());
    }

    #[test]
    fn registry_casa_com_apelidos_do_hub_e_respeita_porta() {
        for (image, registry) in [
            ("nginx", "docker.io"),
            ("nginx:alpine", "index.docker.io"),
            ("library/nginx:alpine", "registry-1.docker.io"),
            ("acme/api:1.0", "https://index.docker.io/v1/"),
            ("docker.io/acme/api:1.0", "registry.hub.docker.com"),
            ("ghcr.io/acme/api:latest", "ghcr.io"),
            ("ghcr.io/acme/api:latest", "GHCR.IO"),
            ("ghcr.io/acme/api@sha256:abc", "ghcr.io"),
            ("registry.local:5000/acme/api:v1", "registry.local:5000"),
            ("localhost/app:dev", "localhost"),
            ("localhost:5000/app:dev", "localhost:5000"),
        ] {
            assert!(
                registry_matches(image, registry),
                "devia casar {image} com {registry}"
            );
        }

        for (image, registry) in [
            ("nginx:alpine", "ghcr.io"),
            ("ghcr.io/acme/api:latest", "docker.io"),
            ("registry.local:5000/acme/api:v1", "registry.local:5001"),
            ("registry.local:5000/acme/api:v1", "registry.local"),
            ("nginx:alpine", ""),
            ("", "docker.io"),
        ] {
            assert!(
                !registry_matches(image, registry),
                "não devia casar {image} com {registry}"
            );
        }
    }
}
