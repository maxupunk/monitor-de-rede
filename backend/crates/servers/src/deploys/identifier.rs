//! Trocar o identificador (slug) de uma aplicação que já tem imagens.
//!
//! O identificador é o namespace dela no registry (`loja` → `loja/api`). A
//! troca renomeia os repositórios na mesma transação em que muda a aplicação:
//! manifests, tags, camadas e versões fixadas são do repositório (por id) e
//! não se movem. O nome antigo vira um **apelido só de leitura**
//! ([`registry_namespace_aliases`]): container no ar e compose escrito à mão
//! continuam baixando por ele, e enviar por ele é recusado com o nome novo na
//! mensagem. Um deploy ou uma compilação que leu o identificador antes da
//! troca também encontra as imagens pelo apelido.

use loco_rs::app::AppContext;
use sea_orm::{
    sea_query::Expr, ActiveModelTrait, ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter,
    QueryOrder, Set,
};
use serde::Serialize;
use ts_rs::TS;

use agent_protocol::docker::stacks::validate_project;
use netmonitor_core::{
    agents::identity,
    models::{
        deploy_applications, image_update_checks, registry_namespace_aliases as aliases,
        registry_repositories,
    },
    shared::{
        errors::{AppError, AppResult},
        transaction::begin_write,
    },
};

use super::{
    applications,
    images::{component, image_store},
};
use crate::image_updates::{reference::ImageRef, settings::ImageUpdateSettings};

/// Um repositório que muda de nome.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RenamedRepository {
    pub from: String,
    pub to: String,
}

/// Um container que usa uma imagem do registry pelo nome mostrado.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(
    export,
    export_to = "../../frontend/src/bindings/",
    rename = "RegistryNamedContainer"
)]
pub struct NamedContainer {
    pub host: String,
    pub container: String,
    pub image: String,
}

/// O que a troca faz, para a confirmação.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IdentifierChangeView {
    pub from: String,
    pub to: String,
    /// O nome no registry antes e depois (iguais em `a_b` → `a-b`).
    pub namespace_from: String,
    pub namespace_to: String,
    pub repositories: Vec<RenamedRepository>,
    /// Quem ainda cita o nome antigo, pela última verificação de imagens.
    pub containers: Vec<NamedContainer>,
    /// `false`: o endereço do registry não está em Atualizações de imagem, e
    /// não dá para saber quem o usa.
    pub containers_known: bool,
}

/// Um nome antigo ainda aceito para baixar.
#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(
    export,
    export_to = "../../frontend/src/bindings/",
    rename = "RegistryNamespaceAlias"
)]
pub struct NamespaceAliasView {
    #[ts(type = "number")]
    pub id: i64,
    pub namespace: String,
    pub target: String,
    pub created_at: String,
    pub containers: Vec<NamedContainer>,
    pub containers_known: bool,
}

fn normalized(raw: &str) -> AppResult<String> {
    let slug = raw.trim().to_lowercase();
    validate_project(&slug).map_err(|_| {
        AppError::validation(
            "Identificador: só letras minúsculas, números, '-' e '_', começando por letra ou \
             número (até 63)",
        )
    })?;
    Ok(slug)
}

fn reserved(alias: &aliases::Model) -> AppError {
    AppError::conflict(format!(
        "\"{0}\" é o nome antigo de \"{1}\" e ainda atende quem baixa imagens por ele. Escolha \
         outro, ou libere o nome em Registry › Nomes antigos",
        alias.namespace, alias.target
    ))
}

/// O namespace deste identificador não é o nome antigo de outra aplicação.
///
/// # Errors
///
/// `Conflict`; banco.
pub async fn ensure_not_reserved<C: ConnectionTrait>(db: &C, slug: &str) -> AppResult<()> {
    match aliases::find(db, &component(slug)).await? {
        Some(alias) => Err(reserved(&alias)),
        None => Ok(()),
    }
}

/// Por que outra aplicação impede a troca. Duas aplicações podem dividir o
/// namespace (`a_b` e `a-b`): mover um levaria as imagens da outra.
fn clash(from: &str, to: &str, others: &[deploy_applications::Model]) -> Option<String> {
    let (old, new) = (component(from), component(to));
    others.iter().find_map(|other| {
        let taken = component(&other.slug);
        if other.slug == to || (taken == new && old != new) {
            Some(format!(
                "A aplicação \"{}\" já usa \"{}\"",
                other.name, other.slug
            ))
        } else if taken == old && old != new {
            Some(format!(
                "A aplicação \"{}\" guarda as imagens no mesmo lugar do registry (\"{old}\"): \
                 separe as duas antes de trocar",
                other.name
            ))
        } else {
            None
        }
    })
}

/// Confere a troca e devolve o identificador normalizado.
async fn checked<C: ConnectionTrait>(
    db: &C,
    application: &deploy_applications::Model,
    raw: &str,
) -> AppResult<String> {
    let slug = normalized(raw)?;
    if slug == application.slug {
        return Err(AppError::validation("Este já é o identificador atual"));
    }
    let others: Vec<_> = applications::list(db)
        .await?
        .into_iter()
        .filter(|other| other.id != application.id)
        .collect();
    if let Some(reason) = clash(&application.slug, &slug, &others) {
        return Err(AppError::conflict(reason));
    }
    let (old, new) = (component(&application.slug), component(&slug));
    if old == new {
        return Ok(slug);
    }
    if let Some(alias) = aliases::find(db, &new).await? {
        // Voltar ao nome antigo é permitido: os dois trocam de papel.
        if alias.target != old {
            return Err(reserved(&alias));
        }
    }
    Ok(slug)
}

fn occupied(repository: &str, namespace: &str) -> AppError {
    AppError::conflict(format!(
        "Já existem imagens em \"{namespace}\" no registry ({repository}): escolha outro \
         identificador"
    ))
}

/// Os containers que citam `namespace`, dos servidores que a verificação de
/// imagens já leu.
fn using(
    namespace: &str,
    settings: &ImageUpdateSettings,
    checks: &[image_update_checks::Model],
    host_of: impl Fn(i64) -> String,
) -> Vec<NamedContainer> {
    let prefix = format!("{namespace}/");
    checks
        .iter()
        .filter(|check| {
            ImageRef::parse(&check.image).is_some_and(|image| {
                image.repository.starts_with(&prefix)
                    && settings.is_internal_registry(&image.registry)
            })
        })
        .map(|check| NamedContainer {
            host: host_of(check.probe_id),
            container: check.container_name.clone(),
            image: check.image.clone(),
        })
        .collect()
}

/// O que é preciso ler uma vez para dizer quem usa cada nome.
struct Usage {
    settings: ImageUpdateSettings,
    checks: Vec<image_update_checks::Model>,
    hosts: std::collections::HashMap<i64, String>,
}

impl Usage {
    async fn load<C: ConnectionTrait>(db: &C) -> AppResult<Self> {
        let settings = crate::image_updates::settings::load(db).await?;
        let checks = image_update_checks::Entity::find()
            .order_by_asc(image_update_checks::Column::ProbeId)
            .order_by_asc(image_update_checks::Column::ContainerName)
            .all(db)
            .await?;
        let hosts = identity::list(db)
            .await?
            .into_iter()
            .map(|probe| (probe.id, probe.name))
            .collect();
        Ok(Self {
            settings,
            checks,
            hosts,
        })
    }

    fn known(&self) -> bool {
        !self.settings.internal_registry_hosts.is_empty()
    }

    fn of(&self, namespace: &str) -> Vec<NamedContainer> {
        using(namespace, &self.settings, &self.checks, |id| {
            self.hosts
                .get(&id)
                .cloned()
                .unwrap_or_else(|| format!("Servidor #{id}"))
        })
    }
}

/// O que a troca vai fazer, sem fazer nada.
///
/// # Errors
///
/// `404`, `Validation`; `Conflict` com o motivo.
pub async fn preview(ctx: &AppContext, id: i64, raw: &str) -> AppResult<IdentifierChangeView> {
    let db = &ctx.db;
    let application = applications::find(db, id).await?;
    let slug = checked(db, &application, raw).await?;
    let (old, new) = (component(&application.slug), component(&slug));
    let mut view = IdentifierChangeView {
        from: application.slug,
        to: slug,
        namespace_from: old.clone(),
        namespace_to: new.clone(),
        repositories: Vec::new(),
        containers: Vec::new(),
        containers_known: true,
    };
    if old == new {
        return Ok(view);
    }
    if let Some(other) = registry_repositories::in_namespace(db, &new).await?.first() {
        return Err(occupied(&other.name, &new));
    }
    view.repositories = registry_repositories::in_namespace(db, &old)
        .await?
        .into_iter()
        .map(|repository| RenamedRepository {
            to: format!("{new}{}", &repository.name[old.len()..]),
            from: repository.name,
        })
        .collect();
    let usage = Usage::load(db).await?;
    view.containers = usage.of(&old);
    view.containers_known = usage.known();
    Ok(view)
}

/// Troca o identificador. Devolve a aplicação antes e depois.
///
/// # Errors
///
/// `404`, `Validation`; `Conflict` com o motivo; banco.
pub async fn change(
    ctx: &AppContext,
    id: i64,
    raw: &str,
) -> AppResult<(deploy_applications::Model, deploy_applications::Model)> {
    let store = image_store(ctx)?;
    let txn = begin_write(&ctx.db).await?;
    let before = applications::lock(&txn, id).await?;
    let slug = checked(&txn, &before, raw).await?;
    let (old, new) = (component(&before.slug), component(&slug));
    if old != new {
        store.move_namespace(&txn, &old, &new).await?;
        // O nome novo deixa de ser apelido (voltar atrás), os antigos passam a
        // apontar para ele, e o que acabou de sair vira o apelido mais novo.
        aliases::Entity::delete_many()
            .filter(aliases::Column::Namespace.eq(new.as_str()))
            .exec(&txn)
            .await?;
        aliases::Entity::update_many()
            .col_expr(aliases::Column::Target, Expr::value(new.as_str()))
            .filter(aliases::Column::Target.eq(old.as_str()))
            .exec(&txn)
            .await?;
        aliases::ActiveModel {
            namespace: Set(old.clone()),
            target: Set(new.clone()),
            created_at: Set(chrono::Utc::now().into()),
            ..Default::default()
        }
        .insert(&txn)
        .await?;
    }
    let mut active: deploy_applications::ActiveModel = before.clone().into();
    active.slug = Set(slug);
    let after = active.update(&txn).await?;
    txn.commit().await?;
    if old != new {
        store.namespace_moved(ctx, &old, &new).await;
    }
    Ok((before, after))
}

/// Os nomes antigos ainda aceitos, com quem os usa.
///
/// # Errors
///
/// Banco.
pub async fn list_aliases<C: ConnectionTrait>(db: &C) -> AppResult<Vec<NamespaceAliasView>> {
    let rows = aliases::Entity::find()
        .order_by_asc(aliases::Column::Namespace)
        .all(db)
        .await?;
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let usage = Usage::load(db).await?;
    Ok(rows
        .into_iter()
        .map(|row| NamespaceAliasView {
            id: row.id,
            containers: usage.of(&row.namespace),
            containers_known: usage.known(),
            namespace: row.namespace,
            target: row.target,
            created_at: row.created_at.to_rfc3339(),
        })
        .collect())
}

/// Apaga um nome antigo: baixar por ele passa a falhar, e outra aplicação pode
/// usá-lo. Quem libera de verdade é `namespace::release`, do registry, que leva
/// junto os tokens que o citam.
///
/// # Errors
///
/// `404`; banco.
pub async fn release_alias<C: ConnectionTrait>(db: &C, id: i64) -> AppResult<aliases::Model> {
    let row = aliases::Entity::find_by_id(id)
        .one(db)
        .await?
        .ok_or_else(|| AppError::not_found("Nome antigo não encontrado"))?;
    let deleted = aliases::Entity::delete_by_id(id).exec(db).await?;
    if deleted.rows_affected == 0 {
        return Err(AppError::not_found("Nome antigo não encontrado"));
    }
    Ok(row)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::deploys::testing::{insert_app, test_ctx, FakeStore};

    async fn targets(ctx: &AppContext) -> Vec<(String, String)> {
        aliases::Entity::find()
            .order_by_asc(aliases::Column::Namespace)
            .all(&ctx.db)
            .await
            .expect("apelidos")
            .into_iter()
            .map(|alias| (alias.namespace, alias.target))
            .collect()
    }

    fn pair(from: &str, to: &str) -> (String, String) {
        (from.into(), to.into())
    }

    #[tokio::test]
    async fn os_apelidos_apontam_sempre_para_o_nome_atual() {
        let ctx = test_ctx().await;
        let store = FakeStore::install(&ctx);
        store.put("loja/api", "main", "sha256:a", json!({}));
        let app = insert_app(&ctx, "Loja", "loja").await;

        let (before, after) = change(&ctx, app.id, " Mercado ").await.expect("troca");
        assert_eq!(
            (before.slug.as_str(), after.slug.as_str()),
            ("loja", "mercado")
        );
        assert_eq!(
            store.digest("mercado/api", "main").as_deref(),
            Some("sha256:a")
        );
        assert_eq!(targets(&ctx).await, [pair("loja", "mercado")]);

        change(&ctx, app.id, "feira").await.expect("segunda troca");
        assert_eq!(
            targets(&ctx).await,
            [pair("loja", "feira"), pair("mercado", "feira")]
        );
        assert_eq!(
            aliases::equivalent_names(&ctx.db, "mercado/api")
                .await
                .expect("nomes"),
            ["feira/api", "loja/api", "mercado/api"]
        );

        // De volta ao primeiro: ele deixa de ser apelido.
        change(&ctx, app.id, "loja").await.expect("volta");
        assert_eq!(
            targets(&ctx).await,
            [pair("feira", "loja"), pair("mercado", "loja")]
        );
    }

    #[tokio::test]
    async fn nome_antigo_fica_reservado_ate_ser_liberado() {
        let ctx = test_ctx().await;
        FakeStore::install(&ctx);
        let first = insert_app(&ctx, "Loja", "loja").await;
        let second = insert_app(&ctx, "Outra", "outra").await;
        change(&ctx, first.id, "mercado").await.expect("troca");

        assert!(matches!(
            change(&ctx, second.id, "loja").await,
            Err(AppError::Conflict(_))
        ));
        assert!(ensure_not_reserved(&ctx.db, "loja").await.is_err());
        let alias = aliases::find(&ctx.db, "loja")
            .await
            .expect("consulta")
            .expect("apelido");
        release_alias(&ctx.db, alias.id).await.expect("liberado");
        change(&ctx, second.id, "loja").await.expect("livre");
    }

    #[tokio::test]
    async fn namespace_dividido_nao_leva_as_imagens_da_outra() {
        let ctx = test_ctx().await;
        FakeStore::install(&ctx);
        let first = insert_app(&ctx, "Um", "a_b").await;
        insert_app(&ctx, "Dois", "a-b").await;
        assert!(change(&ctx, first.id, "c").await.is_err());
        assert!(change(&ctx, first.id, "a-b").await.is_err());
        // Só o texto muda: o nome no registry é o mesmo, e nada vira apelido.
        let third = insert_app(&ctx, "Três", "x_y").await;
        change(&ctx, third.id, "x-y")
            .await
            .expect("mesmo namespace");
        assert!(targets(&ctx).await.is_empty());
        assert!(
            change(&ctx, third.id, "x-y").await.is_err(),
            "igual ao atual"
        );
        assert!(change(&ctx, third.id, "Com Espaço").await.is_err());
    }
}
