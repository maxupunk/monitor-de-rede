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
    sea_query::Expr, ActiveModelTrait, ColumnTrait, Condition, ConnectionTrait, EntityTrait,
    QueryFilter, QueryOrder, QuerySelect, Set,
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

use super::{
    CopyMethod, PendingReturn, TransferKind, TransferMode, TransferSpec, TransferStage,
    TransferStatus,
};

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
    /// Só muda se ninguém pediu o cancelamento: o destino que acabou de subir
    /// não vence quem cancelou um instante antes.
    pub unless_cancelling: bool,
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

/// O que uma ponta de migração ocupa num host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    host_key: String,
    project: Option<String>,
    /// Só alguns containers do projeto (o container avulso que se move).
    partial: bool,
    containers: Vec<String>,
}

impl Place {
    /// As duas pontas de uma migração: a origem e o destino.
    #[must_use]
    pub fn both(
        kind: TransferKind,
        source: (&str, &str),
        target: (&str, &str),
        spec: &TransferSpec,
    ) -> [Self; 2] {
        let partial = kind == TransferKind::Container;
        [
            Self {
                host_key: source.0.to_string(),
                project: if partial {
                    spec.source_project.clone()
                } else {
                    Some(source.1.to_string())
                },
                partial,
                containers: spec
                    .containers
                    .iter()
                    .map(|container| container.name.clone())
                    .chain(partial.then(|| source.1.to_string()))
                    .collect(),
            },
            Self {
                host_key: target.0.to_string(),
                project: Some(target.1.to_string()),
                partial: false,
                containers: Vec::new(),
            },
        ]
    }

    fn of(transfer: &docker_transfers::Model) -> [Self; 2] {
        Self::both(
            TransferKind::parse(&transfer.kind).unwrap_or(TransferKind::Project),
            (&transfer.source_host_key, &transfer.source_ref),
            (&transfer.target_host_key, &transfer.target_project),
            &spec_of(transfer).unwrap_or_default(),
        )
    }

    /// As duas mexem na mesma coisa? Dois containers diferentes do mesmo
    /// projeto podem ir em migrações separadas.
    fn clashes(&self, other: &Self) -> bool {
        self.host_key == other.host_key
            && (self
                .containers
                .iter()
                .any(|name| other.containers.contains(name))
                || (self.project.is_some()
                    && self.project == other.project
                    && !(self.partial && other.partial)))
    }
}

/// Uma migração ativa que ocupa, em qualquer das pontas, o que estas ocupam: a
/// mesma origem, o mesmo destino ou a cadeia (o destino de uma é a origem da
/// outra).
///
/// # Errors
///
/// Banco.
pub async fn active_conflict<C: ConnectionTrait>(
    db: &C,
    except: Option<i64>,
    places: &[Place; 2],
) -> AppResult<Option<docker_transfers::Model>> {
    Ok(with_status(db, &TransferStatus::ACTIVE)
        .await?
        .into_iter()
        .filter(|transfer| Some(transfer.id) != except)
        .find(|transfer| {
            Place::of(transfer)
                .iter()
                .any(|theirs| places.iter().any(|ours| ours.clashes(theirs)))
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
    /// O projeto de onde saiu um container avulso.
    folder_of: Option<String>,
    /// Ligar um container parado aqui não põe uma segunda cópia no ar.
    may_start: bool,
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
            let spec = spec_of(&transfer).unwrap_or_default();
            let names = spec
                .containers
                .iter()
                .map(|container| container.name.clone())
                .collect();
            held.push(Held {
                transfer: transfer.id,
                host_key: transfer.source_host_key,
                names,
                project: (transfer.kind == TransferKind::Project.as_str())
                    .then_some(transfer.source_ref),
                folder_of: spec.source_project,
                // No Clonar a origem segue atendendo até ser derrubada.
                may_start: transfer.mode == TransferMode::Clone.as_str()
                    && transfer.status != TransferStatus::SourceRetired.as_str(),
            });
            // Durante o "Desfazer" ele volta a contar.
            if transfer.status != TransferStatus::SourceRetired.as_str() || spec.undoing {
                held.push(Held {
                    transfer: transfer.id,
                    host_key: transfer.target_host_key,
                    names: Vec::new(),
                    project: Some(transfer.target_project),
                    folder_of: None,
                    // O destino está no ar, à espera da decisão.
                    may_start: transfer.status == TransferStatus::AwaitingDecision.as_str()
                        && !spec.undoing
                        && !spec.target_gone,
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
        self.matching(probe_id, container, project)
            .next()
            .map(|held| held.transfer)
    }

    fn matching<'a>(
        &'a self,
        probe_id: i64,
        container: &'a str,
        project: Option<&'a str>,
    ) -> impl Iterator<Item = &'a Held> {
        let host_key = HostKey::agent(probe_id).to_string();
        self.0.iter().filter(move |held| {
            held.host_key == host_key
                && (held.names.iter().any(|name| name == container)
                    || (project.is_some() && held.project.as_deref() == project))
        })
    }

    /// A migração que mexe na pasta deste projeto — inclusive a que move só um
    /// container dele.
    #[must_use]
    pub fn transfer_of_project(&self, probe_id: i64, project: &str) -> Option<i64> {
        let host_key = HostKey::agent(probe_id).to_string();
        self.0
            .iter()
            .filter(|held| held.host_key == host_key)
            .find(|held| {
                held.project.as_deref() == Some(project)
                    || held.folder_of.as_deref() == Some(project)
            })
            .map(|held| held.transfer)
    }

    /// Recusa ligar um container parado que uma migração usa: seria a segunda
    /// cópia no ar.
    ///
    /// # Errors
    ///
    /// `409` com a migração.
    pub fn refuse_start(
        &self,
        probe_id: i64,
        container: &str,
        project: Option<&str>,
    ) -> AppResult<()> {
        self.matching(probe_id, container, project)
            .find(|held| !held.may_start)
            .map_or(Ok(()), |held| {
                let transfer = held.transfer;
                Err(AppError::conflict(format!(
                    "A migração #{transfer} mantém '{container}' parado: ligá-lo poria duas cópias \
                     no ar. Decida pela tela Migrações"
                )))
            })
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
    if change.unless_cancelling {
        update = update.filter(not_cancelling());
    }
    Ok(update.exec(db).await?.rows_affected == 1)
}

/// Ninguém pediu o cancelamento. A etapa vazia (`NULL`) também conta.
fn not_cancelling() -> Condition {
    Condition::any()
        .add(docker_transfers::Column::Stage.is_null())
        .add(docker_transfers::Column::Stage.ne(TransferStage::Cancelling.as_str()))
}

/// O cancelamento desta migração foi pedido?
#[must_use]
pub fn cancel_requested(transfer: &docker_transfers::Model) -> bool {
    transfer.stage.as_deref() == Some(TransferStage::Cancelling.as_str())
}

/// Como [`cancel_requested`], lendo só a etapa.
///
/// # Errors
///
/// Banco.
pub async fn is_cancelling<C: ConnectionTrait>(db: &C, id: i64) -> AppResult<bool> {
    let stage: Option<Option<String>> = docker_transfers::Entity::find_by_id(id)
        .select_only()
        .column(docker_transfers::Column::Stage)
        .into_tuple()
        .one(db)
        .await?;
    Ok(stage.flatten().as_deref() == Some(TransferStage::Cancelling.as_str()))
}

/// Grava o pedido de cancelar uma migração em andamento que ainda não falhou.
/// Não mexe no sinal de vida: a que ficou sem quem a execute continua velha, e
/// a rotina a devolve.
///
/// # Errors
///
/// Banco. `Ok(false)` quando o pedido já existia ou ela mudou de estado.
pub async fn request_cancel<C: ConnectionTrait>(
    db: &C,
    id: i64,
    user: Option<&str>,
) -> AppResult<bool> {
    let result = docker_transfers::Entity::update_many()
        .col_expr(
            docker_transfers::Column::Stage,
            Expr::value(Some(TransferStage::Cancelling.as_str())),
        )
        .col_expr(
            docker_transfers::Column::DecidedBy,
            Expr::value(user.map(|name| name.chars().take(120).collect::<String>())),
        )
        .filter(docker_transfers::Column::Id.eq(id))
        .filter(docker_transfers::Column::Status.eq(TransferStatus::Running.as_str()))
        .filter(docker_transfers::Column::FinishedAt.is_null())
        .filter(not_cancelling())
        .exec(db)
        .await?;
    Ok(result.rows_affected == 1)
}

/// Grava a etapa em curso (sem mudar o estado). O cancelamento pedido não é
/// apagado por uma etapa que ainda ia começar.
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
        .filter(not_cancelling())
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

/// Anota que o `stop` de um container da origem vai ser pedido: sem a resposta
/// dele, um container visto rodando ainda pode parar.
///
/// # Errors
///
/// Banco ou JSON corrompido.
pub async fn note_stop<C: ConnectionTrait>(
    db: &C,
    id: i64,
    container: &str,
    at: DateTime<Utc>,
) -> AppResult<()> {
    edit_spec(db, id, |spec| {
        spec.stops.insert(container.to_string(), at.to_rfc3339());
    })
    .await
}

/// Em que pé a migração está: `(estado, cancelamento pedido)`, sem ler o resto.
///
/// # Errors
///
/// `404`; banco; estado desconhecido.
pub async fn standing<C: ConnectionTrait>(db: &C, id: i64) -> AppResult<(TransferStatus, bool)> {
    let (status, stage): (String, Option<String>) = docker_transfers::Entity::find_by_id(id)
        .select_only()
        .column(docker_transfers::Column::Status)
        .column(docker_transfers::Column::Stage)
        .into_tuple()
        .one(db)
        .await?
        .ok_or_else(|| AppError::not_found("Migração não encontrada"))?;
    Ok((
        TransferStatus::parse(&status)?,
        stage.as_deref() == Some(TransferStage::Cancelling.as_str()),
    ))
}

/// Muda o que a migração faz, relendo-a antes.
///
/// # Errors
///
/// Banco ou JSON corrompido.
pub async fn edit_spec<C: ConnectionTrait>(
    db: &C,
    id: i64,
    change: impl FnOnce(&mut TransferSpec),
) -> AppResult<()> {
    let mut spec = spec_of(&find(db, id).await?)?;
    change(&mut spec);
    save_spec(db, id, &spec).await
}

/// Grava o que ainda falta para encerrar.
///
/// # Errors
///
/// Banco ou JSON corrompido.
pub async fn set_pending<C: ConnectionTrait>(
    db: &C,
    id: i64,
    pending: Option<PendingReturn>,
) -> AppResult<()> {
    let mut spec = spec_of(&find(db, id).await?)?;
    if spec.pending == pending {
        return Ok(());
    }
    spec.pending = pending;
    save_spec(db, id, &spec).await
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
pub async fn mark_reminded<C: ConnectionTrait>(
    db: &C,
    id: i64,
    now: DateTime<Utc>,
) -> AppResult<()> {
    docker_transfers::Entity::update_many()
        .col_expr(docker_transfers::Column::RemindedAt, Expr::value(Some(now)))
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
