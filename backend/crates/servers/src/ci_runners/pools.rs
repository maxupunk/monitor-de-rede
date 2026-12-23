//! Os pools de runners: validação, cadastro e a hidratação da tela.
//!
//! O controller só grava a **intenção** por aqui (`desired_runners`,
//! `enabled`, `stop_requested`, `status = removing`); quem sobe, para e
//! remove runner é o supervisor ([`super::supervisor`]).

use std::collections::{HashMap, HashSet};

use loco_rs::app::AppContext;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, EntityTrait, PaginatorTrait, QueryFilter,
    QueryOrder, QuerySelect, Set, TransactionSession, TransactionTrait,
};

use agent_protocol::docker::ci_runners::{
    default_runner_image, RunnerLimits, MAX_RUNNERS_PER_HOST,
};
use netmonitor_core::{
    agents::{hub::AgentHub, identity},
    models::{ci_runner_pools, ci_runners, deploy_github_connections, probes},
    shared::{
        errors::{AppError, AppResult},
        pagination::{normalize_limit, normalize_page},
        transaction::begin_write,
    },
};

use super::{github, hosts, readiness, store, PoolStatus, RunnerStatus, SCOPE_REPOSITORY};
use crate::{
    deploys::{access, connections, github::split_repository},
    dtos::ci_runners::{RunnerPoolInput, RunnerPoolPatch},
    views::ci_runners::{
        PoolAgent, RunnerCheckStatus, RunnerPoolView, RunnerReadinessView, RunnerView,
    },
};

/// Rótulos que todo runner do NetMonitor tem; a tela não os edita.
pub const BASE_LABELS: [&str; 2] = ["self-hosted", "netmonitor"];
/// Teto de rótulos extras por pool.
pub const MAX_LABELS: usize = 10;
const MAX_NAME: usize = 80;
const MAX_LABEL: usize = 50;

// ── Validação (pura) ─────────────────────────────────────────────────────

/// O nome do pool, aparado.
///
/// # Errors
///
/// `Validation`.
pub fn validate_name(name: &str) -> AppResult<String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > MAX_NAME || name.chars().any(char::is_control) {
        return Err(AppError::validation(
            "Nome do pool inválido: de 1 a 80 caracteres",
        ));
    }
    Ok(name.to_string())
}

fn valid_label(label: &str) -> bool {
    (1..=MAX_LABEL).contains(&label.len())
        && label
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// Os rótulos extras: aparados, sem os de base, sem repetição (o GitHub não
/// diferencia maiúsculas), até [`MAX_LABELS`].
///
/// # Errors
///
/// `Validation` com o primeiro rótulo inválido ou repetido.
pub fn validate_labels(labels: &[String]) -> AppResult<Vec<String>> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for raw in labels {
        let label = raw.trim();
        if BASE_LABELS
            .iter()
            .any(|base| base.eq_ignore_ascii_case(label))
        {
            continue;
        }
        if !valid_label(label) {
            return Err(AppError::validation(format!(
                "Rótulo inválido: '{label}' (até 50 de letras, números, '.', '_' e '-')"
            )));
        }
        if !seen.insert(label.to_ascii_lowercase()) {
            return Err(AppError::validation(format!("Rótulo repetido: '{label}'")));
        }
        out.push(label.to_string());
    }
    if out.len() > MAX_LABELS {
        return Err(AppError::validation(format!(
            "No máximo {MAX_LABELS} rótulos por pool"
        )));
    }
    Ok(out)
}

/// # Errors
///
/// `Validation` fora de `0..=32` (teto absoluto por servidor).
pub fn validate_desired(desired: i32) -> AppResult<i32> {
    let cap = i32::try_from(MAX_RUNNERS_PER_HOST).unwrap_or(32);
    if (0..=cap).contains(&desired) {
        Ok(desired)
    } else {
        Err(AppError::validation(format!(
            "Quantidade de runners inválida: de 0 a {cap}"
        )))
    }
}

/// O teto de CPU e memória pedido.
///
/// # Errors
///
/// `Validation` com CPU ou memória inválidas.
pub fn validate_limits(cpus: Option<f64>, memory: Option<&str>) -> AppResult<RunnerLimits> {
    let limits = RunnerLimits {
        cpus,
        memory: memory
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_ascii_lowercase),
    };
    limits.validate()?;
    Ok(limits)
}

/// O repositório `dono/repo`, aparado.
///
/// # Errors
///
/// `Validation`.
pub fn validate_repository(repository: Option<&str>) -> AppResult<String> {
    let repository = repository
        .map(|value| value.trim().trim_end_matches(".git"))
        .unwrap_or_default();
    if repository.len() > 140 || split_repository(repository).is_none() {
        return Err(AppError::validation("Repositório inválido: use dono/repo"));
    }
    Ok(repository.to_string())
}

/// Um pool novo já validado (sem falar com o GitHub nem com o agente).
#[derive(Debug, Clone, PartialEq)]
pub struct Draft {
    pub name: String,
    pub agent_id: i64,
    pub connection_id: i64,
    pub repository: String,
    pub labels: Vec<String>,
    pub desired_runners: i32,
    pub limits: RunnerLimits,
    pub tool_cache: bool,
}

impl Draft {
    /// # Errors
    ///
    /// `Validation` com o primeiro campo inválido.
    pub fn validate(input: &RunnerPoolInput) -> AppResult<Self> {
        if input.scope != SCOPE_REPOSITORY {
            return Err(AppError::validation(
                "Por enquanto só runners de repositório",
            ));
        }
        Ok(Self {
            name: validate_name(&input.name)?,
            agent_id: input.agent_id,
            connection_id: input.connection_id,
            repository: validate_repository(input.repository.as_deref())?,
            labels: validate_labels(&input.labels)?,
            desired_runners: validate_desired(input.desired_runners)?,
            limits: validate_limits(input.cpus, input.memory.as_deref())?,
            tool_cache: input.tool_cache,
        })
    }
}

/// O termo de repositório público aceito, gravado no pool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicAck {
    pub by: String,
    pub at: chrono::DateTime<chrono::Utc>,
}

// ── Leitura dos campos gravados ─────────────────────────────────────────

/// Os rótulos extras gravados (array JSON).
#[must_use]
pub fn stored_labels(pool: &ci_runner_pools::Model) -> Vec<String> {
    serde_json::from_str(&pool.labels).unwrap_or_default()
}

/// `self-hosted`, `netmonitor` e os do pool, nessa ordem — o que vai ao
/// GitHub na configuração JIT e ao `runs-on`.
#[must_use]
pub fn full_labels(extra: &[String]) -> Vec<String> {
    BASE_LABELS
        .iter()
        .map(ToString::to_string)
        .chain(extra.iter().cloned())
        .collect()
}

/// Converte o texto gravado de vCPUs em `f64`.
#[must_use]
pub(crate) fn parse_cpus(raw: Option<&str>) -> Option<f64> {
    raw.and_then(|value| value.parse().ok())
}

/// A CPU gravada (texto, para não depender de ponto flutuante no banco).
#[must_use]
pub fn stored_cpus(pool: &ci_runner_pools::Model) -> Option<f64> {
    parse_cpus(pool.cpus.as_deref())
}

/// O teto gravado no pool, pronto para o `RunnerStartRequest`.
#[must_use]
pub fn stored_limits(pool: &ci_runner_pools::Model) -> RunnerLimits {
    RunnerLimits {
        cpus: stored_cpus(pool),
        memory: pool.memory.clone(),
    }
}

pub(crate) fn cpus_text(cpus: Option<f64>) -> Option<String> {
    cpus.map(|value| value.to_string())
}

fn labels_json(labels: &[String]) -> AppResult<String> {
    serde_json::to_string(labels)
        .map_err(|error| AppError::Internal(anyhow::anyhow!("rótulos do pool: {error}")))
}

// ── Banco ────────────────────────────────────────────────────────────────

/// # Errors
///
/// `404` quando não existe.
pub async fn find<C: ConnectionTrait>(db: &C, id: i64) -> AppResult<ci_runner_pools::Model> {
    ci_runner_pools::Entity::find_by_id(id)
        .one(db)
        .await?
        .ok_or_else(|| AppError::not_found("Pool de runners não encontrado"))
}

/// Como [`find`], travando a linha até o fim da transação: a remoção pedida só
/// existe na coluna de estado, e uma edição simultânea a apagaria.
async fn lock<C: ConnectionTrait>(db: &C, id: i64) -> AppResult<ci_runner_pools::Model> {
    ci_runner_pools::Entity::find_by_id(id)
        .lock_exclusive()
        .one(db)
        .await?
        .ok_or_else(|| AppError::not_found("Pool de runners não encontrado"))
}

async fn ensure_unique_name<C: ConnectionTrait>(
    db: &C,
    name: &str,
    except: Option<i64>,
) -> AppResult<()> {
    let mut query = ci_runner_pools::Entity::find().filter(ci_runner_pools::Column::Name.eq(name));
    if let Some(id) = except {
        query = query.filter(ci_runner_pools::Column::Id.ne(id));
    }
    if query.count(db).await? > 0 {
        return Err(AppError::conflict(format!(
            "Já existe um pool de runners chamado '{name}'"
        )));
    }
    Ok(())
}

/// O agente do pool: precisa existir, ser agente e não estar revogado.
///
/// # Errors
///
/// `404`.
pub async fn find_agent<C: ConnectionTrait>(db: &C, id: i64) -> AppResult<probes::Model> {
    identity::list(db)
        .await?
        .into_iter()
        .find(|probe| probe.id == id && probe.status != probes::STATUS_REVOKED)
        .ok_or_else(|| AppError::not_found("Servidor (agente) não encontrado"))
}

/// Grava o pool conferido.
///
/// # Errors
///
/// `409` com nome repetido; banco.
pub async fn create<C: ConnectionTrait + TransactionTrait>(
    db: &C,
    draft: &Draft,
    public_repository: bool,
    ack: Option<&PublicAck>,
    author: Option<&str>,
) -> AppResult<ci_runner_pools::Model> {
    let txn = begin_write(db).await?;
    ensure_unique_name(&txn, &draft.name, None).await?;
    let host = hosts::find(&txn, draft.agent_id).await?;
    hosts::check_pool(&host, draft.desired_runners, &draft.limits)?;
    let row = ci_runner_pools::ActiveModel {
        name: Set(draft.name.clone()),
        probe_id: Set(draft.agent_id),
        github_connection_id: Set(draft.connection_id),
        scope: Set(SCOPE_REPOSITORY.to_string()),
        repository: Set(Some(draft.repository.clone())),
        organization: Set(None),
        runner_group_id: Set(None),
        labels: Set(labels_json(&draft.labels)?),
        desired_runners: Set(draft.desired_runners),
        image: Set(default_runner_image()),
        cpus: Set(cpus_text(draft.limits.cpus)),
        memory: Set(draft.limits.memory.clone()),
        tool_cache: Set(draft.tool_cache),
        public_repository: Set(public_repository),
        public_ack_by: Set(ack.map(|ack| ack.by.clone())),
        public_ack_at: Set(ack.map(|ack| ack.at.into())),
        enabled: Set(true),
        status: Set(PoolStatus::Starting.as_str().to_string()),
        last_error: Set(None),
        failures: Set(0),
        backoff_until: Set(None),
        created_by: Set(author.map(ToString::to_string)),
        ..Default::default()
    }
    .insert(&txn)
    .await?;
    txn.commit().await?;
    Ok(row)
}

/// Limpa estado de erro/backoff de um pool para disparar nova tentativa imediata.
pub fn reset_recovery_fields(active: &mut ci_runner_pools::ActiveModel) {
    active.status = Set(PoolStatus::Starting.as_str().to_string());
    active.failures = Set(0);
    active.backoff_until = Set(None);
    active.last_error = Set(None);
}

/// Zera contenção de erro e backoff de todos os pools ativos de um servidor
/// (por exemplo quando o operador aumenta os limites do servidor ou quando o
/// agente reconecta após atualização), publicando cada alteração via SSE.
///
/// # Errors
///
/// Banco.
pub async fn recover_pools_for_probe(
    ctx: &loco_rs::app::AppContext,
    probe_id: i64,
) -> AppResult<usize> {
    let candidates = ci_runner_pools::Entity::find()
        .filter(ci_runner_pools::Column::ProbeId.eq(probe_id))
        .filter(ci_runner_pools::Column::Enabled.eq(true))
        .all(&ctx.db)
        .await?;
    let mut recovered_ids = Vec::new();
    for pool in candidates {
        if pool.status == PoolStatus::Removing.as_str() {
            continue;
        }
        let needs_recovery = pool.status == PoolStatus::Error.as_str()
            || pool.failures > 0
            || pool.backoff_until.is_some();
        if !needs_recovery {
            continue;
        }
        let mut recovered = false;
        store::modify_pool(ctx, pool.id, |current, active| {
            recovered = current.enabled;
            if recovered {
                reset_recovery_fields(active);
            }
            recovered
        })
        .await?;
        if recovered {
            recovered_ids.push(pool.id);
        }
    }
    for pool_id in &recovered_ids {
        super::events::publish_pool(ctx, *pool_id).await;
    }
    Ok(recovered_ids.len())
}

/// Aplica a edição. Pausar põe o pool em `disabled`; retomar ou ajustar
/// capacidade/limites/rótulos limpa erro e backoff para tentar na hora.
///
/// # Errors
///
/// `404`; `409` com nome repetido ou pool sendo removido; `Validation`.
pub async fn update<C: ConnectionTrait + TransactionTrait>(
    db: &C,
    id: i64,
    patch: &RunnerPoolPatch,
) -> AppResult<ci_runner_pools::Model> {
    let txn = begin_write(db).await?;
    let row = lock(&txn, id).await?;
    if row.status == PoolStatus::Removing.as_str() {
        return Err(AppError::conflict("O pool está sendo removido"));
    }
    let mut active: ci_runner_pools::ActiveModel = row.clone().into();
    if let Some(name) = patch.name.as_deref() {
        let name = validate_name(name)?;
        ensure_unique_name(&txn, &name, Some(id)).await?;
        active.name = Set(name);
    }
    if let Some(labels) = patch.labels.as_deref() {
        active.labels = Set(labels_json(&validate_labels(labels)?)?);
    }
    let mut next_desired = row.desired_runners;
    if let Some(desired) = patch.desired_runners {
        next_desired = validate_desired(desired)?;
        active.desired_runners = Set(next_desired);
    }
    let mut next_limits = stored_limits(&row);
    if patch.cpus.is_some() || patch.memory.is_some() {
        let cpus = patch.cpus.or(next_limits.cpus);
        let memory = patch.memory.as_deref().or(row.memory.as_deref());
        next_limits = validate_limits(cpus, memory)?;
        active.cpus = Set(cpus_text(next_limits.cpus));
        active.memory = Set(next_limits.memory.clone());
    }
    if patch.desired_runners.is_some() || patch.cpus.is_some() || patch.memory.is_some() {
        let host = hosts::find(&txn, row.probe_id).await?;
        hosts::check_pool(&host, next_desired, &next_limits)?;
    }
    let mut next_enabled = row.enabled;
    let config_adjusted = patch.desired_runners.is_some()
        || patch.cpus.is_some()
        || patch.memory.is_some()
        || patch.labels.is_some();
    let mut recovery_reset = false;
    if let Some(enabled) = patch.enabled {
        next_enabled = enabled;
        let retrying = enabled
            && (row.status == PoolStatus::Error.as_str()
                || row.failures > 0
                || row.backoff_until.is_some()
                || row.last_error.is_some());
        if enabled != row.enabled || retrying {
            active.enabled = Set(enabled);
            if enabled {
                reset_recovery_fields(&mut active);
                recovery_reset = true;
            } else {
                active.status = Set(PoolStatus::Disabled.as_str().to_string());
                active.backoff_until = Set(None);
            }
        }
    }
    if next_enabled
        && config_adjusted
        && !recovery_reset
        && (row.status == PoolStatus::Error.as_str()
            || row.failures > 0
            || row.backoff_until.is_some())
    {
        reset_recovery_fields(&mut active);
    }
    let row = active.update(&txn).await?;
    txn.commit().await?;
    Ok(row)
}

/// Marca o pool para remoção: o supervisor para os runners, tira-os do
/// GitHub e apaga o pool.
///
/// # Errors
///
/// `404`; banco.
pub async fn request_removal<C: ConnectionTrait + TransactionTrait>(
    db: &C,
    id: i64,
) -> AppResult<ci_runner_pools::Model> {
    let txn = begin_write(db).await?;
    let row = lock(&txn, id).await?;
    let row = if row.status == PoolStatus::Removing.as_str() {
        row
    } else {
        let mut active: ci_runner_pools::ActiveModel = row.into();
        active.status = Set(PoolStatus::Removing.as_str().to_string());
        active.update(&txn).await?
    };
    txn.commit().await?;
    Ok(row)
}

/// Pede a parada de um runner vivo do pool.
///
/// # Errors
///
/// `404` quando o runner não é do pool; `409` quando já terminou.
pub async fn request_stop<C: ConnectionTrait + TransactionTrait>(
    db: &C,
    pool_id: i64,
    runner_id: i64,
) -> AppResult<ci_runners::Model> {
    let txn = begin_write(db).await?;
    let runner = ci_runners::Entity::find_by_id(runner_id)
        .filter(ci_runners::Column::PoolId.eq(pool_id))
        .lock_exclusive()
        .one(&txn)
        .await?
        .ok_or_else(|| AppError::not_found("Runner não encontrado neste pool"))?;
    if !RunnerStatus::parse(&runner.status).is_ok_and(RunnerStatus::is_live) {
        return Err(AppError::conflict("Este runner já terminou"));
    }
    let runner = if runner.stop_requested {
        runner
    } else {
        let mut active: ci_runners::ActiveModel = runner.into();
        active.stop_requested = Set(true);
        active.update(&txn).await?
    };
    txn.commit().await?;
    Ok(runner)
}

/// Os runners de um pool, do mais novo ao mais antigo (página a partir de 1).
///
/// # Errors
///
/// `404`; banco.
pub async fn history<C: ConnectionTrait>(
    db: &C,
    pool_id: i64,
    page: Option<u64>,
    per_page: Option<u64>,
) -> AppResult<(Vec<RunnerView>, u64)> {
    find(db, pool_id).await?;
    let paginator = ci_runners::Entity::find()
        .filter(ci_runners::Column::PoolId.eq(pool_id))
        .order_by_desc(ci_runners::Column::Id)
        .paginate(db, normalize_limit(per_page));
    let total = paginator.num_items().await?;
    let rows = paginator.fetch_page(normalize_page(page) - 1).await?;
    Ok((rows.iter().map(RunnerView::from).collect(), total))
}

// ── Hidratação ───────────────────────────────────────────────────────────

// ── Criação conferida e política de fork ────────────────────────────────────

async fn runners_connection<C: ConnectionTrait>(
    db: &C,
    connection_id: i64,
) -> AppResult<deploy_github_connections::Model> {
    let connection = connections::find(db, connection_id).await?;
    if !connection.can_manage_runners {
        return Err(AppError::validation(format!(
            "O GitHub App de {} não tem a permissão Administration: marque Read & write nas \
             permissões do app, aceite na instalação e clique em conferir",
            connection.account_login
        )));
    }
    Ok(connection)
}

/// Recusa a criação que a conferência não liberou.
///
/// # Errors
///
/// `Validation` sem o termo em repositório público ou com a primeira
/// conferência em erro.
pub fn refuse_unless_ready(report: &RunnerReadinessView, acknowledged: bool) -> AppResult<()> {
    if report.repository_public && !acknowledged {
        return Err(AppError::validation(
            "Repositório público: aceite o termo de que os workflows dele vão rodar neste \
             servidor",
        ));
    }
    if let Some(item) = report
        .checks
        .iter()
        .find(|item| item.status == RunnerCheckStatus::Error)
    {
        return Err(AppError::validation(format!(
            "{}: {}",
            item.title, item.detail
        )));
    }
    if !report.can_create {
        return Err(AppError::validation(
            "A conferência do pool não terminou: confira de novo",
        ));
    }
    Ok(())
}

/// Cria o pool depois de repetir a conferência da tela (agente, GitHub,
/// repositório público). O termo aceito fica gravado com quem aceitou.
///
/// # Errors
///
/// `Validation` (campo, permissão do app, conferência, termo); `404` da
/// conexão ou do agente; `409` com nome repetido.
pub async fn create_checked(
    ctx: &AppContext,
    input: &RunnerPoolInput,
    author: &str,
) -> AppResult<ci_runner_pools::Model> {
    let draft = Draft::validate(input)?;
    runners_connection(&ctx.db, draft.connection_id).await?;
    find_agent(&ctx.db, draft.agent_id).await?;
    let report = readiness::evaluate(ctx, &draft, input.acknowledge_public).await;
    refuse_unless_ready(&report, input.acknowledge_public)?;
    let ack = report.repository_public.then(|| PublicAck {
        by: author.to_string(),
        at: chrono::Utc::now(),
    });
    create(
        &ctx.db,
        &draft,
        report.repository_public,
        ack.as_ref(),
        Some(author),
    )
    .await
}

/// Passa o repositório a exigir aprovação de todo PR de fork (o botão da
/// conferência).
///
/// # Errors
///
/// `Validation` (repositório, permissão do app); `404`; GitHub.
pub async fn require_fork_approval<C: ConnectionTrait>(
    db: &C,
    connection_id: i64,
    repository: &str,
) -> AppResult<String> {
    let repository = validate_repository(Some(repository))?;
    let connection = runners_connection(db, connection_id).await?;
    let client = access::runners_client(&connection, &repository).await?;
    github::require_fork_approval(&client, &repository).await?;
    Ok(repository)
}

pub(crate) async fn agents(ctx: &AppContext) -> AppResult<HashMap<i64, PoolAgent>> {
    let hub = AgentHub::from_context(ctx).ok();
    Ok(identity::list(&ctx.db)
        .await?
        .into_iter()
        .map(|probe| {
            let online = hub.as_ref().is_some_and(|hub| hub.get(probe.id).is_some());
            (
                probe.id,
                PoolAgent {
                    name: probe.name,
                    online,
                },
            )
        })
        .collect())
}

async fn live_runners<C: ConnectionTrait>(
    db: &C,
    pool_ids: &[i64],
) -> AppResult<Vec<ci_runners::Model>> {
    Ok(ci_runners::Entity::find()
        .filter(ci_runners::Column::PoolId.is_in(pool_ids.iter().copied()))
        .filter(ci_runners::Column::Status.is_in(RunnerStatus::LIVE.map(RunnerStatus::as_str)))
        .order_by_asc(ci_runners::Column::Id)
        .all(db)
        .await?)
}

fn hydrate(
    pools: &[ci_runner_pools::Model],
    runners: &[ci_runners::Model],
    agents: &HashMap<i64, PoolAgent>,
) -> Vec<RunnerPoolView> {
    pools
        .iter()
        .map(|pool| {
            let agent = agents.get(&pool.probe_id).cloned().unwrap_or_default();
            RunnerPoolView::new(pool, runners, &agent)
        })
        .collect()
}

/// Todos os pools, pelo nome, com os runners vivos.
///
/// # Errors
///
/// Banco.
pub async fn views(ctx: &AppContext) -> AppResult<Vec<RunnerPoolView>> {
    let pools = ci_runner_pools::Entity::find()
        .order_by_asc(ci_runner_pools::Column::Name)
        .all(&ctx.db)
        .await?;
    let ids: Vec<i64> = pools.iter().map(|pool| pool.id).collect();
    let runners = live_runners(&ctx.db, &ids).await?;
    Ok(hydrate(&pools, &runners, &agents(ctx).await?))
}

/// Um pool (o payload do SSE); `None` quando já foi apagado.
///
/// # Errors
///
/// Banco.
pub async fn view(ctx: &AppContext, id: i64) -> AppResult<Option<RunnerPoolView>> {
    let Some(pool) = ci_runner_pools::Entity::find_by_id(id).one(&ctx.db).await? else {
        return Ok(None);
    };
    let runners = live_runners(&ctx.db, &[id]).await?;
    Ok(hydrate(&[pool], &runners, &agents(ctx).await?).pop())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input() -> RunnerPoolInput {
        RunnerPoolInput {
            name: " monitor-de-rede-central ".into(),
            agent_id: 12,
            connection_id: 3,
            scope: SCOPE_REPOSITORY.into(),
            repository: Some("maxupunk/monitor-de-rede".into()),
            labels: vec!["linux-x64".into(), "self-hosted".into()],
            desired_runners: 1,
            cpus: Some(2.0),
            memory: Some("4G".into()),
            tool_cache: false,
            acknowledge_public: true,
        }
    }

    #[test]
    fn rascunho_valido_tira_os_rotulos_de_base() {
        let draft = Draft::validate(&input()).expect("válido");
        assert_eq!(draft.name, "monitor-de-rede-central");
        assert_eq!(draft.labels, vec!["linux-x64".to_string()]);
        assert_eq!(draft.limits.memory.as_deref(), Some("4g"));
        assert_eq!(
            full_labels(&draft.labels),
            vec!["self-hosted", "netmonitor", "linux-x64"]
        );
    }

    #[test]
    fn rotulos_invalidos_repetidos_ou_demais() {
        assert!(validate_labels(&["com espaço".into()]).is_err());
        assert!(validate_labels(&["a".repeat(51)]).is_err());
        assert!(validate_labels(&["Linux".into(), "linux".into()]).is_err());
        let many: Vec<String> = (0..11).map(|i| format!("l{i}")).collect();
        assert!(validate_labels(&many).is_err());
        let ten: Vec<String> = (0..10).map(|i| format!("l{i}")).collect();
        assert_eq!(validate_labels(&ten).expect("dez").len(), 10);
    }

    #[test]
    fn quantidade_nome_escopo_e_repositorio() {
        assert!(validate_desired(-1).is_err());
        assert!(validate_desired(33).is_err());
        assert_eq!(validate_desired(32).expect("teto"), 32);
        assert_eq!(validate_desired(0).expect("zero"), 0);
        assert!(validate_name("   ").is_err());
        assert!(validate_name(&"x".repeat(81)).is_err());
        let mut org = input();
        org.scope = "organization".into();
        assert!(Draft::validate(&org).is_err());
        assert!(validate_repository(Some("../x")).is_err());
        assert!(validate_repository(None).is_err());
        assert_eq!(
            validate_repository(Some(" maxupunk/monitor-de-rede.git ")).expect("ok"),
            "maxupunk/monitor-de-rede"
        );
    }

    #[test]
    fn limites_invalidos() {
        assert!(validate_limits(Some(0.0), None).is_err());
        assert!(validate_limits(None, Some("quatro")).is_err());
        let limits = validate_limits(None, Some("  ")).expect("vazio é sem teto");
        assert!(limits.memory.is_none());
    }

    #[test]
    fn criacao_recusa_publico_sem_termo_e_conferencia_com_erro() {
        let ready = RunnerReadinessView {
            can_create: true,
            repository_public: true,
            checks: Vec::new(),
        };
        let refused = refuse_unless_ready(&ready, false).expect_err("sem termo");
        assert_eq!(
            refused.status(),
            axum::http::StatusCode::UNPROCESSABLE_ENTITY
        );
        assert!(refused.to_string().contains("termo"));
        assert!(refuse_unless_ready(&ready, true).is_ok());

        let failing = RunnerReadinessView {
            can_create: false,
            repository_public: false,
            checks: vec![crate::views::ci_runners::RunnerReadinessCheck {
                key: "fork_approval".into(),
                status: RunnerCheckStatus::Error,
                title: "PR de fork roda sem aprovação de todos".into(),
                detail: "detalhe".into(),
                action: None,
            }],
        };
        let refused = refuse_unless_ready(&failing, true).expect_err("erro");
        assert!(refused.to_string().contains("PR de fork"));
    }
}
