//! A marca de uma substituição que não se desfaz sozinha (MySQL/MariaDB).
//!
//! Entre apagar o banco e terminar de recarregá-lo, o conteúdo de antes só
//! existe na cópia de segurança. Se a central cair nesse meio, ninguém estaria
//! lá para devolvê-lo nem para avisar. Por isso a linha da cópia leva uma
//! marca (na coluna `error`) desde antes do `DROP DATABASE` até o banco voltar
//! a estar inteiro. Enquanto ela existe, a retenção não apaga a cópia
//! ([`awaits_restore`]) e o histórico diz o que fazer.

use loco_rs::app::AppContext;
use sea_orm::{
    sea_query::Expr, ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, QueryOrder,
};

use super::{
    backups::{Trigger, STATUS_SUCCESS},
    notify::{self, FailureKind},
    service, turn,
};
use netmonitor_core::{models::database_backups, shared::errors::AppResult};

/// A substituição está em curso — ou o processo morreu nela.
const REPLACING: &str = "O banco está sendo substituído; esta cópia tem o conteúdo de antes";

/// A substituição parou no meio e o conteúdo de antes não foi devolvido.
const UNFINISHED: &str = "A substituição deste banco parou no meio: ele pode estar vazio ou \
                          incompleto. Restaure esta cópia para voltar ao conteúdo de antes";

/// Só por esta cópia se volta ao conteúdo de antes?
#[must_use]
pub fn awaits_restore(row: &database_backups::Model) -> bool {
    row.status == STATUS_SUCCESS && row.error.is_some()
}

async fn mark<C: ConnectionTrait>(db: &C, id: i64, text: Option<&str>) -> AppResult<()> {
    database_backups::Entity::update_many()
        .col_expr(
            database_backups::Column::Error,
            Expr::value(text.map(ToString::to_string)),
        )
        .filter(database_backups::Column::Id.eq(id))
        .exec(db)
        .await?;
    Ok(())
}

/// Vai começar a apagar o banco copiado em `id`.
///
/// # Errors
///
/// Erro do banco: sem a marca, a substituição não deve começar.
pub async fn begin<C: ConnectionTrait>(db: &C, id: i64) -> AppResult<()> {
    mark(db, id, Some(REPLACING)).await
}

/// O banco está como antes desta tentativa.
pub async fn release<C: ConnectionTrait>(db: &C, id: i64) {
    report(mark(db, id, None).await);
}

/// O conteúdo de antes não pôde ser devolvido.
pub async fn unfinished<C: ConnectionTrait>(db: &C, id: i64) {
    report(mark(db, id, Some(UNFINISHED)).await);
}

/// O banco foi substituído por inteiro: nenhuma tentativa anterior dele está
/// mais pela metade.
pub async fn settle<C: ConnectionTrait>(db: &C, connection_id: i64, database: &str) {
    report(
        database_backups::Entity::update_many()
            .col_expr(
                database_backups::Column::Error,
                Expr::value(Option::<String>::None),
            )
            .filter(database_backups::Column::ConnectionId.eq(connection_id))
            .filter(database_backups::Column::DatabaseName.eq(database))
            .filter(database_backups::Column::Status.eq(STATUS_SUCCESS))
            .exec(db)
            .await
            .map(|_| ())
            .map_err(Into::into),
    );
}

/// A marca velha só segura uma cópia a mais: não falha a restauração.
fn report(result: AppResult<()>) {
    if let Err(error) = result {
        tracing::warn!(%error, "marca da cópia de segurança não atualizada");
    }
}

/// Avisa das substituições que o processo anterior deixou no meio, uma vez.
///
/// # Errors
///
/// Erro do banco.
pub async fn report_interrupted(ctx: &AppContext) -> AppResult<usize> {
    let rows = database_backups::Entity::find()
        .filter(database_backups::Column::Trigger.eq(Trigger::PreRestore.as_str()))
        .filter(database_backups::Column::Error.eq(REPLACING))
        .order_by_asc(database_backups::Column::Id)
        .all(&ctx.db)
        .await?;
    let mut reported = 0;
    for row in rows {
        let Some(_turn) = turn::acquire_abandoned(&ctx.db, row.connection_id).await? else {
            continue;
        };
        // Lida antes da vez: quem a rodava pode ter acabado nesse meio-tempo.
        let still = database_backups::Entity::find_by_id(row.id)
            .filter(database_backups::Column::Error.eq(REPLACING))
            .one(&ctx.db)
            .await?;
        if still.is_none() {
            continue;
        }
        mark(&ctx.db, row.id, Some(UNFINISHED)).await?;
        let connection = service::find(&ctx.db, row.connection_id).await?;
        notify::send_failure(
            ctx,
            FailureKind::Restore,
            &connection.name,
            connection.id,
            None,
            Some("manual"),
            &format!(
                "a central parou no meio da substituição do banco \"{}\", que pode estar vazio ou \
                 incompleto. O conteúdo de antes está na cópia #{} do histórico: restaure-a",
                row.database_name, row.id
            ),
        )
        .await;
        reported += 1;
    }
    Ok(reported)
}
