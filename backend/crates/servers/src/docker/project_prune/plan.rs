//! As regras da limpeza, puras (ADR 032): o que é do projeto, o que impede, o
//! que fica e o que sai.
//!
//! Nada aqui sabe de projeto pelo nome: a pasta, os arquivos compose e os de
//! ambiente vêm das labels que o Compose grava nos containers; as montagens,
//! do `Mounts` da Engine; as referências e o `build:`, do próprio compose.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde_json::Value;
use serde_yaml_ng::Value as Yaml;
use sha2::{Digest, Sha256};

use agent_protocol::docker::projects::{KeepReason, ProjectPrunePlan, PruneEntry, PruneEntryKind};

use crate::{
    docker::protection::is_protected,
    image_updates::{
        classify::{is_compose_build_name, COMPOSE_SERVICE_LABEL},
        reference::{is_image_id, ImageRef},
    },
};

pub const PROJECT_LABEL: &str = "com.docker.compose.project";
pub const WORKING_DIR_LABEL: &str = "com.docker.compose.project.working_dir";
pub const CONFIG_FILES_LABEL: &str = "com.docker.compose.project.config_files";
pub const ENV_FILE_LABEL: &str = "com.docker.compose.project.environment_file";

/// Teto de entradas removidas numa limpeza (argumentos do auxiliar).
pub const MAX_REMOVED: usize = 5_000;

/// Pastas do sistema que nunca são pasta de projeto, nem nada dentro delas.
const SYSTEM_ROOTS: [&str; 13] = [
    "/bin",
    "/boot",
    "/dev",
    "/etc",
    "/lib",
    "/lib32",
    "/lib64",
    "/proc",
    "/run",
    "/sbin",
    "/sys",
    "/usr",
    "/var/lib/docker",
];
/// Pastas que não são de projeto nelas mesmas, nem no primeiro nível abaixo
/// (`/home/maria` é a casa de alguém, não um projeto).
const HOME_ROOTS: [&str; 1] = ["/home"];

/// Um container do projeto, como a limpeza o vê.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerFacts {
    pub name: String,
    pub image: String,
    pub labels: HashMap<String, String>,
    /// A origem (no host) de cada bind mount.
    pub bind_sources: Vec<String>,
    /// O container que executa o próprio agente.
    pub is_self: bool,
}

impl ContainerFacts {
    /// Lê um item do `GET /containers/json`.
    #[must_use]
    pub fn from_summary(raw: &Value, is_self: impl Fn(&str) -> bool) -> Self {
        let labels = raw
            .get("Labels")
            .and_then(Value::as_object)
            .map(|labels| {
                labels
                    .iter()
                    .filter_map(|(key, value)| Some((key.clone(), value.as_str()?.to_string())))
                    .collect()
            })
            .unwrap_or_default();
        let bind_sources = raw
            .get("Mounts")
            .and_then(Value::as_array)
            .map(|mounts| {
                mounts
                    .iter()
                    .filter(|mount| mount.get("Type").and_then(Value::as_str) == Some("bind"))
                    .filter_map(|mount| mount.get("Source")?.as_str().map(ToString::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let name = raw
            .get("Names")
            .and_then(Value::as_array)
            .and_then(|names| names.first())
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim_start_matches('/')
            .to_string();
        let id = raw.get("Id").and_then(Value::as_str).unwrap_or_default();
        Self {
            name,
            image: raw
                .get("Image")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            labels,
            bind_sources,
            is_self: is_self(id),
        }
    }

    fn project(&self) -> Option<&str> {
        self.labels.get(PROJECT_LABEL).map(String::as_str)
    }

    /// A imagem só existe neste servidor e o código é o que a recompila.
    fn built_here(&self, project: &str) -> bool {
        if is_image_id(&self.image) {
            return true;
        }
        let Some(service) = self.labels.get(COMPOSE_SERVICE_LABEL) else {
            return false;
        };
        ImageRef::parse(&self.image)
            .is_some_and(|parsed| is_compose_build_name(&parsed, project, service))
    }
}

/// Os containers do projeto entre todos os do host.
#[must_use]
pub fn project_containers(all: Vec<ContainerFacts>, project: &str) -> Vec<ContainerFacts> {
    all.into_iter()
        .filter(|container| container.project() == Some(project))
        .collect()
}

/// Um caminho do host normalizado: absoluto, sem `.`, `..` nem barra dupla.
#[must_use]
pub fn normalize_absolute(path: &str) -> Option<String> {
    if !path.starts_with('/') || path.chars().any(char::is_control) {
        return None;
    }
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => return None,
            other => parts.push(other),
        }
    }
    Some(format!("/{}", parts.join("/")))
}

/// Um caminho relativo normalizado (`./a//b` → `a/b`); `None` para o que sobe
/// de nível, é absoluto ou depende de variável.
#[must_use]
pub fn normalize_relative(path: &str) -> Option<String> {
    if path.starts_with('/')
        || path.starts_with('~')
        || path.contains('$')
        || path.chars().any(char::is_control)
    {
        return None;
    }
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => return None,
            other => parts.push(other),
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// `path` relativo a `dir`, quando está dentro dela.
#[must_use]
pub fn relative_to(dir: &str, path: &str) -> Option<String> {
    let dir = normalize_absolute(dir)?;
    let path = normalize_absolute(path)?;
    if dir == "/" {
        return normalize_relative(&path);
    }
    path.strip_prefix(&dir)?
        .strip_prefix('/')
        .and_then(normalize_relative)
}

/// Motivo para não limpar a pasta, ou `None` quando ela serve.
#[must_use]
pub fn unsafe_working_dir(dir: &str, stacks_root: Option<&str>) -> Option<String> {
    let Some(normalized) = normalize_absolute(dir) else {
        return Some(format!(
            "A pasta do projeto ({dir}) não é um caminho absoluto válido"
        ));
    };
    let inside = |root: &str| normalized == root || normalized.starts_with(&format!("{root}/"));
    let depth = normalized
        .split('/')
        .filter(|part| !part.is_empty())
        .count();
    if depth < 2 {
        return Some(format!(
            "A pasta do projeto ({normalized}) fica na raiz do sistema: a limpeza não mexe nela"
        ));
    }
    if SYSTEM_ROOTS.iter().any(|root| inside(root)) {
        return Some(format!(
            "A pasta do projeto ({normalized}) é do sistema ou da Engine: a limpeza não mexe nela"
        ));
    }
    if HOME_ROOTS
        .iter()
        .any(|root| inside(root) && depth <= root.split('/').filter(|p| !p.is_empty()).count() + 1)
    {
        return Some(format!(
            "A pasta do projeto ({normalized}) é uma pasta pessoal: mova o projeto \
             para uma pasta só dele antes de limpar"
        ));
    }
    if let Some(root) = stacks_root.and_then(normalize_absolute) {
        if inside(&root) {
            return Some(
                "O projeto é do deploy contínuo do NetMonitor: a pasta dele já só tem o que ele \
                 usa"
                .into(),
            );
        }
    }
    None
}

/// O que se sabe do projeto antes de olhar a pasta.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectFacts {
    pub project: String,
    pub working_dir: String,
    /// Arquivos compose, relativos à pasta, na ordem do Compose.
    pub config_files: Vec<String>,
    /// O que fica, com o motivo — sem as referências do compose, que só se
    /// conhecem depois de lê-lo.
    pub keep: BTreeMap<String, KeepReason>,
    pub blockers: Vec<String>,
}

/// Reúne os fatos dos containers do projeto. `Err` quando não há pasta
/// alguma para olhar (o motivo vai para a tela).
///
/// # Errors
///
/// O motivo, em português.
pub fn project_facts(
    project: &str,
    containers: &[ContainerFacts],
    stacks_root: Option<&str>,
) -> Result<ProjectFacts, String> {
    let dirs: BTreeSet<&str> = containers
        .iter()
        .filter_map(|container| container.labels.get(WORKING_DIR_LABEL).map(String::as_str))
        .collect();
    let working_dir = match dirs.len() {
        0 => {
            return Err(format!(
                "Os containers de {project} não informam a pasta do projeto: ele não foi criado \
                 pelo docker compose"
            ))
        }
        1 => dirs.into_iter().next().unwrap_or_default().to_string(),
        _ => {
            return Err(format!(
                "Os containers de {project} foram criados de pastas diferentes: limpe pelo \
                 servidor"
            ))
        }
    };
    let mut facts = ProjectFacts {
        project: project.to_string(),
        working_dir: working_dir.clone(),
        ..ProjectFacts::default()
    };
    if let Some(reason) = unsafe_working_dir(&working_dir, stacks_root) {
        facts.blockers.push(reason);
    }
    let mut config_files = Vec::new();
    for container in containers {
        if container.is_self {
            facts
                .blockers
                .push("O projeto inclui o container do próprio agente".into());
        }
        if is_protected(&container.labels) {
            facts.blockers.push(format!(
                "{} é protegido da instalação NetMonitor (com.netmonitor.protected)",
                container.name
            ));
        }
        if container.built_here(project) {
            facts.blockers.push(format!(
                "{} roda uma imagem compilada neste servidor ({}): sem o código, o projeto não \
                 sobe de novo. Publique a imagem num registry e tire o build: do compose antes",
                container.name, container.image
            ));
        }
        for file in split_list(container.labels.get(CONFIG_FILES_LABEL)) {
            if !config_files.contains(&file) {
                config_files.push(file);
            }
        }
        for file in split_list(container.labels.get(ENV_FILE_LABEL)) {
            if let Some(relative) = relative_to(&working_dir, &file) {
                facts.keep.insert(relative, KeepReason::EnvFile);
            }
        }
        for source in &container.bind_sources {
            if let Some(relative) = relative_to(&working_dir, source) {
                facts.keep.entry(relative).or_insert(KeepReason::BindMount);
            }
        }
    }
    facts
        .keep
        .entry(".env".into())
        .or_insert(KeepReason::EnvFile);
    if config_files.is_empty() {
        facts.blockers.push(
            "Os containers não informam os arquivos compose: sem eles não dá para saber o que \
             o projeto usa"
                .into(),
        );
    }
    for file in config_files {
        match relative_to(&working_dir, &file) {
            Some(relative) => {
                facts.keep.insert(relative.clone(), KeepReason::ComposeFile);
                facts.config_files.push(relative);
            }
            None => facts.blockers.push(format!(
                "O arquivo compose {file} fica fora da pasta do projeto: a limpeza não consegue \
                 conferi-lo"
            )),
        }
    }
    facts.blockers.dedup();
    Ok(facts)
}

fn split_list(raw: Option<&String>) -> Vec<String> {
    raw.map(|raw| {
        raw.split(',')
            .map(str::trim)
            .filter(|item| !item.is_empty())
            .map(ToString::to_string)
            .collect()
    })
    .unwrap_or_default()
}

/// O que o compose revela: os serviços que ainda compilam e os caminhos que
/// ele cita.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ComposeFacts {
    pub building: BTreeSet<String>,
    pub references: BTreeSet<String>,
    pub errors: Vec<String>,
}

/// Lê os arquivos compose na ordem do Compose (o de depois sobrepõe o de
/// antes). `files` é `(caminho relativo, conteúdo)`.
#[must_use]
pub fn compose_facts(files: &[(String, String)]) -> ComposeFacts {
    let mut facts = ComposeFacts::default();
    let mut build: BTreeMap<String, bool> = BTreeMap::new();
    for (path, content) in files {
        let mut document = match serde_yaml_ng::from_str::<Yaml>(content) {
            Ok(document) => document,
            Err(error) => {
                facts.errors.push(format!(
                    "O arquivo compose {path} não pôde ser lido: {error}"
                ));
                continue;
            }
        };
        if let Err(error) = document.apply_merge() {
            facts.errors.push(format!(
                "O arquivo compose {path} não pôde ser lido: {error}"
            ));
            continue;
        }
        let base = path
            .rsplit_once('/')
            .map(|(dir, _)| dir)
            .unwrap_or_default();
        if let Some(services) = document.get("services").and_then(Yaml::as_mapping) {
            for (name, service) in services {
                let (Some(name), Some(service)) = (name.as_str(), service.as_mapping()) else {
                    continue;
                };
                if let Some(value) = service.get("build") {
                    build.insert(name.to_string(), builds(value));
                }
            }
        }
        collect_references(&document, base, &mut facts.references);
    }
    facts.building = build
        .into_iter()
        .filter_map(|(name, builds)| builds.then_some(name))
        .collect();
    facts
}

/// `build:` que ainda vale: nem nulo nem `!reset`.
fn builds(value: &Yaml) -> bool {
    match value {
        Yaml::Null => false,
        Yaml::Tagged(tagged) => tagged.tag != "reset" && builds(&tagged.value),
        _ => true,
    }
}

fn add_reference(base: &str, raw: &str, out: &mut BTreeSet<String>) {
    let joined = if base.is_empty() {
        raw.to_string()
    } else {
        format!("{base}/{raw}")
    };
    if let Some(path) = normalize_relative(&joined) {
        out.insert(path);
    }
}

fn collect_references(value: &Yaml, base: &str, out: &mut BTreeSet<String>) {
    match value {
        Yaml::Mapping(mapping) => {
            for (key, child) in mapping {
                let key = key.as_str().unwrap_or_default();
                // O contexto de build é justamente o código; quem ainda
                // compila já impede a limpeza.
                if key == "build" {
                    continue;
                }
                if matches!(key, "env_file" | "file" | "path" | "include") {
                    for raw in plain_paths(child) {
                        add_reference(base, &raw, out);
                    }
                }
                collect_references(child, base, out);
            }
        }
        Yaml::Sequence(items) => {
            for item in items {
                collect_references(item, base, out);
            }
        }
        Yaml::Tagged(tagged) => collect_references(&tagged.value, base, out),
        Yaml::String(text) => {
            if let Some(rest) = text.strip_prefix("./") {
                // Sintaxe curta de volume: `./origem:/destino:ro`.
                let source = rest.split(':').next().unwrap_or_default();
                add_reference(base, source, out);
            }
        }
        _ => {}
    }
}

/// Os caminhos de `env_file:`, `file:` e `include:`: texto, lista de textos
/// ou lista de `{path: ...}`.
fn plain_paths(value: &Yaml) -> Vec<String> {
    match value {
        Yaml::String(text) => vec![text.clone()],
        Yaml::Sequence(items) => items.iter().flat_map(plain_paths).collect(),
        Yaml::Mapping(mapping) => mapping.get("path").map(plain_paths).unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// As pastas que a listagem precisa abrir: a raiz e cada pasta acima de um
/// caminho que fica.
#[must_use]
pub fn dirs_to_list(keep: &BTreeMap<String, KeepReason>) -> Vec<String> {
    let mut dirs = BTreeSet::from([".".to_string()]);
    for path in keep.keys() {
        let parts: Vec<&str> = path.split('/').collect();
        for end in 1..parts.len() {
            dirs.insert(parts[..end].join("/"));
        }
    }
    dirs.into_iter().collect()
}

/// Uma entrada que o auxiliar listou.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub path: String,
    pub kind: PruneEntryKind,
    pub bytes: u64,
}

/// Lê a saída da listagem: registros `tipo\tKiB\tcaminho`, separados por
/// NUL. O que não se entende fica de fora — e, fora da listagem, nada é
/// removido.
#[must_use]
pub fn parse_listing(output: &[u8]) -> Vec<Listed> {
    output
        .split(|byte| *byte == 0)
        .filter_map(|record| {
            let record = std::str::from_utf8(record).ok()?;
            let mut fields = record.splitn(3, '\t');
            let kind = match fields.next()? {
                "f" => PruneEntryKind::File,
                "d" => PruneEntryKind::Dir,
                "l" => PruneEntryKind::Link,
                _ => return None,
            };
            let kib: u64 = fields.next()?.trim().parse().ok()?;
            let path = normalize_relative(fields.next()?)?;
            Some(Listed {
                path,
                kind,
                bytes: kib.saturating_mul(1024),
            })
        })
        .collect()
}

/// Monta a prévia a partir dos fatos e da listagem.
#[must_use]
pub fn assemble(
    facts: &ProjectFacts,
    keep: &BTreeMap<String, KeepReason>,
    listing: Vec<Listed>,
    mut blockers: Vec<String>,
) -> ProjectPrunePlan {
    let mut kept = Vec::new();
    let mut removed = Vec::new();
    for entry in listing {
        let reason = keep.get(&entry.path).copied().or_else(|| {
            // Pasta (ou link) acima de algo que fica: fica, e a listagem
            // abre o que tem dentro.
            let prefix = format!("{}/", entry.path);
            keep.iter()
                .find(|(path, _)| path.starts_with(&prefix))
                .map(|(_, reason)| *reason)
        });
        let is_ancestor = keep
            .keys()
            .any(|path| path.starts_with(&format!("{}/", entry.path)));
        let item = PruneEntry {
            path: entry.path,
            kind: entry.kind,
            bytes: entry.bytes,
            reason,
        };
        match (reason, is_ancestor && item.kind == PruneEntryKind::Dir) {
            (_, true) => {}
            (Some(_), false) => kept.push(item),
            (None, false) => removed.push(PruneEntry {
                reason: None,
                ..item
            }),
        }
    }
    kept.sort_by(|a, b| a.path.cmp(&b.path));
    removed.sort_by(|a, b| a.path.cmp(&b.path));
    if removed.len() > MAX_REMOVED {
        blockers.push(format!(
            "A pasta tem mais de {MAX_REMOVED} itens a remover: limpe pelo servidor"
        ));
    }
    let mut warnings = Vec::new();
    if removed.iter().any(|entry| entry.path == ".git") {
        warnings.push(
            "O .git sai junto: o histórico local some (o código continua no repositório \
             remoto) e um git pull nesta pasta deixa de funcionar"
                .into(),
        );
    }
    for entry in &kept {
        if entry.kind == PruneEntryKind::Dir && entry.reason == Some(KeepReason::BindMount) {
            warnings.push(format!(
                "{} fica inteira: um container monta essa pasta",
                entry.path
            ));
        }
    }
    let token = plan_token(&facts.working_dir, &kept, &removed);
    ProjectPrunePlan {
        project: facts.project.clone(),
        working_dir: facts.working_dir.clone(),
        kept_bytes: kept.iter().map(|entry| entry.bytes).sum(),
        removed_bytes: removed.iter().map(|entry| entry.bytes).sum(),
        kept,
        removed,
        blockers,
        warnings,
        token,
    }
}

/// O SHA-256 da pasta e dos caminhos que ficam e saem. O tamanho fica de
/// fora: um log que cresce entre a prévia e a limpeza não a invalida.
#[must_use]
pub fn plan_token(working_dir: &str, kept: &[PruneEntry], removed: &[PruneEntry]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(working_dir.as_bytes());
    for (mark, entries) in [(b'+', kept), (b'-', removed)] {
        for entry in entries {
            hasher.update([0, mark]);
            hasher.update(entry.path.as_bytes());
            hasher.update([0, entry.kind as u8]);
        }
    }
    hex::encode(hasher.finalize())
}

/// O que fica: os fatos e as referências do compose que estão na pasta.
#[must_use]
pub fn keep_set(facts: &ProjectFacts, compose: &ComposeFacts) -> BTreeMap<String, KeepReason> {
    let mut keep = facts.keep.clone();
    for reference in &compose.references {
        keep.entry(reference.clone())
            .or_insert(KeepReason::ComposeReference);
    }
    keep
}

/// Os motivos de impedimento que vêm do compose.
#[must_use]
pub fn compose_blockers(compose: &ComposeFacts) -> Vec<String> {
    let mut blockers = compose.errors.clone();
    if !compose.building.is_empty() {
        let names: Vec<&str> = compose.building.iter().map(String::as_str).collect();
        blockers.push(format!(
            "O compose ainda compila a partir do código ({}): tire o build: (ou anule com \
             build: !reset null num arquivo de produção) antes de limpar",
            names.join(", ")
        ));
    }
    blockers
}

#[cfg(test)]
mod tests {
    use super::*;

    fn container(name: &str, image: &str, binds: &[&str]) -> ContainerFacts {
        ContainerFacts {
            name: name.into(),
            image: image.into(),
            labels: HashMap::from([
                (PROJECT_LABEL.into(), "sgcv4".into()),
                (COMPOSE_SERVICE_LABEL.into(), name.into()),
                (WORKING_DIR_LABEL.into(), "/root/sgcv4".into()),
                (
                    CONFIG_FILES_LABEL.into(),
                    "/root/sgcv4/docker-compose.yml,/root/sgcv4/docker-compose.prod.yml".into(),
                ),
            ]),
            bind_sources: binds.iter().map(ToString::to_string).collect(),
            is_self: false,
        }
    }

    const BASE: &str = r#"
services:
  sgc-api:
    image: ghcr.io/acme/sgc-api:${TAG:-latest}
    build:
      context: ./apps/api
    env_file: ./config/api.env
    volumes:
      - ./docker/api-entrypoint.sh:/entrypoint.sh:ro
      - api-data:/data
  sgc-nginx:
    image: nginx:1.30-alpine
    volumes:
      - type: bind
        source: ./docker/nginx
        target: /etc/nginx/conf.d
secrets:
  token:
    file: secrets/token.txt
"#;

    const PROD: &str = r#"
x-prebuilt: &prebuilt
  build: !reset null
  pull_policy: always
services:
  sgc-api:
    <<: *prebuilt
"#;

    #[test]
    fn compose_de_producao_anula_o_build_e_revela_os_caminhos() {
        let facts = compose_facts(&[
            ("docker-compose.yml".into(), BASE.into()),
            ("docker-compose.prod.yml".into(), PROD.into()),
        ]);
        assert!(facts.building.is_empty(), "{facts:?}");
        assert!(facts.errors.is_empty());
        let refs: Vec<&str> = facts.references.iter().map(String::as_str).collect();
        assert_eq!(
            refs,
            vec![
                "config/api.env",
                "docker/api-entrypoint.sh",
                "docker/nginx",
                "secrets/token.txt"
            ],
            "o contexto do build não entra"
        );

        let base_only = compose_facts(&[("docker-compose.yml".into(), BASE.into())]);
        assert_eq!(
            base_only.building.iter().collect::<Vec<_>>(),
            vec!["sgc-api"]
        );
        assert_eq!(compose_blockers(&base_only).len(), 1);
    }

    #[test]
    fn compose_ilegivel_vira_impedimento() {
        let facts = compose_facts(&[("docker-compose.yml".into(), "services: [".into())]);
        assert_eq!(compose_blockers(&facts).len(), 1);
    }

    #[test]
    fn fatos_do_projeto_vem_das_labels_e_das_montagens() {
        let containers = vec![
            container(
                "sgc-nginx",
                "nginx:1.30-alpine",
                &["/root/sgcv4/docker/nginx/nginx.conf", "/etc/localtime"],
            ),
            container("sgc-api", "ghcr.io/acme/sgc-api:latest", &[]),
        ];
        let facts = project_facts("sgcv4", &containers, Some("/srv/netmonitor/stacks")).unwrap();
        assert!(facts.blockers.is_empty(), "{:?}", facts.blockers);
        assert_eq!(
            facts.config_files,
            vec!["docker-compose.yml", "docker-compose.prod.yml"]
        );
        assert_eq!(
            facts.keep.get("docker/nginx/nginx.conf"),
            Some(&KeepReason::BindMount)
        );
        assert_eq!(facts.keep.get(".env"), Some(&KeepReason::EnvFile));
        assert!(!facts.keep.keys().any(|path| path.contains("localtime")));
    }

    #[test]
    fn imagem_compilada_aqui_protegido_e_agente_impedem() {
        let mut built = container("backend", "sgcv4-backend", &[]);
        built
            .labels
            .insert(COMPOSE_SERVICE_LABEL.into(), "backend".into());
        let mut protected = container("api", "ghcr.io/acme/api:1", &[]);
        protected
            .labels
            .insert("com.netmonitor.protected".into(), "true".into());
        let mut agent = container("agent", "ghcr.io/acme/agent:1", &[]);
        agent.is_self = true;
        let untagged = container("old", "3488b4df2f03", &[]);
        let facts = project_facts("sgcv4", &[built, protected, agent, untagged], None).unwrap();
        assert_eq!(facts.blockers.len(), 4, "{:?}", facts.blockers);
    }

    #[test]
    fn pasta_sem_label_ou_divergente_nao_tem_previa() {
        let mut other = container("b", "nginx", &[]);
        other
            .labels
            .insert(WORKING_DIR_LABEL.into(), "/opt/outra".into());
        assert!(project_facts("sgcv4", &[container("a", "nginx", &[]), other], None).is_err());
        let mut bare = container("a", "nginx", &[]);
        bare.labels.remove(WORKING_DIR_LABEL);
        assert!(project_facts("sgcv4", &[bare], None).is_err());
    }

    #[test]
    fn pastas_perigosas_sao_recusadas() {
        for dir in [
            "/",
            "/root",
            "/opt",
            "/etc/app",
            "/usr/local/app",
            "/home/maria",
            "/var/lib/docker/volumes/x/_data",
            "/srv/netmonitor/stacks/portal",
            "relativo/app",
            "/root/../etc/x",
        ] {
            assert!(
                unsafe_working_dir(dir, Some("/srv/netmonitor/stacks")).is_some(),
                "aceitou {dir}"
            );
        }
        for dir in [
            "/root/sgcv4",
            "/opt/apps/nextjus",
            "/home/maria/sgcv4",
            "/srv/app",
        ] {
            assert!(
                unsafe_working_dir(dir, Some("/srv/netmonitor/stacks")).is_none(),
                "recusou {dir}"
            );
        }
    }

    #[test]
    fn caminhos_relativos_e_absolutos() {
        assert_eq!(
            relative_to("/root/sgcv4", "/root/sgcv4/a/b").as_deref(),
            Some("a/b")
        );
        assert_eq!(relative_to("/root/sgcv4", "/root/sgcv4"), None);
        assert_eq!(relative_to("/root/sgcv4", "/root/sgcv4-old/a"), None);
        assert_eq!(
            relative_to("/root/sgcv4/", "/root//sgcv4/./a").as_deref(),
            Some("a")
        );
        assert_eq!(normalize_relative("./a/../b"), None);
        assert_eq!(normalize_relative("${HOME}/x"), None);
        assert_eq!(normalize_relative("./a//b").as_deref(), Some("a/b"));
    }

    fn listed(path: &str, kind: PruneEntryKind, kib: u64) -> Listed {
        Listed {
            path: path.into(),
            kind,
            bytes: kib * 1024,
        }
    }

    #[test]
    fn listagem_abre_so_as_pastas_acima_do_que_fica() {
        let keep = BTreeMap::from([
            ("docker-compose.yml".to_string(), KeepReason::ComposeFile),
            ("docker/nginx/nginx.conf".to_string(), KeepReason::BindMount),
        ]);
        assert_eq!(dirs_to_list(&keep), vec![".", "docker", "docker/nginx"]);
    }

    #[test]
    fn previa_separa_o_que_fica_do_que_sai_e_o_token_e_estavel() {
        let facts = ProjectFacts {
            project: "sgcv4".into(),
            working_dir: "/root/sgcv4".into(),
            ..ProjectFacts::default()
        };
        let keep = BTreeMap::from([
            ("docker-compose.yml".to_string(), KeepReason::ComposeFile),
            (".env".to_string(), KeepReason::EnvFile),
            ("docker/nginx".to_string(), KeepReason::ComposeReference),
        ]);
        let listing = vec![
            listed("docker-compose.yml", PruneEntryKind::File, 4),
            listed(".env", PruneEntryKind::File, 4),
            listed(".git", PruneEntryKind::Dir, 9000),
            listed("apps", PruneEntryKind::Dir, 50_000),
            listed("docker", PruneEntryKind::Dir, 40),
            listed("docker/nginx", PruneEntryKind::Dir, 8),
            listed("docker/flutter-web", PruneEntryKind::Dir, 30),
        ];
        let plan = assemble(&facts, &keep, listing.clone(), Vec::new());
        let removed: Vec<&str> = plan.removed.iter().map(|e| e.path.as_str()).collect();
        let kept: Vec<&str> = plan.kept.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(removed, vec![".git", "apps", "docker/flutter-web"]);
        assert_eq!(kept, vec![".env", "docker-compose.yml", "docker/nginx"]);
        assert_eq!(plan.removed_bytes, (9000 + 50_000 + 30) * 1024);
        assert!(plan.can_prune());
        assert_eq!(plan.warnings.len(), 1, "aviso do .git");

        // Tamanho diferente, mesmo token; caminho diferente, outro token.
        let mut grown = listing.clone();
        grown[3].bytes += 1;
        assert_eq!(assemble(&facts, &keep, grown, Vec::new()).token, plan.token);
        let mut changed = listing;
        changed.push(listed("novo.txt", PruneEntryKind::File, 1));
        assert_ne!(
            assemble(&facts, &keep, changed, Vec::new()).token,
            plan.token
        );
    }

    #[test]
    fn saida_da_listagem_e_lida_com_cuidado() {
        // Caractere de controle no nome (aqui, um TAB) fica fora: nem sai nem
        // aparece — fora da listagem nada é removido.
        let output = "f\t4\tdocker-compose.yml\0d\t12\tapps\0x\t1\tnada\0f\tabc\terro\0\
                      d\t1\t../fora\0l\t0\tdocker/link com espaço\0f\t1\tcom\ttab\0";
        let parsed = parse_listing(output.as_bytes());
        assert_eq!(parsed.len(), 3, "{parsed:?}");
        assert_eq!(parsed[0].bytes, 4096);
        assert_eq!(parsed[2].path, "docker/link com espaço");
        assert_eq!(parsed[2].kind, PruneEntryKind::Link);
    }

    #[test]
    fn le_o_item_da_lista_de_containers() {
        let raw = serde_json::json!({
            "Id": "abc",
            "Names": ["/sgc-v4-prod-nginx"],
            "Image": "nginx:1.30-alpine",
            "Labels": { PROJECT_LABEL: "sgcv4" },
            "Mounts": [
                { "Type": "bind", "Source": "/root/sgcv4/docker/nginx" },
                { "Type": "volume", "Source": "/var/lib/docker/volumes/x/_data" }
            ]
        });
        let facts = ContainerFacts::from_summary(&raw, |id| id == "abc");
        assert_eq!(facts.name, "sgc-v4-prod-nginx");
        assert_eq!(facts.bind_sources, vec!["/root/sgcv4/docker/nginx"]);
        assert!(facts.is_self);
        assert_eq!(project_containers(vec![facts], "sgcv4").len(), 1);
    }
}
