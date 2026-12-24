//! Serviços de manutenção de recursos.

pub mod data_pruner;
pub mod history_retention;

/// A remoção de agregados mora no núcleo (a VPN também a usa).
pub use netmonitor_core::maintenance::resource_cleanup;
