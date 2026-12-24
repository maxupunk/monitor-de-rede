//! Retenção da trilha de auditoria e das execuções de plugin.
//!
//! As duas tabelas cresciam sem teto: a purga horária cobria só as séries
//! técnicas. Aqui se prova o recorte de cada uma — o que é antigo sai, o que
//! é recente fica, e execução em andamento nunca envelhece. E os dois prazos
//! ajustáveis na tela: o histórico por hora dos monitores e os padrões de log.

use backend::app::App;

use netmonitor_core::{
    models::{
        _entities::{
            alert_rules, audit_logs, devices, monitor_results_hourly, monitors, plugin_runs,
        },
        logs::{device_logs, log_templates},
        system_settings,
    },
    routines::AreaRoutines,
};

use chrono::{Duration, Utc};
use loco_rs::testing::prelude::*;
use netmonitor_nucleo::services::{
    maintenance::{
        data_pruner,
        history_retention::{self, HistoryRetention},
    },
    syslog::{
        categorizer::{template_of, TemplateCatalog},
        parser::ParsedLog,
        queue::PendingLog,
        template_retention, LogSource, LogsDb,
    },
};
use sea_orm::{ActiveModelTrait, EntityTrait, Set};
use serde_json::json;
use serial_test::serial;

async fn auditoria(db: &sea_orm::DatabaseConnection, dias_atras: i64) -> audit_logs::Model {
    audit_logs::ActiveModel {
        action: Set("auth.login".into()),
        created_at: Set((Utc::now() - Duration::days(dias_atras)).into()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("registro de auditoria")
}

async fn execucao(
    db: &sea_orm::DatabaseConnection,
    device_id: i64,
    dias_atras: i64,
    terminada: bool,
) -> plugin_runs::Model {
    let quando = Utc::now() - Duration::days(dias_atras);
    plugin_runs::ActiveModel {
        device_id: Set(device_id),
        action: Set("backup".into()),
        origin: Set("user".into()),
        status: Set(if terminada { "success" } else { "running" }.into()),
        transcript: Set(json!([])),
        finished_at: Set(terminada.then(|| quando.into())),
        created_at: Set(quando.into()),
        updated_at: Set(quando.into()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("execução de plugin")
}

#[tokio::test]
#[serial]
async fn a_purga_respeita_a_retencao_da_auditoria_e_das_execucoes_de_plugin() {
    let boot = boot_test::<App>().await.expect("subir app de teste");
    let db = &boot.app_context.db;
    let device = devices::ActiveModel {
        name: Set("roteador".into()),
        r#type: Set("router".into()),
        is_monitored: Set(true),
        snmp_enabled: Set(false),
        status: Set("online".into()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("dispositivo");

    let auditoria_antiga = auditoria(db, data_pruner::DEFAULT_RETENTION_AUDIT_DAYS + 1).await;
    let auditoria_recente = auditoria(db, 10).await;
    let dias_plugin = data_pruner::DEFAULT_RETENTION_PLUGIN_RUNS_DAYS + 1;
    let execucao_antiga = execucao(db, device.id, dias_plugin, true).await;
    let em_andamento = execucao(db, device.id, dias_plugin, false).await;
    let execucao_recente = execucao(db, device.id, 1, true).await;

    let stats = data_pruner::prune_all(db).await.expect("purga");
    assert_eq!(stats.audit_deleted, 1);
    assert_eq!(stats.plugin_runs_deleted, 1);

    let existe_auditoria = |id| async move {
        audit_logs::Entity::find_by_id(id)
            .one(db)
            .await
            .expect("consulta")
            .is_some()
    };
    assert!(!existe_auditoria(auditoria_antiga.id).await);
    assert!(existe_auditoria(auditoria_recente.id).await);

    let existe_execucao = |id| async move {
        plugin_runs::Entity::find_by_id(id)
            .one(db)
            .await
            .expect("consulta")
            .is_some()
    };
    assert!(!existe_execucao(execucao_antiga.id).await);
    assert!(
        existe_execucao(em_andamento.id).await,
        "execução sem fim registrado nunca é purgada"
    );
    assert!(existe_execucao(execucao_recente.id).await);
}

#[tokio::test]
#[serial]
async fn o_historico_por_hora_sai_pelo_prazo_da_tela() {
    let boot = boot_test::<App>().await.expect("subir app de teste");
    let ctx = &boot.app_context;
    let db = &ctx.db;
    let monitor = monitors::ActiveModel {
        r#type: Set("ping".into()),
        name: Set("link".into()),
        configuration: Set(json!({ "host": "127.0.0.1" })),
        interval_seconds: Set(60),
        timeout_seconds: Set(5),
        retry_count: Set(0),
        enabled: Set(true),
        status: Set("unknown".into()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("monitor");
    for dias in [1, 100, 119, 121, 300] {
        let quando = Utc::now() - Duration::days(dias);
        monitor_results_hourly::ActiveModel {
            monitor_id: Set(monitor.id),
            bucket: Set(quando.into()),
            total_checks: Set(60),
            up_checks: Set(60),
            down_checks: Set(0),
            unknown_checks: Set(0),
            first_started_at: Set(quando.into()),
            last_finished_at: Set(quando.into()),
            created_at: Set(quando.into()),
            updated_at: Set(quando.into()),
            ..Default::default()
        }
        .insert(db)
        .await
        .expect("hora");
    }
    let restam = || async {
        monitor_results_hourly::Entity::find()
            .all(db)
            .await
            .expect("consulta")
            .len()
    };
    // Pelo registro de verdade: a retenção precisa estar montada na central.
    let routines = AreaRoutines::from_context(ctx);

    data_pruner::prune_areas(db, &routines).await;
    assert_eq!(restam().await, 5, "na carência nada sai");
    encerra_carencia(db).await;
    data_pruner::prune_areas(db, &routines).await;
    assert_eq!(restam().await, 3, "saem só as de mais de 120 dias");

    history_retention::save(
        db,
        HistoryRetention {
            monitor_hourly_days: 90,
            ..HistoryRetention::default()
        },
    )
    .await
    .expect("novo prazo");
    data_pruner::prune_areas(db, &routines).await;
    assert_eq!(restam().await, 1, "o prazo da tela vale na purga seguinte");
}

/// Como se esta versão rodasse há mais de uma semana.
async fn encerra_carencia(db: &sea_orm::DatabaseConnection) {
    let since = Utc::now() - Duration::days(history_retention::GRACE_DAYS + 1);
    system_settings::Model::set(
        db,
        history_retention::GRACE_KEY,
        Some(json!({ "since": since }).to_string()),
    )
    .await
    .expect("carência");
}

async fn padrao(
    logs: &sea_orm::DatabaseConnection,
    mensagem: &str,
    confirmado: Option<&str>,
) -> i64 {
    let (template, hash) = template_of(mensagem);
    log_templates::ActiveModel {
        template_hash: Set(hash),
        template: Set(template),
        example: Set(mensagem.into()),
        category: Set(Some("hardware".into())),
        user_category: Set(confirmado.map(Into::into)),
        first_seen_at: Set((Utc::now() - Duration::days(400)).into()),
        ..Default::default()
    }
    .insert(logs)
    .await
    .expect("padrão");
    hash
}

#[tokio::test]
#[serial]
async fn padrao_de_log_calado_sai_e_o_que_alguem_usa_fica() {
    let boot = boot_test::<App>().await.expect("subir app de teste");
    let db = &boot.app_context.db;
    let logs = LogsDb::from_context(&boot.app_context).expect("banco de logs");
    let logs = logs.connection();

    let calado = padrao(logs, "fan stopped spinning", None).await;
    let ativo = padrao(logs, "ether3 link down", None).await;
    let confirmado = padrao(logs, "voltage out of range", Some("hardware")).await;
    let com_regra = padrao(logs, "login failure for user admin", None).await;
    alert_rules::ActiveModel {
        name: Set("Falha de login".into()),
        r#type: Set("log_pattern".into()),
        condition: Set(json!({
            "field": "logMatchCount", "operator": "gte", "value": 1,
            "pattern": "(?i)LOGIN failure"
        })),
        severity: Set("warning".into()),
        // Desligada: religar não pode depender de o padrão ter sobrevivido.
        enabled: Set(false),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("regra");

    // De cinco em cinco dias: nenhuma pausa passa da guarda das linhas (7
    // dias), o que faria a purga recomeçar a contagem.
    let inicio = Utc::now();
    let (catalogo, mut fila) = TemplateCatalog::create();
    let linha = PendingLog {
        device_id: None,
        source_ip: "10.0.0.1".into(),
        received_at: inicio,
        parsed: ParsedLog {
            message: "fan stopped spinning".into(),
            ..ParsedLog::default()
        },
        source: LogSource::Syslog,
    };
    catalogo.observe(calado, "fan stopped spinning", &linha);
    assert!(fila.try_recv().is_ok(), "inédito vai para a fila");
    catalogo.observe(calado, "fan stopped spinning", &linha);
    assert!(fila.try_recv().is_err(), "já visto não repete");
    let mut apagados = 0;
    for dia in (0..=125).step_by(5) {
        let agora = inicio + Duration::days(dia);
        device_logs::ActiveModel {
            source_ip: Set("10.0.0.1".into()),
            received_at: Set(agora.into()),
            message: Set("ether3 link down".into()),
            template_hash: Set(Some(ativo)),
            ..Default::default()
        }
        .insert(logs)
        .await
        .expect("linha");
        apagados += template_retention::prune(db, logs, Some(&catalogo), agora)
            .await
            .expect("purga");
        if dia <= 120 {
            assert_eq!(apagados, 0, "dia {dia}: ainda no prazo");
        }
    }
    assert_eq!(apagados, 1);
    catalogo.observe(calado, "fan stopped spinning", &linha);
    assert!(
        fila.try_recv().is_ok(),
        "apagado que volta é gravado de novo"
    );

    let mut restantes: Vec<i64> = log_templates::Entity::find()
        .all(logs)
        .await
        .expect("padrões")
        .into_iter()
        .map(|row| row.template_hash)
        .collect();
    restantes.sort_unstable();
    let mut esperados = vec![ativo, confirmado, com_regra];
    esperados.sort_unstable();
    assert_eq!(restantes, esperados);
    assert!(!restantes.contains(&calado));
}
