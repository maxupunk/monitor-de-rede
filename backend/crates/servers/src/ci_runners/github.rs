//! O que os runners self-hosted pedem ao GitHub (ADR 029) — todo HTTP fica
//! na central, com o [`Client`] do deploy contínuo.
//!
//! Quem chama passa um cliente de [`crate::deploys::access::runners_client`]:
//! token de instalação do GitHub App, de um repositório só e só com
//! `administration`. A configuração JIT volta como [`Secret`] e nunca é
//! gravada, registrada em log nem publicada.

use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::json;

use agent_protocol::docker::stacks::Secret;
use netmonitor_core::shared::errors::{AppError, AppResult};

use crate::deploys::github::{split_repository, Client, GitHubError};

/// O grupo padrão de runners de um repositório.
const DEFAULT_RUNNER_GROUP: i64 = 1;
/// A pasta de trabalho dentro do container do runner.
const WORK_FOLDER: &str = "_work";
/// A única política de PR de fork aceita em repositório público: todo
/// contribuidor externo precisa de aprovação antes de rodar workflow.
pub const REQUIRED_FORK_APPROVAL: &str = "all_external_contributors";

/// A configuração de uso único de um runner, gerada pelo GitHub.
#[derive(Debug, Clone)]
pub struct Jit {
    /// O id do runner no GitHub (para o `DELETE` dele).
    pub runner_id: i64,
    pub config: Secret,
}

#[derive(Deserialize)]
struct JitRunner {
    id: i64,
}

#[derive(Deserialize)]
struct JitResponse {
    runner: JitRunner,
    encoded_jit_config: String,
}

/// A visibilidade do repositório.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct Visibility {
    pub private: bool,
}

/// A política de aprovação de PR de fork do repositório.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForkApproval {
    pub approval_policy: String,
}

impl ForkApproval {
    /// Exige aprovação de todo contribuidor externo.
    #[must_use]
    pub fn is_strict(&self) -> bool {
        self.approval_policy == REQUIRED_FORK_APPROVAL
    }
}

fn repo_path(repository: &str) -> AppResult<String> {
    let (owner, name) = split_repository(repository)
        .ok_or_else(|| AppError::validation("Repositório inválido: use dono/repo"))?;
    Ok(format!("/repos/{owner}/{name}"))
}

/// Gera a configuração JIT de um runner efêmero (`POST
/// .../actions/runners/generate-jitconfig`).
///
/// # Errors
///
/// `Validation` com repositório malformado; GitHub (sem
/// `administration: write`, nome repetido...).
pub async fn generate_jit(
    client: &Client,
    repository: &str,
    name: &str,
    labels: &[String],
) -> AppResult<Jit> {
    let path = format!(
        "{}/actions/runners/generate-jitconfig",
        repo_path(repository)?
    );
    let body = json!({
        "name": name,
        "runner_group_id": DEFAULT_RUNNER_GROUP,
        "labels": labels,
        "work_folder": WORK_FOLDER,
    });
    let response: JitResponse = client.write(Method::POST, &path, &body).await?;
    Ok(Jit {
        runner_id: response.runner.id,
        config: Secret::new(response.encoded_jit_config),
    })
}

/// A resposta do GitHub ao pedido de remover um runner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Removal {
    /// Removido, ou já não existia.
    Removed,
    /// O GitHub recusou: o runner está rodando um job.
    Busy,
}

/// Remove o runner do GitHub. Runner que já não existe conta como removido.
///
/// # Errors
///
/// `Validation` com repositório malformado; GitHub, menos `NotFound` e a
/// recusa por runner ocupado.
pub async fn delete_runner(
    client: &Client,
    repository: &str,
    runner_id: i64,
) -> AppResult<Removal> {
    let path = format!("{}/actions/runners/{runner_id}", repo_path(repository)?);
    match client.send_empty::<()>(Method::DELETE, &path, None).await {
        Ok(()) | Err(GitHubError::NotFound(_)) => Ok(Removal::Removed),
        Err(GitHubError::Rejected(_)) => Ok(Removal::Busy),
        Err(error) => Err(error.into()),
    }
}

/// O repositório é privado?
///
/// # Errors
///
/// `Validation` com repositório malformado; GitHub.
pub async fn visibility(client: &Client, repository: &str) -> AppResult<Visibility> {
    Ok(client.get(&repo_path(repository)?).await?)
}

fn fork_approval_path(repository: &str) -> AppResult<String> {
    Ok(format!(
        "{}/actions/permissions/fork-pr-contributor-approval",
        repo_path(repository)?
    ))
}

/// A política de aprovação de PR de fork em vigor.
///
/// # Errors
///
/// `Validation` com repositório malformado; GitHub.
pub async fn fork_approval(client: &Client, repository: &str) -> AppResult<ForkApproval> {
    Ok(client.get(&fork_approval_path(repository)?).await?)
}

/// Passa a exigir aprovação de todo contribuidor externo
/// ([`REQUIRED_FORK_APPROVAL`]).
///
/// # Errors
///
/// `Validation` com repositório malformado; GitHub.
pub async fn require_fork_approval(client: &Client, repository: &str) -> AppResult<()> {
    let body = ForkApproval {
        approval_policy: REQUIRED_FORK_APPROVAL.to_string(),
    };
    client
        .send_empty(Method::PUT, &fork_approval_path(repository)?, Some(&body))
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caminho_do_repositorio() {
        assert_eq!(
            repo_path("maxupunk/monitor-de-rede").expect("ok"),
            "/repos/maxupunk/monitor-de-rede"
        );
        assert!(repo_path("../x").is_err());
        assert!(repo_path("sem-barra").is_err());
    }

    #[test]
    fn so_a_politica_estrita_vale() {
        let strict = ForkApproval {
            approval_policy: REQUIRED_FORK_APPROVAL.into(),
        };
        assert!(strict.is_strict());
        let loose = ForkApproval {
            approval_policy: "first_time_contributors".into(),
        };
        assert!(!loose.is_strict());
    }

    #[test]
    fn jit_nao_aparece_no_debug() {
        let jit = Jit {
            runner_id: 7,
            config: Secret::new("segredo-jit"),
        };
        assert!(!format!("{jit:?}").contains("segredo-jit"));
    }

    async fn mock_github(router: axum::Router) -> (String, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        (format!("http://{addr}"), task)
    }

    #[tokio::test]
    async fn operacoes_github_falam_com_as_rotas_certas() {
        use axum::{
            extract::Path,
            http::StatusCode,
            routing::{delete, get, post},
            Json, Router,
        };
        use serde_json::Value;

        let router = Router::new()
            .route(
                "/repos/{owner}/{repo}/actions/runners/generate-jitconfig",
                post(
                    |Path((owner, repo)): Path<(String, String)>, Json(body): Json<Value>| async move {
                        assert_eq!(owner, "maxupunk");
                        assert_eq!(repo, "monitor-de-rede");
                        assert_eq!(body["name"], "netmonitor-ci-1");
                        assert_eq!(body["runner_group_id"], 1);
                        assert_eq!(body["work_folder"], "_work");
                        assert_eq!(body["labels"], json!(["self-hosted", "netmonitor"]));
                        Json(json!({
                            "runner": { "id": 42 },
                            "encoded_jit_config": "eyJqaXQiOiJvayJ9"
                        }))
                    },
                ),
            )
            .route(
                "/repos/{owner}/{repo}/actions/runners/{id}",
                delete(|Path((_o, _r, id)): Path<(String, String, i64)>| async move {
                    match id {
                        42 => StatusCode::NO_CONTENT,
                        43 => StatusCode::UNPROCESSABLE_ENTITY,
                        _ => StatusCode::NOT_FOUND,
                    }
                }),
            )
            .route(
                "/repos/{owner}/{repo}",
                get(|| async { Json(json!({ "private": false })) }),
            )
            .route(
                "/repos/{owner}/{repo}/actions/permissions/fork-pr-contributor-approval",
                get(|| async {
                    Json(json!({ "approval_policy": "first_time_contributors" }))
                })
                .put(|Json(body): Json<ForkApproval>| async move {
                    assert_eq!(body.approval_policy, REQUIRED_FORK_APPROVAL);
                    StatusCode::NO_CONTENT
                }),
            );

        let (base, handle) = mock_github(router).await;
        let client = Client::with_base(&base, Some("tok".into())).expect("cliente");
        let repo = "maxupunk/monitor-de-rede";

        let jit = generate_jit(
            &client,
            repo,
            "netmonitor-ci-1",
            &["self-hosted".into(), "netmonitor".into()],
        )
        .await
        .expect("jit");
        assert_eq!(jit.runner_id, 42);
        assert_eq!(jit.config.expose(), "eyJqaXQiOiJvayJ9");

        for (id, expected) in [
            (42, Removal::Removed),
            (43, Removal::Busy),
            (999, Removal::Removed),
        ] {
            let removal = delete_runner(&client, repo, id).await.expect("delete");
            assert_eq!(removal, expected, "runner {id}");
        }

        let vis = visibility(&client, repo).await.expect("visibility");
        assert!(!vis.private);

        let approval = fork_approval(&client, repo).await.expect("fork approval");
        assert!(!approval.is_strict());
        require_fork_approval(&client, repo)
            .await
            .expect("require fork approval");

        handle.abort();
    }
}
