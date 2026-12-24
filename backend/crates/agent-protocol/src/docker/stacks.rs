//! Deploy contínuo de stacks compose (ADR 021): o que a central pede ao
//! agente e o que ele devolve.
//!
//! Um deploy é **uma** operação fechada (`DockerCall::StackDeploy`), nunca um
//! shell: o agente sincroniza o repositório no commit pedido, grava o `.env`,
//! baixa as imagens já publicadas e sobe o compose esperando os healthchecks.
//! Tudo acontece dentro de `AGENT_STACKS_DIR` — o único diretório do host que
//! o agente escreve —, e a validação abaixo roda **dos dois lados** do fio:
//! a central recusa antes de enviar, o agente recusa antes de executar.
//!
//! Segredos (token do Git, senha do registry, o `.env`) viajam como
//! [`Secret`], cujo `Debug` não mostra o valor: o comando aparece em log de
//! erro e em `tracing`.

use std::fmt;

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use super::DockerError;

/// Texto sensível no fio. Serializa como string comum; só o `Debug` esconde.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Secret(String);

impl Secret {
    #[must_use]
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<oculto>")
    }
}

/// De onde vêm os arquivos de orquestração: o repositório, no commit exato
/// da imagem — o compose e os arquivos montados andam junto com o código.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitSource {
    /// `https://github.com/dono/repo.git`. Só HTTPS: o token vai num
    /// cabeçalho, nunca na URL.
    pub repository_url: String,
    /// SHA completo (ou abreviado, 7+) do commit.
    pub commit: String,
    /// Token de leitura para repositório privado.
    pub token: Option<Secret>,
}

/// Um arquivo entregue pela central (ADR 026): o compose e o que ele monta,
/// gravados na stack em vez de virem de um repositório.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StackFile {
    /// Relativo ao diretório da stack.
    pub path: String,
    /// O conteúdo. O compose de uma migração leva o ambiente dos serviços:
    /// viaja como segredo.
    pub content: Secret,
}

/// Teto de cada arquivo entregue pela central.
pub const MAX_INLINE_FILE_BYTES: usize = 1024 * 1024;

/// De onde vêm os arquivos de orquestração da stack.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StackSource {
    /// O repositório, no commit exato da imagem (deploy contínuo, ADR 021).
    Git(GitSource),
    /// Os arquivos vêm no próprio pedido (migração entre servidores, ADR
    /// 026): não há repositório, nem tag de imagem a trocar.
    Inline { files: Vec<StackFile> },
}

impl From<GitSource> for StackSource {
    fn from(source: GitSource) -> Self {
        Self::Git(source)
    }
}

impl StackSource {
    /// Arquivos entregues pela central — vazio para o Git.
    #[must_use]
    pub fn inline_files(&self) -> &[StackFile] {
        match self {
            Self::Git(_) => &[],
            Self::Inline { files } => files,
        }
    }

    fn validate(&self) -> Result<(), DockerError> {
        match self {
            Self::Git(source) => {
                validate_repository_url(&source.repository_url)?;
                validate_commit(&source.commit)?;
                if let Some(token) = &source.token {
                    validate_env_secret("Token do repositório", token)?;
                }
            }
            Self::Inline { files } => {
                if files.is_empty() || files.len() > MAX_COMPOSE_FILES {
                    return Err(invalid(format!(
                        "Informe de 1 a {MAX_COMPOSE_FILES} arquivos para a stack"
                    )));
                }
                for file in files {
                    validate_relative_path_for(&file.path, "Arquivo da stack")?;
                    if file.path == ".env" {
                        return Err(invalid(
                            "O .env vai no campo próprio do pedido, não entre os arquivos",
                        ));
                    }
                    let content = file.content.expose();
                    if content.len() > MAX_INLINE_FILE_BYTES || content.contains('\0') {
                        return Err(invalid(format!(
                            "Arquivo da stack inválido: \"{}\" (sem byte nulo, até 1 MiB)",
                            file.path
                        )));
                    }
                }
            }
        }
        Ok(())
    }
}

/// Login de uso único no registry, só para o `pull` deste deploy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegistryAuth {
    /// `ghcr.io`.
    pub registry: String,
    pub username: String,
    pub secret: Secret,
}

/// O pedido de deploy de uma stack.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StackDeployRequest {
    /// Nome do projeto compose; também o diretório em `AGENT_STACKS_DIR`.
    pub project: String,
    pub source: StackSource,
    /// Arquivos compose, relativos à raiz do repositório.
    pub compose_files: Vec<String>,
    /// Conteúdo do `.env`. `None` mantém o que estiver no diretório.
    pub env_file: Option<Secret>,
    /// Variável que o compose usa na tag das imagens (`IMAGE_TAG`). Vazia
    /// numa stack `Inline`, que não troca tag nenhuma.
    pub image_tag_variable: String,
    /// A tag publicada pelo CI — o SHA do commit, imutável. Vazia numa stack
    /// `Inline`.
    pub image_tag: String,
    pub registry: Option<RegistryAuth>,
    /// Teto do `up --wait`: quanto esperar os healthchecks.
    pub wait_timeout_secs: u32,
    /// Quantas tags antigas de cada imagem manter em disco para o rollback.
    pub keep_images: u32,
    /// Baixar as imagens antes de subir. Falso quando a central já as
    /// entregou pelo canal (`Command::ImageImport`): o `up` não tenta o
    /// registry (`--pull never`).
    #[serde(default = "pull_by_default")]
    pub pull: bool,
}

const fn pull_by_default() -> bool {
    true
}

/// Teto do `--wait`: além disso, o deploy segura a fila sem motivo.
pub const MAX_WAIT_TIMEOUT_SECS: u32 = 1800;
/// Mais que isso só enche o disco.
pub const MAX_KEEP_IMAGES: u32 = 20;
/// Máximo de arquivos compose em um deploy.
pub const MAX_COMPOSE_FILES: usize = 16;

impl StackDeployRequest {
    /// Confere cada campo antes de qualquer efeito.
    ///
    /// # Errors
    ///
    /// `Validation` com o motivo, em português, para a tela.
    pub fn validate(&self) -> Result<(), DockerError> {
        validate_project(&self.project)?;
        self.source.validate()?;
        if self.compose_files.is_empty() {
            return Err(invalid("Informe ao menos um arquivo compose"));
        }
        if self.compose_files.len() > MAX_COMPOSE_FILES {
            return Err(invalid(format!(
                "Informe no máximo {MAX_COMPOSE_FILES} arquivos compose"
            )));
        }
        for file in &self.compose_files {
            validate_relative_path_for(file, "Arquivo compose")?;
            if file == "." {
                return Err(invalid(
                    "Arquivo compose inválido: \".\" (informe um arquivo, não diretório)",
                ));
            }
        }
        if let Some(env_file) = &self.env_file {
            if env_file.expose().contains('\0') {
                return Err(invalid("Conteúdo do .env não pode conter byte nulo"));
            }
        }
        let inline = self.source.inline_files();
        if inline.is_empty() || !self.image_tag_variable.is_empty() || !self.image_tag.is_empty() {
            validate_variable(&self.image_tag_variable)?;
            validate_image_tag(&self.image_tag)?;
        }
        if !inline.is_empty()
            && !self
                .compose_files
                .iter()
                .all(|file| inline.iter().any(|candidate| &candidate.path == file))
        {
            return Err(invalid(
                "Os arquivos compose de uma stack entregue precisam estar entre os arquivos dela",
            ));
        }
        if let Some(registry) = &self.registry {
            validate_registry(&registry.registry)?;
            if registry.username.trim().is_empty()
                || registry.username.chars().any(char::is_control)
            {
                return Err(invalid("Informe um usuário válido para o registry"));
            }
            validate_env_secret("Senha do registry", &registry.secret)?;
        }
        if self.wait_timeout_secs == 0 || self.wait_timeout_secs > MAX_WAIT_TIMEOUT_SECS {
            return Err(invalid(format!(
                "O tempo de espera dos healthchecks vai de 1 a {MAX_WAIT_TIMEOUT_SECS} segundos"
            )));
        }
        if self.keep_images > MAX_KEEP_IMAGES {
            return Err(invalid(format!(
                "Mantenha no máximo {MAX_KEEP_IMAGES} versões antigas de cada imagem"
            )));
        }
        Ok(())
    }
}

/// Etapa em curso, para a barra de progresso da tela.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum StackStage {
    /// Repositório no commit pedido.
    Sync,
    /// `.env` gravado.
    Env,
    /// Imagens baixadas.
    Pull,
    /// Containers recriados, esperando os healthchecks.
    Start,
    /// Tags antigas removidas.
    Prune,
}

/// O que o agente manda em cada `Chunk` de um deploy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StackChunk {
    Stage { stage: StackStage },
    Line { text: String },
}

/// Um serviço da stack depois do deploy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct StackServiceState {
    pub name: String,
    pub image: String,
    /// `running`, `exited`…
    pub state: String,
    /// `healthy`, `unhealthy`, `starting`; `None` sem healthcheck.
    pub health: Option<String>,
}

/// Resposta de um deploy bem-sucedido.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StackDeployOutcome {
    /// O commit que ficou no diretório (SHA completo).
    pub commit: String,
    pub services: Vec<StackServiceState>,
    pub removed_images: u32,
}

/// O que sobrou de um `DockerCall::StackDiscard`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StackDiscardOutcome {
    /// O que havia na pasta e a migração não gravou. Vazio: a pasta não existe
    /// mais.
    pub remaining: Vec<String>,
}

/// O que o agente sabe dizer antes do primeiro deploy (a checagem de
/// prontidão da tela). Nada aqui muda o host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct StackReadiness {
    /// A raiz das stacks, quando montada e gravável.
    pub stacks_dir: Option<String>,
    /// Por que a raiz não serve (não montada, sem escrita).
    pub stacks_dir_issue: Option<String>,
    /// Versão do `git` no agente.
    pub git_version: Option<String>,
    /// Versão do plugin compose.
    pub compose_version: Option<String>,
    /// Espaço livre na raiz das stacks.
    #[ts(type = "number | null")]
    pub free_bytes: Option<u64>,
    /// O diretório da stack já existe (deploys anteriores).
    pub project_dir_exists: bool,
    /// O projeto já roda neste host — de onde (label `working_dir`).
    pub running_working_dir: Option<String>,
    /// Serviços em execução sem healthcheck: o `--wait` só confere que
    /// estão de pé.
    pub services_without_healthcheck: Vec<String>,
    /// Projeto da instalação NetMonitor: o agente recusa o deploy.
    pub protected: bool,
}

fn invalid(message: impl Into<String>) -> DockerError {
    DockerError::Validation(message.into())
}

/// Nome de projeto compose: minúsculas, dígitos, `-` e `_`, começando por
/// letra ou dígito. É também nome de diretório — por isso sem `.` nem `/`.
///
/// # Errors
///
/// `Validation` fora do formato.
pub fn validate_project(name: &str) -> Result<(), DockerError> {
    let valid = !name.is_empty()
        && name.len() <= 63
        && name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_');
    if valid {
        Ok(())
    } else {
        Err(invalid(
            "Nome do projeto: só letras minúsculas, números, '-' e '_' (até 63)",
        ))
    }
}

/// # Errors
///
/// `Validation` para URL que não é HTTPS ou que carrega credencial.
pub fn validate_repository_url(url: &str) -> Result<(), DockerError> {
    let Some(rest) = url.strip_prefix("https://") else {
        return Err(invalid("O repositório precisa de uma URL https://"));
    };
    let host = rest.split('/').next().unwrap_or_default();
    if host.is_empty() || host.contains('@') || rest.split('/').count() < 3 {
        return Err(invalid(
            "URL do repositório inválida (use https://host/dono/repo.git, sem usuário na URL)",
        ));
    }
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(invalid("URL do repositório com espaço"));
    }
    Ok(())
}

/// # Errors
///
/// `Validation` para o que não é SHA hexadecimal de 7 a 64 dígitos.
pub fn validate_commit(commit: &str) -> Result<(), DockerError> {
    if (7..=64).contains(&commit.len()) && commit.chars().all(|c| c.is_ascii_hexdigit()) {
        Ok(())
    } else {
        Err(invalid(
            "Commit inválido: informe o SHA (7 a 64 dígitos hexadecimais)",
        ))
    }
}

/// Valida segredo passado via variável de ambiente de processo filho (sem byte nulo).
///
/// # Errors
///
/// `Validation` quando contém `\0` ou excede 64 KB.
pub fn validate_env_secret(label: &str, secret: &Secret) -> Result<(), DockerError> {
    let raw = secret.expose();
    if raw.len() > 64 * 1024 || raw.contains('\0') {
        return Err(invalid(format!(
            "{label} inválido (sem byte nulo, até 64 KB)"
        )));
    }
    Ok(())
}

/// Caminho relativo dentro do repositório, sem subir de nível.
///
/// # Errors
///
/// `Validation` para absoluto, `..`, vazio ou caractere de controle.
pub fn validate_relative_path(path: &str) -> Result<(), DockerError> {
    validate_relative_path_for(path, "Arquivo compose")
}

/// Mesmo que [`validate_relative_path`], personalizando o rótulo do campo na mensagem.
///
/// # Errors
///
/// `Validation` para absoluto, `..`, vazio ou caractere de controle.
pub fn validate_relative_path_for(path: &str, label: &str) -> Result<(), DockerError> {
    let valid = !path.is_empty()
        && path.len() <= 255
        && !path.starts_with('/')
        && !path.starts_with('\\')
        && !path.contains(':')
        && !path.starts_with('-')
        && path
            .split(['/', '\\'])
            .all(|part| !part.is_empty() && part != "..")
        && !path.chars().any(char::is_control);
    if valid {
        Ok(())
    } else {
        Err(invalid(format!(
            "{label} inválido: \"{path}\" (use um caminho relativo ao repositório)"
        )))
    }
}

/// Nome de variável de ambiente: `IMAGE_TAG`.
///
/// # Errors
///
/// `Validation` fora de `[A-Z_][A-Z0-9_]*`.
pub fn validate_variable(name: &str) -> Result<(), DockerError> {
    let valid = !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_uppercase() || c == '_')
        && name
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
    if valid {
        Ok(())
    } else {
        Err(invalid(
            "Variável da tag: letras maiúsculas, números e '_' (ex.: IMAGE_TAG)",
        ))
    }
}

/// Tag de imagem Docker: `[A-Za-z0-9_][A-Za-z0-9_.-]{0,127}`.
///
/// # Errors
///
/// `Validation` fora do formato.
pub fn validate_image_tag(tag: &str) -> Result<(), DockerError> {
    let valid = !tag.is_empty()
        && tag.len() <= 128
        && tag
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
        && tag
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'));
    if valid {
        Ok(())
    } else {
        Err(invalid("Tag de imagem inválida"))
    }
}

/// Host do registry, com porta opcional: `ghcr.io`, `registry.local:5000`.
///
/// # Errors
///
/// `Validation` para o que não é um host.
pub fn validate_registry(registry: &str) -> Result<(), DockerError> {
    let valid = !registry.is_empty()
        && registry.len() <= 255
        && registry
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':'))
        && !registry.starts_with(['.', '-', ':']);
    if valid {
        Ok(())
    } else {
        Err(invalid(
            "Registry inválido: informe só o host (ex.: ghcr.io)",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> StackDeployRequest {
        StackDeployRequest {
            project: "sgc".into(),
            source: GitSource {
                repository_url: "https://github.com/master/sgcv4.git".into(),
                commit: "a1b2c3d4e5f6".into(),
                token: Some(Secret::new("ghp_segredo")),
            }
            .into(),
            compose_files: vec!["docker-compose.yml".into()],
            env_file: Some(Secret::new("APP_KEY=x")),
            image_tag_variable: "IMAGE_TAG".into(),
            image_tag: "a1b2c3d4e5f6".into(),
            registry: Some(RegistryAuth {
                registry: "ghcr.io".into(),
                username: "bot".into(),
                secret: Secret::new("ghp_registry"),
            }),
            wait_timeout_secs: 180,
            keep_images: 3,
            pull: true,
        }
    }

    #[test]
    fn pedido_completo_e_valido() {
        assert!(request().validate().is_ok());
    }

    #[test]
    fn debug_nao_mostra_segredo() {
        let shown = format!("{:?}", request());
        assert!(!shown.contains("ghp_segredo"));
        assert!(!shown.contains("ghp_registry"));
        assert!(!shown.contains("APP_KEY"));
        assert!(shown.contains("<oculto>"));
    }

    #[test]
    fn segredo_viaja_como_string() {
        let json = serde_json::to_value(Secret::new("abc")).expect("json");
        assert_eq!(json, serde_json::json!("abc"));
    }

    #[test]
    fn projeto_nao_vira_caminho() {
        for bad in ["", "../etc", "SGC", "sgc/x", ".sgc", "-sgc", "a b"] {
            assert!(validate_project(bad).is_err(), "{bad}");
        }
        assert!(validate_project("sgc-prod_2").is_ok());
    }

    #[test]
    fn repositorio_so_https_sem_credencial() {
        assert!(validate_repository_url("https://github.com/a/b.git").is_ok());
        for bad in [
            "http://github.com/a/b.git",
            "git@github.com:a/b.git",
            "https://user:token@github.com/a/b.git",
            "https://github.com",
            "https://github.com/a b/c",
        ] {
            assert!(validate_repository_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn commit_e_hexadecimal() {
        assert!(validate_commit("a1b2c3d").is_ok());
        assert!(validate_commit("a1b2c3").is_err());
        assert!(validate_commit("main").is_err());
        assert!(validate_commit("--upload-pack=x").is_err());
    }

    #[test]
    fn arquivo_compose_fica_no_repositorio() {
        assert!(validate_relative_path("deploy/docker-compose.yml").is_ok());
        for bad in [
            "/etc/passwd",
            "../x.yml",
            "a/../../x.yml",
            "C:\\x.yml",
            "-f",
            "",
        ] {
            assert!(validate_relative_path(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn variavel_e_tag_tem_formato_fechado() {
        assert!(validate_variable("IMAGE_TAG").is_ok());
        assert!(validate_variable("image_tag").is_err());
        assert!(validate_variable("1TAG").is_err());
        assert!(validate_image_tag("a1b2c3d").is_ok());
        assert!(validate_image_tag("v4.2.0").is_ok());
        assert!(validate_image_tag("-x").is_err());
        assert!(validate_image_tag("a;b").is_err());
    }

    #[test]
    fn limites_de_espera_e_retencao() {
        let mut bad = request();
        bad.wait_timeout_secs = 0;
        assert!(bad.validate().is_err());
        let mut bad = request();
        bad.keep_images = MAX_KEEP_IMAGES + 1;
        assert!(bad.validate().is_err());
        let mut bad = request();
        bad.compose_files.clear();
        assert!(bad.validate().is_err());
    }

    fn inline() -> StackDeployRequest {
        StackDeployRequest {
            project: "sgc-novo".into(),
            source: StackSource::Inline {
                files: vec![StackFile {
                    path: "compose.yml".into(),
                    content: Secret::new("services: {}"),
                }],
            },
            compose_files: vec!["compose.yml".into()],
            env_file: Some(Secret::new("DB_PASSWORD=x")),
            image_tag_variable: String::new(),
            image_tag: String::new(),
            registry: None,
            wait_timeout_secs: 180,
            keep_images: 0,
            pull: false,
        }
    }

    #[test]
    fn stack_entregue_nao_precisa_de_repositorio_nem_tag() {
        assert!(inline().validate().is_ok());
        let json = serde_json::to_value(&inline().source).expect("json");
        assert_eq!(json["kind"], "inline");
        let git = serde_json::to_value(&request().source).expect("json");
        assert_eq!(git["kind"], "git");
        assert_eq!(git["commit"], "a1b2c3d4e5f6");
    }

    #[test]
    fn stack_entregue_confere_os_arquivos() {
        let mut bad = inline();
        bad.compose_files = vec!["outro.yml".into()];
        assert!(bad.validate().is_err(), "compose fora dos arquivos");
        for path in ["../x.yml", "/etc/x", ".env"] {
            let mut bad = inline();
            if let StackSource::Inline { files } = &mut bad.source {
                files[0].path = path.into();
            }
            bad.compose_files = vec![path.into()];
            assert!(bad.validate().is_err(), "{path}");
        }
        let mut bad = inline();
        if let StackSource::Inline { files } = &mut bad.source {
            files.clear();
        }
        assert!(bad.validate().is_err(), "sem arquivo");
        let shown = format!("{:?}", inline());
        assert!(!shown.contains("services: {}"), "{shown}");
    }

    #[test]
    fn registry_e_so_host() {
        assert!(validate_registry("ghcr.io").is_ok());
        assert!(validate_registry("registry.local:5000").is_ok());
        assert!(validate_registry("https://ghcr.io").is_err());
        assert!(validate_registry("ghcr.io/x").is_err());
    }

    #[test]
    fn chunk_tem_formato_estavel() {
        let stage = serde_json::to_value(StackChunk::Stage {
            stage: StackStage::Pull,
        })
        .expect("json");
        assert_eq!(stage, serde_json::json!({"kind": "stage", "stage": "pull"}));
        let line = serde_json::to_value(StackChunk::Line { text: "ok".into() }).expect("json");
        assert_eq!(line, serde_json::json!({"kind": "line", "text": "ok"}));
    }
}
