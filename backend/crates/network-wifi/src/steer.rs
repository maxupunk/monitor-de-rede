//! Agir sobre um aparelho conectado: pedir que ele troque de AP (802.11v BSS
//! Transition) ou desconectá-lo, com ou sem impedir a volta.
//!
//! A central decide **para onde** (o AP de destino e a rede dele, pelo último
//! snapshot) e monta o *neighbor report* do destino; o plugin do AP atual só
//! entrega o pedido ao hostapd. O aparelho é quem decide aceitar — por isso a
//! resposta diz o que foi pedido, e o resultado (onde ele foi parar) chega
//! pelo SSE na releitura que a central agenda logo depois, sem a tela
//! consultar nada.

use std::{fmt::Write as _, time::Duration};

use loco_rs::app::AppContext;
use serde_json::json;

use super::{
    collector, contract,
    role::{self, RoleTarget},
    station,
};
use crate::dtos::{
    WifiBand, WifiClientActionResult, WifiDisconnectInput, WifiNetwork, WifiSteerInput,
};
use netmonitor_core::{
    network_tools::neighbor_cache::normalize_mac,
    shared::errors::{AppError, AppResult},
};
use netmonitor_network::plugins::wifi_source::Requester;

/// "Forçar": se o aparelho ignorar o pedido, o AP atual o desconecta e
/// recusa a volta por este tempo — o bastante para ele escolher outro AP.
pub const FORCE_BAN_S: u32 = 20;

/// O maior bloqueio que a desconexão aceita (um dia).
pub const MAX_BAN_S: u32 = 86_400;

/// O tempo que o aparelho leva para trocar antes da releitura da frota.
const SETTLE: Duration = Duration::from_secs(8);

/// Reachable + security + key scope (IEEE 802.11 §9.4.2.36): "mesma
/// segurança deste AP", como o hostapd monta o próprio relatório.
const BSSID_INFO: u32 = 0x0000_000f;

/// A classe de operação (IEEE 802.11 Anexo E) do canal.
const fn operating_class(band: WifiBand, channel: u16) -> Option<u8> {
    match (band, channel) {
        (WifiBand::Band2g, 1..=13) => Some(81),
        (WifiBand::Band2g, 14) => Some(82),
        (WifiBand::Band5g, 36..=48) => Some(115),
        (WifiBand::Band5g, 52..=64) => Some(118),
        (WifiBand::Band5g, 100..=144) => Some(121),
        (WifiBand::Band5g, 149..=161) => Some(124),
        (WifiBand::Band5g, 165..=177) => Some(125),
        (WifiBand::Band6g, 1..=233) => Some(131),
        _ => None,
    }
}

/// O tipo de PHY do relatório: HT, VHT ou HE pela banda.
const fn phy_type(band: WifiBand) -> u8 {
    match band {
        WifiBand::Band2g => 7,
        WifiBand::Band5g => 9,
        WifiBand::Band6g => 14,
    }
}

/// O corpo do elemento *Neighbor Report* em hexadecimal, como o hostapd
/// recebe no `bss_transition_request`: BSSID, informação do BSSID, classe de
/// operação, canal e PHY. `None` sem BSSID, banda ou canal válido.
#[must_use]
pub fn neighbor_report(network: &WifiNetwork) -> Option<String> {
    let bssid = network.bssid.as_deref()?;
    let band = network.band?;
    let channel = network.channel?;
    let class = operating_class(band, channel)?;
    let channel = u8::try_from(channel).ok()?;
    let mut hex: String = bssid.split(':').collect();
    if hex.len() != 12 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    hex.make_ascii_lowercase();
    for byte in BSSID_INFO.to_le_bytes() {
        write!(hex, "{byte:02x}").ok()?;
    }
    write!(hex, "{class:02x}{channel:02x}{:02x}", phy_type(band)).ok()?;
    Some(hex)
}

/// A rede do destino para onde o aparelho vai: o mesmo SSID, de preferência
/// na mesma banda, e com o que o relatório precisa.
#[must_use]
pub fn pick_network<'a>(
    networks: &'a [WifiNetwork],
    ssid: &str,
    band: Option<WifiBand>,
) -> Option<&'a WifiNetwork> {
    let usable = || {
        networks
            .iter()
            .filter(move |network| network.ssid == ssid && neighbor_report(network).is_some())
    };
    usable()
        .find(|network| band.is_some() && network.band == band)
        .or_else(|| usable().next())
}

/// Pede a troca de AP.
///
/// # Errors
///
/// MAC inválido; destino igual à origem; aparelho fora do AP; destino sem
/// leitura ou sem a rede do aparelho; plugin sem o papel; falha no AP.
pub async fn steer(
    ctx: &AppContext,
    input: &WifiSteerInput,
    user_id: Option<i64>,
) -> AppResult<WifiClientActionResult> {
    let mac = parse_mac(&input.mac)?;
    if input.device_id == input.target_device_id {
        return Err(AppError::validation(
            "O aparelho já está neste AP: escolha outro.",
        ));
    }
    let current = collector::current_station(ctx, input.device_id, &mac)?;
    let ssid = current.ssid.clone().ok_or_else(|| {
        AppError::business_rule(
            "O AP não informou a rede deste aparelho: não dá para direcioná-lo.",
        )
    })?;
    let target = collector::current_snapshot(ctx, input.target_device_id).ok_or_else(|| {
        AppError::business_rule(
            "O AP de destino ainda não foi lido. Atualize os APs e tente de novo.",
        )
    })?;
    let network = pick_network(&target.networks, &ssid, current.band).ok_or_else(|| {
        collector::inconclusive(&target).unwrap_or_else(|| {
            AppError::business_rule(format!(
                "{} não transmite a rede {ssid} (ou não informou o BSSID e o canal dela).",
                target.device_name
            ))
        })
    })?;
    let report = neighbor_report(network)
        .ok_or_else(|| AppError::business_rule("O canal do AP de destino não é válido."))?;

    let RoleTarget {
        device,
        source,
        action,
    } = role::resolve(
        ctx,
        input.device_id,
        |roles| roles.steer.as_ref(),
        "não sabe pedir a um aparelho que troque de AP",
    )
    .await?;
    let ban_s = if input.force { FORCE_BAN_S } else { 0 };
    let output = source
        .run(
            ctx,
            device.id,
            &action,
            json!({ "mac": mac, "report": report, "ban_s": ban_s }),
            Requester::user(user_id),
            format!(
                "Levar {} de {} para {} ({ssid})",
                station::label(&current),
                device.name,
                target.device_name
            ),
        )
        .await?;
    finish(ctx, &source.slug, output, user_id)
}

/// Desconecta o aparelho, impedindo a volta por `ban_s` segundos.
///
/// # Errors
///
/// MAC inválido; bloqueio acima do limite; aparelho fora do AP; plugin sem o
/// papel; falha no AP.
pub async fn disconnect(
    ctx: &AppContext,
    input: &WifiDisconnectInput,
    user_id: Option<i64>,
) -> AppResult<WifiClientActionResult> {
    let mac = parse_mac(&input.mac)?;
    let ban_s = input.ban_s.unwrap_or(0);
    if ban_s > MAX_BAN_S {
        return Err(AppError::validation(
            "O bloqueio vai até 24 horas. Para bloquear de vez, use a lista de bloqueio do roteador.",
        ));
    }
    let current = collector::current_station(ctx, input.device_id, &mac)?;
    let RoleTarget {
        device,
        source,
        action,
    } = role::resolve(
        ctx,
        input.device_id,
        |roles| roles.disconnect.as_ref(),
        "não sabe desconectar um aparelho",
    )
    .await?;
    let output = source
        .run(
            ctx,
            device.id,
            &action,
            json!({ "mac": mac, "ban_s": ban_s }),
            Requester::user(user_id),
            format!(
                "Desconectar {} de {}",
                station::label(&current),
                device.name
            ),
        )
        .await?;
    finish(ctx, &source.slug, output, user_id)
}

fn parse_mac(raw: &str) -> AppResult<String> {
    normalize_mac(raw).ok_or_else(|| AppError::validation("MAC inválido."))
}

/// Lê a resposta do plugin e agenda a releitura da frota: o roaming (de onde
/// para onde) sai pelo SSE como qualquer troca.
fn finish(
    ctx: &AppContext,
    slug: &str,
    output: serde_json::Value,
    user_id: Option<i64>,
) -> AppResult<WifiClientActionResult> {
    let reply = contract::parse_client_action(output)
        .map_err(|error| AppError::service_unavailable(format!("O plugin `{slug}`: {error}.")))?;
    let ctx = ctx.clone();
    tokio::spawn(async move {
        tokio::time::sleep(SETTLE).await;
        if let Err(error) = collector::refresh(&ctx, None, user_id).await {
            tracing::debug!(%error, "releitura depois da ação no aparelho não começou");
        }
    });
    Ok(WifiClientActionResult {
        message: reply.summary,
        method: reply.method,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rede(ssid: &str, bssid: Option<&str>, band: WifiBand, channel: u16) -> WifiNetwork {
        WifiNetwork {
            ssid: ssid.into(),
            bssid: bssid.map(Into::into),
            band: Some(band),
            channel: Some(channel),
        }
    }

    #[test]
    fn relatorio_do_vizinho_no_formato_do_hostapd() {
        assert_eq!(
            neighbor_report(&rede(
                "Casa",
                Some("70:FE:ED:55:00:01"),
                WifiBand::Band5g,
                36
            ))
            .as_deref(),
            Some("70feed5500010f000000732409"),
            "BSSID, info 0x0000000f LE, classe 115, canal 36, VHT"
        );
        assert_eq!(
            neighbor_report(&rede(
                "Casa",
                Some("94:83:c4:12:34:56"),
                WifiBand::Band2g,
                6
            ))
            .as_deref(),
            Some("9483c41234560f000000510607")
        );
        assert_eq!(
            neighbor_report(&rede(
                "Casa",
                Some("94:83:c4:12:34:56"),
                WifiBand::Band6g,
                37
            ))
            .as_deref(),
            Some("9483c41234560f00000083250e")
        );
    }

    #[test]
    fn sem_bssid_ou_com_canal_fora_da_banda_nao_ha_relatorio() {
        assert_eq!(
            neighbor_report(&rede("Casa", None, WifiBand::Band5g, 36)),
            None
        );
        assert_eq!(
            neighbor_report(&rede(
                "Casa",
                Some("70:fe:ed:55:00:01"),
                WifiBand::Band5g,
                6
            )),
            None
        );
        assert_eq!(
            neighbor_report(&rede("Casa", Some("lixo"), WifiBand::Band2g, 6)),
            None
        );
    }

    #[test]
    fn escolhe_a_mesma_rede_de_preferencia_na_mesma_banda() {
        let redes = vec![
            rede("Casa", Some("aa:00:00:00:00:01"), WifiBand::Band2g, 6),
            rede("Casa", Some("aa:00:00:00:00:02"), WifiBand::Band5g, 36),
            rede("Visitas", Some("aa:00:00:00:00:03"), WifiBand::Band5g, 40),
            rede("Casa", None, WifiBand::Band6g, 37),
        ];
        let mesma_banda = pick_network(&redes, "Casa", Some(WifiBand::Band5g)).unwrap();
        assert_eq!(mesma_banda.bssid.as_deref(), Some("aa:00:00:00:00:02"));
        let outra_banda = pick_network(&redes, "Casa", Some(WifiBand::Band6g)).unwrap();
        assert_eq!(
            outra_banda.band,
            Some(WifiBand::Band2g),
            "sem BSSID a 6 GHz não serve: a primeira utilizável"
        );
        assert!(pick_network(&redes, "Loja", None).is_none());
    }
}
