//! Contrato de fio do módulo de Firewall multi-servidor (ADR 036, protocolo 15).
//!
//! Todos os comandos do agente Debian/Linux formam um enum fechado
//! ([`FirewallCall`]): nunca aceita shell, caminho arbitrário nem nome livre
//! de set. As duas permissões ([`Permission::FirewallRead`] e
//! [`Permission::Firewall`]) ficam **fora** de `Policy::default()`.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::policy::Permission;

/// Família IP explícita no fio (nunca `Any` em elemento de set `nft`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FirewallIpFamily {
    Ipv4,
    Ipv6,
}

/// Direção fechada do bloqueio rápido: o agente mapeia `(family, direction)`
/// aos sets fixos `nm_quick_block_{in,out}_{v4,v6}` sem aceitar nome livre.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuickBlockDirection {
    Ingress,
    Egress,
}

/// Ação fechada sobre um elemento do set de bloqueio rápido.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuickBlockAction {
    Add,
    Remove,
}

/// Operações fechadas de firewall executadas no `netmonitor-agent`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "call", rename_all = "snake_case")]
pub enum FirewallCall {
    /// Detecta `nft`, `CAP_NET_ADMIN`, `in_container`/netns isolado,
    /// `conntrack`, `nf_conntrack_acct`, `ufw`/`firewalld`/`iptables-nft`/Docker/WG
    /// e interfaces de rede do host.
    ProbeEnvironment,
    /// Executa `nft -j list ruleset` (sem shell) + interfaces/rotas + contadores.
    Inspect,
    /// Valida o script com `nft -c -f` em arquivo temporário dentro do estado do
    /// agente (sem aplicar no kernel).
    DryRun {
        #[serde(rename = "rulesetNft")]
        ruleset_nft: String,
        #[serde(rename = "baseHash")]
        base_hash: String,
    },
    /// Valida escopo `inet netmonitor_fw`, confere `base_hash`, salva backup
    /// local, aplica `nft -f` atomicamente e arma watchdog local se
    /// `confirm_timeout_secs` estiver presente.
    Apply {
        #[serde(rename = "transactionId")]
        transaction_id: Uuid,
        #[serde(rename = "rulesetNft")]
        ruleset_nft: String,
        #[serde(rename = "baseHash")]
        base_hash: String,
        #[serde(
            default,
            rename = "confirmTimeoutSecs",
            skip_serializing_if = "Option::is_none"
        )]
        confirm_timeout_secs: Option<u32>,
    },
    /// Confirma a transação pendente, desarmando o watchdog e persistindo o
    /// fragmento em disco quando habilitado.
    Confirm {
        #[serde(rename = "transactionId")]
        transaction_id: Uuid,
    },
    /// Reverte imediatamente para o backup salvo da transação e desarma o watchdog.
    Rollback {
        #[serde(rename = "transactionId")]
        transaction_id: Uuid,
    },
    /// Insere ou remove elemento O(1) nos sets fixos `nm_quick_block_{in,out}_{v4,v6}`.
    QuickBlock {
        family: FirewallIpFamily,
        direction: QuickBlockDirection,
        element: String,
        #[serde(
            default,
            rename = "timeoutSecs",
            skip_serializing_if = "Option::is_none"
        )]
        timeout_secs: Option<u32>,
        action: QuickBlockAction,
    },
    /// Lê contadores das regras e cadeias da tabela `inet netmonitor_fw`.
    ReadCounters,
}

impl FirewallCall {
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::ProbeEnvironment => "firewall.probe_environment",
            Self::Inspect => "firewall.inspect",
            Self::DryRun { .. } => "firewall.dry_run",
            Self::Apply { .. } => "firewall.apply",
            Self::Confirm { .. } => "firewall.confirm",
            Self::Rollback { .. } => "firewall.rollback",
            Self::QuickBlock { .. } => "firewall.quick_block",
            Self::ReadCounters => "firewall.read_counters",
        }
    }

    #[must_use]
    pub const fn permission(&self) -> Permission {
        match self {
            Self::ProbeEnvironment | Self::Inspect | Self::DryRun { .. } | Self::ReadCounters => {
                Permission::FirewallRead
            }
            Self::Apply { .. }
            | Self::Confirm { .. }
            | Self::Rollback { .. }
            | Self::QuickBlock { .. } => Permission::Firewall,
        }
    }
}

/// Entrada agregada de fluxo observada no `conntrack` pelo agente.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentFlowSample {
    pub src_ip: String,
    pub dst_ip: String,
    pub src_port: u16,
    pub dst_port: u16,
    pub proto: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tcp_state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nat_target: Option<String>,
    pub bytes_out: u64,
    pub bytes_in: u64,
    pub packets_out: u64,
    pub packets_in: u64,
    pub conns: u32,
}

/// Contador delta de uma regra `nm:<uuid>` coletado pelo agente.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentRuleCounterSample {
    pub rule_id: String,
    pub packets: u64,
    pub bytes: u64,
}

/// Amostra ao vivo efêmera de tráfego do firewall enviada pelo agente quando
/// `Command::SetFirewallLive { intervalMs > 0 }` está ativo (`Body::Event`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FirewallTrafficLiveSample {
    pub collected_at: DateTime<Utc>,
    pub interval_ms: u64,
    pub conntrack_accounting: bool,
    pub conntrack_count: u64,
    pub conntrack_max: u64,
    #[serde(default)]
    pub flows: Vec<AgentFlowSample>,
    #[serde(default)]
    pub rule_counters: Vec<AgentRuleCounterSample>,
    #[serde(default)]
    pub dropped_packets: u64,
    #[serde(default)]
    pub rejected_packets: u64,
    #[serde(default)]
    pub syn_packets: u64,
    #[serde(default)]
    pub udp_packets: u64,
    #[serde(default)]
    pub icmp_packets: u64,
    #[serde(default)]
    pub invalid_packets: u64,
}

/// Rollup de 1 minuto de tráfego/contadores do firewall entregue de forma
/// confirmada pelo agente (`Body::Delivery`, ADR 011 protocolo 13) para
/// histórico e detecção 24/7 sem aba aberta.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FirewallTrafficRollupPayload {
    pub bucket_at: DateTime<Utc>,
    pub conntrack_accounting: bool,
    pub conntrack_usage_pct: f32,
    pub allowed_bytes: u64,
    pub allowed_packets: u64,
    pub blocked_packets: u64,
    pub rejected_packets: u64,
    pub new_conns: u32,
    pub active_conns_max: u32,
    pub syn_packets: u64,
    pub udp_packets: u64,
    pub icmp_packets: u64,
    pub invalid_packets: u64,
    #[serde(default)]
    pub rule_counters: Vec<AgentRuleCounterSample>,
    #[serde(default)]
    pub top_flows: Vec<AgentFlowSample>,
}
