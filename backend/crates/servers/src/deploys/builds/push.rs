//! O aviso de push do GitHub App (ADR 023, RC-01/02).
//!
//! A assinatura (`X-Hub-Signature-256`, HMAC-SHA256 com o segredo que o
//! GitHub gerou para o app) é conferida **antes** de ler o corpo — contra o
//! segredo de cada conexão desta central; o aviso que não bate com nenhuma é
//! descartado. Só compila push em branch ou tag que algum alvo ativo da
//! aplicação acompanha; branch apagada e qualquer outro evento são ignorados.

use hmac::{Hmac, KeyInit, Mac};
use loco_rs::app::AppContext;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use ts_rs::TS;

use netmonitor_core::shared::errors::{AppError, AppResult};

use super::{request, Ask, BuildTrigger};
use crate::{
    deploys::{
        applications, connections,
        refs::{self, GitRef},
        short_sha,
    },
    dtos::deploys::Builder,
};

pub const SIGNATURE_HEADER: &str = "x-hub-signature-256";
pub const EVENT_HEADER: &str = "x-github-event";
pub const DELIVERY_HEADER: &str = "x-github-delivery";

/// O corpo bate com a assinatura?
#[must_use]
pub fn signed_by(secret: &str, body: &[u8], signature: &str) -> bool {
    let Some(hex) = signature.trim().strip_prefix("sha256=") else {
        return false;
    };
    let Ok(expected) = hex::decode(hex) else {
        return false;
    };
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(secret.as_bytes()) else {
        return false;
    };
    mac.update(body);
    mac.verify_slice(&expected).is_ok()
}

#[derive(Debug, Deserialize)]
struct Payload {
    #[serde(rename = "ref")]
    git_ref: String,
    after: String,
    #[serde(default)]
    deleted: bool,
    repository: Repository,
    #[serde(default)]
    head_commit: Option<Commit>,
    #[serde(default)]
    pusher: Option<Pusher>,
}

#[derive(Debug, Deserialize)]
struct Repository {
    full_name: String,
}

#[derive(Debug, Deserialize)]
struct Commit {
    #[serde(default)]
    message: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Pusher {
    #[serde(default)]
    name: Option<String>,
}

#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(
    export,
    export_to = "../../frontend/src/bindings/",
    rename = "DeployPushResponse"
)]
pub struct PushResponse {
    pub message: String,
    #[ts(type = "number[]")]
    pub builds: Vec<i64>,
}

fn ignored(message: impl Into<String>) -> PushResponse {
    PushResponse {
        message: message.into(),
        builds: Vec::new(),
    }
}

/// Trata um aviso do GitHub App.
///
/// # Errors
///
/// `Unauthorized` sem assinatura válida; `Validation` com corpo inválido.
pub async fn handle(
    ctx: &AppContext,
    event: &str,
    delivery: Option<&str>,
    signature: &str,
    body: &[u8],
) -> AppResult<PushResponse> {
    let mut connection = None;
    for (row, secret) in connections::webhook_secrets(&ctx.db).await? {
        if signed_by(&secret, body, signature) {
            connection = Some(row);
            break;
        }
    }
    let connection =
        connection.ok_or_else(|| AppError::unauthorized("Assinatura do GitHub inválida"))?;

    match event {
        "ping" => return Ok(ignored("pong")),
        "push" => {}
        "workflow_job" => {
            return crate::ci_runners::demand::handle_webhook(ctx, &connection, delivery, body)
                .await;
        }
        other => return Ok(ignored(format!("Evento {other} ignorado"))),
    }
    let payload: Payload = serde_json::from_slice(body)
        .map_err(|error| AppError::validation(format!("Aviso de push inválido: {error}")))?;
    if payload.deleted || payload.after.chars().all(|c| c == '0') {
        return Ok(ignored("Branch ou tag apagada: nada a compilar"));
    }
    let Ok(reference) = GitRef::parse(&payload.git_ref) else {
        return Ok(ignored("Só branch ou tag compila"));
    };
    let commit = payload.after.to_lowercase();
    agent_protocol::docker::stacks::validate_commit(&commit)
        .map_err(|error| AppError::validation(error.to_string()))?;

    let mut created = Vec::new();
    let mut followed_by_any = false;
    for application in applications::by_repository(&ctx.db, &payload.repository.full_name).await? {
        if Builder::parse(&application.builder) != Builder::Netmonitor
            || application.github_connection_id != Some(connection.id)
        {
            continue;
        }
        let followed = applications::targets_of(&ctx.db, application.id)
            .await?
            .iter()
            .any(|target| target.enabled && refs::matches(&target.reference, &reference));
        if !followed {
            continue;
        }
        followed_by_any = true;
        let requested = request(
            ctx,
            Ask {
                application_id: application.id,
                reference: Some(payload.git_ref.clone()),
                commit_sha: commit.clone(),
                commit_message: payload
                    .head_commit
                    .as_ref()
                    .and_then(|head| head.message.clone()),
                trigger: BuildTrigger::Push,
                triggered_by: payload
                    .pusher
                    .as_ref()
                    .and_then(|pusher| pusher.name.clone()),
                delivery_id: delivery.map(ToString::to_string),
                no_cache: false,
            },
        )
        .await;
        match requested {
            Ok(Some(build)) => created.push(build.id),
            // Já compilado, ou a aplicação foi removida enquanto o aviso chegava.
            Ok(None) | Err(AppError::NotFound(_)) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(PushResponse {
        message: if !created.is_empty() {
            format!("{} compilação(ões) na fila", created.len())
        } else if followed_by_any {
            format!(
                "O commit {} já foi compilado (ou está na fila) para {}",
                short_sha(&commit),
                reference.name()
            )
        } else {
            format!(
                "Nenhuma aplicação compila {} deste repositório",
                reference.name()
            )
        },
        builds: created,
    })
}

#[cfg(test)]
mod tests {
    use sea_orm::{ActiveModelTrait, ConnectOptions, Database, EntityTrait, Set};
    use serde_json::json;

    use netmonitor_core::{
        agents::hub::AgentHub,
        events::EventBus,
        models::{ci_runner_demand, ci_runner_pools, deploy_github_connections, probes},
        shared::crypto,
    };

    use super::*;
    use crate::{
        ci_runners::{demand, PoolStatus},
        migrations::{MigratorTrait, TestMigrator},
    };

    fn sign(secret: &str, body: &[u8]) -> String {
        let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("hmac");
        mac.update(body);
        format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
    }

    async fn test_ctx() -> AppContext {
        let options = ConnectOptions::new("sqlite::memory:")
            .max_connections(1)
            .min_connections(1)
            .to_owned();
        let db = Database::connect(options).await.expect("sqlite");
        TestMigrator::up(&db, None).await.expect("migrations");
        let mut ctx = loco_rs::tests_cfg::app::get_app_context().await;
        ctx.db = db;
        ctx.shared_store.insert(EventBus::create());
        AgentHub::install(&ctx);
        ctx
    }

    #[test]
    fn assinatura_do_github() {
        // Exemplo da documentação do GitHub ("Validating webhook deliveries").
        let secret = "It's a Secret to Everybody";
        let body = b"Hello, World!";
        let signature = "sha256=757107ea0eb2509fc211221cce984b8a37570b6d7586c22c46f4379c8b043e17";
        assert!(signed_by(secret, body, signature));
        assert!(!signed_by("outro", body, signature));
        assert!(!signed_by(secret, b"Hello, World?", signature));
        assert!(!signed_by(secret, body, "sha1=abc"));
    }

    #[tokio::test]
    async fn workflow_job_exige_hmac_antes_de_ler_o_corpo_e_roteia_para_demanda() {
        let ctx = test_ctx().await;
        let secret = "segredo-do-app";
        let encrypted_secret = crypto::encrypt(secret).expect("cifra");

        let agent = probes::ActiveModel {
            name: Set("win-host".into()),
            token_hash: Set("hash".into()),
            status: Set("online".into()),
            configuration: Set(Some(json!({ "role": "agent" }))),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .expect("agente");

        let conn = deploy_github_connections::ActiveModel {
            account_login: Set("dono".into()),
            account_type: Set("User".into()),
            app_id: Set(42),
            app_slug: Set("netmonitor-test".into()),
            client_id: Set("Iv1.test".into()),
            private_key_encrypted: Set("ilegivel".into()),
            webhook_secret_encrypted: Set(Some(encrypted_secret)),
            installation_id: Set(Some(9)),
            can_write: Set(false),
            can_manage_runners: Set(true),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .expect("conexão");

        ci_runner_pools::ActiveModel {
            name: Set("win-on-demand".into()),
            probe_id: Set(agent.id),
            github_connection_id: Set(conn.id),
            scope: Set("repository".into()),
            repository: Set(Some("dono/repo-win".into())),
            labels: Set("[\"flutter\"]".into()),
            desired_runners: Set(1),
            image: Set("ghcr.io/actions/actions-runner:2.338.2".into()),
            tool_cache: Set(false),
            public_repository: Set(false),
            enabled: Set(true),
            status: Set(PoolStatus::Healthy.as_str().into()),
            failures: Set(0),
            runtime: Set("native".into()),
            scaling_mode: Set(demand::SCALING_ON_DEMAND.into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .expect("pool");

        // Assinatura inválida com JSON malformado -> Unauthorized (nunca Validation!).
        let err = handle(
            &ctx,
            "workflow_job",
            Some("d0"),
            "sha256=deadbeef",
            b"{malformado",
        )
        .await
        .expect_err("assinatura inválida deve falhar antes do parse");
        assert_eq!(err.status(), axum::http::StatusCode::UNAUTHORIZED);

        // Ping segue intacto.
        let ping_body = b"{}";
        let ping_sig = sign(secret, ping_body);
        let pong = handle(&ctx, "ping", Some("d-ping"), &ping_sig, ping_body)
            .await
            .expect("ping");
        assert_eq!(pong.message, "pong");
        assert!(pong.builds.is_empty());

        // workflow_job assinado cria demanda e devolve PushResponse sem builds.
        let body = serde_json::to_vec(&json!({
            "action": "queued",
            "workflow_job": {
                "id": 55501,
                "name": "build-win",
                "labels": ["self-hosted", "netmonitor", "windows", "flutter"]
            },
            "repository": {
                "full_name": "dono/repo-win",
                "private": true
            }
        }))
        .expect("json");
        let sig = sign(secret, &body);
        let resp = handle(&ctx, "workflow_job", Some("d1"), &sig, &body)
            .await
            .expect("workflow_job");
        assert!(resp.builds.is_empty());
        assert!(resp.message.contains("55501"));

        let stored = ci_runner_demand::Entity::find()
            .all(&ctx.db)
            .await
            .expect("demands");
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].github_job_id, 55501);
        assert_eq!(stored[0].status, demand::DEMAND_QUEUED);
    }
}
