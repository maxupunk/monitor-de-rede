//! Cancelar uma migração em andamento (ADR 026, adendo de 2026-12-23).
//!
//! O pedido é **gravado** antes de qualquer outra coisa (a etapa vira
//! `cancelling`): a central que reinicia no meio, ou o outro processo que
//! executa a migração, encontra o pedido no banco. No mesmo processo, um token
//! interrompe a cópia na hora.
//!
//! | Etapa | O que cancelar faz |
//! |---|---|
//! | Preparar destino | interrompe a imagem a caminho; a origem nem parou |
//! | Parar a origem | termina o container da vez e religa os que pararam |
//! | Copiar volumes, só a diferença | interrompe a cópia, tira o volume parcial do destino e religa a origem |
//! | Subir no destino | espera o `up` responder, tira os containers e religa a origem |
//! | Destino no ar em diante | recusado: aí é "Desfazer" |
//!
//! Quem para e devolve é sempre [`super::runner`], pelo mesmo caminho de uma
//! falha.

use std::future::Future;

use loco_rs::app::AppContext;
use sea_orm::DatabaseConnection;
use tokio_util::sync::CancellationToken;

use netmonitor_core::{
    models::docker_transfers,
    shared::errors::{AppError, AppResult},
};

use super::{events, repository, runner, TransferStatus};
use crate::views::docker_transfers::DockerTransferView;

/// O erro com que uma etapa interrompida volta.
pub(super) fn interrupted() -> AppError {
    AppError::conflict("A migração foi cancelada")
}

/// A linha não está mais em andamento, e não foi esta execução que a mudou (um
/// backup restaurado, por exemplo).
pub(super) fn changed_outside(status: TransferStatus) -> AppError {
    AppError::conflict(format!(
        "O registro da migração mudou por fora (agora consta como {})",
        status.describe()
    ))
}

/// O que as etapas consultam para saber se devem parar.
#[derive(Clone)]
pub(super) struct Gate {
    token: CancellationToken,
    db: DatabaseConnection,
    id: i64,
}

impl Gate {
    pub(super) fn new(ctx: &AppContext, id: i64, token: CancellationToken) -> Self {
        Self {
            token,
            db: ctx.db.clone(),
            id,
        }
    }

    pub(super) const fn token(&self) -> &CancellationToken {
        &self.token
    }

    /// Alguém pediu, neste processo ou em outro?
    pub(super) async fn requested(&self) -> bool {
        if !self.token.is_cancelled() {
            match repository::is_cancelling(&self.db, self.id).await {
                Ok(true) => self.token.cancel(),
                Ok(false) => {}
                Err(error) => {
                    tracing::debug!(id = self.id, %error, "pedido de cancelamento não foi lido");
                }
            }
        }
        self.token.is_cancelled()
    }

    /// Para aqui se este processo já sabe do pedido.
    pub(super) fn check(&self) -> AppResult<()> {
        if self.token.is_cancelled() {
            Err(interrupted())
        } else {
            Ok(())
        }
    }

    /// Como [`Self::check`], lendo também o banco: é o que vem antes de parar
    /// a origem e de subir o destino. Só passa com a migração em andamento; sem
    /// conseguir ler, para — seguir às cegas poderia subir o destino de uma já
    /// cancelada.
    ///
    /// # Errors
    ///
    /// O cancelamento, o estado mudado por fora ou o banco fora do ar.
    pub(super) async fn check_recorded(&self) -> AppResult<()> {
        self.check()?;
        let (status, cancelling) =
            crate::backoff::retry("ler a migração", self.id, crate::backoff::BRIEF, || {
                repository::standing(&self.db, self.id)
            })
            .await?;
        if cancelling {
            self.token.cancel();
            return Err(interrupted());
        }
        if status == TransferStatus::Running {
            Ok(())
        } else {
            Err(changed_outside(status))
        }
    }

    /// Roda `work` e o larga no meio com o pedido. Só para o que não deixa
    /// nada pela metade ao ser largado.
    pub(super) async fn or<T>(&self, work: impl Future<Output = AppResult<T>>) -> AppResult<T> {
        tokio::select! {
            biased;
            () = self.token.cancelled() => Err(interrupted()),
            result = work => result,
        }
    }
}

/// O que fazer com um pedido de cancelamento.
#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    Ask,
    /// Já foi pedido: o segundo clique não faz nada de novo.
    Already,
}

fn verdict(status: TransferStatus, failed: bool, cancelling: bool) -> AppResult<Verdict> {
    match status {
        TransferStatus::Running if cancelling => Ok(Verdict::Already),
        TransferStatus::Running if failed => Err(AppError::conflict(
            "Esta migração já falhou e a central está devolvendo a origem: não há o que cancelar",
        )),
        TransferStatus::Running => Ok(Verdict::Ask),
        TransferStatus::Scheduled => Err(AppError::conflict(
            "Esta migração ainda não começou: use \"Cancelar agendamento\"",
        )),
        TransferStatus::AwaitingDecision | TransferStatus::SourceRetired => {
            Err(AppError::conflict(
                "O destino já está no ar: use \"Desfazer\" para tirá-lo e religar a origem",
            ))
        }
        TransferStatus::Completed
        | TransferStatus::Undone
        | TransferStatus::Failed
        | TransferStatus::Cancelled => Err(AppError::conflict(format!(
            "Esta é uma migração {}: não há mais o que cancelar",
            status.describe()
        ))),
    }
}

fn judge(transfer: &docker_transfers::Model) -> AppResult<Verdict> {
    verdict(
        repository::status_of(transfer)?,
        transfer.finished_at.is_some(),
        repository::cancel_requested(transfer),
    )
}

/// Pede o cancelamento de uma migração em andamento. Devolve se o pedido é
/// novo (`false` no segundo clique).
///
/// # Errors
///
/// `404`; `409` com o motivo quando ela não está mais em andamento.
pub async fn request(
    ctx: &AppContext,
    id: i64,
    user: Option<&str>,
) -> AppResult<(DockerTransferView, bool)> {
    let transfer = repository::find(&ctx.db, id).await?;
    let mut fresh = false;
    if judge(&transfer)? == Verdict::Ask {
        fresh = repository::request_cancel(&ctx.db, id, user).await?;
        if !fresh {
            // Mudou entre a leitura e a gravação: vale o estado de agora.
            judge(&repository::find(&ctx.db, id).await?)?;
        }
    }
    runner::interrupt_here(id);
    if fresh {
        events::publish(ctx, id).await;
    }
    let current = repository::find(&ctx.db, id).await?;
    Ok((DockerTransferView::new(&current), fresh))
}

/// O motivo gravado de uma migração cancelada. `failure` é o erro que a parou
/// antes de o cancelamento agir.
#[must_use]
pub(super) fn cause(transfer: &docker_transfers::Model, failure: Option<&str>) -> String {
    let who = transfer.decided_by.as_deref().map_or_else(
        || "Cancelada a pedido".to_string(),
        |name| format!("Cancelada por {name}"),
    );
    match failure {
        Some(failure) => format!("{who}, depois de falhar: {}", failure.trim_end_matches('.')),
        None => who,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn so_a_que_esta_em_andamento_e_cancelada() {
        assert_eq!(
            verdict(TransferStatus::Running, false, false).unwrap(),
            Verdict::Ask
        );
        assert_eq!(
            verdict(TransferStatus::Running, false, true).unwrap(),
            Verdict::Already,
            "segundo clique"
        );
        assert_eq!(
            verdict(TransferStatus::Running, true, true).unwrap(),
            Verdict::Already,
            "cancelada, esperando a origem voltar"
        );
        assert!(
            verdict(TransferStatus::Running, true, false).is_err(),
            "já falhou"
        );
        for status in TransferStatus::ALL {
            if status != TransferStatus::Running {
                assert!(verdict(status, false, false).is_err(), "{status:?}");
            }
        }
        let up = verdict(TransferStatus::AwaitingDecision, false, false).unwrap_err();
        assert!(up.to_string().contains("Desfazer"), "{up}");
    }
}
