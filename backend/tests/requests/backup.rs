//! Backup e restauração das configurações.

use backend::app::App;

use chrono::Utc;
use loco_rs::{app::AppContext, testing::prelude::*, TestServer};
use netmonitor_core::models::_entities::{
    audit_logs, ci_runner_pools, database_connections, deploy_applications,
    deploy_github_connections, deploy_runs, deploy_targets, device_credentials, docker_transfers,
    event_outbox, image_update_policies, maintenance_windows, monitor_results, probes,
    scheduled_tasks, storage_destinations, system_backup_plan,
};
use netmonitor_core::{migrations::MigratorTrait, models::tables};
use netmonitor_nucleo::services::backup::{
    carryover::{CARRIED, RELINKED},
    in_flight, schedule,
    service::{BACKED_UP_TABLES, DEPENDENT_HISTORY},
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, Database, DatabaseBackend, DatabaseConnection,
    EntityTrait, PaginatorTrait, QueryFilter, Set, Statement,
};
use serde_json::{json, Value};
use serial_test::serial;

use super::prepare_data;

/// Os dispositivos **de rede** de uma resposta de `/api/devices`.
///
/// O Servidor NetMonitor é criado no boot e viaja no backup como qualquer
/// outro dispositivo — é exatamente o que a Fase 1 pede. Estes testes falam
/// sobre a configuração que o operador cadastrou, então o descartam aqui em
/// vez de fingir que ele não existe.
fn sem_o_do_sistema(lista: &serde_json::Value) -> Vec<&serde_json::Value> {
    lista
        .as_array()
        .expect("lista de dispositivos")
        .iter()
        // Duas formas para a mesma pergunta: a API devolve `isSystem`
        // (camelCase, §5.1) e o arquivo de backup carrega o `Model` cru, em
        // snake_case.
        .filter(|device| {
            device["isSystem"] != serde_json::Value::Bool(true) && device["system_key"].is_null()
        })
        .collect()
}

/// Cria um site, uma rede, um dispositivo e um monitor, e devolve o id do
/// dispositivo — o suficiente para exercitar o grafo de FKs no arquivo.
async fn semear(request: &TestServer) -> (i64, i64) {
    let site = request
        .post("/api/sites")
        .json(&serde_json::json!({ "name": "Matriz" }))
        .await;
    assert_eq!(site.status_code(), 201, "{}", site.text());
    let site: serde_json::Value = serde_json::from_str(&site.text()).unwrap();
    let site_id = site["id"].as_i64().unwrap();

    let device = request
        .post("/api/devices")
        .json(&serde_json::json!({
            "name": "rt-core", "type": "router", "ipAddress": "10.0.0.1", "siteId": site_id
        }))
        .await;
    assert_eq!(device.status_code(), 201, "{}", device.text());
    let device: serde_json::Value = serde_json::from_str(&device.text()).unwrap();
    let device_id = device["id"].as_i64().unwrap();

    let monitor = request
        .post("/api/monitors")
        .json(&serde_json::json!({
            "name": "Ping rt-core", "type": "ping", "deviceId": device_id,
            "configuration": { "host": "10.0.0.1" }
        }))
        .await;
    assert_eq!(monitor.status_code(), 201, "{}", monitor.text());

    (site_id, device_id)
}

/// O ciclo completo: exportar, destruir a configuração e restaurar.
///
/// O que o teste guarda é a promessa que dá sentido ao recurso — os **ids
/// voltam iguais**. Se a restauração renumerasse, todo link de topologia,
/// regra de alerta e monitor apontaria para o equipamento errado, e nada disso
/// apareceria como erro: apareceria como gráfico trocado.
#[tokio::test]
#[serial]
async fn exportar_e_restaurar_devolve_a_configuracao_com_os_mesmos_ids() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let session = prepare_data::init_user_login(&request, &ctx).await;
        let (header, value) = prepare_data::auth_header(&session.token);
        request.add_header(header, value);

        let (site_id, device_id) = semear(&request).await;

        let exported = request.get("/api/backup/export").await;
        assert_eq!(exported.status_code(), 200, "{}", exported.text());
        assert!(exported
            .headers()
            .get("content-disposition")
            .unwrap()
            .to_str()
            .unwrap()
            .contains("netmonitor-backup-"));
        let arquivo: serde_json::Value = serde_json::from_str(&exported.text()).unwrap();
        assert_eq!(arquivo["formatVersion"], 1);
        assert_eq!(arquivo["tables"]["sites"].as_array().unwrap().len(), 1);
        assert_eq!(sem_o_do_sistema(&arquivo["tables"]["devices"]).len(), 1);
        // Telemetria e contas de acesso não entram no arquivo.
        assert!(arquivo["tables"].get("metrics").is_none());
        assert!(arquivo["tables"].get("users").is_none());

        // A prévia lê o arquivo sem escrever nada.
        let preview = request.post("/api/backup/preview").json(&arquivo).await;
        assert_eq!(preview.status_code(), 200, "{}", preview.text());
        let preview: serde_json::Value = serde_json::from_str(&preview.text()).unwrap();
        assert!(preview["totalRows"].as_u64().unwrap() >= 3);

        // O operador apaga o site — e leva junto rede, dispositivo e monitor.
        assert_eq!(
            request
                .delete(&format!("/api/sites/{site_id}"))
                .await
                .status_code(),
            204
        );
        let vazio = request.get("/api/devices").await;
        let vazio: serde_json::Value = serde_json::from_str(&vazio.text()).unwrap();
        assert!(sem_o_do_sistema(&vazio).is_empty());

        let restored = request.post("/api/backup/restore").json(&arquivo).await;
        assert_eq!(restored.status_code(), 200, "{}", restored.text());

        // O dispositivo voltou com o mesmo id, e o vínculo com o site também.
        let device = request.get(&format!("/api/devices/{device_id}")).await;
        assert_eq!(device.status_code(), 200, "{}", device.text());
        let device: serde_json::Value = serde_json::from_str(&device.text()).unwrap();
        assert_eq!(device["name"], "rt-core");
        assert_eq!(device["siteId"].as_i64(), Some(site_id));

        // O monitor voltou apontando para o dispositivo certo. A coleta de
        // saúde do sistema também está na lista — ela é um monitor comum, e é
        // esse o ponto da Fase 2 —, então a asserção fala do monitor semeado.
        let monitors = request.get("/api/monitors").await;
        let monitors: serde_json::Value = serde_json::from_str(&monitors.text()).unwrap();
        let semeados: Vec<&serde_json::Value> = monitors
            .as_array()
            .unwrap()
            .iter()
            .filter(|monitor| monitor["type"] != "system_health")
            .collect();
        assert_eq!(semeados.len(), 1);
        assert_eq!(semeados[0]["deviceId"].as_i64(), Some(device_id));

        // Cadastrar depois da restauração não pode colidir com um id restaurado
        // — é o que a sequência realinhada garante no PostgreSQL.
        let novo = request
            .post("/api/sites")
            .json(&serde_json::json!({ "name": "Filial" }))
            .await;
        assert_eq!(novo.status_code(), 201, "{}", novo.text());
    })
    .await;
}

/// A restauração troca a configuração, mas não expulsa quem está logado.
///
/// `users` fica de fora do arquivo justamente para isto: restaurar um backup de
/// outra instalação não pode trocar as credenciais de quem está com a tela
/// aberta.
#[tokio::test]
#[serial]
async fn restaurar_nao_derruba_a_sessao_nem_apaga_usuarios() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let session = prepare_data::init_user_login(&request, &ctx).await;
        let (header, value) = prepare_data::auth_header(&session.token);
        request.add_header(header, value);

        let exported = request.get("/api/backup/export").await;
        let arquivo: serde_json::Value = serde_json::from_str(&exported.text()).unwrap();
        assert_eq!(
            request
                .post("/api/backup/restore")
                .json(&arquivo)
                .await
                .status_code(),
            200
        );

        // Mesmo token, mesma sessão.
        assert_eq!(request.get("/api/sites").await.status_code(), 200);
        let usuarios = netmonitor_core::models::users::Entity::find()
            .count(&ctx.db)
            .await
            .unwrap();
        assert!(usuarios >= 1, "a restauração apagou os usuários");
    })
    .await;
}

/// Histórico pendurado em dispositivo restaurado é apagado, não reaproveitado.
///
/// Sem isso, um `monitor_results` antigo continuaria colado ao id do monitor —
/// que depois da restauração pode ser de outro equipamento. O gráfico mostraria
/// medição do vizinho sem nenhum sinal de erro.
#[tokio::test]
#[serial]
async fn restaurar_limpa_o_historico_dependente() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let session = prepare_data::init_user_login(&request, &ctx).await;
        let (header, value) = prepare_data::auth_header(&session.token);
        request.add_header(header, value);

        semear(&request).await;
        let monitors = request.get("/api/monitors").await;
        let monitors: serde_json::Value = serde_json::from_str(&monitors.text()).unwrap();
        let monitor_id = monitors[0]["id"].as_i64().unwrap();

        monitor_results::ActiveModel {
            monitor_id: Set(monitor_id),
            status: Set("up".into()),
            started_at: Set(Utc::now().into()),
            finished_at: Set(Utc::now().into()),
            duration_ms: Set(12),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .expect("gravar resultado");

        let exported = request.get("/api/backup/export").await;
        let arquivo: serde_json::Value = serde_json::from_str(&exported.text()).unwrap();
        assert_eq!(
            request
                .post("/api/backup/restore")
                .json(&arquivo)
                .await
                .status_code(),
            200
        );

        let restantes = monitor_results::Entity::find()
            .count(&ctx.db)
            .await
            .unwrap();
        assert_eq!(restantes, 0, "o histórico sobreviveu à restauração");
    })
    .await;
}

/// Um arquivo de versão desconhecida é recusado **antes** de apagar qualquer
/// coisa — restaurar é destrutivo, e falhar no meio é o pior desfecho.
#[tokio::test]
#[serial]
async fn arquivo_de_versao_desconhecida_e_recusado_sem_tocar_no_banco() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let session = prepare_data::init_user_login(&request, &ctx).await;
        let (header, value) = prepare_data::auth_header(&session.token);
        request.add_header(header, value);

        semear(&request).await;

        let recusado = request
            .post("/api/backup/restore")
            .json(&serde_json::json!({
                "formatVersion": 99, "appVersion": "futuro",
                "generatedAt": "2030-01-01T00:00:00Z", "tables": {}
            }))
            .await;
        assert_eq!(recusado.status_code(), 422, "{}", recusado.text());

        let devices = request.get("/api/devices").await;
        let devices: serde_json::Value = serde_json::from_str(&devices.text()).unwrap();
        assert_eq!(sem_o_do_sistema(&devices).len(), 1);
    })
    .await;
}

/// Sem JWT não se exporta nem se restaura — o arquivo carrega `token_hash` de
/// probe, community SNMP e as chaves cifradas da VPN.
#[tokio::test]
#[serial]
async fn backup_exige_autenticacao() {
    request_with_config::<App, _, _>(RequestConfig::default(), |request, _ctx| async move {
        assert_eq!(request.get("/api/backup/export").await.status_code(), 401);
        assert_eq!(
            request
                .post("/api/backup/restore")
                .json(&serde_json::json!({}))
                .await
                .status_code(),
            401
        );
    })
    .await;
}

/// O `.json.gz` do backup completo, aberto para o teste olhar dentro.
async fn descomprimir(gz: &[u8]) -> serde_json::Value {
    serde_json::from_slice(&texto_do_completo(gz).await).expect("JSON do backup completo")
}

/// O JSON como o sistema o gravou, com as chaves na ordem dele.
async fn texto_do_completo(gz: &[u8]) -> Vec<u8> {
    use tokio::io::AsyncReadExt;
    let mut json = Vec::new();
    async_compression::tokio::bufread::GzipDecoder::new(gz)
        .read_to_end(&mut json)
        .await
        .expect("gzip do backup completo");
    json
}

/// O backup completo leva os bancos inteiros — usuários e histórico
/// inclusive — e volta pelo mesmo `restore` da configuração, com os ids.
#[tokio::test]
#[serial]
async fn backup_completo_volta_com_usuarios_e_historico() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let session = prepare_data::init_user_login(&request, &ctx).await;
        let (header, value) = prepare_data::auth_header(&session.token);
        request.add_header(header, value);

        let (site_id, device_id) = semear(&request).await;
        let monitors = request.get("/api/monitors").await;
        let monitors: serde_json::Value = serde_json::from_str(&monitors.text()).unwrap();
        let monitor_id = monitors
            .as_array()
            .unwrap()
            .iter()
            .find(|monitor| monitor["type"] != "system_health")
            .and_then(|monitor| monitor["id"].as_i64())
            .unwrap();
        monitor_results::ActiveModel {
            monitor_id: Set(monitor_id),
            status: Set("up".into()),
            started_at: Set(Utc::now().into()),
            finished_at: Set(Utc::now().into()),
            duration_ms: Set(12),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .expect("gravar resultado");

        let baixado = request.get("/api/backup/full").await;
        assert_eq!(baixado.status_code(), 200, "{}", baixado.text());
        let headers = baixado.headers();
        assert_eq!(headers.get("content-type").unwrap(), "application/gzip");
        assert!(headers
            .get("content-disposition")
            .unwrap()
            .to_str()
            .unwrap()
            .contains("netmonitor-backup-completo-"));
        let gz = baixado.as_bytes().to_vec();
        let arquivo = descomprimir(&gz).await;
        assert_eq!(arquivo["formatVersion"], 1);
        assert_eq!(arquivo["scope"], "full");
        assert!(!arquivo["tables"]["users"].as_array().unwrap().is_empty());
        assert_eq!(
            arquivo["tables"]["monitor_results"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        // Filas de entrega ficam de fora: voltar com elas reenviaria tudo.
        assert!(arquivo["tables"].get("notification_outbox").is_none());

        // A prévia lê o `.json.gz` cru e diz que é o completo.
        let previa = request
            .post("/api/backup/preview")
            .bytes(gz.clone().into())
            .await;
        assert_eq!(previa.status_code(), 200, "{}", previa.text());
        let previa: serde_json::Value = serde_json::from_str(&previa.text()).unwrap();
        assert_eq!(previa["scope"], "full");
        let usuarios = previa["tables"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["table"] == "users")
            .expect("usuários na prévia");
        assert_eq!(usuarios["label"], "Usuários");

        // Some tudo o que o operador cadastrou, e o histórico junto.
        assert_eq!(
            request
                .delete(&format!("/api/sites/{site_id}"))
                .await
                .status_code(),
            204
        );
        monitor_results::Entity::delete_many()
            .exec(&ctx.db)
            .await
            .unwrap();

        let restaurado = request.post("/api/backup/restore").bytes(gz.into()).await;
        assert_eq!(restaurado.status_code(), 200, "{}", restaurado.text());
        let restaurado: serde_json::Value = serde_json::from_str(&restaurado.text()).unwrap();
        assert_eq!(restaurado["counts"]["scope"], "full");
        // A conta de quem restaurou está no backup: a sessão continua.
        assert_eq!(restaurado["signInAgain"], false);
        assert_eq!(request.get("/api/sites").await.status_code(), 200);

        let device = request.get(&format!("/api/devices/{device_id}")).await;
        assert_eq!(device.status_code(), 200, "{}", device.text());
        let device: serde_json::Value = serde_json::from_str(&device.text()).unwrap();
        assert_eq!(device["siteId"].as_i64(), Some(site_id));
        let historico = monitor_results::Entity::find()
            .count(&ctx.db)
            .await
            .unwrap();
        assert_eq!(historico, 1, "o histórico não voltou");

        // A sequência realinhada aceita um cadastro novo.
        let novo = request
            .post("/api/sites")
            .json(&serde_json::json!({ "name": "Filial" }))
            .await;
        assert_eq!(novo.status_code(), 201, "{}", novo.text());
    })
    .await;
}

/// Um completo sem administrador ativo deixaria todo mundo do lado de fora:
/// é recusado antes do `COMMIT`, e o banco fica como estava.
#[tokio::test]
#[serial]
async fn backup_completo_sem_administrador_e_recusado_sem_tocar_no_banco() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let session = prepare_data::init_user_login(&request, &ctx).await;
        let (header, value) = prepare_data::auth_header(&session.token);
        request.add_header(header, value);
        semear(&request).await;

        let sem_admin = serde_json::json!({
            "formatVersion": 1, "appVersion": "teste", "scope": "full",
            "tables": { "users": [], "sites": [] }
        });
        let recusado = request
            .post("/api/backup/restore")
            .bytes(serde_json::to_vec(&sem_admin).unwrap().into())
            .await;
        assert_eq!(recusado.status_code(), 422, "{}", recusado.text());
        assert!(recusado.text().contains("administrador"));

        // Nada mudou: o mesmo login vale e o cadastro continua lá.
        let devices = request.get("/api/devices").await;
        assert_eq!(devices.status_code(), 200);
        let devices: serde_json::Value = serde_json::from_str(&devices.text()).unwrap();
        assert_eq!(sem_o_do_sistema(&devices).len(), 1);
    })
    .await;
}

/// Arquivo que nem é JSON, ou sem a versão do formato, é recusado com
/// mensagem, sem apagar nada.
#[tokio::test]
#[serial]
async fn arquivo_que_nao_e_backup_e_recusado() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let session = prepare_data::init_user_login(&request, &ctx).await;
        let (header, value) = prepare_data::auth_header(&session.token);
        request.add_header(header, value);
        semear(&request).await;

        for corpo in [&b"isto nao e json"[..], &br#"{"tables":{}}"#[..]] {
            let recusado = request
                .post("/api/backup/restore")
                .bytes(corpo.to_vec().into())
                .await;
            assert_eq!(recusado.status_code(), 422, "{}", recusado.text());
        }
        let devices = request.get("/api/devices").await;
        let devices: serde_json::Value = serde_json::from_str(&devices.text()).unwrap();
        assert_eq!(sem_o_do_sistema(&devices).len(), 1);
    })
    .await;
}

/// O completo leva senhas com hash e segredos: só com login.
#[tokio::test]
#[serial]
async fn backup_completo_exige_autenticacao() {
    request_with_config::<App, _, _>(RequestConfig::default(), |request, _ctx| async move {
        assert_eq!(request.get("/api/backup/full").await.status_code(), 401);
    })
    .await;
}

/// O que mora fora do arquivo de configuração e aponta para dentro dele.
struct Dependentes {
    probe: i64,
    pool: i64,
    politica: i64,
    janela: i64,
    credencial: i64,
    aplicacao: i64,
    alvo: i64,
    conexao: i64,
    tarefa: i64,
}

async fn semear_dependentes(db: &DatabaseConnection, device_id: i64) -> Dependentes {
    let probe = probes::ActiveModel {
        name: Set("srv-01".into()),
        token_hash: Set("hash".into()),
        status: Set("online".into()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("agente")
    .id;
    let github = deploy_github_connections::ActiveModel {
        account_login: Set("acme".into()),
        account_type: Set("Organization".into()),
        app_id: Set(1),
        app_slug: Set("netmonitor-acme".into()),
        client_id: Set("c".into()),
        private_key_encrypted: Set("x".into()),
        can_write: Set(true),
        can_manage_runners: Set(true),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("conexão do GitHub")
    .id;
    let pool = ci_runner_pools::ActiveModel {
        name: Set("runners".into()),
        probe_id: Set(probe),
        github_connection_id: Set(github),
        scope: Set("repository".into()),
        repository: Set(Some("acme/app".into())),
        labels: Set("netmonitor".into()),
        image: Set("runner:latest".into()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("pool")
    .id;
    let politica = image_update_policies::ActiveModel {
        probe_id: Set(probe),
        scope: Set("container".into()),
        target: Set("web".into()),
        mode: Set("notify".into()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("política")
    .id;
    let janela = maintenance_windows::ActiveModel {
        device_id: Set(Some(device_id)),
        name: Set("Troca do switch".into()),
        starts_at: Set(Utc::now().into()),
        ends_at: Set((Utc::now() + chrono::Duration::hours(2)).into()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("janela")
    .id;
    let credencial = device_credentials::ActiveModel {
        device_id: Set(device_id),
        kind: Set("ssh".into()),
        username: Set("admin".into()),
        secret_encrypted: Set(Some("cifrado".into())),
        storage: Set("vault".into()),
        via_probe_id: Set(Some(probe)),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("credencial")
    .id;
    let aplicacao = deploy_applications::ActiveModel {
        name: Set("App".into()),
        slug: Set("app".into()),
        repository: Set("acme/app".into()),
        github_connection_id: Set(Some(github)),
        compose_files: Set(json!(["docker-compose.yml"])),
        image_tag_variable: Set("IMAGE_TAG".into()),
        images: Set(json!([])),
        rollout: Set("sequential".into()),
        build_probe_id: Set(Some(probe)),
        build_args: Set(json!({})),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("aplicação")
    .id;
    let alvo = deploy_targets::ActiveModel {
        application_id: Set(aplicacao),
        name: Set("Produção".into()),
        probe_id: Set(Some(probe)),
        project: Set("app".into()),
        reference: Set("main".into()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("alvo")
    .id;
    let conexao = database_connections::ActiveModel {
        name: Set("ERP".into()),
        engine: Set("postgres".into()),
        host: Set("db".into()),
        port: Set(5432),
        username: Set("u".into()),
        password_encrypted: Set("x".into()),
        ssl_mode: Set("disable".into()),
        databases: Set(json!(["erp"])),
        via_probe_id: Set(Some(probe)),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("conexão de banco")
    .id;
    let tarefa = scheduled_tasks::ActiveModel {
        name: Set("Relatório".into()),
        tool: Set("ping_host".into()),
        arguments: Set(json!({ "deviceId": device_id })),
        cron: Set("0 8 * * *".into()),
        enabled: Set(true),
        origin: Set("user".into()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("tarefa")
    .id;
    Dependentes {
        probe,
        pool,
        politica,
        janela,
        credencial,
        aplicacao,
        alvo,
        conexao,
        tarefa,
    }
}

async fn entrar(request: &mut TestServer, ctx: &AppContext) {
    let session = prepare_data::init_user_login(request, ctx).await;
    let (header, value) = prepare_data::auth_header(&session.token);
    request.add_header(header, value);
}

fn corpo(text: &str) -> Value {
    serde_json::from_str(text).expect("corpo JSON")
}

fn avisos(resposta: &Value) -> String {
    resposta["counts"]["warnings"]
        .as_array()
        .expect("avisos")
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Restaurar a configuração **no mesmo servidor** não leva embora o que o
/// arquivo não guarda: antes, as FKs apagavam em cascata pools, políticas,
/// janelas e senhas, e os alvos de deploy e os bancos perdiam o agente.
#[tokio::test]
#[serial]
async fn restaurar_a_configuracao_preserva_o_que_nao_esta_no_arquivo() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        entrar(&mut request, &ctx).await;
        let (_, device_id) = semear(&request).await;
        let d = semear_dependentes(&ctx.db, device_id).await;
        let arquivo = corpo(&request.get("/api/backup/export").await.text());

        let restaurado = request.post("/api/backup/restore").json(&arquivo).await;
        assert_eq!(restaurado.status_code(), 200, "{}", restaurado.text());

        let db = &ctx.db;
        assert!(ci_runner_pools::Entity::find_by_id(d.pool)
            .one(db)
            .await
            .unwrap()
            .is_some());
        assert!(image_update_policies::Entity::find_by_id(d.politica)
            .one(db)
            .await
            .unwrap()
            .is_some());
        assert!(maintenance_windows::Entity::find_by_id(d.janela)
            .one(db)
            .await
            .unwrap()
            .is_some());
        let credencial = device_credentials::Entity::find_by_id(d.credencial)
            .one(db)
            .await
            .unwrap()
            .expect("a senha do equipamento sumiu");
        assert_eq!(credencial.secret_encrypted.as_deref(), Some("cifrado"));
        assert_eq!(credencial.via_probe_id, Some(d.probe));
        let alvo = deploy_targets::Entity::find_by_id(d.alvo)
            .one(db)
            .await
            .unwrap()
            .expect("alvo");
        assert_eq!(alvo.probe_id, Some(d.probe));
        let aplicacao = deploy_applications::Entity::find_by_id(d.aplicacao)
            .one(db)
            .await
            .unwrap()
            .expect("aplicação");
        assert_eq!(aplicacao.build_probe_id, Some(d.probe));
        let conexao = database_connections::Entity::find_by_id(d.conexao)
            .one(db)
            .await
            .unwrap()
            .expect("conexão");
        assert_eq!(conexao.via_probe_id, Some(d.probe));
        let tarefa = scheduled_tasks::Entity::find_by_id(d.tarefa)
            .one(db)
            .await
            .unwrap()
            .expect("a tarefa agendada sumiu");
        assert!(tarefa.enabled);
    })
    .await;
}

/// O mesmo id com outra data de criação é de **outra instalação**: o vínculo
/// não volta (o deploy iria para o servidor errado), e a resposta conta.
#[tokio::test]
#[serial]
async fn restaurar_a_configuracao_de_outra_instalacao_nao_religa_ids_alheios() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        entrar(&mut request, &ctx).await;
        let (_, device_id) = semear(&request).await;
        let d = semear_dependentes(&ctx.db, device_id).await;
        let mut arquivo = corpo(&request.get("/api/backup/export").await.text());
        for tabela in ["probes", "devices"] {
            for linha in arquivo["tables"][tabela].as_array_mut().unwrap() {
                linha["created_at"] = json!("2020-01-01T00:00:00+00:00");
            }
        }

        let restaurado = request.post("/api/backup/restore").json(&arquivo).await;
        assert_eq!(restaurado.status_code(), 200, "{}", restaurado.text());
        let avisos = avisos(&corpo(&restaurado.text()));
        assert!(avisos.contains("foram removidos"), "{avisos}");
        assert!(avisos.contains("Ficaram sem o agente"), "{avisos}");

        let db = &ctx.db;
        assert_eq!(ci_runner_pools::Entity::find().count(db).await.unwrap(), 0);
        assert_eq!(
            device_credentials::Entity::find().count(db).await.unwrap(),
            0
        );
        let alvo = deploy_targets::Entity::find_by_id(d.alvo)
            .one(db)
            .await
            .unwrap()
            .expect("o alvo fica, sem o agente");
        assert_eq!(alvo.probe_id, None);
        let tarefa = scheduled_tasks::Entity::find_by_id(d.tarefa)
            .one(db)
            .await
            .unwrap()
            .expect("a tarefa fica, desligada");
        assert!(!tarefa.enabled);
    })
    .await;
}

/// Um arquivo com o cabeçalho e nenhuma tabela passava, e apagava tudo.
#[tokio::test]
#[serial]
async fn arquivo_sem_nenhuma_tabela_e_recusado_sem_tocar_no_banco() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        entrar(&mut request, &ctx).await;
        semear(&request).await;
        for arquivo in [
            json!({ "formatVersion": 1 }),
            json!({ "formatVersion": 1, "tables": {} }),
            json!({ "formatVersion": 1, "tables": { "outra_coisa": [{ "id": 1 }] } }),
        ] {
            for rota in ["/api/backup/preview", "/api/backup/restore"] {
                let recusado = request.post(rota).json(&arquivo).await;
                assert_eq!(recusado.status_code(), 422, "{rota}: {}", recusado.text());
            }
        }
        let devices = corpo(&request.get("/api/devices").await.text());
        assert_eq!(sem_o_do_sistema(&devices).len(), 1);
    })
    .await;
}

/// Um arquivo grande recusado logo no cabeçalho responde com o motivo: a
/// conexão era fechada com o envio no meio, e o operador via "falha de rede".
#[tokio::test]
#[serial]
async fn arquivo_grande_recusado_responde_o_motivo() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        entrar(&mut request, &ctx).await;
        let mut arquivo = br#"{"formatVersion":99,"tables":{"sites":[]},"sobra":""#.to_vec();
        arquivo.resize(32 * 1024 * 1024, b'x');
        arquivo.extend_from_slice(br#""}"#);
        let recusado = request
            .post("/api/backup/restore")
            .bytes(arquivo.into())
            .await;
        assert_eq!(recusado.status_code(), 422, "{}", recusado.text());
        assert!(recusado.text().contains("versão 99"), "{}", recusado.text());
    })
    .await;
}

/// O completo de uma versão sem a coluna `can_manage_runners` (não nula) volta
/// com o padrão do banco, e o que estava em andamento volta encerrado.
#[tokio::test]
#[serial]
async fn completo_antigo_volta_e_nao_retoma_operacoes() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        entrar(&mut request, &ctx).await;
        let (_, device_id) = semear(&request).await;
        let d = semear_dependentes(&ctx.db, device_id).await;
        deploy_runs::ActiveModel {
            application_id: Set(d.aplicacao),
            target_id: Set(d.alvo),
            trigger: Set("manual".into()),
            commit_sha: Set("abc".into()),
            image_tag: Set("sha-abc".into()),
            status: Set("queued".into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .expect("deploy na fila");
        docker_transfers::ActiveModel {
            kind: Set("project".into()),
            mode: Set("move".into()),
            copy_method: Set("volume".into()),
            status: Set("running".into()),
            source_host_key: Set("agent-1".into()),
            source_host_name: Set("a".into()),
            source_ref: Set("app".into()),
            target_host_key: Set("agent-2".into()),
            target_host_name: Set("b".into()),
            target_project: Set("app".into()),
            spec: Set("{}".into()),
            compose_encrypted: Set("x".into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .expect("migração em andamento");

        let gz = request.get("/api/backup/full").await.as_bytes().to_vec();
        let mut arquivo = descomprimir(&gz).await;
        for linha in arquivo["tables"]["deploy_github_connections"]
            .as_array_mut()
            .unwrap()
        {
            linha.as_object_mut().unwrap().remove("can_manage_runners");
        }

        // O cabeçalho vem antes das tabelas, como o sistema grava.
        let texto = format!(
            r#"{{"formatVersion":1,"scope":"full","tables":{},"logTables":{}}}"#,
            arquivo["tables"], arquivo["logTables"]
        );
        let restaurado = request
            .post("/api/backup/restore")
            .bytes(texto.into_bytes().into())
            .await;
        assert_eq!(restaurado.status_code(), 200, "{}", restaurado.text());
        assert!(avisos(&corpo(&restaurado.text())).contains("encerradas"));

        let github = deploy_github_connections::Entity::find()
            .one(&ctx.db)
            .await
            .unwrap()
            .expect("conexão do GitHub");
        assert!(!github.can_manage_runners);
        let deploy = deploy_runs::Entity::find()
            .one(&ctx.db)
            .await
            .unwrap()
            .expect("deploy");
        assert_eq!(deploy.status, "cancelled");
        assert_eq!(deploy.error.as_deref(), Some(in_flight::REASON));
        assert!(deploy.finished_at.is_some());
        let migracao = docker_transfers::Entity::find()
            .one(&ctx.db)
            .await
            .unwrap()
            .expect("migração");
        assert_eq!(migracao.status, "failed");
    })
    .await;
}

/// Excluir o destino zera o vínculo no plano: o automático parava em silêncio.
#[tokio::test]
#[serial]
async fn plano_que_perdeu_o_destino_avisa_uma_vez() {
    request_with_config::<App, _, _>(RequestConfig::default(), |_request, ctx| async move {
        netmonitor_nucleo::services::backup::plan::get(&ctx.db)
            .await
            .expect("plano");
        system_backup_plan::Entity::update_many()
            .col_expr(
                system_backup_plan::Column::BackupEnabled,
                sea_orm::sea_query::Expr::value(true),
            )
            .exec(&ctx.db)
            .await
            .unwrap();
        for _ in 0..2 {
            schedule::run_due(&ctx, Utc::now()).await.expect("ciclo");
        }
        let plano = system_backup_plan::Entity::find()
            .one(&ctx.db)
            .await
            .unwrap()
            .expect("plano");
        assert_eq!(plano.last_backup_status.as_deref(), Some("failed"));
        assert!(plano.last_backup_error.unwrap().contains("excluído"));
        let publicados = event_outbox::Entity::find()
            .filter(event_outbox::Column::Type.eq("backup:failed"))
            .count(&ctx.db)
            .await
            .unwrap();
        assert_eq!(publicados, 1);
    })
    .await;
}

/// Com destino no plano, a configuração anterior é guardada antes de apagar, e
/// restaurá-la desfaz a troca. Um completo largado na pasta não passa por cópia
/// de configuração. O download fica na auditoria.
#[tokio::test]
#[serial]
async fn restaurar_guarda_a_configuracao_anterior_no_destino() {
    let raiz = tempfile::tempdir().expect("temporário");
    std::env::set_var("STORAGE_LOCAL_ROOT", raiz.path());
    let pasta = raiz.path().join("copias/netmonitor-backups");
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        entrar(&mut request, &ctx).await;
        let (site_id, _) = semear(&request).await;
        let criado = request
            .post("/api/storages")
            .json(&json!({
                "name": "Disco", "provider": "local",
                "config": { "type": "local", "basePath": "copias" }
            }))
            .await;
        assert_eq!(criado.status_code(), 201, "{}", criado.text());
        let destino = storage_destinations::Entity::find()
            .one(&ctx.db)
            .await
            .unwrap()
            .expect("destino")
            .id;
        let plano = request
            .put("/api/backup/system")
            .json(&json!({
                "storageDestinationId": destino, "backupEnabled": false,
                "backupIntervalHours": 24, "backupRetention": 7
            }))
            .await;
        assert_eq!(plano.status_code(), 200, "{}", plano.text());

        let mut arquivo = corpo(&request.get("/api/backup/export").await.text());
        let auditado = audit_logs::Entity::find()
            .filter(audit_logs::Column::Description.contains("baixado"))
            .count(&ctx.db)
            .await
            .unwrap();
        assert_eq!(auditado, 1);

        arquivo["tables"]["sites"][0]["name"] = json!("Trocado");
        let restaurado = request.post("/api/backup/restore").json(&arquivo).await;
        assert_eq!(restaurado.status_code(), 200, "{}", restaurado.text());
        // Quem leu o plano no meio da restauração o viu "em andamento".
        let avisos_do_plano = event_outbox::Entity::find()
            .filter(event_outbox::Column::Type.eq("backup_plan:updated"))
            .count(&ctx.db)
            .await
            .unwrap();
        assert_eq!(avisos_do_plano, 1, "a troca do plano saiu com o histórico");
        let copia = corpo(&restaurado.text())["counts"]["safetyCopy"]
            .as_str()
            .expect("cópia de segurança")
            .to_owned();
        let trocado = request.get(&format!("/api/sites/{site_id}")).await;
        assert!(trocado.text().contains("Trocado"));

        let copias = corpo(&request.get("/api/backup/system/copies").await.text());
        let entrada = copias
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["key"].as_str().unwrap().ends_with(&copia))
            .expect("a cópia aparece na lista")
            .clone();
        assert_eq!(entrada["sameInstallation"], json!(true));
        let desfeito = request
            .post("/api/backup/system/copies/restore")
            .json(&json!({ "storageDestinationId": destino, "key": entrada["key"] }))
            .await;
        assert_eq!(desfeito.status_code(), 200, "{}", desfeito.text());
        let voltou = request.get(&format!("/api/sites/{site_id}")).await;
        assert!(voltou.text().contains("Matriz"), "{}", voltou.text());

        let nome = "netmonitor-backup-20200101-000000.json";
        std::fs::write(
            pasta.join(nome),
            json!({ "formatVersion": 1, "scope": "full", "tables": { "users": [] } }).to_string(),
        )
        .unwrap();
        let recusado = request
            .post("/api/backup/system/copies/restore")
            .json(&json!({
                "storageDestinationId": destino,
                "key": format!("netmonitor-backups/{nome}")
            }))
            .await;
        assert_eq!(recusado.status_code(), 422, "{}", recusado.text());
    })
    .await;
    std::env::remove_var("STORAGE_LOCAL_ROOT");
}

/// A retenção protege as cópias de uma central recém-refeita e vazia, mas vale
/// na que só tem a área Servidores: ali não há site nem equipamento.
#[tokio::test]
#[serial]
async fn retencao_espera_o_primeiro_cadastro_de_qualquer_area() {
    let raiz = tempfile::tempdir().expect("temporário");
    std::env::set_var("STORAGE_LOCAL_ROOT", raiz.path());
    let pasta = raiz.path().join("copias/netmonitor-backups");
    std::fs::create_dir_all(&pasta).unwrap();
    let antiga = pasta.join("netmonitor-backup-20200101-000000.json");
    std::fs::write(&antiga, "{}").unwrap();
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        entrar(&mut request, &ctx).await;
        let criado = request
            .post("/api/storages")
            .json(&json!({
                "name": "Disco", "provider": "local",
                "config": { "type": "local", "basePath": "copias" }
            }))
            .await;
        assert_eq!(criado.status_code(), 201, "{}", criado.text());
        let destino = corpo(&criado.text())["id"].as_i64().unwrap();
        let plano = request
            .put("/api/backup/system")
            .json(&json!({
                "storageDestinationId": destino, "backupEnabled": false,
                "backupIntervalHours": 24, "backupRetention": 1
            }))
            .await;
        assert_eq!(plano.status_code(), 200, "{}", plano.text());

        let vazia = request.post("/api/backup/system/run").await;
        assert_eq!(vazia.status_code(), 201, "{}", vazia.text());
        assert_eq!(corpo(&vazia.text())["pruned"], json!(0));
        assert!(antiga.exists(), "a central vazia apagou a cópia antiga");

        let banco = request
            .post("/api/databases")
            .json(&json!({
                "name": "ERP", "engine": "postgres", "host": "127.0.0.1", "port": 5432,
                "username": "u", "password": "x", "sslMode": "disable", "databases": [],
                "storageDestinationId": null, "backupEnabled": false,
                "backupIntervalHours": 24, "backupRetention": 7
            }))
            .await;
        assert_eq!(banco.status_code(), 201, "{}", banco.text());
        // O nome da cópia tem precisão de segundo.
        tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
        let cheia = request.post("/api/backup/system/run").await;
        assert_eq!(cheia.status_code(), 201, "{}", cheia.text());
        assert!(!antiga.exists(), "sem retenção na central só de Servidores");
    })
    .await;
    std::env::remove_var("STORAGE_LOCAL_ROOT");
}

/// Uma FK do banco migrado.
struct Fk {
    filha: String,
    coluna: String,
    pai: String,
    cascata: bool,
}

async fn fks(db: &DatabaseConnection) -> Vec<Fk> {
    let backend = db.get_database_backend();
    let sql = if backend == DatabaseBackend::Postgres {
        "SELECT c.conrelid::regclass::text AS filha, a.attname::text AS coluna, \
                c.confrelid::regclass::text AS pai, \
                CASE c.confdeltype WHEN 'n' THEN 'SET NULL' ELSE 'CASCADE' END AS acao \
         FROM pg_constraint c \
         JOIN pg_attribute a ON a.attrelid = c.conrelid AND a.attnum = c.conkey[1] \
         WHERE c.contype = 'f'"
    } else {
        "SELECT m.name AS filha, f.\"from\" AS coluna, f.\"table\" AS pai, f.on_delete AS acao \
         FROM sqlite_master m, pragma_foreign_key_list(m.name) f WHERE m.type = 'table'"
    };
    db.query_all_raw(Statement::from_string(backend, sql))
        .await
        .expect("FKs do esquema")
        .into_iter()
        .map(|row| Fk {
            filha: row.try_get("", "filha").unwrap(),
            coluna: row.try_get("", "coluna").unwrap(),
            pai: row.try_get("", "pai").unwrap(),
            cascata: row.try_get::<String>("", "acao").unwrap() != "SET NULL",
        })
        .collect()
}

/// Guarda do catálogo contra o banco **migrado**, não contra outra lista: uma
/// tabela nova esquecida em `CREATION_ORDER` ficaria fora do completo, e uma FK
/// nova para a configuração voltaria a apagar dados na restauração.
#[tokio::test]
#[serial]
async fn toda_tabela_e_toda_fk_do_esquema_tem_destino_no_backup() {
    request_with_config::<App, _, _>(RequestConfig::default(), |_request, ctx| async move {
        let existentes = tables::existing_tables(&ctx.db).await.expect("tabelas");
        let conhecidas = tables::CREATION_ORDER
            .iter()
            .chain(tables::LOG_TABLES.iter())
            .chain(["seaql_migrations"].iter());
        let conhecidas: std::collections::HashSet<&str> = conhecidas.copied().collect();
        let mut esquecidas: Vec<&String> = existentes
            .iter()
            .filter(|t| !conhecidas.contains(t.as_str()) && !t.starts_with("sqlite_"))
            // Tabelas do Loco (`pg_loco_queue` e afins) e do FTS não são dados.
            .filter(|t| !t.contains("loco") && !t.starts_with("device_logs_"))
            .collect();
        esquecidas.sort();
        assert!(
            esquecidas.is_empty(),
            "declare em CREATION_ORDER e no catálogo do backup: {esquecidas:?}"
        );

        let substituida = |t: &str| BACKED_UP_TABLES.contains(&t) || DEPENDENT_HISTORY.contains(&t);
        let todas = fks(&ctx.db).await;
        assert!(!todas.is_empty());
        for fk in todas {
            let some = substituida(&fk.pai) || CARRIED.iter().any(|c| c.name == fk.pai);
            if !some || substituida(&fk.filha) {
                continue;
            }
            let segurada = CARRIED.iter().any(|c| {
                c.name == fk.filha
                    && c.references.iter().any(|r| {
                        r.column == fk.coluna && r.parent == fk.pai && r.required == fk.cascata
                    })
            });
            let religada = !fk.cascata
                && RELINKED
                    .iter()
                    .any(|(t, r)| *t == fk.filha && r.column == fk.coluna && r.parent == fk.pai);
            assert!(
                segurada || religada,
                "restaurar a configuração mexe em {}.{} (FK para {}): declare em \
                 carryover::CARRIED/RELINKED ou em DEPENDENT_HISTORY",
                fk.filha,
                fk.coluna,
                fk.pai
            );
        }
    })
    .await;
}

/// A ida e volta do completo num PostgreSQL de verdade, com o banco de logs à
/// parte: o tempo limite de transação ociosa (5 min no compose; aqui, meio
/// segundo) não derruba a que espera, e a sequência não devolve o id de quem
/// existiu depois do backup.
///
/// Roda só com `NM_TEST_POSTGRES_URL` (servidor descartável) e `--ignored`.
#[tokio::test]
#[serial]
#[ignore = "precisa de NM_TEST_POSTGRES_URL"]
async fn completo_no_postgres_com_logs_a_parte() {
    use futures::StreamExt;
    use netmonitor_core::{
        memory::IdKeyedMemories,
        models::_entities::{sites, users},
    };
    use netmonitor_nucleo::services::{
        backup::{archive, restore},
        syslog,
    };
    use tokio::io::AsyncWriteExt;

    let base = std::env::var("NM_TEST_POSTGRES_URL").expect("NM_TEST_POSTGRES_URL");
    let (servidor, _) = base.rsplit_once('/').expect("URL com o banco no fim");
    let admin = Database::connect(&base).await.expect("PostgreSQL");
    let nomes = ["principal", "logs"].map(|p| format!("nm_bk_{p}_{}", std::process::id()));
    for nome in &nomes {
        for sql in [
            format!("CREATE DATABASE {nome}"),
            format!("ALTER DATABASE {nome} SET idle_in_transaction_session_timeout = '500ms'"),
        ] {
            admin.execute_unprepared(&sql).await.expect("banco");
        }
    }
    let url_logs = format!("{servidor}/{}", nomes[1]);
    std::env::set_var("SYSLOG_DB_URL", &url_logs);
    let db = Database::connect(format!("{servidor}/{}", nomes[0]))
        .await
        .expect("principal");
    backend::migrator::Migrator::up(&db, None)
        .await
        .expect("migrar");
    let logs = syslog::db::connect(&url_logs).await.expect("logs").0;

    users::ActiveModel {
        email: Set("a@x".into()),
        name: Set("Admin".into()),
        password: Set("h".into()),
        role: Set("admin".into()),
        active: Set(true),
        pid: Set(uuid::Uuid::new_v4()),
        api_key: Set("k".into()),
        ..Default::default()
    }
    .insert(&db)
    .await
    .expect("administrador");
    let site = |nome: &str| sites::ActiveModel {
        name: Set(nome.into()),
        ..Default::default()
    };
    site("Matriz").insert(&db).await.expect("site");
    logs.execute_unprepared(
        "INSERT INTO device_logs (source_ip, received_at, message) \
         VALUES ('10.0.0.1', now(), 'antes do backup')",
    )
    .await
    .expect("log");

    let mut gz = Vec::new();
    let fluxo = archive::export_full(db.clone(), Some(logs.clone()), "teste".into()).unwrap();
    futures::pin_mut!(fluxo);
    while let Some(pedaco) = fluxo.next().await {
        gz.extend_from_slice(&pedaco.expect("exportação"));
    }
    let arquivo = texto_do_completo(&gz).await;
    let depois = site("Depois do backup").insert(&db).await.expect("site").id;

    // Um envio lento: parado, no meio, por mais que o tempo limite.
    let (mut envio, leitura) = tokio::io::duplex(64);
    let enviar = tokio::spawn(async move {
        let (inicio, fim) = arquivo.split_at(arquivo.len() / 2);
        // Recusado no meio, o envio quebra: quem conta é o resultado abaixo.
        let _ = envio.write_all(inicio).await;
        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
        let _ = envio.write_all(fim).await;
    });
    let restaurado = restore::restore(
        &db,
        Some(&logs),
        &IdKeyedMemories::new(Vec::new(), None),
        leitura,
        None,
        None,
    )
    .await;
    enviar.await.unwrap();
    let resultado = restaurado.map(|_| ());
    let nomes_dos_sites: Vec<String> = sites::Entity::find()
        .all(&db)
        .await
        .unwrap()
        .into_iter()
        .map(|s| s.name)
        .collect();
    let novo = site("Novo").insert(&db).await.expect("site novo").id;
    let linhas: i64 = logs
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "SELECT count(*) AS n FROM device_logs",
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get("", "n")
        .unwrap();

    std::env::remove_var("SYSLOG_DB_URL");
    db.close().await.ok();
    logs.close().await.ok();
    for nome in &nomes {
        let _ = admin
            .execute_unprepared(&format!("DROP DATABASE IF EXISTS {nome} WITH (FORCE)"))
            .await;
    }
    resultado.expect("restauração");
    assert_eq!(nomes_dos_sites, ["Matriz"]);
    assert_eq!(linhas, 1);
    assert!(novo > depois, "o id {depois} foi reaproveitado: {novo}");
}

/// Um backup de antes de o prazo existir não pode devolvê-lo ao padrão: a
/// purga seguinte apagaria o histórico que acabou de voltar.
#[tokio::test]
#[serial]
async fn completo_mantem_o_maior_prazo_do_historico_e_recomeca_a_carencia() {
    use netmonitor_core::models::system_settings;
    use netmonitor_nucleo::services::maintenance::history_retention;

    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let session = prepare_data::init_user_login(&request, &ctx).await;
        let (header, value) = prepare_data::auth_header(&session.token);
        request.add_header(header, value);
        let antigo = request.get("/api/backup/full").await.as_bytes().to_vec();

        let salvo = request
            .put("/api/settings/history-retention")
            .json(&serde_json::json!({ "monitorHourlyDays": 365, "logTemplatesDays": 90 }))
            .await;
        assert_eq!(salvo.status_code(), 200, "{}", salvo.text());
        let vencida = Utc::now() - chrono::Duration::days(30);
        system_settings::Model::set(
            &ctx.db,
            history_retention::GRACE_KEY,
            Some(serde_json::json!({ "since": vencida }).to_string()),
        )
        .await
        .unwrap();
        let agora: serde_json::Value = request.get("/api/settings/history-retention").await.json();
        assert!(agora["cleanup"].is_null(), "a carência já tinha acabado");

        let restaurado = request
            .post("/api/backup/restore")
            .bytes(antigo.into())
            .await;
        assert_eq!(restaurado.status_code(), 200, "{}", restaurado.text());
        assert!(restaurado.text().contains("maiores prazos"));

        let depois: serde_json::Value = request.get("/api/settings/history-retention").await.json();
        assert_eq!(depois["monitorHourlyDays"], 365);
        assert_eq!(depois["logTemplatesDays"], 120);
        assert!(depois["cleanup"]["startsAt"].is_string(), "{depois}");
    })
    .await;
}
