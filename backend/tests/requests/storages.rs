//! Armazenamentos: cadastro, segredos e backup guardado num destino.

use backend::app::App;

use netmonitor_core::models::users;

use loco_rs::{app::AppContext, testing::prelude::*, TestServer};
use netmonitor_nucleo::services::users::Role;
use sea_orm::{ActiveModelTrait, IntoActiveModel, Set};
use serde_json::{json, Value};
use serial_test::serial;

use super::prepare_data;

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

/// Raiz local isolada por teste: sem ela o backup cairia em `./storage`, na
/// árvore do projeto.
fn isolated_local_root() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("temporário");
    std::env::set_var("STORAGE_LOCAL_ROOT", dir.path());
    dir
}

/// O ciclo que dá sentido ao recurso: cadastrar o destino, apontar o plano do
/// NetMonitor para ele, fazer o backup, achar a cópia e restaurar a partir dela.
#[tokio::test]
#[serial]
async fn backup_do_netmonitor_numa_pasta_local_vai_e_volta() {
    let root = isolated_local_root();
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session_with_role(&mut request, &ctx, Role::Admin).await;

        let site = request
            .post("/api/sites")
            .json(&json!({ "name": "Matriz" }))
            .await;
        assert_eq!(site.status_code(), 201, "{}", site.text());

        let created = request
            .post("/api/storages")
            .json(&json!({
                "name": "Disco do servidor",
                "provider": "local",
                "config": { "type": "local", "basePath": "copias" }
            }))
            .await;
        assert_eq!(created.status_code(), 201, "{}", created.text());
        let id = body(&created.text())["id"].as_i64().unwrap();

        // Sem destino no plano não há backup, e a razão é dita.
        let without = request.post("/api/backup/system/run").await;
        assert_eq!(without.status_code(), 422, "{}", without.text());

        // Ligar o automático sem destino é recusado.
        let invalid = request
            .put("/api/backup/system")
            .json(&json!({
                "storageDestinationId": null,
                "backupEnabled": true,
                "backupIntervalHours": 24,
                "backupRetention": 7
            }))
            .await;
        assert_eq!(invalid.status_code(), 422, "{}", invalid.text());

        let planned = request
            .put("/api/backup/system")
            .json(&json!({
                "storageDestinationId": id,
                "backupEnabled": true,
                "backupIntervalHours": 24,
                "backupRetention": 7
            }))
            .await;
        assert_eq!(planned.status_code(), 200, "{}", planned.text());
        let planned = body(&planned.text());
        assert_eq!(
            planned["storageDestinationName"],
            json!("Disco do servidor")
        );
        // Nunca fez backup: o próximo é "agora".
        assert!(planned["nextBackupAt"].is_string());

        let tested = request.post(&format!("/api/storages/{id}/test")).await;
        assert_eq!(tested.status_code(), 200, "{}", tested.text());
        assert_eq!(body(&tested.text())["ok"], json!(true), "{}", tested.text());

        let ran = request.post("/api/backup/system/run").await;
        assert_eq!(ran.status_code(), 201, "{}", ran.text());
        let key = body(&ran.text())["copy"]["key"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(
            key.starts_with("netmonitor-backups/netmonitor-backup-"),
            "{key}"
        );
        assert!(root.path().join("copias").join(&key).is_file());

        let listed = request.get("/api/backup/system/copies").await;
        assert_eq!(body(&listed.text()).as_array().map(Vec::len), Some(1));

        let shown = request.get("/api/backup/system").await;
        assert_eq!(body(&shown.text())["lastBackupStatus"], json!("success"));

        let preview = request
            .post("/api/backup/system/copies/preview")
            .json(&json!({ "storageDestinationId": id, "key": key }))
            .await;
        assert_eq!(preview.status_code(), 200, "{}", preview.text());
        let sites = body(&preview.text())["tables"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["table"] == "sites")
            .map(|row| row["rows"].clone());
        assert_eq!(sites, Some(json!(1)));

        // Some o site depois do backup; a restauração o traz de volta.
        let site_id = body(&site.text())["id"].as_i64().unwrap();
        let deleted = request.delete(&format!("/api/sites/{site_id}")).await;
        assert!(deleted.status_code().is_success(), "{}", deleted.text());

        let restored = request
            .post("/api/backup/system/copies/restore")
            .json(&json!({ "storageDestinationId": id, "key": key }))
            .await;
        assert_eq!(restored.status_code(), 200, "{}", restored.text());
        let sites = request.get("/api/sites").await;
        assert!(sites.text().contains("Matriz"), "{}", sites.text());
    })
    .await;
    std::env::remove_var("STORAGE_LOCAL_ROOT");
}

/// A credencial entra e não sai: nem na criação, nem no detalhe, nem na
/// lista. Editar sem redigitar a senha mantém a gravada.
#[tokio::test]
#[serial]
async fn o_segredo_do_s3_nunca_volta_para_a_tela() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session_with_role(&mut request, &ctx, Role::Admin).await;

        let payload = |secret: &str| {
            json!({
                "name": "Bucket da empresa",
                "provider": "cloudflare_r2",
                "config": {
                    "type": "s3",
                    "bucket": "copias",
                    "endpoint": "https://conta.r2.cloudflarestorage.com",
                    "accessKeyId": "AKIA-TESTE",
                    "secretAccessKey": secret
                }
            })
        };

        let created = request
            .post("/api/storages")
            .json(&payload("segredo-real"))
            .await;
        assert_eq!(created.status_code(), 201, "{}", created.text());
        assert!(!created.text().contains("segredo-real"));
        let id = body(&created.text())["id"].as_i64().unwrap();
        assert_eq!(
            body(&created.text())["secretsSet"],
            json!(["secretAccessKey"])
        );
        assert_eq!(body(&created.text())["target"], json!("s3://copias"));

        let updated = request
            .put(&format!("/api/storages/{id}"))
            .json(&payload(""))
            .await;
        assert_eq!(updated.status_code(), 200, "{}", updated.text());
        assert_eq!(
            body(&updated.text())["secretsSet"],
            json!(["secretAccessKey"])
        );

        let detail = request.get(&format!("/api/storages/{id}")).await;
        let list = request.get("/api/storages").await;
        for text in [detail.text(), list.text()] {
            assert!(!text.contains("segredo-real"), "{text}");
        }
    })
    .await;
}

#[tokio::test]
#[serial]
async fn cadastro_invalido_e_recusado_com_a_razao() {
    let _root = isolated_local_root();
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session_with_role(&mut request, &ctx, Role::Admin).await;

        // MinIO sem endpoint não tem para onde mandar.
        let minio = request
            .post("/api/storages")
            .json(&json!({
                "name": "MinIO",
                "provider": "minio",
                "config": { "type": "s3", "bucket": "b", "accessKeyId": "k", "secretAccessKey": "s" }
            }))
            .await;
        assert_eq!(minio.status_code(), 422, "{}", minio.text());
        assert!(minio.text().contains("endpoint"), "{}", minio.text());

        // Pasta local que escapa da raiz alcançaria o banco do sistema.
        let escape = request
            .post("/api/storages")
            .json(&json!({
                "name": "Fuga",
                "provider": "local",
                "config": { "type": "local", "basePath": "../" }
            }))
            .await;
        assert_eq!(escape.status_code(), 422, "{}", escape.text());
    })
    .await;
    std::env::remove_var("STORAGE_LOCAL_ROOT");
}

#[tokio::test]
#[serial]
async fn operador_nao_ve_os_armazenamentos() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session_with_role(&mut request, &ctx, Role::Operator).await;
        let response = request.get("/api/storages").await;
        assert_eq!(response.status_code(), 403, "{}", response.text());
    })
    .await;
}

/// Se o destino falha na gravação do backup do sistema, o plano registra o erro
/// e emite `backup:failed` no barramento de eventos.
#[tokio::test]
#[serial]
async fn falha_no_backup_do_sistema_grava_erro_e_publica_aviso() {
    let root = isolated_local_root();
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session_with_role(&mut request, &ctx, Role::Admin).await;

        // Um arquivo comum no caminho do diretório faz a gravação local falhar na hora.
        std::fs::write(root.path().join("ocupado"), b"arquivo").unwrap();

        let created = request
            .post("/api/storages")
            .json(&json!({
                "name": "Destino quebrado",
                "provider": "local",
                "config": { "type": "local", "basePath": "ocupado" }
            }))
            .await;
        assert_eq!(created.status_code(), 201, "{}", created.text());
        let id = body(&created.text())["id"].as_i64().unwrap();

        let planned = request
            .put("/api/backup/system")
            .json(&json!({
                "storageDestinationId": id,
                "backupEnabled": true,
                "backupIntervalHours": 24,
                "backupRetention": 7
            }))
            .await;
        assert_eq!(planned.status_code(), 200, "{}", planned.text());

        let ran = request.post("/api/backup/system/run").await;
        assert!(!ran.status_code().is_success(), "{}", ran.text());

        let shown = body(&request.get("/api/backup/system").await.text());
        assert_eq!(shown["lastBackupStatus"], json!("failed"), "{shown}");
        assert!(shown["lastBackupError"].as_str().is_some(), "{shown}");

        use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
        let events = netmonitor_core::models::_entities::event_outbox::Entity::find()
            .filter(
                netmonitor_core::models::_entities::event_outbox::Column::Type.eq("backup:failed"),
            )
            .all(&ctx.db)
            .await
            .unwrap();
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(events[0].payload["data"]["kind"], json!("system_backup"));
    })
    .await;
    std::env::remove_var("STORAGE_LOCAL_ROOT");
}

/// Cadastra um destino local em `folder` e devolve o id.
async fn local_storage(request: &TestServer, folder: &str) -> i64 {
    let created = request
        .post("/api/storages")
        .json(&local_payload(folder))
        .await;
    assert_eq!(created.status_code(), 201, "{}", created.text());
    body(&created.text())["id"].as_i64().unwrap()
}

fn local_payload(folder: &str) -> Value {
    json!({
        "name": "Disco",
        "provider": "local",
        "config": { "type": "local", "basePath": folder }
    })
}

/// A `ENCRYPTION_KEY` mudou: a lista manda "edite e informe de novo", então o
/// formulário precisa abrir e salvar.
#[tokio::test]
#[serial]
async fn destino_com_credencial_ilegivel_se_conserta_pela_edicao() {
    use netmonitor_core::models::storage_destinations;

    let _root = isolated_local_root();
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let id = local_storage(&request, "copias").await;
        storage_destinations::ActiveModel {
            id: Set(id),
            config_encrypted: Set("cifrado-com-outra-chave".into()),
            ..Default::default()
        }
        .update(&ctx.db)
        .await
        .unwrap();

        let detail = request.get(&format!("/api/storages/{id}")).await;
        assert_eq!(detail.status_code(), 200, "{}", detail.text());
        let detail = body(&detail.text());
        assert_eq!(detail["target"], Value::Null);
        assert_eq!(detail["config"]["type"], json!("local"));
        assert_eq!(detail["secretsSet"], json!([]));

        let tested = request
            .post("/api/storages/test")
            .json(&json!({
                "id": id,
                "provider": "local",
                "config": { "type": "local", "basePath": "copias" }
            }))
            .await;
        assert_eq!(body(&tested.text())["ok"], json!(true), "{}", tested.text());

        let updated = request
            .put(&format!("/api/storages/{id}"))
            .json(&local_payload("copias"))
            .await;
        assert_eq!(updated.status_code(), 200, "{}", updated.text());
        assert!(body(&updated.text())["target"].is_string());
    })
    .await;
    std::env::remove_var("STORAGE_LOCAL_ROOT");
}

/// Trocar a pasta de um destino com cópias as deixaria sem como restaurar.
#[tokio::test]
#[serial]
async fn mudar_a_pasta_exige_que_as_copias_estejam_na_nova() {
    use netmonitor_core::models::{database_backups, database_connections};

    let root = isolated_local_root();
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let id = local_storage(&request, "antiga").await;
        let edit = |folder: &str| {
            request
                .put(&format!("/api/storages/{id}"))
                .json(&local_payload(folder))
        };

        // Sem cópia nenhuma, mudar de lugar é livre.
        assert_eq!(edit("outra").await.status_code(), 200);
        assert_eq!(edit("antiga").await.status_code(), 200);

        let connection = database_connections::ActiveModel {
            name: Set("ERP".into()),
            engine: Set("postgres".into()),
            host: Set("127.0.0.1".into()),
            port: Set(5432),
            username: Set("erp".into()),
            password_encrypted: Set(String::new()),
            ssl_mode: Set("disable".into()),
            databases: Set(json!([])),
            storage_destination_id: Set(Some(id)),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        database_backups::ActiveModel {
            connection_id: Set(connection.id),
            database_name: Set("erp".into()),
            storage_destination_id: Set(Some(id)),
            object_key: Set(Some("bancos/erp.sql.gz".into())),
            status: Set("success".into()),
            trigger: Set("manual".into()),
            warnings: Set(json!([])),
            started_at: Set(chrono::Utc::now().into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();

        let refused = edit("nova").await;
        assert_eq!(refused.status_code(), 409, "{}", refused.text());
        let detail = request.get(&format!("/api/storages/{id}")).await;
        assert_eq!(
            body(&detail.text())["config"]["basePath"],
            json!("antiga"),
            "a recusa não muda nada"
        );

        // O operador levou os arquivos: agora vale.
        let moved = root.path().join("nova/bancos");
        std::fs::create_dir_all(&moved).unwrap();
        std::fs::write(moved.join("erp.sql.gz"), b"dump").unwrap();
        let accepted = edit("nova").await;
        assert_eq!(accepted.status_code(), 200, "{}", accepted.text());
    })
    .await;
    std::env::remove_var("STORAGE_LOCAL_ROOT");
}

#[tokio::test]
#[serial]
async fn baixar_informa_o_tamanho_o_nome_e_entra_na_auditoria() {
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};

    let root = isolated_local_root();
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let id = local_storage(&request, "copias").await;
        std::fs::create_dir_all(root.path().join("copias/a b")).unwrap();
        std::fs::write(root.path().join("copias/a b/cópia 100%.gz"), b"12345").unwrap();

        let download = |key: &str| {
            request
                .get(&format!("/api/storages/{id}/download"))
                .add_query_param("key", key)
        };
        let file = download("a b/cópia 100%.gz").await;
        assert_eq!(file.status_code(), 200, "{}", file.text());
        assert_eq!(file.as_bytes().as_ref(), b"12345");
        assert_eq!(file.header("content-length"), "5");
        assert!(file
            .header("content-disposition")
            .to_str()
            .unwrap()
            .ends_with("filename*=UTF-8''c%C3%B3pia%20100%25.gz"));

        assert_eq!(download("a b/sumiu.gz").await.status_code(), 404);
        assert_eq!(download("a b").await.status_code(), 404);

        use netmonitor_core::models::_entities::audit_logs;
        let audited = audit_logs::Entity::find()
            .filter(audit_logs::Column::Description.contains("baixado do destino"))
            .all(&ctx.db)
            .await
            .unwrap();
        assert_eq!(audited.len(), 1, "{audited:?}");
    })
    .await;
    std::env::remove_var("STORAGE_LOCAL_ROOT");
}

/// Apontar o SFTP para outro endereço não entrega a ele a senha gravada — nem
/// pelo "Testar", que conecta antes de salvar.
#[tokio::test]
#[serial]
async fn trocar_o_servidor_sftp_pede_a_senha_de_novo() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let payload = |host: &str, password: Option<&str>| {
            json!({
                "name": "NAS",
                "provider": "sftp",
                "config": {
                    "type": "sftp", "host": host, "port": 22,
                    "username": "backup", "password": password
                }
            })
        };
        let created = request
            .post("/api/storages")
            .json(&payload("127.0.0.1", Some("s3nh4")))
            .await;
        assert_eq!(created.status_code(), 201, "{}", created.text());
        let id = body(&created.text())["id"].as_i64().unwrap();

        let mut draft = payload("localhost", None);
        draft["id"] = json!(id);
        let tested = request.post("/api/storages/test").json(&draft).await;
        let tested = body(&tested.text());
        assert_eq!(tested["ok"], json!(false));
        assert!(
            tested["message"]
                .as_str()
                .unwrap()
                .contains("senha de novo"),
            "{tested}"
        );

        let url = format!("/api/storages/{id}");
        let moved = request.put(&url).json(&payload("localhost", None)).await;
        assert_eq!(moved.status_code(), 422, "{}", moved.text());
        let same = request.put(&url).json(&payload("127.0.0.1", None)).await;
        assert_eq!(same.status_code(), 200, "{}", same.text());
    })
    .await;
}
