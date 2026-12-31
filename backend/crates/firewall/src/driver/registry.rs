//! Registro único de drivers por [`DriverKind`] (OCP — ADR 009/036).
//!
//! Serviços e controllers obtêm um `&'static dyn FirewallDriver` exclusivamente
//! por [`driver_for`] (sem `if driver == ...` espalhado pelo crate).

use crate::{
    driver::{DriverCapabilities, FirewallDriver},
    drivers::{
        mikrotik_routeros::MikrotikRouterOsDriver, nftables::DebianNftablesDriver,
        openwrt_fw4::OpenwrtFw4Driver,
    },
    model::DriverKind,
};

static DEBIAN_DRIVER: DebianNftablesDriver = DebianNftablesDriver;
static OPENWRT_DRIVER: OpenwrtFw4Driver = OpenwrtFw4Driver;
static MIKROTIK_DRIVER: MikrotikRouterOsDriver = MikrotikRouterOsDriver;

/// Retorna o driver concreto registrado para `kind` (exaustivo).
#[must_use]
pub fn driver_for(kind: DriverKind) -> &'static dyn FirewallDriver {
    match kind {
        DriverKind::DebianNftables => &DEBIAN_DRIVER,
        DriverKind::OpenwrtFw4 => &OPENWRT_DRIVER,
        DriverKind::MikrotikRouterOs => &MIKROTIK_DRIVER,
    }
}

/// Retorna as capacidades declaradas de `kind`.
#[must_use]
pub fn capabilities_for(kind: DriverKind) -> DriverCapabilities {
    driver_for(kind).capabilities()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_cobre_os_tres_drivers() {
        for kind in [
            DriverKind::DebianNftables,
            DriverKind::OpenwrtFw4,
            DriverKind::MikrotikRouterOs,
        ] {
            assert_eq!(driver_for(kind).kind(), kind);
        }
    }
}
