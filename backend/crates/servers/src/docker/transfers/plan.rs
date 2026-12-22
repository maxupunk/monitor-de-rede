//! A conferência antes de agir (ADR 026 §3): cada item é `ok`, `aviso` ou
//! `bloqueio`, com o motivo e o que fazer. Pura: recebe o que os dois hosts
//! disseram ([`HostFacts`], [`TargetFacts`]), o compose final e o que copiar.
//!
//! Um bloqueio impede começar; um aviso só pede que o operador leia. O padrão
//! é o seguro: o operador só lê aviso quando escolheu o arriscado.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use ts_rs::TS;

use agent_protocol::{
    docker::{stacks::StackReadiness, views::DockerContainerSummary},
    policy::Permission,
};

use super::{
    compose_file::{ComposeSummary, HostPort},
    is_database_image,
    synthesis::VOLUME_LABEL,
    CopyMethod, TransferKind, TransferMode, TransferSpec, VolumeCopy,
};
use crate::{
    deploys::console::human_bytes,
    docker::{compose::PROJECT_LABEL, lifecycle_guard::refuse_auto_remove},
};

/// O peso de um item da conferência.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(
    export,
    export_to = "../../frontend/src/bindings/",
    rename = "DockerTransferCheckLevel"
)]
pub enum CheckLevel {
    Ok,
    Warning,
    Blocker,
}

/// Um item da conferência.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(
    export,
    export_to = "../../frontend/src/bindings/",
    rename = "DockerTransferCheck"
)]
pub struct PlanCheck {
    pub level: CheckLevel,
    pub title: String,
    /// O porquê e o que fazer.
    pub detail: Option<String>,
}

impl PlanCheck {
    fn new(level: CheckLevel, title: impl Into<String>, detail: Option<String>) -> Self {
        Self {
            level,
            title: title.into(),
            detail,
        }
    }

    fn ok(title: impl Into<String>) -> Self {
        Self::new(CheckLevel::Ok, title, None)
    }

    fn warning(title: impl Into<String>, detail: impl Into<String>) -> Self {
        Self::new(CheckLevel::Warning, title, Some(detail.into()))
    }

    fn blocker(title: impl Into<String>, detail: impl Into<String>) -> Self {
        Self::new(CheckLevel::Blocker, title, Some(detail.into()))
    }
}

/// O que se sabe de um host para a conferência.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostFacts {
    pub key: String,
    pub name: String,
    pub online: bool,
    pub docker: bool,
    pub compose: bool,
    pub policy: Vec<Permission>,
    /// `x86_64`, `aarch64`.
    pub architecture: Option<String>,
}

impl HostFacts {
    fn allows(&self, permission: Permission) -> bool {
        self.policy.contains(&permission)
    }
}

/// O que se sabe do destino.
#[derive(Debug, Clone, Default)]
pub struct TargetFacts {
    pub host: HostFacts,
    pub containers: Vec<DockerContainerSummary>,
    pub volumes: BTreeSet<String>,
    pub networks: BTreeSet<String>,
    pub readiness: Option<StackReadiness>,
}

/// Tudo o que a conferência lê.
pub struct PlanInput<'a> {
    pub kind: TransferKind,
    pub mode: TransferMode,
    pub source: &'a HostFacts,
    pub target: &'a TargetFacts,
    /// O projeto ou o container da origem.
    pub source_ref: &'a str,
    pub target_project: &'a str,
    pub compose: &'a ComposeSummary,
    pub spec: &'a TransferSpec,
    /// A origem é da instalação NetMonitor (a central, o agente).
    pub source_protected: bool,
    pub copy_method: CopyMethod,
    /// Por que a central não tem a imagem do `rsync` para a arquitetura de
    /// algum dos hosts; `None` quando tem para os dois.
    pub rsync_issue: Option<String>,
}

impl PlanInput<'_> {
    fn rsync(&self) -> bool {
        self.copy_method == CopyMethod::Rsync && !self.spec.volumes.is_empty()
    }
}

fn permission_check(
    host: &HostFacts,
    role: &str,
    permission: Permission,
    why: &str,
) -> Option<PlanCheck> {
    (!host.allows(permission)).then(|| {
        PlanCheck::blocker(
            format!("Libere '{permission}' no agente de {}", host.name),
            format!(
                "O {role} precisa da permissão '{permission}' para {why}. No servidor {}, \
                 acrescente '{permission}' em AGENT_ALLOW (ex.: AGENT_ALLOW=read,lifecycle,{permission},…) \
                 e reinicie o agente.",
                host.name
            ),
        )
    })
}

fn availability(input: &PlanInput<'_>, checks: &mut Vec<PlanCheck>) -> bool {
    let target = &input.target.host;
    for (host, role) in [(input.source, "origem"), (target, "destino")] {
        if !host.online {
            checks.push(PlanCheck::blocker(
                format!("{} está fora do ar", host.name),
                format!("O agente da {role} precisa estar conectado à central."),
            ));
        } else if !host.docker {
            checks.push(PlanCheck::blocker(
                format!("Docker indisponível em {}", host.name),
                format!("O agente da {role} não alcança a Docker Engine."),
            ));
        }
    }
    if target.online && target.docker && !target.compose {
        checks.push(PlanCheck::blocker(
            format!("docker compose indisponível em {}", target.name),
            "O destino sobe o projeto com o plugin compose: instale-o no host do agente.",
        ));
    }
    checks
        .iter()
        .all(|check| check.level != CheckLevel::Blocker)
}

fn permissions(input: &PlanInput<'_>, checks: &mut Vec<PlanCheck>) {
    let target = &input.target.host;
    let carried = carries_images(input);
    let has_volumes = !input.spec.volumes.is_empty();
    let rsync = input.rsync();
    let wanted = [
        (
            input.source,
            "a origem",
            Permission::Lifecycle,
            "parar e religar os containers dela",
            true,
        ),
        (
            input.source,
            "a origem",
            Permission::VolumeExport,
            "entregar o conteúdo dos volumes",
            has_volumes && !rsync,
        ),
        (
            input.source,
            "a origem",
            Permission::Migrate,
            if rsync {
                "rodar o rsync dos volumes"
            } else {
                "entregar as imagens que só existem nela"
            },
            carried || rsync,
        ),
        (
            input.source,
            "a origem",
            Permission::Deploy,
            "receber a imagem do rsync",
            rsync,
        ),
        (
            target,
            "o destino",
            Permission::Deploy,
            "gravar o projeto e subi-lo",
            true,
        ),
        (
            target,
            "o destino",
            Permission::Migrate,
            "gravar os volumes",
            has_volumes,
        ),
        (
            target,
            "o destino",
            Permission::Lifecycle,
            "desfazer a migração se for preciso",
            true,
        ),
    ];
    let mut missing = false;
    for (host, role, permission, why, needed) in wanted {
        if needed {
            if let Some(check) = permission_check(host, role, permission, why) {
                checks.push(check);
                missing = true;
            }
        }
    }
    if !missing {
        checks.push(PlanCheck::ok(
            "Os dois agentes liberam o que a migração usa",
        ));
    }
}

fn names(input: &PlanInput<'_>, checks: &mut Vec<PlanCheck>) {
    let same_host = input.source.key == input.target.host.key;
    if same_host && input.kind == TransferKind::Project && input.source_ref == input.target_project
    {
        checks.push(PlanCheck::blocker(
            "Origem e destino são o mesmo projeto",
            "No mesmo servidor, dê outro nome ao projeto do destino.",
        ));
    }
    if input.source_protected {
        checks.push(PlanCheck::blocker(
            "Projeto da instalação NetMonitor",
            "A central e o agente não se movem por aqui: eles derrubariam a própria migração.",
        ));
    }
    let target = input.target;
    let project_exists = target
        .containers
        .iter()
        .any(|container| container.project_name.as_deref() == Some(input.target_project))
        || target
            .readiness
            .as_ref()
            .is_some_and(|readiness| readiness.project_dir_exists);
    if project_exists {
        checks.push(PlanCheck::blocker(
            format!(
                "Já existe um projeto {} em {}",
                input.target_project, target.host.name
            ),
            "Dê outro nome ao projeto no destino, ou remova o que está lá antes.",
        ));
    }
    if let Some(issue) = target
        .readiness
        .as_ref()
        .and_then(|readiness| readiness.stacks_dir_issue.clone())
    {
        checks.push(PlanCheck::blocker(
            format!("A raiz das stacks de {} não está pronta", target.host.name),
            issue,
        ));
    }
    let taken: BTreeSet<String> = target
        .containers
        .iter()
        .flat_map(|container| container.names.iter())
        .map(|name| name.trim_start_matches('/').to_string())
        .collect();
    for service in &input.compose.services {
        if let Some(name) = service
            .container_name
            .as_ref()
            .filter(|name| taken.contains(*name))
        {
            checks.push(PlanCheck::blocker(
                format!("Já há um container {name} em {}", target.host.name),
                format!(
                    "Troque o container_name do serviço {} no compose, ou remova-o.",
                    service.name
                ),
            ));
        }
    }
}

fn port_label(port: &HostPort) -> String {
    let protocol = if port.protocol == "tcp" {
        String::new()
    } else {
        format!("/{}", port.protocol)
    };
    match &port.ip {
        Some(ip) => format!("{ip}:{}{protocol}", port.port),
        None => format!("{}{protocol}", port.port),
    }
}

fn ports(input: &PlanInput<'_>, checks: &mut Vec<PlanCheck>) {
    let target = input.target;
    let mut conflicts = Vec::new();
    for service in &input.compose.services {
        for port in &service.ports {
            let holder = target.containers.iter().find(|container| {
                container.project_name.as_deref() != Some(input.target_project)
                    && container.ports.iter().any(|used| {
                        used.public_port == Some(port.port)
                            && used.protocol.eq_ignore_ascii_case(&port.protocol)
                    })
            });
            if let Some(holder) = holder {
                let name = holder
                    .names
                    .first()
                    .map_or(holder.id.as_str(), |name| name.trim_start_matches('/'));
                conflicts.push(format!(
                    "{} (serviço {}) já é usada por {name}",
                    port_label(port),
                    service.name
                ));
            }
        }
    }
    if conflicts.is_empty() {
        let published: usize = input
            .compose
            .services
            .iter()
            .map(|service| service.ports.len())
            .sum();
        if published > 0 {
            checks.push(PlanCheck::ok(format!(
                "{published} porta(s) livre(s) em {}",
                target.host.name
            )));
        }
    } else {
        checks.push(PlanCheck::blocker(
            format!("Porta ocupada em {}", target.host.name),
            format!(
                "{}. Troque a porta do host no compose (o lado esquerdo de \"8080:80\").",
                conflicts.join("; ")
            ),
        ));
    }
}

/// O volume do destino é o que o compose **final** monta: o operador pode ter
/// posto um `name:` ou trocado `external:` no assistente. Copiar para o nome
/// antigo deixaria o destino subir com um volume vazio.
pub fn retarget(copies: &mut [VolumeCopy], compose: &ComposeSummary, project: &str) {
    for copy in copies {
        let Some(volume) = compose.volumes.iter().find(|v| v.key == copy.key) else {
            continue;
        };
        copy.target = ComposeSummary::volume_name(project, volume);
        if volume.external {
            copy.labels.clear();
        } else {
            copy.labels
                .insert(PROJECT_LABEL.to_string(), project.to_string());
            copy.labels
                .insert(VOLUME_LABEL.to_string(), volume.key.clone());
        }
    }
}

/// Mover para a origem, e um container `--rm` some ao parar: sem ele não há o
/// que devolver se a migração falhar.
#[must_use]
pub fn auto_remove_check(containers: &[Value]) -> Option<PlanCheck> {
    let names: Vec<&str> = containers
        .iter()
        .filter(|inspect| refuse_auto_remove(inspect).is_err())
        .map(|inspect| {
            inspect
                .get("Name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim_start_matches('/')
        })
        .collect();
    (!names.is_empty()).then(|| {
        PlanCheck::blocker(
            "A origem tem container com remoção automática (--rm)",
            format!(
                "{}: ao parar, a Engine apaga o container e não há como voltar atrás. Recrie-o \
                 sem --rm, ou use Clonar.",
                names.join(", ")
            ),
        )
    })
}

/// Nome que o Docker aceita. `${VAR}` no compose cai aqui: a central não sabe
/// o que o `.env` do destino vai pôr no lugar.
fn valid_volume_name(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

fn volumes(input: &PlanInput<'_>, checks: &mut Vec<PlanCheck>) {
    let target = input.target;
    let declared: BTreeSet<String> = input
        .compose
        .volumes
        .iter()
        .map(|volume| volume.key.clone())
        .collect();
    let mut existing = Vec::new();
    let mut targets = BTreeSet::new();
    for copy in &input.spec.volumes {
        if !declared.contains(&copy.key) {
            checks.push(PlanCheck::warning(
                format!("O volume {} não será copiado", copy.source),
                format!(
                    "O compose editado não declara mais \"{}\" em volumes:.",
                    copy.key
                ),
            ));
            continue;
        }
        if !valid_volume_name(&copy.target) {
            checks.push(PlanCheck::blocker(
                format!("O nome do volume {} não dá para resolver", copy.key),
                format!(
                    "O compose pede \"{}\": escreva o nome final, sem variável, para a migração \
                     copiar os dados para o volume certo.",
                    copy.target
                ),
            ));
            continue;
        }
        if !targets.insert(copy.target.clone()) {
            checks.push(PlanCheck::blocker(
                format!("Dois volumes com o mesmo nome: {}", copy.target),
                "Cada volume da origem precisa de um nome próprio no destino (o `name:` em \
                 volumes:).",
            ));
            continue;
        }
        if target.volumes.contains(&copy.target) {
            existing.push(copy.target.clone());
        }
    }
    if !existing.is_empty() {
        checks.push(PlanCheck::blocker(
            format!("Volume já existe em {}", target.host.name),
            format!(
                "{}: a migração nunca grava por cima de dados. Dê outro nome ao projeto (ou ao \
                 volume, se o compose o declara com `name:`), ou remova-o no destino.",
                existing.join(", ")
            ),
        ));
    }
    let count = input.spec.volumes.len();
    if count > 0 && existing.is_empty() {
        let sizes: Vec<u64> = input
            .spec
            .volumes
            .iter()
            .filter_map(|copy| copy.size_bytes)
            .collect();
        let total: u64 = sizes.iter().sum();
        let measured = sizes.len() == count;
        let size = if sizes.is_empty() {
            String::new()
        } else {
            format!(
                " · {}{}",
                if measured { "" } else { "mais de " },
                human_bytes(total)
            )
        };
        let free_bytes = target
            .readiness
            .as_ref()
            .and_then(|readiness| readiness.free_bytes);
        let free = free_bytes
            .map(|bytes| format!(" · {} livres no destino", human_bytes(bytes)))
            .unwrap_or_default();
        let how = if input.rsync() {
            "pelo rsync, conferidos arquivo a arquivo"
        } else {
            "conferidos por SHA-256"
        };
        checks.push(PlanCheck::ok(format!(
            "{count} volume(s) a copiar{size}, {how}{free}"
        )));
        if let Some(free) = free_bytes.filter(|free| total > 0 && total > free / 10 * 9) {
            checks.push(PlanCheck::warning(
                "Pode faltar espaço no destino",
                format!(
                    "Os volumes somam {} e o destino tem {} livres. Libere espaço antes, ou a \
                     cópia para no meio (e a origem volta).",
                    human_bytes(total),
                    human_bytes(free)
                ),
            ));
        }
    }
    for service in &input.compose.services {
        for bind in &service.binds {
            if bind == "/var/run/docker.sock" {
                continue;
            }
            checks.push(PlanCheck::warning(
                format!("A pasta {bind} não é copiada"),
                format!(
                    "O serviço {} monta {bind} do host. Só volumes viajam: crie essa pasta no \
                     destino, ou troque por um volume nomeado no compose.",
                    service.name
                ),
            ));
        }
    }
}

/// Alguma imagem vai da origem pela central? No mesmo servidor, não: elas já
/// estão lá.
fn carries_images(input: &PlanInput<'_>) -> bool {
    input.source.key != input.target.host.key && input.spec.images.iter().any(|image| image.carry)
}

fn images(input: &PlanInput<'_>, checks: &mut Vec<PlanCheck>) {
    if input.source.key == input.target.host.key {
        checks.push(PlanCheck::ok(
            "Imagens: as mesmas da origem, já no servidor",
        ));
        return;
    }
    let carried = input.spec.images.iter().filter(|image| image.carry).count();
    let pulled = input.spec.images.len() - carried;
    let mut parts = Vec::new();
    if pulled > 0 {
        parts.push(format!("{pulled} do registry, pelo digest exato"));
    }
    if carried > 0 {
        parts.push(format!("{carried} levada(s) da origem pela central"));
    }
    if !parts.is_empty() {
        checks.push(PlanCheck::ok(format!("Imagens: {}", parts.join(", "))));
    }
    let source_arch = input.source.architecture.as_deref();
    let target_arch = input.target.host.architecture.as_deref();
    if let (Some(source), Some(target)) = (source_arch, target_arch) {
        if source != target {
            let detail = format!(
                "A origem é {source} e o destino é {target}: imagens de uma arquitetura não \
                 rodam na outra."
            );
            if carried > 0 {
                checks.push(PlanCheck::blocker("Arquiteturas diferentes", detail));
            } else {
                checks.push(PlanCheck::warning(
                    "Arquiteturas diferentes",
                    format!("{detail} As do registry só sobem se forem multi-arquitetura."),
                ));
            }
        }
    }
}

fn host_dependencies(input: &PlanInput<'_>, checks: &mut Vec<PlanCheck>) {
    for service in &input.compose.services {
        if service.privileged || service.devices {
            checks.push(PlanCheck::warning(
                format!("O serviço {} depende do hardware do host", service.name),
                "Ele roda privilegiado ou com dispositivos do host: confira se o destino tem o \
                 mesmo hardware.",
            ));
        }
        if let Some(mode) = service.network_mode.as_deref() {
            if mode == "host" {
                checks.push(PlanCheck::warning(
                    format!("O serviço {} usa a rede do host", service.name),
                    "As portas dele são as do servidor de destino: confira se estão livres.",
                ));
            } else if mode.starts_with("container:") {
                checks.push(PlanCheck::blocker(
                    format!("O serviço {} usa a rede de outro container", service.name),
                    "Ele depende de um container que não faz parte da migração: ajuste o \
                     network_mode no compose.",
                ));
            }
        }
    }
    let missing: Vec<&str> = input
        .spec
        .networks
        .iter()
        .filter(|network| !input.target.networks.contains(&network.name))
        .map(|network| network.name.as_str())
        .collect();
    if !missing.is_empty() {
        checks.push(PlanCheck::ok(format!(
            "Rede(s) {} será(ão) criada(s) no destino",
            missing.join(", ")
        )));
    }
}

/// A imagem do `rsync` vem da central, uma por arquitetura: ela precisa
/// existir para a arquitetura de cada host.
fn rsync(input: &PlanInput<'_>, checks: &mut Vec<PlanCheck>) {
    if !input.rsync() {
        return;
    }
    if let Some(issue) = &input.rsync_issue {
        checks.push(PlanCheck::blocker(
            "A imagem do rsync não está na central",
            format!("{issue}. Use a cópia direta, ou atualize a central."),
        ));
    }
}

fn consistency(input: &PlanInput<'_>, checks: &mut Vec<PlanCheck>) {
    let databases: Vec<&str> = input
        .spec
        .images
        .iter()
        .filter(|image| is_database_image(&image.reference))
        .map(|image| image.reference.as_str())
        .collect();
    match input.mode {
        TransferMode::Move => {
            if input.rsync() {
                checks.push(PlanCheck::ok(
                    "Cópia quente com a origem no ar; ela só para durante a diferença final",
                ));
            } else if !input.spec.volumes.is_empty() {
                checks.push(PlanCheck::ok(
                    "A origem para antes da cópia dos volumes: os dados chegam consistentes",
                ));
            }
        }
        TransferMode::Clone => {
            if !databases.is_empty() && !input.spec.volumes.is_empty() {
                checks.push(PlanCheck::warning(
                    "Banco copiado com a origem no ar",
                    format!(
                        "{} grava enquanto o volume é copiado: a cópia pode sair corrompida. Para \
                         um banco, prefira Mover.",
                        databases.join(", ")
                    ),
                ));
            }
        }
    }
}

/// A conferência inteira, na ordem em que a tela mostra.
#[must_use]
pub fn checks(input: &PlanInput<'_>) -> Vec<PlanCheck> {
    let mut checks = Vec::new();
    if !availability(input, &mut checks) {
        return checks;
    }
    permissions(input, &mut checks);
    names(input, &mut checks);
    ports(input, &mut checks);
    volumes(input, &mut checks);
    images(input, &mut checks);
    host_dependencies(input, &mut checks);
    rsync(input, &mut checks);
    consistency(input, &mut checks);
    order(&mut checks);
    checks
}

/// Bloqueios primeiro, depois avisos, depois o que está certo.
pub fn order(checks: &mut [PlanCheck]) {
    checks.sort_by_key(|check| match check.level {
        CheckLevel::Blocker => 0,
        CheckLevel::Warning => 1,
        CheckLevel::Ok => 2,
    });
}

/// Algum bloqueio impede começar.
#[must_use]
pub fn blocked(checks: &[PlanCheck]) -> bool {
    checks
        .iter()
        .any(|check| check.level == CheckLevel::Blocker)
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, HashMap};

    use agent_protocol::docker::views::DockerContainerPort;

    use super::super::{compose_file, ImageCopy};
    use super::*;

    fn host(key: &str, name: &str) -> HostFacts {
        HostFacts {
            key: key.into(),
            name: name.into(),
            online: true,
            docker: true,
            compose: true,
            policy: Permission::ALL.to_vec(),
            architecture: Some("x86_64".into()),
        }
    }

    fn spec() -> TransferSpec {
        TransferSpec {
            services: vec!["db".into(), "web".into()],
            volumes: vec![VolumeCopy {
                key: "pgdata".into(),
                source: "sgc_pgdata".into(),
                target: "novo_pgdata".into(),
                labels: BTreeMap::new(),
                services: vec!["db".into()],
                size_bytes: Some(2_000_000_000),
                copied: None,
            }],
            images: vec![
                ImageCopy {
                    reference: "postgres:16".into(),
                    pinned: Some("postgres:16@sha256:1".into()),
                    carry: false,
                    services: vec!["db".into()],
                },
                ImageCopy {
                    reference: "web:latest".into(),
                    pinned: None,
                    carry: true,
                    services: vec!["web".into()],
                },
            ],
            ..TransferSpec::default()
        }
    }

    const COMPOSE: &str = "services:\n  db:\n    image: postgres:16\n    volumes: [\"pgdata:/data\", \"/srv/x:/x\"]\n  web:\n    image: web:latest\n    container_name: web\n    ports: [\"8080:80\"]\nvolumes:\n  pgdata: {}\n";

    fn run(
        mode: TransferMode,
        source: &HostFacts,
        target: &TargetFacts,
        compose: &str,
    ) -> Vec<PlanCheck> {
        let compose = compose_file::parse(compose).expect("compose");
        checks(&PlanInput {
            kind: TransferKind::Project,
            mode,
            source,
            target,
            source_ref: "sgc",
            target_project: "novo",
            compose: &compose,
            spec: &spec(),
            source_protected: false,
            copy_method: CopyMethod::Direct,
            rsync_issue: None,
        })
    }

    fn titles(checks: &[PlanCheck], level: CheckLevel) -> Vec<String> {
        checks
            .iter()
            .filter(|check| check.level == level)
            .map(|check| check.title.clone())
            .collect()
    }

    #[test]
    fn destino_limpo_so_tem_avisos_do_que_nao_viaja() {
        let target = TargetFacts {
            host: host("agent-2", "vps-nova"),
            ..TargetFacts::default()
        };
        let checks = run(
            TransferMode::Move,
            &host("agent-1", "vps-antiga"),
            &target,
            COMPOSE,
        );
        assert!(!blocked(&checks), "{checks:#?}");
        assert_eq!(
            titles(&checks, CheckLevel::Warning),
            vec!["A pasta /srv/x não é copiada"]
        );
    }

    #[test]
    fn conflitos_no_destino_bloqueiam_com_o_que_fazer() {
        let mut target = TargetFacts {
            host: host("agent-2", "vps-nova"),
            ..TargetFacts::default()
        };
        target.volumes.insert("novo_pgdata".into());
        target.containers.push(DockerContainerSummary {
            id: "x".into(),
            names: vec!["/web".into()],
            image: "nginx".into(),
            image_id: String::new(),
            state: "running".into(),
            status: String::new(),
            labels: HashMap::new(),
            ports: vec![DockerContainerPort {
                ip: None,
                private_port: 80,
                public_port: Some(8080),
                protocol: "tcp".into(),
            }],
            created: 0,
            project_name: Some("outro".into()),
            protected: false,
        });
        let checks = run(
            TransferMode::Move,
            &host("agent-1", "vps-antiga"),
            &target,
            COMPOSE,
        );
        let blockers = titles(&checks, CheckLevel::Blocker);
        assert!(blockers.contains(&"Já há um container web em vps-nova".to_string()));
        assert!(blockers.contains(&"Porta ocupada em vps-nova".to_string()));
        assert!(blockers.contains(&"Volume já existe em vps-nova".to_string()));
        assert_eq!(checks[0].level, CheckLevel::Blocker, "bloqueios primeiro");
    }

    #[test]
    fn volume_vai_para_o_nome_do_compose_final() {
        let target_of = |volumes: &str| {
            let compose = format!("services:\n  db:\n    image: x\nvolumes:\n{volumes}");
            let mut copies = spec().volumes;
            retarget(&mut copies, &compose_file::parse(&compose).unwrap(), "novo");
            copies.remove(0)
        };
        assert_eq!(target_of("  pgdata: {}\n").target, "novo_pgdata");
        let named = target_of("  pgdata:\n    name: dados\n");
        assert_eq!(named.target, "dados");
        assert_eq!(
            named.labels.get(VOLUME_LABEL).map(String::as_str),
            Some("pgdata")
        );
        let external = target_of("  pgdata:\n    external: true\n");
        assert_eq!(external.target, "pgdata");
        assert!(external.labels.is_empty());
        assert_eq!(
            target_of("  pgdata:\n    external:\n      name: antigo\n").target,
            "antigo"
        );
        let variable = target_of("  pgdata:\n    name: ${NOME}\n");
        assert!(!valid_volume_name(&variable.target));
    }

    #[test]
    fn container_com_rm_bloqueia_mover() {
        let inspect =
            |auto| serde_json::json!({ "Name": "/job", "HostConfig": { "AutoRemove": auto } });
        assert!(auto_remove_check(&[inspect(false)]).is_none());
        let check = auto_remove_check(&[inspect(false), inspect(true)]).expect("bloqueio");
        assert_eq!(check.level, CheckLevel::Blocker);
    }

    #[test]
    fn permissao_faltando_diz_onde_liberar() {
        let mut source = host("agent-1", "vps-antiga");
        source.policy = vec![Permission::Read, Permission::Lifecycle];
        let target = TargetFacts {
            host: host("agent-2", "vps-nova"),
            ..TargetFacts::default()
        };
        let checks = run(TransferMode::Move, &source, &target, COMPOSE);
        let blockers = titles(&checks, CheckLevel::Blocker);
        assert!(blockers.contains(&"Libere 'volume_export' no agente de vps-antiga".to_string()));
        assert!(blockers.contains(&"Libere 'migrate' no agente de vps-antiga".to_string()));
        let detail = checks[0].detail.clone().unwrap_or_default();
        assert!(detail.contains("AGENT_ALLOW"), "{detail}");
    }

    #[test]
    fn clone_de_banco_avisa_e_arquitetura_de_imagem_levada_bloqueia() {
        let mut target = TargetFacts {
            host: host("agent-2", "pi"),
            ..TargetFacts::default()
        };
        target.host.architecture = Some("aarch64".into());
        let checks = run(
            TransferMode::Clone,
            &host("agent-1", "vps"),
            &target,
            COMPOSE,
        );
        assert!(titles(&checks, CheckLevel::Warning)
            .contains(&"Banco copiado com a origem no ar".to_string()));
        assert!(
            titles(&checks, CheckLevel::Blocker).contains(&"Arquiteturas diferentes".to_string())
        );
    }

    #[test]
    fn destino_fora_do_ar_para_a_conferencia_ali() {
        let mut target = TargetFacts {
            host: host("agent-2", "vps-nova"),
            ..TargetFacts::default()
        };
        target.host.online = false;
        let checks = run(TransferMode::Move, &host("agent-1", "a"), &target, COMPOSE);
        assert_eq!(checks.len(), 1);
        assert!(blocked(&checks));
    }

    #[test]
    fn rsync_exige_a_imagem_da_arquitetura_de_cada_host() {
        let source = host("agent-1", "vps");
        let target = TargetFacts {
            host: host("agent-2", "pi"),
            ..TargetFacts::default()
        };
        let compose = compose_file::parse(COMPOSE).expect("compose");
        let run = |issue: Option<String>| {
            checks(&PlanInput {
                kind: TransferKind::Project,
                mode: TransferMode::Move,
                source: &source,
                target: &target,
                source_ref: "sgc",
                target_project: "novo",
                compose: &compose,
                spec: &spec(),
                source_protected: false,
                copy_method: CopyMethod::Rsync,
                rsync_issue: issue,
            })
        };
        let ok = run(None);
        assert!(
            titles(&ok, CheckLevel::Ok)
                .iter()
                .any(|title| title.contains("pelo rsync")),
            "{ok:#?}"
        );
        let missing = run(Some("pi é riscv64".into()));
        assert!(titles(&missing, CheckLevel::Blocker)
            .contains(&"A imagem do rsync não está na central".to_string()));
    }

    #[test]
    fn mesmo_projeto_no_mesmo_host_e_recusado() {
        let source = host("agent-1", "vps");
        let target = TargetFacts {
            host: host("agent-1", "vps"),
            ..TargetFacts::default()
        };
        let compose = compose_file::parse(COMPOSE).expect("compose");
        let checks = checks(&PlanInput {
            kind: TransferKind::Project,
            mode: TransferMode::Clone,
            source: &source,
            target: &target,
            source_ref: "sgc",
            target_project: "sgc",
            compose: &compose,
            spec: &spec(),
            source_protected: true,
            copy_method: CopyMethod::Direct,
            rsync_issue: None,
        });
        let blockers = titles(&checks, CheckLevel::Blocker);
        assert!(blockers.contains(&"Origem e destino são o mesmo projeto".to_string()));
        assert!(blockers.contains(&"Projeto da instalação NetMonitor".to_string()));
    }
}
