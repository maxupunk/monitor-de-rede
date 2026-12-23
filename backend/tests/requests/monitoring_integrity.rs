//! Integridade do monitoramento: o agendador não deixa ninguém para trás, o
//! estado gravado é o do alvo (e não o do probe, da central ou do relógio) e a
//! edição do monitor vale na hora.

use backend::{app::App, tasks::scheduler_run};
use chrono::{DateTime, Duration, Utc};
use loco_rs::{app::AppContext, testing::prelude::*};
use netmonitor_core::{
    models::{
        _entities::{alert_events, probe_tasks},
        devices, monitor_results, monitor_results_hourly, monitors, probes,
    },
    monitoring::device_status,
    routines::cadence::is_due,
};
use netmonitor_nucleo::services::{
    monitoring::{
        contracts::{CheckMetric, CheckResult, MonitorStatus},
        result_processor::process_result,
        rollup,
    },
    shared::crypto::sha256_hex,
};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, Set};
use serde_json::{json, Value};
use serial_test::serial;
use tokio::net::TcpListener;

use super::prepare_data;

fn json_of(text: &str) -> Value {
    serde_json::from_str(text).expect("resposta JSON")
}

/// Um monitor habilitado e nunca agendado, com o tipo e o alvo pedidos.
fn novo_monitor(kind: &str, configuration: Value) -> monitors::ActiveModel {
    monitors::ActiveModel {
        r#type: Set(kind.into()),
        name: Set(format!("{kind} de teste")),
        configuration: Set(configuration),
        interval_seconds: Set(60),
        timeout_seconds: Set(5),
        retry_count: Set(0),
        enabled: Set(true),
        status: Set("unknown".into()),
        ..Default::default()
    }
}

async fn dispositivo(ctx: &AppContext, status: &str) -> devices::Model {
    devices::ActiveModel {
        name: Set("equipamento".into()),
        r#type: Set("router".into()),
        is_monitored: Set(true),
        snmp_enabled: Set(false),
        snmp_poll_interval_seconds: Set(60),
        status: Set(status.into()),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .expect("dispositivo")
}

async fn probe(ctx: &AppContext, token: &str, seen_at: DateTime<Utc>) -> i64 {
    probes::ActiveModel {
        name: Set(format!("probe {token}")),
        token_hash: Set(sha256_hex(token)),
        status: Set("online".into()),
        last_seen_at: Set(Some(seen_at.into())),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .expect("probe")
    .id
}

async fn recarregar(ctx: &AppContext, id: i64) -> monitors::Model {
    monitors::Entity::find_by_id(id)
        .one(&ctx.db)
        .await
        .expect("consulta")
        .expect("monitor")
}

async fn status_do_dispositivo(ctx: &AppContext, id: i64) -> String {
    devices::Entity::find_by_id(id)
        .one(&ctx.db)
        .await
        .expect("consulta")
        .expect("dispositivo")
        .status
}

async fn resultados(ctx: &AppContext, monitor_id: i64) -> Vec<monitor_results::Model> {
    monitor_results::Entity::find()
        .filter(monitor_results::Column::MonitorId.eq(monitor_id))
        .all(&ctx.db)
        .await
        .expect("resultados")
}

fn medida(status: MonitorStatus, at: DateTime<Utc>, latency: f64) -> CheckResult {
    CheckResult {
        success: status == MonitorStatus::Up,
        status,
        started_at: at,
        finished_at: at,
        duration_ms: 1,
        message: None,
        metrics: vec![CheckMetric {
            name: "latency".into(),
            value: latency,
            unit: "ms".into(),
        }],
        data: json!({}),
    }
}

fn payload_do_probe(monitor_id: i64, task_id: &str, status: &str, at: DateTime<Utc>) -> Value {
    json!({
        "monitorId": monitor_id,
        "taskId": task_id,
        "result": {
            "success": status == "up", "status": status,
            "startedAt": at.to_rfc3339(), "finishedAt": at.to_rfc3339(),
            "durationMs": 0, "message": status,
            "metrics": [{ "name": "latency", "value": 5.0, "unit": "ms" }], "data": {}
        }
    })
}

/// Porta local que aceita conexões e nunca responde.
async fn porta_muda() -> (TcpListener, u16) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("porta");
    let port = listener.local_addr().expect("endereço").port();
    (listener, port)
}

// --- Agendador --------------------------------------------------------------

#[tokio::test]
#[serial]
async fn um_ciclo_executa_todos_os_vencidos_e_nao_so_o_primeiro_lote() {
    request_with_config::<App, _, _>(RequestConfig::default(), |_request, ctx| async move {
        let (_listener, port) = porta_muda().await;
        for _ in 0..70 {
            novo_monitor("tcp", json!({ "host": "127.0.0.1", "port": port }))
                .insert(&ctx.db)
                .await
                .expect("monitor");
        }

        scheduler_run::run_cycle(&ctx).await.expect("ciclo");

        let nunca_rodaram = monitors::Entity::find()
            .filter(monitors::Column::LastRunAt.is_null())
            .filter(monitors::Column::Type.eq("tcp"))
            .count(&ctx.db)
            .await
            .expect("contagem");
        assert_eq!(nunca_rodaram, 0);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn um_alvo_lento_nao_segura_os_outros_monitores() {
    request_with_config::<App, _, _>(RequestConfig::default(), |_request, ctx| async move {
        let (_muda, muda) = porta_muda().await;
        let (_aberta, aberta) = porta_muda().await;
        // Sem resposta: gasta o tempo limite inteiro (10 s).
        novo_monitor(
            "http",
            json!({ "url": format!("http://127.0.0.1:{muda}/") }),
        )
        .insert(&ctx.db)
        .await
        .expect("lento");
        let mut rapido = novo_monitor("tcp", json!({ "host": "127.0.0.1", "port": aberta }));
        rapido.interval_seconds = Set(1);
        let rapido = rapido.insert(&ctx.db).await.expect("rápido");

        scheduler_run::run_forever(
            &ctx,
            1,
            tokio::time::sleep(std::time::Duration::from_secs(6)),
        )
        .await;

        let rodadas = resultados(&ctx, rapido.id).await.len();
        assert!(
            rodadas >= 3,
            "o monitor de 1 s rodou {rodadas} vez(es) em 6 s"
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn relogio_que_voltou_nao_deixa_o_monitor_parado() {
    request_with_config::<App, _, _>(RequestConfig::default(), |_request, ctx| async move {
        let (_aberta, porta) = porta_muda().await;
        let mut monitor = novo_monitor("tcp", json!({ "host": "127.0.0.1", "port": porta }));
        // Agendado com o relógio um dia adiantado, que depois foi corrigido.
        monitor.next_run_at = Set(Some((Utc::now() + Duration::days(1)).into()));
        monitor.last_run_at = Set(Some((Utc::now() + Duration::days(1)).into()));
        let monitor = monitor.insert(&ctx.db).await.expect("monitor");

        scheduler_run::run_forever(
            &ctx,
            1,
            tokio::time::sleep(std::time::Duration::from_secs(3)),
        )
        .await;

        let depois = recarregar(&ctx, monitor.id).await;
        assert_eq!(depois.status, "up", "o estado precisa voltar a andar");
        assert!(depois.next_run_at.expect("agendado") < Utc::now() + Duration::minutes(2));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_purga_so_apaga_o_que_o_rollup_ja_agregou() {
    request_with_config::<App, _, _>(RequestConfig::default(), |_request, ctx| async move {
        let mut monitor = novo_monitor("ping", json!({ "host": "127.0.0.1" }));
        monitor.enabled = Set(false);
        let monitor = monitor.insert(&ctx.db).await.expect("monitor");
        // Bruto de antes de uma longa parada, já fora da retenção.
        let antigo = Utc::now() - Duration::days(40);
        monitor_results::ActiveModel {
            monitor_id: Set(monitor.id),
            status: Set("up".into()),
            started_at: Set(antigo.into()),
            finished_at: Set(antigo.into()),
            duration_ms: Set(1),
            latency_ms: Set(Some(7.0)),
            created_at: Set(antigo.into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .expect("bruto");
        // A cadência é do processo e outro teste pode tê-la reservado: reservar
        // "daqui a duas horas, há duas horas" deixa as duas rotinas vencidas.
        for rotina in ["data_pruner", "monitor_rollup"] {
            is_due(rotina, -7_200, Utc::now() + Duration::hours(2));
        }

        scheduler_run::run_cycle(&ctx).await.expect("ciclo");

        assert!(
            resultados(&ctx, monitor.id).await.is_empty(),
            "bruto purgado"
        );
        let agregados = monitor_results_hourly::Entity::find()
            .filter(monitor_results_hourly::Column::MonitorId.eq(monitor.id))
            .all(&ctx.db)
            .await
            .expect("agregados");
        assert_eq!(agregados.len(), 1, "a hora não pode sumir sem agregação");
    })
    .await;
}

// --- Resultado e estado -----------------------------------------------------

#[tokio::test]
#[serial]
async fn resultado_em_voo_de_monitor_pausado_nao_abre_alerta_nem_derruba_o_dispositivo() {
    request_with_config::<App, _, _>(RequestConfig::default(), |_request, ctx| async move {
        let device = dispositivo(&ctx, "online").await;
        let mut monitor = novo_monitor("ping", json!({ "host": "127.0.0.1" }));
        monitor.device_id = Set(Some(device.id));
        monitor.enabled = Set(false);
        let monitor = monitor.insert(&ctx.db).await.expect("monitor");

        process_result(
            &ctx,
            monitor.id,
            &medida(MonitorStatus::Down, Utc::now(), 0.0),
            None,
        )
        .await
        .expect("resultado");

        assert_eq!(status_do_dispositivo(&ctx, device.id).await, "online");
        assert_eq!(
            alert_events::Entity::find().count(&ctx.db).await.unwrap(),
            0
        );
        assert_eq!(
            resultados(&ctx, monitor.id).await.len(),
            1,
            "histórico fica"
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn queda_nao_grava_latencia_nem_entra_na_media() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let session = prepare_data::init_user_login(&request, &ctx).await;
        let (header, value) = prepare_data::auth_header(&session.token);
        request.add_header(header, value);
        let monitor = novo_monitor("ping", json!({ "host": "127.0.0.1" }))
            .insert(&ctx.db)
            .await
            .expect("monitor");
        let hora = rollup::truncate_to_hour(Utc::now()) - Duration::hours(2);
        for (minuto, status, latency) in [
            (1, MonitorStatus::Up, 20.0),
            (2, MonitorStatus::Down, 0.0),
            (3, MonitorStatus::Warning, 40.0),
        ] {
            process_result(
                &ctx,
                monitor.id,
                &medida(status, hora + Duration::minutes(minuto), latency),
                None,
            )
            .await
            .expect("resultado");
        }
        let caido = resultados(&ctx, monitor.id)
            .await
            .into_iter()
            .find(|row| row.status == "down")
            .expect("queda");
        assert_eq!(
            caido.latency_ms, None,
            "quem não respondeu não tem latência"
        );

        // O histórico de antes da correção tem o zero gravado.
        let mut antigo: monitor_results::ActiveModel = caido.into();
        antigo.latency_ms = Set(Some(0.0));
        antigo.update(&ctx.db).await.expect("histórico antigo");

        let uptime = json_of(
            &request
                .get(&format!("/api/monitors/{}/uptime", monitor.id))
                .await
                .text(),
        );
        assert_eq!(uptime["avgLatencyMs"], 30.0);

        rollup::rollup_monitor_results(&ctx.db, Utc::now())
            .await
            .expect("rollup");
        let agregado = monitor_results_hourly::Entity::find()
            .one(&ctx.db)
            .await
            .unwrap()
            .expect("bucket");
        assert_eq!(agregado.avg_latency_ms, Some(30.0));
        assert_eq!(agregado.min_latency_ms, Some(20.0));

        // O detalhe do monitor e o `/uptime` dizem a mesma disponibilidade: o
        // degradado não é queda.
        let detalhe = json_of(
            &request
                .get(&format!("/api/monitors/{}", monitor.id))
                .await
                .text(),
        );
        assert_eq!(uptime["uptimePercentage"], 50.0);
        assert_eq!(detalhe["stats"]["uptimePercentage"], 50.0);
        assert_eq!(detalhe["stats"]["minLatency"], 20.0);
    })
    .await;
}

// --- Probe ------------------------------------------------------------------

#[tokio::test]
#[serial]
async fn relogio_errado_do_probe_nao_trava_nem_ignora_o_estado() {
    request_with_config::<App, _, _>(RequestConfig::default(), |request, ctx| async move {
        let probe_id = probe(&ctx, "relogio", Utc::now()).await;
        let mut monitor = novo_monitor("ping", json!({ "host": "127.0.0.1" }));
        monitor.probe_id = Set(Some(probe_id));
        monitor.last_run_at = Set(Some((Utc::now() - Duration::seconds(60)).into()));
        let monitor = monitor.insert(&ctx.db).await.expect("monitor");

        // Uma hora adiantado e, depois do acerto do NTP, uma hora atrasado.
        for (desvio, status) in [(1_i64, "up"), (-1, "down")] {
            let agora = Utc::now();
            let tarefa = format!("task-{}-{}", monitor.id, agora.timestamp_millis());
            let resposta = request
                .post("/api/probes/results")
                .add_header("x-probe-token", "relogio")
                .json(&json!({ "results": [payload_do_probe(
                    monitor.id, &tarefa, status, agora + Duration::hours(desvio)
                )] }))
                .await;
            assert_eq!(resposta.status_code(), 200);
            let atual = recarregar(&ctx, monitor.id).await;
            assert_eq!(atual.status, status, "desvio de {desvio} h");
            assert!(atual.last_run_at.expect("execução") <= Utc::now());
        }
    })
    .await;
}

#[tokio::test]
#[serial]
async fn um_item_invalido_nao_descarta_o_lote_e_o_reenvio_nao_duplica() {
    request_with_config::<App, _, _>(RequestConfig::default(), |request, ctx| async move {
        let probe_id = probe(&ctx, "lote", Utc::now()).await;
        let mut monitor = novo_monitor("ping", json!({ "host": "127.0.0.1" }));
        monitor.probe_id = Set(Some(probe_id));
        let monitor = monitor.insert(&ctx.db).await.expect("monitor");
        let bom = payload_do_probe(
            monitor.id,
            "task-1-1",
            "up",
            Utc::now() - Duration::minutes(5),
        );
        for _ in 0..2 {
            let resposta = request
                .post("/api/probes/results")
                .add_header("x-probe-token", "lote")
                .json(&json!({ "results": [
                    { "monitorId": monitor.id, "result": {} }, bom
                ] }))
                .await;
            assert_eq!(resposta.status_code(), 200);
        }
        assert_eq!(resultados(&ctx, monitor.id).await.len(), 1);

        // Corpo ilegível não é "nada a processar": o agente guarda e reenvia.
        let ilegivel = request
            .post("/api/probes/results")
            .add_header("x-probe-token", "lote")
            .text("{\"results\": [")
            .await;
        assert_eq!(ilegivel.status_code(), 400);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn probe_que_nao_conseguiu_medir_nao_derruba_o_alvo() {
    request_with_config::<App, _, _>(RequestConfig::default(), |request, ctx| async move {
        let probe_id = probe(&ctx, "sem-icmp", Utc::now()).await;
        let mut monitor = novo_monitor("ping", json!({ "host": "127.0.0.1" }));
        monitor.probe_id = Set(Some(probe_id));
        let monitor = monitor.insert(&ctx.db).await.expect("monitor");
        // O que os agentes já instalados mandam quando falta o socket ICMP.
        let mut item = payload_do_probe(monitor.id, "task-1-1", "down", Utc::now());
        item["result"]["message"] = json!("Falha na execução pelo probe: sem socket ICMP");

        request
            .post("/api/probes/results")
            .add_header("x-probe-token", "sem-icmp")
            .json(&json!({ "results": [item] }))
            .await
            .assert_status_ok();

        assert_eq!(recarregar(&ctx, monitor.id).await.status, "unknown");
        assert_eq!(
            alert_events::Entity::find().count(&ctx.db).await.unwrap(),
            0
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn testar_agora_de_monitor_remoto_vai_ao_probe_e_nao_mede_da_central() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let session = prepare_data::init_user_login(&request, &ctx).await;
        let (header, value) = prepare_data::auth_header(&session.token);
        request.add_header(header, value);
        let probe_id = probe(&ctx, "remoto", Utc::now()).await;
        // Fechada na central; só o probe sabe se responde do lado dele.
        let mut monitor = novo_monitor("tcp", json!({ "host": "127.0.0.1", "port": 9 }));
        monitor.probe_id = Set(Some(probe_id));
        let monitor = monitor.insert(&ctx.db).await.expect("monitor");

        let resposta = request
            .post(&format!("/api/monitors/{}/run", monitor.id))
            .await;
        assert_eq!(resposta.status_code(), 200);
        assert_eq!(json_of(&resposta.text())["result"]["status"], "unknown");

        assert_eq!(probe_tasks::Entity::find().count(&ctx.db).await.unwrap(), 1);
        assert!(resultados(&ctx, monitor.id).await.is_empty());
        assert_eq!(recarregar(&ctx, monitor.id).await.status, "unknown");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn recursos_do_host_remoto_nao_sao_medidos_na_central() {
    request_with_config::<App, _, _>(RequestConfig::default(), |_request, ctx| async move {
        let probe_id = probe(&ctx, "morto", Utc::now() - Duration::hours(1)).await;
        let mut monitor = novo_monitor("host_resources", json!({}));
        monitor.probe_id = Set(Some(probe_id));
        let monitor = monitor.insert(&ctx.db).await.expect("monitor");

        scheduler_run::run_cycle(&ctx).await.expect("ciclo");

        let gravados = resultados(&ctx, monitor.id).await;
        assert_eq!(gravados.len(), 1);
        assert_eq!(gravados[0].status, "unknown");
        assert_eq!(
            gravados[0].data.as_ref().expect("dados")["reason"],
            "probe_offline"
        );
    })
    .await;
}

// --- Edição -----------------------------------------------------------------

#[tokio::test]
#[serial]
async fn editar_o_monitor_vale_na_hora() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let session = prepare_data::init_user_login(&request, &ctx).await;
        let (header, value) = prepare_data::auth_header(&session.token);
        request.add_header(header, value);
        let probe_id = probe(&ctx, "edicao", Utc::now()).await;
        let device = dispositivo(&ctx, "offline").await;
        let mut monitor = novo_monitor("tcp", json!({ "host": "127.0.0.1", "port": 9 }));
        monitor.probe_id = Set(Some(probe_id));
        monitor.device_id = Set(Some(device.id));
        monitor.interval_seconds = Set(3_600);
        monitor.status = Set("down".into());
        monitor.next_run_at = Set(Some((Utc::now() + Duration::hours(1)).into()));
        let monitor = monitor.insert(&ctx.db).await.expect("monitor");
        let url = format!("/api/monitors/{}", monitor.id);

        // Só o nome: nada do agendamento nem do vínculo muda.
        assert_eq!(
            request
                .put(&url)
                .json(&json!({ "name": "novo nome" }))
                .await
                .status_code(),
            200
        );
        let depois = recarregar(&ctx, monitor.id).await;
        assert_eq!(depois.probe_id, Some(probe_id));
        assert_eq!(depois.next_run_at, monitor.next_run_at);

        // Alvo e intervalo novos: o próximo ciclo já mede.
        let resposta = request
            .put(&url)
            .json(&json!({ "target": "127.0.0.2", "intervalSeconds": 30 }))
            .await;
        assert_eq!(resposta.status_code(), 200);
        let depois = recarregar(&ctx, monitor.id).await;
        assert_eq!(depois.configuration["host"], "127.0.0.2");
        assert!(depois
            .next_run_at
            .is_none_or(|next| next <= Utc::now() + Duration::seconds(30)));

        // `null` explícito desvincula, e o dispositivo deixa de carregar a
        // queda de um monitor que não é mais dele.
        let resposta = request
            .put(&url)
            .json(&json!({ "probeId": null, "deviceId": null }))
            .await;
        assert_eq!(resposta.status_code(), 200);
        let depois = recarregar(&ctx, monitor.id).await;
        assert_eq!((depois.probe_id, depois.device_id), (None, None));
        assert_eq!(status_do_dispositivo(&ctx, device.id).await, "unknown");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn pausar_ou_excluir_o_monitor_recalcula_o_dispositivo() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let session = prepare_data::init_user_login(&request, &ctx).await;
        let (header, value) = prepare_data::auth_header(&session.token);
        request.add_header(header, value);
        let device = dispositivo(&ctx, "warning").await;
        let mut ids = Vec::new();
        for status in ["down", "up"] {
            let mut monitor = novo_monitor("tcp", json!({ "host": "127.0.0.1", "port": 9 }));
            monitor.device_id = Set(Some(device.id));
            monitor.status = Set(status.into());
            ids.push(monitor.insert(&ctx.db).await.expect("monitor").id);
        }

        request
            .delete(&format!("/api/monitors/{}", ids[0]))
            .await
            .assert_status(axum::http::StatusCode::NO_CONTENT);
        assert_eq!(status_do_dispositivo(&ctx, device.id).await, "online");

        // Pausado o último, ninguém mais mede: dizer "online" seria inventar.
        request
            .put(&format!("/api/monitors/{}", ids[1]))
            .json(&json!({ "enabled": false }))
            .await
            .assert_status_ok();
        assert_eq!(status_do_dispositivo(&ctx, device.id).await, "unknown");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn o_status_do_dispositivo_sai_dos_monitores_e_nao_da_linha_lida_antes() {
    request_with_config::<App, _, _>(RequestConfig::default(), |_request, ctx| async move {
        // Linha lida quando o dispositivo ainda estava online.
        let antiga = dispositivo(&ctx, "online").await;
        let mut atual: devices::ActiveModel = antiga.clone().into();
        atual.status = Set("offline".into());
        atual.update(&ctx.db).await.expect("outra checagem");
        let mut monitor = novo_monitor("tcp", json!({ "host": "127.0.0.1", "port": 9 }));
        monitor.device_id = Set(Some(antiga.id));
        monitor.insert(&ctx.db).await.expect("sem conclusão");

        device_status::refresh_from_monitors(&ctx, &antiga, None, None)
            .await
            .expect("recalcula");

        // Só há observação inconclusiva: o estado mais novo é preservado.
        assert_eq!(status_do_dispositivo(&ctx, antiga.id).await, "offline");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn tipos_sem_verificador_sao_recusados_na_criacao() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let session = prepare_data::init_user_login(&request, &ctx).await;
        let (header, value) = prepare_data::auth_header(&session.token);
        request.add_header(header, value);
        for kind in ["ssl", "port_scan"] {
            let resposta = request
                .post("/api/monitors")
                .json(&json!({ "name": "x", "type": kind, "target": "127.0.0.1" }))
                .await;
            assert_eq!(resposta.status_code(), 422, "{kind}");
        }
        // O que já existe continua editável e pausável.
        let antigo = novo_monitor("ssl", json!({ "host": "127.0.0.1" }))
            .insert(&ctx.db)
            .await
            .expect("monitor");
        request
            .put(&format!("/api/monitors/{}", antigo.id))
            .json(&json!({ "type": "ssl", "enabled": false }))
            .await
            .assert_status_ok();
    })
    .await;
}

#[tokio::test]
#[serial]
async fn testar_o_probe_diz_se_ele_esta_respondendo() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let session = prepare_data::init_user_login(&request, &ctx).await;
        let (header, value) = prepare_data::auth_header(&session.token);
        request.add_header(header, value);
        let vivo = probe(&ctx, "vivo", Utc::now()).await;
        let morto = probe(&ctx, "calado", Utc::now() - Duration::hours(1)).await;
        for (id, esperado) in [(vivo, true), (morto, false)] {
            let corpo = json_of(&request.post(&format!("/api/probes/{id}/test")).await.text());
            assert_eq!(corpo["alive"], esperado);
            assert!(corpo["message"].is_string());
        }
    })
    .await;
}

#[tokio::test]
#[serial]
async fn o_mapa_de_calor_de_um_dia_traz_o_dia_inteiro_no_horario_local() {
    use chrono::{Local, TimeZone, Timelike};
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let session = prepare_data::init_user_login(&request, &ctx).await;
        let (header, value) = prepare_data::auth_header(&session.token);
        request.add_header(header, value);
        let monitor = novo_monitor("ping", json!({ "host": "127.0.0.1" }))
            .insert(&ctx.db)
            .await
            .expect("monitor");
        // A primeira hora do dia do operador.
        let agora = Local::now();
        let inicio = Local
            .from_local_datetime(&agora.date_naive().and_hms_opt(0, 0, 0).unwrap())
            .earliest()
            .expect("meia-noite");
        process_result(
            &ctx,
            monitor.id,
            &medida(MonitorStatus::Up, inicio.with_timezone(&Utc), 9.0),
            None,
        )
        .await
        .expect("resultado");

        let mapa = json_of(
            &request
                .get(&format!(
                    "/api/monitors/hourly-heatmap?monitorId={}&days=1",
                    monitor.id
                ))
                .await
                .text(),
        );
        assert_eq!(mapa["totalChecks"], 1);
        assert_eq!(mapa["matrix"].as_array().unwrap().len(), 24);
        assert_eq!(mapa["peakHour"], inicio.hour());
        assert_eq!(mapa["startDate"], agora.format("%Y-%m-%d").to_string());
    })
    .await;
}
