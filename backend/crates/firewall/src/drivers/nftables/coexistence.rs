//! Detecção de coexistência e pré-requisitos do host Debian/Linux
//! (`ufw`, `firewalld`, `iptables-nft`, `iptables-legacy`, Docker, WireGuard,
//! namespace isolado de container e `CAP_NET_ADMIN`).

use crate::{
    driver::{
        DiagnosticSeverity, DriverDiagnostic, DriverDiagnosticCode, TargetEnvironmentMeta,
        UnmanagedFirewallInfo,
    },
    model::CoexistenceMode,
};

/// Detecta nomes de bridges/interfaces de container (alinhado a
/// `openwrt_adapter::is_container_bridge_name` — Docker, Podman, CNI, libvirt).
#[must_use]
pub fn is_container_interface(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    if lower.starts_with("docker")
        || lower.starts_with("veth")
        || lower.starts_with("virbr")
        || lower.starts_with("cni")
        || lower.starts_with("flannel")
        || lower.starts_with("podman")
    {
        return true;
    }
    if let Some(suffix) = lower.strip_prefix("br-") {
        return suffix.len() >= 8 && suffix.bytes().all(|b| b.is_ascii_hexdigit());
    }
    false
}

/// Avalia o ambiente observado do host Debian e devolve diagnósticos
/// (`warnings` e `blockers`) aplicáveis durante `compile`.
pub fn evaluate_environment(
    meta: &TargetEnvironmentMeta,
    mode: CoexistenceMode,
    warnings: &mut Vec<DriverDiagnostic>,
    blockers: &mut Vec<DriverDiagnostic>,
) {
    if meta.in_container && meta.isolated_netns {
        blockers.push(DriverDiagnostic {
            code: DriverDiagnosticCode::AgentIsolatedNetns,
            severity: DiagnosticSeverity::Blocker,
            item_id: None,
            field: None,
            message: "O agente está em container com namespace de rede isolado (bridge). Instale o netmonitor-agent via systemd com CAP_NET_ADMIN ou use container opt-in com network_mode: host.".into(),
            fallback_behavior: Some("Aplicação bloqueada para não alterar o netns interno do container.".into()),
        });
    } else if !meta.has_cap_net_admin && meta.firewall_backend_version.is_some() {
        blockers.push(DriverDiagnostic {
            code: DriverDiagnosticCode::AgentMissingCapNetAdmin,
            severity: DiagnosticSeverity::Blocker,
            item_id: None,
            field: None,
            message:
                "O processo do netmonitor-agent não possui CAP_NET_ADMIN para gerenciar nftables."
                    .into(),
            fallback_behavior: Some(
                "Adicione AmbientCapabilities=CAP_NET_ADMIN no unit systemd do agente.".into(),
            ),
        });
    }

    let has_ufw = meta
        .active_managers
        .iter()
        .any(|m| m.eq_ignore_ascii_case("ufw"));
    let has_firewalld = meta
        .active_managers
        .iter()
        .any(|m| m.eq_ignore_ascii_case("firewalld"));
    let has_iptables_legacy = meta
        .active_managers
        .iter()
        .any(|m| m.eq_ignore_ascii_case("iptables-legacy"));

    if has_ufw || has_firewalld {
        let managers = [
            has_ufw.then_some("ufw"),
            has_firewalld.then_some("firewalld"),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(", ");

        match mode {
            CoexistenceMode::ObserveOnly => {
                blockers.push(DriverDiagnostic {
                    code: DriverDiagnosticCode::CoexistenceManagerActive,
                    severity: DiagnosticSeverity::Blocker,
                    item_id: None,
                    field: Some("coexistenceMode".into()),
                    message: format!(
                        "Gerenciador de firewall ativo detectado ({managers}) em modo Somente Observação. Escolha 'Importar e migrar' ou 'Conviver em tabela isolada'."
                    ),
                    fallback_behavior: Some("Nenhuma regra será aplicada até escolher o modo de convivência.".into()),
                });
            }
            CoexistenceMode::CoexistIsolatedTable => {
                warnings.push(DriverDiagnostic {
                    code: DriverDiagnosticCode::CoexistenceManagerActive,
                    severity: DiagnosticSeverity::Warning,
                    item_id: None,
                    field: Some("coexistenceMode".into()),
                    message: format!(
                        "Gerenciador ativo ({managers}) convivendo com a tabela isolada inet netmonitor_fw: pacotes precisam ser aceitos por ambos os firewalls."
                    ),
                    fallback_behavior: Some("Mantendo tabelas externas intactas (sem flush ruleset).".into()),
                });
            }
            CoexistenceMode::TakeoverAfterImport => {
                warnings.push(DriverDiagnostic {
                    code: DriverDiagnosticCode::CoexistenceManagerActive,
                    severity: DiagnosticSeverity::Info,
                    item_id: None,
                    field: Some("coexistenceMode".into()),
                    message: format!(
                        "Migração a partir de {managers}: após confirmar o commit-confirm, desabilite o serviço anterior para evitar filtragem duplicada."
                    ),
                    fallback_behavior: None,
                });
            }
        }
    }

    if has_iptables_legacy {
        warnings.push(DriverDiagnostic {
            code: DriverDiagnosticCode::CoexistenceIptablesLegacyActive,
            severity: DiagnosticSeverity::Warning,
            item_id: None,
            field: None,
            message: "Regras em iptables-legacy detectadas em paralelo ao nftables. O kernel avalia os dois subsistemas separadamente.".into(),
            fallback_behavior: Some("Recomendado migrar o host para iptables-nft.".into()),
        });
    }

    if meta.docker_detected {
        warnings.push(DriverDiagnostic {
            code: DriverDiagnosticCode::CoexistenceDockerDetected,
            severity: DiagnosticSeverity::Info,
            item_id: None,
            field: None,
            message: "Docker detectado: a tabela inet netmonitor_fw preserva ip docker-bridges/ip nat e delega bridges de container em forward (priority filter - 5).".into(),
            fallback_behavior: Some("Use uma zona com papel 'container' para restringir portas publicadas por containers.".into()),
        });
    }
}

/// Constrói resumos [`UnmanagedFirewallInfo`] a partir das tabelas detectadas no `nft -j`
/// e dos gerenciadores reportados pelo ambiente.
#[must_use]
pub fn summarize_unmanaged(
    table_owners: &[(String, String, u32)],
    meta: &TargetEnvironmentMeta,
) -> Vec<UnmanagedFirewallInfo> {
    let mut out = Vec::new();
    for (owner, table_label, rules_count) in table_owners {
        let active = meta
            .active_managers
            .iter()
            .any(|m| m.eq_ignore_ascii_case(owner))
            || *rules_count > 0;
        let summary = match owner.as_str() {
            "docker" => format!(
                "Regras de rede/NAT do Docker ({table_label}) — preservadas automaticamente."
            ),
            "ufw" => format!("UFW ativo em {table_label} ({rules_count} regra(s))."),
            "firewalld" => format!("firewalld ativo em {table_label} ({rules_count} regra(s))."),
            "fail2ban" => format!("Fail2ban ativo em {table_label} — preservado automaticamente."),
            "iptables-nft" => {
                format!(
                    "Tabela traduzida por iptables-nft ({table_label}, {rules_count} regra(s))."
                )
            }
            _ => format!("Tabela nftables externa {table_label} ({rules_count} regra(s))."),
        };
        out.push(UnmanagedFirewallInfo {
            manager: owner.clone(),
            active,
            summary,
            rules_count: *rules_count,
        });
    }

    for mgr in &meta.active_managers {
        if !out
            .iter()
            .any(|item| item.manager.eq_ignore_ascii_case(mgr))
        {
            out.push(UnmanagedFirewallInfo {
                manager: mgr.clone(),
                active: true,
                summary: format!("Serviço de firewall '{mgr}' detectado como ativo no host."),
                rules_count: 0,
            });
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detecta_bridges_de_container() {
        assert!(is_container_interface("docker0"));
        assert!(is_container_interface("br-0123456789ab"));
        assert!(is_container_interface("veth1a2b3c"));
        assert!(!is_container_interface("eth0"));
        assert!(!is_container_interface("br-lan"));
    }

    #[test]
    fn agente_em_netns_isolado_gera_blocker() {
        let meta = TargetEnvironmentMeta {
            in_container: true,
            isolated_netns: true,
            has_cap_net_admin: false,
            ..Default::default()
        };
        let (mut w, mut b) = (Vec::new(), Vec::new());
        evaluate_environment(&meta, CoexistenceMode::CoexistIsolatedTable, &mut w, &mut b);
        assert_eq!(b.len(), 1);
        assert_eq!(b[0].code, DriverDiagnosticCode::AgentIsolatedNetns);
    }

    #[test]
    fn ufw_em_observe_only_bloqueia_e_em_coexist_avisa() {
        let meta = TargetEnvironmentMeta {
            active_managers: vec!["ufw".into()],
            has_cap_net_admin: true,
            firewall_backend_version: Some("1.0.6".into()),
            ..Default::default()
        };
        let (mut w1, mut b1) = (Vec::new(), Vec::new());
        evaluate_environment(&meta, CoexistenceMode::ObserveOnly, &mut w1, &mut b1);
        assert_eq!(b1.len(), 1);
        assert_eq!(b1[0].code, DriverDiagnosticCode::CoexistenceManagerActive);

        let (mut w2, mut b2) = (Vec::new(), Vec::new());
        evaluate_environment(
            &meta,
            CoexistenceMode::CoexistIsolatedTable,
            &mut w2,
            &mut b2,
        );
        assert!(b2.is_empty());
        assert_eq!(w2.len(), 1);
        assert_eq!(w2[0].code, DriverDiagnosticCode::CoexistenceManagerActive);
    }
}
