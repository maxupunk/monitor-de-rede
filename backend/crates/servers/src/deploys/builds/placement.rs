//! Em qual servidor uma aplicação compila — a regra única da compilação e da
//! checagem de prontidão.

use sea_orm::ConnectionTrait;

use netmonitor_core::{
    models::{deploy_applications, deploy_targets},
    shared::errors::{AppError, AppResult},
};

use crate::deploys::{
    applications,
    refs::{self, GitRef},
};

/// O agente escolhido na aplicação ou o do primeiro alvo ativo que `follows`
/// aceita (sem nenhum, o do primeiro alvo). Alvo cujo agente foi removido não
/// conta.
fn pick(
    chosen: Option<i64>,
    targets: &[deploy_targets::Model],
    follows: impl Fn(&deploy_targets::Model) -> bool,
) -> Option<i64> {
    chosen.or_else(|| {
        targets
            .iter()
            .filter(|target| target.enabled && follows(target))
            .chain(targets)
            .find_map(|target| target.probe_id)
    })
}

/// O agente que compila o ref.
///
/// # Errors
///
/// Regra de negócio quando não há onde compilar; banco.
pub async fn builder_of<C: ConnectionTrait>(
    db: &C,
    application: &deploy_applications::Model,
    reference: Option<&GitRef>,
) -> AppResult<i64> {
    let targets = applications::targets_of(db, application.id).await?;
    pick(application.build_probe_id, &targets, |target| {
        reference.is_none_or(|reference| refs::matches(&target.reference, reference))
    })
    .ok_or_else(|| {
        AppError::business_rule(
            "Nenhum servidor para compilar: cadastre um alvo ou escolha onde compilar na aplicação",
        )
    })
}

/// O agente que compila o que este alvo publica. O filtro do alvo pode ser um
/// padrão de tag, que não é um ref: vale quem acompanha o mesmo filtro.
///
/// # Errors
///
/// Banco.
pub async fn builder_for_target<C: ConnectionTrait>(
    db: &C,
    application: &deploy_applications::Model,
    target_id: i64,
) -> AppResult<Option<i64>> {
    let targets = applications::targets_of(db, application.id).await?;
    let filter = targets
        .iter()
        .find(|target| target.id == target_id)
        .map(|target| target.reference.trim().to_string());
    Ok(pick(application.build_probe_id, &targets, |target| {
        filter
            .as_deref()
            .is_none_or(|filter| target.reference.trim() == filter)
    }))
}

#[cfg(test)]
mod tests {
    use chrono::Utc;

    use super::*;

    fn target(id: i64, probe_id: i64, reference: &str, enabled: bool) -> deploy_targets::Model {
        let now = Utc::now().into();
        deploy_targets::Model {
            id,
            application_id: 1,
            name: format!("Alvo {id}"),
            probe_id: Some(probe_id),
            project: "app".into(),
            reference: reference.into(),
            requires_approval: false,
            window_start: None,
            window_end: None,
            backup_connection_id: None,
            wait_timeout_secs: 180,
            auto_rollback: true,
            keep_images: 3,
            enabled,
            position: 0,
            vulnerability_policy: "warn".into(),
            require_provenance: false,
            created_at: now,
            updated_at: now,
        }
    }

    #[test]
    fn compila_o_escolhido_ou_o_primeiro_alvo_ativo_do_ref() {
        let targets = [
            target(1, 10, "main", false),
            target(2, 20, "develop", true),
            target(3, 30, "main", true),
        ];
        let main = |target: &deploy_targets::Model| target.reference == "main";
        assert_eq!(pick(Some(99), &targets, main), Some(99));
        assert_eq!(pick(None, &targets, main), Some(30));
        assert_eq!(pick(None, &targets, |_| false), Some(10));
        assert_eq!(pick(None, &[], main), None);

        let mut orphan = targets.clone();
        orphan[0].enabled = true;
        orphan[0].probe_id = None;
        assert_eq!(pick(None, &orphan, main), Some(30));
    }
}
