//! Política local do agente: o que este host aceita que a central faça.
//!
//! Configurada **no servidor remoto** (`AGENT_ALLOW`) e só anunciada à
//! central no `Hello`. A central usa a lista para não oferecer botões que
//! seriam recusados, mas quem decide é o agente, a cada pedido. Assim um
//! comprometimento da central não ganha `update`/`compose` num host que não
//! os liberou (ADR 011).

use std::{collections::BTreeSet, fmt, str::FromStr};

use serde::{Deserialize, Serialize};
use ts_rs::TS;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum Permission {
    /// Inventário, inspeção, logs e métricas.
    Read,
    /// Start/stop/restart/remove, redes, volumes, imagens e limpeza de logs.
    Lifecycle,
    /// Pull de imagem e recriação de container.
    Update,
    /// Ações de projeto compose (executa o CLI no host).
    Compose,
    /// Monitores da central executados a partir deste site.
    Monitor,
    /// Varredura de rede a partir deste site.
    Discovery,
    /// Acesso SSH/HTTP/Telnet aos equipamentos da rede deste site, a pedido
    /// de um plugin de dispositivo. Fora do padrão: executa comandos com a
    /// credencial do equipamento e precisa ser liberado no host.
    DeviceIo,
    /// Ponte TCP até um banco de dados da rede deste site, para o backup
    /// feito pela central (ADR 013). Fora do padrão, e mesmo liberada só
    /// alcança os destinos de `AGENT_DATABASE_TARGETS`.
    Database,
    /// Exportar o conteúdo de um volume (tar) para download na central.
    /// Fora do padrão: um volume guarda dados de aplicação, banco inclusive.
    VolumeExport,
    /// Dirigir um teste de vazão (iperf3/btest, lado cliente) até um
    /// equipamento da rede deste site (ADR 015 §6). Fora do padrão: satura o
    /// enlace medido. O agente só disca para fora — nunca serve o teste.
    Throughput,
    /// Deploy contínuo de stacks (ADR 021): sincronizar o repositório, gravar
    /// o `.env` e subir o compose dentro de `AGENT_STACKS_DIR`. Fora do
    /// padrão: escreve no disco do host e troca a versão de uma aplicação.
    Deploy,
    /// Compilar imagens no servidor (ADR 023): clonar o commit e rodar o
    /// builder BuildKit dedicado. Fora do padrão: executa o código do
    /// repositório (os `RUN` do Dockerfile) neste host.
    Build,
    /// Mover ou copiar um projeto entre servidores (ADR 026): na origem,
    /// entregar o tar de uma imagem local (`docker save`); no destino, gravar
    /// um volume a partir de um tar. Fora do padrão: lê imagens inteiras e
    /// escreve dados de aplicação num volume.
    Migrate,
    /// Runners do GitHub Actions (ADR 029): containers efêmeros que pegam um
    /// job cada. Fora do padrão: executa código de workflows do GitHub neste
    /// host.
    Runner,
    /// Limpar o resíduo de um projeto compose (ADR 032): remover da pasta do
    /// projeto o que ele não usa para subir (código-fonte, `.git`...). Fora
    /// do padrão: apaga arquivos do disco do host, sem cópia.
    Cleanup,
    /// Runners nativos do GitHub Actions em Windows (ADR 034): executam jobs
    /// de repositórios privados diretamente no host, sem container. Fora do
    /// padrão: executa código de workflows diretamente no sistema operacional
    /// do host.
    RunnerNative,
    /// Leitura e telemetria de firewall (`nftables`/`conntrack`, ADR 036):
    /// `ProbeEnvironment`, `Inspect`, `DryRun`, `ReadCounters` e
    /// `SetFirewallLive`. Fora do padrão: exige `CAP_NET_ADMIN` no host e
    /// permite monitorar tráfego/drift sem conceder mutação de regras.
    FirewallRead,
    /// Mutação do firewall `nftables` do host (ADR 036): `Apply`, `Confirm`,
    /// `Rollback` e `QuickBlock` na tabela isolada `inet netmonitor_fw`. Fora
    /// do padrão: altera regras de rede do host; implica `FirewallRead`.
    Firewall,
}

impl Permission {
    pub const ALL: [Self; 18] = [
        Self::Read,
        Self::Lifecycle,
        Self::Update,
        Self::Compose,
        Self::Monitor,
        Self::Discovery,
        Self::DeviceIo,
        Self::Database,
        Self::VolumeExport,
        Self::Throughput,
        Self::Deploy,
        Self::Build,
        Self::Migrate,
        Self::Runner,
        Self::Cleanup,
        Self::RunnerNative,
        Self::FirewallRead,
        Self::Firewall,
    ];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Lifecycle => "lifecycle",
            Self::Update => "update",
            Self::Compose => "compose",
            Self::Monitor => "monitor",
            Self::Discovery => "discovery",
            Self::DeviceIo => "device_io",
            Self::Database => "database",
            Self::VolumeExport => "volume_export",
            Self::Throughput => "throughput",
            Self::Deploy => "deploy",
            Self::Build => "build",
            Self::Migrate => "migrate",
            Self::Runner => "runner",
            Self::Cleanup => "cleanup",
            Self::RunnerNative => "runner_native",
            Self::FirewallRead => "firewall_read",
            Self::Firewall => "firewall",
        }
    }
}

impl fmt::Display for Permission {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Permission {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let trimmed = value.trim();
        Self::ALL
            .into_iter()
            .find(|permission| permission.as_str().eq_ignore_ascii_case(trimmed))
            .ok_or_else(|| format!("permissão desconhecida: {value}"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Policy {
    allowed: BTreeSet<Permission>,
}

impl Default for Policy {
    /// Padrão conservador: ver e operar o ciclo de vida, medir e varrer. Pull,
    /// recriação e compose precisam ser liberados explicitamente no host.
    fn default() -> Self {
        Self::from_permissions([
            Permission::Read,
            Permission::Lifecycle,
            Permission::Monitor,
            Permission::Discovery,
        ])
    }
}

impl Policy {
    pub fn from_permissions(permissions: impl IntoIterator<Item = Permission>) -> Self {
        let mut allowed: BTreeSet<Permission> = permissions.into_iter().collect();
        // Operar sem enxergar não faz sentido: toda política inclui leitura.
        allowed.insert(Permission::Read);
        // ADR 036: conceder mutação de firewall implica leitura/telemetria.
        if allowed.contains(&Permission::Firewall) {
            allowed.insert(Permission::FirewallRead);
        }
        Self { allowed }
    }

    /// Lê a lista separada por vírgula (`read,lifecycle,update`). `all`
    /// libera tudo; vazio cai no padrão.
    ///
    /// # Errors
    ///
    /// Permissão desconhecida — erro de digitação não pode liberar nem negar
    /// nada em silêncio.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let raw = raw.trim();
        if raw.is_empty() {
            return Ok(Self::default());
        }
        if raw.eq_ignore_ascii_case("all") {
            return Ok(Self::from_permissions(Permission::ALL));
        }
        raw.split(',')
            .map(str::trim)
            .filter(|item| !item.is_empty())
            .map(Permission::from_str)
            .collect::<Result<Vec<_>, _>>()
            .map(Self::from_permissions)
    }

    #[must_use]
    pub fn allows(&self, permission: Permission) -> bool {
        self.allowed.contains(&permission)
    }

    #[must_use]
    pub fn permissions(&self) -> Vec<Permission> {
        self.allowed.iter().copied().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn padrao_nao_libera_update_nem_compose() {
        let policy = Policy::default();
        assert!(policy.allows(Permission::Read));
        assert!(policy.allows(Permission::Lifecycle));
        assert!(!policy.allows(Permission::Update));
        assert!(!policy.allows(Permission::Compose));
    }

    #[test]
    fn lista_explicita_sempre_inclui_leitura() {
        let policy = Policy::parse("update, compose").expect("política");
        assert_eq!(
            policy.permissions(),
            vec![Permission::Read, Permission::Update, Permission::Compose]
        );
        assert!(!policy.allows(Permission::Lifecycle));
    }

    #[test]
    fn all_libera_tudo_e_vazio_cai_no_padrao() {
        assert_eq!(
            Policy::parse("ALL").expect("all").permissions().len(),
            Permission::ALL.len()
        );
        assert_eq!(Policy::parse(" ").expect("vazio"), Policy::default());
    }

    #[test]
    fn ponte_de_banco_fica_fora_do_padrao() {
        assert!(!Policy::default().allows(Permission::Database));
        assert!(Policy::parse("read,database")
            .expect("política")
            .allows(Permission::Database));
    }

    #[test]
    fn acesso_a_equipamento_fica_fora_do_padrao() {
        assert!(!Policy::default().allows(Permission::DeviceIo));
        assert!(Policy::parse("read,device_io")
            .expect("política")
            .allows(Permission::DeviceIo));
    }

    #[test]
    fn exportacao_de_volume_fica_fora_do_padrao() {
        assert!(!Policy::default().allows(Permission::VolumeExport));
        assert!(Policy::parse("read,volume_export")
            .expect("política")
            .allows(Permission::VolumeExport));
    }

    #[test]
    fn teste_de_vazao_fica_fora_do_padrao() {
        assert!(!Policy::default().allows(Permission::Throughput));
        let policy = Policy::parse("read, throughput").expect("política");
        assert!(policy.allows(Permission::Throughput));
        assert_eq!(Permission::Throughput.to_string(), "throughput");
        assert!(Policy::parse("all")
            .expect("all")
            .allows(Permission::Throughput));
    }

    #[test]
    fn deploy_de_stack_fica_fora_do_padrao() {
        assert!(!Policy::default().allows(Permission::Deploy));
        let policy = Policy::parse("read,deploy").expect("política");
        assert!(policy.allows(Permission::Deploy));
        assert_eq!(Permission::Deploy.to_string(), "deploy");
    }

    #[test]
    fn migracao_entre_servidores_fica_fora_do_padrao() {
        assert!(!Policy::default().allows(Permission::Migrate));
        let policy = Policy::parse("read,migrate").expect("política");
        assert!(policy.allows(Permission::Migrate));
        assert_eq!(Permission::Migrate.to_string(), "migrate");
    }

    #[test]
    fn runner_fica_fora_do_padrao() {
        assert!(!Policy::default().allows(Permission::Runner));
        let policy = Policy::parse("read,runner").expect("política");
        assert!(policy.allows(Permission::Runner));
        assert_eq!(Permission::Runner.to_string(), "runner");
        assert_eq!("runner".parse::<Permission>(), Ok(Permission::Runner));
    }

    #[test]
    fn limpeza_de_projeto_fica_fora_do_padrao() {
        assert!(!Policy::default().allows(Permission::Cleanup));
        let policy = Policy::parse("read,cleanup").expect("política");
        assert!(policy.allows(Permission::Cleanup));
        assert_eq!("cleanup".parse::<Permission>(), Ok(Permission::Cleanup));
    }

    #[test]
    fn runner_nativo_fica_fora_do_padrao() {
        assert!(!Policy::default().allows(Permission::RunnerNative));
        let policy = Policy::parse("read,runner_native").expect("política");
        assert!(policy.allows(Permission::RunnerNative));
        assert_eq!(Permission::RunnerNative.to_string(), "runner_native");
        assert_eq!(
            "runner_native".parse::<Permission>(),
            Ok(Permission::RunnerNative)
        );
        assert!(Policy::parse("all")
            .expect("all")
            .allows(Permission::RunnerNative));
    }

    #[test]
    fn firewall_e_firewall_read_ficam_fora_do_padrao_e_firewall_implica_leitura() {
        assert!(!Policy::default().allows(Permission::FirewallRead));
        assert!(!Policy::default().allows(Permission::Firewall));

        let read_only = Policy::parse("read,firewall_read").expect("política");
        assert!(read_only.allows(Permission::FirewallRead));
        assert!(!read_only.allows(Permission::Firewall));

        let write = Policy::parse("read,firewall").expect("política");
        assert!(write.allows(Permission::Firewall));
        assert!(write.allows(Permission::FirewallRead));
    }

    #[test]
    fn permissao_desconhecida_e_erro() {
        assert!(Policy::parse("read,rooot").is_err());
    }
}
