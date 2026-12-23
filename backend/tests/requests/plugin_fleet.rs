//! Plugins de frota pela API: aplicativo no menu, configuração guardada com
//! segredo mascarado, membros (instalação), ação em lote com consolidado e o
//! ajuste sugerido aplicado à configuração de cada equipamento.

use std::time::Duration;

use axum::{routing::get, Router};
use backend::app::App;
use loco_rs::testing::prelude::*;
use netmonitor_core::models::devices;
use netmonitor_nucleo::services::users::Role;
use sea_orm::{ActiveModelTrait, IntoActiveModel, Set};
use serde_json::{json, Value};
use serial_test::serial;

use super::prepare_data;

fn json_of(text: &str) -> Value {
    serde_json::from_str(text).expect("resposta JSON")
}

async fn admin(request: &mut loco_rs::TestServer, ctx: &loco_rs::app::AppContext) {
    let session = prepare_data::init_operator(ctx).await;
    let mut active = session.user.into_active_model();
    active.role = Set(Role::Admin.as_str().to_string());
    active.update(&ctx.db).await.unwrap();
    let (header, value) = prepare_data::auth_header(&session.token);
    request.add_header(header, value);
}

/// Um "AP" com página de status em 127.0.0.1.
async fn web_ap(clients: u32) -> u16 {
    let app = Router::new().route(
        "/",
        get(move || async move { format!("clientes={clients}") }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    port
}

async fn device(ctx: &loco_rs::app::AppContext, name: &str) -> devices::Model {
    devices::ActiveModel {
        name: Set(name.into()),
        r#type: Set("ap".into()),
        status: Set("online".into()),
        ip_address: Set(Some("127.0.0.1".into())),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .unwrap()
}

/// Um plugin de frota mínimo: lê a página do AP, mostra a etiqueta da frota
/// e soma os clientes de todos no consolidado, sugerindo um ajuste.
fn package() -> Value {
    json!({
        "format": 1,
        "manifest": {
            "slug": "frota-teste", "name": "Frota de teste", "version": "1.0.0",
            "transports": ["http"],
            "surfaces": ["device", "fleet"],
            "settings": {
                "fleet": { "type": "object", "properties": {
                    "label": { "type": "string", "default": "rede" },
                    "token": { "type": "string", "secret": true } } },
                "device": { "type": "object", "properties": {
                    "slot": { "type": "string", "default": "" } } }
            },
            "actions": [
                { "id": "detect", "title": "Detectar", "effect": "read", "output": "kv" },
                { "id": "status", "title": "Estado", "effect": "read", "output": "kv" }
            ],
            "fleet": {
                "title": "Frota de teste", "icon": "mdi-lan",
                "statusAction": "status",
                "actions": [ { "id": "total", "title": "Somar clientes", "action": "status",
                               "reduce": "somar" } ]
            }
        },
        "script": "fn detect(device, params) { #{ firmware: \"1.0\" } }
fn status(device, params) {
    let body = device.get(\"/\").body;
    #{ label: device.settings.fleet.label, token: device.settings.fleet.token,
       clients: parse_int(regex_capture(body, \"clientes=(\\\\d+)\")) }
}
fn somar(results, settings) {
    let total = 0;
    let patch = #{};
    for r in results {
        total += r.output.clients;
        patch[r.deviceId.to_string()] = #{ slot: \"ok-\" + r.output.clients };
    }
    #{ total: total, settings_patch: patch }
}",
        "usage": "## Detectar\nVersão.\n## Estado\nClientes do AP.",
        "tests": {
            "unit": [
                { "action": "detect", "expect": { "firmware": "1.0" } },
                { "action": "status",
                  "settings": { "fleet": { "token": "segredo-1" } },
                  "fixtures": [ { "http": "GET /", "body": "clientes=3" } ],
                  "expect": { "label": "rede", "clients": 3, "token": "********" } },
                { "action": "total",
                  "input": [ { "deviceId": 1, "status": "succeeded", "output": { "clients": 2 } } ],
                  "expect": { "total": 2 } }
            ],
            "functional": [
                { "action": "detect", "expectKeys": ["firmware"] },
                { "action": "status", "expectKeys": ["clients"] }
            ]
        }
    })
}

/// Dois APs com página em 127.0.0.1 e credencial HTTP cadastrada.
async fn two_aps(
    request: &loco_rs::TestServer,
    ctx: &loco_rs::app::AppContext,
) -> (devices::Model, devices::Model) {
    let sala = device(ctx, "AP Sala").await;
    let deposito = device(ctx, "AP Depósito").await;
    let (porta_sala, porta_deposito) = (web_ap(2).await, web_ap(5).await);
    for (ap, porta) in [(&sala, porta_sala), (&deposito, porta_deposito)] {
        request
            .put(&format!("/api/devices/{}/credentials", ap.id))
            .json(
                &json!({ "kind": "http", "username": "admin", "storage": "ask",
                           "secret": "s3nh4", "port": porta }),
            )
            .await
            .assert_status_success();
    }
    (sala, deposito)
}

/// Cria, testa e ativa um pacote; devolve o id.
async fn active_plugin(request: &loco_rs::TestServer, package: Value) -> i64 {
    let criado = json_of(
        &request
            .post("/api/plugins")
            .json(&json!({ "package": package }))
            .await
            .text(),
    );
    let id = criado["summary"]["id"].as_i64().unwrap();
    let teste = json_of(
        &request
            .post(&format!("/api/plugins/{id}/test"))
            .await
            .text(),
    );
    assert_eq!(teste["passed"], true, "{teste}");
    request
        .post(&format!("/api/plugins/{id}/promote"))
        .await
        .assert_status_success();
    id
}

async fn finished_batch(request: &loco_rs::TestServer, batch_id: i64) -> Value {
    for _ in 0..200 {
        let batch = json_of(
            &request
                .get(&format!("/api/plugin-batches/{batch_id}"))
                .await
                .text(),
        );
        if batch["finishedAt"].is_string() {
            return batch;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("o lote {batch_id} não terminou");
}

#[tokio::test]
#[serial]
async fn frota_configura_executa_em_lote_e_aplica_o_ajuste_sugerido() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        admin(&mut request, &ctx).await;
        let (sala, deposito) = two_aps(&request, &ctx).await;
        // Plugin criado, testado e ativado.
        let id = active_plugin(&request, package()).await;

        // Aparece nos Aplicativos, ainda sem membros.
        let apps = json_of(&request.get("/api/plugins/apps").await.text());
        let app = apps
            .as_array()
            .unwrap()
            .iter()
            .find(|app| app["id"] == id)
            .expect("aplicativo listado");
        assert_eq!(app["members"], 0);
        assert_eq!(app["title"], "Frota de teste");

        // Sem membros, a ação não tem quem atender.
        request
            .post(&format!("/api/plugins/{id}/fleet/actions/status"))
            .await
            .assert_status_bad_request();

        // Membros: instalar nos dois.
        for ap in [&sala, &deposito] {
            request
                .post(&format!("/api/devices/{}/plugins/{id}/install", ap.id))
                .await
                .assert_status_success();
        }

        // Configuração da frota com segredo: gravada, mascarada na volta.
        let salvo = json_of(
            &request
                .put(&format!("/api/plugins/{id}/settings"))
                .json(&json!({ "value": { "label": "Loja", "token": "tok-123456" } }))
                .await
                .text(),
        );
        assert_eq!(salvo["token"], "********");
        let pagina = request.get(&format!("/api/plugins/{id}/fleet")).await;
        assert!(!pagina.text().contains("tok-123456"));
        let pagina = json_of(&pagina.text());
        assert_eq!(pagina["members"].as_array().unwrap().len(), 2);
        assert_eq!(pagina["members"][0]["credentialsReady"], true);
        assert_eq!(pagina["settings"]["label"], "Loja");

        // Ação em lote com consolidado.
        let iniciado = request
            .post(&format!("/api/plugins/{id}/fleet/actions/total"))
            .json(&json!({}))
            .await;
        iniciado.assert_status(axum::http::StatusCode::ACCEPTED);
        let batch_id = json_of(&iniciado.text())["batchId"].as_i64().unwrap();
        let lote = finished_batch(&request, batch_id).await;
        assert_eq!(lote["status"], "succeeded", "{lote}");
        assert_eq!(lote["result"]["total"], 7, "{lote}");
        assert_eq!(lote["hasPatch"], true);
        let saidas: Vec<&Value> = lote["devices"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| &item["output"])
            .collect();
        assert!(saidas.iter().all(|saida| saida["label"] == "Loja"));
        assert!(
            !lote.to_string().contains("tok-123456"),
            "o segredo da frota não sai no lote"
        );

        // O ajuste sugerido vai para a configuração de cada equipamento.
        let aplicado = json_of(
            &request
                .post(&format!("/api/plugin-batches/{batch_id}/apply-patch"))
                .await
                .text(),
        );
        assert_eq!(aplicado["hasPatch"], false);
        let pagina = json_of(
            &request
                .get(&format!("/api/plugins/{id}/fleet"))
                .await
                .text(),
        );
        let slots: Vec<&str> = pagina["members"]
            .as_array()
            .unwrap()
            .iter()
            .map(|member| member["settings"]["slot"].as_str().unwrap())
            .collect();
        assert!(
            slots.contains(&"ok-2") && slots.contains(&"ok-5"),
            "{slots:?}"
        );

        // Uma só aplicação: o segundo clique é recusado.
        request
            .post(&format!("/api/plugin-batches/{batch_id}/apply-patch"))
            .await
            .assert_status_bad_request();
    })
    .await;
}

/// Ação com parâmetro secreto e pré-visualização: lê a página e devolve a
/// etiqueta e o PIN que recebeu.
fn package_with_params() -> Value {
    json!({
        "format": 1,
        "manifest": {
            "slug": "frota-parametros", "name": "Frota com parâmetros", "version": "1.0.0",
            "transports": ["http"],
            "surfaces": ["fleet"],
            "actions": [
                { "id": "detect", "title": "Detectar", "effect": "read", "output": "kv" },
                { "id": "marcar", "title": "Marcar", "effect": "read", "output": "kv",
                  "params": { "type": "object", "properties": {
                      "tag": { "type": "string", "pattern": "[A-Z]{0,4}", "default": "" },
                      "pin": { "type": "string", "secret": true, "pattern": "[a-z0-9-]{0,32}" } } } }
            ],
            "fleet": {
                "title": "Frota com parâmetros",
                "actions": [ { "id": "marcar_todos", "title": "Marcar", "action": "marcar",
                               "preview": "marcar" } ]
            }
        },
        "script": "fn detect(device, params) { #{ firmware: \"1.0\" } }
fn marcar(device, params) {
    let body = device.get(\"/\").body;
    #{ tag: params.tag, pin: params.pin, page: body }
}",
        "usage": "## Detectar\nVersão.\n## Marcar\nEtiqueta.",
        "tests": {
            "unit": [
                { "action": "detect", "expect": { "firmware": "1.0" } },
                { "action": "marcar", "params": { "tag": "A", "pin": "pin-123" },
                  "fixtures": [ { "http": "GET /", "body": "ok" } ],
                  "expect": { "tag": "A", "pin": "********" } }
            ],
            "functional": [
                { "action": "detect", "expectKeys": ["firmware"] },
                { "action": "marcar", "params": { "tag": "T" }, "expectKeys": ["tag"] }
            ]
        }
    })
}

#[tokio::test]
#[serial]
async fn lote_com_parametro_por_equipamento_e_segredo_mascarado() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        admin(&mut request, &ctx).await;
        let (sala, deposito) = two_aps(&request, &ctx).await;
        let id = active_plugin(&request, package_with_params()).await;
        for ap in [&sala, &deposito] {
            request
                .post(&format!("/api/devices/{}/plugins/{id}/install", ap.id))
                .await
                .assert_status_success();
        }

        // Comum (o PIN) + o de cada um (a etiqueta).
        let iniciado = request
            .post(&format!("/api/plugins/{id}/fleet/actions/marcar_todos"))
            .json(&json!({
                "params": { "pin": "pin-secreto-9" },
                "deviceParams": { sala.id.to_string(): { "tag": "A" },
                                  deposito.id.to_string(): { "tag": "B" } }
            }))
            .await;
        iniciado.assert_status(axum::http::StatusCode::ACCEPTED);
        let lote = finished_batch(
            &request,
            json_of(&iniciado.text())["batchId"].as_i64().unwrap(),
        )
        .await;
        assert_eq!(lote["status"], "succeeded", "{lote}");
        let de = |device_id: i64| {
            lote["devices"]
                .as_array()
                .unwrap()
                .iter()
                .find(|item| item["deviceId"] == device_id)
                .unwrap()
                .clone()
        };
        assert_eq!(de(sala.id)["output"]["tag"], "A");
        assert_eq!(de(deposito.id)["output"]["tag"], "B");
        assert_eq!(de(sala.id)["output"]["pin"], "********");
        assert!(!lote.to_string().contains("pin-secreto-9"));
        // O histórico da execução também guarda a máscara.
        let run_id = de(sala.id)["runId"].as_i64().unwrap();
        let run = request
            .get(&format!("/api/plugin-runs/{run_id}"))
            .await
            .text();
        assert!(!run.contains("pin-secreto-9"), "{run}");

        // A pré-visualização de uma ação de frota roda como lote também.
        request
            .post(&format!("/api/plugins/{id}/fleet/actions/marcar"))
            .json(&json!({ "params": { "tag": "P" } }))
            .await
            .assert_status(axum::http::StatusCode::ACCEPTED);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn wifi_nasce_desligado_e_liga_ao_cadastrar_um_openwrt() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        admin(&mut request, &ctx).await;
        let slugs = |apps: &Value| -> Vec<String> {
            apps.as_array()
                .unwrap()
                .iter()
                .map(|app| app["slug"].as_str().unwrap().to_owned())
                .collect()
        };
        let antes = json_of(&request.get("/api/plugins/apps").await.text());
        assert!(!slugs(&antes).contains(&"openwrt-wifi".to_owned()));

        request
            .post("/api/devices")
            .json(
                &json!({ "name": "AP Recepção", "ipAddress": "127.0.0.1", "type": "router",
                           "operatingSystem": "openwrt" }),
            )
            .await
            .assert_status_success();

        let depois = json_of(&request.get("/api/plugins/apps").await.text());
        let wifi = depois
            .as_array()
            .unwrap()
            .iter()
            .find(|app| app["slug"] == "openwrt-wifi")
            .expect("Rede Wi-Fi ligada pelo cadastro");
        assert_eq!(wifi["title"], "Rede Wi-Fi OpenWrt");
        let id = wifi["id"].as_i64().unwrap();
        let pagina = json_of(
            &request
                .get(&format!("/api/plugins/{id}/fleet"))
                .await
                .text(),
        );
        // O roteador é a fonte da verdade: nada de configuração guardada.
        assert_eq!(pagina["settings"], Value::Null);
        assert_eq!(pagina["plugin"]["fleet"]["statusAction"], "status");
        assert_eq!(
            pagina["plugin"]["fleet"]["list"]["edit"]["action"],
            "network"
        );

        // Equipamento de outro sistema aparece como candidato, incompatível e
        // com o porquê — nunca some sem explicação.
        request
            .post("/api/devices")
            .json(
                &json!({ "name": "Borda MikroTik", "ipAddress": "127.0.0.2", "type": "router",
                           "operatingSystem": "routeros" }),
            )
            .await
            .assert_status_success();
        let pagina = json_of(
            &request
                .get(&format!("/api/plugins/{id}/fleet"))
                .await
                .text(),
        );
        let candidatos = pagina["candidates"].as_array().unwrap();
        let mikrotik = candidatos
            .iter()
            .find(|item| item["name"] == "Borda MikroTik")
            .expect("incompatível listado");
        assert_eq!(mikrotik["compat"], "incompatible");
        assert!(mikrotik["reasons"][0].as_str().unwrap().contains("openwrt"));
        assert!(candidatos.iter().any(|item| item["name"] == "AP Recepção"));

        // "Verificar sistema" devolve a página refeita; o sistema declarado no
        // cadastro continua decidindo (a sonda não o sobrescreve).
        let verificada = request
            .post(&format!("/api/plugins/{id}/fleet/identify"))
            .json(&json!({ "deviceIds": [mikrotik["deviceId"]] }))
            .await;
        verificada.assert_status_success();
        let verificada = json_of(&verificada.text());
        let mikrotik = verificada["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["name"] == "Borda MikroTik")
            .expect("continua listado");
        assert_eq!(mikrotik["compat"], "incompatible");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn operacoes_de_plugin_e_frota_publicam_plugin_apps_changed_no_sse_e_outbox() {
    use netmonitor_core::{
        events::{DomainEvent, EventBus},
        models::_entities::event_outbox,
    };
    use netmonitor_network::plugins::identity::APPS_EVENT;
    use sea_orm::{ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter};

    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        admin(&mut request, &ctx).await;
        let ap = device(&ctx, "AP-SSE").await;
        let bus = EventBus::from_context(&ctx).expect("barramento inicializado");
        let mut rx = bus.subscribe();

        // Cria e roda os testes do plugin (ainda em `tested`).
        let criado = json_of(
            &request
                .post("/api/plugins")
                .json(&json!({ "package": package() }))
                .await
                .text(),
        );
        let plugin_id = criado["summary"]["id"].as_i64().unwrap();
        request
            .post(&format!("/api/plugins/{plugin_id}/test"))
            .await
            .assert_status_success();

        let assert_apps_changed = |rx: &mut tokio::sync::broadcast::Receiver<DomainEvent>,
                                   expected_reason: &str| {
            let mut matched = false;
            while let Ok(ev) = rx.try_recv() {
                if ev.event_type == APPS_EVENT && ev.payload["reason"] == expected_reason {
                    matched = true;
                    break;
                }
            }
            assert!(
                matched,
                "evento SSE `{APPS_EVENT}` com reason=`{expected_reason}` não foi publicado"
            );
        };

        // 1. promote
        request
            .post(&format!("/api/plugins/{plugin_id}/promote"))
            .await
            .assert_status_success();
        assert_apps_changed(&mut rx, "promoted");

        // 2. install (adiciona dispositivo à frota)
        request
            .post(&format!(
                "/api/devices/{}/plugins/{plugin_id}/install",
                ap.id
            ))
            .await
            .assert_status_success();
        assert_apps_changed(&mut rx, "installed");

        // 3. uninstall (remove dispositivo da frota)
        request
            .delete(&format!(
                "/api/devices/{}/plugins/{plugin_id}/install",
                ap.id
            ))
            .await
            .assert_status_success();
        assert_apps_changed(&mut rx, "uninstalled");

        // 4. disable
        request
            .post(&format!("/api/plugins/{plugin_id}/disable"))
            .await
            .assert_status_success();
        assert_apps_changed(&mut rx, "disabled");

        // 5. enable
        request
            .post(&format!("/api/plugins/{plugin_id}/enable"))
            .await
            .assert_status_success();
        assert_apps_changed(&mut rx, "enabled");

        let outbox_count = event_outbox::Entity::find()
            .filter(event_outbox::Column::Type.eq(APPS_EVENT))
            .count(&ctx.db)
            .await
            .unwrap();
        assert_eq!(
            outbox_count, 5,
            "todas as 5 operações devem persistir `{APPS_EVENT}` no outbox"
        );
    })
    .await;
}

/// Instala o plugin nos equipamentos dados.
async fn install(request: &loco_rs::TestServer, id: i64, devices: &[&devices::Model]) {
    for ap in devices {
        request
            .post(&format!("/api/devices/{}/plugins/{id}/install", ap.id))
            .await
            .assert_status_success();
    }
}

#[tokio::test]
#[serial]
async fn mascara_no_lugar_da_senha_e_recusada_antes_do_equipamento() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        admin(&mut request, &ctx).await;
        let (sala, _) = two_aps(&request, &ctx).await;
        let mut package = package_with_params();
        package["manifest"]["surfaces"] = json!(["device", "fleet"]);
        package["manifest"]["actions"][1]["params"]["properties"]["pin"]["pattern"] = json!(".*");
        let id = active_plugin(&request, package).await;
        install(&request, id, &[&sala]).await;

        let avulsa = request
            .post(&format!(
                "/api/devices/{}/plugins/{id}/actions/marcar",
                sala.id
            ))
            .json(&json!({ "params": { "pin": "********" } }))
            .await;
        avulsa.assert_status_not_ok();
        assert!(avulsa.text().contains("pin"), "{}", avulsa.text());

        for body in [
            json!({ "params": { "pin": "********" } }),
            json!({ "deviceParams": { sala.id.to_string(): { "pin": "********" } } }),
        ] {
            request
                .post(&format!("/api/plugins/{id}/fleet/actions/marcar_todos"))
                .json(&body)
                .await
                .assert_status_not_ok();
        }
    })
    .await;
}

#[tokio::test]
#[serial]
async fn ajuste_sugerido_que_falha_num_equipamento_nao_fica_pela_metade() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        admin(&mut request, &ctx).await;
        let (sala, deposito) = two_aps(&request, &ctx).await;
        let mut package = package();
        package["manifest"]["settings"]["device"]["properties"]["slot"]["pattern"] =
            json!("(ok-2)?");
        let id = active_plugin(&request, package).await;
        install(&request, id, &[&sala, &deposito]).await;
        let iniciado = json_of(
            &request
                .post(&format!("/api/plugins/{id}/fleet/actions/total"))
                .json(&json!({}))
                .await
                .text(),
        );
        let lote = finished_batch(&request, iniciado["batchId"].as_i64().unwrap()).await;
        assert_eq!(lote["hasPatch"], true, "{lote}");
        request
            .post(&format!("/api/plugin-batches/{}/apply-patch", lote["id"]))
            .await
            .assert_status_not_ok();
        let frota = json_of(
            &request
                .get(&format!("/api/plugins/{id}/fleet"))
                .await
                .text(),
        );
        for membro in frota["members"].as_array().unwrap() {
            assert_eq!(membro["settings"]["slot"], "", "{membro}");
        }
    })
    .await;
}

/// O processo caiu com um lote e uma execução em andamento.
#[tokio::test]
#[serial]
async fn lote_e_execucao_presos_por_um_reinicio_sao_encerrados() {
    use netmonitor_core::models::{plugin_batches, plugin_runs};
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        admin(&mut request, &ctx).await;
        let (sala, _) = two_aps(&request, &ctx).await;
        let id = active_plugin(&request, package()).await;
        install(&request, id, &[&sala]).await;
        let antes = chrono::Utc::now() - chrono::Duration::hours(2);
        let presa = |quando: chrono::DateTime<chrono::Utc>| plugin_runs::ActiveModel {
            plugin_id: Set(Some(id)),
            device_id: Set(sala.id),
            action: Set("status".into()),
            origin: Set("user".into()),
            status: Set("running".into()),
            transcript: Set(json!([])),
            created_at: Set(quando.into()),
            updated_at: Set(quando.into()),
            ..Default::default()
        };
        let preso = |quando: chrono::DateTime<chrono::Utc>| plugin_batches::ActiveModel {
            plugin_id: Set(id),
            action: Set("total".into()),
            status: Set("running".into()),
            devices: Set(json!([
                { "deviceId": sala.id, "deviceName": "AP Sala", "status": "succeeded" },
                { "deviceId": 9998, "deviceName": "AP B", "status": "running" },
                { "deviceId": 9999, "deviceName": "AP C", "status": "pending" }
            ])),
            created_at: Set(quando.into()),
            updated_at: Set(quando.into()),
            ..Default::default()
        };
        let velha = presa(antes).insert(&ctx.db).await.unwrap();
        let nova = presa(chrono::Utc::now()).insert(&ctx.db).await.unwrap();
        let lote_velho = preso(antes).insert(&ctx.db).await.unwrap();
        let lote_novo = preso(chrono::Utc::now()).insert(&ctx.db).await.unwrap();

        // Antiga: a leitura já mostra o fim, com o motivo.
        let vista = json_of(
            &request
                .get(&format!("/api/plugin-runs/{}", velha.id))
                .await
                .text(),
        );
        assert_eq!(vista["status"], "failed", "{vista}");
        assert!(
            vista["error"].as_str().unwrap().contains("reinici"),
            "{vista}"
        );
        let lote = json_of(
            &request
                .get(&format!("/api/plugin-batches/{}", lote_velho.id))
                .await
                .text(),
        );
        assert_eq!(lote["status"], "partial", "{lote}");
        assert_eq!(lote["devices"][0]["status"], "succeeded");
        assert_eq!(lote["devices"][1]["status"], "failed");
        assert_eq!(lote["devices"][2]["status"], "skipped");

        // Recente: pode ser de outro processo; a leitura não mexe, e o
        // operador que manda parar encerra.
        let vista = json_of(
            &request
                .get(&format!("/api/plugin-runs/{}", nova.id))
                .await
                .text(),
        );
        assert_eq!(vista["status"], "running");
        request
            .post(&format!("/api/plugin-runs/{}/cancel", nova.id))
            .await
            .assert_status_success();
        let vista = json_of(
            &request
                .get(&format!("/api/plugin-runs/{}", nova.id))
                .await
                .text(),
        );
        assert_eq!(vista["status"], "cancelled");
        request
            .post(&format!("/api/plugin-batches/{}/cancel", lote_novo.id))
            .await
            .assert_status_success();
        let frota = json_of(
            &request
                .get(&format!("/api/plugins/{id}/fleet"))
                .await
                .text(),
        );
        for lote in frota["batches"].as_array().unwrap() {
            assert_ne!(lote["status"], "running", "{lote}");
        }
        // Já encerrada: não há o que parar.
        request
            .post(&format!("/api/plugin-runs/{}/cancel", nova.id))
            .await
            .assert_status_not_found();
    })
    .await;
}

/// Duas alterações no mesmo equipamento: a segunda espera a primeira.
#[tokio::test]
#[serial]
async fn alteracoes_no_mesmo_equipamento_nao_se_misturam() {
    use axum::routing::post;
    use std::sync::{Arc, Mutex};
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        admin(&mut request, &ctx).await;
        let ordem = Arc::new(Mutex::new(Vec::<&'static str>::new()));
        let passo = |nome: &'static str| {
            let ordem = ordem.clone();
            post(move || async move {
                ordem.lock().unwrap().push(nome);
                tokio::time::sleep(Duration::from_millis(150)).await;
                "ok"
            })
        };
        let app = Router::new()
            .route("/inicio", passo("inicio"))
            .route("/fim", passo("fim"));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let porta = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let ap = device(&ctx, "AP").await;
        request
            .put(&format!("/api/devices/{}/credentials", ap.id))
            .json(&json!({ "kind": "http", "username": "admin", "storage": "ask",
                           "secret": "s3nh4", "port": porta }))
            .await
            .assert_status_success();
        let mut package = package();
        package["manifest"]["actions"]
            .as_array_mut()
            .unwrap()
            .push(json!({ "id": "alterar", "title": "Alterar", "effect": "write", "output": "kv" }));
        package["script"] = json!(format!(
            "{}\nfn alterar(device, params) {{ device.http(#{{ method: \"POST\", path: \"/inicio\" }}); device.http(#{{ method: \"POST\", path: \"/fim\" }}); #{{ ok: true }} }}",
            package["script"].as_str().unwrap()
        ));
        package["usage"] = json!("## Detectar\nVersão.\n## Estado\nClientes.\n## Alterar\nMuda.");
        package["tests"]["unit"].as_array_mut().unwrap().push(json!({
            "action": "alterar",
            "fixtures": [ { "http": "POST /inicio", "body": "ok" }, { "http": "POST /fim", "body": "ok" } ],
            "expect": { "ok": true }
        }));
        let id = active_plugin(&request, package).await;
        install(&request, id, &[&ap]).await;
        let mut execucoes = Vec::new();
        for _ in 0..2 {
            let disparo = request
                .post(&format!("/api/devices/{}/plugins/{id}/actions/alterar", ap.id))
                .json(&json!({ "confirmWrite": true }))
                .await;
            disparo.assert_status_success();
            execucoes.push(json_of(&disparo.text())["runId"].as_i64().unwrap());
        }
        for run_id in execucoes {
            for _ in 0..200 {
                let run = json_of(&request.get(&format!("/api/plugin-runs/{run_id}")).await.text());
                if run["finishedAt"].is_string() {
                    assert_eq!(run["status"], "succeeded", "{run}");
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
        assert_eq!(
            *ordem.lock().unwrap(),
            ["inicio", "fim", "inicio", "fim"]
        );
    })
    .await;
}

/// Equipamento desligado não prova que o plugin é incompatível.
#[tokio::test]
#[serial]
async fn validacao_sem_alcancar_o_equipamento_nao_grava_incompatibilidade() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        admin(&mut request, &ctx).await;
        let ap = device(&ctx, "AP desligado").await;
        let fechada = {
            let livre = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            livre.local_addr().unwrap().port()
        };
        request
            .put(&format!("/api/devices/{}/credentials", ap.id))
            .json(
                &json!({ "kind": "http", "username": "admin", "storage": "ask",
                           "secret": "s3nh4", "port": fechada }),
            )
            .await
            .assert_status_success();
        let id = active_plugin(&request, package()).await;
        install(&request, id, &[&ap]).await;
        let disparo = request
            .post(&format!("/api/devices/{}/plugins/{id}/validate", ap.id))
            .await;
        disparo.assert_status_success();
        let run_id = json_of(&disparo.text())["runId"].as_i64().unwrap();
        for _ in 0..200 {
            let run = json_of(
                &request
                    .get(&format!("/api/plugin-runs/{run_id}"))
                    .await
                    .text(),
            );
            if run["finishedAt"].is_string() {
                assert_eq!(run["status"], "failed", "{run}");
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let detalhe = json_of(&request.get(&format!("/api/plugins/{id}")).await.text());
        assert_eq!(detalhe["package"]["compatibility"], json!([]), "{detalhe}");
    })
    .await;
}
