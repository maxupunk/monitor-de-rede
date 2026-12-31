//! Escape centralizado para valores interpolados em configs/scripts VPN.
//!
//! Implementação canônica promovida para [`netmonitor_core::shared::shell_escape`]
//! (DRY com `crates/firewall` e `crates/network`, ADR 036).

pub use netmonitor_core::shared::shell_escape::{
    escape_routeros, escape_uci, escape_wg_value, sanitize_file_name, strip_controls,
};
