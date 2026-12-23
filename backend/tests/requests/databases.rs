//! Conexões de banco pela API: cadastro, senha, validações, permissão e — com
//! um PostgreSQL local — backup e restauração de ponta a ponta.

use backend::app::App;

use netmonitor_core::models::users;

use loco_rs::{app::AppContext, testing::prelude::*, TestServer};
use netmonitor_nucleo::services::users::Role;
use sea_orm::{ActiveModelTrait, IntoActiveModel, Set};
use serde_json::{json, Value};
use serial_test::serial;

use super::{agent_harness::tunnel_agent, prepare_data};

async fn session_with_role(request: &mut TestServer, ctx: &AppContext, role: Role) -> users::Model {
    let session = prepare_data::init_operator(ctx).await;
    let mut active = session.user.into_active_model();
    active.role = Set(role.as_str().to_string());
    let user = active.update(&ctx.db).await.expect("papel");
    let (header, value) = prepare_data::auth_header(&session.token);
    request.add_header(header, value);
    user
}

fn body(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or(Value::Null)
}

fn connection(name: &str, port: i32, password: &str, storage: Option<i64>) -> Value {
    json!({
        "name": name,
        "engine": "postgres",
        "host": "127.0.0.1",
        "port": port,
        "username": "postgres",
        "password": password,
        "sslMode": "disable",
        "databases": [],
        "storageDestinationId": storage,
        "backupEnabled": storage.is_some(),
        "backupIntervalHours": 24,
        "backupRetention": 2
    })
}

#[tokio::test]
#[serial]
async fn a_senha_entra_e_nao_sai_e_editar_sem_ela_mantem() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session_with_role(&mut request, &ctx, Role::Admin).await;

        let created = request
            .post("/api/databases")
            .json(&connection("ERP", 5432, "senha-secreta", None))
            .await;
        assert_eq!(created.status_code(), 201, "{}", created.text());
        assert!(!created.text().contains("senha-secreta"));
        let created = body(&created.text());
        assert_eq!(created["passwordSet"], json!(true));
        let id = created["id"].as_i64().unwrap();

        let mut edit = connection("ERP produção", 5432, "", None);
        edit["password"] = Value::Null;
        let updated = request
            .put(&format!("/api/databases/{id}"))
            .json(&edit)
            .await;
        assert_eq!(updated.status_code(), 200, "{}", updated.text());
        assert_eq!(body(&updated.text())["name"], json!("ERP produção"));

        let row = netmonitor_servers::databases::service::load(&ctx.db, id)
            .await
            .unwrap();
        assert_eq!(
            row.target().password,
            "senha-secreta",
            "a senha gravada se perdeu"
        );

        let list = request.get("/api/databases").await;
        assert!(!list.text().contains("senha-secreta"));
    })
    .await;
}

/// A conexão criada a partir de um contêiner guarda de qual ele veio — é o
/// que deixa o backup reencontrar o banco quando o contêiner volta com outro
/// IP. Editar sem o vínculo, ou desvincular, fixa o endereço.
#[tokio::test]
#[serial]
async fn o_vinculo_com_o_conteiner_entra_sai_e_pode_ser_desfeito() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let link = json!({
            "hostKey": "agent-999",
            "name": "/erp-db-1",
            "project": "erp",
            "service": "db"
        });

        let mut invalid = connection("ERP inválido", 5432, "x", None);
        invalid["container"] = json!({ "hostKey": "docker-local", "name": "erp-db-1" });
        let refused = request.post("/api/databases").json(&invalid).await;
        assert_eq!(refused.status_code(), 422, "{}", refused.text());

        let mut input = connection("ERP", 5432, "x", None);
        input["container"] = link.clone();
        let created = request.post("/api/databases").json(&input).await;
        assert_eq!(created.status_code(), 201, "{}", created.text());
        let created = body(&created.text());
        assert_eq!(created["container"]["hostKey"], json!("agent-999"));
        assert_eq!(created["container"]["name"], json!("erp-db-1"));
        assert_eq!(created["container"]["service"], json!("db"));
        let id = created["id"].as_i64().unwrap();

        // Agente fora do ar: "Reencontrar agora" diz por quê, sem mexer no
        // endereço salvo.
        let follow = request
            .post(&format!("/api/databases/{id}/container/follow"))
            .await;
        assert!(follow.status_code().is_client_error() || follow.status_code().is_server_error());
        assert!(follow.text().contains("agente"), "{}", follow.text());
        let shown = body(&request.get(&format!("/api/databases/{id}")).await.text());
        assert_eq!(shown["host"], json!("127.0.0.1"));

        // Editar omitindo `container` preserva o vínculo (não desvincula por acidente).
        let edit_without_container = connection("ERP", 5432, "", None);
        let preserved = request
            .put(&format!("/api/databases/{id}"))
            .json(&edit_without_container)
            .await;
        assert_eq!(preserved.status_code(), 200, "{}", preserved.text());
        assert_eq!(
            body(&preserved.text())["container"]["name"],
            json!("erp-db-1")
        );

        // Editar mandando `container: null` explícito desvincula; reenviar vincula de novo.
        let mut edit_clear = connection("ERP", 5432, "", None);
        edit_clear["container"] = Value::Null;
        let cleared = request
            .put(&format!("/api/databases/{id}"))
            .json(&edit_clear)
            .await;
        assert_eq!(cleared.status_code(), 200, "{}", cleared.text());
        assert_eq!(body(&cleared.text())["container"], Value::Null);

        let mut edit = connection("ERP", 5432, "", None);
        edit["container"] = link;
        let kept = request
            .put(&format!("/api/databases/{id}"))
            .json(&edit)
            .await;
        assert_eq!(kept.status_code(), 200, "{}", kept.text());
        assert_eq!(body(&kept.text())["container"]["name"], json!("erp-db-1"));
        let unlinked = request
            .delete(&format!("/api/databases/{id}/container"))
            .await;
        assert_eq!(unlinked.status_code(), 200, "{}", unlinked.text());
        assert_eq!(body(&unlinked.text())["container"], Value::Null);
        let follow = request
            .post(&format!("/api/databases/{id}/container/follow"))
            .await;
        assert_eq!(follow.status_code(), 422, "{}", follow.text());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn backup_automatico_sem_armazenamento_e_recusado() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let mut input = connection("Sem destino", 5432, "x", None);
        input["backupEnabled"] = json!(true);
        let response = request.post("/api/databases").json(&input).await;
        assert_eq!(response.status_code(), 422, "{}", response.text());
        assert!(
            response.text().contains("armazenamento"),
            "{}",
            response.text()
        );

        let manual = request
            .post("/api/databases")
            .json(&connection("Manual", 5432, "x", None))
            .await;
        let id = body(&manual.text())["id"].as_i64().unwrap();
        let run = request.post(&format!("/api/databases/{id}/backups")).await;
        assert_eq!(run.status_code(), 422, "{}", run.text());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn servidor_que_nao_responde_volta_com_a_razao() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let response = request
            .post("/api/databases/probe")
            .json(&json!({
                "engine": "mysql", "host": "127.0.0.1", "port": 1,
                "username": "root", "password": "x", "sslMode": "disable"
            }))
            .await;
        assert_eq!(response.status_code(), 400, "{}", response.text());
        assert!(response.text().contains("conectar"), "{}", response.text());
    })
    .await;
}

/// "Acessar a partir de": a conexão guarda o agente, a lista de agentes diz
/// quem serve, e o teste pela ponte devolve a recusa do agente com a razão.
#[tokio::test]
#[serial]
async fn conexao_pela_ponte_do_agente() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let probe = tunnel_agent(&ctx, "filial-sp", "10.0.0.20:5432").await;

        let agents = body(&request.get("/api/databases/agents").await.text());
        let agent = agents
            .as_array()
            .unwrap()
            .iter()
            .find(|agent| agent["id"] == json!(probe.id))
            .expect("agente na lista");
        assert_eq!(agent["connected"], json!(true));
        assert_eq!(agent["allowed"], json!(true));
        assert!(
            agent.get("supported").is_none(),
            "sem modo \"agente antigo\" no v2"
        );

        let mut input = connection("ERP da filial", 5432, "x", None);
        input["host"] = json!("10.0.0.20");
        input["viaProbeId"] = json!(probe.id);
        let created = request.post("/api/databases").json(&input).await;
        assert_eq!(created.status_code(), 201, "{}", created.text());
        let created = body(&created.text());
        assert_eq!(created["viaProbeId"], json!(probe.id));
        assert_eq!(created["viaProbeName"], json!("filial-sp"));

        // Outro host da filial, fora da lista local do agente.
        let refused = request
            .post("/api/databases/probe")
            .json(&json!({
                "engine": "postgres", "host": "10.0.0.99", "port": 5432,
                "username": "postgres", "password": "x", "sslMode": "disable",
                "viaProbeId": probe.id
            }))
            .await;
        assert_eq!(refused.status_code(), 400, "{}", refused.text());
        assert!(
            refused.text().contains("AGENT_DATABASE_TARGETS"),
            "{}",
            refused.text()
        );

        let mut ghost = connection("Agente que não existe", 5432, "x", None);
        ghost["viaProbeId"] = json!(999_999);
        let ghost = request.post("/api/databases").json(&ghost).await;
        assert_eq!(ghost.status_code(), 422, "{}", ghost.text());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn operador_nao_ve_os_conexoes_nem_dispara_backup() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session_with_role(&mut request, &ctx, Role::Operator).await;
        let response = request.get("/api/databases").await;
        assert_eq!(response.status_code(), 403, "{}", response.text());
    })
    .await;
}

/// Quando o banco não responde no ciclo agendado, a falha fica gravada na
/// conexão (respeitando o intervalo antes da próxima tentativa, sem laço a cada
/// minuto) e publica `backup:failed` no barramento de eventos.
#[tokio::test]
#[serial]
async fn falha_no_backup_registra_erro_e_publica_aviso_sem_laco_curto() {
    let root = tempfile::tempdir().unwrap();
    std::env::set_var("STORAGE_LOCAL_ROOT", root.path());

    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let storage = request
            .post("/api/storages")
            .json(&json!({
                "name": "Local",
                "provider": "local",
                "config": { "type": "local", "basePath": "copias" }
            }))
            .await;
        assert_eq!(storage.status_code(), 201, "{}", storage.text());
        let storage_id = body(&storage.text())["id"].as_i64().unwrap();

        let mut input = connection("Banco indisponível", 1, "x", Some(storage_id));
        input["databases"] = json!(["erp"]);
        let created = request.post("/api/databases").json(&input).await;
        assert_eq!(created.status_code(), 201, "{}", created.text());
        let id = body(&created.text())["id"].as_i64().unwrap();

        let now = chrono::Utc::now();
        let ran = netmonitor_servers::databases::schedule::run_due(&ctx, now)
            .await
            .expect("ciclo de backup");
        assert_eq!(ran, 1);

        let list = body(&request.get("/api/databases").await.text());
        let row = list
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"] == json!(id))
            .expect("conexão listada");
        assert_eq!(row["lastBackupStatus"], json!("failed"), "{row}");
        assert!(row["lastBackupError"].as_str().is_some(), "{row}");

        // No minuto seguinte não dispara de novo: aguarda a janela de retentativa.
        let again = netmonitor_servers::databases::schedule::run_due(
            &ctx,
            now + chrono::Duration::minutes(1),
        )
        .await
        .expect("segundo ciclo");
        assert_eq!(again, 0);

        use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
        let events = netmonitor_core::models::_entities::event_outbox::Entity::find()
            .filter(
                netmonitor_core::models::_entities::event_outbox::Column::Type.eq("backup:failed"),
            )
            .all(&ctx.db)
            .await
            .unwrap();
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(events[0].payload["data"]["kind"], json!("database_backup"));
        assert_eq!(events[0].payload["data"]["connectionId"], json!(id));
        assert_eq!(events[0].payload["data"]["trigger"], json!("scheduled"));
    })
    .await;
    std::env::remove_var("STORAGE_LOCAL_ROOT");
}

/// Um `.sql.gz` como o que o backup grava (e o "Baixar .sql.gz" entrega).
async fn dump_file(
    engine: netmonitor_servers::databases::DatabaseEngine,
    database: &str,
) -> Vec<u8> {
    use netmonitor_servers::databases::dump::DumpWriter;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("copia.sql.gz");
    let mut writer = DumpWriter::create(&path).await.unwrap();
    writer.header(engine, "16.2", database).await.unwrap();
    writer.section("Tabelas").await.unwrap();
    writer.statement("CREATE TABLE t (id int)").await.unwrap();
    writer.finish().await.unwrap();
    std::fs::read(&path).unwrap()
}

/// "Importar cópia": o arquivo baixado volta ao histórico da conexão, no
/// armazenamento dela, pronto para a restauração de sempre. Arquivo de outro
/// SGBD, que não é do NetMonitor ou vazio é recusado sem gravar nada.
#[tokio::test]
#[serial]
async fn copia_baixada_volta_ao_historico_pela_importacao() {
    use netmonitor_servers::databases::DatabaseEngine;
    let root = tempfile::tempdir().unwrap();
    std::env::set_var("STORAGE_LOCAL_ROOT", root.path());

    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let storage = request
            .post("/api/storages")
            .json(&json!({
                "name": "Local",
                "provider": "local",
                "config": { "type": "local", "basePath": "copias" }
            }))
            .await;
        assert_eq!(storage.status_code(), 201, "{}", storage.text());
        let storage_id = body(&storage.text())["id"].as_i64().unwrap();
        let created = request
            .post("/api/databases")
            .json(&connection("ERP", 5432, "x", Some(storage_id)))
            .await;
        let id = body(&created.text())["id"].as_i64().unwrap();
        let url = format!("/api/databases/{id}/backups/import");

        let file = dump_file(DatabaseEngine::Postgres, "vendas").await;
        let imported = request.post(&url).bytes(file.clone().into()).await;
        assert_eq!(imported.status_code(), 201, "{}", imported.text());
        let imported = body(&imported.text());
        assert_eq!(imported["engineLabel"], json!("PostgreSQL"));
        assert_eq!(imported["serverVersion"], json!("16.2"));
        assert!(imported["generatedAt"].is_string(), "{imported}");
        let backup = &imported["backup"];
        assert_eq!(backup["databaseName"], json!("vendas"));
        assert_eq!(backup["trigger"], json!("imported"));
        assert_eq!(backup["status"], json!("success"));
        assert_eq!(backup["tables"], json!(1));
        assert_eq!(backup["sizeBytes"], json!(file.len()));
        let key = backup["objectKey"].as_str().unwrap();
        assert!(
            key.contains("-importado-") && key.ends_with(".sql.gz"),
            "{key}"
        );
        assert_eq!(
            std::fs::read(root.path().join("copias").join(key)).unwrap(),
            file,
            "o arquivo guardado é o enviado"
        );

        let history = body(
            &request
                .get(&format!("/api/databases/{id}/backups"))
                .await
                .text(),
        );
        assert_eq!(history[0]["id"], backup["id"]);

        let mysql = dump_file(DatabaseEngine::Mysql, "loja").await;
        let refused = request.post(&url).bytes(mysql.into()).await;
        assert_eq!(refused.status_code(), 422, "{}", refused.text());
        assert!(refused.text().contains("MySQL"), "{}", refused.text());

        let garbage = request.post(&url).bytes(b"SELECT 1;".to_vec().into()).await;
        assert_eq!(garbage.status_code(), 422, "{}", garbage.text());

        let empty = request.post(&url).bytes(Vec::new().into()).await;
        assert_eq!(empty.status_code(), 422, "{}", empty.text());

        let history = body(
            &request
                .get(&format!("/api/databases/{id}/backups"))
                .await
                .text(),
        );
        assert_eq!(
            history.as_array().unwrap().len(),
            1,
            "recusa não grava: {history}"
        );

        let without_storage = request
            .post("/api/databases")
            .json(&connection("Sem destino", 5432, "x", None))
            .await;
        let other = body(&without_storage.text())["id"].as_i64().unwrap();
        let no_storage = request
            .post(&format!("/api/databases/{other}/backups/import"))
            .bytes(file.into())
            .await;
        assert_eq!(no_storage.status_code(), 422, "{}", no_storage.text());
        assert!(
            no_storage.text().contains("armazenamento"),
            "{}",
            no_storage.text()
        );
    })
    .await;
    std::env::remove_var("STORAGE_LOCAL_ROOT");
}

/// Ponta a ponta com um PostgreSQL local (`NETMONITOR_TEST_POSTGRES`).
#[tokio::test]
#[serial]
async fn backup_e_restauracao_pela_api() {
    let Ok(raw) = std::env::var("NETMONITOR_TEST_POSTGRES") else {
        return;
    };
    let parts: Vec<&str> = raw.splitn(4, ':').collect();
    let (port, password) = (parts[1].parse::<i32>().unwrap(), parts[3].to_string());
    let root = tempfile::tempdir().unwrap();
    std::env::set_var("STORAGE_LOCAL_ROOT", root.path());

    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let storage = request
            .post("/api/storages")
            .json(&json!({
                "name": "Disco", "provider": "local",
                "config": { "type": "local", "basePath": "copias" },
                "backupEnabled": false, "backupIntervalHours": 24, "backupRetention": 7
            }))
            .await;
        let storage_id = body(&storage.text())["id"].as_i64().unwrap();

        // Um banco só para este teste, com uma tabela.
        let source = format!("nm_api_{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
        let url = |db: &str| format!("postgres://postgres:{password}@127.0.0.1:{port}/{db}");
        let mut admin = <sqlx::PgConnection as sqlx::Connection>::connect(&url("postgres"))
            .await
            .unwrap();
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("CREATE DATABASE {source}")))
            .execute(&mut admin)
            .await
            .unwrap();
        let mut conn = <sqlx::PgConnection as sqlx::Connection>::connect(&url(&source))
            .await
            .unwrap();
        sqlx::raw_sql("CREATE TABLE t (id serial PRIMARY KEY, nome text); INSERT INTO t (nome) SELECT 'n' || g FROM generate_series(1, 100) g")
            .execute(&mut conn)
            .await
            .unwrap();

        let mut input = connection("Local", port, &password, Some(storage_id));
        input["databases"] = json!([source]);
        let created = request.post("/api/databases").json(&input).await;
        assert_eq!(created.status_code(), 201, "{}", created.text());
        let id = body(&created.text())["id"].as_i64().unwrap();

        let started = request.post(&format!("/api/databases/{id}/backups")).await;
        assert_eq!(started.status_code(), 202, "{}", started.text());
        assert_eq!(body(&started.text())["kind"], json!("backup"));

        // O backup roda em segundo plano: espera a linha do histórico.
        let mut history = Value::Null;
        for _ in 0..100 {
            let list = request.get(&format!("/api/databases/{id}/backups")).await;
            history = body(&list.text());
            if history[0]["status"] != json!("running") && history[0]["status"].is_string() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        assert_eq!(history[0]["status"], json!("success"), "{history}");
        assert_eq!(history[0]["rows"], json!(100));
        let backup_id = history[0]["id"].as_i64().unwrap();
        let key = history[0]["objectKey"].as_str().unwrap();
        assert!(root.path().join("copias").join(key).is_file());

        // Substituir sem confirmar o nome é recusado.
        let unconfirmed = request
            .post(&format!("/api/databases/backups/{backup_id}/restore"))
            .json(&json!({ "targetConnectionId": id, "database": source, "mode": "replace" }))
            .await;
        assert_eq!(unconfirmed.status_code(), 422, "{}", unconfirmed.text());

        let copy = format!("{source}_copia");
        let restored = request
            .post(&format!("/api/databases/backups/{backup_id}/restore"))
            .json(&json!({ "targetConnectionId": id, "database": copy, "mode": "new_database" }))
            .await;
        assert_eq!(restored.status_code(), 202, "{}", restored.text());

        let mut count = 0_i64;
        for _ in 0..100 {
            if let Ok(mut restored) =
                <sqlx::PgConnection as sqlx::Connection>::connect(&url(&copy)).await
            {
                if let Ok(n) = sqlx::query_scalar::<_, i64>("SELECT count(*) FROM t")
                    .fetch_one(&mut restored)
                    .await
                {
                    count = n;
                    break;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        assert_eq!(count, 100);

        let _ = sqlx::Connection::close(conn).await;
        for database in [&source, &copy] {
            sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP DATABASE IF EXISTS {database} WITH (FORCE)")))
                .execute(&mut admin)
                .await
                .unwrap();
        }
    })
    .await;
    std::env::remove_var("STORAGE_LOCAL_ROOT");
}

async fn local_storage(request: &TestServer) -> i64 {
    let storage = request
        .post("/api/storages")
        .json(&json!({
            "name": "Disco", "provider": "local",
            "config": { "type": "local", "basePath": "copias" }
        }))
        .await;
    assert_eq!(storage.status_code(), 201, "{}", storage.text());
    body(&storage.text())["id"].as_i64().unwrap()
}

/// Remover no meio de um backup deixaria um arquivo sem histórico; e trocar o
/// SGBD de quem já tem cópias faria uma cópia de PostgreSQL passar por MySQL.
#[tokio::test]
#[serial]
async fn conexao_em_uso_nao_sai_e_a_com_copias_nao_troca_de_sgbd() {
    use netmonitor_servers::databases::{
        backups::acquire_exclusive, jobs::DatabaseJobKind, DatabaseEngine,
    };
    let root = tempfile::tempdir().unwrap();
    std::env::set_var("STORAGE_LOCAL_ROOT", root.path());
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let storage = local_storage(&request).await;
        let input = connection("ERP", 5432, "x", Some(storage));
        let created = request.post("/api/databases").json(&input).await;
        let id = body(&created.text())["id"].as_i64().unwrap();
        let url = format!("/api/databases/{id}");

        let mut other_engine = input.clone();
        other_engine["engine"] = json!("mysql");
        let free = request.put(&url).json(&other_engine).await;
        assert_eq!(
            free.status_code(),
            200,
            "sem cópias, troca: {}",
            free.text()
        );
        assert_eq!(request.put(&url).json(&input).await.status_code(), 200);

        let file = dump_file(DatabaseEngine::Postgres, "vendas").await;
        let imported = request
            .post(&format!("{url}/backups/import"))
            .bytes(file.into())
            .await;
        assert_eq!(imported.status_code(), 201, "{}", imported.text());
        let refused = request.put(&url).json(&other_engine).await;
        assert_eq!(refused.status_code(), 409, "{}", refused.text());
        assert!(refused.text().contains("PostgreSQL"), "{}", refused.text());

        for kind in [DatabaseJobKind::Backup, DatabaseJobKind::Restore] {
            let running = acquire_exclusive(kind, id).unwrap();
            let busy = request.delete(&url).await;
            assert_eq!(busy.status_code(), 409, "{}", busy.text());
            assert!(busy.text().contains("removê-la"), "{}", busy.text());
            drop(running);
        }
        assert_eq!(request.delete(&url).await.status_code(), 204);
    })
    .await;
    std::env::remove_var("STORAGE_LOCAL_ROOT");
}

/// Enquanto o primeiro backup da volta roda, o operador desliga o segundo: a
/// volta usa o cadastro de agora, não o que leu no começo.
#[tokio::test]
#[serial]
async fn ciclo_automatico_rele_a_conexao_antes_de_cada_backup() {
    use netmonitor_core::models::database_connections;
    let root = tempfile::tempdir().unwrap();
    std::env::set_var("STORAGE_LOCAL_ROOT", root.path());
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let storage = local_storage(&request).await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = i32::from(listener.local_addr().unwrap().port());
        let mut ids = Vec::new();
        for name in ["A", "B"] {
            let mut input = connection(name, port, "x", Some(storage));
            input["databases"] = json!(["erp"]);
            let created = request.post("/api/databases").json(&input).await;
            ids.push(body(&created.text())["id"].as_i64().unwrap());
        }
        let db = ctx.db.clone();
        let turned_off = tokio::spawn(async move {
            // Quem conectar primeiro está em backup; o outro é desligado.
            let (socket, _) = listener.accept().await.unwrap();
            use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
            let running = netmonitor_core::models::database_backups::Entity::find()
                .filter(netmonitor_core::models::database_backups::Column::Status.eq("running"))
                .one(&db)
                .await
                .unwrap()
                .unwrap()
                .connection_id;
            let other = ids.into_iter().find(|id| *id != running).unwrap();
            let row = database_connections::Entity::find_by_id(other)
                .one(&db)
                .await
                .unwrap()
                .unwrap();
            let mut active = row.into_active_model();
            active.backup_enabled = Set(false);
            active.update(&db).await.unwrap();
            drop(socket);
            // Daqui em diante ninguém mais escuta.
        });
        let ran = netmonitor_servers::databases::schedule::run_due(&ctx, chrono::Utc::now())
            .await
            .unwrap();
        turned_off.await.unwrap();
        assert_eq!(ran, 1);
    })
    .await;
    std::env::remove_var("STORAGE_LOCAL_ROOT");
}

/// Queda do processo no meio do backup: a linha e a conexão ficam como falha,
/// e a agenda espera a janela de nova tentativa em vez de repetir a cada boot.
#[tokio::test]
#[serial]
async fn backup_interrompido_marca_a_conexao_e_nao_recomeca_na_hora() {
    use netmonitor_core::models::{database_backups, database_connections};
    use netmonitor_servers::databases::{backups, schedule};
    use sea_orm::EntityTrait;
    let root = tempfile::tempdir().unwrap();
    std::env::set_var("STORAGE_LOCAL_ROOT", root.path());
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let storage = local_storage(&request).await;
        let created = request
            .post("/api/databases")
            .json(&connection("ERP", 5432, "x", Some(storage)))
            .await;
        let id = body(&created.text())["id"].as_i64().unwrap();
        let now = chrono::Utc::now();
        database_backups::ActiveModel {
            connection_id: Set(id),
            database_name: Set("erp".into()),
            status: Set("running".into()),
            warnings: Set(json!([])),
            trigger: Set("scheduled".into()),
            started_at: Set((now - chrono::Duration::minutes(5)).into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();

        assert_eq!(backups::recover_stuck_running(&ctx.db).await.unwrap(), 1);
        let row = database_connections::Entity::find_by_id(id)
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.last_backup_status.as_deref(), Some("failed"));
        assert!(!schedule::policy(&row).is_due(now));
        assert!(schedule::policy(&row).is_due(now + chrono::Duration::hours(2)));
    })
    .await;
    std::env::remove_var("STORAGE_LOCAL_ROOT");
}

/// Excluir o destino anula o vínculo da conexão: o automático parava em
/// silêncio. A falha fica gravada e o aviso sai uma vez.
#[tokio::test]
#[serial]
async fn banco_que_perdeu_o_destino_avisa_uma_vez() {
    use netmonitor_core::models::_entities::event_outbox;
    use netmonitor_servers::databases::schedule;
    use sea_orm::{ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter};
    let root = tempfile::tempdir().unwrap();
    std::env::set_var("STORAGE_LOCAL_ROOT", root.path());
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let storage = local_storage(&request).await;
        let created = request
            .post("/api/databases")
            .json(&connection("ERP", 5432, "x", Some(storage)))
            .await;
        let id = body(&created.text())["id"].as_i64().unwrap();
        let removed = request.delete(&format!("/api/storages/{storage}")).await;
        assert_eq!(removed.status_code(), 204, "{}", removed.text());

        for _ in 0..2 {
            assert_eq!(
                schedule::run_due(&ctx, chrono::Utc::now()).await.unwrap(),
                0
            );
        }
        let row = body(&request.get(&format!("/api/databases/{id}")).await.text());
        assert_eq!(row["lastBackupStatus"], json!("failed"), "{row}");
        let error = row["lastBackupError"].as_str().unwrap();
        assert!(error.contains("destino das cópias foi excluído"), "{error}");
        let sent = event_outbox::Entity::find()
            .filter(event_outbox::Column::Type.eq("backup:failed"))
            .count(&ctx.db)
            .await
            .unwrap();
        assert_eq!(sent, 1);
    })
    .await;
    std::env::remove_var("STORAGE_LOCAL_ROOT");
}

/// A central caiu entre apagar um banco MySQL e devolvê-lo. Ao voltar, avisa
/// uma vez e o histórico diz por qual cópia se volta.
#[tokio::test]
#[serial]
async fn substituicao_interrompida_pela_queda_da_central_e_avisada() {
    use netmonitor_core::models::{_entities::event_outbox, database_backups};
    use netmonitor_servers::databases::safety;
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let created = request
            .post("/api/databases")
            .json(&connection("Loja", 3306, "x", None))
            .await;
        let id = body(&created.text())["id"].as_i64().unwrap();
        let copy = database_backups::ActiveModel {
            connection_id: Set(id),
            database_name: Set("loja".into()),
            status: Set("success".into()),
            warnings: Set(json!([])),
            trigger: Set("pre_restore".into()),
            started_at: Set(chrono::Utc::now().into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap()
        .id;
        safety::begin(&ctx.db, copy).await.unwrap();

        assert_eq!(safety::report_interrupted(&ctx).await.unwrap(), 1);
        assert_eq!(safety::report_interrupted(&ctx).await.unwrap(), 0);
        let events = event_outbox::Entity::find()
            .filter(event_outbox::Column::Type.eq("backup:failed"))
            .all(&ctx.db)
            .await
            .unwrap();
        assert_eq!(events.len(), 1);
        let message = events[0].payload["data"]["message"].as_str().unwrap();
        assert!(message.contains(&format!("#{copy}")), "{message}");
        let history = body(
            &request
                .get(&format!("/api/databases/{id}/backups"))
                .await
                .text(),
        );
        let note = history[0]["error"].as_str().unwrap();
        assert!(note.contains("Restaure esta cópia"), "{note}");

        safety::settle(&ctx.db, id, "loja").await;
        let row = database_backups::Entity::find_by_id(copy)
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.error, None);
    })
    .await;
}

/// No MySQL o `DROP DATABASE` não volta atrás: a restauração que falha no meio
/// devolve o conteúdo anterior, e a cópia dele fica no histórico. Precisa de
/// `NETMONITOR_TEST_MYSQL`.
#[tokio::test]
#[serial]
async fn substituir_no_mysql_que_falha_no_meio_devolve_o_banco() {
    use netmonitor_core::shared::run_guard::RunGuard;
    use netmonitor_servers::databases::{backups::RESTORE_SCOPE, dump::DumpWriter, DatabaseEngine};
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
    use sqlx::Connection as _;
    let Ok(raw) = std::env::var("NETMONITOR_TEST_MYSQL") else {
        return;
    };
    let parts: Vec<String> = raw.splitn(4, ':').map(str::to_string).collect();
    let root = tempfile::tempdir().unwrap();
    std::env::set_var("STORAGE_LOCAL_ROOT", root.path());
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let storage = local_storage(&request).await;
        let (port, user, password) = (&parts[1], &parts[2], &parts[3]);
        // Nome que só um banco já existente pode ter: a cópia dele também
        // precisa entrar pela importação e voltar ao lugar.
        let name = format!(
            "1 volta.ação {}",
            &uuid::Uuid::new_v4().simple().to_string()[..8]
        );
        let mut conn =
            sqlx::MySqlConnection::connect(&format!("mysql://{user}:{password}@127.0.0.1:{port}"))
                .await
                .unwrap();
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

        let mut input = connection("Loja", port.parse().unwrap(), password, Some(storage));
        input["engine"] = json!("mysql");
        input["username"] = json!(user);
        let created = request.post("/api/databases").json(&input).await;
        let id = body(&created.text())["id"].as_i64().unwrap();

        // Uma cópia íntegra que o servidor recusa no segundo comando.
        let path = root_file();
        let mut writer = DumpWriter::create(&path).await.unwrap();
        writer
            .header(DatabaseEngine::Mysql, "8.4", &name)
            .await
            .unwrap();
        writer
            .statement("CREATE TABLE novo (id int)")
            .await
            .unwrap();
        writer
            .statement("INSERT INTO nao_existe VALUES (1)")
            .await
            .unwrap();
        writer.finish().await.unwrap();
        let imported = request
            .post(&format!("/api/databases/{id}/backups/import"))
            .bytes(std::fs::read(&path).unwrap().into())
            .await;
        let _ = std::fs::remove_file(&path);
        let copy = body(&imported.text())["backup"]["id"].as_i64().unwrap();

        let started = request
            .post(&format!("/api/databases/backups/{copy}/restore"))
            .json(&json!({
                "targetConnectionId": id, "database": name,
                "mode": "replace", "confirmDatabase": name
            }))
            .await;
        assert_eq!(started.status_code(), 202, "{}", started.text());
        for _ in 0..300 {
            if !RunGuard::is_running(RESTORE_SCOPE, id) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }

        let rows: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM `{name}`.valioso"
        )))
        .fetch_one(&mut conn)
        .await
        .expect("a tabela de antes voltou");
        assert_eq!(rows, 3);
        let history = body(
            &request
                .get(&format!("/api/databases/{id}/backups"))
                .await
                .text(),
        );
        assert_eq!(history[0]["trigger"], json!("pre_restore"), "{history}");
        assert_eq!(history[0]["status"], json!("success"), "{history}");
        let event = netmonitor_core::models::_entities::event_outbox::Entity::find()
            .filter(
                netmonitor_core::models::_entities::event_outbox::Column::Type.eq("backup:failed"),
            )
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        let message = event.payload["data"]["message"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(
            message.contains("devolvido ao conteúdo anterior"),
            "{message}"
        );
        assert!(message.contains("nao_existe"), "{message}");
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP DATABASE `{name}`")))
            .execute(&mut conn)
            .await
            .unwrap();
    })
    .await;
    std::env::remove_var("STORAGE_LOCAL_ROOT");
}

fn root_file() -> std::path::PathBuf {
    std::env::temp_dir().join(format!("nm-teste-{}.sql.gz", uuid::Uuid::new_v4()))
}

/// "Reencontrar endereço" confirma conectividade mesmo sem mudar host/porta,
/// persiste `addressVerifiedAt`, muda `addressAdvice` para `"verified"` e
/// publica `database_connections:updated` no SSE.
#[tokio::test]
#[serial]
async fn reencontrar_mesmo_endereco_persiste_verificacao_e_publica_sse() {
    use std::sync::Arc;

    use agent_protocol::{
        policy::{Permission, Policy},
        protocol::{Capability, Command, DockerCall, ErrorCode, RemoteError},
    };
    use async_trait::async_trait;
    use netmonitor_core::models::{_entities::event_outbox, database_connections};
    use netmonitor_nucleo::services::agent_runtime::{
        executor::CommandExecutor,
        tunnel::{parse_targets, LocalTunnelOpener},
    };
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
    use tokio::sync::mpsc;
    use tokio_util::sync::CancellationToken;

    struct InspectPostgres {
        port: u16,
    }

    #[async_trait]
    impl CommandExecutor for InspectPostgres {
        async fn execute(
            &self,
            command: Command,
            _chunks: mpsc::UnboundedSender<Value>,
            _cancel: CancellationToken,
        ) -> Result<Value, RemoteError> {
            match command {
                Command::Docker {
                    call: DockerCall::InspectContainer { .. },
                } => Ok(json!({
                    "Id": "a1b2c3d4e5f6a7b8c9d0",
                    "Name": "/erp-db-1",
                    "Image": "sha256:pg16",
                    "Created": "2026-12-21T00:00:00Z",
                    "State": {
                        "Status": "running",
                        "Running": true,
                        "Paused": false,
                        "Restarting": false,
                        "Pid": 123,
                        "StartedAt": "2026-12-21T00:00:00Z",
                        "FinishedAt": "",
                        "ExitCode": 0
                    },
                    "Config": {
                        "Image": "postgres:16",
                        "Hostname": "erp-db-1",
                        "Env": ["POSTGRES_USER=postgres"],
                        "Labels": {
                            "com.docker.compose.project": "erp",
                            "com.docker.compose.service": "db"
                        }
                    },
                    "HostConfig": {
                        "NetworkMode": "bridge",
                        "RestartPolicy": { "Name": "unless-stopped", "MaximumRetryCount": 0 }
                    },
                    "NetworkSettings": {
                        "Ports": {
                            "5432/tcp": [
                                { "HostIp": "127.0.0.1", "HostPort": self.port.to_string() }
                            ]
                        },
                        "Networks": {
                            "bridge": {
                                "NetworkID": "net-bridge",
                                "IPAddress": "172.17.0.9",
                                "Gateway": "172.17.0.1",
                                "Aliases": []
                            }
                        }
                    },
                    "Mounts": []
                })),
                _ => Err(RemoteError::new(
                    ErrorCode::Unsupported,
                    "comando não suportado no teste",
                )),
            }
        }
    }

    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session_with_role(&mut request, &ctx, Role::Admin).await;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("listener");
        let open_port = listener.local_addr().expect("addr").port();

        let (probe, _) = super::agent_harness::enrolled_agent(&ctx, "central-local").await;
        // Marca o agente como local para que o teste de conectividade use TCP direto em 127.0.0.1.
        let mut probe_active = probe.clone().into_active_model();
        probe_active.configuration = Set(Some(json!({ "role": "agent", "local": true })));
        let probe = probe_active.update(&ctx.db).await.expect("local agent");

        let mut hello = super::agent_harness::agent_hello(vec![Permission::Read]);
        hello.docker = Capability {
            available: true,
            version: Some("27.0.0".into()),
            reason: None,
        };
        let _agent_handle = super::agent_harness::connect_agent_with(
            &ctx,
            probe.clone(),
            hello,
            Arc::new(InspectPostgres { port: open_port }),
            Arc::new(LocalTunnelOpener::new(
                Policy::from_permissions([]),
                parse_targets("").expect("targets"),
            )),
        )
        .await;

        let host_key = format!("agent-{}", probe.id);
        let mut input = connection("ERP", i32::from(open_port), "x", None);
        input["container"] = json!({
            "hostKey": host_key,
            "name": "erp-db-1",
            "project": "erp",
            "service": "db"
        });
        let created = request.post("/api/databases").json(&input).await;
        assert_eq!(created.status_code(), 201, "{}", created.text());
        let id = body(&created.text())["id"].as_i64().unwrap();

        // Simula falha anterior de rede no banco.
        let row = database_connections::Entity::find_by_id(id)
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        let failed_at = chrono::Utc::now() - chrono::Duration::minutes(5);
        let mut active = row.into_active_model();
        active.last_backup_at = Set(Some(failed_at.into()));
        active.last_backup_status = Set(Some("failed".into()));
        active.last_backup_error = Set(Some("Servidor inalcançável — connection refused".into()));
        active.update(&ctx.db).await.unwrap();

        let before = body(&request.get(&format!("/api/databases/{id}")).await.text());
        assert_eq!(before["addressVerifiedAt"], Value::Null);
        assert_eq!(before["addressAdvice"], json!("follow_container"));

        // Conta eventos SSE antes do follow.
        let before_events = event_outbox::Entity::find()
            .filter(event_outbox::Column::Type.eq("database_connections:updated"))
            .all(&ctx.db)
            .await
            .unwrap()
            .len();

        let followed = request
            .post(&format!("/api/databases/{id}/container/follow"))
            .await;
        assert_eq!(followed.status_code(), 200, "{}", followed.text());
        let followed = body(&followed.text());
        assert_eq!(followed["host"], json!("127.0.0.1"));
        assert_eq!(followed["port"], json!(open_port));
        assert!(
            followed["addressVerifiedAt"].as_str().is_some(),
            "addressVerifiedAt deve ser persistido mesmo sem mudar host/porta: {followed}"
        );
        assert_eq!(followed["addressAdvice"], json!("verified"));

        let after_events = event_outbox::Entity::find()
            .filter(event_outbox::Column::Type.eq("database_connections:updated"))
            .all(&ctx.db)
            .await
            .unwrap()
            .len();
        assert_eq!(
            after_events,
            before_events + 1,
            "deve publicar database_connections:updated no SSE mesmo sem mudar endereço"
        );

        // Recarrega da API para provar persistência real no banco.
        let reloaded = body(&request.get(&format!("/api/databases/{id}")).await.text());
        assert_eq!(reloaded["addressVerifiedAt"], followed["addressVerifiedAt"]);
        assert_eq!(reloaded["addressAdvice"], json!("verified"));

        drop(listener);
    })
    .await;
}
