//! O que a Rede contribui ao ciclo do scheduler e à purga (ADR 017, registro
//! de rotinas): a coleta SNMP consolidada por dispositivo (um
//! [`MonitorGroup`]), a coleta dos dispositivos sem monitor e a varredura
//! agendada. O vigia do Wi-Fi e os testes de enlace agendados vêm dos
//! submódulos da área. Montadas pelo ponto de montagem.
//!
//! Área desligada pausa a varredura — a própria rotina consulta a área, como
//! já fazia. A coleta SNMP alimenta monitores e não pausa.

use std::{
    collections::HashSet,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

use agent_protocol::monitoring::CheckResult;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use futures::{stream, StreamExt};
use loco_rs::app::AppContext;
use netmonitor_core::{
    areas::{self, Area},
    models::{devices, monitors, vpn_peers},
    monitoring::{execution_guard::try_acquire_snmp_device, MonitorGroup},
    routines::{
        cadence::{is_due, DeviceCadence},
        Cycle, RetentionJob, Routine,
    },
    shared::errors::{AppError, AppResult},
};
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, QuerySelect};

use crate::{
    discovery::queue::{process_pending_runs, schedule_due_networks, spawn_pending_run},
    snmp::service as snmp_service,
    topology::fdb::{coordinator::FdbCoordinator, service as fdb_service, store as fdb_store},
};

/// Coletas SNMP simultâneas de dispositivos sem monitor (o mesmo teto dos
/// monitores no ciclo).
const COLLECTION_CONCURRENCY: usize = 16;

/// Cadência mínima da rotina de coleta FDB via SSH para equipamentos sem SNMP
/// (alinhada ao cooldown de tentativas de 5 minutos).
const SSH_FDB_ROUTINE_INTERVAL_SECONDS: i64 = 300;

/// Monitores SNMP locais do mesmo dispositivo compartilham uma única coleta.
#[must_use]
pub fn local_snmp_device_id(monitor: &monitors::Model) -> Option<i64> {
    (monitor.r#type == "snmp" && monitor.probe_id.is_none())
        .then_some(monitor.device_id)
        .flatten()
}

/// Executa todos os monitores SNMP locais vinculados a um dispositivo em uma
/// única requisição e devolve o resultado de cada um.
pub async fn execute_snmp_device_group(
    ctx: &AppContext,
    device_id: i64,
    scheduled_at: DateTime<Utc>,
) -> AppResult<Vec<(i64, CheckResult)>> {
    let Some(_guard) = try_acquire_snmp_device(device_id) else {
        tracing::debug!(device_id, "coleta SNMP do dispositivo já está em andamento");
        return Ok(Vec::new());
    };
    let Some(device) = devices::Entity::find_by_id(device_id).one(&ctx.db).await? else {
        return Ok(Vec::new());
    };
    let monitored_items = monitors::Entity::find()
        .filter(monitors::Column::DeviceId.eq(Some(device_id)))
        .filter(monitors::Column::Type.eq("snmp"))
        .filter(monitors::Column::Enabled.eq(true))
        .filter(monitors::Column::ProbeId.is_null())
        .all(&ctx.db)
        .await?;
    if !monitored_items.is_empty() {
        let next_run_at: chrono::DateTime<chrono::FixedOffset> = (scheduled_at
            + chrono::Duration::seconds(i64::from(device.snmp_poll_interval_seconds.max(1))))
        .into();
        let ids: Vec<i64> = monitored_items.iter().map(|m| m.id).collect();
        monitors::Entity::update_many()
            .col_expr(
                monitors::Column::NextRunAt,
                sea_orm::sea_query::Expr::value(Some(next_run_at)),
            )
            .filter(monitors::Column::Id.is_in(ids))
            .exec(&ctx.db)
            .await?;
    }
    Ok(snmp_service::poll_device_monitors(ctx, &device, &monitored_items).await)
}

/// Dispositivos com SNMP ligado que nenhum monitor SNMP local agenda e cuja
/// coleta venceu pelo intervalo do próprio dispositivo.
///
/// O scheduler é o **único** dono da cadência SNMP: quem tem monitor é
/// coletado pelo grupo acima no `next_run_at` dele; o resto, por aqui. Os dois
/// conjuntos são disjuntos, então nenhum equipamento é consultado duas vezes
/// no mesmo intervalo — e o histórico deixa de depender de haver uma aba
/// aberta, como dependia quando o coletor da topologia fazia esse papel.
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn due_unmonitored_snmp_devices(
    ctx: &AppContext,
    now: DateTime<Utc>,
) -> AppResult<Vec<devices::Model>> {
    let agendados: HashSet<i64> = monitors::Entity::find()
        .select_only()
        .column(monitors::Column::DeviceId)
        .filter(monitors::Column::Type.eq("snmp"))
        .filter(monitors::Column::Enabled.eq(true))
        .filter(monitors::Column::ProbeId.is_null())
        .filter(monitors::Column::DeviceId.is_not_null())
        .distinct()
        .into_tuple::<Option<i64>>()
        .all(&ctx.db)
        .await?
        .into_iter()
        .flatten()
        .collect();
    let candidatos = devices::Entity::find()
        .filter(devices::Column::SnmpEnabled.eq(true))
        .filter(devices::Column::IsMonitored.eq(true))
        .all(&ctx.db)
        .await?;
    // Peer cortado da VPN: o endereço é o do túnel, e cada tentativa seguraria
    // o ciclo até o tempo limite.
    let cortados = if candidatos.is_empty() {
        HashSet::new()
    } else {
        vpn_peers::Entity::blocked_device_ids(&ctx.db, now).await?
    };
    let cadence = DeviceCadence::from_context(ctx);
    Ok(candidatos
        .into_iter()
        .filter(|device| {
            device
                .ip_address
                .as_deref()
                .is_some_and(|ip| !ip.trim().is_empty())
        })
        .filter(|device| !agendados.contains(&device.id) && !cortados.contains(&device.id))
        .filter(|device| {
            cadence.is_due(device.id, i64::from(device.snmp_poll_interval_seconds), now)
        })
        .collect())
}

/// Coleta um dispositivo sem monitor SNMP: interfaces, taxas e sistema, com o
/// mesmo `collect_device` dos monitores.
///
/// # Errors
///
/// Propaga erro da coleta.
pub async fn collect_unmonitored_device(
    ctx: &AppContext,
    device: &devices::Model,
) -> AppResult<()> {
    let Some(_guard) = try_acquire_snmp_device(device.id) else {
        tracing::debug!(
            device_id = device.id,
            "coleta SNMP do dispositivo já está em andamento"
        );
        return Ok(());
    };
    snmp_service::collect_device(ctx, device).await?;
    Ok(())
}

/// Os monitores SNMP locais de um mesmo dispositivo: uma coleta só.
pub struct SnmpDeviceGroup;

#[async_trait]
impl MonitorGroup for SnmpDeviceGroup {
    fn group_of(&self, monitor: &monitors::Model) -> Option<i64> {
        local_snmp_device_id(monitor)
    }

    async fn run(
        &self,
        ctx: &AppContext,
        key: i64,
        scheduled_at: DateTime<Utc>,
    ) -> AppResult<Vec<(i64, CheckResult)>> {
        execute_snmp_device_group(ctx, key, scheduled_at).await
    }

    async fn run_now(
        &self,
        ctx: &AppContext,
        monitor: &monitors::Model,
    ) -> Option<AppResult<Vec<(i64, CheckResult)>>> {
        // Só os monitores que a coleta consolidada inclui (ligados e locais);
        // os demais seguem o fluxo genérico, senão a resposta não os teria.
        let device_id = run_now_device_id(monitor)?;
        Some(poll_device_now(ctx, device_id).await)
    }
}

/// O dispositivo cuja coleta consolidada responde ao "Testar agora" deste
/// monitor — o mesmo filtro de [`poll_device_now`].
fn run_now_device_id(monitor: &monitors::Model) -> Option<i64> {
    monitor
        .enabled
        .then(|| local_snmp_device_id(monitor))
        .flatten()
}

/// A coleta consolidada de todos os monitores SNMP do dispositivo, pedida pela
/// tela (fora da cadência).
async fn poll_device_now(ctx: &AppContext, device_id: i64) -> AppResult<Vec<(i64, CheckResult)>> {
    let _guard = try_acquire_snmp_device(device_id).ok_or_else(|| {
        AppError::conflict("Já existe uma coleta SNMP em andamento para este dispositivo")
    })?;
    let device = devices::Entity::find_by_id(device_id)
        .one(&ctx.db)
        .await?
        .ok_or_else(|| AppError::not_found("Dispositivo não encontrado"))?;
    let related = monitors::Entity::find()
        .filter(monitors::Column::DeviceId.eq(Some(device_id)))
        .filter(monitors::Column::Type.eq("snmp"))
        .filter(monitors::Column::Enabled.eq(true))
        .filter(monitors::Column::ProbeId.is_null())
        .all(&ctx.db)
        .await?;
    Ok(snmp_service::poll_device_monitors(ctx, &device, &related).await)
}

/// A coleta dos dispositivos com SNMP ligado que nenhum monitor agenda.
pub struct UnmonitoredSnmpCollection;

#[async_trait]
impl Routine for UnmonitoredSnmpCollection {
    fn name(&self) -> &'static str {
        "coleta_snmp_sem_monitor"
    }

    fn area(&self) -> Area {
        Area::Network
    }

    /// Processo contínuo (`scheduler_loop` ou servidor): o worker da
    /// topologia por MAC de pé **antes** dos monitores SNMP do ciclo, para a
    /// coleta FDB nunca entrar no tempo medido deles. No ciclo avulso
    /// (`task scheduler_run`) não há worker: a coleta drena no fim.
    async fn prepare(&self, ctx: &AppContext, cycle: Cycle) {
        if cycle.detached {
            FdbCoordinator::from_context(ctx).start_background_worker(ctx);
        }
    }

    async fn run(&self, ctx: &AppContext, cycle: Cycle) -> AppResult<()> {
        let devices = due_unmonitored_snmp_devices(ctx, cycle.now).await?;
        stream::iter(devices)
            .for_each_concurrent(COLLECTION_CONCURRENCY, |device| async move {
                if let Err(error) = collect_unmonitored_device(ctx, &device).await {
                    tracing::debug!(%error, device_id = device.id, "falha na coleta SNMP do dispositivo");
                }
            })
            .await;
        Ok(())
    }
}

/// A fila de descoberta é persistente: o ciclo apenas enfileira as redes
/// vencidas e processa uma por vez para não saturar a LAN.
pub struct DiscoveryQueue;

#[async_trait]
impl Routine for DiscoveryQueue {
    fn name(&self) -> &'static str {
        "descoberta"
    }

    fn area(&self) -> Area {
        Area::Network
    }

    async fn run(&self, ctx: &AppContext, cycle: Cycle) -> AppResult<()> {
        if let Err(error) = schedule_due_networks(&ctx.db).await {
            tracing::warn!(%error, "falha ao agendar discovery");
        }
        let result = if cycle.detached {
            spawn_pending_run(ctx).await
        } else {
            process_pending_runs(ctx).await
        };
        if let Err(error) = result {
            tracing::warn!(%error, "falha ao processar discovery");
        }
        Ok(())
    }
}

/// Coleta FDB somente-leitura via SSH (acesso dedicado) para equipamentos
/// elegíveis com `snmp_enabled = false` (ex.: OpenWrt/RouterOS sem SNMP, B5).
///
/// Respeita a área [`Area::Network`] (pausa se a área estiver desligada), a
/// cadência de 5 minutos e o mesmo cooldown de tentativas do `FdbCoordinator`.
/// No ciclo do servidor (`cycle.detached == true`) roda em segundo plano para
/// nunca atrasar os monitores.
pub struct SshFdbCollection;

static SSH_FDB_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

struct AtomicFlagReset(&'static AtomicBool);

impl Drop for AtomicFlagReset {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

#[async_trait]
impl Routine for SshFdbCollection {
    fn name(&self) -> &'static str {
        "coleta_fdb_ssh"
    }

    fn area(&self) -> Area {
        Area::Network
    }

    async fn run(&self, ctx: &AppContext, cycle: Cycle) -> AppResult<()> {
        if !areas::is_enabled(&ctx.db, Area::Network).await? {
            return Ok(());
        }
        if !is_due(
            "ssh_fdb_collection",
            SSH_FDB_ROUTINE_INTERVAL_SECONDS,
            cycle.now,
        ) {
            return Ok(());
        }
        if cycle.detached {
            FdbCoordinator::from_context(ctx).start_background_worker(ctx);
            if SSH_FDB_IN_FLIGHT
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
            {
                return Ok(());
            }
            let bg_ctx = ctx.clone();
            let now = cycle.now;
            tokio::spawn(async move {
                let _reset = AtomicFlagReset(&SSH_FDB_IN_FLIGHT);
                if let Err(error) = fdb_service::collect_ssh_only_fdb(&bg_ctx, now, true).await {
                    tracing::warn!(%error, "falha na coleta FDB SSH em segundo plano");
                }
            });
            Ok(())
        } else {
            let _ = fdb_service::collect_ssh_only_fdb(ctx, cycle.now, false).await?;
            Ok(())
        }
    }
}

/// Retenção da tabela `device_fdb_entries`: remove observações mais antigas
/// que [`crate::topology::fdb::FDB_MAX_AGE`] (24 h, B7).
pub struct FdbEntriesRetention;

#[async_trait]
impl RetentionJob for FdbEntriesRetention {
    fn name(&self) -> &'static str {
        "tabela_mac_fdb"
    }

    fn area(&self) -> Area {
        Area::Network
    }

    async fn prune(&self, db: &DatabaseConnection, now: DateTime<Utc>) -> AppResult<u64> {
        fdb_store::prune_expired_observations(db, now).await
    }
}

/// As rotinas do ciclo, na ordem em que rodam.
#[must_use]
pub fn routines() -> Vec<Arc<dyn Routine>> {
    vec![
        Arc::new(UnmonitoredSnmpCollection),
        Arc::new(DiscoveryQueue),
        Arc::new(SshFdbCollection),
    ]
}

/// As tarefas de retenção da área Rede (base).
#[must_use]
pub fn retention() -> Vec<Arc<dyn RetentionJob>> {
    vec![Arc::new(FdbEntriesRetention)]
}

/// Os grupos de monitores desta área.
#[must_use]
pub fn monitor_groups() -> Vec<Arc<dyn MonitorGroup>> {
    vec![Arc::new(SnmpDeviceGroup)]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn monitor(enabled: bool, probe_id: Option<i64>, kind: &str) -> monitors::Model {
        let now = Utc::now().fixed_offset();
        monitors::Model {
            id: 1,
            device_id: Some(7),
            interface_id: None,
            probe_id,
            r#type: kind.into(),
            name: "SNMP".into(),
            configuration: serde_json::json!({}),
            interval_seconds: 60,
            timeout_seconds: 5,
            retry_count: 0,
            enabled,
            next_run_at: None,
            last_run_at: None,
            status: "up".into(),
            created_at: now,
            updated_at: now,
        }
    }

    #[test]
    fn testar_agora_so_consolida_monitor_que_a_coleta_inclui() {
        assert_eq!(run_now_device_id(&monitor(true, None, "snmp")), Some(7));
        // Desligado ou com probe: fora da coleta consolidada, fluxo genérico.
        assert_eq!(run_now_device_id(&monitor(false, None, "snmp")), None);
        assert_eq!(run_now_device_id(&monitor(true, Some(3), "snmp")), None);
        assert_eq!(run_now_device_id(&monitor(true, None, "ping")), None);
    }

    #[tokio::test]
    async fn rotina_ssh_fdb_e_retencao_fdb_estao_registradas_na_area_network() {
        use chrono::Duration;
        use sea_orm::{ActiveModelTrait, Database, Set};
        use sea_orm_migration::MigratorTrait;

        use crate::{
            migrations::TestMigrator,
            topology::fdb::{FdbObservation, FdbPortRef, FdbSourceKind, FDB_MAX_AGE},
        };
        use netmonitor_core::models::device_fdb_entries;

        let routine_names: Vec<(&str, Area)> = routines()
            .into_iter()
            .map(|r| (r.name(), r.area()))
            .collect();
        assert!(routine_names.contains(&("coleta_fdb_ssh", Area::Network)));

        let retention_jobs = retention();
        let fdb_job = retention_jobs
            .iter()
            .find(|job| job.name() == "tabela_mac_fdb")
            .expect("FdbEntriesRetention registrada");
        assert_eq!(fdb_job.area(), Area::Network);

        // Prova que o RetentionJob realmente apaga entradas > 24 h e preserva recentes.
        let db = Database::connect("sqlite::memory:").await.unwrap();
        TestMigrator::up(&db, None).await.unwrap();
        let now = Utc::now();
        let dev = devices::ActiveModel {
            name: Set("Switch".into()),
            r#type: Set("switch".into()),
            status: Set("online".into()),
            created_at: Set(now.into()),
            updated_at: Set(now.into()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();

        fdb_store::replace_device_observations(
            &db,
            dev.id,
            &[FdbSourceKind::OpenwrtSsh],
            &[
                FdbObservation {
                    source_device_id: dev.id,
                    mac_address: "aa:00:00:00:00:01".into(),
                    port: FdbPortRef {
                        interface_id: None,
                        interface_name: Some("lan1".into()),
                        if_index: None,
                        bridge_port: None,
                    },
                    vlan_id: None,
                    source_kind: FdbSourceKind::OpenwrtSsh,
                    observed_at: now - FDB_MAX_AGE - Duration::hours(1),
                },
                FdbObservation {
                    source_device_id: dev.id,
                    mac_address: "aa:00:00:00:00:02".into(),
                    port: FdbPortRef {
                        interface_id: None,
                        interface_name: Some("lan2".into()),
                        if_index: None,
                        bridge_port: None,
                    },
                    vlan_id: None,
                    source_kind: FdbSourceKind::OpenwrtSsh,
                    observed_at: now - Duration::minutes(10),
                },
            ],
        )
        .await
        .unwrap();

        let pruned = fdb_job.prune(&db, now).await.unwrap();
        assert_eq!(pruned, 1);
        let left = device_fdb_entries::Entity::find().all(&db).await.unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].mac_address, "aa:00:00:00:00:02");
    }
}
