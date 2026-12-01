//! Deduplicação e persistência dos enlaces físicos/lógicos.

use std::{
    collections::{BTreeMap, HashMap},
    sync::OnceLock,
};

use chrono::{DateTime, Utc};
use sea_orm::{ActiveModelTrait, ConnectionTrait, DatabaseBackend, EntityTrait, Set, Statement};
use tokio::sync::{Mutex, MutexGuard};

use crate::topology::edge_state::OBSERVED_METHODS;
use netmonitor_core::{
    models::device_links,
    shared::{errors::AppResult, transaction::begin_write},
};

/// Chave de trava consultiva transacional (`pg_advisory_xact_lock`) usada para
/// serializar a resolução e persistência global de enlaces em PostgreSQL
/// (`READ COMMITTED`), evitando pares duplicados em `device_links` (ADR 025/027).
pub const TOPOLOGY_LINKS_ADVISORY_LOCK_KEY: i64 = 91_420_731_856;

/// Serializa escritas concorrentes de resolução de enlaces dentro do mesmo processo
/// (funciona igualmente em SQLite e PostgreSQL).
pub async fn lock_topology_resolution() -> MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(())).lock().await
}

/// Adquire `pg_advisory_xact_lock` dentro de uma transação aberta no PostgreSQL
/// (no-op em SQLite, onde `begin_write` já usa `BEGIN IMMEDIATE`).
///
/// # Errors
///
/// Propaga erro do banco ao executar o lock no PostgreSQL.
pub async fn acquire_pg_topology_lock<C: ConnectionTrait>(txn: &C) -> AppResult<()> {
    if txn.get_database_backend() == DatabaseBackend::Postgres {
        txn.execute_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            format!("SELECT pg_advisory_xact_lock({TOPOLOGY_LINKS_ADVISORY_LOCK_KEY})"),
        ))
        .await?;
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct NetworkLink {
    pub source_device_id: i64,
    pub target_device_id: i64,
    pub source_interface_id: Option<i64>,
    pub target_interface_id: Option<i64>,
    pub link_type: String,
    pub discovery_method: String,
    pub confidence: i32,
    pub confirmed: bool,
}

#[derive(Debug)]
pub struct PersistedLinks {
    pub links: Vec<device_links::Model>,
    pub created: usize,
    pub updated: usize,
}

#[must_use]
pub fn resolve_links(raw: Vec<NetworkLink>) -> Vec<NetworkLink> {
    let mut deduplicated = BTreeMap::<(i64, i64), NetworkLink>::new();
    for link in raw
        .into_iter()
        .filter(|link| link.source_device_id != link.target_device_id)
    {
        let key = (
            link.source_device_id.min(link.target_device_id),
            link.source_device_id.max(link.target_device_id),
        );
        if deduplicated
            .get(&key)
            .is_none_or(|current| current.confidence < link.confidence)
        {
            deduplicated.insert(key, link);
        }
    }
    deduplicated.into_values().collect()
}

/// Alinha `(source_interface_id, target_interface_id)` de `link` à orientação
/// da linha `row` gravada no banco.
fn aligned_interfaces(row: &device_links::Model, link: &NetworkLink) -> (Option<i64>, Option<i64>) {
    if row.source_device_id == link.source_device_id {
        (link.source_interface_id, link.target_interface_id)
    } else {
        (link.target_interface_id, link.source_interface_id)
    }
}

/// Interfaces efetivas ao sobrescrever `row` com `link` (já alinhadas à
/// orientação gravada em `row`).
///
/// Quando o enlace que chegou vem do **mesmo método automático** (ex.:
/// `mac_fdb` → `mac_fdb`, `lldp` → `lldp`, não confirmado/manual), preserva a
/// porta já conhecida na ponta em que o novo enlace veio `None`, evitando
/// apagar portas conhecidas e flaping entre ciclos.
fn effective_overwrite_interfaces(
    row: &device_links::Model,
    link: &NetworkLink,
) -> (Option<i64>, Option<i64>) {
    let (incoming_source, incoming_target) = aligned_interfaces(row, link);
    let preserve_known_ports = row.discovery_method == link.discovery_method
        && !link.confirmed
        && link.discovery_method != "user_defined";
    if preserve_known_ports {
        (
            incoming_source.or(row.source_interface_id),
            incoming_target.or(row.target_interface_id),
        )
    } else {
        (incoming_source, incoming_target)
    }
}

/// O enlace mudou de forma que interessa ao grafo?
///
/// `last_seen_at` fica **de fora** de propósito (matriz de paridade #49): ele é
/// prova de vida e avança em todo ciclo de descoberta. Contá-lo como alteração
/// faria a topologia reportar "N enlaces atualizados" a cada varredura, com o
/// desenho idêntico — e o operador perderia a única pista de que algo de fato
/// mudou no cabeamento.
#[must_use]
pub fn is_material_change(row: &device_links::Model, link: &NetworkLink) -> bool {
    let (source_interface_id, target_interface_id) = effective_overwrite_interfaces(row, link);
    row.source_interface_id != source_interface_id
        || row.target_interface_id != target_interface_id
        || row.link_type != link.link_type
        || row.discovery_method != link.discovery_method
        || row.confidence != link.confidence
        || row.confirmed != link.confirmed
}

/// O que fazer com um enlace que chegou, dada a linha já gravada para o par.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpsertPlan {
    /// Par inédito: grava o enlace.
    Insert,
    /// O enlace que chegou vale pelo menos o gravado: substitui usando as
    /// interfaces efetivas já alinhadas à orientação da linha.
    Overwrite {
        source_interface_id: Option<i64>,
        target_interface_id: Option<i64>,
        changed: bool,
    },
    /// O gravado vale mais (manual, confirmado ou mais confiável): **não** é
    /// rebaixado. Só completa interfaces que ele não tinha e, quando o enlace
    /// que chegou é observação do cabeamento, renova a prova de vida.
    Keep {
        source_interface_id: Option<i64>,
        target_interface_id: Option<i64>,
        touch_last_seen: bool,
    },
}

/// Decide como um enlace que chegou afeta a linha existente do mesmo par.
///
/// A regra é "nunca rebaixar": uma varredura LLDP (95, não confirmada) que
/// encontra o enlace que o operador desenhou à mão (100, confirmado) não troca
/// o tipo, o método nem a confiança — só confirma que o cabo continua lá.
#[must_use]
pub fn plan_upsert(row: Option<&device_links::Model>, link: &NetworkLink) -> UpsertPlan {
    let Some(row) = row else {
        return UpsertPlan::Insert;
    };
    let downgrade = link.confidence < row.confidence || (row.confirmed && !link.confirmed);
    if !downgrade {
        let (source_interface_id, target_interface_id) = effective_overwrite_interfaces(row, link);
        let changed = row.source_interface_id != source_interface_id
            || row.target_interface_id != target_interface_id
            || row.link_type != link.link_type
            || row.discovery_method != link.discovery_method
            || row.confidence != link.confidence
            || row.confirmed != link.confirmed;
        return UpsertPlan::Overwrite {
            source_interface_id,
            target_interface_id,
            changed,
        };
    }
    // As interfaces vêm na orientação do enlace que chegou; se o par está
    // gravado ao contrário, as pontas trocam de lugar.
    let (incoming_source, incoming_target) = aligned_interfaces(row, link);
    UpsertPlan::Keep {
        source_interface_id: row.source_interface_id.or(incoming_source),
        target_interface_id: row.target_interface_id.or(incoming_target),
        touch_last_seen: OBSERVED_METHODS.contains(&link.discovery_method.as_str()),
    }
}

/// Grava os enlaces resolvidos, um por par de dispositivos, sem rebaixar os
/// que valem mais (ver [`plan_upsert`]). Tudo numa transação de escrita
/// serializada contra inserções concorrentes duplicadas.
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn persist_resolved_links_detailed(
    db: &sea_orm::DatabaseConnection,
    links: Vec<NetworkLink>,
) -> AppResult<PersistedLinks> {
    if links.is_empty() {
        return Ok(PersistedLinks {
            links: Vec::new(),
            created: 0,
            updated: 0,
        });
    }
    let _guard = lock_topology_resolution().await;
    let txn = begin_write(db).await?;
    acquire_pg_topology_lock(&txn).await?;
    let persisted = persist_links_in(&txn, links).await?;
    txn.commit().await?;
    Ok(persisted)
}

/// Mesma gravação de [`persist_resolved_links_detailed`], dentro de uma
/// conexão/transação que o chamador já abriu.
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn persist_links_in<C: ConnectionTrait>(
    txn: &C,
    links: Vec<NetworkLink>,
) -> AppResult<PersistedLinks> {
    persist_links_in_at(txn, links, Utc::now()).await
}

/// Versão de [`persist_links_in`] com relógio explícito (`now`) para gravar
/// `last_seen_at` de forma determinística na resolução FDB e em testes.
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn persist_links_in_at<C: ConnectionTrait>(
    txn: &C,
    links: Vec<NetworkLink>,
    now: DateTime<Utc>,
) -> AppResult<PersistedLinks> {
    let links = resolve_links(links);
    if links.is_empty() {
        return Ok(PersistedLinks {
            links: Vec::new(),
            created: 0,
            updated: 0,
        });
    }
    let existing = device_links::Entity::find().all(txn).await?;
    let mut existing_by_pair: HashMap<(i64, i64), &device_links::Model> =
        HashMap::with_capacity(existing.len());
    for row in &existing {
        let key = (
            row.source_device_id.min(row.target_device_id),
            row.source_device_id.max(row.target_device_id),
        );
        existing_by_pair.entry(key).or_insert(row);
    }
    let mut saved = Vec::new();
    let mut created = 0;
    let mut updated = 0;
    for link in links {
        let key = (
            link.source_device_id.min(link.target_device_id),
            link.source_device_id.max(link.target_device_id),
        );
        let row = existing_by_pair.get(&key).copied();
        let saved_row = match (plan_upsert(row, &link), row) {
            (
                UpsertPlan::Overwrite {
                    source_interface_id,
                    target_interface_id,
                    changed,
                },
                Some(row),
            ) => {
                if changed {
                    updated += 1;
                }
                device_links::ActiveModel {
                    id: Set(row.id),
                    source_interface_id: Set(source_interface_id),
                    target_interface_id: Set(target_interface_id),
                    link_type: Set(link.link_type),
                    discovery_method: Set(link.discovery_method),
                    confidence: Set(link.confidence),
                    confirmed: Set(link.confirmed),
                    last_seen_at: Set(Some(now.into())),
                    ..Default::default()
                }
                .update(txn)
                .await?
            }
            (
                UpsertPlan::Keep {
                    source_interface_id,
                    target_interface_id,
                    touch_last_seen,
                },
                Some(row),
            ) => {
                let filled = source_interface_id != row.source_interface_id
                    || target_interface_id != row.target_interface_id;
                if !filled && !touch_last_seen {
                    saved.push(row.clone());
                    continue;
                }
                if filled {
                    updated += 1;
                }
                let mut active: device_links::ActiveModel = row.clone().into();
                active.source_interface_id = Set(source_interface_id);
                active.target_interface_id = Set(target_interface_id);
                if touch_last_seen {
                    active.last_seen_at = Set(Some(now.into()));
                }
                active.update(txn).await?
            }
            _ => {
                created += 1;
                device_links::ActiveModel {
                    source_device_id: Set(link.source_device_id),
                    target_device_id: Set(link.target_device_id),
                    source_interface_id: Set(link.source_interface_id),
                    target_interface_id: Set(link.target_interface_id),
                    link_type: Set(link.link_type),
                    discovery_method: Set(link.discovery_method),
                    confidence: Set(link.confidence),
                    confirmed: Set(link.confirmed),
                    last_seen_at: Set(Some(now.into())),
                    ..Default::default()
                }
                .insert(txn)
                .await?
            }
        };
        saved.push(saved_row);
    }
    Ok(PersistedLinks {
        links: saved,
        created,
        updated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn deduplica_par_bidirecional_pela_maior_confianca() {
        let links = resolve_links(vec![
            NetworkLink {
                source_device_id: 1,
                target_device_id: 2,
                source_interface_id: None,
                target_interface_id: None,
                link_type: "snmp".into(),
                discovery_method: "x".into(),
                confidence: 80,
                confirmed: false,
            },
            NetworkLink {
                source_device_id: 2,
                target_device_id: 1,
                source_interface_id: None,
                target_interface_id: None,
                link_type: "manual".into(),
                discovery_method: "x".into(),
                confidence: 100,
                confirmed: true,
            },
        ]);
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].link_type, "manual");
    }

    fn link() -> NetworkLink {
        NetworkLink {
            source_device_id: 1,
            target_device_id: 2,
            source_interface_id: Some(10),
            target_interface_id: Some(20),
            link_type: "snmp".into(),
            discovery_method: "lldp".into(),
            confidence: 90,
            confirmed: true,
        }
    }

    fn linha_de(link: &NetworkLink, visto_ha_minutos: i64) -> device_links::Model {
        device_links::Model {
            id: 1,
            source_device_id: link.source_device_id,
            target_device_id: link.target_device_id,
            source_interface_id: link.source_interface_id,
            target_interface_id: link.target_interface_id,
            link_type: link.link_type.clone(),
            discovery_method: link.discovery_method.clone(),
            confidence: link.confidence,
            confirmed: link.confirmed,
            last_seen_at: Some((Utc::now() - chrono::Duration::minutes(visto_ha_minutos)).into()),
            created_at: Utc::now().into(),
            updated_at: Utc::now().into(),
        }
    }

    #[test]
    fn last_seen_at_nao_conta_como_alteracao() {
        // Matriz de paridade #49: a prova de vida avança a cada varredura. Se
        // ela contasse, a topologia reportaria "atualizado" todo ciclo com o
        // desenho idêntico.
        let link = link();
        assert!(!is_material_change(&linha_de(&link, 0), &link));
        assert!(!is_material_change(&linha_de(&link, 60 * 24), &link));
    }

    #[test]
    fn troca_de_porta_ou_de_confianca_conta_como_alteracao() {
        let link = link();
        let linha = linha_de(&link, 0);

        for mutacao in [
            NetworkLink {
                source_interface_id: Some(11),
                ..link.clone()
            },
            NetworkLink {
                target_interface_id: None,
                ..link.clone()
            },
            NetworkLink {
                link_type: "manual".into(),
                ..link.clone()
            },
            NetworkLink {
                discovery_method: "cdp".into(),
                ..link.clone()
            },
            NetworkLink {
                confidence: 50,
                ..link.clone()
            },
            NetworkLink {
                confirmed: false,
                ..link.clone()
            },
        ] {
            assert!(
                is_material_change(&linha, &mutacao),
                "mudança material não detectada: {mutacao:?}"
            );
        }
    }

    fn manual() -> device_links::Model {
        device_links::Model {
            id: 7,
            source_device_id: 1,
            target_device_id: 2,
            source_interface_id: None,
            target_interface_id: None,
            link_type: "manual".into(),
            discovery_method: "user_defined".into(),
            confidence: 100,
            confirmed: true,
            last_seen_at: None,
            created_at: Utc::now().into(),
            updated_at: Utc::now().into(),
        }
    }

    fn lldp(source: i64, target: i64) -> NetworkLink {
        NetworkLink {
            source_device_id: source,
            target_device_id: target,
            source_interface_id: Some(10),
            target_interface_id: Some(20),
            link_type: "lldp".into(),
            discovery_method: "lldp".into(),
            confidence: 95,
            confirmed: false,
        }
    }

    #[test]
    fn par_inedito_e_inserido() {
        assert_eq!(plan_upsert(None, &lldp(1, 2)), UpsertPlan::Insert);
    }

    #[test]
    fn lldp_nao_rebaixa_enlace_manual_so_completa_portas() {
        let plano = plan_upsert(Some(&manual()), &lldp(1, 2));
        assert_eq!(
            plano,
            UpsertPlan::Keep {
                source_interface_id: Some(10),
                target_interface_id: Some(20),
                touch_last_seen: true,
            }
        );
    }

    #[test]
    fn portas_descobertas_no_sentido_inverso_trocam_de_ponta() {
        // Gravado 1 → 2; o LLDP de 2 viu o enlace como 2 → 1.
        let plano = plan_upsert(Some(&manual()), &lldp(2, 1));
        assert_eq!(
            plano,
            UpsertPlan::Keep {
                source_interface_id: Some(20),
                target_interface_id: Some(10),
                touch_last_seen: true,
            }
        );
    }

    #[test]
    fn portas_escolhidas_pelo_operador_sao_preservadas() {
        let linha = device_links::Model {
            source_interface_id: Some(1),
            target_interface_id: Some(2),
            ..manual()
        };
        let plano = plan_upsert(Some(&linha), &lldp(1, 2));
        assert_eq!(
            plano,
            UpsertPlan::Keep {
                source_interface_id: Some(1),
                target_interface_id: Some(2),
                touch_last_seen: true,
            }
        );
    }

    #[test]
    fn inferencia_nao_renova_a_prova_de_vida_do_lldp() {
        // Senão o recálculo por sub-rede esconderia um enlace LLDP obsoleto.
        let linha = device_links::Model {
            link_type: "lldp".into(),
            discovery_method: "lldp".into(),
            confidence: 95,
            confirmed: false,
            ..manual()
        };
        let inferido = NetworkLink {
            link_type: "inferred".into(),
            discovery_method: "subnet_inference".into(),
            confidence: 60,
            source_interface_id: None,
            target_interface_id: None,
            ..lldp(1, 2)
        };
        assert_eq!(
            plan_upsert(Some(&linha), &inferido),
            UpsertPlan::Keep {
                source_interface_id: None,
                target_interface_id: None,
                touch_last_seen: false,
            }
        );
    }

    #[test]
    fn enlace_de_mesma_confianca_ou_maior_substitui() {
        let linha = device_links::Model {
            link_type: "lldp".into(),
            discovery_method: "lldp".into(),
            confidence: 95,
            confirmed: false,
            ..manual()
        };
        assert_eq!(
            plan_upsert(Some(&linha), &lldp(1, 2)),
            UpsertPlan::Overwrite {
                source_interface_id: Some(10),
                target_interface_id: Some(20),
                changed: true,
            }
        );
        let manual_novo = NetworkLink {
            link_type: "manual".into(),
            discovery_method: "user_defined".into(),
            confidence: 100,
            confirmed: true,
            ..lldp(1, 2)
        };
        assert!(matches!(
            plan_upsert(Some(&linha), &manual_novo),
            UpsertPlan::Overwrite { changed: true, .. }
        ));
    }

    #[test]
    fn overwrite_em_direcao_inversa_preserva_orientacao_das_interfaces() {
        let linha = device_links::Model {
            id: 9,
            source_device_id: 1,
            target_device_id: 2,
            source_interface_id: Some(10),
            target_interface_id: Some(20),
            link_type: "lldp".into(),
            discovery_method: "lldp".into(),
            confidence: 95,
            confirmed: false,
            last_seen_at: None,
            created_at: Utc::now().into(),
            updated_at: Utc::now().into(),
        };
        // Mesmo enlace visto a partir do dispositivo 2 (2:20 -> 1:10): não é mudança material.
        let mesmo_inverso = NetworkLink {
            source_device_id: 2,
            target_device_id: 1,
            source_interface_id: Some(20),
            target_interface_id: Some(10),
            link_type: "lldp".into(),
            discovery_method: "lldp".into(),
            confidence: 95,
            confirmed: false,
        };
        assert!(!is_material_change(&linha, &mesmo_inverso));
        assert_eq!(
            plan_upsert(Some(&linha), &mesmo_inverso),
            UpsertPlan::Overwrite {
                source_interface_id: Some(10),
                target_interface_id: Some(20),
                changed: false,
            }
        );
        assert_eq!(
            aligned_interfaces(&linha, &mesmo_inverso),
            (Some(10), Some(20))
        );

        // Troca de porta no dispositivo 1 vista a partir do dispositivo 2 (2:20 -> 1:15).
        let porta_trocada = NetworkLink {
            target_interface_id: Some(15),
            ..mesmo_inverso
        };
        assert!(is_material_change(&linha, &porta_trocada));
        assert_eq!(
            aligned_interfaces(&linha, &porta_trocada),
            (Some(15), Some(20))
        );
    }

    #[test]
    fn mac_fdb_sobe_inferido_mas_nao_rebaixa_lldp_nem_manual_e_completa_portas() {
        let fdb = NetworkLink {
            source_device_id: 1,
            target_device_id: 2,
            source_interface_id: Some(10),
            target_interface_id: Some(20),
            link_type: "ethernet".into(),
            discovery_method: "mac_fdb".into(),
            confidence: 80,
            confirmed: false,
        };
        let inferido = device_links::Model {
            link_type: "inferred".into(),
            discovery_method: "subnet_inference".into(),
            confidence: 60,
            confirmed: false,
            ..manual()
        };
        assert_eq!(
            plan_upsert(Some(&inferido), &fdb),
            UpsertPlan::Overwrite {
                source_interface_id: Some(10),
                target_interface_id: Some(20),
                changed: true,
            }
        );

        let lldp_sem_porta = device_links::Model {
            source_interface_id: Some(10),
            target_interface_id: None,
            link_type: "lldp".into(),
            discovery_method: "lldp".into(),
            confidence: 95,
            confirmed: false,
            ..manual()
        };
        assert_eq!(
            plan_upsert(Some(&lldp_sem_porta), &fdb),
            UpsertPlan::Keep {
                source_interface_id: Some(10),
                target_interface_id: Some(20),
                touch_last_seen: true,
            }
        );

        assert_eq!(
            plan_upsert(Some(&manual()), &fdb),
            UpsertPlan::Keep {
                source_interface_id: Some(10),
                target_interface_id: Some(20),
                touch_last_seen: true,
            }
        );
    }

    #[test]
    fn overwrite_do_mesmo_metodo_preserva_porta_conhecida_quando_nova_vem_none() {
        // Regressão M9: mac_fdb → mac_fdb quando uma ponta vem None preserva a
        // porta gravada (sem apagar nem reportar mudança material/flapping).
        let gravado = device_links::Model {
            id: 12,
            source_device_id: 1,
            target_device_id: 2,
            source_interface_id: Some(10),
            target_interface_id: Some(20),
            link_type: "ethernet".into(),
            discovery_method: "mac_fdb".into(),
            confidence: 80,
            confirmed: false,
            last_seen_at: None,
            created_at: Utc::now().into(),
            updated_at: Utc::now().into(),
        };
        let parcial_mesmo_sentido = NetworkLink {
            source_device_id: 1,
            target_device_id: 2,
            source_interface_id: Some(10),
            target_interface_id: None,
            link_type: "ethernet".into(),
            discovery_method: "mac_fdb".into(),
            confidence: 80,
            confirmed: false,
        };
        assert!(!is_material_change(&gravado, &parcial_mesmo_sentido));
        assert_eq!(
            plan_upsert(Some(&gravado), &parcial_mesmo_sentido),
            UpsertPlan::Overwrite {
                source_interface_id: Some(10),
                target_interface_id: Some(20),
                changed: false,
            }
        );

        // Mesmo no sentido invertido (2 -> 1 com apenas a porta de 2): preserva porta 10 de 1.
        let parcial_inverso = NetworkLink {
            source_device_id: 2,
            target_device_id: 1,
            source_interface_id: Some(20),
            target_interface_id: None,
            link_type: "ethernet".into(),
            discovery_method: "mac_fdb".into(),
            confidence: 80,
            confirmed: false,
        };
        assert!(!is_material_change(&gravado, &parcial_inverso));
        assert_eq!(
            plan_upsert(Some(&gravado), &parcial_inverso),
            UpsertPlan::Overwrite {
                source_interface_id: Some(10),
                target_interface_id: Some(20),
                changed: false,
            }
        );

        // Se a porta realmente mudou para 11 (e target veio None): atualiza 10 -> 11 e preserva 20.
        let mudou_origem = NetworkLink {
            source_interface_id: Some(11),
            ..parcial_mesmo_sentido
        };
        assert!(is_material_change(&gravado, &mudou_origem));
        assert_eq!(
            plan_upsert(Some(&gravado), &mudou_origem),
            UpsertPlan::Overwrite {
                source_interface_id: Some(11),
                target_interface_id: Some(20),
                changed: true,
            }
        );
    }
}
