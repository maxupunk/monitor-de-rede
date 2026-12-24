//! A vez de mexer numa conexão de banco: um backup **ou** uma restauração,
//! neste processo e nos outros da central (ADR 025).
//!
//! Dentro do processo quem separa é o [`RunGuard`], que também diz o que está
//! em curso. Entre processos, uma trava consultiva por conexão: sem ela, o
//! líder que assume tomaria por morta a restauração viva de outro processo e
//! mandaria refazê-la — duas no mesmo banco. No SQLite há um processo só, e
//! basta a primeira.

use std::{sync::Arc, time::Duration};

use sea_orm::DatabaseConnection;
use tokio_util::sync::{CancellationToken, DropGuard};

use super::{
    backups::{BACKUP_SCOPE, RESTORE_SCOPE},
    jobs::DatabaseJobKind,
};
use netmonitor_core::{
    cluster::{leadership::LeaderLock, Coordination},
    shared::{
        errors::{AppError, AppResult},
        run_guard::RunGuard,
    },
};

/// De quanto em quanto tempo a trava é conferida: a sessão ociosa por 30 s a
/// perde.
const KEEP_ALIVE: Duration = Duration::from_secs(5);

/// Quanto o banco da central pode demorar a responder sobre a trava.
const LOCK_TIMEOUT: Duration = Duration::from_secs(10);

const BACKUP_BUSY: &str = "Já há um backup em andamento para esta conexão";
const RESTORE_BUSY: &str = "Já há uma restauração em andamento nesta conexão";
const BUSY_ELSEWHERE: &str = "Há um backup ou uma restauração em andamento nesta conexão — \
                              aguarde terminar";

/// Segura a vez enquanto viver.
#[derive(Debug)]
pub struct Turn {
    _local: Vec<RunGuard>,
    _shared: Option<DropGuard>,
}

/// A trava da conexão entre os processos, renovada até o [`DropGuard`] sair de
/// cena. `None` quando outro processo a tem.
async fn hold(
    connection_id: i64,
    lock: Arc<dyn LeaderLock>,
    keep_alive: Duration,
) -> AppResult<Option<DropGuard>> {
    if !answered(lock.try_acquire()).await? {
        lock.release().await;
        return Ok(None);
    }
    let stop = CancellationToken::new();
    let stopped = stop.clone();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                () = stopped.cancelled() => break,
                () = tokio::time::sleep(keep_alive) => {}
            }
            if matches!(answered(lock.still_held()).await, Ok(true)) {
                continue;
            }
            // A sessão caiu com o trabalho em curso, que não se interrompe no
            // meio: pega a trava de novo antes que outro a leve.
            match answered(lock.try_acquire()).await {
                Ok(true) => tracing::warn!(connection_id, "trava do banco retomada"),
                Ok(false) => {
                    tracing::error!(connection_id, "trava do banco perdida para outro processo");
                }
                Err(error) => {
                    tracing::warn!(connection_id, %error, "trava do banco não respondeu");
                }
            }
        }
        lock.release().await;
    });
    Ok(Some(stop.drop_guard()))
}

async fn answered<T>(question: impl std::future::Future<Output = AppResult<T>>) -> AppResult<T> {
    tokio::time::timeout(LOCK_TIMEOUT, question)
        .await
        .unwrap_or_else(|_| {
            Err(AppError::Internal(anyhow::anyhow!(
                "o banco da central não respondeu sobre a trava da conexão"
            )))
        })
}

fn lock_of(db: &DatabaseConnection, connection_id: i64) -> Option<Arc<dyn LeaderLock>> {
    Coordination::for_database(db).exclusive(&format!("database-connection:{connection_id}"))
}

/// Junta à vez deste processo a dos outros.
async fn share(
    local: Vec<RunGuard>,
    connection_id: i64,
    lock: Option<Arc<dyn LeaderLock>>,
) -> AppResult<Option<Turn>> {
    let shared = match lock {
        None => None,
        Some(lock) => match hold(connection_id, lock, KEEP_ALIVE).await? {
            Some(held) => Some(held),
            None => return Ok(None),
        },
    };
    Ok(Some(Turn {
        _local: local,
        _shared: shared,
    }))
}

/// Backup e restauração também se excluem na mesma conexão: um `Replace`
/// apagando o banco no meio do dump gravaria uma cópia pela metade, e o dump
/// leria o banco a meio caminho da restauração. A trava é por conexão, não por
/// banco: o backup cobre todos os bancos dela, e com a lista vazia só descobre
/// quais são depois de conectar.
///
/// Cada lado pega a própria vez **antes** de olhar a do outro: com as duas
/// inserções feitas sob o mesmo mutex, pelo menos um dos dois vê o outro, e
/// nunca os dois seguem juntos. A mensagem diz o que está em curso.
fn local_turn(kind: DatabaseJobKind, connection_id: i64) -> AppResult<RunGuard> {
    let (own, own_busy, other, other_busy) = match kind {
        DatabaseJobKind::Backup => (
            BACKUP_SCOPE,
            BACKUP_BUSY,
            RESTORE_SCOPE,
            "Há uma restauração em andamento nesta conexão — aguarde terminar para fazer o backup",
        ),
        DatabaseJobKind::Restore => (
            RESTORE_SCOPE,
            RESTORE_BUSY,
            BACKUP_SCOPE,
            "Há um backup em andamento nesta conexão — aguarde terminar para restaurar",
        ),
    };
    let guard = RunGuard::acquire(own, connection_id, own_busy)?;
    if RunGuard::is_running(other, connection_id) {
        return Err(AppError::conflict(other_busy));
    }
    Ok(guard)
}

/// A vez de um backup ou de uma restauração.
///
/// # Errors
///
/// `409` com a operação em curso, aqui ou em outro processo; banco da central
/// indisponível.
pub async fn acquire(
    db: &DatabaseConnection,
    kind: DatabaseJobKind,
    connection_id: i64,
) -> AppResult<Turn> {
    let local = local_turn(kind, connection_id)?;
    share(vec![local], connection_id, lock_of(db, connection_id))
        .await?
        .ok_or_else(|| AppError::conflict(BUSY_ELSEWHERE))
}

/// A vez de remover a conexão: nada pode estar em curso.
///
/// # Errors
///
/// Como em [`acquire`].
pub async fn acquire_removal(db: &DatabaseConnection, connection_id: i64) -> AppResult<Turn> {
    let backup = RunGuard::acquire(
        BACKUP_SCOPE,
        connection_id,
        "Há um backup em andamento nesta conexão — aguarde terminar para removê-la",
    )?;
    let restore = RunGuard::acquire(
        RESTORE_SCOPE,
        connection_id,
        "Há uma restauração em andamento nesta conexão — aguarde terminar para removê-la",
    )?;
    share(
        vec![backup, restore],
        connection_id,
        lock_of(db, connection_id),
    )
    .await?
    .ok_or_else(|| {
        AppError::conflict(
            "Há um backup ou uma restauração em andamento nesta conexão — aguarde terminar para \
             removê-la",
        )
    })
}

/// A vez de encerrar o que ficou de um processo morto. `None` quando há
/// operação viva na conexão, em qualquer processo: aquilo não ficou, está em
/// curso.
///
/// # Errors
///
/// Banco da central indisponível.
pub async fn acquire_abandoned(
    db: &DatabaseConnection,
    connection_id: i64,
) -> AppResult<Option<Turn>> {
    abandoned(connection_id, lock_of(db, connection_id)).await
}

async fn abandoned(
    connection_id: i64,
    lock: Option<Arc<dyn LeaderLock>>,
) -> AppResult<Option<Turn>> {
    let (Ok(backup), Ok(restore)) = (
        RunGuard::acquire(BACKUP_SCOPE, connection_id, BACKUP_BUSY),
        RunGuard::acquire(RESTORE_SCOPE, connection_id, RESTORE_BUSY),
    ) else {
        return Ok(None);
    };
    share(vec![backup, restore], connection_id, lock).await
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    use async_trait::async_trait;

    use super::*;

    /// A trava de um servidor compartilhado: `taken` é ela estar com alguém.
    #[derive(Default)]
    struct Shared {
        taken: AtomicBool,
        acquired: AtomicU32,
    }

    struct Session(Arc<Shared>, AtomicBool);

    fn session(shared: &Arc<Shared>) -> Arc<dyn LeaderLock> {
        Arc::new(Session(shared.clone(), AtomicBool::new(false)))
    }

    #[async_trait]
    impl LeaderLock for Session {
        async fn try_acquire(&self) -> AppResult<bool> {
            let got = !self.0.taken.swap(true, Ordering::SeqCst);
            if got {
                self.1.store(true, Ordering::SeqCst);
                self.0.acquired.fetch_add(1, Ordering::SeqCst);
            }
            Ok(got)
        }
        async fn still_held(&self) -> AppResult<bool> {
            Ok(self.0.taken.load(Ordering::SeqCst))
        }
        async fn release(&self) {
            if self.1.swap(false, Ordering::SeqCst) {
                self.0.taken.store(false, Ordering::SeqCst);
            }
        }
    }

    async fn until(condition: impl Fn() -> bool) {
        for _ in 0..500 {
            if condition() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("não aconteceu a tempo");
    }

    #[test]
    fn backup_e_restauracao_se_excluem_na_mesma_conexao_com_a_mensagem_certa() {
        let id = -9_001;
        let backup = local_turn(DatabaseJobKind::Backup, id).unwrap();
        let busy = local_turn(DatabaseJobKind::Restore, id).unwrap_err();
        assert!(busy.to_string().contains("backup em andamento"), "{busy}");
        assert!(
            !RunGuard::is_running(RESTORE_SCOPE, id),
            "a recusa solta a vez"
        );
        let again = local_turn(DatabaseJobKind::Backup, id).unwrap_err();
        assert!(again.to_string().contains("Já há um backup"), "{again}");
        assert!(local_turn(DatabaseJobKind::Restore, id - 1).is_ok());
        drop(backup);

        let restore = local_turn(DatabaseJobKind::Restore, id).unwrap();
        let busy = local_turn(DatabaseJobKind::Backup, id).unwrap_err();
        assert!(
            busy.to_string().contains("restauração em andamento"),
            "{busy}"
        );
        drop(restore);
        assert!(local_turn(DatabaseJobKind::Backup, id).is_ok());
    }

    /// A restauração viva em outro processo não é "abandonada"; quando ele
    /// solta a trava (ou morre), passa a ser.
    #[tokio::test]
    async fn operacao_viva_em_outro_processo_nao_e_abandonada() {
        let id = -9_101;
        let shared = Arc::new(Shared::default());
        let other = hold(id, session(&shared), KEEP_ALIVE).await.unwrap();
        assert!(other.is_some());
        assert!(abandoned(id, Some(session(&shared)))
            .await
            .unwrap()
            .is_none());
        assert!(
            !RunGuard::is_running(BACKUP_SCOPE, id),
            "a recusa solta a vez daqui"
        );

        drop(other);
        until(|| !shared.taken.load(Ordering::SeqCst)).await;
        let turn = abandoned(id, Some(session(&shared))).await.unwrap();
        assert!(turn.is_some());
        assert!(shared.taken.load(Ordering::SeqCst), "ninguém começa agora");
    }

    /// Um processo só (SQLite): vale a vez local, das duas operações — a
    /// cópia de segurança é feita sob a da restauração.
    #[tokio::test]
    async fn num_processo_so_vale_a_vez_local() {
        let id = -9_102;
        for kind in [DatabaseJobKind::Backup, DatabaseJobKind::Restore] {
            let running = local_turn(kind, id).unwrap();
            assert!(abandoned(id, None).await.unwrap().is_none());
            drop(running);
        }
        assert!(abandoned(id, None).await.unwrap().is_some());
    }

    #[tokio::test]
    async fn trava_que_cai_no_meio_e_retomada() {
        let shared = Arc::new(Shared::default());
        let held = hold(-9_103, session(&shared), Duration::from_millis(10))
            .await
            .unwrap();
        shared.taken.store(false, Ordering::SeqCst);
        until(|| shared.acquired.load(Ordering::SeqCst) == 2).await;
        assert!(shared.taken.load(Ordering::SeqCst));
        drop(held);
        until(|| !shared.taken.load(Ordering::SeqCst)).await;
    }
}
