//! As chaves de API da IA em repouso e nas saídas da central.
//!
//! O que se afirma aqui: a chave salva pela API vai cifrada ao banco e ao
//! arquivo de backup, e nenhuma rota de configuração a devolve — a do Decisor
//! inclusive em `/api/ai/settings`, para qualquer papel; um backup antigo, com
//! a chave em claro, restaura, funciona e termina cifrado; e uma chave que a
//! `ENCRYPTION_KEY` não abre é avisada sem derrubar o resto.

use backend::app::App;
use base64::Engine as _;
use loco_rs::testing::prelude::*;
use netmonitor_assistant::settings::{self, STORAGE_KEY};
use netmonitor_core::{ai::sealed_keys, models::system_settings, roles::Role};
use sea_orm::DatabaseConnection;
use serde_json::{json, Value};
use serial_test::serial;

use super::prepare_data::session_with_role;

const CHAT_KEY: &str = "sk-or-segredo-do-chat";
const DECIDER_KEY: &str = "ts-segredo-do-decisor";
const MASK: &str = "********";

async fn stored(db: &DatabaseConnection) -> String {
    system_settings::Model::get(db, STORAGE_KEY)
        .await
        .unwrap()
        .and_then(|row| row.value)
        .expect("configuração da IA gravada")
}

async fn store(db: &DatabaseConnection, value: &Value) {
    system_settings::Model::set(db, STORAGE_KEY, Some(value.to_string()))
        .await
        .unwrap();
}

fn leaks(text: &str) -> bool {
    text.contains(CHAT_KEY) || text.contains(DECIDER_KEY)
}

#[tokio::test]
#[serial]
async fn chave_vai_cifrada_ao_banco_e_nenhuma_saida_a_devolve() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let decider = json!({
            "enabled": false, "provider": "typesafe", "apiKey": DECIDER_KEY
        });
        let res = request.put("/api/ai/decider").json(&decider).await;
        assert_eq!(res.status_code(), 200, "{}", res.text());
        assert!(!leaks(&res.text()));
        let res = request
            .put("/api/ai/settings")
            .json(&json!({
                "enabled": true, "activeDriver": "openrouter", "openrouterApiKey": CHAT_KEY
            }))
            .await;
        assert_eq!(res.status_code(), 200, "{}", res.text());
        assert!(!leaks(&res.text()), "{}", res.text());

        assert!(!leaks(&stored(&ctx.db).await));
        let loaded = settings::load(&ctx.db).await.unwrap();
        assert_eq!(loaded.openrouter_api_key.as_deref(), Some(CHAT_KEY));
        assert_eq!(loaded.decider.api_key.as_deref(), Some(DECIDER_KEY));

        for route in [
            "/api/ai/settings",
            "/api/ai/decider",
            "/api/backup/export",
            "/api/audit-logs",
        ] {
            let res = request.get(route).await;
            assert_eq!(res.status_code(), 200, "{route}: {}", res.text());
            assert!(!leaks(&res.text()), "{route}");
        }
        let view: Value = request.get("/api/ai/settings").await.json();
        assert_eq!(view["openrouterApiKey"], MASK);
        assert_eq!(view["decider"]["apiKey"], MASK);
        assert_eq!(view["openrouterApiKeyUnreadable"], false);

        // A tela devolve a máscara: a chave continua a mesma.
        let res = request.put("/api/ai/settings").json(&view).await;
        assert_eq!(res.status_code(), 200, "{}", res.text());
        let loaded = settings::load(&ctx.db).await.unwrap();
        assert_eq!(loaded.openrouter_api_key.as_deref(), Some(CHAT_KEY));
        assert_eq!(loaded.decider.api_key.as_deref(), Some(DECIDER_KEY));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn operador_nao_recebe_nenhuma_chave() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session_with_role(&mut request, &ctx, Role::Operator).await;
        store(
            &ctx.db,
            &json!({ "openrouterApiKey": CHAT_KEY, "decider": { "apiKey": DECIDER_KEY } }),
        )
        .await;
        for route in ["/api/ai/settings", "/api/ai/decider"] {
            let res = request.get(route).await;
            assert_eq!(res.status_code(), 200, "{route}: {}", res.text());
            assert!(!leaks(&res.text()), "{route}");
        }
    })
    .await;
}

#[tokio::test]
#[serial]
async fn backup_antigo_com_a_chave_em_claro_restaura_e_termina_cifrado() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session_with_role(&mut request, &ctx, Role::Admin).await;
        store(&ctx.db, &json!({ "openrouterApiKey": CHAT_KEY })).await;
        let file: Value =
            serde_json::from_str(&request.get("/api/backup/export").await.text()).unwrap();
        assert!(leaks(&file.to_string()), "o arquivo antigo a leva em claro");
        store(&ctx.db, &json!({})).await;

        let res = request.post("/api/backup/restore").json(&file).await;
        assert_eq!(res.status_code(), 200, "{}", res.text());
        let loaded = settings::load(&ctx.db).await.unwrap();
        assert_eq!(loaded.openrouter_api_key.as_deref(), Some(CHAT_KEY));

        // Cifrada na própria restauração, sem esperar a rotina do assistente.
        assert!(!leaks(&stored(&ctx.db).await));
        assert!(!sealed_keys::seal_stored(&ctx.db).await.unwrap());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn chave_que_nao_abre_e_avisada_e_o_resto_continua() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let foreign = base64::engine::general_purpose::STANDARD.encode([7_u8; 64]);
        store(
            &ctx.db,
            &json!({
                "enabled": true,
                "activeDriver": "openrouter",
                "openrouterApiKeyEncrypted": foreign,
                "responseStyle": "normal"
            }),
        )
        .await;

        let mut view: Value = request.get("/api/ai/settings").await.json();
        assert_eq!(view["openrouterApiKeyUnreadable"], true);
        assert_eq!(view["openrouterApiKey"], MASK);
        assert_eq!(view["responseStyle"], "normal", "o resto foi lido");

        let test = json!({ "driver": "openrouter", "apiKey": MASK, "model": "" });
        let res = request.post("/api/ai/test-connection").json(&test).await;
        assert_eq!(res.status_code(), 422, "{}", res.text());
        assert!(res.text().contains("Digite a chave de API de novo"));

        // Outro provedor salva, e a chave ilegível fica guardada: devolvida a
        // ENCRYPTION_KEY antiga, ela volta a abrir.
        view["activeDriver"] = json!("ollama");
        let res = request.put("/api/ai/settings").json(&view).await;
        assert_eq!(res.status_code(), 200, "{}", res.text());
        assert!(stored(&ctx.db).await.contains(&foreign));

        // Digitada de novo, o aviso some.
        view["activeDriver"] = json!("openrouter");
        view["openrouterApiKey"] = json!(CHAT_KEY);
        let saved: Value = request.put("/api/ai/settings").json(&view).await.json();
        assert_eq!(saved["openrouterApiKeyUnreadable"], false);
        let text = stored(&ctx.db).await;
        assert!(!text.contains(&foreign) && !leaks(&text));
    })
    .await;
}
