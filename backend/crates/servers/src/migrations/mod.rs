//! Tabelas da Servidores (ADR 017, Fase 13). Só têm FK para tabelas do
//! núcleo; o ponto de montagem as junta depois das do núcleo.

pub use netmonitor_core::migrations::{MigrationTrait, MigratorTrait};

mod m20261007_000001_database_connections;
mod m20261108_000001_deploys;
mod m20261126_000001_database_connection_container;
mod m20261130_000001_docker_transfers;
mod m20261206_000001_ci_runners;
mod m20261207_000001_image_updates;
mod m20261218_000001_ci_runner_hosts;
mod m20261221_000001_database_address_check;
mod m20261222_000001_ci_runner_memory_unit;
mod m20261222_000003_image_update_labels;
mod m20261224_000008_registry_namespace_aliases;
mod m20261226_000001_ci_runner_modes_and_demand;

/// As migrations da área, na ordem de criação.
#[must_use]
pub fn migrations() -> Vec<Box<dyn MigrationTrait>> {
    vec![
        Box::new(m20261007_000001_database_connections::Migration),
        Box::new(m20261108_000001_deploys::Migration),
        Box::new(m20261126_000001_database_connection_container::Migration),
        Box::new(m20261130_000001_docker_transfers::Migration),
        Box::new(m20261206_000001_ci_runners::Migration),
        Box::new(m20261207_000001_image_updates::Migration),
        Box::new(m20261218_000001_ci_runner_hosts::Migration),
        Box::new(m20261221_000001_database_address_check::Migration),
        Box::new(m20261222_000001_ci_runner_memory_unit::Migration),
        Box::new(m20261222_000003_image_update_labels::Migration),
        Box::new(m20261224_000008_registry_namespace_aliases::Migration),
        Box::new(m20261226_000001_ci_runner_modes_and_demand::Migration),
    ]
}

#[cfg(test)]
netmonitor_core::area_test_migrator!(TestMigrator, migrations);
