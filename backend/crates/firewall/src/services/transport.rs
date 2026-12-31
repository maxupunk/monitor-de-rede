//! Adaptadores de transporte para os drivers de firewall (ADR 036 §2).
//!
//! Constrói [`TargetHandle`] conectando:
//! - Alvos `LinuxAgent` ao `AgentHub` (`Command::Firewall { call }`, protocolo 15);
//! - Alvos `OpenwrtDevice` e `MikrotikDevice` ao `DeviceAccess::exec_ssh` (ADR 016).
//!
//! Para testes de requisição ponta a ponta sem rede real, permite injetar um
//! [`TargetHandleFactory`] opcional no `shared_store` do `AppContext`.

use std::{sync::Arc, time::Duration};

use agent_protocol::{firewall::FirewallCall, policy::Permission, Command};
use async_trait::async_trait;
use loco_rs::app::AppContext;
use netmonitor_core::{
    agents::hub::AgentHub,
    devices::access::{self as device_access, DeviceSshMode},
    shared::errors::{AppError, AppResult},
};

use crate::{
    driver::{FirewallAgentCaller, SshExecOutput, SshExecutor, TargetHandle},
    entities::firewall_targets,
    model::{AgentFirewallPermission, DriverKind, TargetKind},
};

/// Implementação real de [`FirewallAgentCaller`] sobre [`AgentHub`].
pub struct HubAgentFirewallCaller {
    hub: AgentHub,
    probe_id: i64,
}

impl HubAgentFirewallCaller {
    #[must_use]
    pub const fn new(hub: AgentHub, probe_id: i64) -> Self {
        Self { hub, probe_id }
    }
}

#[async_trait]
impl FirewallAgentCaller for HubAgentFirewallCaller {
    async fn call(&self, call: FirewallCall, timeout_ms: u64) -> AppResult<serde_json::Value> {
        let session = self.hub.get(self.probe_id).ok_or_else(|| {
            AppError::service_unavailable(
                "O agente do servidor está offline. Verifique a conexão do agente e tente novamente.",
            )
        })?;
        let value = session
            .request(
                Command::Firewall { call },
                Duration::from_millis(timeout_ms),
            )
            .await
            .map_err(AppError::from)?;
        Ok(value)
    }
}

/// Implementação real de [`SshExecutor`] sobre [`device_access::DeviceAccess::exec_ssh`].
pub struct DeviceAccessSshExecutor {
    ctx: AppContext,
    device_id: i64,
    mode: DeviceSshMode,
}

impl DeviceAccessSshExecutor {
    #[must_use]
    pub fn new(ctx: AppContext, device_id: i64, mode: DeviceSshMode) -> Self {
        Self {
            ctx,
            device_id,
            mode,
        }
    }
}

#[async_trait]
impl SshExecutor for DeviceAccessSshExecutor {
    async fn exec(&self, command: &str, timeout_ms: u64) -> AppResult<SshExecOutput> {
        let access = device_access::required(&self.ctx)?;
        let out = access
            .exec_ssh(&self.ctx, self.device_id, command, timeout_ms, self.mode)
            .await?;
        Ok(SshExecOutput {
            stdout: out.stdout,
            stderr: out.stderr,
            exit_code: out.exit_code,
        })
    }
}

type TestHandleFactory =
    Arc<dyn Fn(&firewall_targets::Model) -> Option<TargetHandle> + Send + Sync>;

/// Gancho injetável no `shared_store` para substituir a criação de [`TargetHandle`]
/// em testes de integração/requisição sem rede ou agente real.
#[derive(Clone)]
pub struct TestHandleOverride {
    factory: TestHandleFactory,
}

impl TestHandleOverride {
    #[must_use]
    pub fn new<F>(factory: F) -> Self
    where
        F: Fn(&firewall_targets::Model) -> Option<TargetHandle> + Send + Sync + 'static,
    {
        Self {
            factory: Arc::new(factory),
        }
    }

    pub fn install(ctx: &AppContext, factory: Self) {
        ctx.shared_store.insert(factory);
    }

    #[must_use]
    pub fn resolve(ctx: &AppContext, target: &firewall_targets::Model) -> Option<TargetHandle> {
        ctx.shared_store
            .get::<Self>()
            .and_then(|hook| (hook.factory)(target))
    }
}

/// Converte a string armazenada em [`TargetKind`].
///
/// # Errors
///
/// `Internal` se o valor no banco estiver corrompido.
pub fn parse_target_kind(raw: &str) -> AppResult<TargetKind> {
    match raw {
        "linux_agent" => Ok(TargetKind::LinuxAgent),
        "openwrt_device" => Ok(TargetKind::OpenwrtDevice),
        "mikrotik_device" => Ok(TargetKind::MikrotikDevice),
        other => Err(AppError::Internal(anyhow::anyhow!(
            "target_kind desconhecido no banco: {other}"
        ))),
    }
}

/// Converte a string armazenada em [`DriverKind`].
///
/// # Errors
///
/// `Internal` se o valor no banco estiver corrompido.
pub fn parse_driver_kind(raw: &str) -> AppResult<DriverKind> {
    match raw {
        "debian_nftables" => Ok(DriverKind::DebianNftables),
        "openwrt_fw4" => Ok(DriverKind::OpenwrtFw4),
        "mikrotik_routeros" => Ok(DriverKind::MikrotikRouterOs),
        other => Err(AppError::Internal(anyhow::anyhow!(
            "driver_kind desconhecido no banco: {other}"
        ))),
    }
}

/// Indica se há um dublê de teste instalado no `shared_store` para este alvo.
#[must_use]
pub fn has_test_handle_override(ctx: &AppContext, target: &firewall_targets::Model) -> bool {
    TestHandleOverride::resolve(ctx, target).is_some()
}

/// Constrói um [`TargetHandle`] pronto para despacho ao driver correspondente.
///
/// # Errors
///
/// `Validation` se o alvo não tiver `probe_id`/`device_id` compatível ou
/// `ServiceUnavailable` se o `AgentHub` não estiver disponível.
pub fn build_target_handle(
    ctx: &AppContext,
    target: &firewall_targets::Model,
    ssh_mode: DeviceSshMode,
) -> AppResult<TargetHandle> {
    if let Some(overridden) = TestHandleOverride::resolve(ctx, target) {
        return Ok(overridden);
    }

    let target_kind = parse_target_kind(&target.target_kind)?;
    let driver_kind = parse_driver_kind(&target.driver_kind)?;

    match target_kind {
        TargetKind::LinuxAgent => {
            let probe_id = target.probe_id.ok_or_else(|| {
                AppError::validation("Alvo Linux não possui agente (probeId) vinculado.")
            })?;
            let hub = AgentHub::from_context(ctx)?;
            Ok(TargetHandle {
                target_id: target.id,
                target_kind,
                driver_kind,
                probe_id: Some(probe_id),
                device_id: target.device_id,
                ssh: None,
                agent: Some(Arc::new(HubAgentFirewallCaller::new(hub, probe_id))),
            })
        }
        TargetKind::OpenwrtDevice | TargetKind::MikrotikDevice => {
            let device_id = target.device_id.ok_or_else(|| {
                AppError::validation(
                    "Alvo de roteador não possui dispositivo (deviceId) vinculado.",
                )
            })?;
            Ok(TargetHandle {
                target_id: target.id,
                target_kind,
                driver_kind,
                probe_id: target.probe_id,
                device_id: Some(device_id),
                ssh: Some(Arc::new(DeviceAccessSshExecutor::new(
                    ctx.clone(),
                    device_id,
                    ssh_mode,
                ))),
                agent: None,
            })
        }
    }
}

/// Estado de conectividade e permissão efetiva de um agente Linux no `AgentHub`.
#[derive(Debug, Clone)]
pub struct AgentLivePermission {
    pub online: bool,
    pub permission: AgentFirewallPermission,
    pub policy_names: Vec<String>,
}

/// Consulta o `AgentHub` para determinar conectividade e permissão anunciada pelo agente.
#[must_use]
pub fn inspect_agent_permission(ctx: &AppContext, probe_id: i64) -> AgentLivePermission {
    let Ok(hub) = AgentHub::from_context(ctx) else {
        return AgentLivePermission {
            online: false,
            permission: AgentFirewallPermission::None,
            policy_names: Vec::new(),
        };
    };
    let Some(session) = hub.get(probe_id) else {
        return AgentLivePermission {
            online: false,
            permission: AgentFirewallPermission::None,
            policy_names: Vec::new(),
        };
    };

    let permission = if session.allows(Permission::Firewall) {
        AgentFirewallPermission::Write
    } else if session.allows(Permission::FirewallRead) {
        AgentFirewallPermission::Read
    } else {
        AgentFirewallPermission::None
    };

    let policy_names = session
        .hello
        .policy
        .iter()
        .map(|p| p.as_str().to_owned())
        .collect();

    AgentLivePermission {
        online: true,
        permission,
        policy_names,
    }
}
