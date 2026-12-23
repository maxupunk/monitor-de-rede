//! O registro de cada migração (`docker_transfers`).
//!
//! O compose e o `.env` do destino vão cifrados com a `ENCRYPTION_KEY`, como
//! as versões de `.env` do deploy contínuo: levam o ambiente dos serviços,
//! senhas incluídas. O que copiar ([`TransferSpec`]) vai em claro.
//!
//! Toda mudança de estado é condicional ([`transition`]): duas abas que
//! clicam "Desfazer" ao mesmo tempo não desfazem duas vezes — só uma muda o
//! estado, e só ela age.

use chrono::{DateTime, Utc};
use sea_orm::{
    sea_query::Expr, ActiveModelTrait, ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter,
    QueryOrder, Set,
};

use netmonitor_core::{
    agents::HostKey,
    models::docker_transfers,
    shared::{
        crypto,
        errors::{AppError, AppResult},
        pagination::{paginate, PaginatedResponse},
    },
};

use super::{CopyMethod, TransferKind, TransferMode, TransferSpec, TransferStage, TransferStatus};

/// Uma migração a registrar.
pub struct NewTransfer {
    pub kind: TransferKind,
    pub mode: TransferMode,
    pub source_host_key: String,
    pub source_host_name: String,
    pub source_ref: String,
    pub target_host_key: String,
    pub target_host_name: String,
    pub target_project: String,
    pub spec: TransferSpec,
    pub compose: String,
    pub env: String,
    /// `None`: a origem fica guardada até o operador limpar.
    pub retain_days: Option<u32>,
    pub created_by: Option<String>,
    pub copy_method: CopyMethod,
    /// `Some`: nasce agendada para esse horário; `None`: começa agora.
    pub scheduled_for: Option<DateTime<Utc>>,
}

/// O que uma transição grava além do estado. `None` mantém o campo.
#[derive(Debug, Default)]
pub struct Change {
    pub stage: Option<Option<TransferStage>>,
    pub error: Option<Option<String>>,
    pub retain_until: Option<Option<DateTime<Utc>>>,
    pub decided_by: Option<String>,
    /// Marca o começo (`started_at`) — a agendada que começou.
    pub started: bool,
    pub finished: bool,
}

fn encode_spec(spec: &TransferSpec) -> AppResult<String> {
    serde_json::to_string(spec).map_err(|error| {
        AppError::Internal(anyhow::anyhow!("spec da migração não serializou: {error}"))
    })
}

/// # Errors
///
/// Banco ou cifra.
pub async fn create<C: ConnectionTrait>(
    db: &C,
    new: NewTransfer,
) -> AppResult<docker_transfers::Model> {
    let now = Utc::now();
    let env = new.env.trim();
    let model = docker_transfers::ActiveModel {
        kind: Set(new.kind.as_str().to_string()),
        mode: Set(new.mode.as_str().to_string()),
        status: Set(if new.scheduled_for.is_some() {
            TransferStatus::Scheduled
        } else {
            TransferStatus::Running
        }
        .as_str()
        .to_string()),
        copy_method: Set(new.copy_method.as_str().to_string()),
        scheduled_for: Set(new.scheduled_for.map(Into::into)),
        stage: Set(None),
        source_host_key: Set(new.source_host_key),
        source_host_name: Set(new.source_host_name.chars().take(120).collect()),
        source_ref: Set(new.source_ref),
        target_host_key: Set(new.target_host_key),
        target_host_name: Set(new.target_host_name.chars().take(120).collect()),
        target_project: Set(new.target_project),
        spec: Set(encode_spec(&new.spec)?),
        compose_encrypted: Set(crypto::encrypt(&new.compose)?),
        env_encrypted: Set(if env.is_empty() {
            None
        } else {
            Some(crypto::encrypt(&new.env)?)
        }),
        retain_days: Set(new.retain_days.and_then(|days| i32::try_from(days).ok())),
        created_by: Set(new.created_by.map(|name| name.chars().take(120).collect())),
        started_at: Set(new.scheduled_for.is_none().then(|| now.into())),
        created_at: Set(now.into()),
        updated_at: Set(now.into()),
        ..Default::default()
    };
    Ok(model.insert(db).await?)
}

/// # Errors
///
/// `404`; banco.
pub async fn find<C: ConnectionTrait>(db: &C, id: i64) -> AppResult<docker_transfers::Model> {
    docker_transfers::Entity::find_by_id(id)
        .one(db)
        .await?
        .ok_or_else(|| AppError::not_found("Migração não encontrada"))
}

/// As migrações nestes estados, da mais nova para a mais antiga.
///
/// # Errors
///
/// Banco.
pub async fn with_status<C: ConnectionTrait>(
    db: &C,
    statuses: &[TransferStatus],
) -> AppResult<Vec<docker_transfers::Model>> {
    Ok(docker_transfers::Entity::find()
        .filter(docker_transfers::Column::Status.is_in(statuses.iter().map(|s| s.as_str())))
        .order_by_desc(docker_transfers::Column::Id)
        .all(db)
        .await?)
}

/// Uma migração ativa que já usa esta origem ou este projeto de destino.
///
/// # Errors
///
/// Banco.
pub async fn active_conflict<C: ConnectionTrait>(
    db: &C,
    except: Option<i64>,
    source_host_key: &str,
    source_ref: &str,
    target_host_key: &str,
    target_project: &str,
) -> AppResult<Option<docker_transfers::Model>> {
    Ok(with_status(db, &TransferStatus::ACTIVE)
        .await?
        .into_iter()
        .filter(|transfer| Some(transfer.id) != except)
        .find(|transfer| {
            (transfer.source_host_key == source_host_key && transfer.source_ref == source_ref)
                || (transfer.target_host_key == target_host_key
                    && transfer.target_project == target_project)
        }))
}

/// Os containers que as migrações ativas usam. Recriar um deles (atualização
/// de imagem) no meio trocaria o que a migração copia ou devolve.
pub struct HeldContainers(Vec<Held>);

struct Held {
    transfer: i64,
    host_key: String,
    names: Vec<String>,
    project: Option<String>,
}

impl HeldContainers {
    /// As agendadas ficam de fora: elas releem a origem ao começar. O destino
    /// sai quando a origem é derrubada: ele já é a produção, o prazo da origem
    /// guardada pode ser de meses, e desfazer o apaga pelo projeto.
    ///
    /// # Errors
    ///
    /// Banco.
    pub async fn load<C: ConnectionTrait>(db: &C) -> AppResult<Self> {
        let statuses = TransferStatus::ACTIVE.map(|status| status.as_str());
        let mut held = Vec::new();
        for transfer in docker_transfers::Entity::find()
            .filter(docker_transfers::Column::Status.is_in(statuses))
            .filter(docker_transfers::Column::Status.ne(TransferStatus::Scheduled.as_str()))
            .all(db)
            .await?
        {
            let names = spec_of(&transfer)
                .unwrap_or_default()
                .containers
                .into_iter()
                .map(|container| container.name)
                .collect();
            held.push(Held {
                transfer: transfer.id,
                host_key: transfer.source_host_key,
                names,
                project: (transfer.kind == TransferKind::Project.as_str())
                    .then_some(transfer.source_ref),
            });
            if transfer.status != TransferStatus::SourceRetired.as_str() {
                held.push(Held {
                    transfer: transfer.id,
                    host_key: transfer.target_host_key,
                    names: Vec::new(),
                    project: Some(transfer.target_project),
                });
            }
        }
        Ok(Self(held))
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// A migração que usa este container.
    #[must_use]
    pub fn transfer_of(
        &self,
        probe_id: i64,
        container: &str,
        project: Option<&str>,
    ) -> Option<i64> {
        let host_key = HostKey::agent(probe_id).to_string();
        self.0
            .iter()
            .filter(|held| held.host_key == host_key)
            .find(|held| {
                held.names.iter().any(|name| name == container)
                    || (project.is_some() && held.project.as_deref() == project)
            })
            .map(|held| held.transfer)
    }

    /// Recusa recriar um container que uma migração usa.
    ///
    /// # Errors
    ///
    /// `409` com a migração.
    pub fn refuse(&self, probe_id: i64, container: &str, project: Option<&str>) -> AppResult<()> {
        self.transfer_of(probe_id, container, project)
            .map_or(Ok(()), |transfer| {
                Err(AppError::conflict(format!(
                    "A migração #{transfer} usa o container '{container}': conclua-a antes de \
                     atualizar"
                )))
            })
    }
}

/// A página do histórico.
///
/// # Errors
///
/// Banco.
pub async fn page<C, T, F>(db: &C, page: u64, limit: u64, map: F) -> AppResult<PaginatedResponse<T>>
where
    C: ConnectionTrait,
    F: Fn(docker_transfers::Model) -> T,
{
    paginate(
        db,
        docker_transfers::Entity::find().order_by_desc(docker_transfers::Column::Id),
        page,
        limit,
        map,
    )
    .await
}

/// Muda o estado se ele ainda é um de `from`.
///
/// # Errors
///
/// Banco. `Ok(false)` quando outro caminho mudou o estado antes.
pub async fn transition<C: ConnectionTrait>(
    db: &C,
    id: i64,
    from: &[TransferStatus],
    to: TransferStatus,
    change: Change,
) -> AppResult<bool> {
    let now = Utc::now();
    let mut update = docker_transfers::Entity::update_many()
        .col_expr(docker_transfers::Column::Status, Expr::value(to.as_str()))
        .col_expr(docker_transfers::Column::UpdatedAt, Expr::value(now))
        .filter(docker_transfers::Column::Id.eq(id))
        .filter(docker_transfers::Column::Status.is_in(from.iter().map(|s| s.as_str())));
    if let Some(stage) = change.stage {
        update = update.col_expr(
            docker_transfers::Column::Stage,
            Expr::value(stage.map(|stage| stage.as_str().to_string())),
        );
    }
    if let Some(error) = change.error {
        update = update.col_expr(docker_transfers::Column::Error, Expr::value(error));
    }
    if let Some(retain_until) = change.retain_until {
        update = update.col_expr(
            docker_transfers::Column::RetainUntil,
            Expr::value(retain_until),
        );
    }
    if let Some(decided_by) = change.decided_by {
        update = update.col_expr(
            docker_transfers::Column::DecidedBy,
            Expr::value(Some(decided_by.chars().take(120).collect::<String>())),
        );
    }
    if change.started {
        update = update.col_expr(docker_transfers::Column::StartedAt, Expr::value(Some(now)));
    }
    if change.finished {
        update = update.col_expr(docker_transfers::Column::FinishedAt, Expr::value(Some(now)));
    }
    Ok(update.exec(db).await?.rows_affected == 1)
}

/// Grava a etapa em curso (sem mudar o estado).
///
/// # Errors
///
/// Banco.
pub async fn set_stage<C: ConnectionTrait>(db: &C, id: i64, stage: TransferStage) -> AppResult<()> {
    docker_transfers::Entity::update_many()
        .col_expr(
            docker_transfers::Column::Stage,
            Expr::value(Some(stage.as_str().to_string())),
        )
        .col_expr(docker_transfers::Column::UpdatedAt, Expr::value(Utc::now()))
        .filter(docker_transfers::Column::Id.eq(id))
        .exec(db)
        .await?;
    Ok(())
}

/// O sinal de vida de uma migração em andamento: quem a executa grava de
/// tempos em tempos, e a recuperação só mexe nas que pararam de gravar.
///
/// # Errors
///
/// Banco.
pub async fn touch<C: ConnectionTrait>(db: &C, id: i64) -> AppResult<()> {
    docker_transfers::Entity::update_many()
        .col_expr(docker_transfers::Column::UpdatedAt, Expr::value(Utc::now()))
        .filter(docker_transfers::Column::Id.eq(id))
        .filter(docker_transfers::Column::Status.eq(TransferStatus::Running.as_str()))
        .exec(db)
        .await?;
    Ok(())
}

/// As em andamento sem sinal de vida desde `before`.
///
/// # Errors
///
/// Banco.
pub async fn stale_running<C: ConnectionTrait>(
    db: &C,
    before: DateTime<Utc>,
) -> AppResult<Vec<docker_transfers::Model>> {
    Ok(docker_transfers::Entity::find()
        .filter(docker_transfers::Column::Status.eq(TransferStatus::Running.as_str()))
        .filter(docker_transfers::Column::UpdatedAt.lt(before))
        .all(db)
        .await?)
}

/// # Errors
///
/// Banco.
pub async fn save_log<C: ConnectionTrait>(db: &C, id: i64, text: &str) -> AppResult<()> {
    docker_transfers::Entity::update_many()
        .col_expr(
            docker_transfers::Column::Log,
            Expr::value(Some(text.to_string())),
        )
        .filter(docker_transfers::Column::Id.eq(id))
        .exec(db)
        .await?;
    Ok(())
}

/// Grava só o que a migração faz, sem tocar no compose.
///
/// # Errors
///
/// Banco.
pub async fn save_spec<C: ConnectionTrait>(db: &C, id: i64, spec: &TransferSpec) -> AppResult<()> {
    docker_transfers::Entity::update_many()
        .col_expr(
            docker_transfers::Column::Spec,
            Expr::value(encode_spec(spec)?),
        )
        .filter(docker_transfers::Column::Id.eq(id))
        .exec(db)
        .await?;
    Ok(())
}

/// Grava o que copiar (a imagem que passou a ir pela central) e o compose
/// (as imagens fixadas pelo nome).
///
/// # Errors
///
/// Banco ou cifra.
pub async fn save_plan<C: ConnectionTrait>(
    db: &C,
    id: i64,
    spec: &TransferSpec,
    compose: &str,
) -> AppResult<()> {
    docker_transfers::Entity::update_many()
        .col_expr(
            docker_transfers::Column::Spec,
            Expr::value(encode_spec(spec)?),
        )
        .col_expr(
            docker_transfers::Column::ComposeEncrypted,
            Expr::value(crypto::encrypt(compose)?),
        )
        .filter(docker_transfers::Column::Id.eq(id))
        .exec(db)
        .await?;
    Ok(())
}

/// O aviso do prazo vencido saiu.
///
/// # Errors
///
/// Banco.
pub async fn mark_reminded<C: ConnectionTrait>(db: &C, id: i64) -> AppResult<()> {
    docker_transfers::Entity::update_many()
        .col_expr(
            docker_transfers::Column::RemindedAt,
            Expr::value(Some(Utc::now())),
        )
        .filter(docker_transfers::Column::Id.eq(id))
        .exec(db)
        .await?;
    Ok(())
}

/// As agendadas cujo horário chegou.
///
/// # Errors
///
/// Banco.
pub async fn due_scheduled<C: ConnectionTrait>(
    db: &C,
    now: DateTime<Utc>,
) -> AppResult<Vec<docker_transfers::Model>> {
    Ok(docker_transfers::Entity::find()
        .filter(docker_transfers::Column::Status.eq(TransferStatus::Scheduled.as_str()))
        .filter(docker_transfers::Column::ScheduledFor.lte(now))
        .order_by_asc(docker_transfers::Column::ScheduledFor)
        .all(db)
        .await?)
}

/// Grava o motivo da espera de uma agendada sem mudar o estado.
///
/// # Errors
///
/// Banco. `Ok(false)` quando ela não está mais agendada.
pub async fn note_waiting<C: ConnectionTrait>(db: &C, id: i64, reason: &str) -> AppResult<bool> {
    let result = docker_transfers::Entity::update_many()
        .col_expr(
            docker_transfers::Column::Error,
            Expr::value(Some(reason.to_string())),
        )
        .col_expr(docker_transfers::Column::UpdatedAt, Expr::value(Utc::now()))
        .filter(docker_transfers::Column::Id.eq(id))
        .filter(docker_transfers::Column::Status.eq(TransferStatus::Scheduled.as_str()))
        .exec(db)
        .await?;
    Ok(result.rows_affected == 1)
}

/// Origens guardadas cujo prazo venceu e que ainda não foram avisadas.
///
/// # Errors
///
/// Banco.
pub async fn expired_unreminded<C: ConnectionTrait>(
    db: &C,
    now: DateTime<Utc>,
) -> AppResult<Vec<docker_transfers::Model>> {
    Ok(docker_transfers::Entity::find()
        .filter(docker_transfers::Column::Status.eq(TransferStatus::SourceRetired.as_str()))
        .filter(docker_transfers::Column::RetainUntil.lte(now))
        .filter(docker_transfers::Column::RemindedAt.is_null())
        .all(db)
        .await?)
}

/// O que copiar, como foi gravado.
///
/// # Errors
///
/// JSON corrompido.
pub fn spec_of(transfer: &docker_transfers::Model) -> AppResult<TransferSpec> {
    serde_json::from_str(&transfer.spec)
        .map_err(|error| AppError::Internal(anyhow::anyhow!("spec da migração ilegível: {error}")))
}

/// # Errors
///
/// Cifra (a `ENCRYPTION_KEY` mudou).
pub fn compose_of(transfer: &docker_transfers::Model) -> AppResult<String> {
    crypto::decrypt(&transfer.compose_encrypted).map_err(|_| {
        AppError::Internal(anyhow::anyhow!(
            "O compose desta migração não pôde ser decifrado (ENCRYPTION_KEY mudou?)"
        ))
    })
}

/// # Errors
///
/// Cifra.
pub fn env_of(transfer: &docker_transfers::Model) -> AppResult<String> {
    transfer
        .env_encrypted
        .as_deref()
        .map_or(Ok(String::new()), |cipher| {
            crypto::decrypt(cipher).map_err(|_| {
                AppError::Internal(anyhow::anyhow!(
                    "O .env desta migração não pôde ser decifrado (ENCRYPTION_KEY mudou?)",
                ))
            })
        })
}

/// # Errors
///
/// Valor que o banco não deveria ter.
pub fn status_of(transfer: &docker_transfers::Model) -> AppResult<TransferStatus> {
    TransferStatus::parse(&transfer.status)
}
