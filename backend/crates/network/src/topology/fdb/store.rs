//! Persistência de observações FDB (`device_fdb_entries`) e resolução sobre o banco.
//!
//! Todas as escritas usam [`begin_write`] (AGENTS §3) e produzem o mesmo
//! resultado em PostgreSQL e SQLite.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Duration, Utc};
use sea_orm::{
    ColumnTrait, ConnectionTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder,
    QuerySelect, Set,
};

use super::{
    resolver::{
        resolve_fdb_topology, DisjointSet, FdbDeviceInfo, FdbInterfaceInfo, FdbMacDirectory,
    },
    FdbObservation, FdbPortRef, FdbSourceKind, FDB_MAX_AGE, FDB_METHOD,
};
use crate::topology::{
    inference::{
        devices_with_observed_uplink, infra_rank, pair_key, ExistingLinkRef, INFERRED_METHOD,
    },
    link_resolver::{
        acquire_pg_topology_lock, lock_topology_resolution, persist_links_in_at, NetworkLink,
    },
};
use netmonitor_core::{
    models::{
        _entities::{
            device_fdb_entries as fdb_entity, device_interfaces as interfaces_entity,
            device_links as links_entity, discovery_results as discovery_results_entity,
            discovery_runs as discovery_runs_entity,
        },
        device_fdb_entries, device_interfaces, device_links, devices,
    },
    shared::{errors::AppResult, transaction::begin_write},
};

/// Lote seguro para cláusulas `IN (...)` em SQLite e PostgreSQL.
const IDS_PER_QUERY: usize = 500;

/// Intervalo mínimo antes de renovar `observed_at` in-place quando o retrato
/// FDB de um equipamento não mudou (evita bloat/WAL em todo ciclo curto e, ao
/// mesmo tempo, impede que entradas estáveis vençam após [`FDB_MAX_AGE`]).
const FDB_UNCHANGED_REFRESH_INTERVAL: Duration = Duration::hours(6);

/// Carência de ausência antes de podar um enlace `mac_fdb` não superado cujo
/// MAC expirou temporariamente da tabela FDB (~300 s em switches) de um
/// observador fresco. Impede flapping de hosts ociosos e MACs de gerência.
pub const FDB_ABSENCE_GRACE: Duration = Duration::hours(1);

/// Resultado de [`replace_device_observations`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FdbReplaceOutcome {
    /// Total de observações atuais do equipamento após a operação.
    pub stored: usize,
    /// `true` quando o conjunto normalizado mudou e houve escrita material
    /// (`DELETE`+`INSERT`); `false` quando o retrato era idêntico (evita
    /// regravação desnecessária e bloat/WAL no PostgreSQL).
    pub changed: bool,
}

/// Resultado da resolução e persistência de enlaces FDB.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FdbPersistOutcome {
    pub resolved: usize,
    pub created: usize,
    pub updated: usize,
    pub pruned_inferred: usize,
    pub pruned_fdb: usize,
}

impl FdbPersistOutcome {
    /// Houve mudança material no grafo (enlace criado, atualizado ou obsoleto podado)?
    #[must_use]
    pub const fn changed(&self) -> bool {
        self.created > 0 || self.updated > 0 || self.pruned_inferred > 0 || self.pruned_fdb > 0
    }
}

/// Chave estrutural normalizada usada para detectar se o retrato FDB mudou (B3).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct FdbSnapshotKey {
    mac_address: String,
    interface_id: Option<i64>,
    interface_name: Option<String>,
    if_index: Option<i32>,
    bridge_port: Option<i32>,
    vlan_id: Option<i32>,
    source_kind: String,
}

fn key_from_observation(obs: &FdbObservation) -> FdbSnapshotKey {
    FdbSnapshotKey {
        mac_address: obs.mac_address.to_ascii_lowercase(),
        interface_id: obs.port.interface_id,
        interface_name: obs
            .port
            .interface_name
            .as_deref()
            .map(|value| value.trim().to_ascii_lowercase())
            .filter(|value| !value.is_empty()),
        if_index: obs.port.if_index,
        bridge_port: obs.port.bridge_port,
        vlan_id: obs.vlan_id,
        source_kind: obs.source_kind.as_str().to_owned(),
    }
}

fn key_from_row(row: &device_fdb_entries::Model) -> FdbSnapshotKey {
    FdbSnapshotKey {
        mac_address: row.mac_address.to_ascii_lowercase(),
        interface_id: row.interface_id,
        interface_name: row
            .interface_name
            .as_deref()
            .map(|value| value.trim().to_ascii_lowercase())
            .filter(|value| !value.is_empty()),
        if_index: row.if_index,
        bridge_port: row.bridge_port,
        vlan_id: row.vlan_id,
        source_kind: row.source_kind.to_ascii_lowercase(),
    }
}

/// Avalia se o retrato atual no banco já é idêntico ao novo (B3 + B6) e se o
/// `observed_at` ainda está fresco o bastante para pular qualquer escrita.
enum DiffDecision {
    /// Retrato idêntico e ainda fresco: zero escritas no banco.
    UnchangedSkip,
    /// Retrato idêntico, mas envelhecendo: apenas renova `observed_at` in-place.
    UnchangedRefresh { observed_at: DateTime<Utc> },
    /// Retrato mudou (ou coexistia outra fonte): substituir linhas.
    Replace,
}

fn decide_snapshot_diff(
    existing: &[device_fdb_entries::Model],
    incoming: &[&FdbObservation],
    owned_sources: &[FdbSourceKind],
) -> DiffDecision {
    if incoming.is_empty() {
        if owned_sources.is_empty() {
            return DiffDecision::UnchangedSkip;
        }
        let owned_names: BTreeSet<&str> = owned_sources.iter().map(|s| s.as_str()).collect();
        let has_owned = existing
            .iter()
            .any(|row| owned_names.contains(row.source_kind.as_str()));
        return if has_owned {
            DiffDecision::Replace
        } else {
            DiffDecision::UnchangedSkip
        };
    }

    // Deduplica entradas idênticas no conjunto novo para comparação determinística.
    let incoming_keys: BTreeSet<FdbSnapshotKey> = incoming
        .iter()
        .map(|obs| key_from_observation(obs))
        .collect();
    if existing.len() != incoming_keys.len() {
        return DiffDecision::Replace;
    }
    let existing_keys: BTreeSet<FdbSnapshotKey> = existing.iter().map(key_from_row).collect();
    if existing_keys != incoming_keys {
        return DiffDecision::Replace;
    }

    // Retrato 100% idêntico (inclusive mesma fonte única, sem coexistência).
    let newest_incoming = incoming
        .iter()
        .map(|obs| obs.observed_at)
        .max()
        .unwrap_or_else(Utc::now);
    let oldest_existing = existing
        .iter()
        .map(|row| row.observed_at.with_timezone(&Utc))
        .min()
        .unwrap_or(newest_incoming);
    if newest_incoming.signed_duration_since(oldest_existing) >= FDB_UNCHANGED_REFRESH_INTERVAL {
        DiffDecision::UnchangedRefresh {
            observed_at: newest_incoming,
        }
    } else {
        DiffDecision::UnchangedSkip
    }
}

/// Substitui atomicamente o retrato FDB de um equipamento.
///
/// - Compara o conjunto normalizado novo com o existente antes de abrir escrita
///   para evitar `DELETE`+`INSERT` (bloat/WAL) quando o retrato não mudou (B3);
/// - Ao gravar observações novas não-vazias, limpa **todas** as fontes
///   anteriores daquele `device_id` para manter um retrato único e coerente (B6).
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn replace_device_observations(
    db: &DatabaseConnection,
    device_id: i64,
    owned_sources: &[FdbSourceKind],
    observations: &[FdbObservation],
) -> AppResult<FdbReplaceOutcome> {
    let incoming: Vec<&FdbObservation> = observations
        .iter()
        .filter(|obs| obs.source_device_id == device_id)
        .collect();
    // Caminho rápido sem transação de escrita quando o retrato já está idêntico e fresco.
    let existing = device_fdb_entries::Entity::find()
        .filter(fdb_entity::Column::DeviceId.eq(device_id))
        .all(db)
        .await?;
    if matches!(
        decide_snapshot_diff(&existing, &incoming, owned_sources),
        DiffDecision::UnchangedSkip
    ) {
        return Ok(FdbReplaceOutcome {
            stored: existing.len(),
            changed: false,
        });
    }

    let txn = begin_write(db).await?;
    let outcome =
        replace_device_observations_in(&txn, device_id, owned_sources, observations).await?;
    txn.commit().await?;
    Ok(outcome)
}

/// Versão transacional de [`replace_device_observations`].
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn replace_device_observations_in<C: ConnectionTrait>(
    txn: &C,
    device_id: i64,
    owned_sources: &[FdbSourceKind],
    observations: &[FdbObservation],
) -> AppResult<FdbReplaceOutcome> {
    let incoming: Vec<&FdbObservation> = observations
        .iter()
        .filter(|obs| obs.source_device_id == device_id)
        .collect();
    let existing = device_fdb_entries::Entity::find()
        .filter(fdb_entity::Column::DeviceId.eq(device_id))
        .all(txn)
        .await?;

    match decide_snapshot_diff(&existing, &incoming, owned_sources) {
        DiffDecision::UnchangedSkip => {
            return Ok(FdbReplaceOutcome {
                stored: existing.len(),
                changed: false,
            });
        }
        DiffDecision::UnchangedRefresh { observed_at } => {
            let now: chrono::DateTime<chrono::FixedOffset> = Utc::now().into();
            let observed: chrono::DateTime<chrono::FixedOffset> = observed_at.into();
            device_fdb_entries::Entity::update_many()
                .col_expr(
                    fdb_entity::Column::ObservedAt,
                    sea_orm::sea_query::Expr::value(observed),
                )
                .col_expr(
                    fdb_entity::Column::UpdatedAt,
                    sea_orm::sea_query::Expr::value(now),
                )
                .filter(fdb_entity::Column::DeviceId.eq(device_id))
                .exec(txn)
                .await?;
            return Ok(FdbReplaceOutcome {
                stored: existing.len(),
                changed: false,
            });
        }
        DiffDecision::Replace => {}
    }

    if incoming.is_empty() {
        let mut deleted = 0_u64;
        if !owned_sources.is_empty() {
            let source_names: Vec<String> = owned_sources
                .iter()
                .map(|kind| kind.as_str().to_owned())
                .collect();
            deleted = device_fdb_entries::Entity::delete_many()
                .filter(fdb_entity::Column::DeviceId.eq(device_id))
                .filter(fdb_entity::Column::SourceKind.is_in(source_names))
                .exec(txn)
                .await?
                .rows_affected;
        }
        let remaining = existing
            .len()
            .saturating_sub(usize::try_from(deleted).unwrap_or(0));
        return Ok(FdbReplaceOutcome {
            stored: remaining,
            changed: deleted > 0,
        });
    }

    // B6: limpa TODAS as fontes anteriores deste `device_id` para evitar que
    // SNMP e SSH coexistam e dividam `mac_count` da mesma porta entre 2 chaves.
    device_fdb_entries::Entity::delete_many()
        .filter(fdb_entity::Column::DeviceId.eq(device_id))
        .exec(txn)
        .await?;

    // Deduplica por chave normalizada antes de gravar para garantir cardinalidade coerente com B3.
    let mut unique_obs = BTreeMap::<FdbSnapshotKey, &FdbObservation>::new();
    for obs in incoming {
        unique_obs.entry(key_from_observation(obs)).or_insert(obs);
    }

    let now = Utc::now();
    let models: Vec<device_fdb_entries::ActiveModel> = unique_obs
        .into_values()
        .map(|obs| device_fdb_entries::ActiveModel {
            device_id: Set(obs.source_device_id),
            interface_id: Set(obs.port.interface_id),
            mac_address: Set(obs.mac_address.clone()),
            interface_name: Set(obs.port.interface_name.clone()),
            if_index: Set(obs.port.if_index),
            bridge_port: Set(obs.port.bridge_port),
            vlan_id: Set(obs.vlan_id),
            source_kind: Set(obs.source_kind.as_str().to_owned()),
            observed_at: Set(obs.observed_at.into()),
            created_at: Set(now.into()),
            updated_at: Set(now.into()),
            ..Default::default()
        })
        .collect();

    let total = models.len();
    for chunk in models.chunks(IDS_PER_QUERY) {
        device_fdb_entries::Entity::insert_many(chunk.to_vec())
            .exec_without_returning(txn)
            .await?;
    }
    Ok(FdbReplaceOutcome {
        stored: total,
        changed: true,
    })
}

/// Remove observações FDB vencidas (`observed_at < now - FDB_MAX_AGE`, B7).
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn prune_expired_observations(
    db: &DatabaseConnection,
    now: DateTime<Utc>,
) -> AppResult<u64> {
    let cutoff: chrono::DateTime<chrono::FixedOffset> = (now - FDB_MAX_AGE).into();
    let txn = begin_write(db).await?;
    let deleted = device_fdb_entries::Entity::delete_many()
        .filter(fdb_entity::Column::ObservedAt.lt(cutoff))
        .exec(&txn)
        .await?
        .rows_affected;
    txn.commit().await?;
    Ok(deleted)
}

/// Carrega todas as observações FDB ainda dentro de [`FDB_MAX_AGE`].
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn load_fresh_observations<C: ConnectionTrait>(
    db: &C,
    now: DateTime<Utc>,
) -> AppResult<Vec<FdbObservation>> {
    let cutoff: chrono::DateTime<chrono::FixedOffset> = (now - FDB_MAX_AGE).into();
    let rows = device_fdb_entries::Entity::find()
        .filter(fdb_entity::Column::ObservedAt.gte(cutoff))
        .order_by_asc(fdb_entity::Column::Id)
        .all(db)
        .await?;
    Ok(rows
        .into_iter()
        .filter_map(|row| {
            let source_kind = FdbSourceKind::parse(&row.source_kind)?;
            Some(FdbObservation {
                source_device_id: row.device_id,
                mac_address: row.mac_address,
                port: FdbPortRef {
                    interface_id: row.interface_id,
                    interface_name: row.interface_name,
                    if_index: row.if_index,
                    bridge_port: row.bridge_port,
                },
                vlan_id: row.vlan_id,
                source_kind,
                observed_at: row.observed_at.with_timezone(&Utc),
            })
        })
        .collect())
}

/// Carrega os pares `(ip, mac)` da última varredura concluída de cada rede.
async fn load_latest_discovery_ip_macs<C: ConnectionTrait>(
    db: &C,
) -> AppResult<Vec<(String, String)>> {
    let runs: Vec<(i64, Option<i64>)> = discovery_runs_entity::Entity::find()
        .select_only()
        .column(discovery_runs_entity::Column::NetworkId)
        .column_as(discovery_runs_entity::Column::Id.max(), "id")
        .filter(discovery_runs_entity::Column::Status.eq("completed"))
        .group_by(discovery_runs_entity::Column::NetworkId)
        .into_tuple::<(i64, Option<i64>)>()
        .all(db)
        .await?;
    let latest_run_ids: Vec<i64> = runs.into_iter().filter_map(|(_, id)| id).collect();
    if latest_run_ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut pairs = Vec::new();
    for chunk in latest_run_ids.chunks(IDS_PER_QUERY) {
        let rows = discovery_results_entity::Entity::find()
            .filter(discovery_results_entity::Column::DiscoveryRunId.is_in(chunk.to_vec()))
            .filter(discovery_results_entity::Column::MacAddress.is_not_null())
            .all(db)
            .await?;
        for row in rows {
            if let Some(mac) = row.mac_address {
                pairs.push((row.ip_address, mac));
            }
        }
    }
    Ok(pairs)
}

/// Carrega os dados do inventário, cruza todas as observações FDB frescas e
/// persiste os enlaces resolvidos via `link_resolver`, podando enlaces
/// `mac_fdb` antigos cujos observadores têm FDB fresco e enlaces
/// `subnet_inference` não confirmados que foram substituídos por enlace real.
///
/// Serializa intra-processo ([`lock_topology_resolution`]) e entre processos no
/// PostgreSQL ([`acquire_pg_topology_lock`]) para evitar duplicatas concorrentes
/// em `device_links` sob `READ COMMITTED`.
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn resolve_and_persist_fdb_links(
    db: &DatabaseConnection,
    now: DateTime<Utc>,
) -> AppResult<FdbPersistOutcome> {
    let _guard = lock_topology_resolution().await;
    let txn = begin_write(db).await?;
    acquire_pg_topology_lock(&txn).await?;
    let outcome = resolve_and_persist_in(&txn, now).await?;
    txn.commit().await?;
    Ok(outcome)
}

/// Versão transacional de [`resolve_and_persist_fdb_links`].
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn resolve_and_persist_in<C: ConnectionTrait>(
    txn: &C,
    now: DateTime<Utc>,
) -> AppResult<FdbPersistOutcome> {
    acquire_pg_topology_lock(txn).await?;
    let observations = load_fresh_observations(txn, now).await?;
    if observations.is_empty() {
        return Ok(FdbPersistOutcome::default());
    }

    let fresh_observers: BTreeSet<i64> = observations
        .iter()
        .map(|obs| obs.source_device_id)
        .collect();

    let device_rows = devices::Entity::find()
        .order_by_asc(devices::Column::Id)
        .all(txn)
        .await?;
    let interface_rows = device_interfaces::Entity::find()
        .order_by_asc(interfaces_entity::Column::Id)
        .all(txn)
        .await?;
    let discovery_ip_macs = load_latest_discovery_ip_macs(txn).await?;

    let fdb_devices: Vec<FdbDeviceInfo> = device_rows
        .iter()
        .map(|device| FdbDeviceInfo {
            id: device.id,
            name: device.name.clone(),
            device_type: device.r#type.clone(),
            ip_address: device.ip_address.clone(),
        })
        .collect();
    let fdb_interfaces: Vec<FdbInterfaceInfo> = interface_rows
        .iter()
        .map(|iface| FdbInterfaceInfo {
            id: iface.id,
            device_id: iface.device_id,
            snmp_index: iface.snmp_index,
            name: iface.name.clone(),
            description: iface.description.clone(),
            alias: iface.alias.clone(),
            mac_address: iface.mac_address.clone(),
            if_type: iface.r#type.clone(),
        })
        .collect();

    let directory = FdbMacDirectory::build(&fdb_devices, &fdb_interfaces, &discovery_ip_macs);
    let resolved_links =
        resolve_fdb_topology(&fdb_devices, &fdb_interfaces, &directory, &observations);

    let resolved_count = resolved_links.len();
    let mut resolved_summary = ResolvedFdbSummary::from_links(&resolved_links);
    let persisted = persist_links_in_at(txn, resolved_links, now).await?;
    let pruned_fdb =
        prune_stale_fdb_links(txn, &fresh_observers, &mut resolved_summary, now).await?;
    let pruned_inferred = prune_superseded_inferred_links(txn, &device_rows).await?;

    Ok(FdbPersistOutcome {
        resolved: resolved_count,
        created: persisted.created,
        updated: persisted.updated,
        pruned_inferred,
        pruned_fdb,
    })
}

/// Resumo dos enlaces `mac_fdb` resolvidos nesta rodada para decidir, sem
/// flapping, quais enlaces antigos foram superados e quais apenas sofreram
/// envelhecimento temporário de tabela FDB.
struct ResolvedFdbSummary {
    pairs: BTreeSet<(i64, i64)>,
    sources: BTreeSet<i64>,
    targets_by_device: BTreeMap<i64, BTreeSet<i64>>,
    peers_by_port: BTreeMap<(i64, i64), BTreeSet<i64>>,
    components: DisjointSet,
}

impl ResolvedFdbSummary {
    fn from_links(links: &[NetworkLink]) -> Self {
        let mut summary = Self {
            pairs: BTreeSet::new(),
            sources: BTreeSet::new(),
            targets_by_device: BTreeMap::new(),
            peers_by_port: BTreeMap::new(),
            components: DisjointSet::new(),
        };
        for link in links {
            summary
                .pairs
                .insert(pair_key(link.source_device_id, link.target_device_id));
            summary.sources.insert(link.source_device_id);
            summary
                .targets_by_device
                .entry(link.target_device_id)
                .or_default()
                .insert(link.source_device_id);
            if let Some(src_iface) = link.source_interface_id {
                summary
                    .peers_by_port
                    .entry((link.source_device_id, src_iface))
                    .or_default()
                    .insert(link.target_device_id);
            }
            if let Some(tgt_iface) = link.target_interface_id {
                summary
                    .peers_by_port
                    .entry((link.target_device_id, tgt_iface))
                    .or_default()
                    .insert(link.source_device_id);
            }
            summary
                .components
                .union(link.source_device_id, link.target_device_id);
        }
        summary
    }

    /// Indica se um enlace `mac_fdb` não confirmado `(old_src, old_tgt)` fora de
    /// `self.pairs` foi **superado** nesta rodada:
    ///
    /// 1. `old_src` e `old_tgt` já pertencem ao mesmo componente conexo no grafo
    ///    FDB recém-resolvido (ex.: `R → H` quando `R ↔ S1 → H` foi resolvido,
    ///    ou `R ↔ S2` quando `R ↔ S1 ↔ S2` chegou);
    /// 2. `old_tgt` (folha/sem FDB próprio ativo e não `source_device_id` de
    ///    outro enlace nesta rodada) foi reatribuído como destino de outra
    ///    origem `new_src != old_src` — inclusive quando `old_src` está fora de
    ///    `fresh_observers` (observador expirado > 24 h);
    /// 3. A mesma porta física `target_interface_id` de `old_tgt` foi ligada a
    ///    outro vizinho nesta rodada.
    ///
    /// Nunca marca um enlace de backbone switch↔switch como superado apenas
    /// porque um dos switches também participa de outro enlace de backbone em
    /// outra porta.
    fn is_superseded(
        &mut self,
        row: &device_links::Model,
        fresh_observers: &BTreeSet<i64>,
    ) -> bool {
        let old_src = row.source_device_id;
        let old_tgt = row.target_device_id;
        if self.components.connected(old_src, old_tgt) {
            return true;
        }
        let target_is_leaf =
            !fresh_observers.contains(&old_tgt) && !self.sources.contains(&old_tgt);
        if target_is_leaf
            && self
                .targets_by_device
                .get(&old_tgt)
                .is_some_and(|new_srcs| new_srcs.iter().any(|&src| src != old_src))
        {
            return true;
        }
        if let Some(tgt_iface) = row.target_interface_id {
            if self
                .peers_by_port
                .get(&(old_tgt, tgt_iface))
                .is_some_and(|peers| peers.iter().any(|&peer| peer != old_src))
            {
                return true;
            }
        }
        false
    }
}

/// Remove enlaces `mac_fdb` **não confirmados** que saíram do conjunto
/// recém-resolvido sem causar flapping em hosts ociosos:
///
/// - **Caso (a) — SUPERADO**: poda imediatamente (mesmo com `last_seen_at`
///   recente e mesmo que `old_src` não esteja em `fresh_observers`, evitando
///   enlaces duplicados quando um observador velho > 24 h perde um host para
///   um observador fresco);
/// - **Caso (b) — Ausente após carência**: quando não foi superado, só poda se
///   pelo menos uma ponta estiver em `fresh_observers` **E** `last_seen_at`
///   tiver vencido [`FDB_ABSENCE_GRACE`] (`None` ou `now - last_seen_at > 1 h`).
async fn prune_stale_fdb_links<C: ConnectionTrait>(
    txn: &C,
    fresh_observers: &BTreeSet<i64>,
    resolved: &mut ResolvedFdbSummary,
    now: DateTime<Utc>,
) -> AppResult<usize> {
    if fresh_observers.is_empty() {
        return Ok(0);
    }
    let fdb_rows = device_links::Entity::find()
        .filter(links_entity::Column::DiscoveryMethod.eq(FDB_METHOD))
        .filter(links_entity::Column::Confirmed.eq(false))
        .all(txn)
        .await?;

    let obsolete_ids: Vec<i64> = fdb_rows
        .into_iter()
        .filter(|row| {
            let pair = pair_key(row.source_device_id, row.target_device_id);
            if resolved.pairs.contains(&pair) {
                return false;
            }
            let older_than = |grace: Duration| {
                row.last_seen_at
                    .is_none_or(|seen| now.signed_duration_since(seen.with_timezone(&Utc)) > grace)
            };
            if resolved.is_superseded(row, fresh_observers) {
                // Superado sai na hora: segurá-lo deixaria o host em dois
                // lugares (o observador de cima continua vendo o host pelo
                // tronco, então "ainda vê" não separa mudança de oscilação).
                return true;
            }
            let has_fresh_endpoint = fresh_observers.contains(&row.source_device_id)
                || fresh_observers.contains(&row.target_device_id);
            if !has_fresh_endpoint {
                return false;
            }
            older_than(FDB_ABSENCE_GRACE)
        })
        .map(|row| row.id)
        .collect();

    let count = obsolete_ids.len();
    for chunk in obsolete_ids.chunks(IDS_PER_QUERY) {
        device_links::Entity::delete_many()
            .filter(links_entity::Column::Id.is_in(chunk.to_vec()))
            .exec(txn)
            .await?;
    }
    Ok(count)
}

/// Remove enlaces `subnet_inference` **não confirmados** de dispositivos finais
/// que agora possuem uplink observado segundo o predicado canônico
/// [`devices_with_observed_uplink`] (M8 — idêntico ao usado por `infer_uplinks`).
async fn prune_superseded_inferred_links<C: ConnectionTrait>(
    txn: &C,
    devices: &[devices::Model],
) -> AppResult<usize> {
    let all_links = device_links::Entity::find().all(txn).await?;
    let link_refs: Vec<ExistingLinkRef<'_>> = all_links
        .iter()
        .map(|row| ExistingLinkRef {
            source_device_id: row.source_device_id,
            target_device_id: row.target_device_id,
            discovery_method: row.discovery_method.as_str(),
            confirmed: row.confirmed,
        })
        .collect();
    let attached = devices_with_observed_uplink(devices, link_refs);
    if attached.is_empty() {
        return Ok(0);
    }

    let device_type_by_id: BTreeMap<i64, &str> = devices
        .iter()
        .map(|device| (device.id, device.r#type.as_str()))
        .collect();
    let is_attached_non_infra = |device_id: i64| {
        device_type_by_id
            .get(&device_id)
            .is_some_and(|kind| infra_rank(kind).is_none())
            && attached.contains(&device_id)
    };

    let obsolete_ids: Vec<i64> = all_links
        .into_iter()
        .filter(|row| row.discovery_method == INFERRED_METHOD && !row.confirmed)
        .filter(|row| {
            is_attached_non_infra(row.source_device_id)
                || is_attached_non_infra(row.target_device_id)
        })
        .map(|row| row.id)
        .collect();

    let count = obsolete_ids.len();
    for chunk in obsolete_ids.chunks(IDS_PER_QUERY) {
        device_links::Entity::delete_many()
            .filter(links_entity::Column::Id.is_in(chunk.to_vec()))
            .exec(txn)
            .await?;
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use sea_orm::{ActiveModelTrait, Database, EntityTrait, Set};
    use sea_orm_migration::MigratorTrait;

    use super::*;
    use crate::{
        migrations::TestMigrator,
        topology::{
            link_resolver::{persist_resolved_links_detailed, NetworkLink},
            service::{get_topology, infer_subnet_links},
        },
    };
    use netmonitor_core::models::{discovery_results, discovery_runs, networks};

    async fn db_in_memory() -> DatabaseConnection {
        let db = Database::connect("sqlite::memory:").await.expect("sqlite");
        TestMigrator::up(&db, None).await.expect("migrations");
        db
    }

    async fn insert_device(
        db: &DatabaseConnection,
        name: &str,
        device_type: &str,
        network_id: Option<i64>,
        ip: Option<&str>,
    ) -> devices::Model {
        let now = Utc::now();
        devices::ActiveModel {
            name: Set(name.into()),
            r#type: Set(device_type.into()),
            network_id: Set(network_id),
            ip_address: Set(ip.map(Into::into)),
            status: Set("online".into()),
            created_at: Set(now.into()),
            updated_at: Set(now.into()),
            ..Default::default()
        }
        .insert(db)
        .await
        .expect("device")
    }

    async fn insert_iface(
        db: &DatabaseConnection,
        device_id: i64,
        name: &str,
        snmp_index: Option<i32>,
        mac: Option<&str>,
        if_type: Option<&str>,
    ) -> device_interfaces::Model {
        let now = Utc::now();
        device_interfaces::ActiveModel {
            device_id: Set(device_id),
            snmp_index: Set(snmp_index),
            name: Set(name.into()),
            mac_address: Set(mac.map(Into::into)),
            r#type: Set(if_type.map(Into::into)),
            admin_status: Set(Some("up".into())),
            oper_status: Set(Some("up".into())),
            speed: Set(Some(1_000_000_000)),
            created_at: Set(now.into()),
            updated_at: Set(now.into()),
            ..Default::default()
        }
        .insert(db)
        .await
        .expect("iface")
    }

    #[tokio::test]
    async fn migracao_persistencia_resolucao_fdb_substitui_inferencia_e_aparece_na_topologia() {
        let db = db_in_memory().await;
        let now = Utc::now();

        let net = networks::ActiveModel {
            name: Set("LAN".into()),
            cidr: Set("10.0.0.0/24".into()),
            scan_interval: Set(60),
            created_at: Set(now.into()),
            updated_at: Set(now.into()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .expect("network");

        let router = insert_device(&db, "Borda", "router", Some(net.id), Some("10.0.0.1")).await;
        let switch = insert_device(&db, "Switch-1", "switch", Some(net.id), Some("10.0.0.2")).await;
        let host = insert_device(&db, "Printer", "printer", Some(net.id), Some("10.0.0.50")).await;

        let rt_lan1 = insert_iface(
            &db,
            router.id,
            "lan1",
            Some(1),
            Some("aa:00:00:00:00:01"),
            Some("ethernetCsmacd"),
        )
        .await;
        let sw_eth1 = insert_iface(
            &db,
            switch.id,
            "ether1",
            Some(1),
            Some("aa:00:00:00:00:02"),
            Some("ethernetCsmacd"),
        )
        .await;
        let sw_eth4 = insert_iface(
            &db,
            switch.id,
            "ether4",
            Some(4),
            None,
            Some("ethernetCsmacd"),
        )
        .await;

        // Printer teve MAC descoberto na última varredura (sem SNMP).
        let run = discovery_runs::ActiveModel {
            network_id: Set(net.id),
            status: Set("completed".into()),
            started_at: Set(now.into()),
            finished_at: Set(Some(now.into())),
            created_at: Set(now.into()),
            updated_at: Set(now.into()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .expect("run");
        discovery_results::ActiveModel {
            discovery_run_id: Set(run.id),
            ip_address: Set("10.0.0.50".into()),
            mac_address: Set(Some("aa:00:00:00:00:50".into())),
            confidence: Set(90),
            first_seen_at: Set(now.into()),
            last_seen_at: Set(now.into()),
            created_at: Set(now.into()),
            updated_at: Set(now.into()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .expect("discovery result");

        // 1. Antes do FDB, a inferência liga Printer diretamente à Borda.
        assert_eq!(infer_subnet_links(&db).await.expect("infer"), 1);
        let initial_links = device_links::Entity::find().all(&db).await.unwrap();
        assert_eq!(initial_links.len(), 1);
        assert_eq!(initial_links[0].source_device_id, router.id);
        assert_eq!(initial_links[0].target_device_id, host.id);
        assert_eq!(initial_links[0].discovery_method, INFERRED_METHOD);

        // 2. Chegam as tabelas FDB da Borda e do Switch-1 em ciclos separados.
        replace_device_observations(
            &db,
            router.id,
            &[FdbSourceKind::OpenwrtSsh],
            &[
                FdbObservation {
                    source_device_id: router.id,
                    mac_address: "aa:00:00:00:00:02".into(),
                    port: FdbPortRef {
                        interface_id: Some(rt_lan1.id),
                        interface_name: Some("lan1".into()),
                        if_index: Some(1),
                        bridge_port: None,
                    },
                    vlan_id: Some(1),
                    source_kind: FdbSourceKind::OpenwrtSsh,
                    observed_at: now,
                },
                FdbObservation {
                    source_device_id: router.id,
                    mac_address: "aa:00:00:00:00:50".into(),
                    port: FdbPortRef {
                        interface_id: Some(rt_lan1.id),
                        interface_name: Some("lan1".into()),
                        if_index: Some(1),
                        bridge_port: None,
                    },
                    vlan_id: Some(1),
                    source_kind: FdbSourceKind::OpenwrtSsh,
                    observed_at: now,
                },
            ],
        )
        .await
        .expect("save router fdb");

        replace_device_observations(
            &db,
            switch.id,
            &[FdbSourceKind::SnmpBridge, FdbSourceKind::SnmpQbridge],
            &[
                FdbObservation {
                    source_device_id: switch.id,
                    mac_address: "aa:00:00:00:00:01".into(),
                    port: FdbPortRef {
                        interface_id: None,
                        interface_name: None,
                        if_index: Some(1),
                        bridge_port: Some(1),
                    },
                    vlan_id: None,
                    source_kind: FdbSourceKind::SnmpBridge,
                    observed_at: now,
                },
                FdbObservation {
                    source_device_id: switch.id,
                    mac_address: "aa:00:00:00:00:50".into(),
                    port: FdbPortRef {
                        interface_id: None,
                        interface_name: None,
                        if_index: Some(4),
                        bridge_port: Some(4),
                    },
                    vlan_id: None,
                    source_kind: FdbSourceKind::SnmpBridge,
                    observed_at: now,
                },
            ],
        )
        .await
        .expect("save switch fdb");

        // 3. Resolução FDB cria Borda(lan1)<->Switch(ether1) e Switch(ether4)<->Printer
        //    e poda o enlace inferido obsoleto Borda<->Printer!
        let outcome = resolve_and_persist_fdb_links(&db, now)
            .await
            .expect("resolve fdb");
        assert_eq!(outcome.resolved, 2);
        assert_eq!(outcome.created, 2);
        assert_eq!(outcome.pruned_inferred, 1);

        // 4. Rodar infer_subnet_links de novo NÃO recria Borda<->Printer!
        assert_eq!(infer_subnet_links(&db).await.expect("re-infer"), 0);

        // 5. get_topology devolve exatamente os dois enlaces físicos com portas!
        let graph = get_topology(&db, None).await.expect("topology");
        assert_eq!(graph.edges.len(), 2);
        let rt_sw = graph
            .edges
            .iter()
            .find(|e| e.source == router.id && e.target == switch.id)
            .expect("router -> switch");
        assert_eq!(rt_sw.discovery_method, FDB_METHOD);
        assert_eq!(rt_sw.source_interface_name.as_deref(), Some("lan1"));
        assert_eq!(rt_sw.target_interface_name.as_deref(), Some("ether1"));
        assert_eq!(rt_sw.source_interface_id, Some(rt_lan1.id));
        assert_eq!(rt_sw.target_interface_id, Some(sw_eth1.id));

        let sw_host = graph
            .edges
            .iter()
            .find(|e| e.source == switch.id && e.target == host.id)
            .expect("switch -> printer");
        assert_eq!(sw_host.discovery_method, FDB_METHOD);
        assert_eq!(sw_host.source_interface_name.as_deref(), Some("ether4"));
        assert_eq!(sw_host.source_interface_id, Some(sw_eth4.id));
    }

    #[tokio::test]
    async fn fdb_nao_rebaixa_lldp_nem_manual_mas_completa_porta_ausente() {
        let db = db_in_memory().await;
        let now = Utc::now();
        let router = insert_device(&db, "Borda", "router", None, Some("10.0.0.1")).await;
        let switch = insert_device(&db, "Switch", "switch", None, Some("10.0.0.2")).await;
        let rt_lan1 = insert_iface(
            &db,
            router.id,
            "lan1",
            Some(1),
            Some("aa:00:00:00:00:01"),
            Some("ethernetCsmacd"),
        )
        .await;
        let sw_eth1 = insert_iface(
            &db,
            switch.id,
            "ether1",
            Some(1),
            Some("aa:00:00:00:00:02"),
            Some("ethernetCsmacd"),
        )
        .await;

        // Enlace LLDP gravado apenas com a porta da origem (sem a porta do switch).
        persist_resolved_links_detailed(
            &db,
            vec![NetworkLink {
                source_device_id: router.id,
                target_device_id: switch.id,
                source_interface_id: Some(rt_lan1.id),
                target_interface_id: None,
                link_type: "lldp".into(),
                discovery_method: "lldp".into(),
                confidence: 95,
                confirmed: false,
            }],
        )
        .await
        .expect("seed lldp");

        replace_device_observations(
            &db,
            router.id,
            &[FdbSourceKind::OpenwrtSsh],
            &[FdbObservation {
                source_device_id: router.id,
                mac_address: "aa:00:00:00:00:02".into(),
                port: FdbPortRef {
                    interface_id: Some(rt_lan1.id),
                    interface_name: Some("lan1".into()),
                    if_index: Some(1),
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
            &db,
            switch.id,
            &[FdbSourceKind::MikrotikSsh],
            &[FdbObservation {
                source_device_id: switch.id,
                mac_address: "aa:00:00:00:00:01".into(),
                port: FdbPortRef {
                    interface_id: Some(sw_eth1.id),
                    interface_name: Some("ether1".into()),
                    if_index: Some(1),
                    bridge_port: None,
                },
                vlan_id: None,
                source_kind: FdbSourceKind::MikrotikSsh,
                observed_at: now,
            }],
        )
        .await
        .unwrap();

        let outcome = resolve_and_persist_fdb_links(&db, now).await.unwrap();
        assert_eq!(outcome.updated, 1);

        let links = device_links::Entity::find().all(&db).await.unwrap();
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].discovery_method, "lldp");
        assert_eq!(links[0].confidence, 95);
        // Porta do destino que faltava foi completada pelo FDB!
        assert_eq!(links[0].source_interface_id, Some(rt_lan1.id));
        assert_eq!(links[0].target_interface_id, Some(sw_eth1.id));
    }

    #[tokio::test]
    async fn poda_enlaces_mac_fdb_antigos_quando_segundo_switch_chega_ou_host_muda_de_ap_mas_preserva_observador_sem_fdb_fresco(
    ) {
        // Regressão A1:
        // 1. Roteador (1) vê Host (3) primeiro -> cria mac_fdb (1, 3).
        // 2. Depois chega o FDB do Switch (2) revelando que lan1 da Borda é tronco
        //    e o Host está em Switch:ether4 -> o enlace mac_fdb antigo (1, 3) DEVE
        //    ser podado na mesma transação!
        // 3. Um enlace mac_fdb confirmado nunca é podado.
        // 4. Um AP-Offline (4) cujo FDB expirou (> 24 h) NÃO perde o enlace mac_fdb
        //    (4, 5) quando outros observadores rodam resolução.
        let db = db_in_memory().await;
        let now = Utc::now();

        let router = insert_device(&db, "Borda", "router", None, Some("10.0.0.1")).await;
        let switch = insert_device(&db, "Switch-1", "switch", None, Some("10.0.0.2")).await;
        let host = insert_device(&db, "Host-1", "server", None, Some("10.0.0.10")).await;
        let ap_stale =
            insert_device(&db, "AP-Offline", "access_point", None, Some("10.0.0.3")).await;
        let laptop = insert_device(&db, "Laptop", "workstation", None, Some("10.0.0.20")).await;
        let confirmed_host =
            insert_device(&db, "Confirmado", "server", None, Some("10.0.0.30")).await;

        let rt_lan1 = insert_iface(
            &db,
            router.id,
            "lan1",
            Some(1),
            Some("aa:00:00:00:00:01"),
            Some("ethernetCsmacd"),
        )
        .await;
        let sw_eth1 = insert_iface(
            &db,
            switch.id,
            "ether1",
            Some(1),
            Some("aa:00:00:00:00:02"),
            Some("ethernetCsmacd"),
        )
        .await;
        let sw_eth4 = insert_iface(
            &db,
            switch.id,
            "ether4",
            Some(4),
            None,
            Some("ethernetCsmacd"),
        )
        .await;
        let _host_eth = insert_iface(
            &db,
            host.id,
            "eth0",
            Some(1),
            Some("aa:00:00:00:00:10"),
            Some("ethernetCsmacd"),
        )
        .await;

        // Semente 1: enlace mac_fdb de AP-Offline (sem FDB fresco) -> DEVE sobreviver!
        // Semente 2: enlace mac_fdb confirmado na Borda -> DEVE sobreviver!
        persist_resolved_links_detailed(
            &db,
            vec![
                NetworkLink {
                    source_device_id: ap_stale.id,
                    target_device_id: laptop.id,
                    source_interface_id: None,
                    target_interface_id: None,
                    link_type: "wireless".into(),
                    discovery_method: FDB_METHOD.into(),
                    confidence: 80,
                    confirmed: false,
                },
                NetworkLink {
                    source_device_id: router.id,
                    target_device_id: confirmed_host.id,
                    source_interface_id: Some(rt_lan1.id),
                    target_interface_id: None,
                    link_type: "ethernet".into(),
                    discovery_method: FDB_METHOD.into(),
                    confidence: 80,
                    confirmed: true,
                },
            ],
        )
        .await
        .unwrap();

        // FDB expirado (> 24 h) do AP-Offline.
        replace_device_observations(
            &db,
            ap_stale.id,
            &[FdbSourceKind::OpenwrtSsh],
            &[FdbObservation {
                source_device_id: ap_stale.id,
                mac_address: "aa:00:00:00:00:20".into(),
                port: FdbPortRef {
                    interface_id: None,
                    interface_name: Some("phy0-ap0".into()),
                    if_index: None,
                    bridge_port: None,
                },
                vlan_id: None,
                source_kind: FdbSourceKind::OpenwrtSsh,
                observed_at: now - Duration::hours(30),
            }],
        )
        .await
        .unwrap();

        // Ciclo 1: apenas a Borda reporta FDB -> cria Borda <-> Switch e Borda <-> Host.
        replace_device_observations(
            &db,
            router.id,
            &[FdbSourceKind::OpenwrtSsh],
            &[
                FdbObservation {
                    source_device_id: router.id,
                    mac_address: "aa:00:00:00:00:02".into(),
                    port: FdbPortRef {
                        interface_id: Some(rt_lan1.id),
                        interface_name: Some("lan1".into()),
                        if_index: Some(1),
                        bridge_port: None,
                    },
                    vlan_id: None,
                    source_kind: FdbSourceKind::OpenwrtSsh,
                    observed_at: now,
                },
                FdbObservation {
                    source_device_id: router.id,
                    mac_address: "aa:00:00:00:00:10".into(),
                    port: FdbPortRef {
                        interface_id: Some(rt_lan1.id),
                        interface_name: Some("lan1".into()),
                        if_index: Some(1),
                        bridge_port: None,
                    },
                    vlan_id: None,
                    source_kind: FdbSourceKind::OpenwrtSsh,
                    observed_at: now,
                },
            ],
        )
        .await
        .unwrap();

        let first = resolve_and_persist_fdb_links(&db, now).await.unwrap();
        assert_eq!(first.created, 2);
        assert_eq!(first.pruned_fdb, 0);

        // Ciclo 2: chega o FDB do Switch -> revela que Host está em Switch:ether4!
        replace_device_observations(
            &db,
            switch.id,
            &[FdbSourceKind::SnmpBridge],
            &[
                FdbObservation {
                    source_device_id: switch.id,
                    mac_address: "aa:00:00:00:00:01".into(),
                    port: FdbPortRef {
                        interface_id: Some(sw_eth1.id),
                        interface_name: Some("ether1".into()),
                        if_index: Some(1),
                        bridge_port: Some(1),
                    },
                    vlan_id: None,
                    source_kind: FdbSourceKind::SnmpBridge,
                    observed_at: now,
                },
                FdbObservation {
                    source_device_id: switch.id,
                    mac_address: "aa:00:00:00:00:10".into(),
                    port: FdbPortRef {
                        interface_id: Some(sw_eth4.id),
                        interface_name: Some("ether4".into()),
                        if_index: Some(4),
                        bridge_port: Some(4),
                    },
                    vlan_id: None,
                    source_kind: FdbSourceKind::SnmpBridge,
                    observed_at: now,
                },
            ],
        )
        .await
        .unwrap();

        let second = resolve_and_persist_fdb_links(&db, now).await.unwrap();
        assert_eq!(
            second.pruned_fdb, 1,
            "enlace mac_fdb antigo Borda <-> Host deve ser podado imediatamente"
        );
        assert!(second.changed());

        let pairs: BTreeSet<(i64, i64)> = device_links::Entity::find()
            .all(&db)
            .await
            .unwrap()
            .into_iter()
            .map(|l| pair_key(l.source_device_id, l.target_device_id))
            .collect();
        assert!(
            !pairs.contains(&pair_key(router.id, host.id)),
            "Host não pode mais aparecer ligado à Borda"
        );
        assert!(pairs.contains(&pair_key(router.id, switch.id)));
        assert!(pairs.contains(&pair_key(switch.id, host.id)));
        assert!(
            pairs.contains(&pair_key(ap_stale.id, laptop.id)),
            "AP sem FDB fresco não pode ter seu enlace mac_fdb podado"
        );
        assert!(
            pairs.contains(&pair_key(router.id, confirmed_host.id)),
            "enlace mac_fdb confirmado não pode ser podado"
        );

        // Ciclo 3: Host muda do Switch-1 para um AP-2 novo (Switch-1 continua
        // com FDB fresco vendo a Borda, mas não vê mais o Host) -> (Switch-1, Host)
        // deve ser podado e (AP-2, Host) criado!
        let ap_new = insert_device(&db, "AP-2", "access_point", None, Some("10.0.0.4")).await;
        let ap_new_wifi =
            insert_iface(&db, ap_new.id, "phy0-ap0", None, None, Some("ieee80211")).await;
        replace_device_observations(
            &db,
            switch.id,
            &[FdbSourceKind::SnmpBridge],
            &[FdbObservation {
                source_device_id: switch.id,
                mac_address: "aa:00:00:00:00:01".into(),
                port: FdbPortRef {
                    interface_id: Some(sw_eth1.id),
                    interface_name: Some("ether1".into()),
                    if_index: Some(1),
                    bridge_port: Some(1),
                },
                vlan_id: None,
                source_kind: FdbSourceKind::SnmpBridge,
                observed_at: now + Duration::minutes(1),
            }],
        )
        .await
        .unwrap();
        replace_device_observations(
            &db,
            ap_new.id,
            &[FdbSourceKind::OpenwrtSsh],
            &[FdbObservation {
                source_device_id: ap_new.id,
                mac_address: "aa:00:00:00:00:10".into(),
                port: FdbPortRef {
                    interface_id: Some(ap_new_wifi.id),
                    interface_name: Some("phy0-ap0".into()),
                    if_index: None,
                    bridge_port: None,
                },
                vlan_id: None,
                source_kind: FdbSourceKind::OpenwrtSsh,
                observed_at: now + Duration::minutes(1),
            }],
        )
        .await
        .unwrap();

        let third = resolve_and_persist_fdb_links(&db, now + Duration::minutes(1))
            .await
            .unwrap();
        assert_eq!(third.created, 1);
        assert_eq!(third.pruned_fdb, 1);
        let pairs_after_move: BTreeSet<(i64, i64)> = device_links::Entity::find()
            .all(&db)
            .await
            .unwrap()
            .into_iter()
            .map(|l| pair_key(l.source_device_id, l.target_device_id))
            .collect();
        assert!(!pairs_after_move.contains(&pair_key(switch.id, host.id)));
        assert!(pairs_after_move.contains(&pair_key(ap_new.id, host.id)));
    }

    #[tokio::test]
    async fn replace_device_observations_nao_regrava_quando_retrato_igual_e_limpa_outras_fontes() {
        // Regressões B3 e B6:
        // - B3: gravar retrato idêntico retorna changed=false sem DELETE+INSERT (mesmos IDs!);
        // - B6: gravar fonte SSH substitui/limpa linhas antigas de fonte SNMP no mesmo dispositivo.
        let db = db_in_memory().await;
        let now = Utc::now();
        let dev = insert_device(&db, "MikroTik", "switch", None, Some("10.0.0.2")).await;

        let snmp_obs = vec![FdbObservation {
            source_device_id: dev.id,
            mac_address: "aa:bb:cc:dd:ee:01".into(),
            port: FdbPortRef {
                interface_id: None,
                interface_name: Some("ether1".into()),
                if_index: Some(1),
                bridge_port: Some(1),
            },
            vlan_id: Some(10),
            source_kind: FdbSourceKind::SnmpQbridge,
            observed_at: now,
        }];

        let first = replace_device_observations(
            &db,
            dev.id,
            &[FdbSourceKind::SnmpBridge, FdbSourceKind::SnmpQbridge],
            &snmp_obs,
        )
        .await
        .unwrap();
        assert_eq!(
            first,
            FdbReplaceOutcome {
                stored: 1,
                changed: true
            }
        );

        let ids_after_first: Vec<i64> = device_fdb_entries::Entity::find()
            .all(&db)
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.id)
            .collect();

        // B3: mesma observação 5 min depois -> NÃO regrava (changed == false e mesmos IDs!).
        let mut same_later = snmp_obs.clone();
        same_later[0].observed_at = now + Duration::minutes(5);
        let second = replace_device_observations(
            &db,
            dev.id,
            &[FdbSourceKind::SnmpBridge, FdbSourceKind::SnmpQbridge],
            &same_later,
        )
        .await
        .unwrap();
        assert_eq!(
            second,
            FdbReplaceOutcome {
                stored: 1,
                changed: false
            }
        );
        let ids_after_second: Vec<i64> = device_fdb_entries::Entity::find()
            .all(&db)
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.id)
            .collect();
        assert_eq!(
            ids_after_first, ids_after_second,
            "retrato inalterado não pode apagar nem reinserir linhas"
        );

        // B6: chega retrato SSH do mesmo equipamento -> remove a linha antiga de SNMP!
        let ssh_obs = vec![FdbObservation {
            source_device_id: dev.id,
            mac_address: "aa:bb:cc:dd:ee:02".into(),
            port: FdbPortRef {
                interface_id: None,
                interface_name: Some("ether2".into()),
                if_index: None,
                bridge_port: None,
            },
            vlan_id: None,
            source_kind: FdbSourceKind::MikrotikSsh,
            observed_at: now + Duration::minutes(6),
        }];
        let third =
            replace_device_observations(&db, dev.id, &[FdbSourceKind::MikrotikSsh], &ssh_obs)
                .await
                .unwrap();
        assert_eq!(
            third,
            FdbReplaceOutcome {
                stored: 1,
                changed: true
            }
        );

        let remaining = device_fdb_entries::Entity::find().all(&db).await.unwrap();
        assert_eq!(
            remaining.len(),
            1,
            "fontes SNMP e SSH não podem coexistir no mesmo dispositivo"
        );
        assert_eq!(remaining[0].source_kind, "mikrotik_ssh");
        assert_eq!(remaining[0].mac_address, "aa:bb:cc:dd:ee:02");
    }

    #[tokio::test]
    async fn retencao_fdb_remove_entradas_com_mais_de_24h_e_mantem_recentes() {
        // Regressão B7: retenção apaga apenas entradas com observed_at < now - 24h.
        let db = db_in_memory().await;
        let now = Utc::now();
        let dev = insert_device(&db, "Switch", "switch", None, Some("10.0.0.2")).await;

        replace_device_observations(
            &db,
            dev.id,
            &[FdbSourceKind::SnmpBridge],
            &[
                FdbObservation {
                    source_device_id: dev.id,
                    mac_address: "aa:00:00:00:00:01".into(),
                    port: FdbPortRef {
                        interface_id: None,
                        interface_name: Some("ether1".into()),
                        if_index: Some(1),
                        bridge_port: Some(1),
                    },
                    vlan_id: None,
                    source_kind: FdbSourceKind::SnmpBridge,
                    observed_at: now - FDB_MAX_AGE - Duration::minutes(1),
                },
                FdbObservation {
                    source_device_id: dev.id,
                    mac_address: "aa:00:00:00:00:02".into(),
                    port: FdbPortRef {
                        interface_id: None,
                        interface_name: Some("ether2".into()),
                        if_index: Some(2),
                        bridge_port: Some(2),
                    },
                    vlan_id: None,
                    source_kind: FdbSourceKind::SnmpBridge,
                    observed_at: now - Duration::hours(1),
                },
            ],
        )
        .await
        .unwrap();

        let deleted = prune_expired_observations(&db, now).await.unwrap();
        assert_eq!(deleted, 1);

        let remaining = device_fdb_entries::Entity::find().all(&db).await.unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].mac_address, "aa:00:00:00:00:02");
    }

    #[tokio::test]
    async fn resolucao_concorrente_e_serializada_sem_duplicar_enlaces() {
        // Regressão A3: múltiplas resoluções concorrentes serializam e nunca
        // inserem pares duplicados em device_links.
        let db = db_in_memory().await;
        let now = Utc::now();
        let sw = insert_device(&db, "Switch", "switch", None, Some("10.0.0.1")).await;
        let host = insert_device(&db, "Host", "server", None, Some("10.0.0.10")).await;
        let _sw_p = insert_iface(&db, sw.id, "ether1", Some(1), None, None).await;
        let _h_p = insert_iface(
            &db,
            host.id,
            "eth0",
            Some(1),
            Some("aa:bb:cc:dd:ee:10"),
            None,
        )
        .await;

        replace_device_observations(
            &db,
            sw.id,
            &[FdbSourceKind::SnmpBridge],
            &[FdbObservation {
                source_device_id: sw.id,
                mac_address: "aa:bb:cc:dd:ee:10".into(),
                port: FdbPortRef {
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

        let (r1, r2, r3, r4) = tokio::join!(
            resolve_and_persist_fdb_links(&db, now),
            resolve_and_persist_fdb_links(&db, now),
            resolve_and_persist_fdb_links(&db, now),
            resolve_and_persist_fdb_links(&db, now),
        );
        let outcomes = [r1.unwrap(), r2.unwrap(), r3.unwrap(), r4.unwrap()];
        let total_created: usize = outcomes.iter().map(|o| o.created).sum();
        assert_eq!(total_created, 1);
        let rows = device_links::Entity::find().all(&db).await.unwrap();
        assert_eq!(rows.len(), 1);
    }

    #[tokio::test]
    async fn poda_de_inferido_e_infer_subnet_links_usam_predicado_canonico_sem_flapping() {
        // Regressão M8:
        // - AP (access_point) vê Notebook via mac_fdb -> Notebook perde inferido
        //   para Borda, mas o próprio AP MANTÉM o enlace inferido Borda -> AP!
        // - Servidor <-> NAS com enlace manual NÃO perdem o enlace inferido para Borda!
        // - Rodar resolve_and_persist_fdb_links e infer_subnet_links alternadamente
        //   não apaga nem recria nenhum enlace (zero flapping).
        let db = db_in_memory().await;
        let now = Utc::now();
        let net = networks::ActiveModel {
            name: Set("LAN".into()),
            cidr: Set("10.0.0.0/24".into()),
            scan_interval: Set(60),
            created_at: Set(now.into()),
            updated_at: Set(now.into()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();

        let router = insert_device(&db, "Borda", "router", Some(net.id), Some("10.0.0.1")).await;
        let ap = insert_device(&db, "AP", "access_point", Some(net.id), Some("10.0.0.2")).await;
        let laptop = insert_device(
            &db,
            "Notebook",
            "workstation",
            Some(net.id),
            Some("10.0.0.10"),
        )
        .await;
        let server =
            insert_device(&db, "Servidor", "server", Some(net.id), Some("10.0.0.20")).await;
        let nas = insert_device(&db, "NAS", "storage", Some(net.id), Some("10.0.0.21")).await;

        let ap_wifi = insert_iface(&db, ap.id, "phy0-ap0", None, None, Some("ieee80211")).await;
        let _laptop_eth = insert_iface(
            &db,
            laptop.id,
            "wlan0",
            None,
            Some("cc:00:00:00:00:10"),
            Some("ieee80211"),
        )
        .await;

        // Enlace manual Servidor <-> NAS na mesma rede.
        persist_resolved_links_detailed(
            &db,
            vec![NetworkLink {
                source_device_id: server.id,
                target_device_id: nas.id,
                source_interface_id: None,
                target_interface_id: None,
                link_type: "manual".into(),
                discovery_method: "user_defined".into(),
                confidence: 100,
                confirmed: true,
            }],
        )
        .await
        .unwrap();

        // Inferência inicial liga AP, Notebook, Servidor e NAS à Borda (4 inferidos).
        assert_eq!(infer_subnet_links(&db).await.unwrap(), 4);

        // AP reporta FDB observando Notebook em phy0-ap0.
        replace_device_observations(
            &db,
            ap.id,
            &[FdbSourceKind::OpenwrtSsh],
            &[FdbObservation {
                source_device_id: ap.id,
                mac_address: "cc:00:00:00:00:10".into(),
                port: FdbPortRef {
                    interface_id: Some(ap_wifi.id),
                    interface_name: Some("phy0-ap0".into()),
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

        let outcome = resolve_and_persist_fdb_links(&db, now).await.unwrap();
        assert_eq!(outcome.created, 1);
        // Só o inferido Borda -> Notebook é podado; Borda -> AP, Borda -> Servidor e Borda -> NAS FICAM!
        assert_eq!(outcome.pruned_inferred, 1);

        // Recalcular inferência produz exatamente os mesmos 3 inferidos (zero flapping!).
        assert_eq!(infer_subnet_links(&db).await.unwrap(), 3);
        let second = resolve_and_persist_fdb_links(&db, now).await.unwrap();
        assert!(!second.changed());

        let pairs: BTreeSet<(i64, i64)> = device_links::Entity::find()
            .all(&db)
            .await
            .unwrap()
            .into_iter()
            .map(|l| pair_key(l.source_device_id, l.target_device_id))
            .collect();
        assert!(pairs.contains(&pair_key(router.id, ap.id)));
        assert!(pairs.contains(&pair_key(ap.id, laptop.id)));
        assert!(!pairs.contains(&pair_key(router.id, laptop.id)));
        assert!(pairs.contains(&pair_key(router.id, server.id)));
        assert!(pairs.contains(&pair_key(router.id, nas.id)));
        assert!(pairs.contains(&pair_key(server.id, nas.id)));
    }

    #[tokio::test]
    async fn poda_sem_flapping_mantem_host_ocioso_na_carencia_e_poda_apos_uma_hora() {
        // ALTA #1:
        // 1. Host ocioso que some do FDB de um observador fresco dentro da carência
        //    (<= 1 h) mantém o enlace `mac_fdb` com o mesmo id (zero flapping!).
        // 2. Quando o host continua ausente por > 1 h (ex.: 2 h), o enlace é podado.
        // 3. Cadeia de backbone S2 (id menor) <-> S1 <-> R: se R <-> S1 sumir
        //    temporariamente dentro da carência enquanto S2 <-> S1 permanece,
        //    R <-> S1 NÃO pode ser tratado como superado!
        let db = db_in_memory().await;
        let t0 = Utc::now();

        let sw2 = insert_device(&db, "Switch-2", "switch", None, Some("10.0.0.2")).await;
        let sw1 = insert_device(&db, "Switch-1", "switch", None, Some("10.0.0.1")).await;
        let router = insert_device(&db, "Borda", "router", None, Some("10.0.0.254")).await;
        let printer = insert_device(&db, "Impressora", "printer", None, Some("10.0.0.50")).await;

        let sw2_p1 = insert_iface(
            &db,
            sw2.id,
            "ether1",
            Some(1),
            Some("aa:00:00:00:00:02"),
            Some("ethernetCsmacd"),
        )
        .await;
        let sw1_p1 = insert_iface(
            &db,
            sw1.id,
            "ether1",
            Some(1),
            Some("aa:00:00:00:00:01"),
            Some("ethernetCsmacd"),
        )
        .await;
        let sw1_p2 =
            insert_iface(&db, sw1.id, "ether2", Some(2), None, Some("ethernetCsmacd")).await;
        let sw1_p4 =
            insert_iface(&db, sw1.id, "ether4", Some(4), None, Some("ethernetCsmacd")).await;
        let rt_lan1 = insert_iface(
            &db,
            router.id,
            "lan1",
            Some(1),
            Some("aa:00:00:00:00:fe"),
            Some("ethernetCsmacd"),
        )
        .await;
        let _printer_nic = insert_iface(
            &db,
            printer.id,
            "eth0",
            Some(1),
            Some("aa:00:00:00:00:50"),
            Some("ethernetCsmacd"),
        )
        .await;

        // t0: cadeia completa S2 <-> S1 <-> R e S1:ether4 -> Impressora.
        replace_device_observations(
            &db,
            router.id,
            &[FdbSourceKind::OpenwrtSsh],
            &[FdbObservation {
                source_device_id: router.id,
                mac_address: "aa:00:00:00:00:01".into(),
                port: FdbPortRef {
                    interface_id: Some(rt_lan1.id),
                    interface_name: Some("lan1".into()),
                    if_index: Some(1),
                    bridge_port: None,
                },
                vlan_id: None,
                source_kind: FdbSourceKind::OpenwrtSsh,
                observed_at: t0,
            }],
        )
        .await
        .unwrap();
        replace_device_observations(
            &db,
            sw1.id,
            &[FdbSourceKind::SnmpBridge],
            &[
                FdbObservation {
                    source_device_id: sw1.id,
                    mac_address: "aa:00:00:00:00:fe".into(),
                    port: FdbPortRef {
                        interface_id: Some(sw1_p1.id),
                        interface_name: Some("ether1".into()),
                        if_index: Some(1),
                        bridge_port: Some(1),
                    },
                    vlan_id: None,
                    source_kind: FdbSourceKind::SnmpBridge,
                    observed_at: t0,
                },
                FdbObservation {
                    source_device_id: sw1.id,
                    mac_address: "aa:00:00:00:00:02".into(),
                    port: FdbPortRef {
                        interface_id: Some(sw1_p2.id),
                        interface_name: Some("ether2".into()),
                        if_index: Some(2),
                        bridge_port: Some(2),
                    },
                    vlan_id: None,
                    source_kind: FdbSourceKind::SnmpBridge,
                    observed_at: t0,
                },
                FdbObservation {
                    source_device_id: sw1.id,
                    mac_address: "aa:00:00:00:00:50".into(),
                    port: FdbPortRef {
                        interface_id: Some(sw1_p4.id),
                        interface_name: Some("ether4".into()),
                        if_index: Some(4),
                        bridge_port: Some(4),
                    },
                    vlan_id: None,
                    source_kind: FdbSourceKind::SnmpBridge,
                    observed_at: t0,
                },
            ],
        )
        .await
        .unwrap();
        replace_device_observations(
            &db,
            sw2.id,
            &[FdbSourceKind::SnmpBridge],
            &[FdbObservation {
                source_device_id: sw2.id,
                mac_address: "aa:00:00:00:00:01".into(),
                port: FdbPortRef {
                    interface_id: Some(sw2_p1.id),
                    interface_name: Some("ether1".into()),
                    if_index: Some(1),
                    bridge_port: Some(1),
                },
                vlan_id: None,
                source_kind: FdbSourceKind::SnmpBridge,
                observed_at: t0,
            }],
        )
        .await
        .unwrap();

        let initial = resolve_and_persist_fdb_links(&db, t0).await.unwrap();
        assert_eq!(initial.created, 3);
        let printer_link_id = device_links::Entity::find()
            .all(&db)
            .await
            .unwrap()
            .into_iter()
            .find(|l| {
                pair_key(l.source_device_id, l.target_device_id) == pair_key(sw1.id, printer.id)
            })
            .expect("enlace S1 -> Impressora")
            .id;

        // t1 = t0 + 10 min (< FDB_ABSENCE_GRACE): Impressora e Borda somem temporariamente
        // do FDB do Switch-1 (envelhecimento de 300 s), enquanto Switch-2 <-> Switch-1 continua.
        let t1 = t0 + Duration::minutes(10);
        replace_device_observations(
            &db,
            sw1.id,
            &[FdbSourceKind::SnmpBridge],
            &[FdbObservation {
                source_device_id: sw1.id,
                mac_address: "aa:00:00:00:00:02".into(),
                port: FdbPortRef {
                    interface_id: Some(sw1_p2.id),
                    interface_name: Some("ether2".into()),
                    if_index: Some(2),
                    bridge_port: Some(2),
                },
                vlan_id: None,
                source_kind: FdbSourceKind::SnmpBridge,
                observed_at: t1,
            }],
        )
        .await
        .unwrap();
        replace_device_observations(&db, router.id, &[FdbSourceKind::OpenwrtSsh], &[])
            .await
            .unwrap();

        let during_grace = resolve_and_persist_fdb_links(&db, t1).await.unwrap();
        assert_eq!(
            during_grace.pruned_fdb, 0,
            "dentro da carência de 1 h nenhum enlace ocioso ou backbone pode ser podado"
        );
        assert!(!during_grace.changed());

        let links_at_t1 = device_links::Entity::find().all(&db).await.unwrap();
        assert_eq!(links_at_t1.len(), 3);
        let kept_printer = links_at_t1
            .iter()
            .find(|l| {
                pair_key(l.source_device_id, l.target_device_id) == pair_key(sw1.id, printer.id)
            })
            .expect("enlace da impressora preservado");
        assert_eq!(kept_printer.id, printer_link_id);
        assert!(
            links_at_t1
                .iter()
                .any(|l| pair_key(l.source_device_id, l.target_device_id) == pair_key(router.id, sw1.id)),
            "backbone Borda <-> Switch-1 deve ser preservado durante a carência mesmo com S2 -> S1 ativo"
        );

        // t2 = t0 + 2 h (> FDB_ABSENCE_GRACE): Switch-1 ainda é observador fresco
        // (vê Switch-2 em t2) e a Impressora + Borda continuam ausentes há 2 h -> podados!
        let t2 = t0 + Duration::hours(2);
        replace_device_observations(
            &db,
            sw1.id,
            &[FdbSourceKind::SnmpBridge],
            &[FdbObservation {
                source_device_id: sw1.id,
                mac_address: "aa:00:00:00:00:02".into(),
                port: FdbPortRef {
                    interface_id: Some(sw1_p2.id),
                    interface_name: Some("ether2".into()),
                    if_index: Some(2),
                    bridge_port: Some(2),
                },
                vlan_id: None,
                source_kind: FdbSourceKind::SnmpBridge,
                observed_at: t2,
            }],
        )
        .await
        .unwrap();
        replace_device_observations(
            &db,
            sw2.id,
            &[FdbSourceKind::SnmpBridge],
            &[FdbObservation {
                source_device_id: sw2.id,
                mac_address: "aa:00:00:00:00:01".into(),
                port: FdbPortRef {
                    interface_id: Some(sw2_p1.id),
                    interface_name: Some("ether1".into()),
                    if_index: Some(1),
                    bridge_port: Some(1),
                },
                vlan_id: None,
                source_kind: FdbSourceKind::SnmpBridge,
                observed_at: t2,
            }],
        )
        .await
        .unwrap();

        let after_grace = resolve_and_persist_fdb_links(&db, t2).await.unwrap();
        assert_eq!(
            after_grace.pruned_fdb, 2,
            "após > 1 h de ausência com observador fresco, enlaces obsoletos devem ser podados"
        );
        assert!(after_grace.changed());
        let remaining: Vec<(i64, i64)> = device_links::Entity::find()
            .all(&db)
            .await
            .unwrap()
            .into_iter()
            .map(|l| pair_key(l.source_device_id, l.target_device_id))
            .collect();
        assert_eq!(remaining, vec![pair_key(sw2.id, sw1.id)]);
    }

    #[tokio::test]
    async fn poda_imediata_quando_host_muda_de_ap_mesmo_dentro_da_carencia() {
        // ALTA #1 (caso SUPERADO): host muda de AP-1 para AP-2 apenas 5 min depois
        // (< FDB_ABSENCE_GRACE) -> enlace antigo AP-1 -> Host é podado na hora!
        let db = db_in_memory().await;
        let t0 = Utc::now();

        let ap1 = insert_device(&db, "AP-1", "access_point", None, Some("10.0.0.1")).await;
        let ap2 = insert_device(&db, "AP-2", "access_point", None, Some("10.0.0.2")).await;
        let laptop = insert_device(&db, "Notebook", "workstation", None, Some("10.0.0.50")).await;
        let ap1_wifi = insert_iface(&db, ap1.id, "phy0-ap0", None, None, Some("ieee80211")).await;
        let ap2_wifi = insert_iface(&db, ap2.id, "phy0-ap0", None, None, Some("ieee80211")).await;
        let _laptop_nic = insert_iface(
            &db,
            laptop.id,
            "wlan0",
            None,
            Some("cc:00:00:00:00:50"),
            Some("ieee80211"),
        )
        .await;

        replace_device_observations(
            &db,
            ap1.id,
            &[FdbSourceKind::OpenwrtSsh],
            &[FdbObservation {
                source_device_id: ap1.id,
                mac_address: "cc:00:00:00:00:50".into(),
                port: FdbPortRef {
                    interface_id: Some(ap1_wifi.id),
                    interface_name: Some("phy0-ap0".into()),
                    if_index: None,
                    bridge_port: None,
                },
                vlan_id: None,
                source_kind: FdbSourceKind::OpenwrtSsh,
                observed_at: t0,
            }],
        )
        .await
        .unwrap();
        let first = resolve_and_persist_fdb_links(&db, t0).await.unwrap();
        assert_eq!(first.created, 1);

        // 5 minutos depois (< 1 h): Notebook migrou para AP-2!
        let t1 = t0 + Duration::minutes(5);
        replace_device_observations(&db, ap1.id, &[FdbSourceKind::OpenwrtSsh], &[])
            .await
            .unwrap();
        replace_device_observations(
            &db,
            ap2.id,
            &[FdbSourceKind::OpenwrtSsh],
            &[FdbObservation {
                source_device_id: ap2.id,
                mac_address: "cc:00:00:00:00:50".into(),
                port: FdbPortRef {
                    interface_id: Some(ap2_wifi.id),
                    interface_name: Some("phy0-ap0".into()),
                    if_index: None,
                    bridge_port: None,
                },
                vlan_id: None,
                source_kind: FdbSourceKind::OpenwrtSsh,
                observed_at: t1,
            }],
        )
        .await
        .unwrap();

        let moved = resolve_and_persist_fdb_links(&db, t1).await.unwrap();
        assert_eq!(moved.created, 1);
        assert_eq!(
            moved.pruned_fdb, 1,
            "enlace superado AP-1 -> Notebook deve ser podado imediatamente mesmo dentro de 1 h"
        );
        let rows = device_links::Entity::find().all(&db).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].source_device_id, ap2.id);
        assert_eq!(rows[0].target_device_id, laptop.id);
    }

    #[tokio::test]
    async fn observador_expirado_com_host_reatribuido_pela_fase_b_poda_enlace_antigo_sem_duplicar()
    {
        // MÉDIA #2:
        // 1. S1 tem FDB expirado (> 24 h) e enlace `mac_fdb` existente S1 -> H.
        // 2. S2 fresco observa H -> Fase B atribui S2 -> H e a regra SUPERADO poda
        //    S1 -> H na mesma transação mesmo com S1 fora de `fresh_observers`,
        //    deixando H com exatamente 1 enlace (S2 -> H).
        // 3. Quando S1 volta a ter FDB fresco em porta de borda (1 MAC) enquanto S2
        //    vê H em porta tronco, S1 -> H supera S2 -> H de volta (1 enlace só!).
        let db = db_in_memory().await;
        let now = Utc::now();

        let s1 = insert_device(&db, "Switch-1", "switch", None, Some("10.0.0.1")).await;
        let s2 = insert_device(&db, "Switch-2", "switch", None, Some("10.0.0.2")).await;
        let host = insert_device(&db, "Servidor", "server", None, Some("10.0.0.10")).await;

        let s1_p4 = insert_iface(&db, s1.id, "ether4", Some(4), None, Some("ethernetCsmacd")).await;
        let s2_p1 = insert_iface(&db, s2.id, "ether1", Some(1), None, Some("ethernetCsmacd")).await;
        let _host_nic = insert_iface(
            &db,
            host.id,
            "eth0",
            Some(1),
            Some("aa:00:00:00:00:10"),
            Some("ethernetCsmacd"),
        )
        .await;

        // S1 tinha FDB há 30 h (expirado > 24 h) e enlace mac_fdb S1 -> H já gravado.
        replace_device_observations(
            &db,
            s1.id,
            &[FdbSourceKind::SnmpBridge],
            &[FdbObservation {
                source_device_id: s1.id,
                mac_address: "aa:00:00:00:00:10".into(),
                port: FdbPortRef {
                    interface_id: Some(s1_p4.id),
                    interface_name: Some("ether4".into()),
                    if_index: Some(4),
                    bridge_port: Some(4),
                },
                vlan_id: None,
                source_kind: FdbSourceKind::SnmpBridge,
                observed_at: now - Duration::hours(30),
            }],
        )
        .await
        .unwrap();
        persist_resolved_links_detailed(
            &db,
            vec![NetworkLink {
                source_device_id: s1.id,
                target_device_id: host.id,
                source_interface_id: Some(s1_p4.id),
                target_interface_id: None,
                link_type: "ethernet".into(),
                discovery_method: FDB_METHOD.into(),
                confidence: 80,
                confirmed: false,
            }],
        )
        .await
        .unwrap();

        // S2 (fresco) observa Host + outros clientes na porta tronco ether1.
        replace_device_observations(
            &db,
            s2.id,
            &[FdbSourceKind::SnmpBridge],
            &[
                FdbObservation {
                    source_device_id: s2.id,
                    mac_address: "aa:00:00:00:00:10".into(),
                    port: FdbPortRef {
                        interface_id: Some(s2_p1.id),
                        interface_name: Some("ether1".into()),
                        if_index: Some(1),
                        bridge_port: Some(1),
                    },
                    vlan_id: None,
                    source_kind: FdbSourceKind::SnmpBridge,
                    observed_at: now,
                },
                FdbObservation {
                    source_device_id: s2.id,
                    mac_address: "de:ad:be:ef:00:01".into(),
                    port: FdbPortRef {
                        interface_id: Some(s2_p1.id),
                        interface_name: Some("ether1".into()),
                        if_index: Some(1),
                        bridge_port: Some(1),
                    },
                    vlan_id: None,
                    source_kind: FdbSourceKind::SnmpBridge,
                    observed_at: now,
                },
            ],
        )
        .await
        .unwrap();

        let reassigned = resolve_and_persist_fdb_links(&db, now).await.unwrap();
        assert_eq!(reassigned.created, 1);
        assert_eq!(
            reassigned.pruned_fdb, 1,
            "enlace antigo S1 -> Host deve ser podado mesmo com S1 fora de fresh_observers"
        );
        let links_after_s2 = device_links::Entity::find().all(&db).await.unwrap();
        assert_eq!(links_after_s2.len(), 1, "Host não pode ficar com 2 enlaces");
        assert_eq!(links_after_s2[0].source_device_id, s2.id);
        assert_eq!(links_after_s2[0].target_device_id, host.id);

        // S1 volta com FDB fresco vendo apenas Host em ether4 (porta de borda: 1 MAC).
        let later = now + Duration::minutes(5);
        replace_device_observations(
            &db,
            s1.id,
            &[FdbSourceKind::SnmpBridge],
            &[FdbObservation {
                source_device_id: s1.id,
                mac_address: "aa:00:00:00:00:10".into(),
                port: FdbPortRef {
                    interface_id: Some(s1_p4.id),
                    interface_name: Some("ether4".into()),
                    if_index: Some(4),
                    bridge_port: Some(4),
                },
                vlan_id: None,
                source_kind: FdbSourceKind::SnmpBridge,
                observed_at: later,
            }],
        )
        .await
        .unwrap();

        let restored = resolve_and_persist_fdb_links(&db, later).await.unwrap();
        assert_eq!(restored.created, 1);
        assert_eq!(restored.pruned_fdb, 1);
        let links_after_s1 = device_links::Entity::find().all(&db).await.unwrap();
        assert_eq!(links_after_s1.len(), 1);
        assert_eq!(links_after_s1[0].source_device_id, s1.id);
        assert_eq!(links_after_s1[0].target_device_id, host.id);
    }
}
