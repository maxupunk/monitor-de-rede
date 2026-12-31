//! Reexportação das 10 entidades SeaORM do módulo Firewall (ADR 036).
//!
//! As entidades moram em `netmonitor_core::models::_entities::firewall_*`
//! (mesmo padrão de todas as demais áreas, permitindo que o backup/restore
//! completo no núcleo acesse todas as tabelas sem depender de `firewall`).

pub use netmonitor_core::models::{
    firewall_known_services, firewall_quick_blocks, firewall_reputation_entries,
    firewall_reputation_feeds, firewall_revisions, firewall_rule_hits_1m, firewall_targets,
    firewall_threat_suppressions, firewall_traffic_1m, firewall_traffic_hourly,
};
