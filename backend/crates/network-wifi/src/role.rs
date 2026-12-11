//! O papel Wi-Fi de um equipamento, pronto para rodar: o equipamento, o
//! plugin e a ação que cumpre o papel. Um lugar só para as mensagens de "não
//! tem plugin" e "o plugin não faz isso" (ping, troca de AP, desconexão).

use loco_rs::app::AppContext;

use netmonitor_core::{
    models::devices,
    shared::errors::{AppError, AppResult},
};
use netmonitor_network::plugins::{
    actions,
    manifest::WifiRoles,
    wifi_source::{self as source, WifiSource},
};

/// Um papel resolvido.
pub struct RoleTarget {
    pub device: devices::Model,
    pub source: WifiSource,
    pub action: String,
}

/// Resolve o papel que `pick` escolhe; `missing` completa "O plugin `x` …"
/// quando o plugin não o declara.
///
/// # Errors
///
/// Equipamento inexistente, sem plugin Wi-Fi ativo ou com plugin sem o papel.
pub async fn resolve(
    ctx: &AppContext,
    device_id: i64,
    pick: fn(&WifiRoles) -> Option<&String>,
    missing: &str,
) -> AppResult<RoleTarget> {
    let device = actions::device(ctx, device_id).await?;
    let source = source::for_device(&ctx.db, device.id)
        .await?
        .ok_or_else(|| {
            AppError::business_rule(format!("{} não tem um plugin de Wi-Fi ativo.", device.name))
        })?;
    let action = pick(&source.roles)
        .cloned()
        .ok_or_else(|| AppError::business_rule(format!("O plugin `{}` {missing}.", source.slug)))?;
    Ok(RoleTarget {
        device,
        source,
        action,
    })
}
