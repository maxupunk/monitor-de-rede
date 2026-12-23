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

/// Os containers do projeto e os outros do host.
#[must_use]
pub fn split_project(
    all: Vec<ContainerFacts>,
    project: &str,
) -> (Vec<ContainerFacts>, Vec<ContainerFacts>) {
    all.into_iter()
        .partition(|container| container.project() == Some(project))
}

/// O caminho do host que cada volume da Engine aponta (`driver_opts.device`,
/// o volume nomeado que é uma pasta): `(volume, caminho)`.
#[must_use]
pub fn volume_devices(volumes: &[Value]) -> Vec<(String, String)> {
    volumes
        .iter()
        .filter_map(|volume| {
            let device = volume.pointer("/Options/device")?.as_str()?;
            let name = volume
                .get("Name")
                .and_then(Value::as_str)
                .unwrap_or_default();
            // `:/export` (NFS) e afins não são pasta deste servidor.
            device
                .starts_with('/')
                .then(|| (name.to_string(), device.to_string()))
        })
        .collect()
}

/// Como um caminho do host se cruza com a pasta do projeto.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Overlap {
    Outside,
    /// Dentro dela: o caminho relativo.
    Inside(String),
    /// É a própria pasta, ou uma acima dela.
    Covers,
    /// Está na pasta, mas não dá para dizer o quê.
    Unclear,
}

fn overlap(dir: &str, path: &str) -> Overlap {
    let Some(dir) = normalize_absolute(dir) else {
        return Overlap::Unclear;
    };
    let Some(path) = normalize_absolute(path) else {
        return if path.starts_with('/') {
            Overlap::Unclear
        } else {
            Overlap::Outside
        };
    };
    // Quem monta a raiz é o coletor de métricas ou o agente: não diz nada
    // sobre esta pasta.
    if path == "/" {
        return Overlap::Outside;
    }
    if path == dir || dir.starts_with(&format!("{path}/")) {
        return Overlap::Covers;
    }
    if !path.starts_with(&format!("{dir}/")) {
        return Overlap::Outside;
    }
    relative_to(&dir, &path).map_or(Overlap::Unclear, Overlap::Inside)
}

/// Guarda `path` se ele está na pasta do projeto; o que impede vai para
/// `blockers`.
fn keep_host_path(facts: &mut ProjectFacts, path: &str, reason: KeepReason, who: &str) {
    match overlap(&facts.working_dir, path) {
        Overlap::Outside => {}
        Overlap::Inside(relative) => {
            facts.keep.entry(relative).or_insert(reason);
        }
        Overlap::Covers => facts.blockers.push(format!(
            "{who} usa a pasta inteira do projeto ({path}): não dá para saber o que sobra"
        )),
        Overlap::Unclear => facts.blockers.push(format!(
            "{who} usa {path}, que a limpeza não consegue conferir"
        )),
    }
}

/// O que o **resto** do host usa desta pasta: montagens de outros containers
/// (de outro projeto ou avulsos, parados inclusive), projetos aninhados e
/// volumes que apontam para cá. Na dúvida, impede.
pub fn keep_for_others(
    facts: &mut ProjectFacts,
    others: &[ContainerFacts],
    devices: &[(String, String)],
) {
    for container in others {
        let who = format!("O container {}", container.name);
        for source in &container.bind_sources {
            keep_host_path(facts, source, KeepReason::BindMount, &who);
        }
        if let Some(dir) = container.labels.get(WORKING_DIR_LABEL) {
            // Um projeto numa pasta acima (`/root` com `/root/app` dentro)
            // não usa esta por isso; na mesma pasta ou dentro dela, sim.
            let above = normalize_absolute(dir) != normalize_absolute(&facts.working_dir)
                && overlap(&facts.working_dir, dir) == Overlap::Covers;
            if !above {
                keep_host_path(facts, dir, KeepReason::ComposeReference, &who);
            }
        }
        for (label, reason) in [
            (CONFIG_FILES_LABEL, KeepReason::ComposeFile),
            (ENV_FILE_LABEL, KeepReason::EnvFile),
        ] {
            for file in split_list(container.labels.get(label)) {
                keep_host_path(facts, &file, reason, &who);
            }
        }
    }
    for (volume, device) in devices {
        let who = format!("O volume {volume}");
        keep_host_path(facts, device, KeepReason::BindMount, &who);
    }
    let mut seen = BTreeSet::new();
    facts
        .blockers
        .retain(|blocker| seen.insert(blocker.clone()));
}

/// Para onde apontam os links que ficam: o alvo dentro da pasta também fica,
/// senão o link sobra apontando para nada. Devolve o que falta guardar.
///
/// # Errors
///
/// O impedimento, quando o alvo é a pasta inteira ou não dá para saber.
pub fn link_targets(
    working_dir: &str,
    keep: &BTreeMap<String, KeepReason>,
    listing: &[Listed],
) -> Result<BTreeMap<String, KeepReason>, String> {
    let mut missing = BTreeMap::new();
    for entry in listing {
        if entry.kind != PruneEntryKind::Link {
            continue;
        }
        let below = format!("{}/", entry.path);
        let Some(reason) = keep
            .iter()
            .find(|(kept, _)| **kept == entry.path || kept.starts_with(&below))
            .map(|(_, reason)| *reason)
        else {
            continue;
        };
        let unclear = || {
            format!(
                "O link {} fica, mas não dá para saber para onde ele aponta",
                entry.path
            )
        };
        let target = entry.target.as_deref().ok_or_else(unclear)?;
        let absolute = if target.starts_with('/') {
            target.to_string()
        } else {
            let parent = entry
                .path
                .rsplit_once('/')
                .map_or(String::new(), |(parent, _)| format!("/{parent}"));
            format!("{}{parent}/{target}", working_dir.trim_end_matches('/'))
        };
        match overlap(working_dir, &resolve_parents(&absolute)) {
            Overlap::Outside => {}
            Overlap::Inside(path) => {
                let kept = keep
                    .keys()
                    .any(|kept| *kept == path || path.starts_with(&format!("{kept}/")));
                if !kept {
                    missing.insert(path, reason);
                }
            }
            Overlap::Covers | Overlap::Unclear => return Err(unclear()),
        }
    }
    Ok(missing)
}

/// Desfaz os `..` de um caminho absoluto.
fn resolve_parents(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    format!("/{}", parts.join("/"))
}

/// Só os caminhos de fora: o que está dentro de uma pasta que fica já fica
/// com ela, e deixá-lo aqui faria a listagem abrir a pasta e tirar o resto.
#[must_use]
pub fn outermost(keep: BTreeMap<String, KeepReason>) -> BTreeMap<String, KeepReason> {
    let all: BTreeSet<String> = keep.keys().cloned().collect();
    keep.into_iter()
        .filter(|(path, _)| {
            !path
                .match_indices('/')
                .any(|(end, _)| all.contains(&path[..end]))
        })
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
    /// O que o operador precisa conferir na lista antes de confirmar.
    pub warnings: Vec<String>,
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
            // O Compose antigo grava o `--env-file` como foi digitado.
            let relative = relative_to(&working_dir, &file).or_else(|| resolve_within("", &file));
            if let Some(relative) = relative {
                facts.keep.insert(relative, KeepReason::EnvFile);
            }
        }
        let who = format!("O container {}", container.name);
        for source in &container.bind_sources {
            keep_host_path(&mut facts, source, KeepReason::BindMount, &who);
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
    /// Outros arquivos compose que estes puxam (`include:`, `extends:`), na
    /// pasta do projeto: o que eles citam também é do projeto.
    pub nested: BTreeSet<String>,
    /// Caminhos com variável, que só o Compose saberia resolver.
    pub unresolved: BTreeSet<String>,
    pub errors: Vec<String>,
}

/// Lê os arquivos compose na ordem do Compose (o de depois sobrepõe o de
/// antes). `files` é `(caminho relativo, conteúdo)`; `nested`, os que eles
/// puxam.
#[must_use]
pub fn compose_facts(
    working_dir: &str,
    nested: &[(String, String)],
    files: &[(String, String)],
) -> ComposeFacts {
    let mut facts = ComposeFacts::default();
    let mut build: BTreeMap<String, bool> = BTreeMap::new();
    let sources = nested
        .iter()
        .map(|file| (true, file))
        .chain(files.iter().map(|file| (false, file)));
    let mut documents = Vec::new();
    for (is_nested, (path, content)) in sources {
        let parsed = serde_yaml_ng::from_str::<Yaml>(content).and_then(|mut document| {
            document.apply_merge()?;
            Ok(document)
        });
        match parsed {
            Ok(document) => documents.push((is_nested, parent_of(path), document)),
            Err(error) => facts.errors.push(format!(
                "O arquivo compose {path} não pôde ser lido: {error}"
            )),
        }
    }
    // O `project_directory` de um `include:` muda de onde o arquivo incluído
    // parte: vale para todos eles, porque guardar a mais não apaga nada.
    let mut project_dirs = BTreeSet::new();
    for (_, own_dir, document) in &documents {
        for raw in project_directories(document) {
            if raw.contains('$') {
                facts.unresolved.insert(raw.to_string());
            }
            for base in ["", *own_dir] {
                project_dirs.extend(locate(working_dir, base, raw));
            }
        }
    }
    for (is_nested, own_dir, document) in &documents {
        let (is_nested, own_dir) = (*is_nested, *own_dir);
        // O Compose lê os caminhos a partir da pasta do projeto, mesmo num
        // `-f docker/prod.yml`; o arquivo incluído, a partir da dele ou do
        // `project_directory` — com o `.env` que estiver lá.
        let mut starts = BTreeSet::new();
        if is_nested {
            starts.insert(own_dir);
            starts.extend(project_dirs.iter().map(String::as_str));
            for dir in &starts {
                facts.references.extend(resolve_within(dir, ".env"));
            }
        } else {
            starts.insert("");
        }
        for raw in nested_files(document) {
            for base in &starts {
                facts
                    .nested
                    .extend(locate(working_dir, base, &raw).filter(|path| !path.is_empty()));
            }
        }
        let mut bases = starts;
        bases.extend(["", own_dir]);
        let mut scan = ReferenceScan {
            working_dir,
            bases,
            facts: &mut facts,
        };
        scan.collect(document);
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

fn parent_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

/// `raw` a partir de `base`, dentro da pasta do projeto: desfaz os `..`. `""` é
/// a própria pasta; `None`, o que sai dela, é absoluto ou depende de variável.
fn fold_within(base: &str, raw: &str) -> Option<String> {
    if raw.starts_with(['/', '~']) || raw.contains(['$', '\0']) || raw.contains("://") {
        return None;
    }
    let mut parts: Vec<&str> = Vec::new();
    for part in base.split('/').chain(raw.split('/')) {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    Some(parts.join("/"))
}

/// [`fold_within`] para o que não pode ser a pasta inteira.
fn resolve_within(base: &str, raw: &str) -> Option<String> {
    normalize_relative(&fold_within(base, raw)?)
}

/// [`fold_within`] que aceita também o absoluto dentro da pasta do projeto.
fn locate(working_dir: &str, base: &str, raw: &str) -> Option<String> {
    if raw.starts_with('/') {
        relative_to(working_dir, raw)
    } else {
        fold_within(base, raw)
    }
}

/// O `project_directory:` de cada `include:`.
fn project_directories(document: &Yaml) -> Vec<&str> {
    document
        .get("include")
        .and_then(Yaml::as_sequence)
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.get("project_directory")?.as_str())
        .collect()
}

/// Os arquivos de `include:` e de `extends: { file: ... }`.
fn nested_files(document: &Yaml) -> Vec<String> {
    let extended = document
        .get("services")
        .and_then(Yaml::as_mapping)
        .into_iter()
        .flat_map(|services| services.values())
        .filter_map(|service| service.get("extends")?.get("file"));
    document
        .get("include")
        .into_iter()
        .chain(extended)
        .flat_map(plain_paths)
        .collect()
}

/// Recolhe os caminhos que um arquivo compose cita.
struct ReferenceScan<'a> {
    working_dir: &'a str,
    /// As pastas (relativas) de onde os caminhos podem partir.
    bases: BTreeSet<&'a str>,
    facts: &'a mut ComposeFacts,
}

impl ReferenceScan<'_> {
    fn add(&mut self, raw: &str) {
        if raw.contains('$') {
            self.facts.unresolved.insert(raw.to_string());
        } else if raw.starts_with('/') {
            self.facts
                .references
                .extend(relative_to(self.working_dir, raw));
        } else {
            for base in &self.bases {
                self.facts.references.extend(resolve_within(base, raw));
            }
        }
    }

    fn collect(&mut self, value: &Yaml) {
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
                            self.add(&raw);
                        }
                    }
                    self.collect(child);
                }
            }
            Yaml::Sequence(items) => {
                for item in items {
                    self.collect(item);
                }
            }
            Yaml::Tagged(tagged) => self.collect(&tagged.value),
            // Sintaxe curta de volume: `./origem:/destino:ro`.
            Yaml::String(text) if text.starts_with("./") || text.starts_with("../") => {
                self.add(text.split(':').next().unwrap_or_default());
            }
            _ => {}
        }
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
    /// Para onde o link aponta.
    pub target: Option<String>,
}

/// Lê a saída da listagem: registros `tipo\tKiB\tcaminho`, separados por
/// NUL (o link leva o alvo num quarto campo). O que não se entende fica de fora — e, fora da listagem, nada é
/// removido.
#[must_use]
pub fn parse_listing(output: &[u8]) -> Vec<Listed> {
    output
        .split(|byte| *byte == 0)
        .filter_map(|record| {
            let record = std::str::from_utf8(record).ok()?;
            let mut fields = record.splitn(4, '\t');
            let kind = match fields.next()? {
                "f" => PruneEntryKind::File,
                "d" => PruneEntryKind::Dir,
                "l" => PruneEntryKind::Link,
                _ => return None,
            };
            let kib: u64 = fields.next()?.trim().parse().ok()?;
            let path = normalize_relative(fields.next()?)?;
            let target = fields.next();
            // Um TAB a mais no nome de um arquivo comum: não se sabe o que é.
            if target.is_some() && kind != PruneEntryKind::Link {
                return None;
            }
            Some(Listed {
                path,
                kind,
                bytes: kib.saturating_mul(1024),
                target: target
                    .filter(|target| !target.is_empty())
                    .map(ToString::to_string),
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
    let mut warnings = facts.warnings.clone();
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
    outermost(keep)
}

/// O que o compose deixa em dúvida, para o operador conferir na prévia.
#[must_use]
pub fn compose_warnings(compose: &ComposeFacts) -> Vec<String> {
    if compose.unresolved.is_empty() {
        return Vec::new();
    }
    let paths: Vec<&str> = compose.unresolved.iter().map(String::as_str).collect();
    vec![format!(
        "O compose usa variável nestes caminhos: {}. A limpeza não sabe para onde eles apontam: \
         confira se não estão na lista do que sai",
        paths.join(", ")
    )]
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
        let facts = compose_facts(
            "/root/sgcv4",
            &[],
            &[
                ("docker-compose.yml".into(), BASE.into()),
                ("docker-compose.prod.yml".into(), PROD.into()),
            ],
        );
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

        let base_only = compose_facts(
            "/root/sgcv4",
            &[],
            &[("docker-compose.yml".into(), BASE.into())],
        );
        assert_eq!(
            base_only.building.iter().collect::<Vec<_>>(),
            vec!["sgc-api"]
        );
        assert_eq!(compose_blockers(&base_only).len(), 1);
    }

    #[test]
    fn compose_ilegivel_vira_impedimento() {
        let facts = compose_facts(
            "/root/sgcv4",
            &[],
            &[("docker-compose.yml".into(), "services: [".into())],
        );
        assert_eq!(compose_blockers(&facts).len(), 1);
    }

    #[test]
    fn o_que_o_arquivo_incluido_usa_tambem_fica() {
        let main = (
            "docker-compose.yml".to_string(),
            "include:\n  - infra/compose.yml\n  - path: [mais/a.yml]\n\
             services:\n  api:\n    extends:\n      file: comum/base.yml\n      service: base\n"
                .to_string(),
        );
        let facts = compose_facts("/root/sgcv4", &[], std::slice::from_ref(&main));
        assert_eq!(
            facts.nested.iter().collect::<Vec<_>>(),
            ["comum/base.yml", "infra/compose.yml", "mais/a.yml"]
        );
        let nested = (
            "infra/compose.yml".to_string(),
            "services:\n  db:\n    env_file: [db.env, ../config/geral.env]\n".to_string(),
        );
        let facts = compose_facts("/root/sgcv4", &[nested], &[main]);
        for path in [
            "infra/compose.yml",
            "infra/.env",
            "infra/db.env",
            "config/geral.env",
        ] {
            assert!(facts.references.contains(path), "{path}: {facts:?}");
        }
    }

    #[test]
    fn project_directory_do_include_e_base_dos_caminhos() {
        for (directory, kept) in [(".", "conf/app.env"), ("./base", "base/conf/app.env")] {
            let main = (
                "docker-compose.yml".to_string(),
                format!("include:\n  - path: ops/app.yml\n    project_directory: {directory}\n"),
            );
            let nested = (
                "ops/app.yml".to_string(),
                "services:\n  app:\n    env_file: conf/app.env\n".to_string(),
            );
            let facts = compose_facts("/root/sgcv4", &[nested], &[main]);
            assert!(facts.references.contains(kept), "{directory}: {facts:?}");
            assert!(facts.references.contains("ops/conf/app.env"), "{facts:?}");
            assert_eq!(facts.nested.iter().collect::<Vec<_>>(), ["ops/app.yml"]);
        }
    }

    #[test]
    fn arquivo_em_subpasta_le_os_caminhos_da_pasta_do_projeto() {
        let facts = compose_facts(
            "/root/sgcv4",
            &[],
            &[(
                "docker/prod.yml".into(),
                "services:\n  api:\n    env_file:\n      - config/api.env\n      \
                 - /root/sgcv4/segredos/x.env\n      - ${PASTA}/y.env\n"
                    .into(),
            )],
        );
        assert!(facts.references.contains("config/api.env"), "{facts:?}");
        assert!(facts.references.contains("segredos/x.env"), "{facts:?}");
        let warnings = compose_warnings(&facts);
        assert!(warnings[0].contains("${PASTA}/y.env"), "{warnings:?}");
    }

    #[test]
    fn env_file_gravado_sem_caminho_absoluto_fica() {
        let mut web = container("web", "nginx", &[]);
        web.labels
            .insert(ENV_FILE_LABEL.into(), "./config/prod.env".into());
        let facts = project_facts("sgcv4", &[web], None).unwrap();
        assert_eq!(
            facts.keep.get("config/prod.env"),
            Some(&KeepReason::EnvFile)
        );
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
            target: None,
        }
    }

    fn link(path: &str, target: &str) -> Listed {
        Listed {
            target: Some(target.into()),
            ..listed(path, PruneEntryKind::Link, 0)
        }
    }

    fn sgc_facts() -> ProjectFacts {
        project_facts("sgcv4", &[container("a", "nginx", &[])], None).unwrap()
    }

    fn other(binds: &[&str], labels: &[(&str, &str)]) -> ContainerFacts {
        ContainerFacts {
            name: "outro".into(),
            image: "nginx".into(),
            labels: labels
                .iter()
                .map(|(key, value)| (key.to_string(), value.to_string()))
                .collect(),
            bind_sources: binds.iter().map(ToString::to_string).collect(),
            is_self: false,
        }
    }

    #[test]
    fn o_que_outro_container_ou_volume_usa_fica() {
        let mut facts = sgc_facts();
        keep_for_others(
            &mut facts,
            &[
                other(&["/root/sgcv4/uploads", "/", "/etc/localtime"], &[]),
                other(&[], &[(WORKING_DIR_LABEL, "/root/sgcv4/monitoria")]),
                other(&[], &[(WORKING_DIR_LABEL, "/root")]),
            ],
            &volume_devices(&[
                serde_json::json!({ "Name": "dados", "Options": { "device": "/root/sgcv4/dados" } }),
                serde_json::json!({ "Name": "nfs", "Options": { "device": ":/export" } }),
                serde_json::json!({ "Name": "comum", "Options": null }),
            ]),
        );
        assert!(facts.blockers.is_empty(), "{:?}", facts.blockers);
        for path in ["uploads", "monitoria", "dados"] {
            assert!(facts.keep.contains_key(path), "{path}: {:?}", facts.keep);
        }
    }

    #[test]
    fn pasta_que_fica_nao_e_aberta_por_causa_do_que_ha_dentro() {
        let keep = outermost(BTreeMap::from([
            ("config".to_string(), KeepReason::BindMount),
            ("config-x/a".to_string(), KeepReason::EnvFile),
            ("config/api/x.env".to_string(), KeepReason::EnvFile),
        ]));
        assert_eq!(keep.keys().collect::<Vec<_>>(), ["config", "config-x/a"]);
        assert_eq!(dirs_to_list(&keep), [".", "config-x"]);
    }

    #[test]
    fn na_duvida_a_limpeza_e_impedida() {
        for (others, devices) in [
            (vec![other(&["/root/sgcv4"], &[])], vec![]),
            (vec![other(&["/root"], &[])], vec![]),
            (vec![other(&["/root/sgcv4/$dados"], &[])], vec![]),
            (
                vec![other(&[], &[(WORKING_DIR_LABEL, "/root/sgcv4")])],
                vec![],
            ),
            (
                vec![],
                vec![("v".to_string(), "/root/sgcv4/../sgcv4/x".to_string())],
            ),
        ] {
            let mut facts = sgc_facts();
            keep_for_others(&mut facts, &others, &devices);
            assert_eq!(facts.blockers.len(), 1, "{others:?} {devices:?}");
        }
        // O próprio projeto que monta `.` inteiro também.
        let whole = container("a", "nginx", &["/root/sgcv4"]);
        let facts = project_facts("sgcv4", &[whole], None).unwrap();
        assert_eq!(facts.blockers.len(), 1);
    }

    #[test]
    fn alvo_de_link_que_fica_tambem_fica() {
        let keep = BTreeMap::from([("app/data".to_string(), KeepReason::BindMount)]);
        let targets = |entry| link_targets("/root/sgcv4", &keep, &[entry]);
        assert_eq!(
            targets(link("app/data", "../storage/data")).unwrap(),
            BTreeMap::from([("storage/data".to_string(), KeepReason::BindMount)])
        );
        assert_eq!(
            targets(link("app", "/root/sgcv4/v2")).unwrap(),
            BTreeMap::from([("v2".to_string(), KeepReason::BindMount)]),
            "o link acima do que fica"
        );
        assert!(targets(link("app/data", "/mnt/disco")).unwrap().is_empty());
        assert!(targets(link("sai", "apps")).unwrap().is_empty());
        assert!(targets(link("app/data", "..")).is_err(), "a pasta inteira");
        assert!(targets(link("app/data", "../..")).is_err());
        assert!(targets(listed("app/data", PruneEntryKind::Link, 0)).is_err());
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
        let parsed = parse_listing(b"l\t0\tatual\tversoes/2\0");
        assert_eq!(parsed[0].target.as_deref(), Some("versoes/2"));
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
        let (own, others) = split_project(vec![facts], "sgcv4");
        assert_eq!((own.len(), others.len()), (1, 0));
    }
}
