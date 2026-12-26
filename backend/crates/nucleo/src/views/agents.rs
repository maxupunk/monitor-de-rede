//! Contratos de saída dos agentes remotos e dos hosts Docker.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

pub use netmonitor_core::agents::{
    install_policy::InstallPolicyView,
    views::{AgentCapabilityView, AgentHostInfo},
};

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct AgentView {
    #[ts(type = "number")]
    pub id: i64,
    pub name: String,
    /// Chave do host Docker deste agente (`agent-<id>`).
    pub host_key: String,
    #[ts(type = "number | null")]
    pub site_id: Option<i64>,
    #[ts(type = "number | null")]
    pub device_id: Option<i64>,
    pub device_name: Option<String>,
    pub device_ip: Option<String>,
    pub status: String,
    /// Canal aberto com este processo agora.
    pub connected: bool,
    pub version: Option<String>,
    pub last_seen_at: Option<String>,
    pub registered_at: Option<String>,
    pub enforce_tunnel_ip: bool,
    /// O agente local, ao lado desta central (ADR 014): sobe com a
    /// instalação e não é revogado nem removido pela tela.
    pub local: bool,
    pub host: AgentHostInfo,
    /// A última tentativa de conexão foi recusada por versão (ADR 031).
    pub refusal: Option<AgentRefusalView>,
    /// Versão de build que esta central anuncia (ADR 033).
    pub central_version: String,
    /// Online com versão diferente da central (atualização disponível sob demanda).
    pub update_available: bool,
    pub created_at: String,
}

/// O agente fala outro protocolo e a central o recusa a cada tentativa.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct AgentRefusalView {
    pub agent_protocol: u16,
    pub central_protocol: u16,
    /// O agente é o lado mais antigo — ele se atualiza sozinho; do
    /// contrário, quem precisa de atualização é a central.
    pub agent_older: bool,
    pub at: Option<String>,
}

impl AgentRefusalView {
    /// `None` quando não há recusa registrada.
    #[must_use]
    pub fn of(refused_protocol: Option<i32>, at: Option<String>, central: u16) -> Option<Self> {
        let agent_protocol = u16::try_from(refused_protocol?).ok()?;
        Some(Self {
            agent_protocol,
            central_protocol: central,
            agent_older: agent_protocol < central,
            at,
        })
    }
}

/// Comandos de instalação para um endereço desta central.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct AgentInstallCommands {
    /// Entrada de "Endereços deste servidor" usada; `None` quando
    /// `AGENT_SERVER_URL` fixa o endereço ou quando não há nenhum cadastrado.
    pub address_id: Option<String>,
    pub server_url: String,
    pub docker_command: String,
    pub systemd_command: String,
    /// Comando PowerShell pronto para instalar o agente nativo no Windows (ADR 034).
    #[serde(default)]
    pub powershell: String,
    /// O que os comandos liberam no host.
    pub policy: InstallPolicyView,
}

/// Instruções entregues uma única vez, junto com o código de enrollment.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct AgentEnrollmentView {
    pub code: String,
    #[ts(type = "number")]
    pub expires_in_seconds: u64,
    pub commands: AgentInstallCommands,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct AgentWithEnrollment {
    pub agent: AgentView,
    pub enrollment: AgentEnrollmentView,
}

/// O que esta central publica do agente (ADR 031): a versão de protocolo
/// que ela fala e, por arquitetura, o binário que a acompanha.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct AgentRelease {
    pub protocol: u16,
    /// Versão de build desta central (ADR 033); ausente em centrais anteriores.
    #[serde(default)]
    pub build: Option<String>,
    pub binaries: Vec<AgentBinary>,
}

fn default_linux_os() -> String {
    "linux".to_string()
}

/// Um binário de `AGENT_DIST_DIR`, com o que o agente confere ao baixá-lo.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct AgentBinary {
    /// Sistema operacional do binário (`"linux"` ou `"windows"`).
    /// Padrão `"linux"` para retrocompatibilidade com centrais anteriores.
    #[serde(default = "default_linux_os")]
    pub os: String,
    /// Identificador do alvo (`"x86_64"`, `"aarch64"` no Linux; `"windows-x86_64"`
    /// no Windows para que agentes Linux antigos jamais casem com o `.exe`).
    pub arch: String,
    pub sha256: String,
    #[ts(type = "number")]
    pub size: u64,
}

/// Resposta ao agente que trocou o código.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct AgentEnrollResponse {
    #[ts(type = "number")]
    pub probe_id: i64,
    pub name: String,
    pub token: String,
}
