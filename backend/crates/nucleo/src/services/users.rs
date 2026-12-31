//! Regras de usuários e autorização por perfil.
//!
//! O controller HTTP só traduz entrada e saída. Normalização, proteção do
//! último administrador e política de acesso ficam aqui para serem usadas por
//! qualquer interface futura sem duplicar regra de negócio.

use std::{collections::HashMap, str::FromStr};

use axum::http::Method;
use loco_rs::model::ModelError;
use sea_orm::{
    prelude::DateTimeWithTimeZone, ActiveModelTrait, ColumnTrait, ConnectionTrait,
    DatabaseConnection, EntityTrait, IntoActiveModel, ModelTrait, QueryFilter, QueryOrder,
    QuerySelect, Select, Set,
};
use validator::Validate;

use crate::{
    dtos::users::{CreateUserInput, UpdateUserInput},
    models::{
        _entities::{audit_logs, users},
        users::{self as user_model, RegisterParams},
    },
    services::{
        audit::AuditAction,
        auth::setup::map_model_error,
        shared::{
            errors::{AppError, AppResult},
            transaction::begin_write,
        },
    },
};

/// O papel do usuário é do núcleo (a área Rede também o consulta); o
/// caminho antigo continua valendo.
pub use netmonitor_core::roles::{AreaAccess, Role};

/// Rotas de plugin de dispositivo: `/api/plugins*`, `/api/plugin-runs*`,
/// `/api/plugin-approvals*`, `/api/plugin-auto-accept*` e as de plugin,
/// credencial e acesso dedicado (ADR 016) sob `/api/devices/{id}`.
fn is_plugin_path(path: &str) -> bool {
    path.starts_with("/api/plugin")
        || (path.starts_with("/api/devices/")
            && ["/plugins", "/credentials", "/access"]
                .iter()
                .any(|part| path.contains(part)))
}

/// Política única das rotas protegidas.
#[must_use]
pub fn request_is_allowed(role: Role, method: &Method, path: &str) -> bool {
    if path == "/api/users"
        || path.starts_with("/api/users/")
        || path == "/api/settings/clear-history"
        // Armazenamentos guardam credencial de nuvem e restauram a
        // configuração inteira: nem a leitura é de quem só opera.
        // Backup e restauração da configuração inteira e das cópias.
        || path == "/api/backup"
        || path.starts_with("/api/backup/")
        || path == "/api/storages"
        || path.starts_with("/api/storages/")
        // Conexões de banco levam a senha do banco do cliente.
        || path == "/api/databases"
        || path.starts_with("/api/databases/")
    {
        return role.can_manage_users();
    }

    // Push e o próprio menu (`/api/me`) são do usuário, não do sistema: todo
    // papel mexe neles.
    if path == "/api/push"
        || path.starts_with("/api/push/")
        || path == "/api/me"
        || path.starts_with("/api/me/")
    {
        return true;
    }

    // Servidor MCP (ADR 024): configurações globais são exclusivas do admin;
    // cada usuário autenticado pode listar/criar/revogar seus próprios tokens
    // dentro dos escopos permitidos pelo seu papel.
    if path == "/api/mcp/settings" {
        return role.can_manage_users();
    }
    if path == "/api/mcp" || path.starts_with("/api/mcp/") {
        return true;
    }

    // Tokens pessoais do registry (ADR 023): qualquer papel autenticado pode
    // gerenciar seus próprios tokens (escopo pull-only para Viewer).
    if path == "/api/registry/tokens" || path.starts_with("/api/registry/tokens/") {
        return true;
    }

    // Mudar a configuração, os provedores e os modelos da IA é do
    // administrador. Ler não: a aba IA (Núcleo) abre para todo papel e mostra
    // o Decisor, o benchmark e os catálogos de modelos — um `GET` barrado ali
    // viraria 403 na tela de quem só consulta.
    if path == "/api/ai/test-connection" {
        return role.can_manage_users();
    }
    if (path == "/api/ai/settings"
        || path == "/api/ai/decider"
        || path.starts_with("/api/ai/decider/")
        || path == "/api/ai/ollama"
        || path.starts_with("/api/ai/ollama/")
        || path == "/api/ai/opencode/models"
        || path == "/api/ai/openrouter/models"
        || path == "/api/ai/google/models")
        && !matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS)
    {
        return role.can_manage_users();
    }

    // Um agente tem o Docker de outro servidor nas mãos: cadastrar, emitir
    // código ou revogar é tão sensível quanto operar a Engine.
    if path == "/api/agents" || path.starts_with("/api/agents/") {
        return matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS)
            || role.can_manage_docker();
    }

    if is_plugin_path(path) {
        return matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS)
            || role.can_manage_plugins();
    }

    // Firewall multi-servidor (ADR 036): leitura é de todos os papéis;
    // simulação dry-run (`/plan`) é de operador ou admin; qualquer mutação
    // (regras, quick-block, alvos, rollback, supressões, feeds) é exclusiva
    // do administrador.
    if path == "/api/firewall" || path.starts_with("/api/firewall/") {
        if matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS) {
            return true;
        }
        if *method == Method::POST
            && path.starts_with("/api/firewall/targets/")
            && path.ends_with("/plan")
        {
            return role.can_write();
        }
        return role.can_manage_firewall();
    }

    // Deploy contínuo (ADR 021): ver é de quem tem a área; mudar, aprovar e
    // abrir o `.env` (senhas da aplicação) é do administrador dela.
    if path == "/api/deploys" || path.starts_with("/api/deploys/") {
        // `/env`: o conteúdo do `.env`; `/github`: lê o GitHub com a
        // credencial da central.
        if path.contains("/env") || path.contains("/github") || path.contains("/build-secrets") {
            return role.can_manage_docker();
        }
        return matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS)
            || role.can_manage_docker();
    }

    if path == "/api/docker" || path.starts_with("/api/docker/") {
        // `/export`: o conteúdo de um volume; `/files`: o compose e o `.env`
        // de uma migração entre servidores (ADR 026), senhas incluídas.
        if path.ends_with("/export")
            || (path.starts_with("/api/docker/transfers/") && path.ends_with("/files"))
        {
            return role.can_manage_docker();
        }
        return matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS)
            || role.can_manage_docker();
    }

    // A configuração de um dispositivo VPN leva a chave privada, entregue uma
    // vez só: quem apenas consulta não pode lê-la nem gastá-la.
    if path.starts_with("/api/vpn/peers/")
        && (path.ends_with("/config") || path.ends_with("/qrcode"))
    {
        return role.can_write();
    }

    matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS) || role.can_write()
}

pub struct UserService<'a> {
    db: &'a DatabaseConnection,
}

impl<'a> UserService<'a> {
    #[must_use]
    pub fn new(db: &'a DatabaseConnection) -> Self {
        Self { db }
    }

    pub async fn list(&self) -> AppResult<Vec<users::Model>> {
        Ok(users::Entity::find()
            .order_by_asc(users::Column::Name)
            .all(self.db)
            .await?)
    }

    /// O último login de cada usuário, pela trilha de auditoria (que tem prazo
    /// de retenção: quem não entra há mais tempo fica sem data).
    pub async fn last_logins(&self) -> AppResult<HashMap<i64, DateTimeWithTimeZone>> {
        let rows: Vec<(Option<i64>, DateTimeWithTimeZone)> = audit_logs::Entity::find()
            .select_only()
            .column(audit_logs::Column::UserId)
            .column_as(audit_logs::Column::CreatedAt.max(), "last_login_at")
            .filter(audit_logs::Column::Action.eq(AuditAction::Login.as_str()))
            .filter(audit_logs::Column::UserId.is_not_null())
            .group_by(audit_logs::Column::UserId)
            .into_tuple()
            .all(self.db)
            .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(user_id, at)| Some((user_id?, at)))
            .collect())
    }

    pub async fn find(&self, id: i64) -> AppResult<users::Model> {
        users::Entity::find_by_id(id)
            .one(self.db)
            .await?
            .ok_or_else(|| AppError::not_found("Usuário não encontrado."))
    }

    pub async fn create(&self, input: &CreateUserInput) -> AppResult<users::Model> {
        input.validate()?;
        let role = Role::from_str(input.role.trim())?;
        let area_roles = AreaAccess::parse_area_roles(&input.area_roles)?;
        let register = RegisterParams {
            name: input.name.clone(),
            email: input.email.clone(),
            password: input.password.clone(),
        };
        register.validate()?;

        let password_hash = user_model::hash_password_off_runtime(register.password.clone())
            .await
            .map_err(map_model_error)?;

        let txn = begin_write(self.db).await?;
        let user = user_model::Model::insert_new(
            &txn,
            user_model::NewUser {
                name: &register.name,
                email: &register.email,
                password_hash,
                role: role.as_str(),
                active: input.active.unwrap_or(true),
                area_roles: Some(AreaAccess::to_json(&area_roles)),
                email_verified: true,
            },
        )
        .await
        .map_err(map_model_error)?;

        txn.commit().await?;
        Ok(user)
    }

    pub async fn update(
        &self,
        actor_pid: &str,
        id: i64,
        input: &UpdateUserInput,
    ) -> AppResult<users::Model> {
        input.validate()?;
        let role = Role::from_str(input.role.trim())?;
        let area_roles = AreaAccess::parse_area_roles(&input.area_roles)?;
        let active = input.active;
        let email = input.email.trim().to_lowercase();

        let new_password_hash = if let Some(password) = input
            .password
            .as_deref()
            .filter(|password| !password.trim().is_empty())
        {
            user_model::validate_password(password).map_err(validation_error_for_password)?;
            let hashed = user_model::hash_password_off_runtime(password.to_owned())
                .await
                .map_err(map_model_error)?;
            Some(hashed)
        } else {
            None
        };

        let txn = begin_write(self.db).await?;
        let current = users::Entity::find_by_id(id)
            .one(&txn)
            .await?
            .ok_or_else(|| AppError::not_found("Usuário não encontrado."))?;

        if current.pid.to_string() == actor_pid && (role.as_str() != current.role || !active) {
            return Err(AppError::conflict(
                "Você não pode alterar seu próprio perfil nem desativar sua conta.",
            ));
        }

        Self::ensure_active_admin_survives(&txn, &current, role, active).await?;

        let duplicate = users::Entity::find()
            .filter(users::Column::Email.eq(&email))
            .filter(users::Column::Id.ne(id))
            .one(&txn)
            .await?;
        if duplicate.is_some() {
            return Err(AppError::conflict("Já existe um usuário com este e-mail."));
        }

        let mut model = current.into_active_model();
        model.name = Set(input.name.trim().to_string());
        model.email = Set(email);
        model.role = Set(role.as_str().to_string());
        model.area_roles = Set(Some(AreaAccess::to_json(&area_roles)));
        model.active = Set(active);

        if let Some(hashed) = new_password_hash {
            model.password = Set(hashed);
        }

        let updated = model
            .update(&txn)
            .await
            .map_err(|error| map_model_error(ModelError::DbErr(error)))?;

        txn.commit().await?;
        Ok(updated)
    }

    pub async fn delete(&self, actor_pid: &str, id: i64) -> AppResult<()> {
        let txn = begin_write(self.db).await?;
        let current = users::Entity::find_by_id(id)
            .one(&txn)
            .await?
            .ok_or_else(|| AppError::not_found("Usuário não encontrado."))?;
        if current.pid.to_string() == actor_pid {
            return Err(AppError::conflict(
                "Você não pode excluir sua própria conta.",
            ));
        }
        Self::ensure_active_admin_survives(&txn, &current, Role::Viewer, false).await?;
        current.delete(&txn).await?;
        txn.commit().await?;
        Ok(())
    }

    async fn ensure_active_admin_survives<C: ConnectionTrait>(
        db: &C,
        current: &users::Model,
        next_role: Role,
        next_active: bool,
    ) -> AppResult<()> {
        let removes_active_admin = current.active
            && current.role == Role::ADMIN
            && (!next_active || next_role != Role::Admin);
        if !removes_active_admin {
            return Ok(());
        }

        if active_admins_locked().all(db).await?.len() <= 1 {
            return Err(AppError::conflict(
                "Mantenha ao menos um administrador ativo no sistema.",
            ));
        }
        Ok(())
    }
}

/// Os administradores ativos, com as linhas travadas até o fim da transação: no
/// PostgreSQL, dois administradores que se rebaixassem ao mesmo tempo veriam,
/// cada um, dois ativos — e o sistema ficaria sem nenhum. O segundo agora
/// espera o primeiro e conta de novo. O SQLite ignora a trava: ali o
/// `begin_write` já põe os escritores em fila.
fn active_admins_locked() -> Select<users::Entity> {
    users::Entity::find()
        .filter(users::Column::Role.eq(Role::ADMIN))
        .filter(users::Column::Active.eq(true))
        .order_by_asc(users::Column::Id)
        .lock_exclusive()
}

fn validation_error_for_password(error: validator::ValidationError) -> AppError {
    let mut errors = validator::ValidationErrors::new();
    errors.add("password", error);
    errors.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn perfis_possuem_capacidades_minimas() {
        assert!(Role::Admin.can_manage_users());
        assert!(Role::Admin.can_write());
        assert!(Role::Operator.can_write());
        assert!(!Role::Operator.can_manage_users());
        assert!(!Role::Viewer.can_write());
    }

    #[test]
    fn plugin_de_dispositivo_so_e_operado_por_admin() {
        for path in [
            "/api/plugins",
            "/api/plugins/3/test",
            "/api/plugin-runs/9/cancel",
            "/api/plugin-approvals/9:1",
            "/api/devices/4/plugins/2/actions/detect",
            "/api/devices/4/credentials",
            "/api/devices/4/access/dedicated",
            "/api/devices/4/access/dedicated/rotate",
        ] {
            assert!(
                request_is_allowed(Role::Admin, &Method::POST, path),
                "{path}"
            );
            assert!(
                !request_is_allowed(Role::Operator, &Method::POST, path),
                "{path}"
            );
            assert!(
                request_is_allowed(Role::Viewer, &Method::GET, path),
                "{path}"
            );
        }
        // O resto de `/devices` continua liberado ao operador.
        assert!(request_is_allowed(
            Role::Operator,
            &Method::POST,
            "/api/devices/4/snmp/scan"
        ));
    }

    #[test]
    fn backup_e_destinos_sao_so_do_administrador_inclusive_a_leitura() {
        for (method, path) in [
            (Method::GET, "/api/storages"),
            (Method::GET, "/api/storages/3/download"),
            (Method::GET, "/api/storages/3/browse"),
            (Method::GET, "/api/backup/export"),
            (Method::POST, "/api/backup/system/run"),
            (Method::GET, "/api/databases"),
            (Method::POST, "/api/databases/backups/9/restore"),
        ] {
            assert!(request_is_allowed(Role::Admin, &method, path), "{path}");
            assert!(!request_is_allowed(Role::Operator, &method, path), "{path}");
            assert!(!request_is_allowed(Role::Viewer, &method, path), "{path}");
        }
    }

    #[test]
    fn politica_bloqueia_escrita_do_visualizador_e_usuarios_do_operador() {
        assert!(request_is_allowed(
            Role::Viewer,
            &Method::GET,
            "/api/devices"
        ));
        assert!(!request_is_allowed(
            Role::Viewer,
            &Method::POST,
            "/api/devices"
        ));
        assert!(!request_is_allowed(
            Role::Operator,
            &Method::GET,
            "/api/users"
        ));
        assert!(request_is_allowed(
            Role::Admin,
            &Method::DELETE,
            "/api/users/2"
        ));
    }

    #[test]
    fn chave_do_dispositivo_vpn_nao_e_leitura() {
        for path in ["/api/vpn/peers/3/config", "/api/vpn/peers/3/qrcode"] {
            assert!(!request_is_allowed(Role::Viewer, &Method::GET, path));
            assert!(request_is_allowed(Role::Operator, &Method::GET, path));
        }
        assert!(request_is_allowed(
            Role::Viewer,
            &Method::GET,
            "/api/vpn/peers"
        ));
    }

    #[test]
    fn contagem_de_administradores_trava_as_linhas_no_postgres() {
        use sea_orm::{DatabaseBackend, QueryTrait};
        let sql = |backend| active_admins_locked().build(backend).to_string();
        assert!(sql(DatabaseBackend::Postgres).ends_with("FOR UPDATE"));
        assert!(!sql(DatabaseBackend::Sqlite).contains("FOR UPDATE"));
    }

    #[test]
    fn mcp_settings_so_admin_e_tokens_para_todos_os_papeis() {
        assert!(request_is_allowed(
            Role::Admin,
            &Method::PUT,
            "/api/mcp/settings"
        ));
        assert!(!request_is_allowed(
            Role::Operator,
            &Method::PUT,
            "/api/mcp/settings"
        ));
        assert!(!request_is_allowed(
            Role::Viewer,
            &Method::PUT,
            "/api/mcp/settings"
        ));
        for role in [Role::Admin, Role::Operator, Role::Viewer] {
            assert!(request_is_allowed(role, &Method::GET, "/api/mcp/overview"));
            assert!(request_is_allowed(role, &Method::POST, "/api/mcp/tokens"));
            assert!(request_is_allowed(
                role,
                &Method::DELETE,
                "/api/mcp/tokens/1"
            ));
        }
    }

    #[test]
    fn ai_config_e_provedores_so_admin_e_registry_tokens_para_todos() {
        for (method, path) in [
            (Method::PUT, "/api/ai/settings"),
            (Method::PUT, "/api/ai/decider"),
            (Method::POST, "/api/ai/decider/pull"),
            (Method::POST, "/api/ai/decider/models"),
            (Method::POST, "/api/ai/test-connection"),
            (Method::POST, "/api/ai/google/models"),
            (Method::POST, "/api/ai/ollama/pull"),
            (Method::DELETE, "/api/ai/ollama/models"),
        ] {
            assert!(request_is_allowed(Role::Admin, &method, path), "{path}");
            assert!(!request_is_allowed(Role::Operator, &method, path), "{path}");
            assert!(!request_is_allowed(Role::Viewer, &method, path), "{path}");
        }
        // A aba IA abre para todo papel: a leitura não pode virar 403.
        for path in [
            "/api/ai/settings",
            "/api/ai/decider",
            "/api/ai/decider/providers",
            "/api/ai/decider/benchmark",
            "/api/ai/ollama/models",
            "/api/ai/opencode/models",
            "/api/ai/openrouter/models",
            "/api/ai/google/models",
        ] {
            for role in [Role::Admin, Role::Operator, Role::Viewer] {
                assert!(request_is_allowed(role, &Method::GET, path), "{path}");
            }
        }
        for role in [Role::Admin, Role::Operator, Role::Viewer] {
            assert!(request_is_allowed(
                role,
                &Method::POST,
                "/api/registry/tokens"
            ));
            assert!(request_is_allowed(
                role,
                &Method::DELETE,
                "/api/registry/tokens/42"
            ));
        }
    }

    #[test]
    fn firewall_mutacoes_sao_so_admin_e_plan_libera_operador() {
        for role in [Role::Admin, Role::Operator, Role::Viewer] {
            assert!(request_is_allowed(
                role,
                &Method::GET,
                "/api/firewall/targets"
            ));
            assert!(request_is_allowed(
                role,
                &Method::GET,
                "/api/firewall/targets/1/state"
            ));
        }
        assert!(request_is_allowed(
            Role::Admin,
            &Method::POST,
            "/api/firewall/targets/1/plan"
        ));
        assert!(request_is_allowed(
            Role::Operator,
            &Method::POST,
            "/api/firewall/targets/1/plan"
        ));
        assert!(!request_is_allowed(
            Role::Viewer,
            &Method::POST,
            "/api/firewall/targets/1/plan"
        ));
        for (method, path) in [
            (Method::POST, "/api/firewall/targets"),
            (Method::PUT, "/api/firewall/targets/1"),
            (Method::DELETE, "/api/firewall/targets/1"),
            (Method::POST, "/api/firewall/targets/1/apply"),
            (Method::POST, "/api/firewall/targets/1/confirm"),
            (Method::POST, "/api/firewall/targets/1/quick-block"),
            (Method::DELETE, "/api/firewall/targets/1/quick-block/9"),
            (Method::POST, "/api/firewall/suppressions"),
            (Method::PUT, "/api/firewall/reputation/feeds/1"),
        ] {
            assert!(request_is_allowed(Role::Admin, &method, path), "{path}");
            assert!(!request_is_allowed(Role::Operator, &method, path), "{path}");
            assert!(!request_is_allowed(Role::Viewer, &method, path), "{path}");
        }
    }
}
