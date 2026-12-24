//! A vez de um projeto neste agente: uma operação por projeto de cada vez, entre
//! tudo que cria, recria ou liga container dele (deploy, compose, atualização de
//! imagem) ou mexe na pasta (limpeza de resíduo).
//!
//! É também a resposta à central: ela pode ter perdido a conexão ou reiniciado
//! no meio, e só o agente sabe se ainda há um `up` criando containers ou um
//! auxiliar apagando arquivos ([`current`]).

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, LazyLock, Mutex},
    time::Duration,
};

use agent_protocol::docker::projects::ProjectOperation;

/// O que ocupa um projeto, em palavras.
#[must_use]
pub fn busy_text(project: &str, operation: ProjectOperation) -> String {
    match operation {
        ProjectOperation::Deploy => format!("O agente ainda sobe o projeto {project}"),
        ProjectOperation::Prune => format!("O resíduo do projeto {project} está sendo limpo"),
        ProjectOperation::Update => {
            format!("Um container do projeto {project} está recebendo uma imagem nova")
        }
        ProjectOperation::Compose => {
            format!("O projeto {project} está executando um comando do Compose")
        }
    }
}

struct Entry {
    lock: Arc<tokio::sync::Mutex<()>>,
    /// O que quem tem a vez faz (ou, na espera, o que vai fazer).
    operation: ProjectOperation,
}

static PROJECTS: LazyLock<Mutex<HashMap<String, Entry>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn projects() -> std::sync::MutexGuard<'static, HashMap<String, Entry>> {
    PROJECTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Enquanto existe, o projeto é de quem a tem. Ao sair, quem foi o último a
/// usar a trava a tira do mapa — senão cada projeto ficaria nele para sempre.
pub(crate) struct ProjectTurn {
    project: String,
    guard: Option<tokio::sync::OwnedMutexGuard<()>>,
}

impl ProjectTurn {
    /// Espera a vez.
    pub(crate) async fn acquire(project: &str, operation: ProjectOperation) -> Self {
        // Nasce antes da espera: quem desiste dela também limpa o mapa.
        let mut turn = Self {
            project: project.to_string(),
            guard: None,
        };
        let lock = projects()
            .entry(project.to_string())
            .or_insert_with(|| Entry {
                lock: Arc::default(),
                operation,
            })
            .lock
            .clone();
        turn.guard = Some(lock.lock_owned().await);
        if let Some(entry) = projects().get_mut(project) {
            entry.operation = operation;
        }
        turn
    }

    /// A vez, só se o projeto está livre; senão, o que ele está fazendo.
    pub(crate) fn try_acquire(
        project: &str,
        operation: ProjectOperation,
    ) -> Result<Self, ProjectOperation> {
        let mut projects = projects();
        if let Some(entry) = projects.get(project) {
            return Err(entry.operation);
        }
        let lock = Arc::new(tokio::sync::Mutex::new(()));
        let guard = lock.clone().try_lock_owned().map_err(|_| operation)?;
        projects.insert(project.to_string(), Entry { lock, operation });
        Ok(Self {
            project: project.to_string(),
            guard: Some(guard),
        })
    }
}

impl Drop for ProjectTurn {
    fn drop(&mut self) {
        // Solta a vez (e a cópia do `Arc` que o guarda segura) antes de contar.
        drop(self.guard.take());
        let mut projects = projects();
        // Clonar do mapa só acontece sob este mesmo mutex: contagem 1 é só o
        // mapa, ninguém esperando nem prestes a esperar.
        if projects
            .get(&self.project)
            .is_some_and(|entry| Arc::strong_count(&entry.lock) == 1)
        {
            projects.remove(&self.project);
        }
    }
}

/// O que este agente está fazendo com o projeto agora, contando o que o processo
/// anterior deixou rodando.
#[must_use]
pub(crate) fn current(project: &str) -> Option<ProjectOperation> {
    let known = projects().get(project).map(|entry| entry.operation);
    known.or_else(|| {
        inherited()
            .as_ref()
            .is_some_and(|left| left.unknown || left.projects.contains(project))
            .then_some(ProjectOperation::Deploy)
    })
}

/// Ninguém tem a vez de nenhum projeto?
#[must_use]
pub(crate) fn idle() -> bool {
    projects().is_empty()
}

/// O que ficou rodando do processo anterior deste agente.
#[derive(Debug, Default, PartialEq, Eq)]
struct Inherited {
    /// Um filho vivo que não é um compose reconhecível: vale para todo projeto.
    unknown: bool,
    projects: HashSet<String>,
}

static INHERITED: Mutex<Option<Inherited>> = Mutex::new(None);
const INHERITED_LOOK: Duration = Duration::from_secs(2);

fn inherited() -> std::sync::MutexGuard<'static, Option<Inherited>> {
    INHERITED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Na partida, um comando vivo só pode ter vindo do binário anterior: a
/// autoatualização troca o programa sem trocar o processo, e um `docker compose
/// up` que ele deixou segue criando containers sem ninguém daqui saber.
pub(crate) fn watch_inherited() {
    let Some(left) = look_for_inherited() else {
        return;
    };
    tracing::warn!(
        ?left,
        "um comando do agente anterior ainda está rodando: esperando ele terminar"
    );
    *inherited() = Some(left);
    tokio::spawn(async {
        loop {
            tokio::time::sleep(INHERITED_LOOK).await;
            // Um compose que este processo abriu depois tem a vez dele, e não
            // pode manter a herança viva: só sai do conjunto, nunca entra.
            let now = look_for_inherited().unwrap_or_default();
            let mut left = inherited();
            let Some(known) = left.as_mut() else { return };
            known
                .projects
                .retain(|project| now.projects.contains(project));
            known.unknown &= now.unknown;
            if *known == Inherited::default() {
                *left = None;
                return;
            }
        }
    });
}

/// Varre o `/proc` atrás de filhos deste processo e de qualquer `docker compose`
/// com a forma dos nossos: se o `docker` morreu, o plugin dele é adotado pelo
/// PID 1 e não é mais filho daqui. Fora do Linux não há `/proc`, e não há
/// autoatualização.
fn look_for_inherited() -> Option<Inherited> {
    let own = std::process::id();
    let mut left = Inherited::default();
    for entry in std::fs::read_dir("/proc").ok()?.flatten() {
        let name = entry.file_name();
        if !name.to_string_lossy().bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        let command = std::fs::read(entry.path().join("cmdline")).unwrap_or_default();
        match compose_project(&command) {
            Some(project) => {
                left.projects.insert(project);
            }
            None => left.unknown |= is_live_child(&stat, own),
        }
    }
    (left != Inherited::default()).then_some(left)
}

/// O projeto de um `docker compose` como este agente o chama (`compose
/// --project-name x --project-directory …`), no CLI ou no plugin. Um compose que
/// alguém rodou à mão não passa as duas opções por extenso.
fn compose_project(command: &[u8]) -> Option<String> {
    let args: Vec<String> = command
        .split(|byte| *byte == 0)
        .map(|arg| String::from_utf8_lossy(arg).into_owned())
        .collect();
    let program = args.first()?.rsplit('/').next()?;
    if !matches!(program, "docker" | "docker-compose") || !args.iter().any(|arg| arg == "compose") {
        return None;
    }
    args.iter().position(|arg| arg == "--project-directory")?;
    let at = args.iter().position(|arg| arg == "--project-name")?;
    args.get(at + 1).cloned()
}

/// `pid (nome) estado ppid …`: o nome pode ter espaço e parêntese, por isso a
/// leitura começa depois do último `)`. Zumbi (`Z`) já terminou.
fn is_live_child(stat: &str, parent: u32) -> bool {
    let Some((_, rest)) = stat.rsplit_once(')') else {
        return false;
    };
    let mut fields = rest.split_whitespace();
    let state = fields.next();
    let ppid = fields.next().and_then(|raw| raw.parse::<u32>().ok());
    !matches!(state, None | Some("Z" | "X")) && ppid == Some(parent)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_trava_do_projeto_sai_do_mapa_quando_ninguem_mais_a_usa() {
        let project = "teste-trava-poda";
        let first = ProjectTurn::acquire(project, ProjectOperation::Deploy).await;
        assert_eq!(current(project), Some(ProjectOperation::Deploy));
        let waiting =
            tokio::spawn(
                async move { ProjectTurn::acquire(project, ProjectOperation::Deploy).await },
            );
        tokio::task::yield_now().await;
        drop(first);
        let second = waiting.await.expect("a segunda vez chega");
        assert!(
            current(project).is_some(),
            "quem ainda segura mantém a trava"
        );
        drop(second);
        assert_eq!(current(project), None, "a trava ficou no mapa");
    }

    #[tokio::test]
    async fn quem_desiste_da_espera_nao_deixa_o_projeto_preso() {
        let project = "teste-trava-desistencia";
        let first = ProjectTurn::acquire(project, ProjectOperation::Deploy).await;
        let waiting =
            tokio::spawn(
                async move { ProjectTurn::acquire(project, ProjectOperation::Update).await },
            );
        tokio::time::sleep(Duration::from_millis(20)).await;
        drop(first);
        // Largada antes de rodar com a vez.
        waiting.abort();
        let _ = waiting.await;
        assert_eq!(current(project), None, "a entrada ficou órfã");
    }

    #[test]
    fn filho_vivo_e_lido_do_proc() {
        assert!(is_live_child("42 (docker) S 7 42 42 0", 7));
        assert!(is_live_child("42 (nome ) (estranho) R 7 1", 7));
        assert!(!is_live_child("42 (docker) Z 7 42", 7), "já terminou");
        assert!(!is_live_child("42 (docker) S 8 42", 7), "filho de outro");
        assert!(!is_live_child("lixo", 7));
    }

    #[test]
    fn compose_do_agente_e_reconhecido_pela_linha_de_comando() {
        let line = |args: &[&str]| args.join("\0").into_bytes();
        let ours = [
            "compose",
            "--project-name",
            "sgc",
            "--project-directory",
            "/stacks/sgc",
            "up",
        ];
        for program in ["docker", "/usr/libexec/docker/cli-plugins/docker-compose"] {
            let mut args = vec![program];
            args.extend(ours);
            assert_eq!(compose_project(&line(&args)).as_deref(), Some("sgc"));
        }
        assert_eq!(
            compose_project(&line(&["docker", "compose", "up"])),
            None,
            "o de quem rodou à mão"
        );
        assert_eq!(compose_project(&line(&["bash", "-c", "compose"])), None);
        assert_eq!(compose_project(b""), None);
    }

    #[tokio::test]
    async fn limpeza_nao_entra_com_o_projeto_ocupado() {
        let project = "teste-trava-limpeza";
        let deploy = ProjectTurn::acquire(project, ProjectOperation::Deploy).await;
        assert_eq!(
            ProjectTurn::try_acquire(project, ProjectOperation::Prune).err(),
            Some(ProjectOperation::Deploy)
        );
        drop(deploy);
        let prune = ProjectTurn::try_acquire(project, ProjectOperation::Prune).expect("livre");
        assert_eq!(current(project), Some(ProjectOperation::Prune));
        drop(prune);
        assert_eq!(current(project), None);
    }
}
