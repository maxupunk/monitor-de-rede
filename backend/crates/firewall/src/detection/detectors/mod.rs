//! Os 8 detectores puros de ameaças e anomalias de firewall.
//!
//! Cada módulo recebe dados já carregados e o instante `now: DateTime<Utc>`
//! como parâmetro (ADR 028) — zero I/O, zero `sleep`, zero `static`.

pub mod beaconing;
pub mod brute_force;
pub mod config_drift;
pub mod exposed_service;
pub mod flood_ddos;
pub mod hourly_baseline;
pub mod port_scan;
pub mod unusual_dest;
