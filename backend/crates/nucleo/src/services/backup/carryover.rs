//! O que a restauração da **configuração** não pode levar embora.
//!
//! Ela apaga sites, sondas e equipamentos para regravá-los do arquivo, e o
//! banco segue as FKs: pools de runners, políticas de atualização de imagem,
//! janelas de manutenção e senhas de equipamento sumiam em cascata, e os
//! alvos de deploy e as conexões de banco perdiam o agente — nada disso está
//! no arquivo para voltar.
//!
//! Aqui a restauração fotografa essas linhas antes de apagar e as devolve
//! depois de gravar o arquivo. Só volta o vínculo com um registro que é **o
//! mesmo** de antes: igual no `id` **e** no `created_at`. O mesmo id com outra
//! data de criação é o equipamento de outra instalação — devolver o vínculo
//! mandaria um deploy para o servidor errado.

use std::collections::{BTreeMap, HashMap, HashSet};

use sea_orm::{
    prelude::DateTimeWithTimeZone, sea_query::Query, ConnectionTrait, DatabaseTransaction,
    EntityTrait, ExprTrait, QuerySelect,
};
use serde_json::Value;

use super::catalog::{self, Rows, Store};
use crate::{
    models::{
        _entities::{
            alert_rules, device_interfaces, device_links, devices, monitors, networks, probes,
            sites,
        },
        tables::label,
    },
    services::shared::errors::AppResult,
};

/// Uma FK de uma tabela que a restauração segura.
pub struct Reference {
    pub column: &'static str,
    pub parent: &'static str,
    /// `ON DELETE CASCADE`: sem o pai, a linha não existe. Falso é o `SET
    /// NULL`: a linha fica, sem o vínculo.
    pub required: bool,
}

/// Uma tabela cujas linhas somem em cascata com o que a restauração apaga.
pub struct CarriedTable {
    pub name: &'static str,
    pub references: &'static [Reference],
}

const fn belongs_to(column: &'static str, parent: &'static str) -> Reference {
    Reference {
        column,
        parent,
        required: true,
    }
}

const fn points_to(column: &'static str, parent: &'static str) -> Reference {
    Reference {
        column,
        parent,
        required: false,
    }
}

/// As linhas que voltam depois da restauração, pai antes de filho.
pub const CARRIED: &[CarriedTable] = &[
    CarriedTable {
        name: "maintenance_windows",
        references: &[
            belongs_to("site_id", "sites"),
            belongs_to("device_id", "devices"),
        ],
    },
    CarriedTable {
        name: "plugins",
        references: &[belongs_to("device_id", "devices")],
    },
    CarriedTable {
        name: "device_credentials",
        references: &[
            belongs_to("device_id", "devices"),
            points_to("via_probe_id", "probes"),
        ],
    },
    CarriedTable {
        name: "device_plugin_installs",
        references: &[
            belongs_to("device_id", "devices"),
            belongs_to("plugin_id", "plugins"),
        ],
    },
    CarriedTable {
        name: "plugin_settings",
        references: &[
            belongs_to("plugin_id", "plugins"),
            belongs_to("device_id", "devices"),
        ],
    },
    CarriedTable {
        name: "ci_runner_pools",
        references: &[belongs_to("probe_id", "probes")],
    },
    CarriedTable {
        name: "ci_runner_hosts",
        references: &[belongs_to("probe_id", "probes")],
    },
    CarriedTable {
        name: "ci_runners",
        references: &[belongs_to("pool_id", "ci_runner_pools")],
    },
    CarriedTable {
        name: "ci_runner_demand",
        references: &[belongs_to("pool_id", "ci_runner_pools")],
    },
    CarriedTable {
        name: "image_update_policies",
        references: &[belongs_to("probe_id", "probes")],
    },
    CarriedTable {
        name: "image_update_checks",
        references: &[belongs_to("probe_id", "probes")],
    },
    CarriedTable {
        name: "image_update_runs",
        references: &[belongs_to("probe_id", "probes")],
    },
    CarriedTable {
        name: "firewall_targets",
        references: &[
            belongs_to("probe_id", "probes"),
            belongs_to("device_id", "devices"),
            points_to("site_id", "sites"),
        ],
    },
    CarriedTable {
        name: "firewall_revisions",
        references: &[belongs_to("target_id", "firewall_targets")],
    },
    CarriedTable {
        name: "firewall_quick_blocks",
        references: &[
            belongs_to("target_id", "firewall_targets"),
            points_to("source_alert_id", "alert_events"),
        ],
    },
    CarriedTable {
        name: "firewall_known_services",
        references: &[belongs_to("target_id", "firewall_targets")],
    },
    CarriedTable {
        name: "firewall_threat_suppressions",
        references: &[belongs_to("target_id", "firewall_targets")],
    },
];

/// As linhas que ficam, mas perdem o vínculo (`SET NULL`), e o religam.
pub const RELINKED: &[(&str, Reference)] = &[
    ("database_connections", points_to("via_probe_id", "probes")),
    ("deploy_applications", points_to("build_probe_id", "probes")),
    ("deploy_targets", points_to("probe_id", "probes")),
    ("deploy_builds", points_to("probe_id", "probes")),
    (
        "wifi_watched_clients",
        points_to("last_device_id", "devices"),
    ),
    (
        "wifi_roaming_events",
        points_to("from_device_id", "devices"),
    ),
    ("wifi_roaming_events", points_to("to_device_id", "devices")),
];

/// Tabelas que citam ids da configuração dentro de um JSON, sem FK: ficam, e
/// são desativadas se um id passou a ser de outro registro.
pub const CITING: [&str; 2] = ["scheduled_tasks", "link_test_schedules"];

/// Ids por comando na hora de religar.
const IDS_PER_UPDATE: usize = 500;

type Identities = HashMap<i64, DateTimeWithTimeZone>;

/// As tabelas cujos ids alguma linha de fora do arquivo cita.
const IDENTIFIED: [&str; 8] = [
    "sites",
    "probes",
    "networks",
    "devices",
    "device_interfaces",
    "device_links",
    "monitors",
    "alert_rules",
];

async fn identities(txn: &DatabaseTransaction, table: &str) -> AppResult<Identities> {
    macro_rules! read {
        ($entity:ident) => {
            $entity::Entity::find()
                .select_only()
                .column($entity::Column::Id)
                .column($entity::Column::CreatedAt)
                .into_tuple::<(i64, DateTimeWithTimeZone)>()
                .all(txn)
                .await?
        };
    }
    let rows = match table {
        "sites" => read!(sites),
        "probes" => read!(probes),
        "networks" => read!(networks),
        "devices" => read!(devices),
        "device_interfaces" => read!(device_interfaces),
        "device_links" => read!(device_links),
        "monitors" => read!(monitors),
        "alert_rules" => read!(alert_rules),
        _ => Vec::new(),
    };
    Ok(rows.into_iter().collect())
}

/// Os ids de uma tabela que existem agora.
async fn present_ids(txn: &DatabaseTransaction, table: &'static str) -> AppResult<HashSet<i64>> {
    let query = Query::select()
        .column(sea_orm::sea_query::Alias::new("id"))
        .from(sea_orm::sea_query::Alias::new(table))
        .to_owned();
    txn.query_all(&query)
        .await?
        .iter()
        .map(|row| Ok(row.try_get::<i64>("", "id")?))
        .collect()
}

/// Os vínculos de uma coluna `SET NULL`: valor → linhas que o tinham.
struct Links {
    table: &'static str,
    reference: &'static Reference,
    rows_by_value: BTreeMap<i64, Vec<i64>>,
}

/// O que foi fotografado antes de apagar.
pub struct Carryover {
    before: HashMap<&'static str, Identities>,
    rows: Vec<(&'static CarriedTable, Rows)>,
    links: Vec<Links>,
    citing: Vec<&'static str>,
}

impl Carryover {
    /// Fotografa, dentro da transação e **antes** de apagar.
    ///
    /// # Errors
    ///
    /// Erro do banco.
    pub async fn collect(txn: &DatabaseTransaction, existing: &HashSet<String>) -> AppResult<Self> {
        let mut before = HashMap::new();
        for table in IDENTIFIED {
            before.insert(table, identities(txn, table).await?);
        }
        let mut rows = Vec::new();
        for table in CARRIED {
            if !existing.contains(table.name) {
                continue;
            }
            if let Some(io) = catalog::find(Store::Main, table.name) {
                rows.push((table, io.fetch(txn).await?));
            }
        }
        let mut links = Vec::new();
        for (table, reference) in RELINKED {
            if existing.contains(*table) {
                links.push(read_links(txn, table, reference).await?);
            }
        }
        Ok(Self {
            before,
            rows,
            links,
            citing: CITING
                .into_iter()
                .filter(|table| existing.contains(*table))
                .collect(),
        })
    }

    /// Devolve o que ainda tem dono, depois de o arquivo ter sido gravado, e
    /// conta o que não pôde voltar.
    ///
    /// # Errors
    ///
    /// Erro do banco.
    pub async fn give_back(self, txn: &DatabaseTransaction) -> AppResult<Vec<String>> {
        let mut same = HashMap::new();
        let mut reused_ids = false;
        for (table, before) in self.before {
            let after = identities(txn, table).await?;
            reused_ids |= before
                .iter()
                .any(|(id, created)| after.get(id).is_some_and(|now| now != created));
            let kept: HashSet<i64> = before
                .into_iter()
                .filter(|(id, created)| after.get(id) == Some(created))
                .map(|(id, _)| id)
                .collect();
            same.insert(table, kept);
        }

        let mut lost: Vec<(&'static str, usize)> = Vec::new();
        for (table, rows) in self.rows {
            let already = present_ids(txn, table.name).await?;
            let gone: Rows = rows
                .into_iter()
                .filter(|row| id_of(row, "id").is_none_or(|id| !already.contains(&id)))
                .collect();
            let total = gone.len();
            let back: Rows = gone
                .into_iter()
                .filter_map(|row| still_owned(row, table.references, &same))
                .collect();
            if back.len() < total {
                lost.push((table.name, total - back.len()));
            }
            if !back.is_empty() {
                if let Some(io) = catalog::find(Store::Main, table.name) {
                    io.insert(txn, back).await?;
                }
            }
            // Os filhos desta tabela perguntam por ela.
            same.insert(table.name, present_ids(txn, table.name).await?);
        }

        let mut unlinked: BTreeMap<&'static str, usize> = BTreeMap::new();
        for links in &self.links {
            let missing = links.relink(txn, &same).await?;
            if missing > 0 {
                *unlinked.entry(links.table).or_default() += missing;
            }
        }

        let mut warnings: Vec<String> = Vec::new();
        if !lost.is_empty() {
            warnings.push(format!(
                "Pertenciam a um agente, site ou equipamento que não está no backup e foram \
                 removidos: {}.",
                counted(lost)
            ));
        }
        if !unlinked.is_empty() {
            warnings.push(format!(
                "Ficaram sem o agente ou o equipamento que usavam, porque ele não está no \
                 backup — confira-os: {}.",
                counted(unlinked)
            ));
        }
        if reused_ids {
            let disabled = disable_citing(txn, &self.citing).await?;
            if !disabled.is_empty() {
                warnings.push(format!(
                    "No backup, há ids de equipamentos ou monitores que são de outros registros: \
                     confira e religue o que foi desativado — {}.",
                    counted(disabled)
                ));
            }
        }
        Ok(warnings)
    }
}

impl Links {
    /// Regrava o vínculo com quem é o mesmo de antes; devolve quantas linhas
    /// ficaram sem.
    async fn relink(
        &self,
        txn: &DatabaseTransaction,
        same: &HashMap<&'static str, HashSet<i64>>,
    ) -> AppResult<usize> {
        use sea_orm::sea_query::{Alias, Expr};
        let mut missing = 0;
        for (value, rows) in &self.rows_by_value {
            if !is_same(same, self.reference.parent, *value) {
                missing += rows.len();
                continue;
            }
            for ids in rows.chunks(IDS_PER_UPDATE) {
                let update = Query::update()
                    .table(Alias::new(self.table))
                    .value(Alias::new(self.reference.column), *value)
                    .and_where(Expr::col(Alias::new("id")).is_in(ids.iter().copied()))
                    .to_owned();
                txn.execute(&update).await?;
            }
        }
        Ok(missing)
    }
}

async fn read_links(
    txn: &DatabaseTransaction,
    table: &'static str,
    reference: &'static Reference,
) -> AppResult<Links> {
    use sea_orm::sea_query::{Alias, Expr};
    let query = Query::select()
        .column(Alias::new("id"))
        .column(Alias::new(reference.column))
        .from(Alias::new(table))
        .and_where(Expr::col(Alias::new(reference.column)).is_not_null())
        .to_owned();
    let mut rows_by_value: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
    for row in txn.query_all(&query).await? {
        rows_by_value
            .entry(row.try_get("", reference.column)?)
            .or_default()
            .push(row.try_get("", "id")?);
    }
    Ok(Links {
        table,
        reference,
        rows_by_value,
    })
}

/// Desliga o que cita ids que mudaram de dono; devolve quantas de cada.
async fn disable_citing(
    txn: &DatabaseTransaction,
    citing: &[&'static str],
) -> AppResult<Vec<(&'static str, usize)>> {
    use sea_orm::sea_query::{Alias, Expr};
    let mut disabled = Vec::new();
    for table in citing {
        let update = Query::update()
            .table(Alias::new(*table))
            .value(Alias::new("enabled"), false)
            .and_where(Expr::col(Alias::new("enabled")).eq(true))
            .to_owned();
        let affected = txn.execute(&update).await?.rows_affected();
        if affected > 0 {
            disabled.push((*table, usize::try_from(affected).unwrap_or(usize::MAX)));
        }
    }
    Ok(disabled)
}

fn id_of(row: &Value, column: &str) -> Option<i64> {
    row.get(column).and_then(Value::as_i64)
}

fn is_same(same: &HashMap<&'static str, HashSet<i64>>, parent: &str, id: i64) -> bool {
    same.get(parent).is_some_and(|ids| ids.contains(&id))
}

/// A linha pronta para voltar, ou `None` quando o dono dela não voltou.
fn still_owned(
    mut row: Value,
    references: &[Reference],
    same: &HashMap<&'static str, HashSet<i64>>,
) -> Option<Value> {
    for reference in references {
        let Some(id) = id_of(&row, reference.column) else {
            continue;
        };
        if is_same(same, reference.parent, id) {
            continue;
        }
        if reference.required {
            return None;
        }
        row[reference.column] = Value::Null;
    }
    Some(row)
}

fn counted(items: impl IntoIterator<Item = (&'static str, usize)>) -> String {
    items
        .into_iter()
        .map(|(table, rows)| format!("{} ({rows})", label(table)))
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn linha_volta_so_com_o_dono_e_perde_o_vinculo_opcional() {
        let same = HashMap::from([
            ("devices", HashSet::from([1_i64])),
            ("probes", HashSet::from([7_i64])),
        ]);
        let refs = [
            belongs_to("device_id", "devices"),
            points_to("via_probe_id", "probes"),
        ];
        let inteira = json!({"id": 1, "device_id": 1, "via_probe_id": 7});
        assert_eq!(still_owned(inteira.clone(), &refs, &same), Some(inteira));
        assert_eq!(
            still_owned(
                json!({"id": 1, "device_id": 1, "via_probe_id": 8}),
                &refs,
                &same
            ),
            Some(json!({"id": 1, "device_id": 1, "via_probe_id": null}))
        );
        assert_eq!(
            still_owned(json!({"id": 1, "device_id": 2}), &refs, &same),
            None
        );
    }
}
