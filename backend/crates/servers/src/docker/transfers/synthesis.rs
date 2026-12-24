//! O compose e o `.env` do destino, reconstruídos da Engine da origem — puro.
//!
//! A entrada é o que a Engine diz de cada container (`inspect`), das imagens,
//! dos volumes e das redes da origem; a saída é um compose de um projeto, um
//! `.env` com as variáveis dos serviços e a [`TransferSpec`] (o que copiar).
//!
//! Só entra no compose o que **difere da imagem**: o ambiente, o comando, o
//! usuário, as labels e o healthcheck que a imagem já traz ficam de fora, para
//! o arquivo ser o que alguém escreveria à mão. Todo texto literal tem o `$`
//! dobrado — o compose interpola qualquer string do arquivo.
//!
//! As variáveis vão ao `.env` (o operador troca os valores do destino ali,
//! ADR 026) e o compose as referencia por `${NOME}`. A mesma chave com
//! valores diferentes em dois serviços vira `SERVICO_CHAVE`. Valor que o
//! `.env` não guarda sem ambiguidade (quebra de linha, aspas simples e
//! caracteres especiais juntos) fica no compose, escapado.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;
use serde_yaml_ng::{Mapping, Value as Yaml};

use netmonitor_core::shared::errors::{AppError, AppResult};

use super::{ImageCopy, NetworkNeed, SourceContainer, TransferSpec, VolumeCopy};
use agent_protocol::docker::transfers::TRANSFER_LABEL;

use crate::docker::compose::{PROJECT_LABEL, SERVICE_LABEL};

pub(super) const VOLUME_LABEL: &str = "com.docker.compose.volume";
const NETWORK_LABEL: &str = "com.docker.compose.network";
const NUMBER_LABEL: &str = "com.docker.compose.container-number";
const DEPENDS_ON_LABEL: &str = "com.docker.compose.depends_on";
const COMPOSE_LABEL_PREFIX: &str = "com.docker.compose.";
/// O `/dev/shm` padrão da Engine (64 MiB): igual a ele não vai ao compose.
const DEFAULT_SHM_SIZE: i64 = 64 * 1024 * 1024;

/// O que a Engine da origem diz do que vai ser movido.
#[derive(Debug, Clone, Default)]
pub struct SourceFacts {
    /// O projeto compose da origem; `None` para um container avulso.
    pub project: Option<String>,
    /// `inspect` de cada container.
    pub containers: Vec<Value>,
    /// `inspect` de cada imagem, pelo id (`sha256:…`).
    pub images: BTreeMap<String, Value>,
    /// Cada volume da origem (o item da listagem, com as labels), pelo nome.
    pub volumes: BTreeMap<String, Value>,
    /// Cada rede da origem (o item da listagem, com labels e driver), pelo
    /// nome.
    pub networks: BTreeMap<String, Value>,
}

/// O compose, o `.env` e o que copiar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Synthesized {
    pub compose: String,
    pub env: String,
    pub spec: TransferSpec,
}

fn str_at<'a>(value: &'a Value, pointer: &str) -> &'a str {
    value.pointer(pointer).and_then(Value::as_str).unwrap_or("")
}

fn strings_at(value: &Value, pointer: &str) -> Vec<String> {
    value
        .pointer(pointer)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn labels_at(value: &Value, pointer: &str) -> BTreeMap<String, String> {
    value
        .pointer(pointer)
        .and_then(Value::as_object)
        .map(|labels| {
            labels
                .iter()
                .filter_map(|(key, value)| {
                    value.as_str().map(|text| (key.clone(), text.to_string()))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Texto literal no compose: o `$` dobrado, para o compose não interpolar.
fn lit(text: &str) -> Yaml {
    Yaml::String(text.replace('$', "$$"))
}

fn key(text: &str) -> Yaml {
    Yaml::String(text.to_string())
}

/// Nome de serviço, de projeto ou de chave do compose: minúsculas, dígitos,
/// `-` e `_`, começando por letra ou dígito.
#[must_use]
pub fn compose_name(raw: &str, fallback: &str) -> String {
    let mapped: String = raw
        .trim_start_matches('/')
        .chars()
        .map(|c| {
            let c = c.to_ascii_lowercase();
            if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = mapped.trim_start_matches(['-', '_']).trim_end_matches('-');
    let name: String = trimmed.chars().take(63).collect();
    if name.is_empty() {
        fallback.to_string()
    } else {
        name
    }
}

fn is_hex_id(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Nome de variável que o compose interpola: `[A-Za-z_][A-Za-z0-9_]*`.
fn is_variable(name: &str) -> bool {
    name.chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// O valor como uma linha do `.env`, quando cabe sem ambiguidade: sem aspas
/// se for simples, entre aspas simples (literal, sem interpolação) se não
/// tiver aspas simples nem quebra de linha. `None`: fica no compose.
#[must_use]
pub fn dotenv_literal(value: &str) -> Option<String> {
    if value.contains(['\n', '\r']) {
        return None;
    }
    let simple = value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "_./:@%+,=-".contains(c));
    if simple {
        Some(value.to_string())
    } else if !value.contains('\'') {
        Some(format!("'{value}'"))
    } else {
        None
    }
}

/// `30s`, `500ms` — a duração do healthcheck no formato do compose.
fn duration(nanos: i64) -> Option<String> {
    if nanos <= 0 {
        return None;
    }
    Some(if nanos % 1_000_000_000 == 0 {
        format!("{}s", nanos / 1_000_000_000)
    } else if nanos % 1_000_000 == 0 {
        format!("{}ms", nanos / 1_000_000)
    } else {
        format!("{}us", nanos / 1_000)
    })
}

/// Repositório sem tag, digest nem o prefixo implícito do Docker Hub.
fn repository_of(reference: &str) -> String {
    let without_digest = reference.split('@').next().unwrap_or_default();
    let slash = without_digest.rfind('/').map_or(0, |at| at + 1);
    let repository = match without_digest[slash..].rfind(':') {
        Some(at) => &without_digest[..slash + at],
        None => without_digest,
    };
    repository
        .trim_start_matches("docker.io/")
        .trim_start_matches("index.docker.io/")
        .trim_start_matches("library/")
        .to_string()
}

/// A imagem como o container a usa, e o digest do registry quando ela veio
/// de um: o destino baixa exatamente a mesma.
fn image_of(container: &Value, image: Option<&Value>) -> AppResult<(String, Option<String>)> {
    let configured = str_at(container, "/Config/Image");
    let reference =
        if configured.is_empty() || configured.starts_with("sha256:") || is_hex_id(configured) {
            image
                .map(|image| strings_at(image, "/RepoTags"))
                .and_then(|tags| tags.into_iter().find(|tag| tag != "<none>:<none>"))
                .ok_or_else(|| {
                    AppError::validation(format!(
                        "O container {} usa uma imagem sem nome: dê uma tag a ela antes de mover",
                        str_at(container, "/Name").trim_start_matches('/')
                    ))
                })?
        } else {
            configured.to_string()
        };
    let wanted = repository_of(&reference);
    let pinned = image
        .map(|image| strings_at(image, "/RepoDigests"))
        .unwrap_or_default()
        .into_iter()
        .find(|digest| repository_of(digest) == wanted)
        .and_then(|digest| {
            digest.split_once('@').map(|(_, sha)| {
                format!("{}@{sha}", reference.split('@').next().unwrap_or_default())
            })
        });
    Ok((reference, pinned))
}

/// Um serviço em construção: o container modelo e as réplicas.
struct Service<'a> {
    name: String,
    containers: Vec<&'a Value>,
}

impl Service<'_> {
    fn template(&self) -> &Value {
        self.containers[0]
    }
}

fn container_name(container: &Value) -> String {
    str_at(container, "/Name")
        .trim_start_matches('/')
        .to_string()
}

/// Agrupa os containers por serviço (a label do compose, ou o nome do
/// container avulso), com a réplica de número menor como modelo.
fn services(facts: &SourceFacts) -> Vec<Service<'_>> {
    let mut grouped: BTreeMap<String, Vec<&Value>> = BTreeMap::new();
    for container in &facts.containers {
        let labels = labels_at(container, "/Config/Labels");
        let name = labels
            .get(SERVICE_LABEL)
            .filter(|_| facts.project.is_some())
            .cloned()
            .unwrap_or_else(|| compose_name(&container_name(container), "app"));
        grouped.entry(name).or_default().push(container);
    }
    grouped
        .into_iter()
        .map(|(name, mut containers)| {
            containers.sort_by_key(|container| {
                labels_at(container, "/Config/Labels")
                    .get(NUMBER_LABEL)
                    .and_then(|number| number.parse::<u32>().ok())
                    .unwrap_or(u32::MAX)
            });
            Service { name, containers }
        })
        .collect()
}

/// O nome que o compose dá sozinho (`projeto-servico-1`): não precisa de
/// `container_name`.
fn is_default_name(name: &str, project: Option<&str>, service: &str) -> bool {
    project.is_some_and(|project| {
        [
            format!("{project}-{service}-"),
            format!("{project}_{service}_"),
        ]
        .iter()
        .any(|prefix| {
            name.strip_prefix(prefix.as_str())
                .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
        })
    })
}

/// O ambiente do container menos o que a imagem já traz.
pub(crate) fn own_environment(container: &Value, image: Option<&Value>) -> Vec<(String, String)> {
    let inherited: BTreeSet<String> = image
        .map(|image| strings_at(image, "/Config/Env"))
        .unwrap_or_default()
        .into_iter()
        .collect();
    strings_at(container, "/Config/Env")
        .into_iter()
        .filter(|entry| !inherited.contains(entry))
        .map(|entry| match entry.split_once('=') {
            Some((key, value)) => (key.to_string(), value.to_string()),
            None => (entry, String::new()),
        })
        .collect()
}

fn env_prefix(service: &str) -> String {
    service
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect()
}

/// Decide, para cada (serviço, chave), se ela vai ao `.env` e com que nome
/// de variável. Devolve o `.env` e, por serviço, o mapa `environment:`.
fn environment(
    target_project: &str,
    per_service: &[(String, Vec<(String, String)>)],
) -> (String, BTreeMap<String, Mapping>) {
    // Valores distintos (que cabem no `.env`) de cada chave.
    let mut values: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for (_, pairs) in per_service {
        for (name, value) in pairs {
            if is_variable(name) && dotenv_literal(value).is_some() {
                values.entry(name).or_default().insert(value);
            }
        }
    }
    let mut lines: BTreeMap<String, String> = BTreeMap::new();
    let mut environments = BTreeMap::new();
    for (service, pairs) in per_service {
        let mut mapping = Mapping::new();
        for (name, value) in pairs {
            let Some(literal) = dotenv_literal(value).filter(|_| is_variable(name)) else {
                mapping.insert(key(name), lit(value));
                continue;
            };
            let shared = values.get(name.as_str()).is_some_and(|set| set.len() == 1);
            let variable = if shared {
                name.clone()
            } else {
                format!("{}_{name}", env_prefix(service))
            };
            lines.insert(variable.clone(), format!("{variable}={literal}"));
            mapping.insert(key(name), Yaml::String(format!("${{{variable}}}")));
        }
        environments.insert(service.clone(), mapping);
    }
    let mut env = format!(
        "# Variáveis do projeto {target_project} no servidor de destino.\n\
         # Vieram da origem; troque aqui o que precisar ser diferente.\n"
    );
    for line in lines.values() {
        env.push_str(line);
        env.push('\n');
    }
    (env, environments)
}

fn port_mappings(container: &Value) -> Vec<Yaml> {
    let Some(bindings) = container
        .pointer("/HostConfig/PortBindings")
        .and_then(Value::as_object)
    else {
        return Vec::new();
    };
    let mut ports = Vec::new();
    for (container_port, hosts) in bindings {
        let (number, protocol) = container_port
            .split_once('/')
            .unwrap_or((container_port.as_str(), "tcp"));
        let suffix = if protocol == "tcp" {
            String::new()
        } else {
            format!("/{protocol}")
        };
        let hosts = hosts.as_array().cloned().unwrap_or_default();
        if hosts.is_empty() {
            ports.push(Yaml::String(format!("{number}{suffix}")));
        }
        let mut seen = BTreeSet::new();
        for host in hosts {
            let ip = str_at(&host, "/HostIp");
            let host_port = str_at(&host, "/HostPort");
            let ip = if matches!(ip, "" | "0.0.0.0" | "::") {
                String::new()
            } else if ip.contains(':') {
                format!("[{ip}]:")
            } else {
                format!("{ip}:")
            };
            let rendered = if host_port.is_empty() {
                format!("{ip}{number}{suffix}")
            } else {
                format!("{ip}{host_port}:{number}{suffix}")
            };
            if seen.insert(rendered.clone()) {
                ports.push(Yaml::String(rendered));
            }
        }
    }
    ports
}

/// Healthcheck do container quando difere do da imagem.
fn healthcheck(container: &Value, image: Option<&Value>) -> Option<Yaml> {
    let own = container.pointer("/Config/Healthcheck")?;
    if image.and_then(|image| image.pointer("/Config/Healthcheck")) == Some(own) {
        return None;
    }
    let test = strings_at(own, "/Test");
    let mut mapping = Mapping::new();
    if test.first().map(String::as_str) == Some("NONE") {
        mapping.insert(key("disable"), Yaml::Bool(true));
        return Some(Yaml::Mapping(mapping));
    }
    if test.is_empty() {
        return None;
    }
    mapping.insert(
        key("test"),
        Yaml::Sequence(test.iter().map(|part| lit(part)).collect()),
    );
    for (field, pointer) in [
        ("interval", "/Interval"),
        ("timeout", "/Timeout"),
        ("start_period", "/StartPeriod"),
        ("start_interval", "/StartInterval"),
    ] {
        if let Some(text) = own
            .pointer(pointer)
            .and_then(Value::as_i64)
            .and_then(duration)
        {
            mapping.insert(key(field), Yaml::String(text));
        }
    }
    if let Some(retries) = own
        .pointer("/Retries")
        .and_then(Value::as_i64)
        .filter(|r| *r > 0)
    {
        mapping.insert(key("retries"), Yaml::Number(retries.into()));
    }
    Some(Yaml::Mapping(mapping))
}

fn sequence(items: Vec<String>) -> Yaml {
    Yaml::Sequence(items.iter().map(|item| lit(item)).collect())
}

/// O que difere entre o container e a imagem, campo a campo.
pub(crate) fn differs(container: &Value, image: Option<&Value>, pointer: &str) -> Option<Value> {
    let own = container
        .pointer(pointer)
        .filter(|value| !value.is_null())?;
    let inherited = image.and_then(|image| image.pointer(pointer));
    if inherited == Some(own) {
        None
    } else {
        Some(own.clone())
    }
}

/// Os volumes de um serviço: a montagem no compose e o volume a copiar.
struct Mounts {
    entries: Vec<Yaml>,
    tmpfs: Vec<Yaml>,
}

struct VolumePlan<'a> {
    facts: &'a SourceFacts,
    target_project: &'a str,
    /// Chave do compose → declaração em `volumes:`.
    declared: BTreeMap<String, Yaml>,
    /// Nome na origem → volume a copiar.
    copies: BTreeMap<String, VolumeCopy>,
}

impl VolumePlan<'_> {
    fn key_for(&mut self, name: &str, service: &str, anonymous_index: usize) -> String {
        let labels = self
            .facts
            .volumes
            .get(name)
            .map(|volume| labels_at(volume, "/Labels"))
            .unwrap_or_default();
        let own_project =
            self.facts.project.as_deref().is_some_and(|project| {
                labels.get(PROJECT_LABEL).map(String::as_str) == Some(project)
            });
        if let Some(compose_key) = labels.get(VOLUME_LABEL).filter(|_| own_project) {
            let key_name = compose_name(compose_key, "data");
            self.declare_managed(&key_name, name, service);
            return key_name;
        }
        if is_hex_id(name) {
            let key_name = compose_name(&format!("{service}_data{anonymous_index}"), "data");
            self.declare_managed(&key_name, name, service);
            return key_name;
        }
        // Volume com nome próprio (criado à mão, ou de outro projeto): o
        // destino recebe o mesmo nome, e o compose o trata como externo.
        let key_name = compose_name(name, "data");
        let mut declaration = Mapping::new();
        declaration.insert(key("external"), Yaml::Bool(true));
        declaration.insert(key("name"), lit(name));
        self.declared
            .insert(key_name.clone(), Yaml::Mapping(declaration));
        self.copies
            .entry(name.to_string())
            .or_insert_with(|| VolumeCopy {
                key: key_name.clone(),
                source: name.to_string(),
                target: name.to_string(),
                labels: BTreeMap::new(),
                services: Vec::new(),
                size_bytes: None,
                copied: None,
            })
            .services
            .push(service.to_string());
        key_name
    }

    fn declare_managed(&mut self, key_name: &str, source: &str, service: &str) {
        self.declared
            .entry(key_name.to_string())
            .or_insert_with(|| Yaml::Mapping(Mapping::new()));
        let target = format!("{}_{key_name}", self.target_project);
        self.copies
            .entry(source.to_string())
            .or_insert_with(|| VolumeCopy {
                key: key_name.to_string(),
                source: source.to_string(),
                target,
                labels: BTreeMap::from([
                    (PROJECT_LABEL.to_string(), self.target_project.to_string()),
                    (VOLUME_LABEL.to_string(), key_name.to_string()),
                ]),
                services: Vec::new(),
                size_bytes: None,
                copied: None,
            })
            .services
            .push(service.to_string());
    }

    fn mounts(&mut self, container: &Value, service: &str) -> Mounts {
        let mut entries = Vec::new();
        let mut tmpfs = Vec::new();
        let mut anonymous = 0;
        for mount in container
            .pointer("/Mounts")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
        {
            let destination = str_at(&mount, "/Destination");
            let read_only = mount.pointer("/RW").and_then(Value::as_bool) == Some(false);
            let mode = if read_only { ":ro" } else { "" };
            match str_at(&mount, "/Type") {
                "volume" => {
                    let name = str_at(&mount, "/Name");
                    if is_hex_id(name) {
                        anonymous += 1;
                    }
                    let key_name = self.key_for(name, service, anonymous);
                    entries.push(Yaml::String(format!(
                        "{key_name}:{}{mode}",
                        destination.replace('$', "$$")
                    )));
                }
                "bind" => entries.push(lit(&format!(
                    "{}:{destination}{mode}",
                    str_at(&mount, "/Source")
                ))),
                "tmpfs" => tmpfs.push(lit(destination)),
                _ => {}
            }
        }
        if let Some(extra) = container
            .pointer("/HostConfig/Tmpfs")
            .and_then(Value::as_object)
        {
            for (path, options) in extra {
                let options = options.as_str().unwrap_or("");
                tmpfs.push(lit(&if options.is_empty() {
                    path.clone()
                } else {
                    format!("{path}:{options}")
                }));
            }
        }
        Mounts { entries, tmpfs }
    }
}

/// As redes de um serviço e o que declarar em `networks:`.
struct NetworkPlan<'a> {
    facts: &'a SourceFacts,
    declared: BTreeMap<String, Yaml>,
    needs: BTreeMap<String, NetworkNeed>,
}

impl NetworkPlan<'_> {
    /// `network_mode` quando o container não usa redes do projeto.
    fn mode(container: &Value, ids: &BTreeMap<String, String>) -> Option<String> {
        let mode = str_at(container, "/HostConfig/NetworkMode");
        if matches!(mode, "host" | "none") {
            return Some(mode.to_string());
        }
        let other = mode.strip_prefix("container:")?;
        ids.iter()
            .find(|(id, _)| id.starts_with(other) || other.starts_with(id.as_str()))
            .map(|(_, service)| format!("service:{service}"))
            .or_else(|| Some(format!("container:{other}")))
    }

    fn service_networks(&mut self, container: &Value, service: &str) -> Option<Yaml> {
        let networks = container
            .pointer("/NetworkSettings/Networks")
            .and_then(Value::as_object)?;
        let id = str_at(container, "/Id");
        let own_name = container_name(container);
        let mut attached = Mapping::new();
        let mut only_default = true;
        for (name, settings) in networks {
            if name == "bridge" {
                continue;
            }
            let labels = self
                .facts
                .networks
                .get(name)
                .map(|network| labels_at(network, "/Labels"))
                .unwrap_or_default();
            let own_project = self.facts.project.as_deref().is_some_and(|project| {
                labels.get(PROJECT_LABEL).map(String::as_str) == Some(project)
            });
            let key_name =
                if let Some(compose_key) = labels.get(NETWORK_LABEL).filter(|_| own_project) {
                    let key_name = compose_name(compose_key, "default");
                    if key_name != "default" {
                        self.declared
                            .entry(key_name.clone())
                            .or_insert_with(|| Yaml::Mapping(Mapping::new()));
                    }
                    key_name
                } else {
                    let key_name = compose_name(name, "rede");
                    let mut declaration = Mapping::new();
                    declaration.insert(key("external"), Yaml::Bool(true));
                    declaration.insert(key("name"), lit(name));
                    self.declared
                        .insert(key_name.clone(), Yaml::Mapping(declaration));
                    let driver = self
                        .facts
                        .networks
                        .get(name)
                        .map(|network| str_at(network, "/Driver").to_string())
                        .filter(|driver| !driver.is_empty())
                        .unwrap_or_else(|| "bridge".to_string());
                    self.needs.insert(
                        name.clone(),
                        NetworkNeed {
                            name: name.clone(),
                            driver,
                        },
                    );
                    key_name
                };
            if key_name != "default" {
                only_default = false;
            }
            let aliases: Vec<String> = strings_at(settings, "/Aliases")
                .into_iter()
                .filter(|alias| {
                    alias != service
                        && *alias != own_name
                        && !id.starts_with(alias.as_str())
                        && !alias.is_empty()
                })
                .collect();
            let value = if aliases.is_empty() {
                Yaml::Null
            } else {
                let mut options = Mapping::new();
                options.insert(key("aliases"), sequence(aliases));
                only_default = false;
                Yaml::Mapping(options)
            };
            attached.insert(key(&key_name), value);
        }
        if attached.is_empty() || only_default {
            return None;
        }
        Some(Yaml::Mapping(attached))
    }
}

fn depends_on(container: &Value, known: &BTreeSet<String>) -> Option<Yaml> {
    let labels = labels_at(container, "/Config/Labels");
    let raw = labels.get(DEPENDS_ON_LABEL)?;
    let mut mapping = Mapping::new();
    for item in raw
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
    {
        let mut parts = item.split(':');
        let service = parts.next().unwrap_or_default();
        if !known.contains(service) {
            continue;
        }
        let condition = parts
            .next()
            .filter(|c| !c.is_empty())
            .unwrap_or("service_started");
        let mut options = Mapping::new();
        options.insert(key("condition"), key(condition));
        if parts.next() == Some("true") {
            options.insert(key("restart"), Yaml::Bool(true));
        }
        mapping.insert(key(service), Yaml::Mapping(options));
    }
    (!mapping.is_empty()).then_some(Yaml::Mapping(mapping))
}

fn restart_policy(container: &Value) -> String {
    let name = str_at(container, "/HostConfig/RestartPolicy/Name");
    if name.is_empty() {
        "no".to_string()
    } else {
        name.to_string()
    }
}

fn restart_entry(container: &Value) -> Option<Yaml> {
    let name = restart_policy(container);
    if name == "no" {
        return None;
    }
    let retries = container
        .pointer("/HostConfig/RestartPolicy/MaximumRetryCount")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    Some(Yaml::String(if name == "on-failure" && retries > 0 {
        format!("on-failure:{retries}")
    } else {
        name
    }))
}

/// O serviço inteiro, campo a campo.
#[allow(clippy::too_many_lines)]
fn service_entry(
    facts: &SourceFacts,
    service: &Service<'_>,
    image_reference: &str,
    environment: Mapping,
    volumes: &mut VolumePlan<'_>,
    networks: &mut NetworkPlan<'_>,
    context: &EntryContext<'_>,
) -> Mapping {
    let container = service.template();
    let image = facts.images.get(str_at(container, "/Image"));
    let mut entry = Mapping::new();
    entry.insert(key("image"), lit(image_reference));
    let name = container_name(container);
    let replicas = service.containers.len();
    let explicit_name =
        facts.project.is_none() || !is_default_name(&name, facts.project.as_deref(), &service.name);
    if explicit_name && replicas == 1 {
        entry.insert(key("container_name"), lit(&name));
    }
    if let Some(restart) = restart_entry(container) {
        entry.insert(key("restart"), restart);
    }
    if let Some(dependencies) = depends_on(container, context.services) {
        entry.insert(key("depends_on"), dependencies);
    }
    if let Some(entrypoint) = differs(container, image, "/Config/Entrypoint") {
        let parts: Vec<String> = serde_json::from_value(entrypoint).unwrap_or_default();
        entry.insert(key("entrypoint"), sequence(parts));
    }
    if let Some(command) = differs(container, image, "/Config/Cmd") {
        let parts: Vec<String> = serde_json::from_value(command).unwrap_or_default();
        entry.insert(key("command"), sequence(parts));
    }
    for (field, pointer) in [
        ("user", "/Config/User"),
        ("working_dir", "/Config/WorkingDir"),
        ("stop_signal", "/Config/StopSignal"),
    ] {
        if let Some(Value::String(text)) = differs(container, image, pointer) {
            if !text.is_empty() {
                entry.insert(key(field), lit(&text));
            }
        }
    }
    if let Some(timeout) = container
        .pointer("/Config/StopTimeout")
        .and_then(Value::as_i64)
        .filter(|t| *t > 0)
    {
        entry.insert(
            key("stop_grace_period"),
            Yaml::String(format!("{timeout}s")),
        );
    }
    if !environment.is_empty() {
        entry.insert(key("environment"), Yaml::Mapping(environment));
    }
    let ports = port_mappings(container);
    if !ports.is_empty() {
        entry.insert(key("ports"), Yaml::Sequence(ports));
    }
    let mounts = volumes.mounts(container, &service.name);
    if !mounts.entries.is_empty() {
        entry.insert(key("volumes"), Yaml::Sequence(mounts.entries));
    }
    if !mounts.tmpfs.is_empty() {
        entry.insert(key("tmpfs"), Yaml::Sequence(mounts.tmpfs));
    }
    if let Some(mode) = NetworkPlan::mode(container, context.ids) {
        entry.insert(key("network_mode"), lit(&mode));
    } else if let Some(attached) = networks.service_networks(container, &service.name) {
        entry.insert(key("networks"), attached);
    }
    let inherited = image
        .map(|image| labels_at(image, "/Config/Labels"))
        .unwrap_or_default();
    let mut labels = Mapping::new();
    for (name, value) in labels_at(container, "/Config/Labels") {
        // A marca de uma migração anterior não vale para esta.
        if name.starts_with(COMPOSE_LABEL_PREFIX)
            || name == TRANSFER_LABEL
            || inherited.get(&name) == Some(&value)
        {
            continue;
        }
        labels.insert(key(&name), lit(&value));
    }
    if !labels.is_empty() {
        entry.insert(key("labels"), Yaml::Mapping(labels));
    }
    if let Some(check) = healthcheck(container, image) {
        entry.insert(key("healthcheck"), check);
    }
    for (field, pointer) in [
        ("cap_add", "/HostConfig/CapAdd"),
        ("cap_drop", "/HostConfig/CapDrop"),
        ("extra_hosts", "/HostConfig/ExtraHosts"),
        ("dns", "/HostConfig/Dns"),
        ("security_opt", "/HostConfig/SecurityOpt"),
    ] {
        let items = strings_at(container, pointer);
        if !items.is_empty() {
            entry.insert(key(field), sequence(items));
        }
    }
    if container
        .pointer("/HostConfig/Privileged")
        .and_then(Value::as_bool)
        == Some(true)
    {
        entry.insert(key("privileged"), Yaml::Bool(true));
    }
    if container
        .pointer("/HostConfig/Init")
        .and_then(Value::as_bool)
        == Some(true)
    {
        entry.insert(key("init"), Yaml::Bool(true));
    }
    let devices: Vec<String> = container
        .pointer("/HostConfig/Devices")
        .and_then(Value::as_array)
        .map(|devices| {
            devices
                .iter()
                .map(|device| {
                    let host = str_at(device, "/PathOnHost");
                    let inside = str_at(device, "/PathInContainer");
                    let permissions = str_at(device, "/CgroupPermissions");
                    if permissions.is_empty() || permissions == "rwm" {
                        format!("{host}:{inside}")
                    } else {
                        format!("{host}:{inside}:{permissions}")
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    if !devices.is_empty() {
        entry.insert(key("devices"), sequence(devices));
    }
    if let Some(sysctls) = container
        .pointer("/HostConfig/Sysctls")
        .and_then(Value::as_object)
        .filter(|map| !map.is_empty())
    {
        let mut mapping = Mapping::new();
        for (name, value) in sysctls {
            mapping.insert(key(name), lit(value.as_str().unwrap_or_default()));
        }
        entry.insert(key("sysctls"), Yaml::Mapping(mapping));
    }
    if let Some(shm) = container
        .pointer("/HostConfig/ShmSize")
        .and_then(Value::as_i64)
        .filter(|size| *size > 0 && *size != DEFAULT_SHM_SIZE)
    {
        entry.insert(key("shm_size"), Yaml::Number(shm.into()));
    }
    if let Some(memory) = container
        .pointer("/HostConfig/Memory")
        .and_then(Value::as_i64)
        .filter(|memory| *memory > 0)
    {
        entry.insert(key("mem_limit"), Yaml::Number(memory.into()));
    }
    if let Some(nano) = container
        .pointer("/HostConfig/NanoCpus")
        .and_then(Value::as_i64)
        .filter(|nano| *nano > 0)
    {
        #[allow(clippy::cast_precision_loss)]
        let cpus = nano as f64 / 1e9;
        entry.insert(key("cpus"), Yaml::Number(cpus.into()));
    }
    let log_driver = str_at(container, "/HostConfig/LogConfig/Type");
    let log_options = labels_at(container, "/HostConfig/LogConfig/Config");
    if (!log_driver.is_empty() && log_driver != "json-file") || !log_options.is_empty() {
        let mut logging = Mapping::new();
        if !log_driver.is_empty() {
            logging.insert(key("driver"), lit(log_driver));
        }
        if !log_options.is_empty() {
            let mut options = Mapping::new();
            for (name, value) in log_options {
                options.insert(key(&name), lit(&value));
            }
            logging.insert(key("options"), Yaml::Mapping(options));
        }
        entry.insert(key("logging"), Yaml::Mapping(logging));
    }
    if replicas > 1 {
        entry.insert(
            key("scale"),
            Yaml::Number(u64::try_from(replicas).unwrap_or(1).into()),
        );
    }
    entry
}

struct EntryContext<'a> {
    services: &'a BTreeSet<String>,
    /// Id de cada container → serviço (para `network_mode: container:`).
    ids: &'a BTreeMap<String, String>,
}

/// Reconstrói o projeto do destino.
///
/// # Errors
///
/// `Validation` sem container nenhum ou com uma imagem sem nome.
pub fn synthesize(
    facts: &SourceFacts,
    target_project: &str,
    header: &str,
) -> AppResult<Synthesized> {
    if facts.containers.is_empty() {
        return Err(AppError::validation(
            "Nada a mover: nenhum container encontrado na origem",
        ));
    }
    let services = services(facts);
    let known: BTreeSet<String> = services
        .iter()
        .map(|service| service.name.clone())
        .collect();
    let ids: BTreeMap<String, String> = services
        .iter()
        .flat_map(|service| {
            service
                .containers
                .iter()
                .map(|container| (str_at(container, "/Id").to_string(), service.name.clone()))
        })
        .collect();
    let context = EntryContext {
        services: &known,
        ids: &ids,
    };

    let mut images: BTreeMap<String, ImageCopy> = BTreeMap::new();
    let mut references = BTreeMap::new();
    let mut per_service_env = Vec::new();
    for service in &services {
        let container = service.template();
        let image = facts.images.get(str_at(container, "/Image"));
        let (reference, pinned) = image_of(container, image)?;
        let entry = images
            .entry(reference.clone())
            .or_insert_with(|| ImageCopy {
                reference: reference.clone(),
                carry: pinned.is_none(),
                pinned: pinned.clone(),
                services: Vec::new(),
            });
        entry.services.push(service.name.clone());
        references.insert(
            service.name.clone(),
            pinned.unwrap_or_else(|| reference.clone()),
        );
        per_service_env.push((service.name.clone(), own_environment(container, image)));
    }
    let (env, mut environments) = environment(target_project, &per_service_env);

    let mut volumes = VolumePlan {
        facts,
        target_project,
        declared: BTreeMap::new(),
        copies: BTreeMap::new(),
    };
    let mut networks = NetworkPlan {
        facts,
        declared: BTreeMap::new(),
        needs: BTreeMap::new(),
    };
    let mut service_map = Mapping::new();
    for service in &services {
        let entry = service_entry(
            facts,
            service,
            &references[&service.name],
            environments.remove(&service.name).unwrap_or_default(),
            &mut volumes,
            &mut networks,
            &context,
        );
        service_map.insert(key(&service.name), Yaml::Mapping(entry));
    }

    let mut document = Mapping::new();
    document.insert(key("services"), Yaml::Mapping(service_map));
    if !volumes.declared.is_empty() {
        document.insert(
            key("volumes"),
            Yaml::Mapping(
                volumes
                    .declared
                    .iter()
                    .map(|(name, value)| (key(name), value.clone()))
                    .collect(),
            ),
        );
    }
    if !networks.declared.is_empty() {
        document.insert(
            key("networks"),
            Yaml::Mapping(
                networks
                    .declared
                    .iter()
                    .map(|(name, value)| (key(name), value.clone()))
                    .collect(),
            ),
        );
    }
    let body = serde_yaml_ng::to_string(&Yaml::Mapping(document))
        .map_err(|error| AppError::Internal(anyhow::anyhow!("compose não serializou: {error}")))?;
    let compose = format!("{header}{body}");

    let containers = services
        .iter()
        .flat_map(|service| {
            service.containers.iter().map(|container| SourceContainer {
                id: str_at(container, "/Id").to_string(),
                name: container_name(container),
                service: service.name.clone(),
                restart: restart_policy(container),
                running: container
                    .pointer("/State/Running")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            })
        })
        .collect();
    let mut copies: Vec<VolumeCopy> = volumes.copies.into_values().collect();
    for copy in &mut copies {
        copy.services.sort();
        copy.services.dedup();
    }
    Ok(Synthesized {
        compose,
        env,
        spec: TransferSpec {
            services: known.into_iter().collect(),
            containers,
            volumes: copies,
            images: images.into_values().collect(),
            networks: networks.needs.into_values().collect(),
            ..TransferSpec::default()
        },
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn image(id: &str, tags: &[&str], digests: &[&str], env: &[&str]) -> (String, Value) {
        (
            id.to_string(),
            json!({
                "Id": id,
                "RepoTags": tags,
                "RepoDigests": digests,
                "Config": {
                    "Env": env,
                    "Cmd": ["docker-entrypoint.sh"],
                    "Entrypoint": null,
                    "WorkingDir": "",
                    "User": "",
                    "Labels": { "org.opencontainers.image.version": "16" },
                    "Healthcheck": null
                }
            }),
        )
    }

    fn project_facts() -> SourceFacts {
        let compose_labels = |service: &str, number: &str| {
            json!({
                "com.docker.compose.project": "sgc",
                "com.docker.compose.service": service,
                "com.docker.compose.container-number": number,
                "com.docker.compose.depends_on": if service == "api" { "db:service_healthy:true" } else { "" },
                "org.opencontainers.image.version": "16",
                "traefik.enable": "true"
            })
        };
        SourceFacts {
            project: Some("sgc".into()),
            containers: vec![
                json!({
                    "Id": "aaaa1111",
                    "Name": "/sgc-db-1",
                    "Image": "sha256:pg",
                    "State": { "Running": true },
                    "Config": {
                        "Image": "postgres:16",
                        "Env": ["PATH=/usr/bin", "POSTGRES_PASSWORD=s3nh@$eg", "TZ=America/Fortaleza"],
                        "Cmd": ["docker-entrypoint.sh"],
                        "Labels": compose_labels("db", "1"),
                        "Healthcheck": {
                            "Test": ["CMD-SHELL", "pg_isready -U $${POSTGRES_USER}"],
                            "Interval": 10_000_000_000_i64,
                            "Timeout": 5_000_000_000_i64,
                            "Retries": 5
                        }
                    },
                    "HostConfig": {
                        "RestartPolicy": { "Name": "unless-stopped", "MaximumRetryCount": 0 },
                        "PortBindings": {},
                        "NetworkMode": "sgc_default",
                        "ShmSize": 67_108_864_i64,
                        "LogConfig": { "Type": "json-file", "Config": {} }
                    },
                    "Mounts": [
                        { "Type": "volume", "Name": "sgc_pgdata", "Destination": "/var/lib/postgresql/data", "RW": true }
                    ],
                    "NetworkSettings": { "Networks": {
                        "sgc_default": { "Aliases": ["sgc-db-1", "db", "aaaa1111"] }
                    } }
                }),
                json!({
                    "Id": "bbbb2222",
                    "Name": "/sgc-api-1",
                    "Image": "sha256:api",
                    "State": { "Running": true },
                    "Config": {
                        "Image": "sgc-api:latest",
                        "Env": ["PATH=/usr/bin", "DB_PASSWORD=s3nh@$eg", "TZ=America/Fortaleza", "GREETING=it's me\nok"],
                        "Cmd": ["serve", "--port", "8080"],
                        "Labels": compose_labels("api", "1"),
                        "Healthcheck": null
                    },
                    "HostConfig": {
                        "RestartPolicy": { "Name": "always", "MaximumRetryCount": 0 },
                        "PortBindings": { "8080/tcp": [{ "HostIp": "", "HostPort": "8080" }], "9000/udp": [{ "HostIp": "127.0.0.1", "HostPort": "9000" }] },
                        "NetworkMode": "sgc_default",
                        "LogConfig": { "Type": "json-file", "Config": { "max-size": "10m" } }
                    },
                    "Mounts": [
                        { "Type": "bind", "Source": "/srv/sgc/config", "Destination": "/app/config", "RW": false },
                        { "Type": "volume", "Name": "uploads-compartilhado", "Destination": "/app/uploads", "RW": true }
                    ],
                    "NetworkSettings": { "Networks": {
                        "sgc_default": { "Aliases": ["sgc-api-1", "api", "bbbb2222"] },
                        "proxy": { "Aliases": ["api.interno"] }
                    } }
                }),
            ],
            images: BTreeMap::from([
                image(
                    "sha256:pg",
                    &["postgres:16"],
                    &["postgres@sha256:1234"],
                    &["PATH=/usr/bin"],
                ),
                image("sha256:api", &["sgc-api:latest"], &[], &["PATH=/usr/bin"]),
            ]),
            volumes: BTreeMap::from([
                (
                    "sgc_pgdata".into(),
                    json!({ "Name": "sgc_pgdata", "Labels": { "com.docker.compose.project": "sgc", "com.docker.compose.volume": "pgdata" } }),
                ),
                (
                    "uploads-compartilhado".into(),
                    json!({ "Name": "uploads-compartilhado", "Labels": {} }),
                ),
            ]),
            networks: BTreeMap::from([
                (
                    "sgc_default".into(),
                    json!({ "Name": "sgc_default", "Driver": "bridge", "Labels": { "com.docker.compose.project": "sgc", "com.docker.compose.network": "default" } }),
                ),
                (
                    "proxy".into(),
                    json!({ "Name": "proxy", "Driver": "bridge", "Labels": {} }),
                ),
            ]),
        }
    }

    #[test]
    fn projeto_vira_compose_e_env_do_destino() {
        let synthesized =
            synthesize(&project_facts(), "sgc-novo", "# cabeçalho\n").expect("reconstruído");
        insta::assert_snapshot!("projeto_compose", synthesized.compose);
        insta::assert_snapshot!("projeto_env", synthesized.env);
    }

    #[test]
    fn projeto_diz_o_que_copiar() {
        let spec = synthesize(&project_facts(), "sgc-novo", "")
            .expect("reconstruído")
            .spec;
        assert_eq!(spec.services, vec!["api", "db"]);
        let pgdata = spec
            .volumes
            .iter()
            .find(|volume| volume.source == "sgc_pgdata")
            .expect("pgdata");
        assert_eq!(pgdata.target, "sgc-novo_pgdata", "renomeado com o projeto");
        assert_eq!(
            pgdata.labels.get(PROJECT_LABEL).map(String::as_str),
            Some("sgc-novo")
        );
        let shared = spec
            .volumes
            .iter()
            .find(|volume| volume.source == "uploads-compartilhado")
            .expect("uploads");
        assert_eq!(
            shared.target, "uploads-compartilhado",
            "nome próprio mantido"
        );
        let postgres = spec
            .images
            .iter()
            .find(|image| image.reference == "postgres:16")
            .expect("postgres");
        assert_eq!(postgres.pinned.as_deref(), Some("postgres:16@sha256:1234"));
        assert!(!postgres.carry, "veio de registry");
        let api = spec
            .images
            .iter()
            .find(|image| image.reference == "sgc-api:latest")
            .expect("api");
        assert!(api.carry, "imagem local vai pela central");
        assert_eq!(spec.networks.len(), 1);
        assert_eq!(spec.networks[0].name, "proxy");
        let db = spec
            .containers
            .iter()
            .find(|container| container.service == "db")
            .expect("db");
        assert_eq!(db.restart, "unless-stopped");
        assert!(db.running);
    }

    #[test]
    fn container_avulso_vira_projeto_de_um_servico() {
        let facts = SourceFacts {
            project: None,
            containers: vec![json!({
                "Id": "cccc3333",
                "Name": "/Meu App",
                "Image": "sha256:nginx",
                "State": { "Running": false },
                "Config": { "Image": "nginx:1.27", "Env": [], "Labels": {} },
                "HostConfig": {
                    "RestartPolicy": { "Name": "" },
                    "PortBindings": { "80/tcp": [{ "HostIp": "0.0.0.0", "HostPort": "8081" }, { "HostIp": "::", "HostPort": "8081" }] },
                    "NetworkMode": "bridge"
                },
                "Mounts": [
                    { "Type": "volume", "Name": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef", "Destination": "/data", "RW": true }
                ],
                "NetworkSettings": { "Networks": { "bridge": {} } }
            })],
            images: BTreeMap::from([image(
                "sha256:nginx",
                &["nginx:1.27"],
                &["docker.io/library/nginx@sha256:abcd"],
                &[],
            )]),
            ..SourceFacts::default()
        };
        let synthesized = synthesize(&facts, "meu-app", "").expect("reconstruído");
        insta::assert_snapshot!("container_compose", synthesized.compose);
        assert_eq!(synthesized.spec.services, vec!["meu-app"]);
        assert_eq!(synthesized.spec.volumes.len(), 1);
        assert_eq!(synthesized.spec.volumes[0].target, "meu-app_meu-app_data1");
        assert_eq!(synthesized.spec.containers[0].restart, "no");
    }

    #[test]
    fn imagem_sem_nome_e_recusada() {
        let facts = SourceFacts {
            containers: vec![json!({
                "Id": "dddd", "Name": "/x", "Image": "sha256:z",
                "Config": { "Image": "sha256:z" }
            })],
            ..SourceFacts::default()
        };
        assert!(synthesize(&facts, "x", "").is_err());
        assert!(synthesize(&SourceFacts::default(), "x", "").is_err());
    }

    #[test]
    fn env_guarda_so_o_que_cabe_sem_ambiguidade() {
        assert_eq!(dotenv_literal("abc-1.2:3").as_deref(), Some("abc-1.2:3"));
        assert_eq!(dotenv_literal("a b $c").as_deref(), Some("'a b $c'"));
        assert_eq!(dotenv_literal("it's"), None);
        assert_eq!(dotenv_literal("linha\nnova"), None);
        assert_eq!(dotenv_literal("").as_deref(), Some(""));
    }

    #[test]
    fn nomes_de_compose_sao_normalizados() {
        assert_eq!(compose_name("/Meu App", "x"), "meu-app");
        assert_eq!(compose_name("__x", "x"), "x");
        assert_eq!(compose_name("***", "app"), "app");
        assert_eq!(
            repository_of("docker.io/library/postgres@sha256:1"),
            "postgres"
        );
        assert_eq!(
            repository_of("registry.local:5000/a/b:1"),
            "registry.local:5000/a/b"
        );
    }
}
