//! Detector 2: Força bruta (`brute_force`).
//!
//! Correlaciona:
//! 1. Falhas de autenticação no syslog (OpenSSH, Dropbear OpenWrt, MikroTik
//!    RouterOS WinBox/SSH/API/Web/FTP/Telnet).
//! 2. Rajadas de conexões curtas/novas em portas de autenticação (`authPortBursts[]`).
//! 3. Listas dinâmicas RouterOS (`ssh_blacklist`/`winbox_blacklist`/`nm-detect-brute`).
//! 4. Login bem-sucedido logo após rajada de falhas (`possible_compromise = true` → `critical`).

use chrono::{DateTime, Utc};
use serde_json::{json, Map};

use crate::{
    detection::{
        memory::ThreatDetectionMemory,
        suppressions::{is_suppressed, NativeAllowlist, SuppressionRule, SuppressionSubject},
        syslog_parser::AuthLogEvent,
        types::{DetectionWindowInput, SuggestedAction, ThreatFinding, ThreatKind, ThreatSeverity},
    },
    model::QuickBlockDirection,
    reputation::ReputationStore,
};

pub const SYSLOG_FAIL_THRESHOLD: usize = 10;
pub const SYSLOG_WINDOW_SECS: i64 = 300;
pub const SHORT_CONN_THRESHOLD: u64 = 20;
pub const DISTRIBUTED_IP_THRESHOLD: usize = 5;
pub const DISTRIBUTED_ATTEMPT_THRESHOLD: usize = 30;

/// Portas de autenticação sensíveis vigiadas.
pub const AUTH_PORTS: [u16; 14] = [
    21, 22, 23, 25, 443, 587, 2222, 3306, 3389, 5432, 5900, 6379, 8291, 8728,
];

/// Avalia um evento de autenticação extraído do `SyslogObserver`.
#[allow(clippy::too_many_arguments)]
#[must_use]
pub fn evaluate_auth_log(
    target_id: i64,
    target_name: &str,
    site_id: Option<i64>,
    device_id: Option<i64>,
    event: &AuthLogEvent,
    from_management_or_vpn: bool,
    memory: &ThreatDetectionMemory,
    reputation: &ReputationStore,
    allowlist: &NativeAllowlist,
    suppressions: &[SuppressionRule],
    now: DateTime<Utc>,
) -> Option<ThreatFinding> {
    if allowlist.is_netmonitor_origin(event.src_ip) {
        return None;
    }
    let subject = SuppressionSubject {
        target_id,
        threat_kind: Some(ThreatKind::BruteForce),
        ip: Some(event.src_ip),
        ..Default::default()
    };
    if is_suppressed(&subject, suppressions, now) {
        return None;
    }

    let src_str = event.src_ip.to_string();
    let rep_hit = reputation.lookup(event.src_ip);

    // Sucesso de login logo após rajada de falhas -> possível comprometimento (CRITICAL)!
    if event.success {
        if !memory.had_recent_brute_burst(target_id, event.src_ip, now) {
            return None;
        }
        let mut metric_facts = Map::new();
        metric_facts.insert("firewallBruteAttempts".into(), json!(SYSLOG_FAIL_THRESHOLD));
        metric_facts.insert("firewallReputationHit".into(), json!(rep_hit.is_some()));

        let mut evidence = Map::new();
        evidence.insert("possibleCompromise".into(), json!(true));
        evidence.insert("service".into(), json!(event.service));
        evidence.insert("username".into(), json!(event.username));
        evidence.insert("port".into(), json!(event.default_port));

        return Some(ThreatFinding {
            kind: ThreatKind::BruteForce,
            target_id,
            target_name: target_name.to_owned(),
            site_id,
            device_id,
            scope_suffix: format!("{src_str}:{}", event.default_port),
            is_fleet_scope: false,
            severity: ThreatSeverity::Critical,
            score: 0.98,
            message: format!(
                "Possível comprometimento em {target_name}: login aceito via {} de {src_str} logo após rajada de falhas!",
                event.service
            ),
            source_ip: Some(src_str.clone()),
            dest_ip: None,
            dest_port: Some(event.default_port),
            proto: Some("tcp".to_owned()),
            country: None,
            asn: None,
            asn_org: None,
            reputation_feed: rep_hit.map(|h| h.feed_slug),
            metric_facts,
            evidence,
            suggested_actions: build_brute_actions(target_id, &src_str, event.default_port),
            recovered: false,
            refresh_open: true,
            detected_at: now,
        });
    }

    let attempts = memory.record_brute_attempt(
        target_id,
        event.src_ip,
        event.default_port,
        Some(&event.service),
        event.username.as_deref(),
        now,
        SYSLOG_WINDOW_SECS,
    );

    // Origens de gerência/VPN têm limiar 3× maior para não alertar erro humano pontual.
    let threshold = if from_management_or_vpn {
        SYSLOG_FAIL_THRESHOLD * 3
    } else {
        SYSLOG_FAIL_THRESHOLD
    };

    let (dist_ips, dist_total) =
        memory.distributed_brute_stats(target_id, event.default_port, now, SYSLOG_WINDOW_SECS);
    let is_distributed =
        dist_ips >= DISTRIBUTED_IP_THRESHOLD && dist_total >= DISTRIBUTED_ATTEMPT_THRESHOLD;

    if attempts < threshold && !is_distributed {
        return None;
    }

    let severity = if is_distributed || rep_hit.is_some() {
        ThreatSeverity::Critical
    } else {
        ThreatSeverity::Warning
    };
    let score = if is_distributed || rep_hit.is_some() {
        0.92
    } else {
        ((attempts as f64) / 20.0).clamp(0.65, 0.88)
    };

    let mut metric_facts = Map::new();
    metric_facts.insert(
        "firewallBruteAttempts".into(),
        json!(if is_distributed { dist_total } else { attempts }),
    );
    metric_facts.insert("firewallReputationHit".into(), json!(rep_hit.is_some()));

    let mut evidence = Map::new();
    evidence.insert("attempts".into(), json!(attempts));
    evidence.insert("windowSeconds".into(), json!(SYSLOG_WINDOW_SECS));
    evidence.insert("service".into(), json!(event.service));
    evidence.insert("username".into(), json!(event.username));
    evidence.insert("distributed".into(), json!(is_distributed));
    evidence.insert("distinctAttackers".into(), json!(dist_ips));
    evidence.insert("distributedTotal".into(), json!(dist_total));

    let scope_suffix = if is_distributed && attempts < threshold {
        format!("distributed:{}", event.default_port)
    } else {
        format!("{src_str}:{}", event.default_port)
    };

    let message = if is_distributed && attempts < threshold {
        format!(
            "Força bruta distribuída em {target_name} ({}/{}): {dist_total} falhas de {dist_ips} IPs em 5 min.",
            event.service, event.default_port
        )
    } else {
        format!(
            "Força bruta via {} em {target_name}: {attempts} falhas de {src_str} em 5 min.",
            event.service
        )
    };

    Some(ThreatFinding {
        kind: ThreatKind::BruteForce,
        target_id,
        target_name: target_name.to_owned(),
        site_id,
        device_id,
        scope_suffix,
        is_fleet_scope: false,
        severity,
        score: (score * 100.0).round() / 100.0,
        message,
        source_ip: Some(src_str.clone()),
        dest_ip: None,
        dest_port: Some(event.default_port),
        proto: Some("tcp".to_owned()),
        country: None,
        asn: None,
        asn_org: None,
        reputation_feed: rep_hit.map(|h| h.feed_slug),
        metric_facts,
        evidence,
        suggested_actions: build_brute_actions(target_id, &src_str, event.default_port),
        recovered: false,
        refresh_open: is_distributed,
        detected_at: now,
    })
}

/// Avalia `authPortBursts[]` e `dynamicAddressListHits[]` de um `FlowWindowSummary`.
#[must_use]
pub fn evaluate_window(
    input: &DetectionWindowInput,
    reputation: &ReputationStore,
    allowlist: &NativeAllowlist,
    suppressions: &[SuppressionRule],
    now: DateTime<Utc>,
) -> Vec<ThreatFinding> {
    let mut findings = Vec::new();

    for burst in &input.auth_port_bursts {
        if allowlist.is_netmonitor_origin(burst.src_ip) {
            continue;
        }
        let subject = SuppressionSubject {
            target_id: input.target_id,
            threat_kind: Some(ThreatKind::BruteForce),
            ip: Some(burst.src_ip),
            country: burst.country.as_deref(),
            asn: burst.asn,
            ..Default::default()
        };
        if is_suppressed(&subject, suppressions, now) {
            continue;
        }

        let threshold = if burst.from_management_or_vpn {
            SHORT_CONN_THRESHOLD * 3
        } else {
            SHORT_CONN_THRESHOLD
        };
        let signal = burst.short_conn_count.max(burst.drop_hits);
        if signal < threshold {
            continue;
        }

        let rep_hit = reputation.lookup(burst.src_ip);
        let src_str = burst.src_ip.to_string();
        let mut metric_facts = Map::new();
        metric_facts.insert("firewallBruteAttempts".into(), json!(signal));
        metric_facts.insert("firewallReputationHit".into(), json!(rep_hit.is_some()));

        let mut evidence = Map::new();
        evidence.insert("shortConnCount".into(), json!(burst.short_conn_count));
        evidence.insert("newConnsCount".into(), json!(burst.new_conns_count));
        evidence.insert("dropHits".into(), json!(burst.drop_hits));
        evidence.insert("port".into(), json!(burst.dst_port));
        evidence.insert("windowSeconds".into(), json!(input.window_secs));

        findings.push(ThreatFinding {
            kind: ThreatKind::BruteForce,
            target_id: input.target_id,
            target_name: input.target_name.clone(),
            site_id: input.site_id,
            device_id: input.device_id,
            scope_suffix: format!("{src_str}:{}", burst.dst_port),
            is_fleet_scope: false,
            severity: if rep_hit.is_some() {
                ThreatSeverity::Critical
            } else {
                ThreatSeverity::Warning
            },
            score: if rep_hit.is_some() { 0.90 } else { 0.78 },
            message: format!(
                "Rajada de força bruta na porta {} de {}: {src_str} fez {signal} tentativas em {} s.",
                burst.dst_port, input.target_name, input.window_secs
            ),
            source_ip: Some(src_str.clone()),
            dest_ip: None,
            dest_port: Some(burst.dst_port),
            proto: Some(format!("{:?}", burst.proto).to_ascii_lowercase()),
            country: burst.country.clone(),
            asn: burst.asn,
            asn_org: None,
            reputation_feed: rep_hit.map(|h| h.feed_slug),
            metric_facts,
            evidence,
            suggested_actions: build_brute_actions(input.target_id, &src_str, burst.dst_port),
            recovered: false,
            refresh_open: false,
            detected_at: now,
        });
    }

    // Listas dinâmicas RouterOS (ssh_blacklist, winbox_blacklist, nm-detect-brute).
    for hit in &input.dynamic_address_list_hits {
        let lower_list = hit.list_name.to_ascii_lowercase();
        if !lower_list.contains("brute")
            && !lower_list.contains("ssh_blacklist")
            && !lower_list.contains("winbox_blacklist")
        {
            continue;
        }
        if allowlist.is_netmonitor_origin(hit.address) {
            continue;
        }
        let subject = SuppressionSubject {
            target_id: input.target_id,
            threat_kind: Some(ThreatKind::BruteForce),
            ip: Some(hit.address),
            ..Default::default()
        };
        if is_suppressed(&subject, suppressions, now) {
            continue;
        }

        let rep_hit = reputation.lookup(hit.address);
        let src_str = hit.address.to_string();
        let port = if lower_list.contains("winbox") {
            8291
        } else {
            22
        };
        let mut metric_facts = Map::new();
        metric_facts.insert("firewallBruteAttempts".into(), json!(SYSLOG_FAIL_THRESHOLD));
        metric_facts.insert("firewallReputationHit".into(), json!(rep_hit.is_some()));

        let mut evidence = Map::new();
        evidence.insert("routerOsList".into(), json!(hit.list_name));
        evidence.insert(
            "alreadyMitigatedByRouterOsList".into(),
            json!(hit.already_blocked_by_rule),
        );

        findings.push(ThreatFinding {
            kind: ThreatKind::BruteForce,
            target_id: input.target_id,
            target_name: input.target_name.clone(),
            site_id: input.site_id,
            device_id: input.device_id,
            scope_suffix: format!("{src_str}:{port}"),
            is_fleet_scope: false,
            severity: if rep_hit.is_some() {
                ThreatSeverity::Critical
            } else {
                ThreatSeverity::Warning
            },
            score: 0.82,
            message: format!(
                "Força bruta sinalizada pela lista dinâmica '{}' do RouterOS em {}: {src_str}.",
                hit.list_name, input.target_name
            ),
            source_ip: Some(src_str.clone()),
            dest_ip: None,
            dest_port: Some(port),
            proto: Some("tcp".to_owned()),
            country: None,
            asn: None,
            asn_org: None,
            reputation_feed: rep_hit.map(|h| h.feed_slug),
            metric_facts,
            evidence,
            suggested_actions: build_brute_actions(input.target_id, &src_str, port),
            recovered: false,
            refresh_open: false,
            detected_at: now,
        });
    }

    findings
}

fn build_brute_actions(target_id: i64, src_ip: &str, port: u16) -> Vec<SuggestedAction> {
    vec![
        SuggestedAction::quick_block_ip(src_ip, QuickBlockDirection::Ingress, Some(86_400), false),
        SuggestedAction::RestrictPortToVpn {
            label: format!("Restringir porta {port} à VPN/Gerência"),
            requires_admin: true,
            target_id,
            port,
            route: format!("/firewall/rules?target={target_id}&wizard=restrict_port&port={port}"),
        },
        SuggestedAction::AddSuppression {
            label: "Ignorar esta origem".to_owned(),
            requires_admin: true,
            match_type: "ip".to_owned(),
            match_value: src_ip.to_owned(),
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn auth_ev(ip: &str, success: bool, service: &str, port: u16) -> AuthLogEvent {
        AuthLogEvent {
            success,
            src_ip: ip.parse().unwrap(),
            username: Some("admin".into()),
            service: service.into(),
            default_port: port,
        }
    }

    #[test]
    fn dispara_em_dez_falhas_e_escala_para_critico_em_sucesso_pos_rajada() {
        let mem = ThreatDetectionMemory::new();
        let rep = ReputationStore::new(true);
        let allow = NativeAllowlist::default();
        let now = Utc::now();

        for i in 0..9 {
            let t = now + chrono::Duration::seconds(i * 5);
            assert!(evaluate_auth_log(
                1,
                "gw-mk",
                Some(1),
                Some(1),
                &auth_ev("45.33.32.50", false, "winbox", 8291),
                false,
                &mem,
                &rep,
                &allow,
                &[],
                t,
            )
            .is_none());
        }
        let alert = evaluate_auth_log(
            1,
            "gw-mk",
            Some(1),
            Some(1),
            &auth_ev("45.33.32.50", false, "winbox", 8291),
            false,
            &mem,
            &rep,
            &allow,
            &[],
            now + chrono::Duration::seconds(50),
        )
        .expect("10ª falha dispara");
        assert_eq!(alert.severity, ThreatSeverity::Warning);
        assert_eq!(alert.dest_port, Some(8291));

        // Login bem-sucedido logo depois -> CRITICAL (possibleCompromise)
        let compromise = evaluate_auth_log(
            1,
            "gw-mk",
            Some(1),
            Some(1),
            &auth_ev("45.33.32.50", true, "winbox", 8291),
            false,
            &mem,
            &rep,
            &allow,
            &[],
            now + chrono::Duration::seconds(70),
        )
        .expect("comprometimento deve disparar");
        assert_eq!(compromise.severity, ThreatSeverity::Critical);
        assert_eq!(compromise.evidence["possibleCompromise"], json!(true));
    }

    #[test]
    fn gerencia_tem_limiar_triplo_e_evita_falso_positivo() {
        let mem = ThreatDetectionMemory::new();
        let rep = ReputationStore::new(true);
        let allow = NativeAllowlist::default();
        let now = Utc::now();

        for i in 0..12 {
            assert!(evaluate_auth_log(
                1,
                "srv-1",
                None,
                None,
                &auth_ev("10.8.0.5", false, "ssh", 22),
                true,
                &mem,
                &rep,
                &allow,
                &[],
                now + chrono::Duration::seconds(i),
            )
            .is_none());
        }
    }
}
