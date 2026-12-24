//! Mover ou copiar um container ou um projeto entre servidores (ADR 026).
//!
//! ## Como as peças se encaixam
//!
//! | Peça | Responsabilidade |
//! |---|---|
//! | [`synthesis`] | o compose e o `.env` do destino, reconstruídos da Engine da origem — puro |
//! | [`compose_file`] | ler o compose (talvez editado) e fixar imagens — puro |
//! | [`plan`] | a conferência antes de agir: `ok`/`aviso`/`bloqueio` — puro |
//! | [`facts`] | o que a conferência precisa saber dos dois hosts |
//! | [`followers`] | monitores e alvo do deploy que acompanham a origem |
//! | [`relay`] | volume e imagem da origem ao destino, pela central, com SHA-256 |
//! | [`cancel`] | o pedido de cancelar uma em andamento, e o que as etapas consultam |
//! | [`runner`] | as etapas, a decisão do operador e o desfazer |
//! | [`repository`] | o registro de cada migração, com compose e `.env` cifrados |
//! | [`events`] | o andamento pelo SSE e os avisos |
//!
//! O compose do destino é **reconstruído da Engine** (`inspect` dos
//! containers, das imagens, dos volumes e das redes), não lido do disco da
//! origem: o agente em container não enxerga as pastas dos projetos do host,
//! e um container avulso (`docker run`) nem tem arquivo. Assim o container
//! avulso e o projeto inteiro passam pelo mesmo caminho — o container vira um
//! projeto de um serviço.
//!
//! O processo da API nunca toca a Engine (ADR 014): tudo vai aos agentes
//! pelos comandos fechados do protocolo 8.

pub mod ai_tools;
pub mod cancel;
pub mod compose_file;
pub mod events;
pub mod facts;
pub mod followers;
pub mod plan;
pub mod relay;
pub mod repository;
pub mod rsync_image;
pub mod runner;
pub mod synthesis;

use std::collections::BTreeMap;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use agent_protocol::{
    docker::transfers::{DiskUsage, ImageSaveRequest, VolumeImportRequest, VolumeSyncRequest},
    tunnel::TunnelStream,
};
use netmonitor_core::{
    agents::bridge::RawTunnel,
    shared::errors::{AppError, AppResult},
};

use super::DockerError;

/// As duas pontes de uma migração que fogem dos traits de sempre: o
/// `docker save` da origem e a gravação de volume do destino. Segregadas
/// (ISP): só a migração precisa delas.
#[async_trait]
pub trait TransferHost: Send + Sync {
    /// O tar de uma imagem deste host, só de ida.
    async fn open_image_save(
        &self,
        request: &ImageSaveRequest,
    ) -> Result<TunnelStream, DockerError>;

    /// A gravação de um volume: escreve-se o tar, fecha-se a escrita e lê-se
    /// o `VolumeImportReport`.
    async fn open_volume_import(
        &self,
        request: &VolumeImportRequest,
    ) -> Result<TunnelStream, DockerError>;

    /// Uma passada do `rsync`: o auxiliar ligado à ponte pela entrada e saída
    /// padrão. A ponte é crua: o fim da leitura aparece na hora, e o erro do
    /// `rsync` vem no [`RawTunnel::finish`].
    async fn open_volume_sync(&self, request: &VolumeSyncRequest)
        -> Result<RawTunnel, DockerError>;

    /// O tamanho dos volumes do host.
    async fn disk_usage(&self) -> Result<DiskUsage, DockerError>;
}

/// O que se move: um projeto compose inteiro ou um container avulso.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(
    export,
    export_to = "../../frontend/src/bindings/",
    rename = "DockerTransferKind"
)]
pub enum TransferKind {
    Project,
    Container,
}

/// Como a origem fica durante a cópia.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(
    export,
    export_to = "../../frontend/src/bindings/",
    rename = "DockerTransferMode"
)]
pub enum TransferMode {
    /// A origem para antes da cópia dos volumes: dados consistentes.
    Move,
    /// A origem segue no ar; os volumes são copiados quentes.
    Clone,
}

/// Estado de uma migração.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(
    export,
    export_to = "../../frontend/src/bindings/",
    rename = "DockerTransferStatus"
)]
pub enum TransferStatus {
    /// Conferida e marcada para um horário: no horário, a rotina do líder
    /// confere de novo e começa (ou desiste depois de 30 min e avisa).
    Scheduled,
    /// Executando as etapas.
    Running,
    /// O destino está no ar: falta o operador decidir o que fazer com a
    /// origem.
    AwaitingDecision,
    /// A origem foi derrubada, mas os containers e os volumes dela estão
    /// guardados (até o prazo ou até o operador limpar).
    SourceRetired,
    /// Terminou: a origem foi removida ou as duas ficaram no ar.
    Completed,
    /// Desfeita: o destino saiu do ar e a origem voltou.
    Undone,
    /// Falhou; a origem ficou como estava (ou voltou).
    Failed,
    /// Cancelada: o agendamento antes de começar, ou a migração no meio, com a
    /// origem de volta.
    Cancelled,
}

impl TransferStatus {
    pub const ALL: [Self; 8] = [
        Self::Scheduled,
        Self::Running,
        Self::AwaitingDecision,
        Self::SourceRetired,
        Self::Completed,
        Self::Undone,
        Self::Failed,
        Self::Cancelled,
    ];

    /// Ainda pede atenção (aparece no topo da tela e no snapshot do SSE).
    pub const ACTIVE: [Self; 4] = [
        Self::Scheduled,
        Self::Running,
        Self::AwaitingDecision,
        Self::SourceRetired,
    ];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Scheduled => "scheduled",
            Self::Running => "running",
            Self::AwaitingDecision => "awaiting_decision",
            Self::SourceRetired => "source_retired",
            Self::Completed => "completed",
            Self::Undone => "undone",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    /// Em palavras, para as mensagens.
    #[must_use]
    pub const fn describe(self) -> &'static str {
        match self {
            Self::Scheduled => "agendada",
            Self::Running => "em andamento",
            Self::AwaitingDecision => "esperando a decisão",
            Self::SourceRetired => "com a origem guardada",
            Self::Completed => "concluída",
            Self::Undone => "desfeita",
            Self::Failed => "que falhou",
            Self::Cancelled => "cancelada",
        }
    }

    /// # Errors
    ///
    /// Valor que o banco não deveria ter.
    pub fn parse(value: &str) -> AppResult<Self> {
        Self::ALL
            .into_iter()
            .find(|status| status.as_str() == value)
            .ok_or_else(|| {
                AppError::Internal(anyhow::anyhow!("estado de migração desconhecido: {value}"))
            })
    }

    #[must_use]
    pub fn is_terminal(self) -> bool {
        !Self::ACTIVE.contains(&self)
    }
}

/// A etapa em curso, para a barra de progresso.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(
    export,
    export_to = "../../frontend/src/bindings/",
    rename = "DockerTransferStage"
)]
pub enum TransferStage {
    /// Redes e imagens no destino, com a origem no ar.
    Prepare,
    /// A origem parando (modo Mover).
    StopSource,
    /// Os volumes da origem para o destino (com `rsync`, a passada quente,
    /// com a origem ainda no ar).
    CopyVolumes,
    /// A passada final do `rsync`, com a origem parada: só a diferença.
    FinalSync,
    /// O compose subindo no destino, esperando os healthchecks.
    StartTarget,
    /// O destino no ar.
    Verify,
    /// Cancelamento pedido: parando e devolvendo a origem. Gravada, nenhuma
    /// outra etapa a substitui.
    Cancelling,
}

impl TransferStage {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Prepare => "prepare",
            Self::StopSource => "stop_source",
            Self::CopyVolumes => "copy_volumes",
            Self::FinalSync => "final_sync",
            Self::StartTarget => "start_target",
            Self::Verify => "verify",
            Self::Cancelling => "cancelling",
        }
    }
}

/// Como os volumes viajam.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(
    export,
    export_to = "../../frontend/src/bindings/",
    rename = "DockerTransferCopyMethod"
)]
pub enum CopyMethod {
    /// O tar inteiro de cada volume, conferido por SHA-256.
    #[default]
    Direct,
    /// `rsync` em duas passadas (modo Mover): uma quente, com a origem no ar,
    /// e uma só da diferença, com ela parada. Parada mínima em volume grande.
    Rsync,
}

impl CopyMethod {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::Rsync => "rsync",
        }
    }

    /// Lê o valor gravado; desconhecido vira a cópia direta.
    #[must_use]
    pub fn parse(value: &str) -> Self {
        if value == "rsync" {
            Self::Rsync
        } else {
            Self::Direct
        }
    }
}

impl TransferKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Project => "project",
            Self::Container => "container",
        }
    }

    /// # Errors
    ///
    /// Valor desconhecido.
    pub fn parse(value: &str) -> AppResult<Self> {
        match value {
            "project" => Ok(Self::Project),
            "container" => Ok(Self::Container),
            other => Err(AppError::validation(format!(
                "Tipo de migração desconhecido: {other}"
            ))),
        }
    }
}

impl TransferMode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Move => "move",
            Self::Clone => "clone",
        }
    }

    /// # Errors
    ///
    /// Valor desconhecido.
    pub fn parse(value: &str) -> AppResult<Self> {
        match value {
            "move" => Ok(Self::Move),
            "clone" => Ok(Self::Clone),
            other => Err(AppError::validation(format!(
                "Modo de migração desconhecido: {other}"
            ))),
        }
    }
}

/// Um volume a copiar: o nome na origem, o nome no destino e as labels que
/// o compose do destino espera nele.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(
    export,
    export_to = "../../frontend/src/bindings/",
    rename = "DockerTransferVolume"
)]
pub struct VolumeCopy {
    /// A chave em `volumes:` do compose do destino.
    pub key: String,
    pub source: String,
    pub target: String,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    /// Os serviços que montam o volume.
    pub services: Vec<String>,
    /// O tamanho na origem, quando a Engine mediu.
    #[serde(default)]
    #[ts(type = "number | null")]
    pub size_bytes: Option<u64>,
    /// Chegou ao destino? `None` antes da cópia e nas migrações anteriores a
    /// este registro.
    #[serde(default)]
    pub copied: Option<bool>,
}

/// Uma imagem que o destino precisa.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(
    export,
    export_to = "../../frontend/src/bindings/",
    rename = "DockerTransferImage"
)]
pub struct ImageCopy {
    /// `nome:tag`, como a origem a usa.
    pub reference: String,
    /// `nome:tag@sha256:…` quando a imagem veio de um registry: o destino
    /// baixa exatamente a mesma.
    pub pinned: Option<String>,
    /// Levada da origem pela central (`ImageSave` → `ImageImport`), porque não
    /// existe em registry nenhum — ou porque o destino não conseguiu baixar.
    pub carry: bool,
    pub services: Vec<String>,
}

/// Um container da origem, com a política de reinício que ele tinha — é a
/// que volta quando a migração é desfeita.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(
    export,
    export_to = "../../frontend/src/bindings/",
    rename = "DockerTransferSourceContainer"
)]
pub struct SourceContainer {
    pub id: String,
    pub name: String,
    pub service: String,
    /// `no`, `always`, `unless-stopped`, `on-failure`.
    pub restart: String,
    /// Estava rodando quando a migração começou.
    pub running: bool,
}

/// Uma rede que o compose do destino declara como externa.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(
    export,
    export_to = "../../frontend/src/bindings/",
    rename = "DockerTransferNetwork"
)]
pub struct NetworkNeed {
    pub name: String,
    pub driver: String,
}

/// O que a migração faz, sem segredo: guardado em claro com o registro, e o
/// que a tela mostra. O compose e o `.env` vão à parte, cifrados.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(
    export,
    export_to = "../../frontend/src/bindings/",
    rename = "DockerTransferSpec"
)]
pub struct TransferSpec {
    pub services: Vec<String>,
    pub containers: Vec<SourceContainer>,
    pub volumes: Vec<VolumeCopy>,
    pub images: Vec<ImageCopy>,
    pub networks: Vec<NetworkNeed>,
    /// Monitores e alvos de deploy que esta migração levou para o destino, como
    /// eram na origem: só eles voltam ao desfazer.
    #[serde(default)]
    pub moved: followers::Followers,
    /// As redes externas que esta migração criou no destino: só elas saem se
    /// ela for desfeita no meio.
    #[serde(default)]
    pub created_networks: Vec<String>,
    /// O projeto compose do container avulso que se move: a pasta dele também
    /// não pode ser limpa no meio.
    #[serde(default)]
    pub source_project: Option<String>,
    /// A subida no destino foi pedida? Gravado antes do `up`, porque a etapa
    /// some com o cancelamento. `None`: migração anterior a este registro.
    #[serde(default)]
    pub target_started: Option<bool>,
    /// Os caminhos da stack no destino, lidos antes do `up`: a prova de que um
    /// container é desta migração.
    #[serde(default)]
    pub target_dirs: Vec<String>,
    /// Quando o `stop` de cada container da origem foi pedido, até ele
    /// responder.
    #[serde(default)]
    pub stops: BTreeMap<String, String>,
    /// Cada container do destino leva um label com o id desta migração. `false`: migração anterior a ele, que se prova pela pasta.
    #[serde(default)]
    pub labelled: bool,
    /// Quando o `up` do destino foi pedido.
    #[serde(default)]
    pub up_at: Option<String>,
    /// Um "Desfazer" está em curso.
    #[serde(default)]
    pub undoing: bool,
    /// Um "Desfazer" já tirou os containers do destino: a origem é a única cópia
    /// que pode atender.
    #[serde(default)]
    pub target_gone: bool,
    /// A origem foi religada com o destino fora do ar: os volumes dele podem ter
    /// dados mais novos e não são removidos.
    #[serde(default)]
    pub keep_volumes: bool,
    /// O que falta para encerrar uma migração que falhou ou foi cancelada.
    #[serde(default)]
    pub pending: Option<PendingReturn>,
}

/// O que a rotina ainda tenta numa migração que já parou.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(
    export,
    export_to = "../../frontend/src/bindings/",
    rename = "DockerTransferPending"
)]
pub enum PendingReturn {
    /// A origem ainda não voltou.
    SourceReturn,
    /// A origem está no ar, e os containers do destino podem estar também.
    TargetCleanup,
    /// Parte da origem sumiu e o destino chegou a subir: ele pode ser a única
    /// cópia, e só o operador sabe com qual ficar.
    SourceLost,
}

impl TransferSpec {
    /// Sem os caminhos do servidor e o registro interno: o que a tela e o SSE
    /// podem ver.
    #[must_use]
    pub fn public(mut self) -> Self {
        self.target_dirs.clear();
        self.stops.clear();
        self.up_at = None;
        self
    }
}

/// O nome do arquivo compose gravado na stack do destino.
pub const COMPOSE_FILE: &str = "compose.yml";
/// Prazo padrão da origem guardada (ADR 026 §5).
pub const DEFAULT_RETAIN_DAYS: u32 = 7;
/// O maior prazo aceito; sem prazo é "até o operador limpar".
pub const MAX_RETAIN_DAYS: u32 = 365;
/// Até quanto tempo depois do horário uma migração agendada ainda tenta
/// começar (agente fora do ar, conferência bloqueada).
pub const SCHEDULE_TOLERANCE_MINUTES: i64 = 30;
/// O agendamento mais distante aceito.
pub const MAX_SCHEDULE_DAYS: i64 = 30;

/// Imagens de banco conhecidas: copiar o volume com o banco rodando pode
/// corromper os dados.
#[must_use]
pub fn is_database_image(reference: &str) -> bool {
    const DATABASES: [&str; 12] = [
        "postgres",
        "postgis",
        "timescaledb",
        "mysql",
        "mariadb",
        "percona",
        "mongo",
        "redis",
        "valkey",
        "influxdb",
        "elasticsearch",
        "clickhouse",
    ];
    let name = reference
        .split('@')
        .next()
        .unwrap_or_default()
        .rsplit('/')
        .next()
        .unwrap_or_default();
    let repository = name.split(':').next().unwrap_or_default();
    DATABASES
        .iter()
        .any(|database| repository == *database || repository.starts_with(&format!("{database}-")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imagens_de_banco_sao_reconhecidas() {
        for reference in [
            "postgres:16",
            "docker.io/library/mariadb:11",
            "bitnami/redis:7",
            "mongo@sha256:abc",
            "postgis/postgis:16-3.4",
        ] {
            assert!(is_database_image(reference), "{reference}");
        }
        for reference in [
            "nginx:1.27",
            "ghcr.io/master/sgc-api:abc",
            "postgrest/postgrest",
        ] {
            assert!(!is_database_image(reference), "{reference}");
        }
    }

    #[test]
    fn estado_vai_e_volta_do_banco() {
        for status in TransferStatus::ALL {
            assert_eq!(TransferStatus::parse(status.as_str()).unwrap(), status);
        }
        assert!(TransferStatus::Failed.is_terminal());
        assert!(!TransferStatus::SourceRetired.is_terminal());
    }
}
