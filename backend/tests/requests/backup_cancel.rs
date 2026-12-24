//! Cancelar backup e restauração pela API: dos bancos cadastrados e do próprio
//! NetMonitor. O "servidor de banco" aqui é uma porta que aceita e nunca
//! responde — é ela que mantém a operação em andamento até o cancelamento.

use std::time::Duration;

use backend::app::App;
use loco_rs::{app::AppContext, testing::prelude::*, TestServer};
use netmonitor_core::{
    events::EventBus,
    models::{
        _entities::{audit_logs, event_outbox},
        database_backups, database_connections, system_backup_plan,
    },
};
use netmonitor_nucleo::services::{backup, users::Role};
use netmonitor_servers::databases::{jobs, schedule};
use sea_orm::{ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter};
use serde_json::{json, Value};
use serial_test::serial;

use super::prepare_data::session_with_role;

fn body(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or(Value::Null)
}

/// Uma porta que aceita a conexão e nunca responde.
async fn silent_server() -> (u16, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let holder = tokio::spawn(async move {
        let mut open = Vec::new();
        while let Ok((socket, _)) = listener.accept().await {
            open.push(socket);
        }
    });
    (port, holder)
}

async fn storage(request: &TestServer, config: Value) -> i64 {
    let created = request
        .post("/api/storages")
        .json(&json!({ "name": "Destino", "provider": config["type"], "config": config }))
        .await;
    assert_eq!(created.status_code(), 201, "{}", created.text());
    body(&created.text())["id"].as_i64().unwrap()
}

async fn database(request: &TestServer, port: u16, storage: i64) -> i64 {
    let created = request
        .post("/api/databases")
        .json(&json!({
            "name": "ERP", "engine": "postgres", "host": "127.0.0.1", "port": port,
            "username": "postgres", "password": "x", "sslMode": "disable",
            "databases": ["erp", "rh"], "storageDestinationId": storage,
            "backupEnabled": true, "backupIntervalHours": 24, "backupRetention": 2
        }))
        .await;
    assert_eq!(created.status_code(), 201, "{}", created.text());
    body(&created.text())["id"].as_i64().unwrap()
}

/// O último estado publicado de `event`, quando satisfaz `wanted`.
async fn wait_for(ctx: &AppContext, event: &str, wanted: impl Fn(&Value) -> bool) -> Value {
    let bus = EventBus::from_context(ctx).expect("barramento");
    for _ in 0..500 {
        let found = bus
            .current_snapshots()
            .into_iter()
            .filter(|snapshot| snapshot.event_type == event)
            .map(|snapshot| snapshot.payload)
            .find(&wanted);
        if let Some(found) = found {
            return found;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("{event} não chegou ao estado esperado");
}

async fn cancel_job(request: &TestServer, job: &Value, window: &str) -> (u16, Value) {
    let id = job["id"].as_str().unwrap();
    let response = request
        .post(&format!("/api/databases/jobs/{id}/cancel"))
        .json(&json!({ "window": window }))
        .await;
    (response.status_code().as_u16(), body(&response.text()))
}

/// Espera a restauração `id` sair do "em andamento" e devolve o fim.
async fn wait_end(ctx: &AppContext, job: &Value) -> Value {
    for _ in 0..24 {
        let state = wait_for(ctx, jobs::EVENT, |now| now["id"] == job["id"]).await;
        if state["status"] != "running" {
            return state;
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
    panic!("a restauração não terminou");
}

async fn failure_notices(ctx: &AppContext) -> u64 {
    event_outbox::Entity::find()
        .filter(event_outbox::Column::Type.eq("backup:failed"))
        .count(&ctx.db)
        .await
        .unwrap()
}

async fn cancel_audits(ctx: &AppContext) -> u64 {
    audit_logs::Entity::find()
        .filter(audit_logs::Column::Description.contains("Cancelamento"))
        .count(&ctx.db)
        .await
        .unwrap()
}

#[tokio::test]
#[serial]
async fn cancelar_o_backup_manual_nao_e_falha_nem_mexe_na_agenda() {
    let root = tempfile::tempdir().unwrap();
    std::env::set_var("STORAGE_LOCAL_ROOT", root.path());
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let who = session_with_role(&mut request, &ctx, Role::Admin)
            .await
            .name;
        let (port, server) = silent_server().await;
        let local = json!({ "type": "local", "basePath": "copias" });
        let id = database(&request, port, storage(&request, local).await).await;

        let started = request.post(&format!("/api/databases/{id}/backups")).await;
        assert_eq!(started.status_code(), 202, "{}", started.text());
        let job = body(&started.text());
        assert_eq!(job["cancel"], json!("clean"));

        // O aviso que a tela mostrou não é mais o que aconteceria: recusado.
        assert_eq!(cancel_job(&request, &job, "puts_back").await.0, 409);
        assert_eq!(cancel_job(&request, &job, "clean").await.0, 202);
        let ended = wait_for(&ctx, jobs::EVENT, |job| job["status"] == "cancelled").await;
        assert_eq!(ended["message"], json!(format!("Cancelado por {who}")));
        assert_eq!(ended["cancelling"], json!(false));

        // De novo, já terminado: volta o estado, sem outro registro.
        let (status, again) = cancel_job(&request, &job, "clean").await;
        assert_eq!((status, &again["status"]), (202, &json!("cancelled")));
        let unknown = json!({ "id": "nao-existe" });
        assert_eq!(cancel_job(&request, &unknown, "clean").await.0, 404);

        for row in database_backups::Entity::find().all(&ctx.db).await.unwrap() {
            assert_eq!(row.status, "cancelled", "{row:?}");
            assert_eq!(row.object_key, None);
        }
        let row = database_connections::Entity::find_by_id(id)
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.last_backup_status, None);
        assert_eq!(row.last_backup_at, None);
        assert_eq!(failure_notices(&ctx).await, 0);
        assert_eq!(cancel_audits(&ctx).await, 1);
        server.abort();
    })
    .await;
    std::env::remove_var("STORAGE_LOCAL_ROOT");
}

/// O automático cancelado espera o próximo horário: sem registrar, ele estaria
/// vencido e voltaria no minuto seguinte.
#[tokio::test]
#[serial]
async fn cancelar_o_automatico_nao_o_faz_recomecar_no_minuto_seguinte() {
    let root = tempfile::tempdir().unwrap();
    std::env::set_var("STORAGE_LOCAL_ROOT", root.path());
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let (port, server) = silent_server().await;
        let local = json!({ "type": "local", "basePath": "copias" });
        let id = database(&request, port, storage(&request, local).await).await;
        let now = chrono::Utc::now();

        let (ran, ()) = tokio::join!(schedule::run_due(&ctx, now), async {
            let job = wait_for(&ctx, jobs::EVENT, |job| job["database"] == "erp").await;
            assert_eq!(cancel_job(&request, &job, "clean").await.0, 202);
        });
        assert_eq!(ran.unwrap(), 1);
        let row = database_connections::Entity::find_by_id(id)
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.last_backup_status.as_deref(), Some("cancelled"));
        assert_eq!(row.last_backup_error, None);
        assert!(!schedule::policy(&row).is_due(now + chrono::Duration::hours(2)));
        // O segundo banco nem começou.
        let rows = database_backups::Entity::find().all(&ctx.db).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].status, "cancelled");
        assert_eq!(failure_notices(&ctx).await, 0);
        server.abort();
    })
    .await;
    std::env::remove_var("STORAGE_LOCAL_ROOT");
}

#[tokio::test]
#[serial]
async fn cancelar_a_restauracao_antes_de_mexer_no_banco_para_limpo() {
    use netmonitor_servers::databases::{dump::DumpWriter, DatabaseEngine};
    let root = tempfile::tempdir().unwrap();
    std::env::set_var("STORAGE_LOCAL_ROOT", root.path());
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let who = session_with_role(&mut request, &ctx, Role::Admin)
            .await
            .name;
        let (port, server) = silent_server().await;
        let local = json!({ "type": "local", "basePath": "copias" });
        let id = database(&request, port, storage(&request, local).await).await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("copia.sql.gz");
        let mut writer = DumpWriter::create(&path).await.unwrap();
        writer
            .header(DatabaseEngine::Postgres, "16.2", "erp")
            .await
            .unwrap();
        writer.statement("CREATE TABLE t (id int)").await.unwrap();
        writer.finish().await.unwrap();
        let imported = request
            .post(&format!("/api/databases/{id}/backups/import"))
            .bytes(std::fs::read(&path).unwrap().into())
            .await;
        assert_eq!(imported.status_code(), 201, "{}", imported.text());
        let copy = body(&imported.text())["backup"]["id"].as_i64().unwrap();

        let started = request
            .post(&format!("/api/databases/backups/{copy}/restore"))
            .json(&json!({
                "targetConnectionId": id, "database": "erp",
                "mode": "replace", "confirmDatabase": "erp"
            }))
            .await;
        assert_eq!(started.status_code(), 202, "{}", started.text());
        let job = body(&started.text());
        assert_eq!(cancel_job(&request, &job, "clean").await.0, 202);
        let ended = wait_for(&ctx, jobs::EVENT, |job| job["status"] == "cancelled").await;
        assert_eq!(
            ended["message"],
            json!(format!("Cancelado por {who}. Nada foi alterado"))
        );
        assert_eq!(failure_notices(&ctx).await, 0);
        // A cópia de onde se restaurava continua boa.
        let row = database_backups::Entity::find_by_id(copy)
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!((row.status.as_str(), row.error), ("success", None));
        server.abort();
    })
    .await;
    std::env::remove_var("STORAGE_LOCAL_ROOT");
}

#[tokio::test]
#[serial]
async fn cancelar_o_backup_do_netmonitor_solta_quem_pediu_e_nao_avisa_falha() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let who = session_with_role(&mut request, &ctx, Role::Admin)
            .await
            .name;
        let (port, server) = silent_server().await;
        let sftp = json!({
            "type": "sftp", "host": "127.0.0.1", "port": port,
            "username": "backup", "password": "x"
        });
        let destination = storage(&request, sftp).await;
        let plan = request
            .put("/api/backup/system")
            .json(&json!({
                "storageDestinationId": destination, "backupEnabled": true,
                "backupIntervalHours": 24, "backupRetention": 7
            }))
            .await;
        assert_eq!(plan.status_code(), 200, "{}", plan.text());

        let event = backup::running::EVENT;
        let (run, ()) = tokio::join!(request.post("/api/backup/system/run"), async {
            let state = wait_for(&ctx, event, |state| state["running"] == true).await;
            let url = format!(
                "/api/backup/system/run/{}/cancel",
                state["id"].as_str().unwrap()
            );
            assert_eq!(request.post(&url).await.status_code(), 202);
        });
        assert_eq!(run.status_code(), 409, "{}", run.text());
        assert!(run.text().contains(&format!("Cancelado por {who}")));
        wait_for(&ctx, event, |state| state["running"] == false).await;
        let plan = system_backup_plan::Entity::find()
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(plan.last_backup_status, None);
        assert_eq!(failure_notices(&ctx).await, 0);
        assert_eq!(cancel_audits(&ctx).await, 1);
        server.abort();
    })
    .await;
}

#[tokio::test]
#[serial]
async fn operador_nao_cancela() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session_with_role(&mut request, &ctx, Role::Operator).await;
        let job = json!({ "id": "x" });
        assert_eq!(cancel_job(&request, &job, "clean").await.0, 403);
        let system = request.post("/api/backup/system/run/x/cancel").await;
        assert_eq!(system.status_code(), 403, "{}", system.text());
    })
    .await;
}

/// Cancelar depois do `DROP DATABASE` devolve o conteúdo pela cópia de
/// segurança, com a sessão da restauração presa num comando longo. Precisa de
/// `NETMONITOR_TEST_MYSQL` e/ou `NETMONITOR_TEST_MARIADB`
/// (`127.0.0.1:porta:usuário:senha`); sem elas passa sem fazer nada.
#[tokio::test]
#[serial]
async fn cancelar_no_mysql_depois_de_apagar_devolve_o_conteudo() {
    use netmonitor_servers::databases::{dump::DumpWriter, DatabaseEngine};
    use sqlx::Connection as _;
    for (variable, engine) in [
        ("NETMONITOR_TEST_MYSQL", DatabaseEngine::Mysql),
        ("NETMONITOR_TEST_MARIADB", DatabaseEngine::Mariadb),
    ] {
        let Ok(raw) = std::env::var(variable) else {
            continue;
        };
        let parts: Vec<String> = raw.splitn(4, ':').map(str::to_string).collect();
        assert!(
            ["127.0.0.1", "localhost"].contains(&parts[0].as_str()),
            "{variable}: só alvo local"
        );
        let root = tempfile::tempdir().unwrap();
        std::env::set_var("STORAGE_LOCAL_ROOT", root.path());
        request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
            let who = session_with_role(&mut request, &ctx, Role::Admin)
                .await
                .name;
            let (port, user, password) = (&parts[1], &parts[2], &parts[3]);
            let name = format!(
                "nm_cancel_{}",
                &uuid::Uuid::new_v4().simple().to_string()[..8]
            );
            let url = format!("mysql://{user}:{password}@127.0.0.1:{port}");
            let mut conn = sqlx::MySqlConnection::connect(&url).await.unwrap();
            for sql in [
                format!("CREATE DATABASE `{name}`"),
                format!("CREATE TABLE `{name}`.valioso (id int)"),
                format!("INSERT INTO `{name}`.valioso VALUES (1), (2), (3)"),
            ] {
                sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
                    .execute(&mut conn)
                    .await
                    .unwrap();
            }
            let local = json!({ "type": "local", "basePath": "copias" });
            let destination = storage(&request, local).await;
            let created = request
                .post("/api/databases")
                .json(&json!({
                    "name": "Loja", "engine": engine.as_str(), "host": "127.0.0.1",
                    "port": port.parse::<u16>().unwrap(), "username": user,
                    "password": password, "sslMode": "disable", "databases": [name],
                    "storageDestinationId": destination, "backupEnabled": false,
                    "backupIntervalHours": 24, "backupRetention": 2
                }))
                .await;
            assert_eq!(created.status_code(), 201, "{}", created.text());
            let id = body(&created.text())["id"].as_i64().unwrap();

            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("copia.sql.gz");
            let mut writer = DumpWriter::create(&path).await.unwrap();
            writer.header(engine, "8.4", &name).await.unwrap();
            for sql in ["CREATE TABLE novo (id int)", "DO SLEEP(300)"] {
                writer.statement(sql).await.unwrap();
            }
            writer.finish().await.unwrap();
            let imported = request
                .post(&format!("/api/databases/{id}/backups/import"))
                .bytes(std::fs::read(&path).unwrap().into())
                .await;
            assert_eq!(imported.status_code(), 201, "{}", imported.text());
            let copy = body(&imported.text())["backup"]["id"].as_i64().unwrap();

            let started = request
                .post(&format!("/api/databases/backups/{copy}/restore"))
                .json(&json!({
                    "targetConnectionId": id, "database": name,
                    "mode": "replace", "confirmDatabase": name
                }))
                .await;
            assert_eq!(started.status_code(), 202, "{}", started.text());
            // Só cancela com o script já correndo: a tabela nova existe.
            for attempt in 0.. {
                assert!(attempt < 300, "o script não começou");
                let running: i64 = sqlx::query_scalar(
                    "SELECT COUNT(*) FROM information_schema.TABLES \
                     WHERE TABLE_SCHEMA = ? AND TABLE_NAME = 'novo'",
                )
                .bind(&name)
                .fetch_one(&mut conn)
                .await
                .unwrap();
                if running == 1 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            let job = wait_for(&ctx, jobs::EVENT, |job| job["cancel"] == "puts_back").await;
            assert_eq!(cancel_job(&request, &job, "clean").await.0, 409);
            assert_eq!(cancel_job(&request, &job, "puts_back").await.0, 202);
            let ended = wait_end(&ctx, &job).await;
            assert_eq!(ended["status"], json!("cancelled"), "{ended}");
            assert_eq!(
                ended["message"],
                json!(format!(
                    "Cancelado por {who}. O banco \"{name}\" foi devolvido ao conteúdo anterior"
                ))
            );

            let rows: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "SELECT COUNT(*) FROM `{name}`.valioso"
            )))
            .fetch_one(&mut conn)
            .await
            .expect("a tabela de antes voltou");
            assert_eq!(rows, 3);
            let guard = database_backups::Entity::find()
                .filter(database_backups::Column::Trigger.eq("pre_restore"))
                .one(&ctx.db)
                .await
                .unwrap()
                .expect("a cópia de segurança fica no histórico");
            assert_eq!((guard.status.as_str(), guard.error), ("success", None));
            assert_eq!(failure_notices(&ctx).await, 0);
            sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP DATABASE `{name}`")))
                .execute(&mut conn)
                .await
                .unwrap();
        })
        .await;
        std::env::remove_var("STORAGE_LOCAL_ROOT");
    }
}
