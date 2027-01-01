//! Toda rota da API, sem exceção, passa pelo guarda certo com o papel certo.
//!
//! A lista vem da própria aplicação (`App::routes`), e não de um inventário à
//! mão: rota nova entra na conferência sozinha. Se um destes testes falhar por
//! causa dela, a decisão é consciente — corrigir a política em
//! `services::users::request_is_allowed` ou acrescentar a rota à lista de
//! exceções daqui, com o motivo.

use std::collections::BTreeSet;

use axum::http::Method;
use backend::app::App;
use loco_rs::{app::Hooks, testing::prelude::*};
use netmonitor_core::areas::{Area, AreaPolicies};
use netmonitor_nucleo::services::users::{request_is_allowed, Role};
use serial_test::serial;

use super::prepare_data;

/// Rotas sem sessão, com quem prova a origem no lugar dela.
const PUBLIC: &[&str] = &[
    // Identificação do serviço.
    "GET /api/info",
    // Instalação e login.
    "GET /api/auth/setup",
    "POST /api/auth/setup",
    "POST /api/auth/login",
    "GET /api/auth/verify/{token}",
    "POST /api/auth/magic-link",
    "GET /api/auth/magic-link/{token}",
    "POST /api/auth/resend-verification-mail",
    // `X-Probe-Token`.
    "POST /api/probes/heartbeat",
    "GET /api/probes/tasks",
    "POST /api/probes/results",
    // Código de enrollment ou token do agente; instalador e binário públicos.
    "POST /api/agents/enroll",
    "GET /api/agents/connect",
    "GET /api/agents/install.sh",
    "GET /api/agents/install.ps1",
    "GET /api/agents/release",
    "GET /api/agents/download/{arch}",
    // Token da execução do plugin, na própria URL.
    "GET /api/package-mirror/openwrt/{token}/{*path}",
    // OIDC do GitHub Actions e assinatura HMAC do GitHub App.
    "POST /api/deploy-hooks/github",
    "POST /api/deploy-hooks/github/images",
    "POST /api/deploy-hooks/github-app",
];

/// O que o visualizador muda: só o que é dele mesmo.
const VIEWER_WRITES: &[&str] = &[
    "PUT /api/me/menu",
    "POST /api/me/client-failures",
    "POST /api/push/subscriptions",
    "DELETE /api/push/subscriptions",
    "POST /api/push/test",
    "POST /api/mcp/tokens",
    "DELETE /api/mcp/tokens/{id}",
    "POST /api/mcp/oauth/approve",
    "POST /api/registry/tokens",
    "DELETE /api/registry/tokens/{id}",
];

/// Leituras que entregam segredo ou conteúdo do cliente: o visualizador não as
/// faz. `GET` novo que devolva senha, chave ou arquivo entra aqui.
const SECRET_READS: &[&str] = &[
    "GET /api/users",
    "GET /api/users/{id}",
    "GET /api/backup/export",
    "GET /api/backup/full",
    "GET /api/storages/{id}/download",
    "GET /api/databases/{id}",
    "GET /api/deploys/targets/{id}/env",
    "GET /api/deploys/env-versions/{id}",
    "GET /api/deploys/applications/{id}/build-secrets",
    "GET /api/docker/hosts/{host}/volumes/{name}/export",
    "GET /api/docker/transfers/{id}/files",
    "GET /api/vpn/peers/{id}/config",
    "GET /api/vpn/peers/{id}/qrcode",
];

/// Os recursos do Núcleo (o primeiro segmento depois de `/api`). Recurso de
/// Rede, Servidores ou VPN declara o prefixo no `AreaPolicy` da área; sem isso
/// quem não tem acesso a ela o enxerga pelo papel global.
const CORE_RESOURCES: &[&str] = &[
    "agents",
    "ai",
    "alert-rules",
    "alerts",
    "areas",
    "audit-logs",
    "backup",
    "dashboard",
    "devices",
    "diagnostics",
    "dns",
    "events",
    "firewall",
    "logs",
    "maintenance-windows",
    "mcp",
    "me",
    "monitors",
    "probes",
    "push",
    "scheduled-tasks",
    "server-addresses",
    "settings",
    "sites",
    "storages",
    "users",
];

struct Route {
    method: Method,
    template: String,
}

impl Route {
    fn id(&self) -> String {
        format!("{} {}", self.method, self.template)
    }

    /// O endereço com cada parâmetro trocado por `1`.
    fn path(&self) -> String {
        self.template
            .split('/')
            .map(|part| if part.starts_with('{') { "1" } else { part })
            .collect::<Vec<_>>()
            .join("/")
    }

    fn is_read(&self) -> bool {
        matches!(self.method, Method::GET | Method::HEAD | Method::OPTIONS)
    }

    fn listed_in(&self, list: &[&str]) -> bool {
        list.contains(&self.id().as_str())
    }
}

fn api_routes(ctx: &loco_rs::app::AppContext) -> Vec<Route> {
    let routes: Vec<Route> = App::routes(ctx)
        .collect()
        .into_iter()
        .filter(|route| route.uri.starts_with("/api/"))
        .flat_map(|route| {
            let template = route.uri;
            route.actions.into_iter().map(move |method| Route {
                method,
                template: template.clone(),
            })
        })
        .collect();
    assert!(routes.len() > 250, "só {} rotas lidas", routes.len());
    routes
}

/// Exceção que já não corresponde a rota nenhuma esconde a próxima.
fn assert_exists(routes: &[Route], list: &[&str]) {
    let known: BTreeSet<String> = routes.iter().map(Route::id).collect();
    for entry in list {
        assert!(known.contains(*entry), "a rota `{entry}` não existe mais");
    }
}

#[tokio::test]
#[serial]
async fn toda_rota_fora_da_lista_publica_exige_sessao() {
    request_with_config::<App, _, _>(RequestConfig::default(), |request, ctx| async move {
        let routes = api_routes(&ctx);
        assert_exists(&routes, PUBLIC);
        let mut open = Vec::new();
        for route in routes.iter().filter(|route| !route.listed_in(PUBLIC)) {
            let status = request
                .method(route.method.clone(), &route.path())
                .await
                .status_code();
            if status != 401 {
                open.push(format!("{} -> {status}", route.id()));
            }
        }
        assert!(open.is_empty(), "rotas sem sessão: {open:#?}");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn visualizador_nao_escreve_em_rota_nenhuma_nem_le_segredo() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let routes = api_routes(&ctx);
        assert_exists(&routes, VIEWER_WRITES);
        assert_exists(&routes, SECRET_READS);
        // Visualizador no Núcleo e em todas as áreas.
        prepare_data::session_with_role(&mut request, &ctx, Role::Viewer).await;
        let mut allowed = Vec::new();
        for route in routes.iter().filter(|route| {
            !route.template.starts_with("/api/auth/")
                && !route.listed_in(PUBLIC)
                && !route.listed_in(VIEWER_WRITES)
                && (!route.is_read() || route.listed_in(SECRET_READS))
        }) {
            let status = request
                .method(route.method.clone(), &route.path())
                .await
                .status_code();
            if status != 403 {
                allowed.push(format!("{} -> {status}", route.id()));
            }
        }
        assert!(allowed.is_empty(), "liberadas a quem só lê: {allowed:#?}");
    })
    .await;
}

/// Docker, deploy, bancos, backup, plugins e credenciais de equipamento têm
/// poder de administrador sobre o servidor ou o equipamento do cliente.
#[tokio::test]
#[serial]
async fn operador_nao_escreve_no_que_e_do_administrador() {
    request_with_config::<App, _, _>(RequestConfig::default(), |_request, ctx| async move {
        const ADMIN_ONLY: &[&str] = &[
            "/api/agents",
            "/api/backup",
            "/api/databases",
            "/api/deploys",
            "/api/docker",
            "/api/plugin",
            "/api/storages",
            "/api/users",
            "/api/devices/{id}/access",
            "/api/devices/{id}/credentials",
            "/api/devices/{id}/plugins",
        ];
        let routes = api_routes(&ctx);
        for prefix in ADMIN_ONLY {
            let mut writes = 0;
            for route in routes.iter().filter(|route| {
                route.template.starts_with(prefix) && !route.is_read() && !route.listed_in(PUBLIC)
            }) {
                writes += 1;
                assert!(
                    !request_is_allowed(Role::Operator, &route.method, &route.path()),
                    "{} aceita o operador",
                    route.id()
                );
                assert!(request_is_allowed(
                    Role::Admin,
                    &route.method,
                    &route.path()
                ));
            }
            assert!(writes > 0, "nenhuma escrita em {prefix}");
        }

        // Firewall (ADR 036 / #45): toda mutação é exclusiva do administrador,
        // exceto `POST /api/firewall/targets/{id}/plan` (simulação dry-run),
        // que libera o operador e continua bloqueada para o visualizador.
        let mut fw_admin_writes = 0;
        let mut fw_plan_seen = false;
        for route in routes
            .iter()
            .filter(|route| route.template.starts_with("/api/firewall") && !route.is_read())
        {
            if route.method == Method::POST && route.template == "/api/firewall/targets/{id}/plan" {
                fw_plan_seen = true;
                assert!(request_is_allowed(
                    Role::Admin,
                    &route.method,
                    &route.path()
                ));
                assert!(request_is_allowed(
                    Role::Operator,
                    &route.method,
                    &route.path()
                ));
                assert!(!request_is_allowed(
                    Role::Viewer,
                    &route.method,
                    &route.path()
                ));
            } else {
                fw_admin_writes += 1;
                assert!(
                    !request_is_allowed(Role::Operator, &route.method, &route.path()),
                    "{} aceita o operador",
                    route.id()
                );
                assert!(request_is_allowed(
                    Role::Admin,
                    &route.method,
                    &route.path()
                ));
            }
        }
        assert!(
            fw_plan_seen,
            "rota POST /api/firewall/targets/{{id}}/plan ausente"
        );
        assert!(
            fw_admin_writes > 0,
            "nenhuma escrita admin em /api/firewall"
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn recurso_novo_declara_a_area() {
    request_with_config::<App, _, _>(RequestConfig::default(), |_request, ctx| async move {
        let policies = AreaPolicies::from_context(&ctx);
        let core: BTreeSet<String> = api_routes(&ctx)
            .iter()
            .filter(|route| {
                !route.listed_in(PUBLIC)
                    && !route.template.starts_with("/api/auth/")
                    && policies.area_of_path(&route.path()) == Area::Core
            })
            .filter_map(|route| route.template.split('/').nth(2).map(str::to_owned))
            .collect();
        let expected: BTreeSet<String> = CORE_RESOURCES.iter().map(|&name| name.into()).collect();
        assert_eq!(core, expected);
    })
    .await;
}

/// Rotas que o operador usa, menos para isto: quem recusa é o controller, com
/// o motivo, e não o guarda.
#[tokio::test]
#[serial]
async fn operador_recebe_403_com_o_motivo_no_que_so_o_administrador_faz() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let saved_login = serde_json::json!({ "protocol": "ssh", "savedCredential": "ssh" });
        let cases = [
            (
                Method::PUT,
                "/api/server-addresses",
                serde_json::json!({ "overrides": {}, "custom": [] }),
            ),
            (
                Method::PUT,
                "/api/settings/history-retention",
                serde_json::json!({ "monitorHourlyDays": 90, "logTemplatesDays": 90 }),
            ),
            (Method::POST, "/api/logs/devices/1/provision", saved_login),
            (
                Method::POST,
                "/api/logs/devices/1/provision",
                serde_json::json!({
                    "protocol": "ssh", "username": "admin", "password": "x",
                    "saveCredential": true
                }),
            ),
        ];
        prepare_data::session_with_role(&mut request, &ctx, Role::Operator).await;
        for (method, path, body) in cases {
            let response = request.method(method.clone(), path).json(&body).await;
            assert_eq!(response.status_code(), 403, "{method} {path}");
            assert!(
                response.text().contains("Só o administrador"),
                "{method} {path}: {}",
                response.text()
            );
        }

        // Ler continua liberado, e a senha digitada na hora também: aqui só
        // falta o dispositivo existir.
        for path in ["/api/server-addresses", "/api/settings/history-retention"] {
            assert_eq!(request.get(path).await.status_code(), 200, "{path}");
        }
        let typed = request
            .post("/api/logs/devices/999999/provision")
            .json(&serde_json::json!({
                "protocol": "ssh", "username": "admin", "password": "x"
            }))
            .await;
        assert_eq!(typed.status_code(), 404, "{}", typed.text());
    })
    .await;
}

/// Garante que `process_deps::install` instala `FirewallMemory` ANTES de
/// `DetectionEngine` e `FirewallTrafficService`, evitando que suas sub-memórias
/// sejam anexadas a uma instância temporária descartada (ADR 028).
#[tokio::test]
#[serial]
async fn firewall_memory_anexa_sub_memorias_antes_de_id_keyed_memories() {
    request_with_config::<App, _, _>(RequestConfig::default(), |_request, ctx| async move {
        let fw_memory = netmonitor_firewall::memory::FirewallMemory::from_context(&ctx);
        let children = fw_memory.child_names();
        assert_eq!(
            children.len(),
            3,
            "esperava 3 sub-memórias anexadas (locks de apply + detecção + tráfego), veio: {children:?}"
        );
        assert!(
            children.contains(&"firewall_target_apply_locks"),
            "TargetApplyLocks deve estar anexado à FirewallMemory: {children:?}"
        );
        // E o `invalidate` único do processo alcança a mesma instância sem pânico.
        netmonitor_core::memory::IdKeyedMemories::from_context(&ctx).invalidate();
    })
    .await;
}
