//! Execução de uma ação de plugin num equipamento real.
//!
//! Cada execução vira uma linha em `plugin_runs` — com parâmetros, resultado e
//! transcript já sem segredos — e é acompanhada pelo SSE global:
//!
//! * `plugin:run_started` / `plugin:run_finished` — o estado da execução;
//! * `plugin:run_output` — cada acesso ao equipamento, à medida que acontece;
//! * `plugin:run_progress` — amostra de andamento (`device.ssh_live` com
//!   `progress`, `device.progress`), efêmera: nunca é gravada;
//! * `plugin:approval_required` — quando o gate pede aprovação (ver `gate`).
//!
//! O mesmo caminho serve à tela (em segundo plano, [`spawn`]), à IA e à
//! validação funcional (esperando o fim, [`run`]) — e a outro serviço, como o
//! teste de enlace (ver [`super::invoke`]).

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, OnceLock},
};

use loco_rs::app::AppContext;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, QueryOrder,
    QuerySelect, Set,
};
use serde_json::{json, Value};
use tokio::sync::mpsc::UnboundedSender;
use tokio_util::sync::CancellationToken;

use super::{
    compat::DeviceFacts,
    credentials,
    effect::{self, Effect},
    gate::{AccessGate, AllowAll, ApprovalContext, InteractiveGate},
    manifest::{PluginAction, PluginManifest, TransportKind, DETECT_ACTION},
    package::{CompatEntry, PluginPackage},
    params,
    runtime::{
        self, DeviceInfo, ExecutionContext, ExecutionOutcome, Extras, LibraryPlugin, Limits,
        Observer, ProgressObserver, ProgressSample, TranscriptEntry,
    },
    service::{self, status},
    settings, testing,
    transport::{
        agent::AgentTransport,
        local::{LocalTransport, CONNECTION_LOST},
        shell::SEM_ACESSO,
        DeviceTransport,
    },
};
use crate::{central::Central, dtos::plugins::PluginRunView, package_mirror::MirrorAccess};
use netmonitor_core::{
    agents::hub::AgentHub,
    audit::{AuditAction, AuditActor, AuditEntryInput, AuditService, ResourceType},
    devices::systems,
    events::EventBus,
    models::{devices, plugin_runs, plugins},
    shared::errors::{AppError, AppResult},
};

pub const RUN_STARTED_EVENT: &str = "plugin:run_started";
pub const RUN_OUTPUT_EVENT: &str = "plugin:run_output";
/// Um acesso começou (o que está rodando agora; ainda sem resposta).
pub const RUN_STEP_EVENT: &str = "plugin:run_step";
pub const RUN_FINISHED_EVENT: &str = "plugin:run_finished";
/// Amostra de andamento, `{ runId, deviceId, flow, bps, tMs }` — efêmera.
pub const RUN_PROGRESS_EVENT: &str = "plugin:run_progress";

/// Ação sintética que registra a suíte funcional.
pub const VALIDATION_ACTION: &str = "validate";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    User,
    Ai,
    /// Chamada autorizada pelo servidor MCP (apenas plugins ativos, ADR 024).
    Mcp,
    Validation,
    /// Parte de uma ação de frota (vários equipamentos).
    Fleet,
    /// Uma etapa de um teste de enlace (ADR 015).
    LinkTest,
    /// A leitura periódica dos clientes Wi-Fi vigiados.
    WifiWatch,
    /// A leitura do mapa Wi-Fi aberto (tempo real, só com alguém olhando).
    WifiMap,
}

impl Origin {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Ai => "ai",
            Self::Mcp => "mcp",
            Self::Validation => "validation",
            Self::Fleet => "fleet",
            Self::LinkTest => "link_test",
            Self::WifiWatch => "wifi_watch",
            Self::WifiMap => "wifi_map",
        }
    }

    /// Quem executou, para a auditoria.
    const fn actor(self) -> &'static str {
        match self {
            Self::Ai => "A IA",
            Self::Mcp => "O cliente MCP",
            Self::User => "O operador",
            Self::Validation => "A validação",
            Self::Fleet => "A frota",
            Self::LinkTest => "O teste de enlace",
            Self::WifiWatch => "O vigia de Wi-Fi",
            Self::WifiMap => "O mapa Wi-Fi",
        }
    }
}

/// Como os acessos desta execução são aprovados.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Approval {
    /// Tudo liberado (plugin ativo pela tela, ou IA com modo automático).
    Auto,
    /// Cada acesso pausa e espera o operador.
    PerCall,
}

/// A política da nota do módulo `gate`, num lugar só.
#[must_use]
pub fn approval_for(plugin: &plugins::Model, origin: Origin, ai_auto_accept: bool) -> Approval {
    let active = plugin.status == status::ACTIVE;
    match origin {
        Origin::Ai if ai_auto_accept => Approval::Auto,
        Origin::User
        | Origin::Mcp
        | Origin::Validation
        | Origin::Fleet
        | Origin::LinkTest
        | Origin::WifiWatch
        | Origin::WifiMap
        | Origin::Ai
            if active =>
        {
            Approval::Auto
        }
        _ => Approval::PerCall,
    }
}

pub struct RunSpec {
    pub plugin: plugins::Model,
    pub device: devices::Model,
    pub action: String,
    pub params: Value,
    pub origin: Origin,
    pub user_id: Option<i64>,
    /// Motivo declarado (IA), repassado a cada pedido de aprovação.
    pub reason: Option<String>,
    pub approval: Approval,
    /// Lote de frota a que a execução pertence.
    pub batch_id: Option<i64>,
}

/// Uma execução pronta para rodar: linha criada, credenciais resolvidas.
pub struct Prepared {
    run: plugin_runs::Model,
    spec: RunSpec,
    package: PluginPackage,
    transport: Arc<dyn DeviceTransport>,
    credentials: runtime::Credentials,
    extras: Extras,
    cancel: CancellationToken,
    /// Desiste só da espera pela vez no equipamento.
    queue_cancel: CancellationToken,
    /// Quem pediu a execução e quer as amostras de andamento (além do SSE).
    progress: Option<UnboundedSender<ProgressSample>>,
}

impl Prepared {
    #[must_use]
    pub const fn run_id(&self) -> i64 {
        self.run.id
    }

    /// Entrega a `sender` cada amostra de andamento da execução.
    #[must_use]
    pub fn with_progress(mut self, sender: UnboundedSender<ProgressSample>) -> Self {
        self.progress = Some(sender);
        self
    }

    /// Cancelar `parent` cancela esta execução (o cancelamento de um teste de
    /// enlace chega à etapa em andamento). `POST /plugin-runs/{id}/cancel`
    /// continua valendo só para ela.
    #[must_use]
    pub fn cancelled_by(mut self, parent: &CancellationToken) -> Self {
        self.cancel = parent.child_token();
        lock_cancellations().insert(self.run.id, self.cancel.clone());
        self
    }

    /// Cancelar `token` antes de a execução começar no equipamento a cancela;
    /// depois, não a interrompe mais.
    #[must_use]
    pub fn leaving_queue_by(mut self, token: CancellationToken) -> Self {
        self.queue_cancel = token;
        self
    }
}

impl Drop for Prepared {
    fn drop(&mut self) {
        lock_cancellations().remove(&self.run.id);
    }
}

struct CancellationGuard(i64);

impl Drop for CancellationGuard {
    fn drop(&mut self) {
        lock_cancellations().remove(&self.0);
    }
}

fn cancellations() -> &'static Mutex<HashMap<i64, CancellationToken>> {
    static TOKENS: OnceLock<Mutex<HashMap<i64, CancellationToken>>> = OnceLock::new();
    TOKENS.get_or_init(Mutex::default)
}

fn lock_cancellations() -> std::sync::MutexGuard<'static, HashMap<i64, CancellationToken>> {
    cancellations()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Pede o cancelamento. `false` quando a execução já acabou.
#[must_use]
pub fn cancel(run_id: i64) -> bool {
    lock_cancellations()
        .get(&run_id)
        .map(CancellationToken::cancel)
        .is_some()
}

/// O que ficou "rodando" depois de o servidor reiniciar no meio.
pub(super) const INTERRUPTED: &str =
    "O servidor foi reiniciado durante a execução. Confira como o equipamento ficou antes de repetir.";

/// Idade a partir da qual uma execução "rodando" que não é deste processo é
/// dada como perdida: mais que o teto de uma execução. Uma mais nova pode ser
/// de outro processo da central.
const LOST_AFTER_MINUTES: i64 = 30;

pub(super) fn is_lost(
    last_sign: sea_orm::prelude::DateTimeWithTimeZone,
    now: chrono::DateTime<chrono::Utc>,
) -> bool {
    now.signed_duration_since(last_sign) > chrono::Duration::minutes(LOST_AFTER_MINUTES)
}

/// Encerra a linha de uma execução que ninguém mais acompanha — só se ela
/// ainda estiver "rodando": o desfecho de verdade, gravado agora há pouco,
/// vale mais. Se ela rodar em outro processo, o de lá sobrescreve este.
async fn settle<C: ConnectionTrait>(
    db: &C,
    run: plugin_runs::Model,
    status: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> AppResult<plugin_runs::Model> {
    plugin_runs::Entity::update_many()
        .set(plugin_runs::ActiveModel {
            status: Set(status.to_owned()),
            error: Set(Some(INTERRUPTED.to_owned())),
            finished_at: Set(Some(now.into())),
            updated_at: Set(now.into()),
            ..Default::default()
        })
        .filter(plugin_runs::Column::Id.eq(run.id))
        .filter(plugin_runs::Column::Status.eq("running"))
        .exec(db)
        .await?;
    plugin_runs::Entity::find_by_id(run.id)
        .one(db)
        .await?
        .ok_or_else(|| AppError::not_found("Execução não encontrada."))
}

async fn settle_if_lost<C: ConnectionTrait>(
    db: &C,
    run: plugin_runs::Model,
    now: chrono::DateTime<chrono::Utc>,
) -> AppResult<plugin_runs::Model> {
    if run.status == "running"
        && is_lost(run.updated_at, now)
        && !lock_cancellations().contains_key(&run.id)
    {
        return settle(db, run, "failed", now).await;
    }
    Ok(run)
}

/// O pedido de parar vindo da tela: cancela a execução em andamento ou
/// encerra a que um reinício deixou "rodando". `false` quando ela já acabou.
///
/// # Errors
///
/// Execução inexistente ou erro do banco.
pub async fn request_cancel(
    ctx: &AppContext,
    run_id: i64,
    now: chrono::DateTime<chrono::Utc>,
) -> AppResult<bool> {
    if cancel(run_id) {
        return Ok(true);
    }
    let run = plugin_runs::Entity::find_by_id(run_id)
        .one(&ctx.db)
        .await?
        .ok_or_else(|| AppError::not_found("Execução não encontrada."))?;
    if run.status != "running" {
        return Ok(false);
    }
    let settled = settle(&ctx.db, run, "cancelled", now).await?;
    if let Ok(bus) = EventBus::from_context(ctx) {
        bus.publish_ephemeral(RUN_FINISHED_EVENT, json!({ "run": view(&settled, None) }));
    }
    Ok(true)
}

/// A vez de alterar um equipamento.
type DeviceTurn = Arc<tokio::sync::Mutex<()>>;

fn device_turn(device_id: i64) -> DeviceTurn {
    static TURNS: OnceLock<Mutex<HashMap<i64, DeviceTurn>>> = OnceLock::new();
    let mut turns = TURNS
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    turns.retain(|_, turn| Arc::strong_count(turn) > 1);
    turns.entry(device_id).or_default().clone()
}

/// Espera a vez de alterar o equipamento: duas alterações juntas misturariam
/// os comandos (o `uci commit` de uma gravaria a metade da outra). Leitura não
/// espera. `Err` quando a execução é cancelada na fila — por `cancel`, dela
/// mesma, ou por `queue_cancel`, que só vale até aqui.
async fn wait_turn(
    device_id: i64,
    effect: Effect,
    cancel: &CancellationToken,
    queue_cancel: &CancellationToken,
    observer: &Observer,
) -> Result<Option<tokio::sync::OwnedMutexGuard<()>>, String> {
    if queue_cancel.is_cancelled() {
        cancel.cancel();
        return Err(runtime::CANCELLED.into());
    }
    if effect != Effect::Write {
        return Ok(None);
    }
    let turn = device_turn(device_id);
    if let Ok(guard) = turn.clone().try_lock_owned() {
        return Ok(Some(guard));
    }
    observer(&TranscriptEntry {
        seq: 0,
        kind: format!("{}wait", runtime::STEP_PREFIX),
        request: "Esperando outra alteração neste equipamento terminar".into(),
        effect: None,
        status: None,
        output: String::new(),
        duration_ms: 0,
        origin: "central".into(),
        at: chrono::Utc::now().to_rfc3339(),
    });
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(runtime::CANCELLED.into()),
        () = queue_cancel.cancelled() => {
            cancel.cancel();
            Err(runtime::CANCELLED.into())
        }
        guard = turn.lock_owned() => Ok(Some(guard)),
    }
}

const HALF_APPLIED: &str = "A ação já tinha começado a alterar o equipamento: confira como ele \
                            ficou antes de repetir.";

/// A ação foi cortada (cancelada, sem tempo, conexão caída, acesso negado)
/// depois de mandar alterações? O erro que o próprio plugin levanta não conta:
/// quem o escreveu já tratou a volta.
fn left_half_applied(transcript: &[TranscriptEntry], error: &str, cancelled: bool) -> bool {
    let unreachable =
        |entry: &TranscriptEntry| entry.kind == "error" && entry.output.contains(SEM_ACESSO);
    let sent = transcript.iter().any(|entry| {
        entry.effect == Some(Effect::Write) && entry.kind != "denied" && !unreachable(entry)
    });
    let cut = cancelled
        || error.contains(runtime::OUT_OF_TIME)
        || transcript
            .iter()
            .rev()
            .find(|entry| entry.kind != "log")
            .is_some_and(|last| {
                matches!(last.kind.as_str(), "error" | "denied")
                    || (last.kind == "ssh" && last.status == Some(i64::from(CONNECTION_LOST)))
            });
    sent && cut
}

fn explain_cut(transcript: &[TranscriptEntry], error: String, cancelled: bool) -> String {
    if left_half_applied(transcript, &error, cancelled) {
        format!("{}. {HALF_APPLIED}", error.trim_end_matches('.'))
    } else {
        error
    }
}

pub(super) async fn transport_for(
    ctx: &AppContext,
    via_probe_id: Option<i64>,
) -> AppResult<Arc<dyn DeviceTransport>> {
    match via_probe_id {
        None => Ok(LocalTransport::shared("central")?),
        Some(probe_id) => {
            let session = AgentHub::from_context(ctx)
                .ok()
                .and_then(|hub| hub.get(probe_id))
                .ok_or_else(|| {
                    AppError::business_rule(
                        "O agente remoto escolhido para este equipamento não está conectado.",
                    )
                })?;
            Ok(Arc::new(AgentTransport::new(session)?))
        }
    }
}

fn action_of<'a>(package: &'a PluginPackage, action: &str) -> AppResult<&'a PluginAction> {
    package
        .manifest
        .action(action)
        .ok_or_else(|| AppError::not_found(format!("O plugin não tem a ação `{action}`.")))
}

/// Valida, resolve credenciais e transporte e cria a linha da execução.
///
/// # Errors
///
/// Plugin desativado/em quarentena, exclusivo de outro equipamento, ação ou
/// parâmetros inválidos, equipamento sem IP, credencial ausente, agente fora.
pub async fn prepare(ctx: &AppContext, spec: RunSpec) -> AppResult<Prepared> {
    match spec.plugin.status.as_str() {
        status::DISABLED => return Err(AppError::business_rule("O plugin está desativado.")),
        status::QUARANTINE => {
            return Err(AppError::business_rule(
                "O plugin está em quarentena: aceite a revisão de segurança antes de executá-lo.",
            ))
        }
        _ => {}
    }
    if spec
        .plugin
        .device_id
        .is_some_and(|device_id| device_id != spec.device.id)
    {
        return Err(AppError::business_rule(
            "Este plugin é exclusivo de outro equipamento.",
        ));
    }
    let ip = device_ip(&spec.device)?;

    let package = service::package_of(&spec.plugin)?;
    let mut spec = spec;
    // Parâmetro `secret` (a senha de uma rede Wi-Fi) chega em claro ao
    // script, mas o banco guarda a máscara e o runtime a esconde da saída.
    let mut secret_params = Vec::new();
    let mut stored_params = spec.params.clone();
    if spec.action != VALIDATION_ACTION {
        let action = action_of(&package, &spec.action)?;
        // Segredo revelado não passa por aqui: esta execução grava saída e
        // transcrição e publica no SSE (ver `reveal`).
        if action.reveals {
            return Err(AppError::business_rule(super::reveal::ONLY_HERE));
        }
        spec.params = params::validate(action.params.as_ref(), &spec.params)
            .map_err(|errors| AppError::validation(errors.join("; ")))?;
        params::reject_masked(action.params.as_ref(), &spec.params)
            .map_err(AppError::validation)?;
        secret_params = params::secret_values(action.params.as_ref(), &spec.params);
        stored_params = params::mask_secrets(action.params.as_ref(), &spec.params);
    }
    let resolved =
        credentials::resolve(&ctx.db, spec.device.id, &package.manifest.transports).await?;
    let transport = transport_for(ctx, resolved.via_probe_id).await?;
    let mut extras = load_extras(&ctx.db, &spec.plugin, &package, spec.device.id).await?;
    extras.secrets.extend(secret_params);
    // A central fala direto com o equipamento: ele a alcança de volta pela
    // porta publicada da API, e o espelho de pacotes fica à disposição do
    // script. Pelo agente remoto, o roteador do outro site não chega aqui.
    if resolved.via_probe_id.is_none() {
        extras.package_mirror = Some(MirrorAccess::new(
            Central::from_context(ctx)?.published_api_port(ctx),
        ));
    }

    let run = insert_run(
        &ctx.db,
        NewRun {
            plugin_id: Some(spec.plugin.id),
            device: &spec.device,
            user_id: spec.user_id,
            action: &spec.action,
            origin: spec.origin,
            params: stored_params,
            batch_id: spec.batch_id,
        },
    )
    .await?;
    audit_execution(
        &ctx.db,
        spec.user_id,
        (ResourceType::Plugin, spec.plugin.id, &spec.plugin.name),
        spec.origin,
        &format!("`{}`", spec.action),
        &spec.device,
        &ip,
        spec.reason.as_deref(),
    )
    .await;

    let cancel = CancellationToken::new();
    lock_cancellations().insert(run.id, cancel.clone());
    Ok(Prepared {
        run,
        spec,
        package,
        transport,
        credentials: resolved.credentials,
        extras,
        cancel,
        queue_cancel: CancellationToken::new(),
        progress: None,
    })
}

/// Configuração guardada e plugins reaproveitados (`uses`) da execução.
///
/// # Errors
///
/// Erro do banco ou de decifra da configuração.
pub async fn load_extras<C: ConnectionTrait>(
    db: &C,
    plugin: &plugins::Model,
    package: &PluginPackage,
    device_id: i64,
) -> AppResult<Extras> {
    let mut extras = Extras::default();
    if package.manifest.settings.is_some() {
        let effective = settings::effective(db, plugin, Some(device_id)).await?;
        extras.settings = effective.value;
        extras.secrets = effective.secrets;
    }
    extras.library = load_library(db, &package.manifest.uses).await?;
    Ok(extras)
}

/// Os plugins ativos que `uses` cita, para `device.use_plugin`.
///
/// # Errors
///
/// Erro do banco.
pub async fn load_library<C: ConnectionTrait>(
    db: &C,
    uses: &[String],
) -> AppResult<Vec<LibraryPlugin>> {
    if uses.is_empty() {
        return Ok(Vec::new());
    }
    let rows = plugins::Entity::find()
        .filter(plugins::Column::Slug.is_in(uses.to_vec()))
        .filter(plugins::Column::Status.eq(status::ACTIVE))
        .filter(plugins::Column::DeviceId.is_null())
        .order_by_desc(plugins::Column::Id)
        .all(db)
        .await?;
    let mut latest_by_slug: HashMap<String, plugins::Model> = HashMap::new();
    for model in rows {
        latest_by_slug.entry(model.slug.clone()).or_insert(model);
    }
    let mut library = Vec::with_capacity(latest_by_slug.len());
    for slug in uses {
        if let Some(model) = latest_by_slug.get(slug) {
            let package = service::package_of(model)?;
            library.push(LibraryPlugin {
                slug: slug.clone(),
                manifest: package.manifest,
                script: package.script,
            });
        }
    }
    Ok(library)
}

pub(super) fn device_ip(device: &devices::Model) -> AppResult<String> {
    let ip = device
        .ip_address
        .clone()
        .filter(|ip| !ip.trim().is_empty())
        .ok_or_else(|| AppError::business_rule("O equipamento não tem endereço IP cadastrado."))?;
    ip.parse::<std::net::IpAddr>()
        .map_err(|_| AppError::business_rule(format!("Endereço inválido: {ip}")))?;
    Ok(ip)
}

/// Uma execução prestes a começar (a linha de auditoria em `plugin_runs`).
struct NewRun<'a> {
    plugin_id: Option<i64>,
    device: &'a devices::Model,
    user_id: Option<i64>,
    action: &'a str,
    origin: Origin,
    params: Value,
    batch_id: Option<i64>,
}

async fn insert_run<C: ConnectionTrait>(db: &C, run: NewRun<'_>) -> AppResult<plugin_runs::Model> {
    Ok(plugin_runs::ActiveModel {
        plugin_id: Set(run.plugin_id),
        device_id: Set(run.device.id),
        user_id: Set(run.user_id),
        action: Set(run.action.chars().take(64).collect()),
        origin: Set(run.origin.as_str().to_owned()),
        status: Set("running".to_owned()),
        params: Set(Some(run.params)),
        output: Set(None),
        transcript: Set(json!([])),
        error: Set(None),
        finished_at: Set(None),
        batch_id: Set(run.batch_id),
        ..Default::default()
    }
    .insert(db)
    .await?)
}

#[allow(clippy::too_many_arguments)]
async fn audit_execution<C: ConnectionTrait>(
    db: &C,
    user_id: Option<i64>,
    (resource_type, resource_id, label): (ResourceType, i64, &str),
    origin: Origin,
    what: &str,
    device: &devices::Model,
    ip: &str,
    reason: Option<&str>,
) {
    let _ = AuditService::new(db)
        .log(
            AuditActor {
                user_id,
                ..AuditActor::default()
            },
            AuditEntryInput {
                action: AuditAction::Execute,
                resource_type,
                resource_id: Some(resource_id),
                resource_label: Some(label.to_owned()),
                description: Some(format!(
                    "{} executou {what} em {} ({ip}){}",
                    origin.actor(),
                    device.name,
                    reason
                        .map(|reason| format!(" — motivo: {reason}"))
                        .unwrap_or_default()
                )),
                changes: None,
            },
        )
        .await;
}

pub(super) fn device_info(device: &devices::Model) -> DeviceInfo {
    let facts = DeviceFacts::from_device(device);
    DeviceInfo {
        id: device.id,
        name: device.name.clone(),
        ip: device.ip_address.clone().unwrap_or_default(),
        vendor: facts.vendor,
        model: facts.model,
        platform: facts.platform,
        firmware: facts.firmware,
    }
}

struct Shared {
    bus: Option<EventBus>,
    run_id: i64,
    device_id: i64,
    progress: Option<UnboundedSender<ProgressSample>>,
}

impl Shared {
    /// Amostras vão ao SSE (efêmeras — não há o que reidratar de uma
    /// execução que já acabou) e a quem pediu a execução.
    fn progress_observer(self: &Arc<Self>) -> ProgressObserver {
        let shared = self.clone();
        Arc::new(move |sample: &ProgressSample| {
            if let Some(bus) = &shared.bus {
                bus.publish_ephemeral(
                    RUN_PROGRESS_EVENT,
                    json!({
                        "runId": shared.run_id,
                        "deviceId": shared.device_id,
                        "flow": sample.flow,
                        "bps": sample.bps,
                        "tMs": sample.t_ms,
                    }),
                );
            }
            if let Some(sender) = &shared.progress {
                // Quem pediu pode ter desistido de ouvir; a execução segue.
                let _ = sender.send(*sample);
            }
        })
    }

    fn observer(self: &Arc<Self>) -> Observer {
        let shared = self.clone();
        Arc::new(move |entry: &TranscriptEntry| {
            if let Some(bus) = &shared.bus {
                let event = if entry.kind.starts_with(runtime::STEP_PREFIX) {
                    RUN_STEP_EVENT
                } else {
                    RUN_OUTPUT_EVENT
                };
                bus.publish_ephemeral(
                    event,
                    json!({ "runId": shared.run_id, "deviceId": shared.device_id, "entry": entry }),
                );
            }
        })
    }
}

impl Prepared {
    fn gate(&self, bus: Option<EventBus>) -> Arc<dyn AccessGate> {
        match self.spec.approval {
            Approval::Auto => Arc::new(AllowAll),
            Approval::PerCall => Arc::new(InteractiveGate::new(
                ApprovalContext {
                    run_id: self.run.id,
                    device_id: self.spec.device.id,
                    device_name: self.spec.device.name.clone(),
                    plugin_name: self.spec.plugin.name.clone(),
                    action: self.spec.action.clone(),
                },
                bus,
                self.cancel.clone(),
            )),
        }
    }

    fn context(
        &self,
        effect: Effect,
        gate: Arc<dyn AccessGate>,
        (observer, progress): (Observer, ProgressObserver),
    ) -> ExecutionContext {
        ExecutionContext {
            extras: self.extras.clone(),
            device: device_info(&self.spec.device),
            transports: self.package.manifest.transports.clone(),
            action_effect: effect,
            reason: self.spec.reason.clone(),
            credentials: self.credentials.clone(),
            transport: self.transport.clone(),
            gate,
            cancel: self.cancel.clone(),
            observer: Some(observer),
            progress: Some(progress),
            limits: Limits::default(),
        }
    }
}

/// Executa até o fim e devolve a linha atualizada.
///
/// # Errors
///
/// Só erro do banco ao gravar o desfecho — falha da ação vira `failed` na
/// linha, não erro aqui.
pub async fn run(ctx: &AppContext, prepared: Prepared) -> AppResult<plugin_runs::Model> {
    let bus = EventBus::from_context(ctx).ok();
    let shared = Arc::new(Shared {
        bus: bus.clone(),
        run_id: prepared.run.id,
        device_id: prepared.spec.device.id,
        progress: prepared.progress.clone(),
    });
    if let Some(bus) = &bus {
        bus.publish_ephemeral(
            RUN_STARTED_EVENT,
            json!({ "run": view(&prepared.run, Some(&prepared.spec.plugin.name)) }),
        );
    }
    let gate = prepared.gate(bus.clone());
    let observer = (shared.observer(), shared.progress_observer());

    let (output, transcript) = if prepared.spec.action == VALIDATION_ACTION {
        validate_suite(ctx, &prepared, gate, observer).await
    } else {
        let action = action_of(&prepared.package, &prepared.spec.action)?.clone();
        let device_id = prepared.spec.device.id;
        let turn = wait_turn(
            device_id,
            action.effect,
            &prepared.cancel,
            &prepared.queue_cancel,
            &observer.0,
        )
        .await;
        let outcome = match turn {
            Ok(_turn) => {
                runtime::execute(
                    &prepared.package.script,
                    &action.id,
                    prepared.spec.params.clone(),
                    prepared.context(action.effect, gate, observer),
                )
                .await
            }
            Err(cancelled) => ExecutionOutcome {
                output: Err(cancelled),
                transcript: Vec::new(),
            },
        };
        if action.id == DETECT_ACTION {
            if let Ok(output) = &outcome.output {
                remember_detection(
                    &ctx.db,
                    &prepared.spec.device,
                    &prepared.package.manifest,
                    output,
                )
                .await;
            }
        }
        (outcome.output, outcome.transcript)
    };

    lock_cancellations().remove(&prepared.run.id);
    let cancelled = prepared.cancel.is_cancelled();
    let mut active: plugin_runs::ActiveModel = prepared.run.clone().into();
    active.transcript = Set(serde_json::to_value(&transcript).unwrap_or_else(|_| json!([])));
    active.finished_at = Set(Some(chrono::Utc::now().into()));
    match output {
        Ok(output) => {
            active.status = Set("succeeded".to_owned());
            active.output = Set(Some(output));
        }
        Err(error) => {
            active.status = Set(if cancelled { "cancelled" } else { "failed" }.to_owned());
            active.error = Set(Some(explain_cut(&transcript, error, cancelled)));
        }
    }
    let finished = active.update(&ctx.db).await?;
    if let Some(bus) = &bus {
        bus.publish_ephemeral(
            RUN_FINISHED_EVENT,
            json!({ "run": view(&finished, Some(&prepared.spec.plugin.name)) }),
        );
    }
    Ok(finished)
}

/// Executa em segundo plano; o desfecho chega pelo SSE.
pub fn spawn(ctx: AppContext, prepared: Prepared) -> i64 {
    let run_id = prepared.run_id();
    tokio::spawn(async move {
        if let Err(error) = run(&ctx, prepared).await {
            tracing::warn!(%error, run_id, "falha ao gravar o desfecho da execução do plugin");
        }
    });
    run_id
}

/// O `detect` devolveu firmware (e talvez modelo): vale guardar no cadastro,
/// porque é disso que a compatibilidade depende. Plugin de um sistema só que
/// leu o firmware no equipamento também **provou** o sistema — vira a
/// observação (`observed_os`), que vale mais que o fabricante do cadastro.
async fn remember_detection<C: ConnectionTrait>(
    db: &C,
    device: &devices::Model,
    manifest: &PluginManifest,
    output: &Value,
) {
    let text = |key: &str| {
        output
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(|value| value.chars().take(64).collect::<String>())
    };
    let firmware = text("firmware");
    let model = text("model");
    if firmware.is_none() && model.is_none() {
        return;
    }
    let mut active: devices::ActiveModel = device.clone().into();
    if let (Some(firmware), [platform]) = (&firmware, manifest.matcher.platforms.as_slice()) {
        active.observed_os = Set(Some(platform.clone()));
        active.observed_os_source = Set(Some(systems::source::PLUGIN.to_owned()));
        active.observed_os_reason = Set(Some(format!(
            "o plugin \"{}\" leu o sistema no equipamento (versão {firmware})",
            manifest.name
        )));
    }
    if let Some(firmware) = firmware {
        active.firmware_version = Set(Some(firmware));
    }
    if device
        .model
        .as_deref()
        .is_none_or(|current| current.trim().is_empty())
    {
        if let Some(model) = model {
            active.model = Set(Some(model));
        }
    }
    if let Err(error) = active.update(db).await {
        tracing::warn!(%error, device_id = device.id, "não foi possível gravar o firmware detectado");
    }
}

/// Roda a suíte funcional e grava a entrada de compatibilidade.
async fn validate_suite(
    ctx: &AppContext,
    prepared: &Prepared,
    gate: Arc<dyn AccessGate>,
    observer: (Observer, ProgressObserver),
) -> (Result<Value, String>, Vec<TranscriptEntry>) {
    let package = &prepared.package;
    if package.tests.functional.is_empty() {
        return (Err("o plugin não tem testes funcionais".into()), Vec::new());
    }
    let mut transcript = Vec::new();
    let mut cases = Vec::new();
    let mut detected: Option<Value> = None;
    // Equipamento fora do ar, senha errada ou acesso negado não dizem nada
    // sobre o plugin funcionar nele.
    let mut inconclusive = false;
    for test in &package.tests.functional {
        let Some(action) = package.manifest.action(&test.action) else {
            cases.push(
                json!({ "action": test.action, "passed": false, "message": "ação inexistente" }),
            );
            continue;
        };
        if action.effect == Effect::Write && !action.safe_to_retest {
            cases.push(json!({ "action": test.action, "passed": false,
                               "message": "ação de escrita fora da suíte funcional" }));
            continue;
        }
        if action.reveals {
            cases.push(json!({ "action": test.action, "passed": false,
                               "message": "ação que revela segredo fora da suíte funcional" }));
            continue;
        }
        let params = match params::validate(action.params.as_ref(), &test.params) {
            Ok(params) => params,
            Err(errors) => {
                cases.push(
                    json!({ "action": test.action, "passed": false, "message": errors.join("; ") }),
                );
                continue;
            }
        };
        let turn = wait_turn(
            prepared.spec.device.id,
            action.effect,
            &prepared.cancel,
            &prepared.queue_cancel,
            &observer.0,
        )
        .await;
        if turn.is_err() {
            break;
        }
        let outcome = runtime::execute(
            &package.script,
            &action.id,
            params,
            prepared.context(action.effect, gate.clone(), observer.clone()),
        )
        .await;
        drop(turn);
        inconclusive |= outcome.output.is_err()
            && outcome
                .transcript
                .iter()
                .any(|entry| matches!(entry.kind.as_str(), "error" | "denied"));
        transcript.extend(outcome.transcript);
        let verdict = outcome.output.and_then(|output| {
            if action.id == DETECT_ACTION {
                detected = Some(output.clone());
            }
            testing::check_functional(test, &output)
        });
        cases.push(json!({
            "action": test.action,
            "passed": verdict.is_ok(),
            "message": verdict.err(),
        }));
        if prepared.cancel.is_cancelled() {
            break;
        }
    }
    if let Some(output) = &detected {
        remember_detection(
            &ctx.db,
            &prepared.spec.device,
            &prepared.package.manifest,
            output,
        )
        .await;
    }
    if prepared.cancel.is_cancelled() {
        return (Err(runtime::CANCELLED.into()), transcript);
    }
    let passed = cases
        .iter()
        .all(|case| case.get("passed").and_then(Value::as_bool) == Some(true));

    // A compatibilidade descreve o equipamento como o `detect` o viu agora.
    let device = devices::Entity::find_by_id(prepared.spec.device.id)
        .one(&ctx.db)
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| prepared.spec.device.clone());
    let facts = DeviceFacts::from_device(&device);
    let entry = CompatEntry {
        platform: Some(facts.platform),
        vendor: facts.vendor,
        model: facts.model,
        firmware: facts.firmware,
        status: if passed { "passed" } else { "failed" }.to_owned(),
        validated_at: chrono::Utc::now().to_rfc3339(),
        plugin_version: package.manifest.version.clone(),
        run_id: Some(prepared.run.id),
    };
    if passed || !inconclusive {
        if let Err(error) =
            service::record_compatibility(&ctx.db, prepared.spec.plugin.id, entry).await
        {
            tracing::warn!(%error, "não foi possível gravar a compatibilidade");
        }
    }
    let output = json!({ "passed": passed, "cases": cases });
    if passed {
        (Ok(output), transcript)
    } else {
        (
            Err(format!(
                "a validação falhou: {}",
                cases
                    .iter()
                    .filter(|case| case.get("passed").and_then(Value::as_bool) != Some(true))
                    .filter_map(|case| {
                        Some(format!(
                            "{} ({})",
                            case.get("action")?.as_str()?,
                            case.get("message")?.as_str().unwrap_or("falhou")
                        ))
                    })
                    .collect::<Vec<_>>()
                    .join("; ")
            )),
            transcript,
        )
    }
}

/// Um acesso avulso da IA — um comando ou uma requisição, sem plugin. É o
/// que ela usa para explorar o equipamento enquanto escreve um plugin.
#[derive(Debug, Clone)]
pub enum AdHocRequest {
    Ssh { command: String },
    Telnet { command: String },
    Http { request: Value },
}

impl AdHocRequest {
    #[must_use]
    pub const fn transport(&self) -> TransportKind {
        match self {
            Self::Ssh { .. } => TransportKind::Ssh,
            Self::Telnet { .. } => TransportKind::Telnet,
            Self::Http { .. } => TransportKind::Http,
        }
    }

    /// O efeito provável, pela mesma classificação do runtime.
    #[must_use]
    pub fn classified_effect(&self) -> Effect {
        match self {
            Self::Ssh { command } | Self::Telnet { command } => effect::classify_command(command),
            Self::Http { request } => {
                let method = request
                    .get("method")
                    .and_then(Value::as_str)
                    .unwrap_or("GET");
                if request.get("login").and_then(Value::as_bool) == Some(true)
                    && method.eq_ignore_ascii_case("POST")
                {
                    Effect::Read
                } else {
                    effect::classify_http(method)
                }
            }
        }
    }

    fn params(&self) -> Value {
        match self {
            Self::Ssh { command } => json!({ "kind": "ssh", "command": command }),
            Self::Telnet { command } => json!({ "kind": "telnet", "command": command }),
            Self::Http { request } => json!({ "kind": "http", "request": request }),
        }
    }
}

/// O "plugin" de uma chamada só: repassa o pedido ao `device`, pelas mesmas
/// portas (transporte, efeito, credencial, máscara) de um plugin de verdade.
const AD_HOC_SCRIPT: &str = r#"
fn access(device, params) {
    if params.kind == "ssh" { return device.ssh(params.command); }
    if params.kind == "telnet" { return device.telnet(params.command); }
    device.http(params.request)
}
"#;

pub struct AdHocSpec {
    pub device: devices::Model,
    pub request: AdHocRequest,
    /// Efeito declarado; vale o maior entre ele e o classificado.
    pub effect: Effect,
    pub reason: Option<String>,
    pub user_id: Option<i64>,
}

/// Executa um acesso avulso já aprovado (confirmação da ferramenta ou modo
/// automático) e espera o fim.
///
/// # Errors
///
/// Equipamento sem IP, credencial ausente, agente fora ou erro do banco. A
/// falha do acesso em si vira `failed` na linha, não erro aqui.
pub async fn run_ad_hoc(ctx: &AppContext, spec: AdHocSpec) -> AppResult<plugin_runs::Model> {
    let ip = device_ip(&spec.device)?;
    let transport_kind = spec.request.transport();
    let resolved = credentials::resolve(&ctx.db, spec.device.id, &[transport_kind]).await?;
    let transport = transport_for(ctx, resolved.via_probe_id).await?;
    let effect = spec.effect.max(spec.request.classified_effect());
    let run = insert_run(
        &ctx.db,
        NewRun {
            plugin_id: None,
            device: &spec.device,
            user_id: spec.user_id,
            action: transport_kind.as_str(),
            origin: Origin::Ai,
            params: spec.request.params(),
            batch_id: None,
        },
    )
    .await?;
    audit_execution(
        &ctx.db,
        spec.user_id,
        (ResourceType::Device, spec.device.id, &spec.device.name),
        Origin::Ai,
        &format!(
            "um acesso {} ({})",
            transport_kind.as_str().to_uppercase(),
            effect.as_str()
        ),
        &spec.device,
        &ip,
        spec.reason.as_deref(),
    )
    .await;

    let bus = EventBus::from_context(ctx).ok();
    let shared = Arc::new(Shared {
        bus: bus.clone(),
        run_id: run.id,
        device_id: spec.device.id,
        progress: None,
    });
    let cancel = CancellationToken::new();
    lock_cancellations().insert(run.id, cancel.clone());
    let _cancel_guard = CancellationGuard(run.id);
    let observer = shared.observer();
    let context = ExecutionContext {
        extras: Extras::default(),
        device: device_info(&spec.device),
        transports: vec![transport_kind],
        action_effect: effect,
        reason: spec.reason.clone(),
        credentials: resolved.credentials,
        transport,
        gate: Arc::new(AllowAll),
        cancel: cancel.clone(),
        observer: Some(observer.clone()),
        progress: None,
        limits: Limits::default(),
    };
    let queue_cancel = CancellationToken::new();
    let turn = wait_turn(spec.device.id, effect, &cancel, &queue_cancel, &observer).await;
    let outcome = match turn {
        Ok(_turn) => {
            runtime::execute(AD_HOC_SCRIPT, "access", spec.request.params(), context).await
        }
        Err(cancelled) => ExecutionOutcome {
            output: Err(cancelled),
            transcript: Vec::new(),
        },
    };
    lock_cancellations().remove(&run.id);

    let mut active: plugin_runs::ActiveModel = run.into();
    active.transcript =
        Set(serde_json::to_value(&outcome.transcript).unwrap_or_else(|_| json!([])));
    active.finished_at = Set(Some(chrono::Utc::now().into()));
    match outcome.output {
        Ok(output) => {
            active.status = Set("succeeded".to_owned());
            active.output = Set(Some(output));
        }
        Err(error) => {
            let status = if cancel.is_cancelled() {
                "cancelled"
            } else {
                "failed"
            };
            active.status = Set(status.to_owned());
            active.error = Set(Some(explain_cut(
                &outcome.transcript,
                error,
                cancel.is_cancelled(),
            )));
        }
    }
    let finished = active.update(&ctx.db).await?;
    if let Some(bus) = &bus {
        bus.publish_ephemeral(RUN_FINISHED_EVENT, json!({ "run": view(&finished, None) }));
    }
    Ok(finished)
}

#[must_use]
pub fn view(run: &plugin_runs::Model, plugin_name: Option<&str>) -> PluginRunView {
    PluginRunView {
        id: run.id,
        plugin_id: run.plugin_id,
        plugin_name: plugin_name.map(str::to_owned),
        device_id: run.device_id,
        action: run.action.clone(),
        origin: run.origin.clone(),
        status: run.status.clone(),
        params: run.params.clone(),
        output: run.output.clone(),
        transcript: serde_json::from_value(run.transcript.clone()).unwrap_or_default(),
        error: run.error.clone(),
        created_at: run.created_at.to_rfc3339(),
        finished_at: run.finished_at.map(|at| at.to_rfc3339()),
    }
}

/// As últimas execuções de um equipamento.
///
/// # Errors
///
/// Erro do banco.
pub async fn recent<C: ConnectionTrait>(
    db: &C,
    device_id: i64,
    limit: u64,
) -> AppResult<Vec<PluginRunView>> {
    let now = chrono::Utc::now();
    let mut runs = Vec::new();
    for run in plugin_runs::Entity::find()
        .filter(plugin_runs::Column::DeviceId.eq(device_id))
        .order_by_desc(plugin_runs::Column::Id)
        .limit(limit)
        .all(db)
        .await?
    {
        runs.push(settle_if_lost(db, run, now).await?);
    }
    let plugin_ids: Vec<i64> = runs
        .iter()
        .filter_map(|run| run.plugin_id)
        .collect::<std::collections::HashSet<_>>()
        .into_iter()
        .collect();
    let names: HashMap<i64, String> = if plugin_ids.is_empty() {
        HashMap::new()
    } else {
        plugins::Entity::find()
            .select_only()
            .column(plugins::Column::Id)
            .column(plugins::Column::Name)
            .filter(plugins::Column::Id.is_in(plugin_ids))
            .into_tuple::<(i64, String)>()
            .all(db)
            .await?
            .into_iter()
            .collect()
    };
    Ok(runs
        .iter()
        .map(|run| {
            view(
                run,
                run.plugin_id
                    .and_then(|id| names.get(&id))
                    .map(String::as_str),
            )
        })
        .collect())
}

/// # Errors
///
/// Execução inexistente.
pub async fn find_view<C: ConnectionTrait>(db: &C, run_id: i64) -> AppResult<PluginRunView> {
    let run = plugin_runs::Entity::find_by_id(run_id)
        .one(db)
        .await?
        .ok_or_else(|| AppError::not_found("Execução não encontrada."))?;
    let run = settle_if_lost(db, run, chrono::Utc::now()).await?;
    let name = match run.plugin_id {
        Some(id) => plugins::Entity::find_by_id(id)
            .one(db)
            .await?
            .map(|p| p.name),
        None => None,
    };
    Ok(view(&run, name.as_deref()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plugin(status: &str) -> plugins::Model {
        plugins::Model {
            id: 1,
            slug: "x".into(),
            name: "x".into(),
            version: "1.0.0".into(),
            description: None,
            scope: "model".into(),
            device_id: None,
            source: "user".into(),
            status: status.into(),
            manifest: json!({}),
            script: String::new(),
            usage: String::new(),
            compatibility: json!([]),
            tests: json!({}),
            review: None,
            checksum: String::new(),
            last_test_at: None,
            last_test_ok: None,
            auto_enable: false,
            created_at: chrono::Utc::now().into(),
            updated_at: chrono::Utc::now().into(),
        }
    }

    #[test]
    fn politica_de_aprovacao() {
        assert_eq!(
            approval_for(&plugin("active"), Origin::User, false),
            Approval::Auto
        );
        assert_eq!(
            approval_for(&plugin("draft"), Origin::User, false),
            Approval::PerCall
        );
        assert_eq!(
            approval_for(&plugin("tested"), Origin::Validation, false),
            Approval::PerCall
        );
        assert_eq!(
            approval_for(&plugin("draft"), Origin::Ai, false),
            Approval::PerCall
        );
        assert_eq!(
            approval_for(&plugin("draft"), Origin::Ai, true),
            Approval::Auto
        );
        assert_eq!(
            approval_for(&plugin("active"), Origin::Ai, false),
            Approval::Auto
        );
        assert_eq!(
            approval_for(&plugin("active"), Origin::LinkTest, false),
            Approval::Auto
        );
        assert_eq!(
            approval_for(&plugin("draft"), Origin::LinkTest, false),
            Approval::PerCall
        );
        assert_eq!(Origin::LinkTest.as_str(), "link_test");
    }

    fn entry(kind: &str, effect: Effect, status: Option<i64>, output: &str) -> TranscriptEntry {
        TranscriptEntry {
            seq: 0,
            kind: kind.into(),
            request: "uci set x".into(),
            effect: Some(effect),
            status,
            output: output.into(),
            duration_ms: 0,
            origin: "central".into(),
            at: String::new(),
        }
    }

    /// O teste de enlace não interrompe o `serve` no meio, mas quem cancela o
    /// teste não pode ficar preso à alteração de outro no equipamento.
    #[tokio::test]
    async fn cancelar_na_fila_vale_mesmo_para_quem_nao_para_no_meio() {
        const DEVICE: i64 = -77;
        let observer: Observer = Arc::new(|_| {});
        let (run, queue) = (CancellationToken::new(), CancellationToken::new());
        let busy = wait_turn(DEVICE, Effect::Write, &run, &queue, &observer)
            .await
            .unwrap();
        let waiting = wait_turn(DEVICE, Effect::Write, &run, &queue, &observer);
        let give_up = async {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            queue.cancel();
        };
        let (turn, ()) = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            tokio::join!(waiting, give_up)
        })
        .await
        .expect("não espera a outra alteração terminar");
        assert!(turn.is_err());
        assert!(run.is_cancelled(), "a linha sai como cancelada");
        drop(busy);
    }

    #[test]
    fn corte_depois_de_alterar_avisa_que_ficou_pela_metade() {
        let wrote = entry("ssh", Effect::Write, Some(0), "");
        let read = entry("ssh", Effect::Read, Some(0), "");
        let fell = entry(
            "error",
            Effect::Write,
            None,
            "O equipamento não respondeu em 30 s.",
        );
        let lost = entry("ssh", Effect::Write, Some(255), "");
        let out = entry(
            "error",
            Effect::Write,
            None,
            &format!("{SEM_ACESSO}: recusou"),
        );
        let warned = |entries: &[&TranscriptEntry], error: &str, cancelled| {
            let entries: Vec<_> = entries.iter().map(|entry| (*entry).clone()).collect();
            explain_cut(&entries, error.into(), cancelled).contains("confira como ele")
        };
        assert!(warned(&[&wrote], runtime::CANCELLED, true));
        assert!(warned(&[&wrote], runtime::OUT_OF_TIME, false));
        assert!(warned(&[&wrote, &out], "caiu", false));
        assert!(
            warned(&[&fell], "não respondeu", false),
            "pode ter sido aplicado"
        );
        assert!(warned(&[&lost], "saiu com 255", false));

        assert!(!warned(&[&read], runtime::CANCELLED, true), "só leu");
        assert!(!warned(&[&out], "fora do ar", false), "nem chegou lá");
        assert!(
            !warned(&[&wrote], "a senha é curta", false),
            "erro do plugin"
        );
    }
}
