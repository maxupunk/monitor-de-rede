//! Ler o compose do destino — o reconstruído ou o que o operador editou no
//! assistente — e mexer nele sem perder o resto. Puro.
//!
//! A conferência ([`super::plan`]) roda sobre o **texto final**: se o
//! operador trocou uma porta ou o nome de um container, é isso que ela vê.

use std::collections::BTreeSet;

use serde_yaml_ng::{Mapping, Value as Yaml};

use netmonitor_core::shared::errors::{AppError, AppResult};

/// Uma porta publicada no host.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct HostPort {
    /// IP do host quando a publicação é só nele.
    pub ip: Option<String>,
    pub port: u16,
    /// `tcp` ou `udp`.
    pub protocol: String,
}

/// O que a conferência precisa de cada serviço.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServiceSummary {
    pub name: String,
    pub image: Option<String>,
    pub container_name: Option<String>,
    pub ports: Vec<HostPort>,
    /// Origens de bind mount (pastas e arquivos do host).
    pub binds: Vec<String>,
    pub privileged: bool,
    pub devices: bool,
    pub network_mode: Option<String>,
}

/// Um volume declarado em `volumes:`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeclaredVolume {
    pub key: String,
    pub name: Option<String>,
    pub external: bool,
}

/// Uma rede declarada em `networks:`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeclaredNetwork {
    pub key: String,
    pub name: Option<String>,
    pub external: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ComposeSummary {
    pub services: Vec<ServiceSummary>,
    pub volumes: Vec<DeclaredVolume>,
    pub networks: Vec<DeclaredNetwork>,
}

impl ComposeSummary {
    /// O nome que o volume ganha no host do projeto `project`.
    #[must_use]
    pub fn volume_name(project: &str, volume: &DeclaredVolume) -> String {
        volume.name.clone().unwrap_or_else(|| {
            if volume.external {
                volume.key.clone()
            } else {
                format!("{project}_{}", volume.key)
            }
        })
    }
}

/// O texto literal do compose, com o `$$` desfeito.
fn text(value: &Yaml) -> Option<String> {
    match value {
        Yaml::String(text) => Some(text.replace("$$", "$")),
        Yaml::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

fn get<'a>(mapping: &'a Mapping, field: &str) -> Option<&'a Yaml> {
    mapping.get(Yaml::String(field.to_string()))
}

/// Um intervalo de portas (`8000-8010`) ou uma porta.
fn port_range(raw: &str) -> Option<Vec<u16>> {
    let (start, end) = raw.split_once('-').unwrap_or((raw, raw));
    let start: u16 = start.trim().parse().ok()?;
    let end: u16 = end.trim().parse().ok()?;
    if end < start || end - start > 1000 {
        return None;
    }
    Some((start..=end).collect())
}

/// Sintaxe curta: `[ip:]host:container[/protocolo]` ou só `container`.
fn short_port(raw: &str) -> Vec<HostPort> {
    let (spec, protocol) = raw.rsplit_once('/').unwrap_or((raw, "tcp"));
    let (ip, rest) = if let Some(stripped) = spec.strip_prefix('[') {
        match stripped.split_once("]:") {
            Some((ip, rest)) => (Some(ip.to_string()), rest),
            None => return Vec::new(),
        }
    } else {
        let parts: Vec<&str> = spec.split(':').collect();
        if parts.len() == 3 {
            (Some(parts[0].to_string()), &spec[parts[0].len() + 1..])
        } else {
            (None, spec)
        }
    };
    let Some((host, _container)) = rest.split_once(':') else {
        return Vec::new();
    };
    if host.is_empty() {
        return Vec::new();
    }
    port_range(host)
        .unwrap_or_default()
        .into_iter()
        .map(|port| HostPort {
            ip: ip
                .clone()
                .filter(|ip| !matches!(ip.as_str(), "" | "0.0.0.0" | "::")),
            port,
            protocol: protocol.to_string(),
        })
        .collect()
}

fn ports(value: Option<&Yaml>) -> Vec<HostPort> {
    let Some(Yaml::Sequence(items)) = value else {
        return Vec::new();
    };
    let mut ports = BTreeSet::new();
    for item in items {
        match item {
            Yaml::Mapping(long) => {
                let Some(published) = get(long, "published").and_then(text) else {
                    continue;
                };
                let protocol = get(long, "protocol")
                    .and_then(text)
                    .unwrap_or_else(|| "tcp".into());
                let ip = get(long, "host_ip")
                    .and_then(text)
                    .filter(|ip| !matches!(ip.as_str(), "" | "0.0.0.0" | "::"));
                for port in port_range(&published).unwrap_or_default() {
                    ports.insert(HostPort {
                        ip: ip.clone(),
                        port,
                        protocol: protocol.clone(),
                    });
                }
            }
            other => {
                if let Some(raw) = text(other) {
                    ports.extend(short_port(&raw));
                }
            }
        }
    }
    ports.into_iter().collect()
}

fn binds(value: Option<&Yaml>) -> Vec<String> {
    let Some(Yaml::Sequence(items)) = value else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| match item {
            Yaml::Mapping(long) => (get(long, "type").and_then(text).as_deref() == Some("bind"))
                .then(|| get(long, "source").and_then(text))
                .flatten(),
            other => text(other).and_then(|raw| {
                let source = raw.split(':').next().unwrap_or_default().to_string();
                source.starts_with(['/', '.', '~']).then_some(source)
            }),
        })
        .collect()
}

fn declared(document: &Mapping, section: &str) -> Vec<(String, Option<String>, bool)> {
    let Some(Yaml::Mapping(entries)) = get(document, section) else {
        return Vec::new();
    };
    entries
        .iter()
        .filter_map(|(key, value)| {
            let key = text(key)?;
            let (name, external) = match value {
                Yaml::Mapping(options) => {
                    let name = get(options, "name").and_then(text);
                    match get(options, "external") {
                        // A forma antiga: `external: { name: x }`.
                        Some(Yaml::Mapping(external)) => {
                            (name.or_else(|| get(external, "name").and_then(text)), true)
                        }
                        external => (name, matches!(external, Some(Yaml::Bool(true)))),
                    }
                }
                _ => (None, false),
            };
            Some((key, name, external))
        })
        .collect()
}

fn document(compose: &str) -> AppResult<Mapping> {
    match serde_yaml_ng::from_str::<Yaml>(compose) {
        Ok(Yaml::Mapping(document)) => Ok(document),
        Ok(_) => Err(AppError::validation(
            "O compose precisa ser um documento YAML com `services:`",
        )),
        Err(error) => Err(AppError::validation(format!(
            "O compose não é um YAML válido: {error}"
        ))),
    }
}

/// Lê o compose.
///
/// # Errors
///
/// `Validation` para YAML inválido ou sem serviço.
pub fn parse(compose: &str) -> AppResult<ComposeSummary> {
    let document = document(compose)?;
    let Some(Yaml::Mapping(services)) = get(&document, "services") else {
        return Err(AppError::validation("O compose não declara nenhum serviço"));
    };
    let mut summary = ComposeSummary::default();
    for (name, service) in services {
        let Some(name) = text(name) else { continue };
        let Yaml::Mapping(service) = service else {
            return Err(AppError::validation(format!(
                "O serviço {name} do compose está vazio"
            )));
        };
        summary.services.push(ServiceSummary {
            name,
            image: get(service, "image").and_then(text),
            container_name: get(service, "container_name").and_then(text),
            ports: ports(get(service, "ports")),
            binds: binds(get(service, "volumes")),
            privileged: matches!(get(service, "privileged"), Some(Yaml::Bool(true))),
            devices: matches!(get(service, "devices"), Some(Yaml::Sequence(items)) if !items.is_empty()),
            network_mode: get(service, "network_mode").and_then(text),
        });
    }
    if summary.services.is_empty() {
        return Err(AppError::validation("O compose não declara nenhum serviço"));
    }
    summary.volumes = declared(&document, "volumes")
        .into_iter()
        .map(|(key, name, external)| DeclaredVolume {
            key,
            name,
            external,
        })
        .collect();
    summary.networks = declared(&document, "networks")
        .into_iter()
        .map(|(key, name, external)| DeclaredNetwork {
            key,
            name,
            external,
        })
        .collect();
    Ok(summary)
}

/// Marca cada serviço com o label `name=value`, no formato em que os labels dele
/// já estão: é a prova de que um container é desta migração.
///
/// # Errors
///
/// `Validation` para compose inválido.
pub fn stamp(compose: &str, name: &str, value: &str) -> AppResult<String> {
    let mut document = document(compose)?;
    if let Some(Yaml::Mapping(services)) = document.get_mut(Yaml::String("services".into())) {
        for (_, service) in services.iter_mut() {
            let Yaml::Mapping(service) = service else {
                continue;
            };
            let labels = service
                .entry(Yaml::String("labels".into()))
                .or_insert_with(|| Yaml::Mapping(Mapping::new()));
            match labels {
                Yaml::Sequence(items) => {
                    let prefix = format!("{name}=");
                    items.retain(|item| {
                        !matches!(item, Yaml::String(label) if label == name || label.starts_with(&prefix))
                    });
                    items.push(Yaml::String(format!("{prefix}{value}")));
                }
                Yaml::Mapping(labels) => {
                    labels.insert(Yaml::String(name.into()), Yaml::String(value.into()));
                }
                // `labels:` vazio.
                other => {
                    let mut labels = Mapping::new();
                    labels.insert(Yaml::String(name.into()), Yaml::String(value.into()));
                    *other = Yaml::Mapping(labels);
                }
            }
        }
    }
    render(compose, document)
}

/// Todo serviço leva o label `name=value` ([`stamp`])? `false` para compose
/// inválido ou sem serviços.
#[must_use]
pub fn is_stamped(compose: &str, name: &str, value: &str) -> bool {
    let Ok(document) = document(compose) else {
        return false;
    };
    let Some(Yaml::Mapping(services)) = get(&document, "services") else {
        return false;
    };
    let item = format!("{name}={value}");
    !services.is_empty()
        && services
            .values()
            .all(|service| match service.get("labels") {
                Some(Yaml::Sequence(labels)) => {
                    labels.iter().any(|label| label.as_str() == Some(&item))
                }
                Some(Yaml::Mapping(labels)) => {
                    get(labels, name).and_then(Yaml::as_str) == Some(value)
                }
                _ => false,
            })
}

/// O documento de volta em texto, com o cabeçalho de comentários.
fn render(original: &str, document: Mapping) -> AppResult<String> {
    let header: String = original
        .lines()
        .take_while(|line| line.starts_with('#'))
        .map(|line| format!("{line}\n"))
        .collect();
    serde_yaml_ng::to_string(&Yaml::Mapping(document))
        .map(|body| format!("{header}{body}"))
        .map_err(|error| AppError::Internal(anyhow::anyhow!("compose não serializou: {error}")))
}

/// Troca `nome:tag@sha256:…` por `nome:tag` nas imagens de `references`:
/// depois que a central levou a imagem da origem, o destino a tem pelo nome,
/// mas não pelo digest do registry (o `docker load` não o traz).
///
/// # Errors
///
/// `Validation` para compose inválido.
pub fn pin_local(compose: &str, references: &[String]) -> AppResult<String> {
    let mut document = document(compose)?;
    let mut changed = false;
    if let Some(Yaml::Mapping(services)) = document.get_mut(Yaml::String("services".into())) {
        for (_, service) in services.iter_mut() {
            let Yaml::Mapping(service) = service else {
                continue;
            };
            let Some(Yaml::String(image)) = service.get_mut(Yaml::String("image".into())) else {
                continue;
            };
            if let Some((plain, _)) = image.split_once('@') {
                if references.iter().any(|reference| reference == plain) {
                    *image = plain.to_string();
                    changed = true;
                }
            }
        }
    }
    if !changed {
        return Ok(compose.to_string());
    }
    render(compose, document)
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMPOSE: &str = r#"
services:
  api:
    image: sgc-api:latest
    container_name: sgc-api
    ports:
      - "8080:8080"
      - "127.0.0.1:9000:9000/udp"
      - "[::1]:9443:443"
      - "3000"
      - target: 80
        published: "8000-8001"
    volumes:
      - /srv/sgc/config:/app/config:ro
      - ./dados:/dados
      - uploads:/app/uploads
      - type: bind
        source: /var/run/docker.sock
        target: /var/run/docker.sock
  db:
    image: postgres:16@sha256:1234
    privileged: true
    devices: ["/dev/ttyUSB0:/dev/ttyUSB0"]
    network_mode: host
volumes:
  pgdata: {}
  uploads:
    external: true
    name: uploads-compartilhado
networks:
  proxy:
    external: true
    name: proxy
"#;

    #[test]
    fn le_o_que_a_conferencia_precisa() {
        let summary = parse(COMPOSE).expect("lido");
        let api = &summary.services[0];
        assert_eq!(api.container_name.as_deref(), Some("sgc-api"));
        let ports: Vec<String> = api
            .ports
            .iter()
            .map(|port| format!("{:?}:{}/{}", port.ip, port.port, port.protocol))
            .collect();
        assert_eq!(
            ports,
            vec![
                "None:8000/tcp",
                "None:8001/tcp",
                "None:8080/tcp",
                "Some(\"127.0.0.1\"):9000/udp",
                "Some(\"::1\"):9443/tcp",
            ]
        );
        assert_eq!(
            api.binds,
            vec!["/srv/sgc/config", "./dados", "/var/run/docker.sock"]
        );
        let db = &summary.services[1];
        assert!(db.privileged && db.devices);
        assert_eq!(db.network_mode.as_deref(), Some("host"));
        assert_eq!(
            ComposeSummary::volume_name("novo", &summary.volumes[0]),
            "novo_pgdata"
        );
        assert_eq!(
            ComposeSummary::volume_name("novo", &summary.volumes[1]),
            "uploads-compartilhado"
        );
        assert!(summary.networks[0].external);
    }

    #[test]
    fn compose_invalido_e_erro_claro() {
        assert!(parse("services: [").is_err());
        assert!(parse("version: '3'").is_err());
        assert!(parse("services:\n  api:\n").is_err());
    }

    #[test]
    fn cada_servico_ganha_a_marca_da_migracao() {
        let stamped = stamp(
            "# cabeçalho\nservices:\n  a:\n    image: x\n  b:\n    image: y\n    labels:\n      - papel=web\n      - marca=1\n  c:\n    image: z\n    labels:\n      papel: db\n  d:\n    image: w\n    labels:\n    ports: [\"8080:80\"]\n",
            "marca",
            "7",
        )
        .expect("marcado");
        assert!(stamped.starts_with("# cabeçalho\n"), "{stamped}");
        let document: Yaml = serde_yaml_ng::from_str(&stamped).expect("yaml");
        for service in ["a", "c", "d"] {
            assert_eq!(
                document["services"][service]["labels"]["marca"], "7",
                "{stamped}"
            );
        }
        assert_eq!(document["services"]["c"]["labels"]["papel"], "db");
        assert_eq!(document["services"]["b"]["labels"][0], "papel=web");
        assert_eq!(document["services"]["b"]["labels"][1], "marca=7");
        assert_eq!(document["services"]["d"]["ports"][0], "8080:80");
    }

    #[test]
    fn fixa_a_imagem_levada_pelo_nome() {
        let pinned = pin_local(
            "# cabeçalho\nservices:\n  db:\n    image: postgres:16@sha256:1234\n  web:\n    image: nginx@sha256:9\n",
            &["postgres:16".to_string()],
        )
        .expect("fixado");
        assert!(pinned.starts_with("# cabeçalho\n"), "{pinned}");
        assert!(pinned.contains("image: postgres:16\n"), "{pinned}");
        assert!(pinned.contains("nginx@sha256:9"), "{pinned}");
        let untouched = "services:\n  x:\n    image: a\n";
        assert_eq!(
            pin_local(untouched, &["a".into()]).expect("igual"),
            untouched
        );
    }
}
