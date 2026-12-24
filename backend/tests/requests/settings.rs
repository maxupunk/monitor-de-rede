//! Preferências globais — e a prova de que cada uma **muda o comportamento**.
//!
//! Um teste que só gravasse e relesse o valor não pegaria a regressão que
//! importa aqui: a tela existia há tempos gravando nada, e gravar sem consumir
//! seria o mesmo engano com uma camada a mais. Por isso cada preferência é
//! verificada no seu ponto de consumo, não no seu ponto de gravação.

use backend::app::App;
use loco_rs::testing::prelude::*;
use serial_test::serial;

use super::prepare_data;

async fn autenticado(request: &mut loco_rs::TestServer, ctx: &loco_rs::app::AppContext) {
    let session = prepare_data::init_user_login(request, ctx).await;
    let (header, value) = prepare_data::auth_header(&session.token);
    request.add_header(header, value);
}

async fn grava(request: &loco_rs::TestServer, corpo: serde_json::Value) -> String {
    let resposta = request.put("/api/settings").json(&corpo).await;
    assert_eq!(resposta.status_code(), 200, "{}", resposta.text());
    resposta.text()
}

#[tokio::test]
#[serial]
async fn sem_nada_gravado_a_api_devolve_os_padroes_antigos() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        autenticado(&mut request, &ctx).await;

        let resposta = request.get("/api/settings").await;
        assert_eq!(resposta.status_code(), 200, "{}", resposta.text());
        let corpo: serde_json::Value = serde_json::from_str(&resposta.text()).unwrap();

        assert_eq!(corpo["defaultPingIntervalSeconds"], 60);
        assert!(
            corpo.get("defaultSnmpCommunity").is_none(),
            "a credencial SNMP padrão é um perfil, não preferência"
        );
        assert_eq!(corpo["autoDiscoveryEnabled"], true);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn o_intervalo_padrao_governa_o_monitor_novo_sem_intervalo_proprio() {
    // O ponto de consumo. Sem esta asserção, a preferência seria só um número
    // guardado num JSON.
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        autenticado(&mut request, &ctx).await;

        grava(
            &request,
            serde_json::json!({
                "defaultPingIntervalSeconds": 300,
                "autoDiscoveryEnabled": true
            }),
        )
        .await;

        let criado = request
            .post("/api/monitors")
            .json(&serde_json::json!({
                "name": "Ping sem intervalo", "type": "ping",
                "configuration": { "host": "127.0.0.1" }
            }))
            .await;
        assert_eq!(criado.status_code(), 201, "{}", criado.text());
        let corpo: serde_json::Value = serde_json::from_str(&criado.text()).unwrap();
        assert_eq!(
            corpo["intervalSeconds"], 300,
            "a preferência não foi aplicada"
        );

        // E o intervalo declarado continua vencendo a preferência.
        let explicito = request
            .post("/api/monitors")
            .json(&serde_json::json!({
                "name": "Ping com intervalo", "type": "ping", "intervalSeconds": 30,
                "configuration": { "host": "127.0.0.1" }
            }))
            .await;
        let corpo: serde_json::Value = serde_json::from_str(&explicito.text()).unwrap();
        assert_eq!(corpo["intervalSeconds"], 30);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_trava_de_descoberta_impede_o_enfileiramento_sem_apagar_a_rede() {
    use netmonitor_network::discovery::queue::schedule_due_networks;

    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        autenticado(&mut request, &ctx).await;

        let site = request
            .post("/api/sites")
            .json(&serde_json::json!({ "name": "Matriz" }))
            .await;
        let site: serde_json::Value = serde_json::from_str(&site.text()).unwrap();
        let rede = request
            .post("/api/networks")
            .json(&serde_json::json!({
                "name": "LAN", "cidr": "192.168.50.0/30", "scanEnabled": true,
                "siteId": site["id"].as_i64().unwrap()
            }))
            .await;
        assert_eq!(rede.status_code(), 201, "{}", rede.text());

        grava(
            &request,
            serde_json::json!({
                "defaultPingIntervalSeconds": 60,
                "autoDiscoveryEnabled": false
            }),
        )
        .await;

        let enfileiradas = schedule_due_networks(&ctx.db).await.expect("agendar");
        assert_eq!(enfileiradas, 0, "a trava global não segurou o agendamento");

        // Religar devolve o parque ao que era, sem reconfigurar rede por rede:
        // o `scan_enabled` de cada uma continuou intacto.
        grava(
            &request,
            serde_json::json!({
                "defaultPingIntervalSeconds": 60,
                "autoDiscoveryEnabled": true
            }),
        )
        .await;
        let enfileiradas = schedule_due_networks(&ctx.db).await.expect("agendar");
        assert_eq!(enfileiradas, 1, "religar precisava voltar a enfileirar");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn valores_invalidos_sao_recusados_com_mensagem_em_portugues() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        autenticado(&mut request, &ctx).await;

        let curto = request
            .put("/api/settings")
            .json(&serde_json::json!({
                "defaultPingIntervalSeconds": 1,
                "autoDiscoveryEnabled": true
            }))
            .await;
        assert_eq!(curto.status_code(), 422, "{}", curto.text());
        assert!(
            curto.text().contains("intervalo padrão"),
            "{}",
            curto.text()
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_rota_exige_sessao() {
    request_with_config::<App, _, _>(RequestConfig::default(), |request, _ctx| async move {
        assert_eq!(request.get("/api/settings").await.status_code(), 401);
        assert_eq!(
            request.get("/api/settings/onboarding").await.status_code(),
            401
        );
        assert_eq!(
            request
                .post("/api/settings/onboarding/complete")
                .await
                .status_code(),
            401
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn database_size_retorna_tamanho_tipo_e_datas_do_banco() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        autenticado(&mut request, &ctx).await;

        let resposta = request.get("/api/settings/database-size").await;
        assert_eq!(resposta.status_code(), 200, "{}", resposta.text());
        let corpo: serde_json::Value = serde_json::from_str(&resposta.text()).unwrap();

        assert!(corpo["sizeBytes"].as_i64().is_some_and(|v| v > 0));
        // A suíte roda nos dois bancos (`DATABASE_URL` aponta o PostgreSQL).
        let esperado = match sea_orm::ConnectionTrait::get_database_backend(&ctx.db) {
            sea_orm::DatabaseBackend::Postgres => "postgres",
            _ => "sqlite",
        };
        assert_eq!(corpo["dbType"], esperado);
        assert!(corpo["earliestRecord"].is_null());
        assert!(corpo["latestRecord"].is_null());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn database_usage_lista_as_tabelas_com_nome_area_e_linhas() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        autenticado(&mut request, &ctx).await;

        let resposta = request.get("/api/settings/database-usage").await;
        assert_eq!(resposta.status_code(), 200, "{}", resposta.text());
        let corpo: serde_json::Value = serde_json::from_str(&resposta.text()).unwrap();

        let principal = &corpo["databases"][0];
        assert_eq!(principal["kind"], "main");
        assert!(principal["sizeBytes"].as_i64().is_some_and(|v| v > 0));
        assert!(corpo["totalBytes"].as_i64() >= principal["sizeBytes"].as_i64());
        let tabelas = principal["tables"].as_array().expect("tabelas");
        let usuarios = tabelas
            .iter()
            .find(|t| t["table"] == "users")
            .expect("users listada");
        assert_eq!(usuarios["label"], "Usuários");
        assert_eq!(usuarios["area"], "core");
        assert!(usuarios["rows"].as_i64().is_some_and(|v| v >= 1));
        // A área vem do registro da área dona da tabela (ADR 017).
        let peers = tabelas
            .iter()
            .find(|t| t["table"] == "vpn_peers")
            .expect("vpn_peers listada");
        assert_eq!(peers["area"], "vpn");
        // Do maior para o menor, quando o banco informa o tamanho.
        if principal["detailAvailable"] == true {
            let tamanhos: Vec<i64> = tabelas
                .iter()
                .map(|t| t["totalBytes"].as_i64().unwrap())
                .collect();
            assert!(tamanhos.windows(2).all(|par| par[0] >= par[1]));
        }
    })
    .await;
}

#[tokio::test]
#[serial]
async fn clear_history_limpa_dados_historicos_e_retorna_estatisticas() {
    use chrono::Utc;
    use netmonitor_core::models::_entities::{devices, metrics};
    use sea_orm::{ActiveModelTrait, ActiveValue::Set};

    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        autenticado(&mut request, &ctx).await;

        let now = Utc::now();
        let dev = devices::ActiveModel {
            name: Set("Router Teste".into()),
            r#type: Set("router".into()),
            ip_address: Set(Some("192.168.1.1".into())),
            is_monitored: Set(true),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();

        metrics::ActiveModel {
            device_id: Set(dev.id),
            interface_id: Set(None),
            monitor_id: Set(None),
            name: Set("cpu.utilization".into()),
            value: Set(50.0),
            unit: Set("%".into()),
            recorded_at: Set(now.into()),
            created_at: Set(now.into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();

        let size_resp = request.get("/api/settings/database-size").await;
        assert_eq!(size_resp.status_code(), 200);
        let size_json: serde_json::Value = serde_json::from_str(&size_resp.text()).unwrap();
        assert!(size_json["earliestRecord"].is_string());
        assert!(size_json["latestRecord"].is_string());

        let clear_resp = request.post("/api/settings/clear-history").await;
        assert_eq!(clear_resp.status_code(), 200, "{}", clear_resp.text());
        let stats: serde_json::Value = serde_json::from_str(&clear_resp.text()).unwrap();
        assert_eq!(stats["metricsDeleted"], 1);
        assert_eq!(stats["totalDeleted"], 1);

        let size_depois = request.get("/api/settings/database-size").await;
        let depois_json: serde_json::Value = serde_json::from_str(&size_depois.text()).unwrap();
        assert!(depois_json["earliestRecord"].is_null());
        assert!(depois_json["latestRecord"].is_null());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn clear_history_exige_perfil_administrador() {
    use sea_orm::{ActiveModelTrait, IntoActiveModel, Set};

    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let op_session = prepare_data::init_operator(&ctx).await;
        let mut active = op_session.user.into_active_model();
        active.role = Set(netmonitor_nucleo::services::users::Role::Operator
            .as_str()
            .to_string());
        active.update(&ctx.db).await.unwrap();

        let (header, value) = prepare_data::auth_header(&op_session.token);
        request.add_header(header, value);

        let resp = request.post("/api/settings/clear-history").await;
        assert_eq!(resp.status_code(), 403, "{}", resp.text());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn onboarding_status_e_conclusao_funcionam_corretamente() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        autenticado(&mut request, &ctx).await;

        let status_resp = request.get("/api/settings/onboarding").await;
        assert_eq!(status_resp.status_code(), 200, "{}", status_resp.text());
        let status_json: serde_json::Value = serde_json::from_str(&status_resp.text()).unwrap();

        assert_eq!(status_json["completed"], false);
        assert_eq!(status_json["needsOnboarding"], true);

        // Marca como concluído
        let complete_resp = request.post("/api/settings/onboarding/complete").await;
        assert_eq!(complete_resp.status_code(), 200, "{}", complete_resp.text());

        let status_depois = request.get("/api/settings/onboarding").await;
        assert_eq!(status_depois.status_code(), 200, "{}", status_depois.text());
        let depois_json: serde_json::Value = serde_json::from_str(&status_depois.text()).unwrap();

        assert_eq!(depois_json["completed"], true);
        assert_eq!(depois_json["needsOnboarding"], false);
        assert!(depois_json["completedAt"].is_string());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn clear_all_items_limpa_cadastros_e_restaura_sistema_como_admin() {
    use netmonitor_core::models::_entities::{devices, monitors, networks, sites};
    use sea_orm::EntityTrait;

    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        autenticado(&mut request, &ctx).await;

        let site_resp = request
            .post("/api/sites")
            .json(&serde_json::json!({ "name": "Filial Sul" }))
            .await;
        assert_eq!(site_resp.status_code(), 201);
        let site: serde_json::Value = serde_json::from_str(&site_resp.text()).unwrap();
        let site_id = site["id"].as_i64().unwrap();

        let net_resp = request
            .post("/api/networks")
            .json(&serde_json::json!({
                "name": "Rede Teste",
                "cidr": "10.10.10.0/24",
                "siteId": site_id,
                "scanEnabled": false
            }))
            .await;
        assert_eq!(net_resp.status_code(), 201);

        let dev_resp = request
            .post("/api/devices")
            .json(&serde_json::json!({
                "name": "Roteador Teste",
                "ip": "10.10.10.1",
                "type": "router",
                "siteId": site_id
            }))
            .await;
        assert_eq!(dev_resp.status_code(), 201);
        let dev: serde_json::Value = serde_json::from_str(&dev_resp.text()).unwrap();
        let dev_id = dev["id"].as_i64().unwrap();

        let mon_resp = request
            .post("/api/monitors")
            .json(&serde_json::json!({
                "name": "Ping Roteador",
                "type": "ping",
                "deviceId": dev_id,
                "intervalSeconds": 60,
                "configuration": { "host": "10.10.10.1" }
            }))
            .await;
        assert_eq!(mon_resp.status_code(), 201);

        let clear_resp = request.post("/api/settings/clear-all-items").await;
        assert_eq!(clear_resp.status_code(), 200, "{}", clear_resp.text());
        let stats: serde_json::Value = serde_json::from_str(&clear_resp.text()).unwrap();
        assert!(stats["devicesDeleted"].as_u64().unwrap() >= 1);
        assert!(stats["monitorsDeleted"].as_u64().unwrap() >= 1);
        assert_eq!(stats["networksDeleted"].as_u64().unwrap(), 1);

        let sites_restantes = sites::Entity::find().all(&ctx.db).await.unwrap();
        assert!(sites_restantes.is_empty());
        let redes_restantes = networks::Entity::find().all(&ctx.db).await.unwrap();
        assert!(redes_restantes.is_empty());

        let devs_restantes = devices::Entity::find().all(&ctx.db).await.unwrap();
        assert_eq!(devs_restantes.len(), 1);
        assert_eq!(devs_restantes[0].system_key.as_deref(), Some("netmonitor"));

        let mons_restantes = monitors::Entity::find().all(&ctx.db).await.unwrap();
        assert_eq!(mons_restantes.len(), 1);
        assert_eq!(mons_restantes[0].r#type, "system_health");
    })
    .await;
}

/// Apagar todos os itens recomeça os ids: o que a central lembra por id tem
/// de ser esquecido junto, em todas as áreas (ADR 028). A cadência SNMP do
/// dispositivo 1 de antes não pode segurar a coleta do dispositivo 1 novo.
#[tokio::test]
#[serial]
async fn clear_all_items_esquece_as_memorias_chaveadas_por_id() {
    use netmonitor_core::routines::cadence::DeviceCadence;

    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        autenticado(&mut request, &ctx).await;
        let cadencia = DeviceCadence::from_context(&ctx);
        let agora = chrono::Utc::now();
        assert!(cadencia.is_due(1, 3_600, agora));
        assert!(
            !cadencia.is_due(1, 3_600, agora),
            "a coleta do dispositivo 1 ficou reservada para daqui a uma hora"
        );

        let resposta = request.post("/api/settings/clear-all-items").await;
        assert_eq!(resposta.status_code(), 200, "{}", resposta.text());

        assert!(
            cadencia.is_due(1, 3_600, agora),
            "o dispositivo 1 de depois não herda a espera do de antes"
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn clear_all_items_exige_perfil_administrador() {
    use sea_orm::{ActiveModelTrait, IntoActiveModel, Set};

    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let op_session = prepare_data::init_operator(&ctx).await;
        let mut active = op_session.user.into_active_model();
        active.role = Set(netmonitor_nucleo::services::users::Role::Operator
            .as_str()
            .to_string());
        active.update(&ctx.db).await.unwrap();

        let (header, value) = prepare_data::auth_header(&op_session.token);
        request.add_header(header, value);

        let resp = request.post("/api/settings/clear-all-items").await;
        assert_eq!(resp.status_code(), 403, "{}", resp.text());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn o_prazo_do_historico_nasce_em_120_dias_e_recusa_o_que_quebraria_os_graficos() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        autenticado(&mut request, &ctx).await;
        const ROTA: &str = "/api/settings/history-retention";

        let inicial: serde_json::Value = request.get(ROTA).await.json();
        assert_eq!(inicial["monitorHourlyDays"], 120);
        assert_eq!(inicial["logTemplatesDays"], 120);
        assert_eq!(inicial["defaultDays"], 120);
        let minimo = inicial["minMonitorHourlyDays"].as_i64().unwrap();
        assert!(minimo > 30, "o mapa de calor lê 30 dias: {minimo}");

        let curto = request
            .put(ROTA)
            .json(&serde_json::json!({
                "monitorHourlyDays": minimo - 1, "logTemplatesDays": 120
            }))
            .await;
        assert_eq!(curto.status_code(), 422, "{}", curto.text());

        // Mandar um prazo só, ou um nome errado, não pode zerar o outro.
        for incompleto in [
            serde_json::json!({ "monitorHourlyDays": 365 }),
            serde_json::json!({
                "monitorHourlyDays": 365, "logTemplatesDays": 365, "logTemplateDays": 1
            }),
        ] {
            let recusado = request.put(ROTA).json(&incompleto).await;
            assert_eq!(recusado.status_code(), 422, "{}", recusado.text());
        }

        // A primeira leitura desta versão já diz quando a limpeza começa.
        let comeca = inicial["cleanup"]["startsAt"].as_str().unwrap().to_owned();
        assert_eq!(inicial["cleanup"]["monitorHourlyRows"], 0);

        let salvo = request
            .put(ROTA)
            .json(&serde_json::json!({ "monitorHourlyDays": 365, "logTemplatesDays": 60 }))
            .await;
        assert_eq!(salvo.status_code(), 200, "{}", salvo.text());
        let relido: serde_json::Value = request.get(ROTA).await.json();
        assert_eq!(relido["monitorHourlyDays"], 365);
        assert_eq!(relido["logTemplatesDays"], 60);
        assert_eq!(
            relido["cleanup"]["startsAt"],
            comeca.as_str(),
            "mudar o prazo não mexe na carência"
        );

        // Gravação ilegível: a tela avisa e aceita salvar de novo.
        netmonitor_core::models::system_settings::Model::set(
            &ctx.db,
            "history_retention",
            Some("{quebrado".into()),
        )
        .await
        .unwrap();
        let ilegivel: serde_json::Value = request.get(ROTA).await.json();
        assert_eq!(ilegivel["unreadable"], true);
        let conserto = request
            .put(ROTA)
            .json(&serde_json::json!({ "monitorHourlyDays": 200, "logTemplatesDays": 60 }))
            .await;
        assert_eq!(conserto.status_code(), 200, "{}", conserto.text());
        assert_eq!(conserto.json::<serde_json::Value>()["unreadable"], false);
    })
    .await;
}
