//! Protocolo do canal central ↔ agente (ADR 011).
//!
//! Tudo o que atravessa o WebSocket é um [`Envelope`] em JSON. Um pedido da
//! central (`Request`) recebe zero ou mais `Chunk` com o mesmo `id` (progresso,
//! linhas de log em follow) e termina em exatamente um `Response`. `Cancel`
//! interrompe um pedido em andamento.
//!
//! O que o agente manda por conta própria tem dois caminhos. `Event` é o que
//! só vale agora (snapshots ao vivo): perdido, o próximo o substitui.
//! `Delivery` é o que não pode se perder (rollups de métricas, resultados de
//! monitor e de varredura): fica no buffer do agente até a central
//! responder `DeliveryAck`, que ela só manda depois de gravar.
//!
//! Os dados de uma ponte de banco (`Command::DatabaseTunnel`, ADR 013) não
//! viajam em JSON: vão em quadros **binários** ([`TunnelFrame`]) com o `id` do
//! pedido, nos dois sentidos, sob uma janela de crédito. O texto continua
//! sendo o canal de controle.
//!
//! Um teste de vazão (`Command::Throughput`, ADR 015 §6) manda cada amostra
//! de 1 s num `Chunk` (`ThroughputSample` em JSON) e termina no `Response`
//! com o `ThroughputReport`. O agente só **dirige** o teste — nunca abre
//! porta para servi-lo.
//!
//! Os comandos Docker formam um **enum fechado**. Não existe "encaminhe este
//! caminho para a Engine": cada operação é declarada, tem permissão própria
//! ([`Command::permission`]) e é validada dos dois lados.

use std::{fmt, net::IpAddr};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::{
    device_io::DeviceIoCall,
    docker::{
        ci_runners::{NativeRunnerCall, RunnerStartRequest},
        images::{ImageBuildRequest, ImageImportRequest},
        projects::{ProjectPrunePlanRequest, ProjectPruneRequest},
        stacks::{RegistryAuth, StackDeployRequest},
        transfers::{ImageSaveRequest, VolumeImportRequest, VolumeSyncRequest},
        updates::ContainerUpdateRequest,
        views::{DockerInventorySnapshot, DockerLiveSnapshot},
        ComposeRequest, ContainerAction, DockerError, LogFilters,
    },
    firewall::{FirewallCall, FirewallTrafficLiveSample, FirewallTrafficRollupPayload},
    monitoring::CheckResult,
    policy::Permission,
    probes::{ProbeDiscoveryResultPayload, ProbeDiscoveryTask, ProbeTask},
    telemetry::MetricsRollup,
    throughput::ThroughputSpec,
};

/// Versão do protocolo. Muda quando um lado deixaria de entender o outro, e o
/// handshake recusa versão diferente: central e agente sobem juntos.
///
/// * **1** — texto JSON só;
/// * **2** — quadros binários de ponte ([`TunnelFrame`]) e
///   `Command::DatabaseTunnel` (ADR 013);
/// * **3** — `Command::VolumeExport`: o tar de um volume pela mesma ponte
///   (ADR 014, o Docker da central atendido pelo agente local);
/// * **4** — `Command::Throughput` e saída de `DeviceIo` em `Chunk`
///   (ADR 015 §6);
/// * **5** — `Login` do `DeviceIo` com chave privada e chave de host fixada
///   (ADR 016, acesso dedicado por chave);
/// * **6** — `DockerCall::StackDeploy` e `DockerCall::StackReadiness`, sob a
///   permissão `deploy` (ADR 021, deploy contínuo);
/// * **7** — compilação no servidor e trânsito de imagens (ADR 022/023):
///   `DockerCall::ImageBuild`/`BuilderReadiness` e `Command::ImageExport`
///   sob a permissão `build`; `Command::ImageImport` sob `deploy`; o
///   `StackDeployRequest` ganhou `pull`;
/// * **8** — mover ou copiar um projeto entre servidores (ADR 026), sob a
///   permissão `migrate`: `Command::ImageSave` (origem) e
///   `Command::VolumeImport` (destino) pela ponte; `StackDeployRequest.source`
///   virou `StackSource` (`Git` ou `Inline`); `ContainerAction` ganhou
///   `SetRestartPolicy`;
/// * **9** — `rsync` em duas passadas entre servidores (ADR 026):
///   `Command::VolumeSync` (sob `migrate`) e `DockerCall::DiskUsage` (o
///   tamanho dos volumes, sob `read`);
/// * **10** — runners do GitHub (ADR 029): `DockerCall::Runner*` sob a
///   permissão `runner`;
/// * **11** — atualização de imagens (ADR 030): `PullImage`/`UpdateContainer`
///   levam `RegistryAuth` (`X-Registry-Auth`) e `UpdateContainer` ganhou
///   `revertTo` e devolve `ContainerUpdateOutcome`;
/// * **12** — limpar o resíduo de um projeto compose (ADR 032):
///   `DockerCall::ProjectPrunePlan` e `DockerCall::ProjectPrune` sob a
///   permissão `cleanup`;
/// * **13** — confirmação de entrega (ADR 011): `Body::Delivery` e
///   `Body::DeliveryAck`; rollups e resultados de monitor e de varredura
///   só vão por aí, e o `Response` destes dois vira um aviso de fim. Traz
///   também `DockerCall::ProjectActivity`: se o agente ainda executa um
///   deploy ou uma limpeza de um projeto; e `DockerCall::StackDiscard`,
///   que apaga a pasta deixada por uma migração desfeita;
/// * **14** — runners nativos Windows (ADR 034): `Command::NativeRunner`
///   sob a permissão `runner_native`; `RunnerReadiness` traz SO, runtime,
///   ferramentas e elevação;
/// * **15** — firewall multi-servidor Debian/nftables (ADR 036):
///   `Command::Firewall { call: FirewallCall }` e `Command::SetFirewallLive`
///   sob as permissões `firewall_read` e `firewall` (ambas fora do padrão),
///   além de `AgentEvent::FirewallTrafficLive` e `FirewallTrafficRollup`.
pub const PROTOCOL_VERSION: u16 = 15;

/// Código do quadro `Close` do WebSocket com que a central recusa um agente
/// de outro protocolo (ADR 031). Fica na camada do WebSocket, fora do
/// envelope, para valer entre quaisquer duas versões: é o que o agente lê
/// para saber que precisa se atualizar. A razão do quadro leva a versão da
/// central (ex.: `"protocolo 14"`).
pub const CLOSE_OUTDATED: u16 = 4426;

/// Código do quadro `Close` do WebSocket com que a central pede a um agente
/// conectado que se atualize sob demanda (ADR 033). Também vive na camada do
/// WebSocket, fora do envelope, sem subir [`PROTOCOL_VERSION`].
pub const CLOSE_UPDATE_REQUESTED: u16 = 4427;

/// Teto de um quadro. Logs e inventários grandes são quebrados em chunks.
pub const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;

/// Um quadro do WebSocket, como os dois lados o trocam com o socket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WireFrame {
    /// Um [`Envelope`] em JSON.
    Text(String),
    /// Um [`TunnelFrame`] codificado.
    Binary(Vec<u8>),
}

/// Teto dos dados de um quadro de ponte.
pub const TUNNEL_DATA_MAX: usize = 64 * 1024;

/// O que um quadro de ponte carrega.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TunnelPayload {
    /// Bytes da conexão.
    Data(Vec<u8>),
    /// Crédito devolvido: quem recebe pode mandar mais estes bytes.
    Ack(u32),
    /// Quem mandou não vai escrever mais (meio-fechamento).
    Eof,
}

/// Quadro binário de uma ponte: `[id 16 bytes][tipo 1 byte][conteúdo]`.
///
/// Binário e não JSON: o dado de um banco atravessaria em base64, um terço
/// maior, e passaria duas vezes pelo serializador.
///
/// Dados podem ir crus ou comprimidos com zstd ([`TunnelFrame::encode_raw`] /
/// [`TunnelFrame::encode_compressed`]); quem recebe não precisa saber qual —
/// [`TunnelFrame::decode`] devolve sempre os bytes originais.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TunnelFrame {
    pub id: Uuid,
    pub payload: TunnelPayload,
}

const KIND_DATA: u8 = 0;
const KIND_ACK: u8 = 1;
const KIND_EOF: u8 = 2;
const KIND_DATA_ZSTD: u8 = 3;

/// Nível do zstd: o mais rápido. A ponte comprime em tempo real, no caminho de
/// um dump; ganhar uns pontos de taxa não vale segurar o banco.
pub const ZSTD_LEVEL: i32 = 1;

impl TunnelFrame {
    /// Lê apenas o `id` (primeiros 16 bytes) sem decodificar nem descomprimir o
    /// corpo — permite rotear quadros fora do laço principal do WebSocket.
    #[must_use]
    pub fn peek_id(bytes: &[u8]) -> Option<Uuid> {
        let header = bytes.get(..16)?;
        Uuid::from_slice(header).ok()
    }

    /// Codifica um quadro de dados cru direto da fatia, sem alocar `Vec` intermediário.
    #[must_use]
    pub fn encode_raw(id: Uuid, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(17 + data.len());
        out.extend_from_slice(id.as_bytes());
        out.push(KIND_DATA);
        out.extend_from_slice(data);
        out
    }

    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        match &self.payload {
            TunnelPayload::Data(bytes) => Self::encode_raw(self.id, bytes),
            TunnelPayload::Ack(credit) => {
                let mut out = Vec::with_capacity(21);
                out.extend_from_slice(self.id.as_bytes());
                out.push(KIND_ACK);
                out.extend_from_slice(&credit.to_be_bytes());
                out
            }
            TunnelPayload::Eof => {
                let mut out = Vec::with_capacity(17);
                out.extend_from_slice(self.id.as_bytes());
                out.push(KIND_EOF);
                out
            }
        }
    }

    /// Quadro de dados comprimido, se a compressão compensar.
    ///
    /// Devolve `None` quando o resultado não fica ao menos 10% menor — dado já
    /// cifrado (banco com TLS) ou já compactado não comprime, e mandar cru
    /// poupa o outro lado de descomprimir à toa.
    #[must_use]
    pub fn encode_compressed(id: Uuid, data: &[u8]) -> Option<Vec<u8>> {
        let mut compressor = zstd::bulk::Compressor::new(ZSTD_LEVEL).ok()?;
        Self::encode_compressed_with(id, data, &mut compressor)
    }

    /// Como [`Self::encode_compressed`], reutilizando um `Compressor` (`ZSTD_CCtx`)
    /// e escrevendo direto no buffer de saída após o cabeçalho de 17 bytes.
    #[must_use]
    pub fn encode_compressed_with(
        id: Uuid,
        data: &[u8],
        compressor: &mut zstd::bulk::Compressor<'_>,
    ) -> Option<Vec<u8>> {
        let max_packed = (data.len() * 9) / 10;
        if max_packed == 0 {
            return None;
        }
        let mut out = vec![0_u8; 17 + max_packed];
        out[..16].copy_from_slice(id.as_bytes());
        out[16] = KIND_DATA_ZSTD;
        let written = compressor.compress_to_buffer(data, &mut out[17..]).ok()?;
        out.truncate(17 + written);
        Some(out)
    }

    /// # Errors
    ///
    /// Quadro curto, tipo desconhecido, dados vazios ou acima de [`TUNNEL_DATA_MAX`] —
    /// também depois de descomprimidos — crédito zero ou compressão inválida.
    pub fn decode(bytes: &[u8]) -> Result<Self, ProtocolError> {
        let mut decompressor = zstd::bulk::Decompressor::new()
            .map_err(|error| ProtocolError::Malformed(format!("quadro de ponte: {error}")))?;
        Self::decode_with(bytes, &mut decompressor)
    }

    /// Como [`Self::decode`], reutilizando um `Decompressor` (`ZSTD_DCtx`).
    ///
    /// # Errors
    ///
    /// Ver [`Self::decode`].
    pub fn decode_with(
        bytes: &[u8],
        decompressor: &mut zstd::bulk::Decompressor<'_>,
    ) -> Result<Self, ProtocolError> {
        let malformed = |why: &str| ProtocolError::Malformed(format!("quadro de ponte {why}"));
        if bytes.len() < 17 {
            return Err(malformed("curto demais"));
        }
        let id = Uuid::from_slice(&bytes[..16]).map_err(|_| malformed("sem id"))?;
        let rest = &bytes[17..];
        let payload = match bytes[16] {
            KIND_DATA if rest.is_empty() => return Err(malformed("de dados vazio")),
            KIND_DATA if rest.len() <= TUNNEL_DATA_MAX => TunnelPayload::Data(rest.to_vec()),
            KIND_DATA => return Err(ProtocolError::FrameTooLarge),
            KIND_ACK => {
                let credit = u32::from_be_bytes(
                    rest.try_into()
                        .map_err(|_| malformed("com crédito inválido"))?,
                );
                if credit == 0 {
                    return Err(malformed("com crédito zero"));
                }
                TunnelPayload::Ack(credit)
            }
            KIND_EOF if rest.is_empty() => TunnelPayload::Eof,
            // O teto vale para o descomprimido: um quadro pequeno não pode
            // virar gigabytes do outro lado.
            KIND_DATA_ZSTD => {
                let data = decompressor
                    .decompress(rest, TUNNEL_DATA_MAX)
                    .map_err(|_| malformed("com compressão inválida ou grande demais"))?;
                if data.is_empty() {
                    return Err(malformed("de dados vazio"));
                }
                TunnelPayload::Data(data)
            }
            _ => return Err(malformed("de tipo desconhecido")),
        };
        Ok(Self { id, payload })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Envelope {
    pub v: u16,
    pub id: Uuid,
    pub body: Body,
}

impl Envelope {
    #[must_use]
    pub fn new(body: Body) -> Self {
        Self::reply(Uuid::new_v4(), body)
    }

    /// Mesma correlação de um pedido anterior.
    #[must_use]
    pub const fn reply(id: Uuid, body: Body) -> Self {
        Self {
            v: PROTOCOL_VERSION,
            id,
            body,
        }
    }

    /// # Errors
    ///
    /// Quadro acima de [`MAX_FRAME_BYTES`], versão divergente ou JSON inválido.
    pub fn decode(text: &str) -> Result<Self, ProtocolError> {
        if text.len() > MAX_FRAME_BYTES {
            return Err(ProtocolError::FrameTooLarge);
        }
        let envelope: Self = serde_json::from_str(text)
            .map_err(|error| ProtocolError::Malformed(error.to_string()))?;
        // `Hello` carrega a própria versão em `hello.protocol` e é validado pelo
        // handshake para reportar `HandshakeError::Protocol(v)` ao operador.
        if !matches!(envelope.body, Body::Hello(_)) && envelope.v != PROTOCOL_VERSION {
            return Err(ProtocolError::UnsupportedVersion(envelope.v));
        }
        Ok(envelope)
    }

    /// # Errors
    ///
    /// Quadro que passaria de [`MAX_FRAME_BYTES`].
    pub fn encode(&self) -> Result<String, ProtocolError> {
        let text = serde_json::to_string(self)
            .map_err(|error| ProtocolError::Malformed(error.to_string()))?;
        if text.len() > MAX_FRAME_BYTES {
            return Err(ProtocolError::FrameTooLarge);
        }
        Ok(text)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProtocolError {
    #[error("quadro acima do limite do protocolo")]
    FrameTooLarge,
    #[error("versão de protocolo não suportada: {0} (esperado {PROTOCOL_VERSION})")]
    UnsupportedVersion(u16),
    #[error("quadro inválido: {0}")]
    Malformed(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Body {
    Hello(Hello),
    Welcome(Welcome),
    Request {
        #[serde(rename = "deadlineMs")]
        deadline_ms: u64,
        command: Command,
    },
    Chunk {
        data: Value,
    },
    Response {
        outcome: Outcome,
    },
    Cancel,
    /// Efêmero (snapshot ao vivo): sem confirmação.
    Event {
        event: AgentEvent,
    },
    /// Um evento do buffer do agente. O `id` do envelope é a identidade do
    /// evento, a mesma em todo reenvio; `seq` cresce ao longo da conexão.
    Delivery {
        seq: u64,
        event: AgentEvent,
    },
    /// A central gravou (ou recusou de vez) toda entrega desta conexão até
    /// `seq`, inclusive: o agente pode descartá-las.
    DeliveryAck {
        seq: u64,
    },
}

/// Resultado final de um pedido.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Outcome {
    Ok { value: Value },
    Err { error: RemoteError },
}

impl From<Result<Value, RemoteError>> for Outcome {
    fn from(result: Result<Value, RemoteError>) -> Self {
        match result {
            Ok(value) => Self::Ok { value },
            Err(error) => Self::Err { error },
        }
    }
}

impl From<Outcome> for Result<Value, RemoteError> {
    fn from(outcome: Outcome) -> Self {
        match outcome {
            Outcome::Ok { value } => Ok(value),
            Outcome::Err { error } => Err(error),
        }
    }
}

/// Primeiro quadro do agente: quem ele é e o que a política local permite.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Hello {
    pub protocol: u16,
    pub agent_version: String,
    pub hostname: String,
    pub os: String,
    pub arch: String,
    pub in_container: bool,
    pub policy: Vec<Permission>,
    pub docker: Capability,
    pub compose: Capability,
}

/// Disponibilidade de um recurso no host do agente.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Capability {
    pub available: bool,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Welcome {
    pub probe_id: i64,
    pub name: String,
    /// 0 desliga os snapshots ao vivo; ver [`Command::SetLive`].
    pub live_interval_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Command {
    Docker {
        call: DockerCall,
    },
    Monitor {
        task: ProbeTask,
    },
    Discovery {
        task: ProbeDiscoveryTask,
    },
    /// Liga (> 0) ou desliga (0) os snapshots Docker ao vivo.
    SetLive {
        #[serde(rename = "intervalMs")]
        interval_ms: u64,
    },
    /// Uma operação de E/S de plugin de dispositivo (SSH exec, HTTP, Telnet)
    /// contra um equipamento da rede do agente. É uma operação unitária e
    /// fechada — o script do plugin roda na central, nunca aqui. Cada linha
    /// da saída vai num `Chunk` (texto) enquanto o comando roda; a resposta
    /// final é a completa, como sempre.
    DeviceIo {
        call: DeviceIoCall,
    },
    /// Ponte TCP até um banco da rede do agente (ADR 013). O agente só copia
    /// bytes — não fala SQL — e só alcança destinos da lista local
    /// `AGENT_DATABASE_TARGETS`. Depois do `Chunk` `{"opened": true}` os dados
    /// vão em [`TunnelFrame`]s com o id deste pedido.
    DatabaseTunnel {
        host: String,
        port: u16,
    },
    /// O tar do volume `name`, só de ida (ADR 014): os bytes vêm em
    /// [`TunnelFrame`]s com o id deste pedido, sob a mesma janela de crédito
    /// da ponte de banco, depois do `Chunk` `{"opened": true}`.
    VolumeExport {
        name: String,
    },
    /// O arquivo OCI de uma imagem que este agente compilou
    /// (`DockerCall::ImageBuild`), só de ida, pela mesma ponte da exportação
    /// de volume. O agente apaga o arquivo depois de entregue.
    ImageExport {
        artifact: Uuid,
    },
    /// Uma imagem do registry da central para o Docker deste host: a central
    /// manda o tar (`docker load`) pela ponte e fecha; o agente responde com o
    /// resultado do load antes de fechar o lado dele.
    ImageImport {
        request: ImageImportRequest,
    },
    /// O `docker save` de uma imagem deste host, só de ida, pela ponte (ADR
    /// 026): a imagem que só existe na origem de uma migração. A central a
    /// entrega ao destino pelo `ImageImport`.
    ImageSave {
        request: ImageSaveRequest,
    },
    /// Grava um volume deste host a partir de um tar (ADR 026): a central
    /// escreve o tar e fecha; o agente responde pela ponte com o
    /// `VolumeImportReport` (bytes e SHA-256) antes de fechar o lado dele.
    VolumeImport {
        request: VolumeImportRequest,
    },
    /// Uma passada do `rsync` (ADR 026): um auxiliar com o cliente (origem) ou
    /// o servidor (destino) ligado à ponte pela entrada e saída padrão. A
    /// central liga as duas pontes; o código de saída diferente de zero vira
    /// erro na ponte.
    VolumeSync {
        request: VolumeSyncRequest,
    },
    /// Teste de vazão dirigido pelo agente (cliente iperf3/btest) até
    /// `target:port`, um equipamento da rede dele (ADR 015 §6). Só rede
    /// privada e, quando houver, `AGENT_DEVICE_CIDRS`. Cada amostra de 1 s vai
    /// num `Chunk`; o `Response` leva o relatório. `Cancel` interrompe.
    Throughput {
        target: IpAddr,
        port: u16,
        spec: ThroughputSpec,
        auth: Option<ThroughputAuth>,
    },
    /// Runners nativos do GitHub Actions em Windows (ADR 034), sem container.
    NativeRunner {
        call: NativeRunnerCall,
    },
    /// Operação fechada de firewall `nftables` no host Linux (ADR 036).
    Firewall {
        call: FirewallCall,
    },
    /// Liga (`> 0`) ou desliga (`0`) o envio efêmero de amostras ao vivo de
    /// tráfego do firewall (`AgentEvent::FirewallTrafficLive`).
    SetFirewallLive {
        #[serde(rename = "intervalMs")]
        interval_ms: u64,
    },
}

/// Credencial MD5 do btest no fio. O `Debug` não mostra a senha: o comando
/// aparece em log de erro e em `tracing`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThroughputAuth {
    pub user: String,
    pub password: String,
}

impl fmt::Debug for ThroughputAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ThroughputAuth")
            .field("user", &self.user)
            .field("password", &"<oculta>")
            .finish()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "call", rename_all = "snake_case")]
pub enum DockerCall {
    Status,
    ListContainers,
    InspectContainer {
        id: String,
    },
    ContainerAction {
        id: String,
        action: ContainerAction,
    },
    Logs {
        id: String,
        filters: LogFilters,
        #[serde(rename = "maxLines")]
        max_lines: usize,
    },
    /// Stream de linhas até `Cancel`.
    FollowLogs {
        id: String,
        tail: String,
    },
    ClearLogs {
        id: String,
    },
    Metrics,
    ListVolumes,
    InspectVolume {
        name: String,
    },
    RemoveVolume {
        name: String,
        force: bool,
    },
    ListNetworks,
    InspectNetwork {
        id: String,
    },
    CreateNetwork {
        name: String,
        driver: String,
    },
    RemoveNetwork {
        id: String,
    },
    ConnectNetwork {
        network: String,
        container: String,
    },
    DisconnectNetwork {
        network: String,
        container: String,
        force: bool,
    },
    ListImages,
    InspectImage {
        id: String,
    },
    RemoveImage {
        id: String,
        force: bool,
    },
    PruneImages,
    PullImage {
        image: String,
        #[serde(default)]
        registry: Option<RegistryAuth>,
    },
    UpdateContainer {
        request: ContainerUpdateRequest,
    },
    Compose {
        request: ComposeRequest,
    },
    /// Deploy de uma stack em `AGENT_STACKS_DIR` (ADR 021). Cada etapa e cada
    /// linha de saída vão num `Chunk` (`StackChunk`); o `Response` leva o
    /// `StackDeployOutcome`.
    StackDeploy {
        request: StackDeployRequest,
    },
    /// Apaga de `AGENT_STACKS_DIR` a pasta que a migração `transfer` criou para
    /// `project` (ADR 026). O agente confere a marca dela no compose e não apaga
    /// mais nada. Responde `StackDiscardOutcome`.
    StackDiscard {
        project: String,
        transfer: i64,
    },
    /// O que falta no host para deployar `project` (só leitura).
    StackReadiness {
        project: String,
    },
    /// O que o agente está fazendo com `project` agora e onde fica a stack dele
    /// (ADR 026/032). Responde `ProjectActivity`.
    ProjectActivity {
        project: String,
    },
    /// Compila as imagens de um commit no builder dedicado (ADR 023).
    ImageBuild {
        request: ImageBuildRequest,
    },
    /// Como está o builder deste host (buildx, espaço, limites).
    BuilderReadiness,
    /// O tamanho dos volumes (`/system/df`), para a conferência de uma
    /// migração estimar a cópia (ADR 026).
    DiskUsage,
    /// Como está este host para receber runners do GitHub (ADR 029).
    RunnerReadiness {
        image: String,
    },
    /// Os containers de runner deste host.
    RunnerList,
    /// Pull (se preciso), create e start de um runner efêmero. O pull vai em
    /// `Chunk` (`RunnerChunk::Pulling`); o `Response` leva o `RunnerStarted`.
    RunnerStart {
        request: RunnerStartRequest,
    },
    /// Acompanha o log do runner até ele sair (`RunnerChunk` em `Chunk`,
    /// `RunnerExit` no `Response`). `Cancel` só para de acompanhar: o
    /// container segue, e outro `RunnerWait` retoma.
    RunnerWait {
        name: String,
    },
    /// Para e remove um runner (só container com o label de pool).
    RunnerStop {
        name: String,
    },
    /// A prévia da limpeza de um projeto compose (ADR 032): o que fica, o
    /// que sai e o que impede. Só lê, num auxiliar sem rede.
    ProjectPrunePlan {
        request: ProjectPrunePlanRequest,
    },
    /// Remove da pasta do projeto o que a prévia aprovada listou — o agente
    /// refaz a prévia e só executa se o token for o mesmo.
    ProjectPrune {
        request: ProjectPruneRequest,
    },
}

impl Command {
    /// Nome curto do pedido para o log — `monitor`, `docker.container_action`.
    /// É a etiqueta do fio (`op` e, no Docker, `call`), nunca os argumentos:
    /// não carrega id, caminho nem segredo e não faz alocação.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::Docker { call } => call.label(),
            Self::Monitor { .. } => "monitor",
            Self::Discovery { .. } => "discovery",
            Self::SetLive { .. } => "set_live",
            Self::DeviceIo { .. } => "device_io",
            Self::DatabaseTunnel { .. } => "database_tunnel",
            Self::VolumeExport { .. } => "volume_export",
            Self::ImageExport { .. } => "image_export",
            Self::ImageImport { .. } => "image_import",
            Self::ImageSave { .. } => "image_save",
            Self::VolumeImport { .. } => "volume_import",
            Self::VolumeSync { .. } => "volume_sync",
            Self::Throughput { .. } => "throughput",
            Self::NativeRunner { call } => call.label(),
            Self::Firewall { call } => call.label(),
            Self::SetFirewallLive { .. } => "set_firewall_live",
        }
    }

    /// Permissão que a política do agente precisa conceder.
    #[must_use]
    pub const fn permission(&self) -> Permission {
        match self {
            Self::Docker { call } => call.permission(),
            Self::Monitor { .. } => Permission::Monitor,
            Self::Discovery { .. } => Permission::Discovery,
            Self::SetLive { .. } => Permission::Read,
            Self::DeviceIo { .. } => Permission::DeviceIo,
            Self::DatabaseTunnel { .. } => Permission::Database,
            Self::VolumeExport { .. } => Permission::VolumeExport,
            Self::ImageExport { .. } => Permission::Build,
            Self::ImageImport { .. } => Permission::Deploy,
            Self::ImageSave { .. } | Self::VolumeImport { .. } | Self::VolumeSync { .. } => {
                Permission::Migrate
            }
            Self::Throughput { .. } => Permission::Throughput,
            Self::NativeRunner { .. } => Permission::RunnerNative,
            Self::Firewall { call } => call.permission(),
            Self::SetFirewallLive { .. } => Permission::FirewallRead,
        }
    }
}

impl DockerCall {
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::Status => "docker.status",
            Self::ListContainers => "docker.list_containers",
            Self::InspectContainer { .. } => "docker.inspect_container",
            Self::ContainerAction { .. } => "docker.container_action",
            Self::Logs { .. } => "docker.logs",
            Self::FollowLogs { .. } => "docker.follow_logs",
            Self::ClearLogs { .. } => "docker.clear_logs",
            Self::Metrics => "docker.metrics",
            Self::ListVolumes => "docker.list_volumes",
            Self::InspectVolume { .. } => "docker.inspect_volume",
            Self::RemoveVolume { .. } => "docker.remove_volume",
            Self::ListNetworks => "docker.list_networks",
            Self::InspectNetwork { .. } => "docker.inspect_network",
            Self::CreateNetwork { .. } => "docker.create_network",
            Self::RemoveNetwork { .. } => "docker.remove_network",
            Self::ConnectNetwork { .. } => "docker.connect_network",
            Self::DisconnectNetwork { .. } => "docker.disconnect_network",
            Self::ListImages => "docker.list_images",
            Self::InspectImage { .. } => "docker.inspect_image",
            Self::RemoveImage { .. } => "docker.remove_image",
            Self::PruneImages => "docker.prune_images",
            Self::PullImage { .. } => "docker.pull_image",
            Self::UpdateContainer { .. } => "docker.update_container",
            Self::Compose { .. } => "docker.compose",
            Self::StackDeploy { .. } => "docker.stack_deploy",
            Self::StackDiscard { .. } => "docker.stack_discard",
            Self::StackReadiness { .. } => "docker.stack_readiness",
            Self::ProjectActivity { .. } => "docker.project_activity",
            Self::ImageBuild { .. } => "docker.image_build",
            Self::BuilderReadiness => "docker.builder_readiness",
            Self::DiskUsage => "docker.disk_usage",
            Self::RunnerReadiness { .. } => "docker.runner_readiness",
            Self::RunnerList => "docker.runner_list",
            Self::RunnerStart { .. } => "docker.runner_start",
            Self::RunnerWait { .. } => "docker.runner_wait",
            Self::RunnerStop { .. } => "docker.runner_stop",
            Self::ProjectPrunePlan { .. } => "docker.project_prune_plan",
            Self::ProjectPrune { .. } => "docker.project_prune",
        }
    }

    #[must_use]
    pub const fn permission(&self) -> Permission {
        match self {
            Self::Status
            | Self::ListContainers
            | Self::InspectContainer { .. }
            | Self::Logs { .. }
            | Self::FollowLogs { .. }
            | Self::Metrics
            | Self::ListVolumes
            | Self::InspectVolume { .. }
            | Self::ListNetworks
            | Self::InspectNetwork { .. }
            | Self::ListImages
            | Self::InspectImage { .. }
            | Self::BuilderReadiness
            | Self::ProjectActivity { .. }
            | Self::DiskUsage => Permission::Read,
            Self::ContainerAction { .. }
            | Self::ClearLogs { .. }
            | Self::RemoveVolume { .. }
            | Self::CreateNetwork { .. }
            | Self::RemoveNetwork { .. }
            | Self::ConnectNetwork { .. }
            | Self::DisconnectNetwork { .. }
            | Self::RemoveImage { .. }
            | Self::PruneImages => Permission::Lifecycle,
            Self::PullImage { .. } | Self::UpdateContainer { .. } => Permission::Update,
            Self::Compose { .. } => Permission::Compose,
            // A prontidão só lê, mas só interessa a quem pode deployar — e diz
            // o caminho e o espaço do disco do host. Apagar a pasta pede o mesmo
            // que a gravou: quem subiu o destino consegue desfazê-lo.
            Self::StackDeploy { .. } | Self::StackDiscard { .. } | Self::StackReadiness { .. } => {
                Permission::Deploy
            }
            Self::ImageBuild { .. } => Permission::Build,
            // Até a prontidão e a lista: só interessam a quem pode rodar
            // runner, e dizem a memória e o disco do host.
            Self::RunnerReadiness { .. }
            | Self::RunnerList
            | Self::RunnerStart { .. }
            | Self::RunnerWait { .. }
            | Self::RunnerStop { .. } => Permission::Runner,
            // Até a prévia: lê a pasta de um projeto no disco do host.
            Self::ProjectPrunePlan { .. } | Self::ProjectPrune { .. } => Permission::Cleanup,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentEvent {
    DockerLive {
        snapshot: Box<DockerLiveSnapshot>,
    },
    DockerInventory {
        snapshot: Box<DockerInventorySnapshot>,
    },
    MetricsRollup {
        rollup: Box<MetricsRollup>,
    },
    /// Resultado de `Command::Monitor`. Como o da varredura, só chega por
    /// aqui: o `Response` do pedido é um aviso de fim (`null`).
    MonitorResult {
        #[serde(rename = "monitorId")]
        monitor_id: i64,
        #[serde(rename = "taskId")]
        task_id: Option<String>,
        result: Box<CheckResult>,
    },
    DiscoveryResult {
        result: Box<ProbeDiscoveryResultPayload>,
    },
    /// Amostra ao vivo efêmera de tráfego do firewall (`Body::Event`, sem outbox).
    FirewallTrafficLive {
        snapshot: Box<FirewallTrafficLiveSample>,
    },
    /// Rollup de 1 min do firewall entregue via `Body::Delivery` confirmado.
    FirewallTrafficRollup {
        rollup: Box<FirewallTrafficRollupPayload>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    NotFound,
    Conflict,
    Validation,
    Unavailable,
    Disabled,
    Engine,
    Forbidden,
    Unsupported,
    Timeout,
    Disconnected,
    Internal,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteError {
    pub code: ErrorCode,
    pub message: String,
}

impl RemoteError {
    #[must_use]
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    #[must_use]
    pub fn disconnected() -> Self {
        Self::new(ErrorCode::Disconnected, "O agente se desconectou")
    }

    #[must_use]
    pub fn timeout() -> Self {
        Self::new(ErrorCode::Timeout, "O agente não respondeu a tempo")
    }

    /// A central desistiu do pedido (cancelamento ou prazo local).
    #[must_use]
    pub fn cancelled() -> Self {
        Self::new(ErrorCode::Timeout, "Pedido cancelado")
    }
}

impl fmt::Display for RemoteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl From<DockerError> for RemoteError {
    fn from(error: DockerError) -> Self {
        let code = match &error {
            DockerError::Disabled => ErrorCode::Disabled,
            DockerError::Unavailable => ErrorCode::Unavailable,
            DockerError::NotFound => ErrorCode::NotFound,
            DockerError::Conflict => ErrorCode::Conflict,
            DockerError::Validation(_) => ErrorCode::Validation,
            DockerError::Engine => ErrorCode::Engine,
            DockerError::Forbidden(_) => ErrorCode::Forbidden,
            DockerError::Unsupported(_) => ErrorCode::Unsupported,
        };
        Self::new(code, error.to_string())
    }
}

/// O lado da central devolve os mesmos erros que a Engine local daria, para
/// que controller e tela não precisem saber que o host é remoto.
impl From<RemoteError> for DockerError {
    fn from(error: RemoteError) -> Self {
        match error.code {
            ErrorCode::Disabled => Self::Disabled,
            ErrorCode::Unavailable | ErrorCode::Timeout | ErrorCode::Disconnected => {
                Self::Unavailable
            }
            ErrorCode::NotFound => Self::NotFound,
            ErrorCode::Conflict => Self::Conflict,
            ErrorCode::Validation => Self::Validation(error.message),
            ErrorCode::Forbidden => Self::Forbidden(error.message),
            ErrorCode::Unsupported => Self::Unsupported(error.message),
            ErrorCode::Engine | ErrorCode::Internal => Self::Engine,
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn quadro_de_ponte_faz_ida_e_volta() {
        let id = Uuid::new_v4();
        for payload in [
            TunnelPayload::Data(b"SELECT 1".to_vec()),
            TunnelPayload::Ack(256 * 1024),
            TunnelPayload::Eof,
        ] {
            let frame = TunnelFrame { id, payload };
            let encoded = frame.encode();
            assert_eq!(TunnelFrame::peek_id(&encoded), Some(id));
            assert_eq!(TunnelFrame::decode(&encoded).unwrap(), frame);
        }
        // Capacidade exata: Ack (21 B) e Eof (17 B) não superalocam 64 KiB.
        assert_eq!(
            TunnelFrame {
                id,
                payload: TunnelPayload::Ack(1)
            }
            .encode()
            .capacity(),
            21
        );
        assert_eq!(
            TunnelFrame {
                id,
                payload: TunnelPayload::Eof
            }
            .encode()
            .capacity(),
            17
        );
        // Dados vazios e crédito zero são recusados.
        assert!(TunnelFrame::decode(&TunnelFrame::encode_raw(id, &[])).is_err());
        let mut zero_ack = id.as_bytes().to_vec();
        zero_ack.push(KIND_ACK);
        zero_ack.extend_from_slice(&0_u32.to_be_bytes());
        assert!(TunnelFrame::decode(&zero_ack).is_err());
    }

    #[test]
    fn dado_comprimivel_vai_comprimido_e_volta_igual() {
        let id = Uuid::new_v4();
        let data = b"INSERT INTO clientes VALUES (1, 'Ana');\n".repeat(1000);
        let wire = TunnelFrame::encode_compressed(id, &data).expect("comprime");
        assert!(
            wire.len() < data.len() / 5,
            "{} de {}",
            wire.len(),
            data.len()
        );
        assert_eq!(
            TunnelFrame::decode(&wire).unwrap(),
            TunnelFrame {
                id,
                payload: TunnelPayload::Data(data),
            }
        );
    }

    #[test]
    fn dado_que_nao_comprime_nao_e_comprimido() {
        // Bytes pseudoaleatórios: o que um banco com TLS manda pela ponte.
        let mut state: u32 = 0x1234_5678;
        let noise: Vec<u8> = (0..32 * 1024)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                state.to_le_bytes()[0]
            })
            .collect();
        assert!(TunnelFrame::encode_compressed(Uuid::new_v4(), &noise).is_none());
    }

    #[test]
    fn quadro_comprimido_que_estoura_o_teto_e_recusado() {
        let id = Uuid::new_v4();
        let bomb = zstd::bulk::compress(&vec![0_u8; TUNNEL_DATA_MAX + 1], 1).unwrap();
        let mut wire = id.as_bytes().to_vec();
        wire.push(KIND_DATA_ZSTD);
        wire.extend_from_slice(&bomb);
        assert!(TunnelFrame::decode(&wire).is_err());
    }

    #[test]
    fn quadro_de_ponte_invalido_e_recusado() {
        let id = Uuid::new_v4();
        assert!(TunnelFrame::decode(&[0; 10]).is_err());
        let mut unknown = id.as_bytes().to_vec();
        unknown.push(9);
        assert!(TunnelFrame::decode(&unknown).is_err());
        let mut big = id.as_bytes().to_vec();
        big.push(0);
        big.extend(vec![0; TUNNEL_DATA_MAX + 1]);
        assert_eq!(TunnelFrame::decode(&big), Err(ProtocolError::FrameTooLarge));
    }

    #[test]
    fn ponte_de_banco_exige_permissao_propria() {
        let command = Command::DatabaseTunnel {
            host: "10.0.0.20".into(),
            port: 5432,
        };
        assert_eq!(command.permission(), Permission::Database);
        assert!(!crate::policy::Policy::default().allows(Permission::Database));
    }

    fn throughput_command() -> Command {
        use crate::throughput::{TestDirection, TestProtocol, ThroughputEngine};
        Command::Throughput {
            target: "192.168.88.1".parse().unwrap(),
            port: 2000,
            spec: ThroughputSpec {
                engine: ThroughputEngine::Btest,
                direction: TestDirection::Both,
                protocol: TestProtocol::Tcp,
                duration_s: 5,
                streams: 1,
                limit_mbps: Some(100),
            },
            auth: Some(ThroughputAuth {
                user: "nm-teste".into(),
                password: "s3nh4-do-teste".into(),
            }),
        }
    }

    #[test]
    fn teste_de_vazao_faz_ida_e_volta_com_permissao_propria() {
        let command = throughput_command();
        assert_eq!(command.permission(), Permission::Throughput);
        let text = Envelope::new(Body::Request {
            deadline_ms: 30_000,
            command,
        })
        .encode()
        .expect("codifica");
        let value: Value = serde_json::from_str(&text).expect("json");
        let wire = &value["body"]["command"];
        assert_eq!(wire["op"], "throughput");
        assert_eq!(wire["target"], "192.168.88.1");
        assert_eq!(wire["port"], 2000);
        assert_eq!(wire["spec"]["engine"], "btest");
        assert_eq!(wire["spec"]["durationS"], 5);
        assert_eq!(wire["auth"]["user"], "nm-teste");

        let again = Envelope::decode(&text).expect("decodifica");
        assert_eq!(again.encode().expect("recodifica"), text);
        let Body::Request {
            command: Command::Throughput { auth, spec, .. },
            ..
        } = again.body
        else {
            panic!("pedido de vazão");
        };
        assert_eq!(spec.limit_mbps, Some(100));
        assert_eq!(auth.expect("credencial").password, "s3nh4-do-teste");
    }

    #[test]
    fn debug_do_teste_de_vazao_nao_mostra_a_senha() {
        let debug = format!("{:?}", throughput_command());
        assert!(debug.contains("nm-teste"));
        assert!(!debug.contains("s3nh4-do-teste"), "{debug}");
    }

    #[test]
    fn envelope_faz_ida_e_volta() {
        let request = Envelope::new(Body::Request {
            deadline_ms: 5_000,
            command: Command::Docker {
                call: DockerCall::ContainerAction {
                    id: "web".into(),
                    action: ContainerAction::Remove { force: true },
                },
            },
        });
        let text = request.encode().expect("codifica");
        let again = Envelope::decode(&text).expect("decodifica");
        assert_eq!(again.encode().expect("recodifica"), text);

        let value: Value = serde_json::from_str(&text).expect("json");
        assert_eq!(value["body"]["kind"], "request");
        assert_eq!(value["body"]["command"]["op"], "docker");
        assert_eq!(value["body"]["command"]["call"]["call"], "container_action");
        assert_eq!(
            value["body"]["command"]["call"]["action"]["action"],
            "remove"
        );
    }

    #[test]
    fn entrega_leva_a_identidade_no_envelope_e_a_confirmacao_e_cumulativa() {
        let id = Uuid::new_v4();
        let delivery = Envelope::reply(
            id,
            Body::Delivery {
                seq: 7,
                event: AgentEvent::DiscoveryResult {
                    result: Box::new(ProbeDiscoveryResultPayload {
                        run_id: 3,
                        task_id: None,
                        hosts: Vec::new(),
                        error: None,
                    }),
                },
            },
        );
        let text = delivery.encode().expect("codifica");
        let value: Value = serde_json::from_str(&text).expect("json");
        assert_eq!(value["v"], PROTOCOL_VERSION);
        assert_eq!(value["id"], id.to_string());
        assert_eq!(value["body"]["kind"], "delivery");
        assert_eq!(value["body"]["seq"], 7);
        assert_eq!(value["body"]["event"]["type"], "discovery_result");
        assert_eq!(Envelope::decode(&text).expect("decodifica").id, id);

        let ack = Envelope::new(Body::DeliveryAck { seq: 7 });
        let value = serde_json::to_value(&ack).expect("json");
        assert_eq!(value["body"], json!({ "kind": "delivery_ack", "seq": 7 }));
    }

    #[test]
    fn resposta_carrega_erro_tipado() {
        let reply = Envelope::reply(
            Uuid::nil(),
            Body::Response {
                outcome: Err(RemoteError::from(DockerError::NotFound)).into(),
            },
        );
        let decoded = Envelope::decode(&reply.encode().expect("codifica")).expect("decodifica");
        let Body::Response { outcome } = decoded.body else {
            panic!("resposta");
        };
        let error = Result::<Value, RemoteError>::from(outcome).expect_err("erro");
        assert_eq!(error.code, ErrorCode::NotFound);
        assert!(matches!(DockerError::from(error), DockerError::NotFound));
    }

    #[test]
    fn quadro_grande_ou_invalido_e_recusado() {
        assert!(matches!(
            Envelope::decode(&"x".repeat(MAX_FRAME_BYTES + 1)),
            Err(ProtocolError::FrameTooLarge)
        ));
        assert!(matches!(
            Envelope::decode(r#"{"v":1}"#),
            Err(ProtocolError::Malformed(_))
        ));
        let wrong_version = format!(
            r#"{{"v":{},"id":"{}","body":{{"kind":"cancel"}}}}"#,
            PROTOCOL_VERSION - 1,
            Uuid::nil()
        );
        assert_eq!(
            Envelope::decode(&wrong_version).unwrap_err(),
            ProtocolError::UnsupportedVersion(PROTOCOL_VERSION - 1)
        );
    }

    #[test]
    fn cada_comando_exige_a_permissao_do_seu_risco() {
        let docker = |call| Command::Docker { call };
        assert_eq!(
            docker(DockerCall::ListContainers).permission(),
            Permission::Read
        );
        assert_eq!(
            docker(DockerCall::ContainerAction {
                id: "a".into(),
                action: ContainerAction::Stop
            })
            .permission(),
            Permission::Lifecycle
        );
        assert_eq!(
            docker(DockerCall::UpdateContainer {
                request: ContainerUpdateRequest::new("a"),
            })
            .permission(),
            Permission::Update
        );
        assert_eq!(
            docker(DockerCall::PullImage {
                image: "nginx:alpine".into(),
                registry: None,
            })
            .permission(),
            Permission::Update
        );
        assert_eq!(
            docker(DockerCall::Compose {
                request: serde_json::from_value(json!({"project":"p","action":"up"}))
                    .expect("compose")
            })
            .permission(),
            Permission::Compose
        );
        assert_eq!(
            docker(DockerCall::StackReadiness {
                project: "sgc".into()
            })
            .permission(),
            Permission::Deploy
        );
        assert_eq!(
            docker(DockerCall::StackDiscard {
                project: "sgc".into(),
                transfer: 7,
            })
            .permission(),
            Permission::Deploy
        );
        assert_eq!(
            Command::SetLive { interval_ms: 0 }.permission(),
            Permission::Read
        );
    }

    fn runner_calls() -> Vec<DockerCall> {
        use crate::docker::{
            ci_runners::{default_runner_image, RunnerLimits},
            stacks::Secret,
        };
        vec![
            DockerCall::RunnerReadiness {
                image: default_runner_image(),
            },
            DockerCall::RunnerList,
            DockerCall::RunnerStart {
                request: RunnerStartRequest {
                    pool_id: 1,
                    name: "netmonitor-pool-1-abc".into(),
                    image: default_runner_image(),
                    jit_config: Secret::new("jit-segredo"),
                    limits: RunnerLimits::default(),
                    tool_cache: false,
                },
            },
            DockerCall::RunnerWait {
                name: "netmonitor-pool-1-abc".into(),
            },
            DockerCall::RunnerStop {
                name: "netmonitor-pool-1-abc".into(),
            },
        ]
    }

    #[test]
    fn runners_exigem_a_permissao_runner_e_fazem_ida_e_volta() {
        let expected = [
            ("runner_readiness", "docker.runner_readiness"),
            ("runner_list", "docker.runner_list"),
            ("runner_start", "docker.runner_start"),
            ("runner_wait", "docker.runner_wait"),
            ("runner_stop", "docker.runner_stop"),
        ];
        for (call, (wire, label)) in runner_calls().into_iter().zip(expected) {
            let command = Command::Docker { call };
            assert_eq!(command.permission(), Permission::Runner);
            assert_eq!(command.label(), label);
            let text = Envelope::new(Body::Request {
                deadline_ms: 1_000,
                command,
            })
            .encode()
            .expect("codifica");
            let value: Value = serde_json::from_str(&text).expect("json");
            assert_eq!(value["body"]["command"]["call"]["call"], wire);
            let again = Envelope::decode(&text).expect("decodifica");
            assert_eq!(again.encode().expect("recodifica"), text);
            assert!(!format!("{again:?}").contains("jit-segredo"));
        }
        assert!(!crate::policy::Policy::default().allows(Permission::Runner));
    }

    #[test]
    fn runners_nativos_exigem_runner_native_e_fazem_ida_e_volta() {
        use crate::docker::{
            ci_runners::{NativeRunnerStartRequest, RunnerLimits},
            stacks::Secret,
        };
        let calls = [
            (
                NativeRunnerCall::Readiness,
                "readiness",
                "native_runner.readiness",
            ),
            (NativeRunnerCall::List, "list", "native_runner.list"),
            (
                NativeRunnerCall::Start {
                    request: NativeRunnerStartRequest {
                        pool_id: 2,
                        name: "netmonitor-win-1-abc".into(),
                        jit_config: Secret::new("jit-nativo-segredo"),
                        limits: RunnerLimits::default(),
                        tool_cache: false,
                    },
                },
                "start",
                "native_runner.start",
            ),
            (
                NativeRunnerCall::Wait {
                    name: "netmonitor-win-1-abc".into(),
                },
                "wait",
                "native_runner.wait",
            ),
            (
                NativeRunnerCall::Stop {
                    name: "netmonitor-win-1-abc".into(),
                },
                "stop",
                "native_runner.stop",
            ),
        ];
        for (call, wire, label) in calls {
            let command = Command::NativeRunner { call };
            assert_eq!(command.permission(), Permission::RunnerNative);
            assert_eq!(command.label(), label);
            let text = Envelope::new(Body::Request {
                deadline_ms: 1_000,
                command,
            })
            .encode()
            .expect("codifica");
            let value: Value = serde_json::from_str(&text).expect("json");
            assert_eq!(value["v"], PROTOCOL_VERSION);
            assert_eq!(value["body"]["command"]["op"], "native_runner");
            assert_eq!(value["body"]["command"]["call"]["call"], wire);
            let again = Envelope::decode(&text).expect("decodifica");
            assert_eq!(again.encode().expect("recodifica"), text);
            assert!(!format!("{again:?}").contains("jit-nativo-segredo"));
        }
        assert!(!crate::policy::Policy::default().allows(Permission::RunnerNative));
    }

    #[test]
    fn firewall_exige_permissoes_proprias_e_faz_ida_e_volta() {
        use crate::firewall::{
            FirewallCall, FirewallIpFamily, QuickBlockAction, QuickBlockDirection,
        };

        let read_cmd = Command::Firewall {
            call: FirewallCall::ProbeEnvironment,
        };
        assert_eq!(read_cmd.permission(), Permission::FirewallRead);
        assert_eq!(read_cmd.label(), "firewall.probe_environment");

        let live_cmd = Command::SetFirewallLive { interval_ms: 2_000 };
        assert_eq!(live_cmd.permission(), Permission::FirewallRead);
        assert_eq!(live_cmd.label(), "set_firewall_live");

        let qb_cmd = Command::Firewall {
            call: FirewallCall::QuickBlock {
                family: FirewallIpFamily::Ipv4,
                direction: QuickBlockDirection::Egress,
                element: "198.51.100.42/32".into(),
                timeout_secs: Some(3600),
                action: QuickBlockAction::Add,
            },
        };
        assert_eq!(qb_cmd.permission(), Permission::Firewall);
        assert_eq!(qb_cmd.label(), "firewall.quick_block");

        let text = Envelope::new(Body::Request {
            deadline_ms: 5_000,
            command: qb_cmd,
        })
        .encode()
        .expect("codifica");
        let value: Value = serde_json::from_str(&text).expect("json");
        assert_eq!(value["v"], PROTOCOL_VERSION);
        assert_eq!(value["body"]["command"]["op"], "firewall");
        assert_eq!(value["body"]["command"]["call"]["call"], "quick_block");
        assert_eq!(value["body"]["command"]["call"]["direction"], "egress");
        let again = Envelope::decode(&text).expect("decodifica");
        assert_eq!(again.encode().expect("recodifica"), text);
    }

    #[test]
    fn atualizacao_de_imagem_leva_credencial_oculta_no_debug_e_recusa_v10() {
        use crate::docker::stacks::Secret;

        let auth = RegistryAuth {
            registry: "ghcr.io".into(),
            username: "bot".into(),
            secret: Secret::new("ghp_segredo_update"),
        };
        let revert = format!("sha256:{}", "b".repeat(64));
        for (call, wire, label) in [
            (
                DockerCall::PullImage {
                    image: "ghcr.io/acme/api:latest".into(),
                    registry: Some(auth.clone()),
                },
                "pull_image",
                "docker.pull_image",
            ),
            (
                DockerCall::UpdateContainer {
                    request: ContainerUpdateRequest {
                        id: "web".into(),
                        registry: Some(auth),
                        revert_to: Some(revert.clone()),
                    },
                },
                "update_container",
                "docker.update_container",
            ),
        ] {
            let command = Command::Docker { call };
            assert_eq!(command.permission(), Permission::Update);
            assert_eq!(command.label(), label);
            let text = Envelope::new(Body::Request {
                deadline_ms: 5_000,
                command,
            })
            .encode()
            .expect("codifica");
            let value: Value = serde_json::from_str(&text).expect("json");
            assert_eq!(value["v"], PROTOCOL_VERSION);
            assert_eq!(value["body"]["command"]["call"]["call"], wire);
            let again = Envelope::decode(&text).expect("decodifica");
            assert_eq!(again.encode().expect("recodifica"), text);
            assert!(!format!("{again:?}").contains("ghp_segredo_update"));
        }

        let v10 = format!(
            r#"{{"v":10,"id":"{}","body":{{"kind":"cancel"}}}}"#,
            Uuid::nil()
        );
        assert_eq!(
            Envelope::decode(&v10).unwrap_err(),
            ProtocolError::UnsupportedVersion(10)
        );
    }

    #[test]
    fn rotulo_do_pedido_e_a_etiqueta_do_fio_sem_argumentos() {
        let action = Command::Docker {
            call: DockerCall::ContainerAction {
                id: "segredo-do-id".into(),
                action: ContainerAction::Stop,
            },
        };
        assert_eq!(action.label(), "docker.container_action");
        assert!(!action.label().contains("segredo"));
        assert_eq!(Command::SetLive { interval_ms: 0 }.label(), "set_live");
        assert_eq!(
            Command::VolumeExport {
                name: "dados".into()
            }
            .label(),
            "volume_export"
        );
    }
}
