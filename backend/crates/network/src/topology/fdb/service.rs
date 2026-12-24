//! Orquestração de coleta FDB (SNMP + SSH via `DeviceTransport`) e resolução
//! de topologia com debounce e publicação SSE (`topology:updated`).

use std::{
    collections::{BTreeMap, HashMap},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
};

use chrono::{DateTime, Utc};
use futures::{stream, StreamExt};
use loco_rs::{app::AppContext, environment::Environment};
use sea_orm::{ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, QueryOrder};

use super::{
    coordinator::{
        FdbAttemptCooldown, FdbCoordinator, FDB_ATTEMPT_COOLDOWN, MAX_CONCURRENT_FDB_COLLECTIONS,
    },
    snmp_adapter::{observations_from_snmp, SNMP_OWNED_SOURCES},
    store::replace_device_observations,
    FdbCollectorAdapter, FdbCollectorRegistry, FdbObservation, FdbSourceKind,
};
use crate::{
    plugins::{
        credentials,
        manifest::TransportKind,
        transport::{
            agent::AgentTransport, is_reachable_target, local::LocalTransport, DeviceTransport,
            Endpoint, Login,
        },
    },
    snmp::{
        client::{SnmpClient, SnmpConfig},
        collectors::{collect_fdb, SnmpFdbEntry},
    },
};
use netmonitor_core::{
    agents::hub::AgentHub,
    devices::access::{DedicatedAccess, DedicatedPlatform, SecretStorage},
    models::{
        _entities::{
            device_credentials as credentials_entity, device_interfaces as interfaces_entity,
        },
        device_credentials, device_interfaces, devices,
    },
    shared::errors::{AppError, AppResult},
};

/// Resolve transporte (`LocalTransport` ou `AgentTransport`), endpoint e login
/// SSH para coleta FDB somente-leitura, retornando `Ok(None)` quando não há
/// credencial utilizável ou o endereço não é privado alcançável.
///
/// Nunca bloqueia nem abre janela de senha; opera apenas com chave dedicada
/// (`SecretStorage::Key`) ou sessão já aberta em memória.
pub(crate) async fn resolve_ssh_access(
    ctx: &AppContext,
    device: &devices::Model,
) -> AppResult<Option<(Arc<dyn DeviceTransport>, Endpoint, Login)>> {
    let Some(ip) = device
        .ip_address
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return Ok(None);
    };
    if !ip.parse().is_ok_and(is_reachable_target) {
        return Ok(None);
    }

    let resolved = match credentials::resolve(&ctx.db, device.id, &[TransportKind::Ssh]).await {
        Ok(resolved) => resolved,
        Err(AppError::MissingCredential { .. }) => return Ok(None),
        Err(error) => return Err(error),
    };
    let Some(profile) = resolved.credentials.ssh else {
        return Ok(None);
    };

    let transport: Arc<dyn DeviceTransport> = match resolved.via_probe_id {
        None => LocalTransport::shared("central")?,
        Some(probe_id) => {
            let Some(session) = AgentHub::from_context(ctx)
                .ok()
                .and_then(|hub| hub.get(probe_id))
            else {
                return Ok(None);
            };
            match AgentTransport::new(session) {
                Ok(agent_transport) => Arc::new(agent_transport),
                Err(_) => return Ok(None),
            }
        }
    };

    Ok(Some((
        transport,
        Endpoint {
            host: ip.to_owned(),
            port: profile.port,
        },
        profile.login,
    )))
}

/// Verifica se o equipamento tem acesso dedicado SSH (`SecretStorage::Key`),
/// retornando `Some(plataforma_dedicada)` quando existir.
async fn dedicated_ssh_platform(
    ctx: &AppContext,
    device_id: i64,
) -> Option<Option<DedicatedPlatform>> {
    let creds = credentials::list(&ctx.db, device_id).await.ok()?;
    creds.into_iter().find_map(|view| {
        (view.kind == TransportKind::Ssh
            && view.storage == SecretStorage::Key
            && view.has_stored_secret)
            .then(|| view.dedicated.map(|info| info.platform))
    })
}

/// Extrai a plataforma gravada em `device_credentials.extra.dedicated`, se houver.
fn credential_dedicated_platform(row: &device_credentials::Model) -> Option<DedicatedPlatform> {
    row.extra
        .as_ref()
        .and_then(|extra| extra.get("dedicated"))
        .and_then(|value| serde_json::from_value::<DedicatedAccess>(value.clone()).ok())
        .map(|dedicated| dedicated.platform)
}

/// Decide se `adapter` se aplica ao dispositivo levando em conta as interfaces
/// cadastradas e, quando conhecida, a plataforma gravada no acesso dedicado SSH.
fn ssh_adapter_matches(
    adapter: &dyn FdbCollectorAdapter,
    device: &devices::Model,
    interfaces: &[device_interfaces::Model],
    dedicated_platform: Option<DedicatedPlatform>,
) -> bool {
    match dedicated_platform {
        Some(DedicatedPlatform::Openwrt) => adapter.name() == "openwrt_ssh",
        Some(DedicatedPlatform::Mikrotik) => adapter.name() == "mikrotik_ssh",
        None => adapter.supports_with_interfaces(device, interfaces),
    }
}

/// Executa uma tentativa individual de adapter respeitando o cooldown de
/// tentativas (sucesso, retorno vazio ou erro). Retorna `true` se o retrato
/// persistido em `device_fdb_entries` mudou.
async fn run_adapter_attempt_with_cooldown<F, Fut>(
    db: &sea_orm::DatabaseConnection,
    device_id: i64,
    adapter_name: &str,
    owned_sources: &[FdbSourceKind],
    cooldown: &FdbAttemptCooldown,
    now: DateTime<Utc>,
    collect: F,
) -> bool
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = AppResult<Option<Vec<FdbObservation>>>>,
{
    // A2: registra a tentativa ANTES de chamar o adapter — aplica cooldown
    // de 5 minutos tanto em sucesso quanto em retorno vazio ou erro!
    if !cooldown.try_claim(device_id, owned_sources, now, FDB_ATTEMPT_COOLDOWN) {
        return false;
    }
    match collect().await {
        Ok(Some(observations)) => {
            match replace_device_observations(db, device_id, owned_sources, &observations).await {
                Ok(outcome) => outcome.changed,
                Err(error) => {
                    tracing::warn!(
                        %error,
                        device_id,
                        adapter = adapter_name,
                        "falha ao persistir observações FDB coletadas via SSH"
                    );
                    false
                }
            }
        }
        Ok(None) => false,
        Err(error) => {
            tracing::debug!(
                %error,
                device_id,
                adapter = adapter_name,
                "falha tolerada na coleta FDB via SSH (em cooldown por 5 min)"
            );
            false
        }
    }
}

/// Executa os adapters SSH elegíveis respeitando o cooldown de **tentativas**
/// (sucesso, retorno vazio ou erro). Retorna `true` se o retrato persistido mudou.
pub(crate) async fn run_ssh_adapters_with_cooldown(
    ctx: &AppContext,
    adapters: &[Arc<dyn FdbCollectorAdapter>],
    device: &devices::Model,
    interfaces: &[device_interfaces::Model],
    dedicated_platform: Option<DedicatedPlatform>,
    cooldown: &FdbAttemptCooldown,
    now: DateTime<Utc>,
) -> bool {
    let mut changed = false;
    for adapter in adapters {
        if !ssh_adapter_matches(adapter.as_ref(), device, interfaces, dedicated_platform) {
            continue;
        }
        changed |= run_adapter_attempt_with_cooldown(
            &ctx.db,
            device.id,
            adapter.name(),
            adapter.owned_sources(),
            cooldown,
            now,
            || adapter.collect(ctx, device),
        )
        .await;
    }
    changed
}

/// Executa a coleta FDB de um equipamento após um poll SNMP (SNMP FDB com
/// cooldown de 5 min e, se vazio/falha, fallback SSH com acesso dedicado e
/// cooldown de tentativas de 5 min).
///
/// Retorna `true` se o retrato FDB do equipamento mudou no banco.
pub async fn collect_device_fdb_after_snmp(
    ctx: &AppContext,
    device: &devices::Model,
    snmp_config: SnmpConfig,
    synced_interfaces: &BTreeMap<i32, device_interfaces::Model>,
    now: DateTime<Utc>,
) -> bool {
    collect_device_fdb_with_snmp_walk(ctx, device, synced_interfaces, now, || async move {
        let client = SnmpClient::new(snmp_config);
        collect_fdb(&client)
            .await
            .map_err(|error| error.to_string())
    })
    .await
}

/// Núcleo de [`collect_device_fdb_after_snmp`] com walk SNMP injetável para
/// testes determinísticos (B5).
///
/// Regras:
/// - `Ok(entries)` não vazio: grava o retrato SNMP (`replace_device_observations`);
/// - `Ok(vec![])`: primeiro avalia o fallback SSH dedicado (ex.: OpenWrt sem
///   `BRIDGE-MIB`); em seguida, remove linhas `snmp_bridge`/`snmp_qbridge`
///   anteriores (sem tocar em linhas SSH), retornando `changed = true` se alguma
///   linha antiga de SNMP foi removida;
/// - `Err(_)`: falha transitória preserva as linhas SNMP anteriores e ainda
///   tenta fallback SSH dedicado.
pub(crate) async fn collect_device_fdb_with_snmp_walk<F, Fut>(
    ctx: &AppContext,
    device: &devices::Model,
    synced_interfaces: &BTreeMap<i32, device_interfaces::Model>,
    now: DateTime<Utc>,
    walk_snmp: F,
) -> bool
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<Vec<SnmpFdbEntry>, String>>,
{
    let coordinator = FdbCoordinator::from_context(ctx);
    let cooldown = coordinator.cooldown();

    // Aplica cooldown de 5 min também à coleta SNMP FDB (M6). Se o SNMP FDB
    // já foi tentado há menos de 5 min, não abre novo walk nem cai para SSH.
    if !cooldown.try_claim(device.id, SNMP_OWNED_SOURCES, now, FDB_ATTEMPT_COOLDOWN) {
        return false;
    }

    let snmp_returned_empty = match walk_snmp().await {
        Ok(entries) if !entries.is_empty() => {
            let observations =
                observations_from_snmp(device.id, &entries, Some(synced_interfaces), now);
            match replace_device_observations(&ctx.db, device.id, SNMP_OWNED_SOURCES, &observations)
                .await
            {
                Ok(outcome) => return outcome.changed,
                Err(error) => {
                    tracing::warn!(
                        %error,
                        device_id = device.id,
                        "falha ao gravar observações FDB coletadas via SNMP"
                    );
                    return false;
                }
            }
        }
        Ok(_) => true,
        Err(error) => {
            tracing::debug!(
                %error,
                device_id = device.id,
                "walk SNMP FDB sem resposta; avaliando fallback SSH dedicado"
            );
            false
        }
    };

    // SNMP FDB retornou vazio ou falhou: tenta fallback SSH se houver chave dedicada.
    let mut changed = false;
    if let Some(dedicated_platform) = dedicated_ssh_platform(ctx, device.id).await {
        let iface_vec: Vec<device_interfaces::Model> =
            synced_interfaces.values().cloned().collect();
        changed |= run_ssh_adapters_with_cooldown(
            ctx,
            FdbCollectorRegistry::ssh_registry().adapters(),
            device,
            &iface_vec,
            dedicated_platform,
            cooldown,
            now,
        )
        .await;
    }

    // B5: walk SNMP `Ok(vazio)` é um retrato válido — limpa linhas `snmp_bridge`
    // / `snmp_qbridge` antigas (nunca toca em `openwrt_ssh`/`mikrotik_ssh`, e é
    // no-op sem transação quando não havia linhas SNMP ou SSH já as substituiu).
    if snmp_returned_empty {
        match replace_device_observations(&ctx.db, device.id, SNMP_OWNED_SOURCES, &[]).await {
            Ok(outcome) => changed |= outcome.changed,
            Err(error) => {
                tracing::warn!(
                    %error,
                    device_id = device.id,
                    "falha ao limpar observações SNMP FDB após walk vazio"
                );
            }
        }
    }

    changed
}

/// Agenda a coleta FDB (SNMP + fallback SSH) e a resolução global:
///
/// - No servidor HTTP / `scheduler_loop` (`FdbCoordinator::is_background_worker_active() == true`):
///   roda em segundo plano (`tokio::spawn` + semáforo + dedup + debounce), fora
///   do tempo medido do monitor SNMP (`poll_device` / `poll_device_monitors`, M6);
/// - Em processos de vida curta (`background_worker_active == false`, ex.:
///   `backend-cli task scheduler_run`): aguarda a coleta FDB e drena a resolução
///   pendente (`coordinator.flush(ctx)`) antes de retornar, garantindo que nenhum
///   trabalho morra com o processo de CLI (B6).
pub async fn schedule_device_fdb_collection(
    ctx: &AppContext,
    device: devices::Model,
    snmp_config: SnmpConfig,
    synced_interfaces: BTreeMap<i32, device_interfaces::Model>,
) {
    if ctx.environment == Environment::Test {
        return;
    }
    schedule_device_fdb_collection_with(ctx, device.id, move |run_ctx, now| async move {
        collect_device_fdb_after_snmp(&run_ctx, &device, snmp_config, &synced_interfaces, now).await
    })
    .await;
}

/// Núcleo de despacho de [`schedule_device_fdb_collection`] com coletor injetável
/// para testes determinísticos sem UDP (B6).
pub(crate) async fn schedule_device_fdb_collection_with<F, Fut>(
    ctx: &AppContext,
    device_id: i64,
    collect: F,
) where
    F: FnOnce(AppContext, DateTime<Utc>) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = bool> + Send,
{
    let coordinator = FdbCoordinator::from_context(ctx);
    let now = Utc::now();
    // Evita até o spawn da task quando o equipamento está em cooldown.
    if coordinator.cooldown().is_in_cooldown(
        device_id,
        SNMP_OWNED_SOURCES,
        now,
        FDB_ATTEMPT_COOLDOWN,
    ) {
        return;
    }
    let Some(in_flight_guard) = coordinator.try_acquire_device(device_id) else {
        return;
    };

    let semaphore = coordinator.collection_semaphore();
    if coordinator.is_background_worker_active() {
        let bg_ctx = ctx.clone();
        tokio::spawn(async move {
            let _device_guard = in_flight_guard;
            let Ok(_permit) = semaphore.acquire_owned().await else {
                return;
            };
            let changed = collect(bg_ctx.clone(), Utc::now()).await;
            if changed {
                coordinator.request_resolve(&bg_ctx);
            } else {
                let _ = coordinator.request_confirming_resolve(&bg_ctx);
            }
        });
    } else {
        let _device_guard = in_flight_guard;
        let Ok(_permit) = semaphore.acquire_owned().await else {
            return;
        };
        let changed = collect(ctx.clone(), Utc::now()).await;
        // Sem worker: muda → resolve; sem mudança → a confirmação periódica
        // (mantém o `last_seen_at` dos enlaces válidos em dia).
        let resolve = if changed {
            coordinator.signal_resolve();
            true
        } else {
            coordinator.request_confirming_resolve(ctx)
        };
        if resolve {
            if let Err(error) = coordinator.flush(ctx).await {
                tracing::warn!(
                    %error,
                    device_id,
                    "falha ao drenar resolução global de topologia MAC/FDB"
                );
            }
        }
    }
}

/// Dispositivos **sem SNMP** (`snmp_enabled = false`) que possuem acesso
/// dedicado SSH (`SecretStorage::Key`) e são suportados por algum adapter SSH
/// (OpenWrt / Linux bridge / MikroTik RouterOS) — B5.
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn eligible_ssh_only_devices<C: ConnectionTrait>(
    db: &C,
) -> AppResult<
    Vec<(
        devices::Model,
        Option<DedicatedPlatform>,
        Vec<device_interfaces::Model>,
    )>,
> {
    let ssh_creds = device_credentials::Entity::find()
        .filter(credentials_entity::Column::Kind.eq(TransportKind::Ssh.as_str()))
        .filter(credentials_entity::Column::Storage.eq(SecretStorage::Key.as_str()))
        .filter(credentials_entity::Column::SecretEncrypted.is_not_null())
        .all(db)
        .await?;
    if ssh_creds.is_empty() {
        return Ok(Vec::new());
    }

    let platform_by_device: HashMap<i64, Option<DedicatedPlatform>> = ssh_creds
        .iter()
        .map(|cred| (cred.device_id, credential_dedicated_platform(cred)))
        .collect();
    let device_ids: Vec<i64> = platform_by_device.keys().copied().collect();

    let candidate_devices = devices::Entity::find()
        .filter(devices::Column::Id.is_in(device_ids.clone()))
        .filter(devices::Column::SnmpEnabled.eq(false))
        .filter(devices::Column::IpAddress.is_not_null())
        .order_by_asc(devices::Column::Id)
        .all(db)
        .await?;
    if candidate_devices.is_empty() {
        return Ok(Vec::new());
    }

    let matched_ids: Vec<i64> = candidate_devices.iter().map(|d| d.id).collect();
    let iface_rows = device_interfaces::Entity::find()
        .filter(interfaces_entity::Column::DeviceId.is_in(matched_ids))
        .all(db)
        .await?;
    let mut ifaces_by_device = HashMap::<i64, Vec<device_interfaces::Model>>::new();
    for iface in iface_rows {
        ifaces_by_device
            .entry(iface.device_id)
            .or_default()
            .push(iface);
    }

    let ssh_registry = FdbCollectorRegistry::ssh_registry();
    let mut eligible = Vec::new();
    for device in candidate_devices {
        if device
            .ip_address
            .as_deref()
            .is_none_or(|ip| ip.trim().is_empty())
        {
            continue;
        }
        let platform = platform_by_device.get(&device.id).copied().flatten();
        let ifaces = ifaces_by_device.remove(&device.id).unwrap_or_default();
        let supported = ssh_registry
            .adapters()
            .iter()
            .any(|adapter| ssh_adapter_matches(adapter.as_ref(), &device, &ifaces, platform));
        if supported {
            eligible.push((device, platform, ifaces));
        }
    }
    Ok(eligible)
}

/// Coleta FDB via SSH para equipamentos elegíveis com `snmp_enabled = false` e
/// acesso dedicado (B5), respeitando o mesmo cooldown de tentativas de 5 min.
///
/// Quando `trigger_debounced` é `true`, sinaliza o worker global com debounce;
/// caso contrário (ex.: execução síncrona em `task scheduler_run` ou teste),
/// executa `resolve_and_persist_fdb_links` diretamente.
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn collect_ssh_only_fdb(
    ctx: &AppContext,
    now: DateTime<Utc>,
    trigger_debounced: bool,
) -> AppResult<usize> {
    let mut targets = eligible_ssh_only_devices(&ctx.db).await?;
    if targets.is_empty() {
        return Ok(0);
    }
    // Peer cortado da VPN não responde até o acesso voltar.
    let blocked =
        netmonitor_core::models::vpn_peers::Entity::blocked_device_ids(&ctx.db, now).await?;
    targets.retain(|(device, ..)| !blocked.contains(&device.id));
    let coordinator = FdbCoordinator::from_context(ctx);
    let adapters = Arc::new(FdbCollectorRegistry::ssh_registry());
    let updated_count = Arc::new(AtomicUsize::new(0));

    stream::iter(targets)
        .for_each_concurrent(
            MAX_CONCURRENT_FDB_COLLECTIONS,
            |(device, platform, ifaces)| {
                let coord = coordinator.clone();
                let adapters = adapters.clone();
                let updated_count = updated_count.clone();
                async move {
                    let Some(_guard) = coord.try_acquire_device(device.id) else {
                        return;
                    };
                    let changed = run_ssh_adapters_with_cooldown(
                        ctx,
                        adapters.adapters(),
                        &device,
                        &ifaces,
                        platform,
                        coord.cooldown(),
                        now,
                    )
                    .await;
                    if changed {
                        updated_count.fetch_add(1, Ordering::Relaxed);
                    }
                }
            },
        )
        .await;

    let changed_devices = updated_count.load(Ordering::Relaxed);
    let background = trigger_debounced && coordinator.is_background_worker_active();
    if changed_devices > 0 {
        if background {
            coordinator.request_resolve(ctx);
        } else {
            coordinator.signal_resolve();
            let _ = coordinator.flush(ctx).await?;
        }
    } else if coordinator.request_confirming_resolve(ctx) && !background {
        // Retratos SSH sem mudança: a confirmação periódica também vale aqui,
        // senão numa rede só com SSH a carência de 1 h contaria desde a
        // última mudança, não desde a última vez que o enlace foi visto.
        let _ = coordinator.flush(ctx).await?;
    }
    Ok(changed_devices)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use chrono::Duration;
    use sea_orm::{ActiveModelTrait, Database, DatabaseConnection, Set};
    use sea_orm_migration::MigratorTrait;

    use super::*;
    use crate::{
        migrations::TestMigrator,
        plugins::{package::Fixture, transport::fake::FakeTransport},
        topology::fdb::{
            mikrotik_adapter, openwrt_adapter,
            resolver::{resolve_fdb_topology, FdbDeviceInfo, FdbInterfaceInfo, FdbMacDirectory},
        },
    };

    async fn db_in_memory() -> DatabaseConnection {
        let db = Database::connect("sqlite::memory:").await.expect("sqlite");
        TestMigrator::up(&db, None).await.expect("migrations");
        db
    }

    #[tokio::test]
    async fn cooldown_ssh_aplica_em_falha_e_retorno_vazio_evitando_ssh_em_todo_poll() {
        // Regressão A2: antes, has_fresh_source só aplicava cooldown se a coleta
        // anterior tivesse gravado linhas — erro ou retorno vazio abria SSH em
        // TODO poll SNMP!
        let db = db_in_memory().await;
        let now = Utc::now();
        let device = devices::ActiveModel {
            name: Set("AP-OpenWrt".into()),
            r#type: Set("access_point".into()),
            ip_address: Set(Some("10.0.0.2".into())),
            operating_system: Set(Some("OpenWrt 23.05".into())),
            status: Set("online".into()),
            created_at: Set(now.into()),
            updated_at: Set(now.into()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();

        // 1. Falha (erro de auth/timeout): 2º poll dentro de 5 min NÃO chama SSH de novo!
        let err_calls = Arc::new(AtomicUsize::new(0));
        let cooldown = FdbAttemptCooldown::new();
        for offset in [Duration::zero(), Duration::seconds(60)] {
            let calls = err_calls.clone();
            run_adapter_attempt_with_cooldown(
                &db,
                device.id,
                "openwrt_ssh",
                openwrt_adapter::OPENWRT_OWNED_SOURCES,
                &cooldown,
                now + offset,
                || async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Err(AppError::Internal(anyhow::anyhow!("timeout SSH simulado")))
                },
            )
            .await;
        }
        assert_eq!(
            err_calls.load(Ordering::SeqCst),
            1,
            "falha SSH deve entrar em cooldown de 5 min e não repetir no poll seguinte"
        );
        // Após 5 min, tenta novamente.
        let calls = err_calls.clone();
        run_adapter_attempt_with_cooldown(
            &db,
            device.id,
            "openwrt_ssh",
            openwrt_adapter::OPENWRT_OWNED_SOURCES,
            &cooldown,
            now + FDB_ATTEMPT_COOLDOWN,
            || async move {
                calls.fetch_add(1, Ordering::SeqCst);
                Err(AppError::Internal(anyhow::anyhow!("timeout SSH simulado")))
            },
        )
        .await;
        assert_eq!(err_calls.load(Ordering::SeqCst), 2);

        // 2. Retorno vazio (0 linhas): 2º poll dentro de 5 min TAMBÉM não chama SSH de novo!
        let empty_calls = Arc::new(AtomicUsize::new(0));
        let cooldown_empty = FdbAttemptCooldown::new();
        for offset in [Duration::zero(), Duration::minutes(3)] {
            let calls = empty_calls.clone();
            run_adapter_attempt_with_cooldown(
                &db,
                device.id,
                "openwrt_ssh",
                openwrt_adapter::OPENWRT_OWNED_SOURCES,
                &cooldown_empty,
                now + offset,
                || async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(Some(Vec::new()))
                },
            )
            .await;
        }
        assert_eq!(
            empty_calls.load(Ordering::SeqCst),
            1,
            "retorno vazio SSH deve entrar em cooldown de 5 min"
        );
    }

    #[test]
    fn cooldown_snmp_fdb_bloqueia_novo_walk_dentro_de_5_minutos() {
        // Regressão M6: a coleta SNMP FDB em segundo plano também respeita cooldown de 5 min.
        let cooldown = FdbAttemptCooldown::new();
        let t0 = Utc::now();
        assert!(cooldown.try_claim(77, SNMP_OWNED_SOURCES, t0, FDB_ATTEMPT_COOLDOWN));
        assert!(cooldown.is_in_cooldown(
            77,
            SNMP_OWNED_SOURCES,
            t0 + Duration::seconds(60),
            FDB_ATTEMPT_COOLDOWN
        ));
        assert!(!cooldown.try_claim(
            77,
            SNMP_OWNED_SOURCES,
            t0 + Duration::minutes(4),
            FDB_ATTEMPT_COOLDOWN
        ));
        assert!(cooldown.try_claim(
            77,
            SNMP_OWNED_SOURCES,
            t0 + FDB_ATTEMPT_COOLDOWN,
            FDB_ATTEMPT_COOLDOWN
        ));
    }

    #[tokio::test]
    async fn eligible_ssh_only_devices_seleciona_apenas_sem_snmp_com_chave_dedicada_elegivel() {
        // Regressão B5: seleciona equipamentos com snmp_enabled = false + chave
        // dedicada SSH (OpenWrt / MikroTik / Linux bridge), ignorando snmp_enabled = true,
        // credencial `ask` e servidores Linux comuns sem bridge.
        let db = db_in_memory().await;
        let now = Utc::now();

        let openwrt_ssh_only = devices::ActiveModel {
            name: Set("AP-SSH-Only".into()),
            r#type: Set("access_point".into()),
            ip_address: Set(Some("10.0.0.3".into())),
            operating_system: Set(Some("OpenWrt".into())),
            snmp_enabled: Set(false),
            status: Set("online".into()),
            created_at: Set(now.into()),
            updated_at: Set(now.into()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();

        let mikrotik_with_snmp = devices::ActiveModel {
            name: Set("MK-SNMP".into()),
            r#type: Set("router".into()),
            ip_address: Set(Some("10.0.0.242".into())),
            operating_system: Set(Some("RouterOS".into())),
            snmp_enabled: Set(true),
            status: Set("online".into()),
            created_at: Set(now.into()),
            updated_at: Set(now.into()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();

        let openwrt_ask_only = devices::ActiveModel {
            name: Set("AP-Ask".into()),
            r#type: Set("access_point".into()),
            ip_address: Set(Some("10.0.0.4".into())),
            operating_system: Set(Some("OpenWrt".into())),
            snmp_enabled: Set(false),
            status: Set("online".into()),
            created_at: Set(now.into()),
            updated_at: Set(now.into()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();

        let linux_server = devices::ActiveModel {
            name: Set("Ubuntu-Srv".into()),
            r#type: Set("server".into()),
            ip_address: Set(Some("10.0.0.50".into())),
            operating_system: Set(Some("Ubuntu Linux".into())),
            snmp_enabled: Set(false),
            status: Set("online".into()),
            created_at: Set(now.into()),
            updated_at: Set(now.into()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();

        // Chave dedicada OpenWrt no AP sem SNMP (elegível!)
        device_credentials::ActiveModel {
            device_id: Set(openwrt_ssh_only.id),
            kind: Set(TransportKind::Ssh.as_str().into()),
            username: Set("root".into()),
            secret_encrypted: Set(Some("enc-key".into())),
            storage: Set(SecretStorage::Key.as_str().into()),
            extra: Set(Some(serde_json::json!({
                "dedicated": {
                    "platform": "openwrt",
                    "publicKey": "ssh-ed25519 AAAA",
                    "keyFingerprint": "SHA256:test",
                    "keyComment": "netmonitor-1",
                    "provisionedAt": now.to_rfc3339()
                }
            }))),
            created_at: Set(now.into()),
            updated_at: Set(now.into()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();

        // Chave dedicada MikroTik em dispositivo COM SNMP ligado (fora da rotina SSH-only)
        device_credentials::ActiveModel {
            device_id: Set(mikrotik_with_snmp.id),
            kind: Set(TransportKind::Ssh.as_str().into()),
            username: Set("netmonitor".into()),
            secret_encrypted: Set(Some("enc-key".into())),
            storage: Set(SecretStorage::Key.as_str().into()),
            created_at: Set(now.into()),
            updated_at: Set(now.into()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();

        // Credencial `ask` (não dedicada) no OpenWrt sem SNMP (não elegível)
        device_credentials::ActiveModel {
            device_id: Set(openwrt_ask_only.id),
            kind: Set(TransportKind::Ssh.as_str().into()),
            username: Set("root".into()),
            secret_encrypted: Set(None),
            storage: Set(SecretStorage::Ask.as_str().into()),
            created_at: Set(now.into()),
            updated_at: Set(now.into()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();

        // Chave dedicada num servidor Linux comum sem bridge (não elegível!)
        device_credentials::ActiveModel {
            device_id: Set(linux_server.id),
            kind: Set(TransportKind::Ssh.as_str().into()),
            username: Set("root".into()),
            secret_encrypted: Set(Some("enc-key".into())),
            storage: Set(SecretStorage::Key.as_str().into()),
            created_at: Set(now.into()),
            updated_at: Set(now.into()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();

        let eligible = eligible_ssh_only_devices(&db).await.unwrap();
        let ids: Vec<i64> = eligible.iter().map(|(d, _, _)| d.id).collect();
        assert_eq!(ids, vec![openwrt_ssh_only.id]);
        assert_eq!(eligible[0].1, Some(DedicatedPlatform::Openwrt));
    }

    #[tokio::test]
    async fn adapters_openwrt_e_mikrotik_via_fake_transport_alimentam_o_mesmo_resolvedor() {
        let now = Utc::now();
        let openwrt_stdout = "\
===BRIF===
br-lan lan1 0x1
br-lan lan2 0x2
===FDB===
48:8f:5a:00:02:42 dev lan1 vlan 1 master br-lan
aa:bb:cc:dd:ee:10 dev lan1 vlan 1 master br-lan
aa:bb:cc:dd:ee:20 dev lan2 vlan 1 master br-lan
===BRCTL===
===IWINFO===
";
        let mikrotik_stdout = "\
 0 D L mac-address=48:8F:5A:00:02:42 vid=1 on-interface=bridge1 bridge=bridge1
 1 D   mac-address=D6:8C:72:00:00:01 vid=1 on-interface=ether1 bridge=bridge1
 2 D   mac-address=AA:BB:CC:DD:EE:10 vid=1 on-interface=ether2 bridge=bridge1
 3 D   mac-address=AA:BB:CC:DD:EE:20 vid=1 on-interface=ether1 bridge=bridge1
";
        let transport = FakeTransport::new(vec![
            Fixture {
                ssh: Some(openwrt_adapter::OPENWRT_FDB_COMMAND.into()),
                stdout: openwrt_stdout.into(),
                ..Fixture::default()
            },
            Fixture {
                ssh: Some(mikrotik_adapter::MIKROTIK_FDB_COMMAND.into()),
                stdout: mikrotik_stdout.into(),
                ..Fixture::default()
            },
        ]);

        let obs_openwrt = openwrt_adapter::collect_with_transport(
            &transport,
            Endpoint {
                host: "127.0.0.1".into(),
                port: 22,
            },
            Login::with_password("root", Some("test".into())),
            1,
            now,
        )
        .await
        .expect("openwrt fdb");

        let obs_mikrotik = mikrotik_adapter::collect_with_transport(
            &transport,
            Endpoint {
                host: "127.0.0.1".into(),
                port: 22,
            },
            Login::with_password("netmonitor", Some("test".into())),
            2,
            now,
        )
        .await
        .expect("mikrotik fdb");

        let mut all_obs = obs_openwrt;
        all_obs.extend(obs_mikrotik);

        let devices = vec![
            FdbDeviceInfo {
                id: 1,
                name: "Borda-OpenWrt".into(),
                device_type: "router".into(),
                ip_address: Some("10.0.0.1".into()),
            },
            FdbDeviceInfo {
                id: 2,
                name: "MikroTik".into(),
                device_type: "switch".into(),
                ip_address: Some("10.0.0.242".into()),
            },
            FdbDeviceInfo {
                id: 3,
                name: "Host-Atras-MikroTik".into(),
                device_type: "server".into(),
                ip_address: Some("10.0.0.10".into()),
            },
            FdbDeviceInfo {
                id: 4,
                name: "Host-Na-Borda".into(),
                device_type: "workstation".into(),
                ip_address: Some("10.0.0.20".into()),
            },
        ];
        let interfaces = vec![
            FdbInterfaceInfo {
                id: 101,
                device_id: 1,
                snmp_index: Some(1),
                name: "lan1".into(),
                description: None,
                alias: None,
                mac_address: Some("d6:8c:72:00:00:01".into()),
                if_type: Some("ethernetCsmacd".into()),
            },
            FdbInterfaceInfo {
                id: 102,
                device_id: 1,
                snmp_index: Some(2),
                name: "lan2".into(),
                description: None,
                alias: None,
                mac_address: None,
                if_type: Some("ethernetCsmacd".into()),
            },
            FdbInterfaceInfo {
                id: 201,
                device_id: 2,
                snmp_index: Some(1),
                name: "ether1".into(),
                description: None,
                alias: None,
                mac_address: Some("48:8f:5a:00:02:42".into()),
                if_type: Some("ethernetCsmacd".into()),
            },
            FdbInterfaceInfo {
                id: 202,
                device_id: 2,
                snmp_index: Some(2),
                name: "ether2".into(),
                description: None,
                alias: None,
                mac_address: None,
                if_type: Some("ethernetCsmacd".into()),
            },
        ];
        let arp = vec![
            ("10.0.0.10".into(), "aa:bb:cc:dd:ee:10".into()),
            ("10.0.0.20".into(), "aa:bb:cc:dd:ee:20".into()),
        ];
        let dir = FdbMacDirectory::build(&devices, &interfaces, &arp);

        let mut links = resolve_fdb_topology(&devices, &interfaces, &dir, &all_obs);
        links.sort_by_key(|l| (l.source_device_id, l.target_device_id));

        assert_eq!(links.len(), 3);
        // Borda(lan1) <-> MikroTik(ether1)
        assert_eq!(
            (
                links[0].source_device_id,
                links[0].target_device_id,
                links[0].source_interface_id,
                links[0].target_interface_id
            ),
            (1, 2, Some(101), Some(201))
        );
        // Borda(lan2) <-> Host-Na-Borda
        assert_eq!(
            (
                links[1].source_device_id,
                links[1].target_device_id,
                links[1].source_interface_id
            ),
            (1, 4, Some(102))
        );
        // MikroTik(ether2) <-> Host-Atras-MikroTik (e NÃO Borda:lan1!)
        assert_eq!(
            (
                links[2].source_device_id,
                links[2].target_device_id,
                links[2].source_interface_id
            ),
            (2, 3, Some(202))
        );
    }

    async fn test_ctx() -> AppContext {
        let db = Database::connect(
            sea_orm::ConnectOptions::new("sqlite::memory:".to_owned())
                .max_connections(1)
                .min_connections(1)
                .to_owned(),
        )
        .await
        .expect("sqlite");
        TestMigrator::up(&db, None).await.expect("migrations");
        let mut ctx = loco_rs::tests_cfg::app::get_app_context().await;
        ctx.db = db;
        FdbCoordinator::install(&ctx);
        ctx
    }

    #[tokio::test]
    async fn walk_snmp_vazio_limpa_entradas_snmp_bridge_anteriores_e_preserva_ssh() {
        // B5:
        // 1. Switch SNMP com linhas `snmp_bridge` persistidas recebe walk `Ok(vec![])`
        //    -> linhas `snmp_bridge` são removidas do banco e `changed == true`!
        // 2. OpenWrt com linhas `openwrt_ssh` persistidas recebe walk SNMP `Ok(vec![])`
        //    -> linhas `openwrt_ssh` são preservadas (`changed == false`).
        // 3. Switch SNMP com linhas `snmp_bridge` recebe `Err("timeout")` -> linhas
        //    são preservadas (`changed == false`).
        use netmonitor_core::models::{
            _entities::device_fdb_entries as fdb_entity, device_fdb_entries,
        };

        let ctx = test_ctx().await;
        let now = Utc::now();

        let switch = devices::ActiveModel {
            name: Set("Switch-SNMP".into()),
            r#type: Set("switch".into()),
            ip_address: Set(Some("10.0.0.10".into())),
            snmp_enabled: Set(true),
            status: Set("online".into()),
            created_at: Set(now.into()),
            updated_at: Set(now.into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();

        let openwrt = devices::ActiveModel {
            name: Set("AP-OpenWrt".into()),
            r#type: Set("access_point".into()),
            ip_address: Set(Some("10.0.0.11".into())),
            operating_system: Set(Some("OpenWrt 23.05".into())),
            snmp_enabled: Set(true),
            status: Set("online".into()),
            created_at: Set(now.into()),
            updated_at: Set(now.into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();

        let switch_err = devices::ActiveModel {
            name: Set("Switch-Timeout".into()),
            r#type: Set("switch".into()),
            ip_address: Set(Some("10.0.0.12".into())),
            snmp_enabled: Set(true),
            status: Set("online".into()),
            created_at: Set(now.into()),
            updated_at: Set(now.into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();

        replace_device_observations(
            &ctx.db,
            switch.id,
            SNMP_OWNED_SOURCES,
            &[FdbObservation {
                source_device_id: switch.id,
                mac_address: "aa:00:00:00:00:01".into(),
                port: super::super::FdbPortRef {
                    interface_id: None,
                    interface_name: Some("ether1".into()),
                    if_index: Some(1),
                    bridge_port: Some(1),
                },
                vlan_id: None,
                source_kind: FdbSourceKind::SnmpBridge,
                observed_at: now,
            }],
        )
        .await
        .unwrap();

        replace_device_observations(
            &ctx.db,
            openwrt.id,
            openwrt_adapter::OPENWRT_OWNED_SOURCES,
            &[FdbObservation {
                source_device_id: openwrt.id,
                mac_address: "aa:00:00:00:00:02".into(),
                port: super::super::FdbPortRef {
                    interface_id: None,
                    interface_name: Some("lan1".into()),
                    if_index: None,
                    bridge_port: None,
                },
                vlan_id: None,
                source_kind: FdbSourceKind::OpenwrtSsh,
                observed_at: now,
            }],
        )
        .await
        .unwrap();

        replace_device_observations(
            &ctx.db,
            switch_err.id,
            SNMP_OWNED_SOURCES,
            &[FdbObservation {
                source_device_id: switch_err.id,
                mac_address: "aa:00:00:00:00:03".into(),
                port: super::super::FdbPortRef {
                    interface_id: None,
                    interface_name: Some("ether1".into()),
                    if_index: Some(1),
                    bridge_port: Some(1),
                },
                vlan_id: None,
                source_kind: FdbSourceKind::SnmpBridge,
                observed_at: now,
            }],
        )
        .await
        .unwrap();

        // 1. Walk SNMP Ok(vec![]) no Switch-SNMP limpa `snmp_bridge` e retorna changed == true.
        let changed_switch = collect_device_fdb_with_snmp_walk(
            &ctx,
            &switch,
            &BTreeMap::new(),
            now + Duration::minutes(6),
            || async { Ok(Vec::new()) },
        )
        .await;
        assert!(
            changed_switch,
            "walk SNMP Ok(vazio) em switch com linhas snmp_bridge deve retornar changed == true"
        );
        let switch_rows = device_fdb_entries::Entity::find()
            .filter(fdb_entity::Column::DeviceId.eq(switch.id))
            .all(&ctx.db)
            .await
            .unwrap();
        assert!(
            switch_rows.is_empty(),
            "linhas snmp_bridge antigas devem ser removidas quando walk SNMP retorna Ok(vazio)"
        );

        // 2. Walk SNMP Ok(vec![]) no OpenWrt NÃO apaga linhas `openwrt_ssh` existentes.
        let changed_openwrt = collect_device_fdb_with_snmp_walk(
            &ctx,
            &openwrt,
            &BTreeMap::new(),
            now + Duration::minutes(6),
            || async { Ok(Vec::new()) },
        )
        .await;
        assert!(!changed_openwrt);
        let openwrt_rows = device_fdb_entries::Entity::find()
            .filter(fdb_entity::Column::DeviceId.eq(openwrt.id))
            .all(&ctx.db)
            .await
            .unwrap();
        assert_eq!(openwrt_rows.len(), 1);
        assert_eq!(openwrt_rows[0].source_kind, "openwrt_ssh");

        // 3. Walk SNMP Err(timeout) preserva linhas `snmp_bridge` existentes.
        let changed_err = collect_device_fdb_with_snmp_walk(
            &ctx,
            &switch_err,
            &BTreeMap::new(),
            now + Duration::minutes(6),
            || async { Err("timeout SNMP simulado".to_owned()) },
        )
        .await;
        assert!(!changed_err);
        let err_rows = device_fdb_entries::Entity::find()
            .filter(fdb_entity::Column::DeviceId.eq(switch_err.id))
            .all(&ctx.db)
            .await
            .unwrap();
        assert_eq!(err_rows.len(), 1);
    }

    #[tokio::test]
    async fn schedule_fdb_sem_worker_em_background_conclui_coleta_e_resolucao_antes_de_retornar() {
        // B6: em processo de vida curta (CLI / `task scheduler_run`), onde
        // `FdbCoordinator::is_background_worker_active()` é `false`, a coleta FDB
        // e a resolução (`flush`) são concluídas ANTES de retornar — zero perda
        // de trabalho quando o processo encerra!
        use netmonitor_core::models::device_links;

        let ctx = test_ctx().await;
        let coordinator = FdbCoordinator::from_context(&ctx);
        assert!(
            !coordinator.is_background_worker_active(),
            "contexto de CLI / teste sem worker deve iniciar com background_worker_active == false"
        );

        let now = Utc::now();
        let sw = devices::ActiveModel {
            name: Set("Switch-CLI".into()),
            r#type: Set("switch".into()),
            ip_address: Set(Some("10.0.0.2".into())),
            snmp_enabled: Set(true),
            status: Set("online".into()),
            created_at: Set(now.into()),
            updated_at: Set(now.into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        let host = devices::ActiveModel {
            name: Set("Host-CLI".into()),
            r#type: Set("server".into()),
            ip_address: Set(Some("10.0.0.50".into())),
            status: Set("online".into()),
            created_at: Set(now.into()),
            updated_at: Set(now.into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        let sw_p4 = device_interfaces::ActiveModel {
            device_id: Set(sw.id),
            snmp_index: Set(Some(4)),
            name: Set("ether4".into()),
            r#type: Set(Some("ethernetCsmacd".into())),
            admin_status: Set(Some("up".into())),
            oper_status: Set(Some("up".into())),
            created_at: Set(now.into()),
            updated_at: Set(now.into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        let host_eth0 = device_interfaces::ActiveModel {
            device_id: Set(host.id),
            snmp_index: Set(Some(1)),
            name: Set("eth0".into()),
            mac_address: Set(Some("aa:00:00:00:00:50".into())),
            r#type: Set(Some("ethernetCsmacd".into())),
            admin_status: Set(Some("up".into())),
            oper_status: Set(Some("up".into())),
            created_at: Set(now.into()),
            updated_at: Set(now.into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();

        let sw_id = sw.id;
        let sw_p4_id = sw_p4.id;
        schedule_device_fdb_collection_with(&ctx, sw_id, move |run_ctx, observed_at| async move {
            let outcome = replace_device_observations(
                &run_ctx.db,
                sw_id,
                SNMP_OWNED_SOURCES,
                &[FdbObservation {
                    source_device_id: sw_id,
                    mac_address: "aa:00:00:00:00:50".into(),
                    port: super::super::FdbPortRef {
                        interface_id: Some(sw_p4_id),
                        interface_name: Some("ether4".into()),
                        if_index: Some(4),
                        bridge_port: Some(4),
                    },
                    vlan_id: None,
                    source_kind: FdbSourceKind::SnmpBridge,
                    observed_at,
                }],
            )
            .await
            .expect("gravar observação FDB");
            outcome.changed
        })
        .await;

        // Sem sleep nem worker em background: o enlace já está gravado e `dirty` limpo!
        assert!(
            !coordinator.has_pending_resolve(),
            "flush deve drenar pendência antes de retornar"
        );
        let links = device_links::Entity::find().all(&ctx.db).await.unwrap();
        assert_eq!(
            links.len(),
            1,
            "coleta e resolução FDB devem concluir antes do retorno em processo CLI de vida curta"
        );
        assert_eq!(links[0].source_device_id, sw.id);
        assert_eq!(links[0].target_device_id, host.id);
        assert_eq!(links[0].source_interface_id, Some(sw_p4.id));
        assert_eq!(links[0].target_interface_id, Some(host_eth0.id));
        assert_eq!(links[0].discovery_method, super::super::FDB_METHOD);
    }
}
