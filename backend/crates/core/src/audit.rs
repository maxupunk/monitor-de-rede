//! Trilha de auditoria (Fase 3 do roadmap).
//!
//! Registra quem alterou cada recurso, quando e como. O service é chamado
//! explicitamente pelos controllers após uma operação bem-sucedida; falhas no
//! log são isoladas e nunca quebram a ação principal.

use axum::http::HeaderMap;
use chrono::{DateTime, Utc};
use sea_orm::{
    sea_query::Query, ActiveModelTrait, ColumnTrait, Condition, ConnectionTrait, EntityTrait,
    QueryFilter, QueryOrder, Set,
};
use serde::Serialize;
use serde_json::Value;

use crate::{
    models::{_entities::users::Column as UserColumn, audit_logs, users},
    shared::{
        errors::{AppError, AppResult},
        pagination::{normalize_limit, normalize_page, paginate, PaginatedResponse},
        sql_like,
    },
};

/// Cabeçalho interno com a identidade de quem passou pelo guarda.
///
/// Existe porque a auditoria e o rate limit da VPN (§7.13) precisam saber
/// *quem* pediu, e o guarda é o único ponto que já validou o token. Escrever no
/// próprio `Request` (em vez de uma extensão tipada) mantém os handlers com
/// extratores infalíveis: um `HeaderMap` nunca falha, uma `Extension` ausente
/// vira 500.
///
/// É um cabeçalho de **requisição**, escrito por nós depois da validação —
/// nada que o cliente mande com esse nome sobrevive, porque o guarda JWT o
/// sobrescreve.
pub const AUTHENTICATED_USER_HEADER: &str = "x-authenticated-user";

/// Marca no registro de auditoria que a ação veio do servidor MCP.
pub const VIA_MCP: &str = "via MCP";

/// Ação registrada na trilha de auditoria.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuditAction {
    Create,
    Update,
    Delete,
    Login,
    Logout,
    /// Execução de uma ação sobre um equipamento (plugin de dispositivo).
    Execute,
}

impl AuditAction {
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            AuditAction::Create => "create",
            AuditAction::Update => "update",
            AuditAction::Delete => "delete",
            AuditAction::Login => "login",
            AuditAction::Logout => "logout",
            AuditAction::Execute => "execute",
        }
    }
}

impl std::fmt::Display for AuditAction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for AuditAction {
    type Err = AppError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_ascii_lowercase().as_str() {
            "create" => Ok(AuditAction::Create),
            "update" => Ok(AuditAction::Update),
            "delete" => Ok(AuditAction::Delete),
            "login" => Ok(AuditAction::Login),
            "logout" => Ok(AuditAction::Logout),
            "execute" => Ok(AuditAction::Execute),
            _ => Err(AppError::validation(format!(
                "Ação de auditoria inválida: {s}"
            ))),
        }
    }
}

/// Tipo de recurso auditado.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceType {
    Device,
    Monitor,
    Site,
    Network,
    User,
    Probe,
    VpnPeer,
    AlertRule,
    /// Um alerta disparado (encerramento manual).
    AlertEvent,
    MaintenanceWindow,
    DockerContainer,
    DockerVolume,
    DockerNetwork,
    DockerImage,
    SystemSetting,
    Plugin,
    Storage,
    DatabaseConnection,
    Backup,
    /// Teste de enlace (ADR 015).
    LinkTest,
    LinkTestSchedule,
    /// Tarefa agendada (ferramenta do catálogo num horário cron).
    ScheduledTask,
    /// Deploy contínuo (ADR 021): aplicação, alvo, credencial, `.env` e cada
    /// deploy pedido ou aprovado.
    Deploy,
    /// Registry de imagens (ADR 022): versões, tokens de acesso, exceções de
    /// vulnerabilidade e configurações.
    Registry,
    /// Credencial SNMP reutilizável (`snmp_profiles`).
    SnmpCredential,
    /// Token pessoal do servidor MCP (ADR 024).
    McpToken,
    /// Execução de ferramenta via servidor MCP (ADR 024).
    McpTool,
    /// Migração de container ou projeto entre servidores (ADR 026).
    DockerTransfer,
    /// Resolvedor DNS usado pelos monitores.
    DnsServer,
    /// Ligação entre dois dispositivos no mapa.
    TopologyLink,
    /// Alvo de firewall gerenciado (ADR 036).
    FirewallTarget,
    /// Revisão/aplicação de firewall (ADR 036).
    FirewallRevision,
    /// Bloqueio rápido de IP/CIDR com TTL (ADR 036).
    FirewallQuickBlock,
}

impl ResourceType {
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            ResourceType::Device => "device",
            ResourceType::Monitor => "monitor",
            ResourceType::Site => "site",
            ResourceType::Network => "network",
            ResourceType::User => "user",
            ResourceType::Probe => "probe",
            ResourceType::VpnPeer => "vpn_peer",
            ResourceType::AlertRule => "alert_rule",
            ResourceType::AlertEvent => "alert_event",
            ResourceType::MaintenanceWindow => "maintenance_window",
            ResourceType::DockerContainer => "docker_container",
            ResourceType::DockerVolume => "docker_volume",
            ResourceType::DockerNetwork => "docker_network",
            ResourceType::DockerImage => "docker_image",
            ResourceType::SystemSetting => "system_setting",
            ResourceType::Plugin => "plugin",
            ResourceType::Storage => "storage",
            ResourceType::DatabaseConnection => "database_connection",
            ResourceType::Backup => "backup",
            ResourceType::LinkTest => "link_test",
            ResourceType::LinkTestSchedule => "link_test_schedule",
            ResourceType::ScheduledTask => "scheduled_task",
            ResourceType::Deploy => "deploy",
            ResourceType::Registry => "registry",
            ResourceType::SnmpCredential => "snmp_credential",
            ResourceType::McpToken => "mcp_token",
            ResourceType::McpTool => "mcp_tool",
            ResourceType::DockerTransfer => "docker_transfer",
            ResourceType::DnsServer => "dns_server",
            ResourceType::TopologyLink => "topology_link",
            ResourceType::FirewallTarget => "firewall_target",
            ResourceType::FirewallRevision => "firewall_revision",
            ResourceType::FirewallQuickBlock => "firewall_quick_block",
        }
    }
}

impl std::fmt::Display for ResourceType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for ResourceType {
    type Err = AppError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_ascii_lowercase().as_str() {
            "device" => Ok(ResourceType::Device),
            "monitor" => Ok(ResourceType::Monitor),
            "site" => Ok(ResourceType::Site),
            "network" => Ok(ResourceType::Network),
            "user" => Ok(ResourceType::User),
            "probe" => Ok(ResourceType::Probe),
            "vpn_peer" | "vpnpeer" => Ok(ResourceType::VpnPeer),
            "alert_rule" | "alertrule" => Ok(ResourceType::AlertRule),
            "alert_event" | "alertevent" => Ok(ResourceType::AlertEvent),
            "maintenance_window" | "maintenancewindow" => Ok(ResourceType::MaintenanceWindow),
            "docker_container" | "dockercontainer" => Ok(ResourceType::DockerContainer),
            "docker_volume" | "dockervolume" => Ok(ResourceType::DockerVolume),
            "docker_network" | "dockernetwork" => Ok(ResourceType::DockerNetwork),
            "docker_image" | "dockerimage" => Ok(ResourceType::DockerImage),
            "system_setting" | "systemsetting" | "settings" => Ok(ResourceType::SystemSetting),
            "plugin" => Ok(ResourceType::Plugin),
            "storage" => Ok(ResourceType::Storage),
            "database_connection" | "databaseconnection" => Ok(ResourceType::DatabaseConnection),
            "backup" => Ok(ResourceType::Backup),
            "link_test" | "linktest" => Ok(ResourceType::LinkTest),
            "link_test_schedule" | "linktestschedule" => Ok(ResourceType::LinkTestSchedule),
            "scheduled_task" | "scheduledtask" => Ok(ResourceType::ScheduledTask),
            "deploy" => Ok(ResourceType::Deploy),
            "registry" => Ok(ResourceType::Registry),
            "snmp_credential" | "snmpcredential" => Ok(ResourceType::SnmpCredential),
            "mcp_token" | "mcptoken" => Ok(ResourceType::McpToken),
            "mcp_tool" | "mcptool" => Ok(ResourceType::McpTool),
            "docker_transfer" | "dockertransfer" => Ok(ResourceType::DockerTransfer),
            "dns_server" | "dnsserver" => Ok(ResourceType::DnsServer),
            "topology_link" | "topologylink" => Ok(ResourceType::TopologyLink),
            "firewall_target" | "firewalltarget" => Ok(ResourceType::FirewallTarget),
            "firewall_revision" | "firewallrevision" => Ok(ResourceType::FirewallRevision),
            "firewall_quick_block" | "firewallquickblock" => Ok(ResourceType::FirewallQuickBlock),
            _ => Err(AppError::validation(format!(
                "Tipo de recurso inválido: {s}"
            ))),
        }
    }
}

/// Quem executou a ação auditada.
#[derive(Debug, Clone, Default)]
pub struct AuditActor {
    pub user_id: Option<i64>,
    pub ip: Option<String>,
    pub user_agent: Option<String>,
}

impl AuditActor {
    /// Cria um ator já identificado por `user_id`, extraindo IP e user-agent.
    #[must_use]
    pub fn from_user_id(user_id: i64, headers: &HeaderMap) -> Self {
        Self {
            user_id: Some(user_id),
            ip: extract_ip(headers),
            user_agent: extract_user_agent(headers),
        }
    }

    /// Resolve o ator a partir do cabeçalho interno gravado pelo guarda JWT.
    ///
    /// O `user_id` é buscado no banco a partir do `pid`. Quando o header está
    /// ausente ou o usuário não existe, o log ainda é gerado sem `user_id`
    /// (ex.: ações do setup inicial).
    ///
    /// # Errors
    ///
    /// Propaga erro do banco ao buscar o usuário.
    pub async fn from_headers<C: ConnectionTrait>(headers: &HeaderMap, db: &C) -> AppResult<Self> {
        let pid = headers
            .get(AUTHENTICATED_USER_HEADER)
            .and_then(|value| value.to_str().ok());

        let user_id = match pid {
            Some(pid) => users::Model::find_by_pid(db, pid).await.ok().map(|u| u.id),
            None => None,
        };

        Ok(Self {
            user_id,
            ip: extract_ip(headers),
            user_agent: extract_user_agent(headers),
        })
    }
}

/// Diff opcional entre o estado anterior e o novo.
#[derive(Debug, Clone, Default)]
pub struct AuditChanges {
    pub old: Option<Value>,
    pub new: Option<Value>,
}

/// Entrada para gravação de um evento de auditoria.
#[derive(Debug, Clone)]
pub struct AuditEntryInput {
    pub action: AuditAction,
    pub resource_type: ResourceType,
    pub resource_id: Option<i64>,
    pub resource_label: Option<String>,
    pub description: Option<String>,
    pub changes: Option<AuditChanges>,
}

/// Registra uma ação do usuário da requisição sobre um recurso, sem
/// alteração detalhada.
///
/// É o atalho que os controllers usam: o ator sai dos cabeçalhos e uma falha de
/// gravação vira só log — a operação principal não falha porque a auditoria
/// falhou.
pub async fn record<C: ConnectionTrait>(
    db: &C,
    headers: &HeaderMap,
    action: AuditAction,
    resource_type: ResourceType,
    resource: (i64, &str),
    description: impl Into<String>,
) {
    let actor = AuditActor::from_headers(headers, db)
        .await
        .unwrap_or_default();
    record_as(
        db,
        actor,
        AuditEntryInput {
            action,
            resource_type,
            resource_id: Some(resource.0),
            resource_label: Some(resource.1.to_owned()),
            description: Some(description.into()),
            changes: None,
        },
    )
    .await;
}

/// Registra a mudança de uma configuração do sistema, com o antes e o depois.
/// Salvar sem mudar nada não vira registro.
///
/// O documento vai inteiro para a trilha: só serve para configuração **sem
/// segredo**.
pub async fn record_setting<C: ConnectionTrait, T: Serialize>(
    db: &C,
    headers: &HeaderMap,
    label: &str,
    description: &str,
    old: &T,
    new: &T,
) {
    let (old, new) = (
        serde_json::to_value(old).ok(),
        serde_json::to_value(new).ok(),
    );
    if old == new {
        return;
    }
    let actor = AuditActor::from_headers(headers, db)
        .await
        .unwrap_or_default();
    record_as(
        db,
        actor,
        AuditEntryInput {
            action: AuditAction::Update,
            resource_type: ResourceType::SystemSetting,
            resource_id: None,
            resource_label: Some(label.to_owned()),
            description: Some(description.to_owned()),
            changes: Some(AuditChanges { old, new }),
        },
    )
    .await;
}

/// Grava a entrada de um ator já conhecido; a falha vira só log.
pub async fn record_as<C: ConnectionTrait>(db: &C, actor: AuditActor, entry: AuditEntryInput) {
    if let Err(error) = AuditService::new(db).log(actor, entry).await {
        tracing::warn!(%error, "falha ao gravar a auditoria");
    }
}

/// Filtros para listagem de auditoria.
#[derive(Debug, Clone, Default)]
pub struct AuditFilters {
    pub user_id: Option<i64>,
    pub resource_type: Option<String>,
    pub resource_id: Option<i64>,
    pub action: Option<String>,
    pub from: Option<DateTime<Utc>>,
    pub to: Option<DateTime<Utc>>,
    /// Texto na descrição, no nome do recurso, no IP ou no e-mail de quem fez,
    /// sem caixa (exato para ASCII).
    pub search: Option<String>,
}

/// Service de auditoria.
pub struct AuditService<'a, C> {
    db: &'a C,
}

impl<'a, C: ConnectionTrait> AuditService<'a, C> {
    #[must_use]
    pub fn new(db: &'a C) -> Self {
        Self { db }
    }

    /// Grava um evento de auditoria.
    ///
    /// Erros são logados com `warn!` e suprimidos: a operação principal não deve
    /// falhar porque a auditoria falhou.
    ///
    /// # Errors
    ///
    /// Propaga erro do banco. **Quem chama deve ignorar o erro** na maioria dos
    /// casos, usando `let _ = ...` ou `.ok()`.
    pub async fn log(
        &self,
        actor: AuditActor,
        input: AuditEntryInput,
    ) -> AppResult<audit_logs::Model> {
        let changes_json = input.changes.map(|c| {
            serde_json::json!({
                "old": c.old,
                "new": c.new,
            })
        });

        let row = audit_logs::ActiveModel {
            user_id: Set(actor.user_id),
            action: Set(input.action.to_string()),
            resource_type: Set(Some(input.resource_type.to_string())),
            resource_id: Set(input.resource_id),
            resource_label: Set(input.resource_label),
            description: Set(input.description),
            changes: Set(changes_json),
            ip_address: Set(actor.ip),
            user_agent: Set(actor.user_agent),
            ..Default::default()
        }
        .insert(self.db)
        .await?;

        Ok(row)
    }

    /// Lista eventos de auditoria com filtros e paginação.
    ///
    /// # Errors
    ///
    /// Propaga erro do banco.
    pub async fn list(
        &self,
        filters: AuditFilters,
        page: Option<u64>,
        limit: Option<u64>,
    ) -> AppResult<PaginatedResponse<audit_logs::Model>> {
        let mut query = audit_logs::Entity::find();

        if let Some(user_id) = filters.user_id {
            query = query.filter(audit_logs::Column::UserId.eq(user_id));
        }
        if let Some(resource_type) = filters.resource_type {
            query = query.filter(audit_logs::Column::ResourceType.eq(resource_type));
        }
        if let Some(resource_id) = filters.resource_id {
            query = query.filter(audit_logs::Column::ResourceId.eq(resource_id));
        }
        if let Some(action) = filters.action {
            query = query.filter(audit_logs::Column::Action.eq(action));
        }
        if let Some(from) = filters.from {
            query = query.filter(audit_logs::Column::CreatedAt.gte(from));
        }
        if let Some(to) = filters.to {
            query = query.filter(audit_logs::Column::CreatedAt.lte(to));
        }
        if let Some(search) = filters.search.as_deref().filter(|text| !text.is_empty()) {
            let authors = Query::select()
                .column(UserColumn::Id)
                .from(users::Entity)
                .cond_where(sql_like::contains_ignore_case(UserColumn::Email, search))
                .to_owned();
            query = query.filter(
                Condition::any()
                    .add(sql_like::contains_ignore_case(
                        audit_logs::Column::Description,
                        search,
                    ))
                    .add(sql_like::contains_ignore_case(
                        audit_logs::Column::ResourceLabel,
                        search,
                    ))
                    .add(sql_like::contains_ignore_case(
                        audit_logs::Column::IpAddress,
                        search,
                    ))
                    .add(audit_logs::Column::UserId.in_subquery(authors)),
            );
        }

        // O `id` desempata: ações do mesmo instante repetiriam ou sumiriam na
        // virada da página.
        query = query
            .order_by_desc(audit_logs::Column::CreatedAt)
            .order_by_desc(audit_logs::Column::Id);

        let page = normalize_page(page);
        let limit = normalize_limit(limit);
        paginate(self.db, query, page, limit, |m| m).await
    }
}

fn extract_ip(headers: &HeaderMap) -> Option<String> {
    crate::shared::client_addr::client_ip(headers)
}

fn extract_user_agent(headers: &HeaderMap) -> Option<String> {
    headers
        .get(axum::http::header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && s.len() <= 512)
}

/// Usuário que passou pelo guarda, lido do cabeçalho interno.
///
/// # Errors
///
/// `401` sem o cabeçalho (rota fora do guarda) ou quando o usuário não existe
/// mais.
pub async fn authenticated_user(
    ctx: &loco_rs::app::AppContext,
    headers: &axum::http::HeaderMap,
) -> crate::shared::errors::AppResult<crate::models::users::Model> {
    use crate::shared::errors::AppError;

    let pid = headers
        .get(AUTHENTICATED_USER_HEADER)
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| AppError::unauthorized("Não autenticado"))?;
    crate::models::users::Model::find_by_pid(&ctx.db, pid)
        .await
        .map_err(|_| AppError::unauthorized("Usuário não encontrado"))
}

/// Usuário autenticado **e** administrador.
///
/// `forbidden` é a frase da recusa — ela diz o que a pessoa tentou fazer
/// ("Apenas administradores podem …").
///
/// # Errors
///
/// `401` sem sessão; `403` com `forbidden` quando o papel não é admin.
pub async fn require_admin(
    ctx: &loco_rs::app::AppContext,
    headers: &axum::http::HeaderMap,
    forbidden: &str,
) -> crate::shared::errors::AppResult<crate::models::users::Model> {
    use std::str::FromStr;

    use crate::{roles::Role, shared::errors::AppError};

    let user = authenticated_user(ctx, headers).await?;
    if !Role::from_str(&user.role)?.can_manage_users() {
        return Err(AppError::forbidden(forbidden));
    }
    Ok(user)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::{HeaderMap, HeaderValue};

    #[test]
    fn acoes_tem_rotulo_estavel() {
        assert_eq!(AuditAction::Create.as_str(), "create");
        assert_eq!(AuditAction::Update.as_str(), "update");
        assert_eq!(AuditAction::Delete.as_str(), "delete");
        assert_eq!(AuditAction::Login.as_str(), "login");
        assert_eq!(AuditAction::Logout.as_str(), "logout");
    }

    #[test]
    fn recursos_tem_rotulo_estavel() {
        assert_eq!(ResourceType::Device.as_str(), "device");
        assert_eq!(
            ResourceType::MaintenanceWindow.as_str(),
            "maintenance_window"
        );
        assert_eq!(ResourceType::McpToken.as_str(), "mcp_token");
        assert_eq!(ResourceType::McpTool.as_str(), "mcp_tool");
    }

    #[test]
    fn parse_de_acao_aceita_variacoes_de_caixa() {
        assert_eq!(
            "CREATE".parse::<AuditAction>().unwrap(),
            AuditAction::Create
        );
        assert_eq!("Login".parse::<AuditAction>().unwrap(), AuditAction::Login);
        assert!("foo".parse::<AuditAction>().is_err());
    }

    #[test]
    fn parse_de_recurso_aceita_snake_e_camel() {
        assert_eq!(
            "vpn_peer".parse::<ResourceType>().unwrap(),
            ResourceType::VpnPeer
        );
        assert_eq!(
            "vpnPeer".parse::<ResourceType>().unwrap(),
            ResourceType::VpnPeer
        );
        assert_eq!(
            "mcp_token".parse::<ResourceType>().unwrap(),
            ResourceType::McpToken
        );
        assert_eq!(
            "mcpToken".parse::<ResourceType>().unwrap(),
            ResourceType::McpToken
        );
        assert_eq!(
            "mcp_tool".parse::<ResourceType>().unwrap(),
            ResourceType::McpTool
        );
        assert_eq!(
            "mcpTool".parse::<ResourceType>().unwrap(),
            ResourceType::McpTool
        );
        assert!("foo".parse::<ResourceType>().is_err());
    }

    #[test]
    fn extrai_primeiro_ip_do_x_forwarded_for() {
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-forwarded-for",
            HeaderValue::from_static("203.0.113.1, 10.0.0.1"),
        );
        assert_eq!(extract_ip(&headers).as_deref(), Some("203.0.113.1"));
    }

    #[test]
    fn x_real_ip_funciona_quando_nao_ha_forwarded() {
        let mut headers = HeaderMap::new();
        headers.insert("x-real-ip", HeaderValue::from_static("198.51.100.2"));
        assert_eq!(extract_ip(&headers).as_deref(), Some("198.51.100.2"));
    }

    #[test]
    fn ip_muito_longo_e_descartado() {
        let mut headers = HeaderMap::new();
        let huge = "a".repeat(100);
        headers.insert("x-real-ip", HeaderValue::from_str(&huge).unwrap());
        assert!(extract_ip(&headers).is_none());
    }

    #[test]
    fn user_agent_e_limitado() {
        let mut headers = HeaderMap::new();
        headers.insert(
            axum::http::header::USER_AGENT,
            HeaderValue::from_static("Mozilla/5.0"),
        );
        assert_eq!(extract_user_agent(&headers).as_deref(), Some("Mozilla/5.0"));
    }
}
