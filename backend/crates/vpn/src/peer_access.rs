//! Desativar, reativar e dar prazo ao acesso de um peer, sem excluí-lo.
//!
//! O corte em si é o `<iface>.conf`: [`server_service`] só escreve nele quem
//! tem acesso, e o watcher aplica. O que mora aqui é o resto do que muda junto
//! ([`settle`]): enquanto o peer está fora, os monitores que o medem **pelo
//! túnel** ficam pausados e os alertas abertos por eles e pelo túnel fecham —
//! um dispositivo desligado de propósito não caiu. Na volta, os mesmos
//! monitores religam quando o túnel dá sinal de vida, e só eles; o que for
//! ligado ou criado no meio-tempo espera junto ([`hold_monitors`]), e o que for
//! desligado à mão continua desligado.
//!
//! O estado desejado é sempre deduzido da linha ([`vpn_peers::Model::access`]),
//! e `suspended_at` diz se os efeitos já foram aplicados. A conferência
//! periódica compara os dois: é assim que o prazo vence sozinho, e que um
//! processo que morreu no meio termina o serviço no ciclo seguinte.

use std::collections::BTreeSet;

use chrono::{DateTime, Utc};
use loco_rs::app::AppContext;
use sea_orm::{
    prelude::DateTimeWithTimeZone, sea_query::Expr, ActiveModelTrait, ColumnTrait, ConnectionTrait,
    DatabaseConnection, EntityTrait, QueryFilter, QueryOrder, QuerySelect, Set,
};

use netmonitor_core::{
    ai::lookup::monitor_target,
    alerts::contracts::AlertScopeKey,
    audit::{record_as, AuditAction, AuditActor, AuditChanges, AuditEntryInput, ResourceType},
    devices::vpn_peer::VpnPeerResponse,
    models::{
        devices, monitors,
        vpn_peers::{self, VpnPeerAccess},
    },
    monitoring::device_status,
    shared::{
        errors::{AppError, AppResult},
        transaction::begin_write,
    },
};

use crate::{central::Central, server_service};

/// Quanto esperar o túnel de um peer religado antes de medir mesmo sem sinal
/// dele. Quem disca é o equipamento, e refazer o handshake pode levar ~120 s;
/// medir antes abriria um alerta de queda por causa da própria volta.
///
/// Os monitores ficam **pausados** nessa espera. Só adiar o `next_run_at` não
/// bastaria: o agendador traz para agora quem está agendado para além do
/// próprio intervalo.
const RESUME_GRACE_SECONDS: i64 = 180;

/// O que o operador pediu; campo ausente fica como está.
#[derive(Debug, Clone, Copy, Default)]
pub struct AccessChange {
    pub enabled: Option<bool>,
    /// `Some(None)` tira o prazo.
    pub expires_at: Option<Option<DateTime<Utc>>>,
}

/// O acesso depois da mudança, ou por que ela não faz sentido em `now`.
fn decide(
    peer: &vpn_peers::Model,
    change: AccessChange,
    now: DateTime<Utc>,
) -> AppResult<(bool, Option<DateTime<Utc>>)> {
    if change.expires_at.flatten().is_some_and(|at| at <= now) {
        return Err(AppError::validation(
            "A validade precisa ser uma data e hora no futuro.",
        ));
    }
    let enabled = change.enabled.unwrap_or(peer.enabled);
    let expires_at = change
        .expires_at
        .unwrap_or_else(|| peer.expires_at.map(|at| at.to_utc()));
    // Religar com o prazo já vencido responderia "ok" sem religar nada.
    if change.enabled == Some(true) && expires_at.is_some_and(|at| at <= now) {
        return Err(AppError::validation(
            "A validade deste dispositivo já passou. Escolha uma nova data ou deixe sem prazo \
             para reativar.",
        ));
    }
    Ok((enabled, expires_at))
}

/// Resultado de [`change_access`], com o estado anterior para a auditoria.
pub struct ChangedAccess {
    pub previous: vpn_peers::Model,
    pub peer: vpn_peers::Model,
    pub device: Option<devices::Model>,
}

/// Muda o acesso do peer, reescreve o `<iface>.conf` e aplica os efeitos.
///
/// O IP, as chaves e o histórico não são tocados: ao voltar, o equipamento
/// conecta com a configuração que já tem.
///
/// # Errors
///
/// 404 sem o peer, 422 para um prazo que não vale, ou erro de banco, cifra e
/// escrita no volume.
pub async fn change_access(
    ctx: &AppContext,
    peer_id: i64,
    change: AccessChange,
    now: DateTime<Utc>,
) -> AppResult<ChangedAccess> {
    let txn = begin_write(&ctx.db).await?;
    let previous = locked(&txn, peer_id)
        .await?
        .ok_or_else(|| AppError::not_found("Peer da VPN não encontrado"))?;
    let (enabled, expires_at) = decide(&previous, change, now)?;
    let mut active: vpn_peers::ActiveModel = previous.clone().into();
    active.enabled = Set(enabled);
    active.expires_at = Set(expires_at.map(Into::into));
    let peer = active.update(&txn).await?;
    txn.commit().await?;

    server_service::apply_configuration(&ctx.db, peer.vpn_server_id).await?;
    settle(ctx, &peer, now).await?;

    let peer = vpn_peers::Entity::find_by_id(peer_id)
        .one(&ctx.db)
        .await?
        .ok_or_else(|| AppError::not_found("Peer da VPN não encontrado"))?;
    let device = devices::Entity::find_by_id(peer.device_id)
        .one(&ctx.db)
        .await?;
    Ok(ChangedAccess {
        previous,
        peer,
        device,
    })
}

/// Aplica os efeitos de todo peer cujo acesso mudou desde a última
/// conferência — os que venceram e os que esperavam o túnel voltar. Devolve quantos mudaram.
///
/// A falha de um não segura os outros: o próximo ciclo tenta de novo.
///
/// # Errors
///
/// Erro do banco ao listar os peers.
pub async fn settle_all(ctx: &AppContext, now: DateTime<Utc>) -> AppResult<usize> {
    let peers = vpn_peers::Entity::find()
        .order_by_asc(vpn_peers::Column::Id)
        .all(&ctx.db)
        .await?;
    let mut changed = 0;
    for peer in peers {
        match settle(ctx, &peer, now).await {
            Ok(true) => changed += 1,
            Ok(false) => {}
            Err(error) => {
                tracing::warn!(%error, peer_id = peer.id, "falha ao aplicar o acesso do peer");
            }
        }
    }
    Ok(changed)
}

/// O que falta fazer para os efeitos acompanharem o acesso.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// Pausar os monitores do túnel e fechar os alertas.
    Suspend,
    /// Anotar a volta; os monitores ainda esperam o túnel.
    Reactivate,
    /// O túnel voltou (ou a espera acabou): os monitores voltam a medir.
    ReleaseMonitors,
}

fn next_step(peer: &vpn_peers::Model, now: DateTime<Utc>) -> Option<Step> {
    if !peer.is_allowed(now) {
        return peer.suspended_at.is_none().then_some(Step::Suspend);
    }
    let Some(resumed_at) = peer.resumed_at.filter(|_| peer.suspended_at.is_none()) else {
        // Lista sem a marca do corte: ele foi desfeito antes de terminar.
        return (peer.suspended_at.is_some() || peer.paused_monitor_ids.is_some())
            .then_some(Step::Reactivate);
    };
    let waited = (now - resumed_at.to_utc()).num_seconds() >= RESUME_GRACE_SECONDS;
    (peer.paused_monitor_ids.is_some() && (waited || peer.last_activity_at().is_some()))
        .then_some(Step::ReleaseMonitors)
}

/// Os monitores do túnel devem estar parados em `now`? Com o acesso cortado e
/// enquanto a volta espera o túnel.
fn holds_monitors(peer: &vpn_peers::Model, now: DateTime<Utc>) -> bool {
    !peer.is_allowed(now)
        || (peer.paused_monitor_ids.is_some()
            && next_step(peer, now) != Some(Step::ReleaseMonitors))
}

/// Põe monitores e alertas do peer de acordo com o acesso dele em `now`.
async fn settle(ctx: &AppContext, peer: &vpn_peers::Model, now: DateTime<Utc>) -> AppResult<bool> {
    match next_step(peer, now) {
        None => Ok(false),
        Some(Step::Suspend) => suspend(ctx, peer.id, now).await,
        Some(Step::Reactivate) => reactivate(&ctx.db, peer.id, now).await,
        Some(Step::ReleaseMonitors) => release_monitors(ctx, peer.id, now).await,
    }
}

/// Pausa de novo o monitor do túnel que foi ligado ou criado com o acesso
/// cortado (o ping que volta ao religar "Monitorar" no dispositivo, por
/// exemplo). Ele entra na lista e volta a medir junto com o túnel.
///
/// Roda antes das medições de cada ciclo. Sem peer cortado, é uma consulta só.
///
/// # Errors
///
/// Erro do banco.
pub async fn hold_monitors(ctx: &AppContext, now: DateTime<Utc>) -> AppResult<usize> {
    let held: Vec<vpn_peers::Model> = vpn_peers::Entity::find()
        .order_by_asc(vpn_peers::Column::Id)
        .all(&ctx.db)
        .await?
        .into_iter()
        .filter(|peer| holds_monitors(peer, now))
        .collect();
    if held.is_empty() {
        return Ok(0);
    }
    let running: BTreeSet<i64> = monitors::Entity::find()
        .select_only()
        .column(monitors::Column::DeviceId)
        .filter(monitors::Column::DeviceId.is_in(held.iter().map(|peer| peer.device_id)))
        .filter(monitors::Column::Enabled.eq(true))
        .into_tuple::<Option<i64>>()
        .all(&ctx.db)
        .await?
        .into_iter()
        .flatten()
        .collect();
    let mut paused = 0;
    for peer in held {
        if !running.contains(&peer.device_id) {
            continue;
        }
        let Some(pause) = pause_monitors(&ctx.db, peer.id, now).await? else {
            continue;
        };
        if pause.newly.is_empty() {
            continue;
        }
        paused += pause.newly.len();
        close_monitor_alerts(ctx, pause.newly, "O acesso à VPN está cortado.").await?;
        device_status::refresh_after_monitor_change(ctx, peer.device_id).await?;
    }
    Ok(paused)
}

async fn close_monitor_alerts(
    ctx: &AppContext,
    monitor_ids: impl IntoIterator<Item = i64>,
    reason: &str,
) -> AppResult<()> {
    let central = Central::from_context(ctx)?;
    for id in monitor_ids {
        central
            .close_alert_scope(ctx, &AlertScopeKey::monitor(id), reason)
            .await?;
    }
    Ok(())
}

/// A linha do peer, presa até o fim da transação: a tela e a conferência
/// periódica podem mexer no mesmo peer ao mesmo tempo, e a lista de monitores
/// pausados não pode ser regravada com uma leitura velha.
async fn locked<C: ConnectionTrait>(db: &C, peer_id: i64) -> AppResult<Option<vpn_peers::Model>> {
    Ok(vpn_peers::Entity::find_by_id(peer_id)
        .lock_exclusive()
        .one(db)
        .await?)
}

/// O monitor mede o dispositivo pelo endereço dele na VPN? Um site público ou
/// um IP de outra rede continua alcançável, e segue medido.
fn targets_tunnel(configuration: &serde_json::Value, tunnel_ip: &str) -> bool {
    let Some(target) = monitor_target(configuration) else {
        return false;
    };
    if target.contains("://") {
        return reqwest::Url::parse(target)
            .is_ok_and(|url| url.host_str().is_some_and(|host| host == tunnel_ip));
    }
    target.split(['/', ':']).next() == Some(tunnel_ip)
}

fn paused_ids(peer: &vpn_peers::Model) -> BTreeSet<i64> {
    peer.paused_monitor_ids
        .as_ref()
        .and_then(|value| serde_json::from_value(value.clone()).ok())
        .unwrap_or_default()
}

/// O que [`pause_monitors`] fez.
struct Pause {
    peer: vpn_peers::Model,
    /// Todos os que o corte pausou, inclusive em passadas anteriores.
    all: BTreeSet<i64>,
    /// Os que estavam medindo até agora.
    newly: BTreeSet<i64>,
}

/// Pausa os monitores do túnel que estão ligados e os junta à lista do peer.
/// `None` quando o peer não os segura mais.
async fn pause_monitors(
    db: &DatabaseConnection,
    peer_id: i64,
    now: DateTime<Utc>,
) -> AppResult<Option<Pause>> {
    let txn = begin_write(db).await?;
    let Some(peer) = locked(&txn, peer_id).await? else {
        return Ok(None);
    };
    if !holds_monitors(&peer, now) {
        return Ok(None);
    }
    let tunnel_ip = devices::Entity::find_by_id(peer.device_id)
        .one(&txn)
        .await?
        .and_then(|device| device.ip_address);
    let newly: BTreeSet<i64> = match tunnel_ip.as_deref() {
        Some(ip) => monitors::Entity::find_enabled_for_device(peer.device_id)
            .all(&txn)
            .await?
            .into_iter()
            .filter(|monitor| targets_tunnel(&monitor.configuration, ip))
            .map(|monitor| monitor.id)
            .collect(),
        None => BTreeSet::new(),
    };
    if !newly.is_empty() {
        // `unknown`: ninguém está medindo, e o último estado valeria como
        // atual na volta. O `next_run_at` preenchido é o que separa esta pausa
        // de uma escolha: quem desliga um monitor à mão o deixa nulo.
        monitors::Entity::update_many()
            .col_expr(monitors::Column::Enabled, Expr::value(false))
            .col_expr(monitors::Column::Status, Expr::value("unknown"))
            .col_expr(
                monitors::Column::NextRunAt,
                Expr::value(DateTimeWithTimeZone::from(now)),
            )
            .filter(monitors::Column::Id.is_in(newly.iter().copied()))
            .exec(&txn)
            .await?;
    }
    let mut all = paused_ids(&peer);
    all.extend(&newly);
    let first_pass = peer.suspended_at.is_none() && !peer.is_allowed(now);
    let mut active: vpn_peers::ActiveModel = peer.into();
    active.paused_monitor_ids = Set(Some(serde_json::json!(all)));
    if first_pass {
        // A volta anterior acabou aqui; a próxima anota a dela.
        active.resumed_at = Set(None);
    }
    let peer = active.update(&txn).await?;
    txn.commit().await?;
    Ok(Some(Pause { peer, all, newly }))
}

async fn suspend(ctx: &AppContext, peer_id: i64, now: DateTime<Utc>) -> AppResult<bool> {
    let Some(Pause { peer, all, .. }) = pause_monitors(&ctx.db, peer_id, now).await? else {
        return Ok(false);
    };
    let access = peer.access(now);
    let reason = if access == VpnPeerAccess::Expired {
        "A validade do acesso à VPN venceu."
    } else {
        "O acesso à VPN foi desativado."
    };
    close_monitor_alerts(ctx, all, reason).await?;
    Central::from_context(ctx)?
        .close_alert_scope(ctx, &AlertScopeKey::vpn_peer(peer_id), reason)
        .await?;
    device_status::refresh_after_monitor_change(ctx, peer.device_id).await?;

    // Por último, e só uma vez: até aqui, uma falha faz a próxima conferência
    // repetir tudo. Sem o estado anterior do túnel, a volta começa do zero em
    // vez de anunciar como queda o silêncio do período desligado.
    let marked = vpn_peers::Entity::update_many()
        .col_expr(
            vpn_peers::Column::SuspendedAt,
            Expr::value(DateTimeWithTimeZone::from(now)),
        )
        .col_expr(
            vpn_peers::Column::LastConnectionStatus,
            Expr::value(Option::<String>::None),
        )
        .filter(vpn_peers::Column::Id.eq(peer_id))
        .filter(vpn_peers::Column::SuspendedAt.is_null())
        .exec(&ctx.db)
        .await?
        .rows_affected
        == 1;
    if marked && access == VpnPeerAccess::Expired {
        audit_expiry(&ctx.db, &peer).await;
    }
    Ok(marked)
}

/// Anota a volta. Os monitores continuam na lista, parados, até o túnel dar
/// sinal de vida ([`release_monitors`]).
async fn reactivate(db: &DatabaseConnection, peer_id: i64, now: DateTime<Utc>) -> AppResult<bool> {
    let txn = begin_write(db).await?;
    let Some(peer) = locked(&txn, peer_id).await? else {
        return Ok(false);
    };
    if next_step(&peer, now) != Some(Step::Reactivate) {
        return Ok(false);
    }
    let mut active: vpn_peers::ActiveModel = peer.into();
    active.suspended_at = Set(None);
    active.resumed_at = Set(Some(now.into()));
    active.last_connection_status = Set(None);
    active.update(&txn).await?;
    txn.commit().await?;
    Ok(true)
}

/// Religa os monitores que o corte pausou. Fica desligado o que alguém
/// desligou no meio-tempo: o `next_run_at` dele está nulo.
async fn release_monitors(ctx: &AppContext, peer_id: i64, now: DateTime<Utc>) -> AppResult<bool> {
    let txn = begin_write(&ctx.db).await?;
    let Some(peer) = locked(&txn, peer_id).await? else {
        return Ok(false);
    };
    if next_step(&peer, now) != Some(Step::ReleaseMonitors) {
        return Ok(false);
    }
    let paused = paused_ids(&peer);
    if !paused.is_empty() {
        monitors::Entity::update_many()
            .col_expr(monitors::Column::Enabled, Expr::value(true))
            .col_expr(monitors::Column::Status, Expr::value("unknown"))
            .col_expr(
                monitors::Column::NextRunAt,
                Expr::value(DateTimeWithTimeZone::from(now)),
            )
            .filter(monitors::Column::Id.is_in(paused))
            // Mudou de dispositivo: não é mais daqui.
            .filter(monitors::Column::DeviceId.eq(peer.device_id))
            .filter(monitors::Column::Enabled.eq(false))
            .filter(monitors::Column::NextRunAt.is_not_null())
            .exec(&txn)
            .await?;
    }
    let device_id = peer.device_id;
    let mut active: vpn_peers::ActiveModel = peer.into();
    active.paused_monitor_ids = Set(None);
    active.update(&txn).await?;
    txn.commit().await?;
    device_status::refresh_after_monitor_change(ctx, device_id).await?;
    Ok(true)
}

/// O vencimento não tem quem clicou: entra na auditoria como ação do sistema.
async fn audit_expiry(db: &DatabaseConnection, peer: &vpn_peers::Model) {
    record_as(
        db,
        AuditActor::default(),
        AuditEntryInput {
            action: AuditAction::Update,
            resource_type: ResourceType::VpnPeer,
            resource_id: Some(peer.id),
            resource_label: Some(format!("Peer VPN #{}", peer.id)),
            description: Some(format!(
                "Validade do peer VPN #{} venceu e o acesso foi cortado",
                peer.id
            )),
            changes: Some(AuditChanges {
                old: None,
                new: serde_json::to_value(VpnPeerResponse::from(peer)).ok(),
            }),
        },
    )
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;
    use serde_json::json;

    fn peer(enabled: bool, expires_at: Option<DateTime<Utc>>, suspended: bool) -> vpn_peers::Model {
        let now = Utc::now();
        vpn_peers::Model {
            id: 1,
            vpn_server_id: 1,
            device_id: 1,
            public_key: "PUB".into(),
            preshared_key_encrypted: None,
            device_profile: "linux".into(),
            persistent_keepalive: 25,
            last_handshake_at: None,
            last_seen_at: None,
            bytes_rx: 0,
            bytes_tx: 0,
            enabled,
            last_connection_status: None,
            created_at: now.into(),
            updated_at: now.into(),
            expires_at: expires_at.map(Into::into),
            suspended_at: suspended.then(|| now.into()),
            paused_monitor_ids: None,
            resumed_at: None,
        }
    }

    #[test]
    fn campo_ausente_fica_como_esta_e_nulo_tira_o_prazo() {
        let now = Utc::now();
        let prazo = now + Duration::days(3);
        let atual = peer(true, Some(prazo), false);
        let so_desliga = AccessChange {
            enabled: Some(false),
            ..Default::default()
        };
        assert_eq!(
            decide(&atual, so_desliga, now).unwrap(),
            (false, Some(prazo))
        );
        let sem_prazo = AccessChange {
            expires_at: Some(None),
            ..Default::default()
        };
        assert_eq!(decide(&atual, sem_prazo, now).unwrap(), (true, None));
    }

    #[test]
    fn prazo_no_passado_e_religar_vencido_sao_recusados() {
        let now = Utc::now();
        let ontem = now - Duration::days(1);
        let no_passado = AccessChange {
            expires_at: Some(Some(ontem)),
            ..Default::default()
        };
        assert!(decide(&peer(true, None, false), no_passado, now).is_err());

        let vencido = peer(false, Some(ontem), true);
        let religar = AccessChange {
            enabled: Some(true),
            ..Default::default()
        };
        assert!(decide(&vencido, religar, now).is_err());
        let religar_sem_prazo = AccessChange {
            enabled: Some(true),
            expires_at: Some(None),
        };
        assert_eq!(
            decide(&vencido, religar_sem_prazo, now).unwrap(),
            (true, None)
        );
        // Desativar um vencido continua podendo.
        let desligar = AccessChange {
            enabled: Some(false),
            ..Default::default()
        };
        assert!(decide(&peer(true, Some(ontem), true), desligar, now).is_ok());
    }

    #[test]
    fn a_conferencia_age_so_quando_o_acesso_e_os_efeitos_divergem() {
        let now = Utc::now();
        let prazo = now + Duration::minutes(1);
        assert_eq!(next_step(&peer(true, Some(prazo), false), now), None);
        assert_eq!(
            next_step(&peer(true, Some(prazo), false), prazo),
            Some(Step::Suspend)
        );
        assert_eq!(next_step(&peer(true, Some(prazo), true), prazo), None);
        assert_eq!(
            next_step(&peer(false, None, false), now),
            Some(Step::Suspend)
        );
        assert_eq!(
            next_step(&peer(true, None, true), now),
            Some(Step::Reactivate)
        );
        // Reativado antes de o corte terminar: os monitores ainda têm de voltar.
        let mut pela_metade = peer(true, None, false);
        pela_metade.paused_monitor_ids = Some(json!([7]));
        assert_eq!(next_step(&pela_metade, now), Some(Step::Reactivate));
    }

    #[test]
    fn os_monitores_esperam_o_tunel_ou_o_fim_da_carencia() {
        let volta = Utc::now();
        let em = |segundos| volta + Duration::seconds(segundos);
        let mut voltando = peer(true, None, false);
        voltando.paused_monitor_ids = Some(json!([7]));
        voltando.resumed_at = Some(volta.into());
        // O sinal de antes do corte não conta.
        voltando.last_handshake_at = Some(em(-30).into());
        voltando.last_seen_at = Some(em(-5).into());

        assert_eq!(next_step(&voltando, em(179)), None);
        assert!(holds_monitors(&voltando, em(179)));
        assert_eq!(next_step(&voltando, em(180)), Some(Step::ReleaseMonitors));
        assert!(!holds_monitors(&voltando, em(180)));

        voltando.last_handshake_at = Some(em(12).into());
        assert_eq!(next_step(&voltando, em(15)), Some(Step::ReleaseMonitors));

        voltando.paused_monitor_ids = None;
        assert_eq!(next_step(&voltando, em(600)), None);
        assert!(!holds_monitors(&voltando, em(600)));
    }

    #[test]
    fn so_o_monitor_que_passa_pelo_tunel_e_pausado() {
        let ip = "10.8.0.5";
        for alvo in [
            json!({ "host": "10.8.0.5", "port": 161 }),
            json!({ "host": "10.8.0.5:8080" }),
            json!({ "url": "http://10.8.0.5:3000/saude" }),
        ] {
            assert!(targets_tunnel(&alvo, ip), "{alvo}");
        }
        for alvo in [
            json!({ "host": "10.8.0.50" }),
            json!({ "host": "192.168.0.5" }),
            json!({ "url": "https://site.exemplo.com.br/10.8.0.5" }),
            json!({}),
        ] {
            assert!(!targets_tunnel(&alvo, ip), "{alvo}");
        }
    }
}
