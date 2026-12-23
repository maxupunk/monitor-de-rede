//! Testes de provisionamento em lote de monitores DNS.

use backend::app::App;
use loco_rs::testing::prelude::*;
use netmonitor_nucleo::models::{monitor_results, monitors};
use sea_orm::{ActiveModelTrait, EntityTrait, Set};
use serial_test::serial;

use super::prepare_data;

#[tokio::test]
#[serial]
async fn provisionamento_em_lote_de_monitores_dns() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let session = prepare_data::init_user_login(&request, &ctx).await;
        let (header, value) = prepare_data::auth_header(&session.token);
        request.add_header(header, value);

        // 1. Validação de lista vazia
        let invalid = request
            .post("/api/dns/provision")
            .json(&serde_json::json!({
                "servers": []
            }))
            .await;
        assert_eq!(invalid.status_code(), 422);

        // 2. Provisionamento com múltiplos servidores
        let response = request
            .post("/api/dns/provision")
            .json(&serde_json::json!({
                "servers": [
                    { "server": "1.1.1.1", "name": "Cloudflare DNS", "protocol": "udp" },
                    { "server": "8.8.8.8", "name": "Google DNS", "protocol": "udp" },
                    { "server": "9.9.9.9", "name": "Quad9 DNS", "protocol": "udp" }
                ],
                "domain": "google.com",
                "domains": ["google.com", "cloudflare.com"],
                "intervalSeconds": 30,
                "executeNow": false
            }))
            .await;
        assert_eq!(response.status_code(), 200);

        let data: serde_json::Value = serde_json::from_str(&response.text()).unwrap();
        assert_eq!(data["createdCount"], 3);
        assert_eq!(data["alreadyMonitoredCount"], 0);
        assert_eq!(data["totalRequested"], 3);

        // 3. Tentar provisionar novamente os mesmos servidores (deve ignorar duplicados)
        let second_response = request
            .post("/api/dns/provision")
            .json(&serde_json::json!({
                "servers": [
                    { "server": "1.1.1.1", "name": "Cloudflare DNS", "protocol": "udp" },
                    { "server": "208.67.222.222", "name": "OpenDNS", "protocol": "udp" }
                ],
                "domain": "google.com",
                "executeNow": false
            }))
            .await;
        assert_eq!(second_response.status_code(), 200);

        let second_data: serde_json::Value = serde_json::from_str(&second_response.text()).unwrap();
        assert_eq!(second_data["createdCount"], 1);
        assert_eq!(second_data["alreadyMonitoredCount"], 1);

        // 4. Verificar que os monitores aparecem em GET /api/monitors?type=dns
        let monitors = request.get("/api/monitors?type=dns").await;
        assert_eq!(monitors.status_code(), 200);
        let monitors: Vec<serde_json::Value> = serde_json::from_str(&monitors.text()).unwrap();
        assert_eq!(monitors.len(), 4);

        // 5. Testar GET /api/dns/performance com series e ranking
        let perf_res = request.get("/api/dns/performance?hours=24").await;
        assert_eq!(perf_res.status_code(), 200);
        let perf_data: serde_json::Value = serde_json::from_str(&perf_res.text()).unwrap();
        assert_eq!(perf_data["monitorCount"], 4);
        assert!(perf_data["ranking"].is_array());
        assert!(perf_data["series"].is_array());
    })
    .await;
}

/// Um servidor com porta impossível recusa o lote inteiro: criar os primeiros
/// e parar no meio deixaria a tela sem saber o que existe.
#[tokio::test]
#[serial]
async fn servidor_invalido_no_lote_nao_cria_nada() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let session = prepare_data::init_user_login(&request, &ctx).await;
        let (header, value) = prepare_data::auth_header(&session.token);
        request.add_header(header, value);

        // O ambiente já nasce com um monitor próprio.
        let antes = monitors::Entity::find().all(&ctx.db).await.unwrap().len();

        let response = request
            .post("/api/dns/provision")
            .json(&serde_json::json!({
                "servers": [
                    { "server": "127.0.0.1", "protocol": "udp" },
                    { "server": "127.0.0.2:99999", "protocol": "udp" }
                ],
                "executeNow": false
            }))
            .await;
        assert_eq!(response.status_code(), 422, "{}", response.text());
        assert_eq!(
            monitors::Entity::find().all(&ctx.db).await.unwrap().len(),
            antes
        );

        for (address, protocol) in [
            ("https://dns.exemplo/dns-query", "udp"),
            ("10.0.0.1:0", "tcp"),
        ] {
            let response = request
                .post("/api/dns/servers")
                .json(&serde_json::json!({
                    "name": "DNS", "address": address, "protocol": protocol
                }))
                .await;
            assert_eq!(
                response.status_code(),
                422,
                "{address}: {}",
                response.text()
            );
        }
    })
    .await;
}

/// `warning` é o servidor que respondeu devagar: conta como resposta. A
/// verificação que não aconteceu (`unknown`) não conta. E a taxa vem em
/// fração, como no benchmark — 1% não pode aparecer como 100%.
#[tokio::test]
#[serial]
async fn desempenho_dns_conta_resposta_lenta_e_ignora_o_que_nao_foi_medido() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let session = prepare_data::init_user_login(&request, &ctx).await;
        let (header, value) = prepare_data::auth_header(&session.token);
        request.add_header(header, value);
        let monitor = monitors::ActiveModel {
            r#type: Set("dns".into()),
            name: Set("DNS local".into()),
            configuration: Set(serde_json::json!({
                "domain": "exemplo.test", "protocol": "udp", "dnsServer": "127.0.0.1"
            })),
            interval_seconds: Set(60),
            timeout_seconds: Set(5),
            retry_count: Set(3),
            enabled: Set(true),
            status: Set("up".into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        let agora = chrono::Utc::now().into();
        for (status, latency) in [
            ("up", Some(10.0)),
            ("warning", Some(400.0)),
            ("down", None),
            ("unknown", None),
            ("down", None),
        ] {
            monitor_results::ActiveModel {
                monitor_id: Set(monitor.id),
                status: Set(status.into()),
                latency_ms: Set(latency),
                started_at: Set(agora),
                finished_at: Set(agora),
                duration_ms: Set(10),
                created_at: Set(agora),
                ..Default::default()
            }
            .insert(&ctx.db)
            .await
            .unwrap();
        }

        let response = request.get("/api/dns/performance?hours=24").await;
        assert_eq!(response.status_code(), 200);
        let data: serde_json::Value = serde_json::from_str(&response.text()).unwrap();
        let ranking = &data["ranking"][0];
        assert_eq!(ranking["totalQueries"], 4, "{data}");
        assert_eq!(ranking["failedQueries"], 2);
        assert_eq!(ranking["successRate"], 0.5);
    })
    .await;
}

/// Em produção a resposta HTTP é comprimida; os bytes do teste de velocidade
/// não podem ser, ou a rede "fica" várias vezes mais rápida.
#[tokio::test]
#[serial]
async fn download_da_lan_sai_sem_compressao() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let session = prepare_data::init_user_login(&request, &ctx).await;
        let (header, value) = prepare_data::auth_header(&session.token);
        request.add_header(header, value);
        let response = request
            .get("/api/diagnostics/speedtest/lan/download?bytes=65536")
            .await;
        assert_eq!(response.status_code(), 200);
        assert_eq!(response.header("content-encoding"), "identity");
        assert_eq!(response.as_bytes().len(), 65_536);
    })
    .await;
}
