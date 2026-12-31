//! O acesso ao equipamento que a Rede oferece ao núcleo
//! ([`netmonitor_core::devices::access::DeviceAccess`]): a identidade SNMP, o
//! leitor de Wi-Fi, a credencial salva (ADR 016) e a shell SSH/Telnet que a
//! ativação do log usa. Registrado pelo ponto de montagem.

use std::net::IpAddr;

use agent_protocol::device_io::{DeviceIoCall, DeviceIoReply, Endpoint, Login, TransportKind};
use async_trait::async_trait;
use loco_rs::app::AppContext;
use netmonitor_core::{
    agents::hub::AgentHub,
    devices::{
        access::{
            CredentialView, DeviceAccess, DeviceShell, DeviceSshMode, DeviceSshOutput,
            SecretStorage, SnmpSystemInfo,
        },
        snmp_credentials::SnmpCredentials,
    },
    models::devices,
    shared::errors::{AppError, AppResult},
};
use sea_orm::{DatabaseConnection, EntityTrait};

use crate::{
    plugins::{
        self, credentials,
        transport::{
            agent::AgentTransport,
            local::LocalTransport,
            shell::{ssh, telnet},
            DeviceTransport,
        },
    },
    snmp::{
        client::{SnmpClient, SnmpConfig},
        collectors::{collect_hardware, collect_system},
    },
};

/// O acesso da Rede.
pub struct NetworkDeviceAccess;

/// Lê a identidade SNMP do equipamento — `sysDescr` **e** `sysObjectId`.
///
/// Os dois, e não só a descrição: o `sysObjectId` é o número de empresa da
/// IANA, e num equipamento cuja descrição é o `uname` genérico ele é a única
/// evidência que ainda diz alguma coisa.
///
/// Falha vira `None` — é um palpite, e um agente SNMP fora do ar não pode
/// impedir a tela de abrir.
pub async fn snmp_identity(host: IpAddr, credentials: &SnmpCredentials) -> Option<SnmpSystemInfo> {
    let mut config = SnmpConfig::from_credentials(host.to_string(), 161, credentials);
    // Teto curto: isto roda na abertura de um diálogo, não num ciclo de coleta.
    config.timeout_ms = 1_500;
    let client = SnmpClient::new(config);
    let mut identidade = collect_system(&client).await.ok()?;
    if let Ok((fabricante, modelo)) = collect_hardware(&client).await {
        identidade.hardware_vendor = fabricante;
        identidade.hardware_model = modelo;
    }
    Some(identidade)
}

/// Uma das duas sessões interativas.
enum Shell {
    Ssh(Box<ssh::Shell>),
    Telnet(Box<telnet::Shell>),
}

#[async_trait]
impl DeviceShell for Shell {
    async fn send_line(&mut self, line: &str) -> AppResult<()> {
        match self {
            Self::Ssh(shell) => shell.envia_linha(line).await,
            Self::Telnet(shell) => shell.envia_linha(line).await,
        }
    }

    async fn read_until_silent(&mut self) -> AppResult<String> {
        match self {
            Self::Ssh(shell) => shell.le_ate_silenciar().await,
            Self::Telnet(shell) => shell.le_ate_silenciar().await,
        }
    }

    async fn close(self: Box<Self>) {
        match *self {
            Self::Ssh(shell) => shell.encerra().await,
            Self::Telnet(shell) => shell.encerra().await,
        }
    }
}

#[async_trait]
impl DeviceAccess for NetworkDeviceAccess {
    async fn snmp_identity(
        &self,
        host: IpAddr,
        credentials: &SnmpCredentials,
    ) -> Option<SnmpSystemInfo> {
        snmp_identity(host, credentials).await
    }

    async fn has_wifi_reader(&self, db: &DatabaseConnection, device_id: i64) -> AppResult<bool> {
        Ok(crate::plugins::wifi_source::for_device(db, device_id)
            .await?
            .is_some())
    }

    async fn stored_login(
        &self,
        db: &DatabaseConnection,
        device_id: i64,
        kind: TransportKind,
    ) -> AppResult<Login> {
        credentials::stored_login(db, device_id, kind).await
    }

    async fn remember_login(
        &self,
        db: &DatabaseConnection,
        device_id: i64,
        kind: TransportKind,
        login: &Login,
        port: Option<u16>,
    ) -> AppResult<CredentialView> {
        credentials::remember_login(db, device_id, kind, login, port).await
    }

    async fn device_saved(&self, ctx: &AppContext, device: &devices::Model) {
        if let Err(error) = plugins::service::activate_for_device(&ctx.db, device).await {
            tracing::warn!(%error, device_id = device.id, "falha ao ligar plugins compatíveis");
        }
        // Sem sistema declarado, vale o que o equipamento mostrar (SSH/SNMP, ou
        // o Decisor) — e não o fabricante do cadastro. A sonda leva segundos:
        // em segundo plano, e o menu Aplicativos sabe pelo SSE se algo ligou.
        if device.operating_system.is_none() {
            plugins::identity::refresh_in_background(ctx, device.clone());
        }
    }

    async fn open_shell(
        &self,
        kind: TransportKind,
        host: IpAddr,
        port: u16,
        login: &Login,
    ) -> AppResult<Box<dyn DeviceShell>> {
        match kind {
            TransportKind::Ssh => Ok(Box::new(Shell::Ssh(Box::new(
                ssh::abre(host, port, login).await?,
            )))),
            TransportKind::Telnet => Ok(Box::new(Shell::Telnet(Box::new(
                telnet::abre(
                    host,
                    port,
                    &login.username,
                    login.password.as_deref().unwrap_or_default(),
                )
                .await?,
            )))),
            TransportKind::Http => Err(AppError::validation(
                "A credencial HTTP não abre shell: use a de SSH ou Telnet.",
            )),
        }
    }

    async fn exec_ssh(
        &self,
        ctx: &AppContext,
        device_id: i64,
        command: &str,
        timeout_ms: u64,
        mode: DeviceSshMode,
    ) -> AppResult<DeviceSshOutput> {
        let device = devices::Entity::find_by_id(device_id)
            .one(&ctx.db)
            .await?
            .ok_or_else(|| AppError::not_found("Dispositivo não encontrado."))?;
        let ip = device
            .ip_address
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                AppError::business_rule("O dispositivo não possui endereço IP cadastrado.")
            })?;

        if mode == DeviceSshMode::BackgroundKeyOnly {
            let creds = credentials::list(&ctx.db, device_id).await?;
            let has_dedicated_key = creds.iter().any(|view| {
                view.kind == TransportKind::Ssh
                    && view.storage == SecretStorage::Key
                    && view.has_stored_secret
            });
            if !has_dedicated_key {
                return Err(AppError::MissingCredential {
                    device_id,
                    transport: "ssh",
                    message:
                        "Operação em segundo plano exige acesso dedicado por chave SSH (ADR 016)."
                            .into(),
                });
            }
        }

        let resolved = credentials::resolve(&ctx.db, device_id, &[TransportKind::Ssh]).await?;
        let profile = resolved
            .credentials
            .ssh
            .ok_or_else(|| AppError::MissingCredential {
                device_id,
                transport: "ssh",
                message: "Nenhuma credencial SSH cadastrada para este dispositivo.".into(),
            })?;

        let transport: std::sync::Arc<dyn DeviceTransport> = match resolved.via_probe_id {
            None => LocalTransport::shared("central")?,
            Some(probe_id) => {
                let session = AgentHub::from_context(ctx)?.get(probe_id).ok_or_else(|| {
                    AppError::ServiceUnavailable(
                        "O agente remoto responsável pelo equipamento está desconectado.".into(),
                    )
                })?;
                std::sync::Arc::new(AgentTransport::new(session)?)
            }
        };

        let reply = transport
            .execute(&DeviceIoCall::SshExec {
                endpoint: Endpoint {
                    host: ip.to_owned(),
                    port: profile.port,
                },
                login: profile.login,
                command: command.to_owned(),
                timeout_ms,
            })
            .await?;

        let DeviceIoReply::Exec {
            stdout,
            stderr,
            exit_code,
            ..
        } = reply
        else {
            return Err(AppError::Internal(anyhow::anyhow!(
                "resposta inesperada ao executar SSH via DeviceTransport"
            )));
        };

        Ok(DeviceSshOutput {
            stdout,
            stderr,
            exit_code,
        })
    }
}
