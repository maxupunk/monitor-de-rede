//! O ciclo de vida de um plugin.
//!
//! ```text
//!  importado ──► quarantine ──(revisão aceita)──► draft ──(testes ok)──► tested ──(promover)──► active
//!  criado/IA ────────────────────────────────────► draft
//!  embutido ─────────────────────────────────────────────────────────────────────────────────► active
//!  editado: importado → quarantine;  próprio → draft (testes zerados)
//! ```
//!
//! Só o operador promove a `active`, e só com os testes verdes da versão atual
//! do código (o `checksum` amarra teste e revisão ao código testado). Plugin
//! que não está ativo executa, mas com aprovação a cada acesso — ver `runs`.

use std::collections::{HashMap, HashSet};

use loco_rs::app::AppContext;
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, QueryOrder,
    QuerySelect, Set,
};
use serde_json::Value;

use super::{
    builtin,
    compat::{self, DeviceFacts},
    credentials, manifest,
    package::{self, CompatEntry, PluginPackage, MAX_SCRIPT_BYTES},
    review::{self, ai_review, ReviewReport},
    testing::{self, TestReport},
};
use crate::dtos::plugins::{
    DevicePluginItem, PluginDetail, PluginDeviceTarget, PluginDevicesView, PluginPreview,
    PluginSummary,
};
use netmonitor_core::{
    models::{device_plugin_installs, devices, plugins},
    shared::errors::{AppError, AppResult},
};

pub mod status {
    pub const QUARANTINE: &str = "quarantine";
    pub const DRAFT: &str = "draft";
    pub const TESTED: &str = "tested";
    pub const ACTIVE: &str = "active";
    pub const DISABLED: &str = "disabled";
}

pub mod source {
    pub const BUILTIN: &str = "builtin";
    pub const USER: &str = "user";
    pub const AI: &str = "ai";
    pub const IMPORTED: &str = "imported";
}

pub mod scope {
    pub const MODEL: &str = "model";
    pub const DEVICE: &str = "device";
}

fn internal(error: impl std::fmt::Display) -> AppError {
    AppError::Internal(anyhow::anyhow!("{error}"))
}

/// Reconstrói o pacote a partir da linha.
///
/// # Errors
///
/// JSON gravado fora do formato (não deveria acontecer).
pub fn package_of(model: &plugins::Model) -> AppResult<PluginPackage> {
    Ok(PluginPackage {
        format: package::FORMAT_VERSION,
        manifest: serde_json::from_value(model.manifest.clone()).map_err(internal)?,
        script: model.script.clone(),
        usage: model.usage.clone(),
        compatibility: serde_json::from_value(model.compatibility.clone()).unwrap_or_default(),
        tests: serde_json::from_value(model.tests.clone()).unwrap_or_default(),
    })
}

fn review_of(model: &plugins::Model) -> Option<ReviewReport> {
    model
        .review
        .as_ref()
        .and_then(|value| serde_json::from_value(value.clone()).ok())
}

/// # Errors
///
/// JSON gravado fora do formato.
pub fn summary(model: &plugins::Model) -> AppResult<PluginSummary> {
    summary_with_context(model, 0, None)
}

/// Constrói o resumo de um plugin com a contagem de instalações e o nome do
/// dispositivo exclusivo já carregados em lote.
///
/// # Errors
///
/// JSON gravado fora do formato.
pub fn summary_with_context(
    model: &plugins::Model,
    installed_count: u32,
    device_name: Option<String>,
) -> AppResult<PluginSummary> {
    let manifest: manifest::PluginManifest =
        serde_json::from_value(model.manifest.clone()).map_err(internal)?;
    let compatibility: Vec<CompatEntry> =
        serde_json::from_value(model.compatibility.clone()).unwrap_or_default();
    let list = manifest.item_list();
    Ok(PluginSummary {
        id: model.id,
        slug: model.slug.clone(),
        name: model.name.clone(),
        version: model.version.clone(),
        description: model.description.clone(),
        scope: model.scope.clone(),
        device_id: model.device_id,
        device_name,
        source: model.source.clone(),
        status: model.status.clone(),
        auto_enable: model.auto_enable,
        installed_count,
        transports: manifest.transports,
        actions: manifest.actions,
        matcher: manifest.matcher,
        list,
        surfaces: manifest.surfaces,
        settings: manifest.settings,
        fleet: manifest.fleet.map(manifest::FleetSpec::resolved),
        wifi: manifest.wifi.is_some(),
        risk: review_of(model).map(|report| report.risk),
        last_test_at: model.last_test_at.map(|at| at.to_rfc3339()),
        last_test_ok: model.last_test_ok,
        validated_count: u32::try_from(
            compatibility
                .iter()
                .filter(|entry| entry.status == "passed")
                .count(),
        )
        .unwrap_or(u32::MAX),
        updated_at: model.updated_at.to_rfc3339(),
    })
}

async fn install_counts_for<C: ConnectionTrait>(
    db: &C,
    plugin_ids: &[i64],
) -> AppResult<HashMap<i64, u32>> {
    if plugin_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let mut counts: HashMap<i64, u32> = HashMap::new();
    for install in device_plugin_installs::Entity::find()
        .filter(device_plugin_installs::Column::PluginId.is_in(plugin_ids.to_vec()))
        .all(db)
        .await?
    {
        *counts.entry(install.plugin_id).or_default() += 1;
    }
    Ok(counts)
}

async fn exclusive_device_names<C: ConnectionTrait>(
    db: &C,
    models: &[plugins::Model],
) -> AppResult<HashMap<i64, String>> {
    let device_ids: Vec<i64> = models
        .iter()
        .filter_map(|model| model.device_id)
        .collect::<HashSet<i64>>()
        .into_iter()
        .collect();
    if device_ids.is_empty() {
        return Ok(HashMap::new());
    }
    Ok(devices::Entity::find()
        .filter(devices::Column::Id.is_in(device_ids))
        .all(db)
        .await?
        .into_iter()
        .map(|device| (device.id, device.name))
        .collect())
}

/// Resumo hidratado de um único plugin (instalações + nome do dispositivo exclusivo).
///
/// # Errors
///
/// Erro do banco ou JSON fora do formato.
pub async fn summary_for_model<C: ConnectionTrait>(
    db: &C,
    model: &plugins::Model,
) -> AppResult<PluginSummary> {
    let counts = install_counts_for(db, &[model.id]).await?;
    let device_name = match model.device_id {
        Some(device_id) => devices::Entity::find_by_id(device_id)
            .one(db)
            .await?
            .map(|device| device.name),
        None => None,
    };
    summary_with_context(
        model,
        counts.get(&model.id).copied().unwrap_or(0),
        device_name,
    )
}

/// # Errors
///
/// Plugin inexistente ou JSON fora do formato.
pub async fn detail<C: ConnectionTrait>(db: &C, id: i64) -> AppResult<PluginDetail> {
    let model = find(db, id).await?;
    Ok(PluginDetail {
        summary: summary_for_model(db, &model).await?,
        package: package_of(&model)?,
        review: review_of(&model),
    })
}

/// # Errors
///
/// Plugin inexistente.
pub async fn find<C: ConnectionTrait>(db: &C, id: i64) -> AppResult<plugins::Model> {
    plugins::Entity::find_by_id(id)
        .one(db)
        .await?
        .ok_or_else(|| AppError::not_found("Plugin não encontrado."))
}

/// Grava os embutidos que faltam e atualiza os que mudaram de código.
/// Idempotente e barato: uma consulta quando está tudo em dia.
///
/// # Errors
///
/// Erro do banco.
pub async fn ensure_builtins<C: ConnectionTrait>(db: &C) -> AppResult<()> {
    let existing = plugins::Entity::find()
        .filter(plugins::Column::Source.eq(source::BUILTIN))
        .all(db)
        .await?;
    let packages = builtin::cached();
    // Embutido que saiu do binário (renomeado ou aposentado) sai do catálogo.
    // As execuções ficam (FK `SET NULL`); as instalações vão junto.
    let retired: Vec<i64> = existing
        .iter()
        .filter(|model| {
            !packages
                .iter()
                .any(|(package, _)| package.manifest.slug == model.slug)
        })
        .map(|model| model.id)
        .collect();
    if !retired.is_empty() {
        plugins::Entity::delete_many()
            .filter(plugins::Column::Id.is_in(retired))
            .exec(db)
            .await?;
    }
    for (package, checksum) in packages {
        let current = existing
            .iter()
            .find(|model| model.slug == package.manifest.slug);
        match current {
            Some(model) if model.checksum == *checksum => {}
            // Nova versão do embutido: o código muda, o estado (ligado ou
            // não) é do operador.
            Some(model) => {
                let mut active = fill(model.clone().into(), package)?;
                active.review = Set(Some(static_review(package)?));
                active.update(db).await?;
            }
            // Nasce desligado; liga ao cadastrar um equipamento compatível
            // ([`activate_for_device`]) ou à mão.
            None => {
                let mut active = fill(<plugins::ActiveModel as Default>::default(), package)?;
                active.scope = Set(scope::MODEL.to_owned());
                active.source = Set(source::BUILTIN.to_owned());
                active.status = Set(status::DISABLED.to_owned());
                active.auto_enable = Set(true);
                active.review = Set(Some(static_review(package)?));
                active.last_test_ok = Set(Some(true));
                active.last_test_at = Set(Some(chrono::Utc::now().into()));
                active.insert(db).await?;
            }
        }
    }
    Ok(())
}

fn static_review(package: &PluginPackage) -> AppResult<Value> {
    serde_json::to_value(review::build_report(
        package,
        Err("revisão por IA não executada".into()),
    ))
    .map_err(internal)
}

/// Copia os campos do pacote para a linha.
fn fill(
    mut active: plugins::ActiveModel,
    package: &PluginPackage,
) -> AppResult<plugins::ActiveModel> {
    active.slug = Set(package.manifest.slug.clone());
    active.name = Set(package.manifest.name.clone());
    active.version = Set(package.manifest.version.clone());
    active.description = Set(package.manifest.description.clone());
    active.manifest = Set(serde_json::to_value(&package.manifest).map_err(internal)?);
    active.script = Set(package.script.clone());
    active.usage = Set(package.usage.clone());
    active.compatibility = Set(serde_json::to_value(&package.compatibility).map_err(internal)?);
    active.tests = Set(serde_json::to_value(&package.tests).map_err(internal)?);
    active.checksum = Set(package.checksum());
    Ok(active)
}

/// O mínimo para gravar: manifesto válido e script dentro do teto. Uso,
/// testes e o resto aparecem no relatório de teste — um rascunho da IA pode
/// ser salvo incompleto, só não pode ser promovido assim.
fn validate_for_save(package: &PluginPackage) -> AppResult<()> {
    let problems = manifest::validate(&package.manifest);
    if !problems.is_empty() {
        return Err(AppError::validation(format!(
            "Manifesto inválido: {}",
            problems.join("; ")
        )));
    }
    if package.script.len() > MAX_SCRIPT_BYTES {
        return Err(AppError::validation("O script passa do tamanho máximo."));
    }
    if package.format != package::FORMAT_VERSION {
        return Err(AppError::validation(format!(
            "Formato de pacote {} desconhecido.",
            package.format
        )));
    }
    Ok(())
}

async fn ensure_unique<C: ConnectionTrait>(
    db: &C,
    package: &PluginPackage,
    device_id: Option<i64>,
    except: Option<i64>,
) -> AppResult<()> {
    let mut query = plugins::Entity::find()
        .filter(plugins::Column::Slug.eq(package.manifest.slug.clone()))
        .filter(plugins::Column::Version.eq(package.manifest.version.clone()));
    query = match device_id {
        Some(device_id) => query.filter(plugins::Column::DeviceId.eq(device_id)),
        None => query.filter(plugins::Column::DeviceId.is_null()),
    };
    if let Some(id) = except {
        query = query.filter(plugins::Column::Id.ne(id));
    }
    if query.one(db).await?.is_some() {
        return Err(AppError::conflict(format!(
            "Já existe o plugin `{}` na versão {}. Aumente a versão ou edite o existente.",
            package.manifest.slug, package.manifest.version
        )));
    }
    Ok(())
}

async fn ensure_device<C: ConnectionTrait>(db: &C, device_id: Option<i64>) -> AppResult<()> {
    if let Some(device_id) = device_id {
        if devices::Entity::find_by_id(device_id)
            .one(db)
            .await?
            .is_none()
        {
            return Err(AppError::not_found("Dispositivo não encontrado."));
        }
    }
    Ok(())
}

/// Cria um plugin próprio (tela ou IA). Nasce `draft`.
///
/// # Errors
///
/// Manifesto inválido, conflito de versão ou dispositivo inexistente.
pub async fn create<C: ConnectionTrait>(
    db: &C,
    package: &PluginPackage,
    device_id: Option<i64>,
    origin: &str,
) -> AppResult<plugins::Model> {
    validate_for_save(package)?;
    ensure_device(db, device_id).await?;
    ensure_unique(db, package, device_id, None).await?;
    let mut active = fill(<plugins::ActiveModel as Default>::default(), package)?;
    active.scope = Set(scope_of(device_id).to_owned());
    active.device_id = Set(device_id);
    active.source = Set(origin.to_owned());
    active.status = Set(status::DRAFT.to_owned());
    active.review = Set(Some(static_review(package)?));
    let created = active.insert(db).await?;
    // Exclusivo de um equipamento só existe para ele: já nasce instalado.
    if let Some(device_id) = device_id {
        record_install(db, device_id, created.id, None).await?;
    }
    Ok(created)
}

const fn scope_of(device_id: Option<i64>) -> &'static str {
    if device_id.is_some() {
        scope::DEVICE
    } else {
        scope::MODEL
    }
}

/// Importa um pacote de fora: quarentena e revisão completa (estática + IA).
///
/// # Errors
///
/// Manifesto inválido, conflito de versão ou dispositivo inexistente.
pub async fn import(
    ctx: &AppContext,
    package: &PluginPackage,
    device_id: Option<i64>,
) -> AppResult<plugins::Model> {
    import_with(&ctx.db, package, device_id, full_review(ctx, package)).await
}

/// [`import`] com a revisão informada — aguardada só depois das checagens,
/// como na importação.
///
/// # Errors
///
/// Os mesmos de [`import`].
pub async fn import_with<C: ConnectionTrait>(
    db: &C,
    package: &PluginPackage,
    device_id: Option<i64>,
    review: impl std::future::Future<Output = ReviewReport>,
) -> AppResult<plugins::Model> {
    validate_for_save(package)?;
    ensure_device(db, device_id).await?;
    ensure_unique(db, package, device_id, None).await?;
    let report = review.await;
    let mut active = fill(<plugins::ActiveModel as Default>::default(), package)?;
    active.scope = Set(scope_of(device_id).to_owned());
    active.device_id = Set(device_id);
    active.source = Set(source::IMPORTED.to_owned());
    active.status = Set(status::QUARANTINE.to_owned());
    active.review = Set(Some(serde_json::to_value(&report).map_err(internal)?));
    Ok(active.insert(db).await?)
}

async fn full_review(ctx: &AppContext, package: &PluginPackage) -> ReviewReport {
    let findings = review::static_scan::scan(package);
    let ai = ai_review::review(ctx, package, &findings).await;
    review::build_report_with_findings(package, findings, ai)
}

/// Refaz a revisão completa (depois de configurar a IA, por exemplo).
///
/// # Errors
///
/// Plugin inexistente.
pub async fn review_again(ctx: &AppContext, id: i64) -> AppResult<plugins::Model> {
    let db = &ctx.db;
    let model = find(db, id).await?;
    let report = full_review(ctx, &package_of(&model)?).await;
    let mut active: plugins::ActiveModel = model.into();
    active.review = Set(Some(serde_json::to_value(&report).map_err(internal)?));
    Ok(active.update(db).await?)
}

/// Tira da quarentena, com a decisão do operador.
///
/// # Errors
///
/// Fora da quarentena, revisão de outro código, risco crítico, ou risco alto
/// (ou sem IA) sem a declaração de revisão.
pub async fn accept_review<C: ConnectionTrait>(
    db: &C,
    id: i64,
    acknowledge_risk: bool,
) -> AppResult<plugins::Model> {
    let model = find(db, id).await?;
    if model.status != status::QUARANTINE {
        return Err(AppError::business_rule("O plugin não está em quarentena."));
    }
    let report = review_of(&model)
        .ok_or_else(|| AppError::business_rule("Rode a revisão de segurança antes."))?;
    if report.checksum != model.checksum {
        return Err(AppError::business_rule(
            "O código mudou depois da revisão. Revise de novo.",
        ));
    }
    if report.blocks() {
        return Err(AppError::business_rule(
            "Risco crítico: a instalação está bloqueada. Edite o plugin para remover o problema e revise de novo.",
        ));
    }
    if report.needs_acknowledgement() && !acknowledge_risk {
        return Err(AppError::business_rule(
            "Marque que você revisou os riscos apontados para instalar este plugin.",
        ));
    }
    let mut active: plugins::ActiveModel = model.into();
    active.status = Set(status::DRAFT.to_owned());
    Ok(active.update(db).await?)
}

/// Substitui o pacote de um plugin.
///
/// # Errors
///
/// Embutido (duplique antes), manifesto inválido ou conflito de versão.
pub async fn update<C: ConnectionTrait>(
    db: &C,
    id: i64,
    package: &PluginPackage,
) -> AppResult<plugins::Model> {
    let model = find(db, id).await?;
    if model.source == source::BUILTIN {
        return Err(AppError::business_rule(
            "Plugins embutidos não são editados. Duplique-o para personalizar.",
        ));
    }
    validate_for_save(package)?;
    ensure_unique(db, package, model.device_id, Some(model.id)).await?;
    let code_changed = model.checksum != package.checksum();
    let imported = model.source == source::IMPORTED;
    let previous_status = model.status.clone();
    let mut active = fill(model.into(), package)?;
    if code_changed {
        active.last_test_at = Set(None);
        active.last_test_ok = Set(None);
        if imported {
            // Código de fora editado volta para a quarentena: a revisão
            // anterior não vale para o código novo.
            let mut report = review::build_report(
                package,
                Err("revisão pendente — rode \"Revisar\" para a análise por IA".into()),
            );
            report.ai = None;
            active.review = Set(Some(serde_json::to_value(&report).map_err(internal)?));
            active.status = Set(status::QUARANTINE.to_owned());
        } else {
            active.review = Set(Some(static_review(package)?));
            if previous_status != status::DISABLED {
                active.status = Set(status::DRAFT.to_owned());
            }
        }
    }
    Ok(active.update(db).await?)
}

/// # Errors
///
/// Embutido ou inexistente.
pub async fn delete<C: ConnectionTrait>(db: &C, id: i64) -> AppResult<plugins::Model> {
    let model = find(db, id).await?;
    if model.source == source::BUILTIN {
        return Err(AppError::business_rule(
            "Plugins embutidos não podem ser excluídos; desative-o se não quiser usá-lo.",
        ));
    }
    plugins::Entity::delete_by_id(id).exec(db).await?;
    Ok(model)
}

/// Roda os testes unitários e registra o resultado.
///
/// # Errors
///
/// Plugin inexistente ou erro do banco.
pub async fn run_tests<C: ConnectionTrait>(
    db: &C,
    id: i64,
) -> AppResult<(plugins::Model, TestReport)> {
    let model = find(db, id).await?;
    let package = package_of(&model)?;
    let library = super::runs::load_library(db, &package.manifest.uses).await?;
    let report = testing::run_unit_tests_with(&package, &library).await;
    let tested = record_test(db, &model, report.passed, chrono::Utc::now()).await?;
    Ok((tested, report))
}

/// Grava o resultado dos testes só se o plugin ainda for o que foi testado:
/// editado ou reimportado enquanto eles rodavam, o código novo não herda a
/// aprovação do antigo.
async fn record_test<C: ConnectionTrait>(
    db: &C,
    model: &plugins::Model,
    passed: bool,
    now: chrono::DateTime<chrono::Utc>,
) -> AppResult<plugins::Model> {
    let next = match (model.status.as_str(), passed) {
        (status::DRAFT, true) => status::TESTED,
        (status::TESTED, false) => status::DRAFT,
        (current, _) => current,
    };
    let saved = plugins::Entity::update_many()
        .col_expr(
            plugins::Column::LastTestAt,
            Expr::value(chrono::DateTime::<chrono::FixedOffset>::from(now)),
        )
        .col_expr(plugins::Column::LastTestOk, Expr::value(passed))
        .col_expr(plugins::Column::Status, Expr::value(next))
        .col_expr(
            plugins::Column::UpdatedAt,
            Expr::value(chrono::DateTime::<chrono::FixedOffset>::from(now)),
        )
        .filter(plugins::Column::Id.eq(model.id))
        .filter(plugins::Column::Checksum.eq(&model.checksum))
        .filter(plugins::Column::Status.eq(&model.status))
        .exec(db)
        .await?;
    if saved.rows_affected == 0 {
        return Err(AppError::conflict(
            "O plugin mudou enquanto os testes rodavam. Rode os testes de novo.",
        ));
    }
    find(db, model.id).await
}

/// A prévia do editor: roda os testes unitários de um pacote **sem gravar
/// nada** — nem o plugin, nem o resultado, nem o status. As saídas dos testes
/// alimentam a tela simulada; as sugestões de usabilidade vêm junto.
///
/// # Errors
///
/// Plugin citado em `uses` que não está instalado.
pub async fn preview<C: ConnectionTrait>(
    db: &C,
    package: &PluginPackage,
) -> AppResult<PluginPreview> {
    let library = super::runs::load_library(db, &package.manifest.uses).await?;
    Ok(PluginPreview {
        report: testing::run_unit_tests_with(package, &library).await,
        list: package.manifest.item_list(),
        fleet_list: package
            .manifest
            .fleet
            .as_ref()
            .and_then(manifest::FleetSpec::item_list),
    })
}

/// `tested` → `active`.
///
/// # Errors
///
/// Testes não aprovados ou revisão bloqueante.
pub async fn promote<C: ConnectionTrait>(db: &C, id: i64) -> AppResult<plugins::Model> {
    let model = find(db, id).await?;
    if model.status != status::TESTED || model.last_test_ok != Some(true) {
        return Err(AppError::business_rule(
            "Só um plugin com os testes aprovados pode ser ativado. Rode os testes antes.",
        ));
    }
    if review_of(&model).is_some_and(|report| report.blocks()) {
        return Err(AppError::business_rule(
            "A revisão de segurança aponta risco crítico.",
        ));
    }
    let mut active: plugins::ActiveModel = model.into();
    active.status = Set(status::ACTIVE.to_owned());
    Ok(active.update(db).await?)
}

/// Liga ou desliga. Religar volta para `tested`/`draft` conforme os testes.
///
/// # Errors
///
/// Plugin inexistente.
pub async fn set_enabled<C: ConnectionTrait>(
    db: &C,
    id: i64,
    enabled: bool,
) -> AppResult<plugins::Model> {
    let model = find(db, id).await?;
    if model.status == status::QUARANTINE {
        return Err(AppError::business_rule(
            "O plugin está em quarentena: aceite a revisão de segurança antes de alterar o estado.",
        ));
    }
    let next = match (enabled, model.source.as_str(), model.last_test_ok) {
        (false, ..) => status::DISABLED,
        (true, source::BUILTIN, _) => status::ACTIVE,
        (true, _, Some(true)) => status::TESTED,
        (true, _, _) => status::DRAFT,
    };
    if enabled && model.status != status::DISABLED {
        return Ok(model);
    }
    let mut active: plugins::ActiveModel = model.into();
    active.status = Set(next.to_owned());
    if !enabled {
        // Desligado pelo operador: não volta sozinho no próximo cadastro.
        active.auto_enable = Set(false);
    }
    Ok(active.update(db).await?)
}

/// Liga os plugins desligados que ainda podem ligar sozinhos e que dizem,
/// pelo sistema, ser para este equipamento recém-cadastrado (ou alterado).
/// Devolve os nomes ligados.
///
/// # Errors
///
/// Erro do banco.
pub async fn activate_for_device<C: ConnectionTrait>(
    db: &C,
    device: &devices::Model,
) -> AppResult<Vec<String>> {
    ensure_builtins(db).await?;
    let facts = DeviceFacts::from_device(device);
    let dormant = plugins::Entity::find()
        .filter(plugins::Column::Status.eq(status::DISABLED))
        .filter(plugins::Column::AutoEnable.eq(true))
        .filter(plugins::Column::DeviceId.is_null())
        .all(db)
        .await?;
    let mut activated = Vec::new();
    for model in dormant {
        let package = package_of(&model)?;
        if compat::fits_platform(&package.manifest, &package.compatibility, &facts) {
            let name = model.name.clone();
            set_enabled(db, model.id, true).await?;
            activated.push(name);
        }
    }
    Ok(activated)
}

/// Copia um plugin (embutido, geralmente) como próprio, para editar.
///
/// # Errors
///
/// Plugin inexistente.
pub async fn duplicate<C: ConnectionTrait>(
    db: &C,
    id: i64,
    device_id: Option<i64>,
) -> AppResult<plugins::Model> {
    let model = find(db, id).await?;
    if model.status == status::QUARANTINE {
        return Err(AppError::business_rule(
            "O plugin está em quarentena: aceite a revisão de segurança antes de duplicá-lo.",
        ));
    }
    let mut package = package_of(&model)?;
    let base = format!("{}-custom", model.slug.trim_end_matches("-custom"));
    let taken: HashSet<String> = plugins::Entity::find()
        .select_only()
        .column(plugins::Column::Slug)
        .into_tuple::<String>()
        .all(db)
        .await?
        .into_iter()
        .collect();
    package.manifest.slug = (1..)
        .map(|n| {
            if n == 1 {
                base.clone()
            } else {
                format!("{base}-{n}")
            }
        })
        .find(|slug| slug.len() <= 64 && !taken.contains(slug))
        .unwrap_or(base);
    package.manifest.name = format!("{} (cópia)", package.manifest.name);
    create(db, &package, device_id.or(model.device_id), source::USER).await
}

/// Todos os plugins, ordenados por nome.
///
/// # Errors
///
/// Erro do banco.
pub async fn list<C: ConnectionTrait>(db: &C) -> AppResult<Vec<PluginSummary>> {
    ensure_builtins(db).await?;
    let rows = plugins::Entity::find()
        .order_by_asc(plugins::Column::Name)
        .all(db)
        .await?;
    let ids: Vec<i64> = rows.iter().map(|row| row.id).collect();
    let counts = install_counts_for(db, &ids).await?;
    let device_names = exclusive_device_names(db, &rows).await?;
    rows.iter()
        .map(|model| {
            let count = counts.get(&model.id).copied().unwrap_or(0);
            let device_name = model
                .device_id
                .and_then(|id| device_names.get(&id).cloned());
            summary_with_context(model, count, device_name)
        })
        .collect()
}

/// Dispositivos instalados e disponíveis para qualquer plugin (geral/multi-dispositivo
/// ou individual/por dispositivo), permitindo instalar e gerenciar a partir da
/// Central de Plugins.
///
/// # Errors
///
/// Plugin inexistente ou erro do banco.
pub async fn plugin_devices<C: ConnectionTrait>(
    db: &C,
    plugin_id: i64,
) -> AppResult<PluginDevicesView> {
    let model = find(db, plugin_id).await?;
    let package = package_of(&model)?;
    let installs: HashMap<i64, String> = device_plugin_installs::Entity::find()
        .filter(device_plugin_installs::Column::PluginId.eq(model.id))
        .all(db)
        .await?
        .into_iter()
        .map(|install| (install.device_id, install.created_at.to_rfc3339()))
        .collect();

    let candidates_query = match model.device_id {
        Some(owner_id) => devices::Entity::find().filter(devices::Column::Id.eq(owner_id)),
        None => devices::Entity::find().filter(devices::Column::IpAddress.is_not_null()),
    };
    let all_devices = candidates_query
        .order_by_asc(devices::Column::Name)
        .all(db)
        .await?;

    let mut installed = Vec::new();
    let mut available = Vec::new();
    let mut exclusive_name = None;

    for device in all_devices {
        if model.device_id.is_none()
            && netmonitor_core::devices::system_device::is_protected(&device)
        {
            continue;
        }
        if model.device_id == Some(device.id) {
            exclusive_name = Some(device.name.clone());
        }
        let facts = DeviceFacts::from_device(&device);
        let verdict = if model.device_id == Some(device.id) {
            compat::Verdict {
                level: compat::Compat::Validated,
                reasons: vec!["exclusivo deste equipamento".to_owned()],
            }
        } else {
            compat::evaluate(&package.manifest, &package.compatibility, &facts)
        };
        let installed_at = installs.get(&device.id).cloned();
        let is_installed = installed_at.is_some();
        let missing_access = if is_installed {
            credentials::access_gap(db, device.id, &package.manifest.transports)
                .await?
                .map(credentials::AccessGap::kind)
        } else {
            None
        };
        let target = PluginDeviceTarget {
            device_id: device.id,
            name: device.name,
            ip: device.ip_address,
            platform: facts.platform,
            firmware: facts.firmware,
            compat: verdict.level,
            reasons: verdict.reasons,
            installed: is_installed,
            installed_at,
            credentials_ready: missing_access.is_none(),
            missing_access,
        };
        if is_installed {
            installed.push(target);
        } else {
            available.push(target);
        }
    }

    installed.sort_by_key(|a| a.name.to_lowercase());
    available.sort_by(|a, b| {
        b.compat
            .cmp(&a.compat)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });

    let installed_count = u32::try_from(installed.len()).unwrap_or(u32::MAX);
    Ok(PluginDevicesView {
        plugin: summary_with_context(&model, installed_count, exclusive_name)?,
        installed,
        available,
    })
}

/// Os plugins que se aplicam a um equipamento: os de modelo (fora os
/// desativados) e os exclusivos dele, do mais para o menos compatível.
///
/// # Errors
///
/// Erro do banco.
pub async fn for_device<C: ConnectionTrait>(
    db: &C,
    device: &devices::Model,
) -> AppResult<Vec<DevicePluginItem>> {
    ensure_builtins(db).await?;
    let facts = DeviceFacts::from_device(device);
    let rows = plugins::Entity::find()
        .filter(
            sea_orm::Condition::any()
                .add(plugins::Column::DeviceId.is_null())
                .add(plugins::Column::DeviceId.eq(device.id)),
        )
        .order_by_asc(plugins::Column::Name)
        .all(db)
        .await?;
    let installs: HashMap<i64, String> = device_plugin_installs::Entity::find()
        .filter(device_plugin_installs::Column::DeviceId.eq(device.id))
        .all(db)
        .await?
        .into_iter()
        .map(|install| (install.plugin_id, install.created_at.to_rfc3339()))
        .collect();
    let plugin_ids: Vec<i64> = rows.iter().map(|row| row.id).collect();
    let counts = install_counts_for(db, &plugin_ids).await?;
    let mut items = Vec::with_capacity(rows.len());
    for model in &rows {
        let package = package_of(model)?;
        let verdict = if model.device_id == Some(device.id) {
            compat::Verdict {
                level: compat::Compat::Validated,
                reasons: vec!["exclusivo deste equipamento".to_owned()],
            }
        } else {
            compat::evaluate(&package.manifest, &package.compatibility, &facts)
        };
        // Desligado só aparece onde serviria ("Ativar e instalar").
        if model.status == status::DISABLED && verdict.level == compat::Compat::Incompatible {
            continue;
        }
        let installed_count = counts.get(&model.id).copied().unwrap_or(0);
        let exclusive_name = (model.device_id == Some(device.id)).then(|| device.name.clone());
        items.push(DevicePluginItem {
            plugin: summary_with_context(model, installed_count, exclusive_name)?,
            compat: verdict.level,
            reasons: verdict.reasons,
            installed: installs.contains_key(&model.id),
            installed_at: installs.get(&model.id).cloned(),
            device_settings: if installs.contains_key(&model.id) {
                super::settings::view(db, model, super::settings::Scope::Device(device.id)).await?
            } else {
                None
            },
        });
    }
    items.sort_by_key(|item| std::cmp::Reverse(item.compat));
    Ok(items)
}

async fn record_install<C: ConnectionTrait>(
    db: &C,
    device_id: i64,
    plugin_id: i64,
    user_id: Option<i64>,
) -> AppResult<()> {
    let exists = device_plugin_installs::Entity::find()
        .filter(device_plugin_installs::Column::DeviceId.eq(device_id))
        .filter(device_plugin_installs::Column::PluginId.eq(plugin_id))
        .one(db)
        .await?
        .is_some();
    if !exists {
        device_plugin_installs::ActiveModel {
            device_id: Set(device_id),
            plugin_id: Set(plugin_id),
            user_id: Set(user_id),
            ..Default::default()
        }
        .insert(db)
        .await?;
    }
    Ok(())
}

/// Se o plugin está instalado no equipamento.
///
/// # Errors
///
/// Erro do banco.
pub async fn is_installed<C: ConnectionTrait>(
    db: &C,
    device_id: i64,
    plugin_id: i64,
) -> AppResult<bool> {
    Ok(device_plugin_installs::Entity::find()
        .filter(device_plugin_installs::Column::DeviceId.eq(device_id))
        .filter(device_plugin_installs::Column::PluginId.eq(plugin_id))
        .one(db)
        .await?
        .is_some())
}

/// Os plugins **ativos** instalados em cada equipamento — `(device_id,
/// plugin)`, só dos equipamentos de `device_ids` quando há lista. É a base do
/// que a topologia oferece no nó e do que o teste de enlace pode usar.
///
/// # Errors
///
/// Erro do banco.
pub async fn installed_active<C: ConnectionTrait>(
    db: &C,
    device_ids: Option<&[i64]>,
) -> AppResult<Vec<(i64, plugins::Model)>> {
    let mut installs = device_plugin_installs::Entity::find();
    if let Some(ids) = device_ids {
        installs = installs.filter(device_plugin_installs::Column::DeviceId.is_in(ids.to_vec()));
    }
    let installs = installs.all(db).await?;
    if installs.is_empty() {
        return Ok(Vec::new());
    }
    let plugin_ids: HashSet<i64> = installs.iter().map(|install| install.plugin_id).collect();
    let active: HashMap<i64, plugins::Model> = plugins::Entity::find()
        .filter(plugins::Column::Id.is_in(plugin_ids))
        .filter(plugins::Column::Status.eq(status::ACTIVE))
        .all(db)
        .await?
        .into_iter()
        .map(|plugin| (plugin.id, plugin))
        .collect();
    let mut found: Vec<(i64, plugins::Model)> = installs
        .into_iter()
        .filter_map(|install| {
            active
                .get(&install.plugin_id)
                // Exclusivo de outro equipamento não vale aqui (instalação
                // antiga, de antes de o plugin virar exclusivo).
                .filter(|plugin| plugin.device_id.is_none_or(|id| id == install.device_id))
                .map(|plugin| (install.device_id, plugin.clone()))
        })
        .collect();
    found.sort_by(|(a_device, a), (b_device, b)| {
        a_device.cmp(b_device).then_with(|| a.name.cmp(&b.name))
    });
    Ok(found)
}

/// Instalar deixa o plugin ativo: o que já está ativo e o embutido desligado
/// (que [`install`] liga). Um próprio desligado religa como rascunho ou
/// testado — ainda não roda sozinho.
#[must_use]
pub fn active_once_installed(model: &plugins::Model) -> bool {
    model.status == status::ACTIVE
        || (model.status == status::DISABLED && model.source == source::BUILTIN)
}

/// Instala o plugin no equipamento — dá a ele uma aba. Não acessa o
/// equipamento; é a escolha do operador. Idempotente.
///
/// # Errors
///
/// Plugin em quarentena ou desativado, exclusivo de outro equipamento ou
/// incompatível (com o porquê).
pub async fn install<C: ConnectionTrait>(
    db: &C,
    device: &devices::Model,
    plugin_id: i64,
    user_id: Option<i64>,
) -> AppResult<plugins::Model> {
    let model = find(db, plugin_id).await?;
    if model.status == status::QUARANTINE {
        return Err(AppError::business_rule(
            "O plugin está em quarentena: aceite a revisão de segurança antes de instalá-lo.",
        ));
    }
    if model.device_id.is_some_and(|owner| owner != device.id) {
        return Err(AppError::business_rule(
            "Este plugin é exclusivo de outro equipamento.",
        ));
    }
    if model.device_id.is_none() {
        let package = package_of(&model)?;
        let verdict = compat::evaluate(
            &package.manifest,
            &package.compatibility,
            &DeviceFacts::from_device(device),
        );
        if verdict.level == compat::Compat::Incompatible {
            return Err(AppError::business_rule(format!(
                "Plugin incompatível com este equipamento: {}.",
                verdict.reasons.join("; ")
            )));
        }
    }
    // "Ativar e instalar": instalar um plugin desligado é a decisão de usá-lo.
    let model = if model.status == status::DISABLED {
        set_enabled(db, model.id, true).await?
    } else {
        model
    };
    enable_dependencies(db, &model).await?;
    record_install(db, device.id, model.id, user_id).await?;
    Ok(model)
}

/// Liga os plugins de que este depende (`uses`). O `device.use_plugin` só
/// enxerga dependência **ativa**: instalar o "teste de enlace" do OpenWrt sem
/// ligar o "pacotes" deixava o preparo falhando na hora de instalar o iperf3.
/// Dependência em quarentena não é ligada à força — a revisão continua
/// obrigatória, e o erro do `use_plugin` explica o que falta.
async fn enable_dependencies<C: ConnectionTrait>(db: &C, model: &plugins::Model) -> AppResult<()> {
    let package = package_of(model)?;
    for slug in &package.manifest.uses {
        let dependency = plugins::Entity::find()
            .filter(plugins::Column::Slug.eq(slug.clone()))
            .filter(plugins::Column::DeviceId.is_null())
            .order_by_desc(plugins::Column::Id)
            .one(db)
            .await?;
        if let Some(dependency) = dependency {
            if dependency.status == status::DISABLED {
                set_enabled(db, dependency.id, true).await?;
            }
        }
    }
    Ok(())
}

/// Tira a aba do plugin do equipamento. O histórico de execuções fica.
///
/// # Errors
///
/// Plugin inexistente ou erro do banco.
pub async fn uninstall<C: ConnectionTrait>(
    db: &C,
    device_id: i64,
    plugin_id: i64,
) -> AppResult<plugins::Model> {
    let model = find(db, plugin_id).await?;
    device_plugin_installs::Entity::delete_many()
        .filter(device_plugin_installs::Column::DeviceId.eq(device_id))
        .filter(device_plugin_installs::Column::PluginId.eq(plugin_id))
        .exec(db)
        .await?;
    Ok(model)
}

/// Grava o resultado de uma validação funcional na lista de compatibilidade,
/// substituindo a entrada anterior do mesmo sistema/modelo/firmware.
///
/// # Errors
///
/// Plugin inexistente ou erro do banco.
pub async fn record_compatibility<C: ConnectionTrait>(
    db: &C,
    id: i64,
    entry: CompatEntry,
) -> AppResult<plugins::Model> {
    let model = find(db, id).await?;
    let mut list: Vec<CompatEntry> =
        serde_json::from_value(model.compatibility.clone()).unwrap_or_default();
    let same = |a: &Option<String>, b: &Option<String>| {
        a.as_deref().map(str::to_lowercase) == b.as_deref().map(str::to_lowercase)
    };
    list.retain(|existing| {
        !(same(&existing.platform, &entry.platform)
            && same(&existing.model, &entry.model)
            && same(&existing.firmware, &entry.firmware))
    });
    list.push(entry);
    let mut active: plugins::ActiveModel = model.into();
    active.compatibility = Set(serde_json::to_value(&list).map_err(internal)?);
    Ok(active.update(db).await?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::migrations::{MigratorTrait, TestMigrator as Migrator};
    use sea_orm::{Database, DatabaseConnection};
    use serde_json::json;

    async fn db() -> DatabaseConnection {
        let mut options = sea_orm::ConnectOptions::new("sqlite::memory:".to_owned());
        options.max_connections(1).min_connections(1);
        let db = Database::connect(options).await.expect("banco");
        Migrator::up(&db, None).await.expect("migrations");
        db
    }

    fn package(version: &str, script: &str) -> PluginPackage {
        serde_json::from_value(json!({
            "manifest": {
                "slug": "meu-plugin", "name": "Meu plugin", "version": version,
                "transports": ["ssh"],
                "actions": [ { "id": "detect", "title": "Detectar", "effect": "read", "output": "kv" } ]
            },
            "script": script,
            "usage": "## Detectar",
            "tests": {
                "unit": [ { "action": "detect", "fixtures": [ { "ssh": "uname -r", "stdout": "6.1\n" } ],
                            "expect": { "firmware": "6.1" } } ],
                "functional": [ { "action": "detect", "expectKeys": ["firmware"] } ]
            }
        }))
        .unwrap()
    }

    const SCRIPT: &str =
        "fn detect(device, params) { #{ firmware: trimmed(device.run(\"uname -r\")) } }";

    #[tokio::test]
    async fn embutidos_sao_semeados_uma_vez() {
        let db = db().await;
        ensure_builtins(&db).await.unwrap();
        ensure_builtins(&db).await.unwrap();
        let all = list(&db).await.unwrap();
        assert_eq!(all.len(), builtin::packages().len());
        assert!(
            all.iter()
                .all(|p| p.status == status::DISABLED && p.source == source::BUILTIN),
            "embutido nasce desligado"
        );
        assert!(
            delete(&db, all[0].id).await.is_err(),
            "embutido não é excluído"
        );
    }

    #[tokio::test]
    async fn ciclo_draft_testado_ativo() {
        let db = db().await;
        let created = create(&db, &package("1.0.0", SCRIPT), None, source::USER)
            .await
            .unwrap();
        assert_eq!(created.status, status::DRAFT);
        assert!(
            promote(&db, created.id).await.is_err(),
            "sem teste não ativa"
        );
        let (tested, report) = run_tests(&db, created.id).await.unwrap();
        assert!(report.passed, "{report:?}");
        assert_eq!(tested.status, status::TESTED);
        assert_eq!(
            promote(&db, created.id).await.unwrap().status,
            status::ACTIVE
        );

        // Editar o código zera os testes e volta para rascunho.
        let edited = update(
            &db,
            created.id,
            &package("1.0.0", &format!("{SCRIPT}\n// v2")),
        )
        .await
        .unwrap();
        assert_eq!(edited.status, status::DRAFT);
        assert_eq!(edited.last_test_ok, None);
    }

    #[tokio::test]
    async fn versao_repetida_e_conflito() {
        let db = db().await;
        create(&db, &package("1.0.0", SCRIPT), None, source::USER)
            .await
            .unwrap();
        let error = create(&db, &package("1.0.0", SCRIPT), None, source::USER)
            .await
            .unwrap_err();
        assert!(matches!(error, AppError::Conflict(_)));
        assert!(create(&db, &package("1.1.0", SCRIPT), None, source::USER)
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn importado_fica_em_quarentena_e_critico_nao_sai() {
        let db = db().await;
        let perigoso = package(
            "1.0.0",
            "fn detect(device, params) { device.run(\"sysupgrade -n /tmp/fw\"); #{} }",
        );
        let imported = import_with(&db, &perigoso, None, ia_desligada(&perigoso))
            .await
            .unwrap();
        assert_eq!(imported.status, status::QUARANTINE);
        let error = accept_review(&db, imported.id, true).await.unwrap_err();
        assert!(error.to_string().contains("crítico"));
    }

    #[tokio::test]
    async fn importado_limpo_sai_da_quarentena_com_declaracao() {
        let db = db().await;
        let limpo = package("1.0.0", SCRIPT);
        let imported = import_with(&db, &limpo, None, ia_desligada(&limpo))
            .await
            .unwrap();
        // IA desligada no teste: a revisão é só estática e pede declaração.
        assert!(accept_review(&db, imported.id, false).await.is_err());
        let accepted = accept_review(&db, imported.id, true).await.unwrap();
        assert_eq!(accepted.status, status::DRAFT);

        // Editar código importado devolve à quarentena.
        let edited = update(
            &db,
            imported.id,
            &package("1.0.0", &format!("{SCRIPT}\n// mudou")),
        )
        .await
        .unwrap();
        assert_eq!(edited.status, status::QUARANTINE);
    }

    /// A revisão com a IA desligada: só a estática.
    async fn ia_desligada(package: &PluginPackage) -> ReviewReport {
        review::build_report(
            package,
            Err("o Assistente IA está desligado; a revisão foi só estática".into()),
        )
    }

    async fn openwrt(db: &DatabaseConnection, firmware: &str) -> devices::Model {
        devices::ActiveModel {
            name: Set("Roteador".into()),
            r#type: Set("router".into()),
            status: Set("online".into()),
            ip_address: Set(Some("192.168.1.1".into())),
            operating_system: Set(Some("openwrt".into())),
            firmware_version: Set(Some(firmware.into())),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn instalar_da_aba_e_desinstalar_tira() {
        let db = db().await;
        ensure_builtins(&db).await.unwrap();
        let device = openwrt(&db, "24.10.0").await;
        let pacotes = list(&db)
            .await
            .unwrap()
            .into_iter()
            .find(|plugin| plugin.slug == "openwrt-packages")
            .expect("gerenciador de pacotes embutido");

        install(&db, &device, pacotes.id, None).await.unwrap();
        install(&db, &device, pacotes.id, None).await.unwrap();
        let item = for_device(&db, &device)
            .await
            .unwrap()
            .into_iter()
            .find(|item| item.plugin.id == pacotes.id)
            .unwrap();
        assert!(item.installed);
        assert!(item.plugin.list.is_some(), "o gerenciador tem tela própria");

        uninstall(&db, device.id, pacotes.id).await.unwrap();
        assert!(!is_installed(&db, device.id, pacotes.id).await.unwrap());
    }

    fn slug_status(all: &[PluginSummary], slug: &str) -> String {
        all.iter()
            .find(|plugin| plugin.slug == slug)
            .map(|plugin| plugin.status.clone())
            .unwrap()
    }

    #[tokio::test]
    async fn cadastro_compativel_liga_e_desligado_a_mao_fica_desligado() {
        let db = db().await;
        ensure_builtins(&db).await.unwrap();
        let device = openwrt(&db, "SNAPSHOT").await;
        let ligados = activate_for_device(&db, &device).await.unwrap();
        assert_eq!(ligados.len(), 5, "{ligados:?}");
        let all = list(&db).await.unwrap();
        assert_eq!(slug_status(&all, "openwrt-packages"), status::ACTIVE);
        assert_eq!(slug_status(&all, "openwrt-wifi"), status::ACTIVE);
        assert_eq!(slug_status(&all, "openwrt-dhcp"), status::ACTIVE);
        assert_eq!(slug_status(&all, "openwrt-link-test"), status::ACTIVE);
        // Os papéis de outro sistema não ligam num OpenWrt.
        assert_eq!(slug_status(&all, "mikrotik-routeros"), status::DISABLED);
        assert_eq!(slug_status(&all, "linux-link-test"), status::DISABLED);
        // O Linux genérico cita o OpenWrt entre os sistemas dele.
        assert_eq!(slug_status(&all, "linux-ssh-status"), status::ACTIVE);
        // Sem regra de sistema (serve a qualquer página web): só à mão.
        assert_eq!(slug_status(&all, "http-page-info"), status::DISABLED);

        let wifi = all
            .iter()
            .find(|plugin| plugin.slug == "openwrt-wifi")
            .unwrap();
        set_enabled(&db, wifi.id, false).await.unwrap();
        assert!(activate_for_device(&db, &device).await.unwrap().is_empty());
        assert_eq!(
            slug_status(&list(&db).await.unwrap(), "openwrt-wifi"),
            status::DISABLED
        );
    }

    #[tokio::test]
    async fn instalar_desligado_liga_e_catalogo_esconde_o_incompativel() {
        let db = db().await;
        ensure_builtins(&db).await.unwrap();
        let mut mikrotik = openwrt(&db, "7.15").await;
        mikrotik.operating_system = Some("routeros".into());
        let slugs: Vec<String> = for_device(&db, &mikrotik)
            .await
            .unwrap()
            .into_iter()
            .map(|item| item.plugin.slug)
            .collect();
        assert!(!slugs.contains(&"openwrt-packages".to_owned()), "{slugs:?}");
        assert!(slugs.contains(&"http-page-info".to_owned()), "{slugs:?}");

        let device = openwrt(&db, "24.10.0").await;
        let catalogo = for_device(&db, &device).await.unwrap();
        let pacotes = catalogo
            .iter()
            .find(|item| item.plugin.slug == "openwrt-packages")
            .expect("desligado e compatível aparece para ativar");
        assert_eq!(pacotes.plugin.status, status::DISABLED);
        let instalado = install(&db, &device, pacotes.plugin.id, None)
            .await
            .unwrap();
        assert_eq!(instalado.status, status::ACTIVE);
    }

    #[tokio::test]
    async fn instalar_liga_as_dependencias_do_plugin() {
        // Achado num OpenWrt 25.12 real: "Instalar agora" ligava só o teste de
        // enlace; o `use_plugin("openwrt-packages", …)` do preparo falhava
        // porque o "pacotes" (a dependência) continuava desligado.
        let db = db().await;
        ensure_builtins(&db).await.unwrap();
        let device = openwrt(&db, "25.12.5").await;
        let all = list(&db).await.unwrap();
        let by_slug = |slug: &str| all.iter().find(|p| p.slug == slug).unwrap().clone();
        let pacotes = by_slug("openwrt-packages");
        set_enabled(&db, pacotes.id, false).await.unwrap();
        let teste = by_slug("openwrt-link-test");

        install(&db, &device, teste.id, None).await.unwrap();

        let pacotes = find(&db, pacotes.id).await.unwrap();
        assert_eq!(
            pacotes.status,
            status::ACTIVE,
            "a dependência tem de ficar ativa"
        );
        let library = super::super::runs::load_library(&db, &["openwrt-packages".to_owned()])
            .await
            .unwrap();
        assert_eq!(library.len(), 1, "o use_plugin passa a enxergar o pacotes");
    }

    #[tokio::test]
    async fn incompativel_nao_instala() {
        let db = db().await;
        ensure_builtins(&db).await.unwrap();
        let mut device = openwrt(&db, "24.10.0").await;
        device.operating_system = Some("routeros".into());
        let pacotes = list(&db)
            .await
            .unwrap()
            .into_iter()
            .find(|plugin| plugin.slug == "openwrt-packages")
            .unwrap();
        let error = install(&db, &device, pacotes.id, None).await.unwrap_err();
        assert!(error.to_string().contains("incompatível"), "{error}");
    }

    #[tokio::test]
    async fn exclusivo_nasce_instalado() {
        let db = db().await;
        let device = openwrt(&db, "24.10.0").await;
        let created = create(
            &db,
            &package("1.0.0", SCRIPT),
            Some(device.id),
            source::USER,
        )
        .await
        .unwrap();
        assert!(is_installed(&db, device.id, created.id).await.unwrap());
    }

    #[tokio::test]
    async fn embutido_aposentado_sai_do_catalogo() {
        let db = db().await;
        let mut antigo = fill(
            <plugins::ActiveModel as Default>::default(),
            &package("1.0.0", SCRIPT),
        )
        .unwrap();
        antigo.slug = Set("openwrt-opkg".into());
        antigo.scope = Set(scope::MODEL.into());
        antigo.source = Set(source::BUILTIN.into());
        antigo.status = Set(status::ACTIVE.into());
        antigo.insert(&db).await.unwrap();
        ensure_builtins(&db).await.unwrap();
        assert!(list(&db)
            .await
            .unwrap()
            .iter()
            .all(|plugin| plugin.slug != "openwrt-opkg"));
    }

    #[tokio::test]
    async fn duplicar_embutido_gera_copia_editavel() {
        let db = db().await;
        ensure_builtins(&db).await.unwrap();
        let original = list(&db).await.unwrap().remove(0);
        let copy = duplicate(&db, original.id, None).await.unwrap();
        assert_eq!(copy.source, source::USER);
        assert!(copy.slug.ends_with("-custom"));
        assert_eq!(copy.status, status::DRAFT);
    }

    #[tokio::test]
    async fn quarentena_bloqueia_set_enabled_e_duplicar() {
        let db = db().await;
        let perigoso = package(
            "1.0.0",
            "fn detect(device, params) { device.run(\"sysupgrade -n /tmp/fw\"); #{} }",
        );
        let imported = import_with(&db, &perigoso, None, ia_desligada(&perigoso))
            .await
            .unwrap();
        assert_eq!(imported.status, status::QUARANTINE);

        let err_disable = set_enabled(&db, imported.id, false).await.unwrap_err();
        assert!(
            err_disable.to_string().contains("quarentena"),
            "{err_disable}"
        );
        let err_enable = set_enabled(&db, imported.id, true).await.unwrap_err();
        assert!(
            err_enable.to_string().contains("quarentena"),
            "{err_enable}"
        );
        let err_dup = duplicate(&db, imported.id, None).await.unwrap_err();
        assert!(err_dup.to_string().contains("quarentena"), "{err_dup}");

        assert_eq!(
            find(&db, imported.id).await.unwrap().status,
            status::QUARANTINE
        );
    }

    #[tokio::test]
    async fn plugin_devices_lista_instalados_e_disponiveis_para_plugin_individual_e_exclusivo() {
        let db = db().await;
        ensure_builtins(&db).await.unwrap();
        let owrt = openwrt(&db, "24.10.0").await;
        let mikrotik = devices::ActiveModel {
            name: Set("Core RB".into()),
            r#type: Set("router".into()),
            status: Set("online".into()),
            ip_address: Set(Some("192.168.1.2".into())),
            operating_system: Set(Some("routeros".into())),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();

        let all = list(&db).await.unwrap();
        let pacotes = all
            .iter()
            .find(|plugin| plugin.slug == "openwrt-packages")
            .unwrap();
        assert!(pacotes.auto_enable, "embutido nasce disponível");
        assert_eq!(pacotes.installed_count, 0);

        let before = plugin_devices(&db, pacotes.id).await.unwrap();
        assert!(before.installed.is_empty());
        assert_eq!(before.available.len(), 2);
        assert_eq!(before.available[0].device_id, owrt.id);
        assert_eq!(before.available[0].compat, compat::Compat::Likely);
        assert_eq!(before.available[1].device_id, mikrotik.id);
        assert_eq!(before.available[1].compat, compat::Compat::Incompatible);

        install(&db, &owrt, pacotes.id, None).await.unwrap();

        let after = plugin_devices(&db, pacotes.id).await.unwrap();
        assert_eq!(after.plugin.status, status::ACTIVE);
        assert_eq!(after.plugin.installed_count, 1);
        assert_eq!(after.installed.len(), 1);
        assert_eq!(after.installed[0].device_id, owrt.id);
        assert!(!after.installed[0].credentials_ready);
        assert_eq!(after.available.len(), 1);
        assert_eq!(after.available[0].device_id, mikrotik.id);

        // Plugin exclusivo só lista o próprio dispositivo e informa o nome dele no resumo.
        let exclusivo = create(&db, &package("1.0.0", SCRIPT), Some(owrt.id), source::USER)
            .await
            .unwrap();
        let excl_view = plugin_devices(&db, exclusivo.id).await.unwrap();
        assert_eq!(excl_view.plugin.device_name.as_deref(), Some("Roteador"));
        assert_eq!(excl_view.plugin.installed_count, 1);
        assert_eq!(excl_view.installed.len(), 1);
        assert!(excl_view.available.is_empty());
    }

    #[tokio::test]
    async fn plugin_editado_durante_os_testes_nao_herda_a_aprovacao() {
        let db = db().await;
        let slow = SCRIPT.replace("{ #{", "{ sleep(1); #{");
        let created = create(&db, &package("1.0.0", &slow), None, source::USER)
            .await
            .unwrap();
        let edited = SCRIPT.replace("uname -r", "uname -a");
        let edit = async {
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            update(&db, created.id, &package("1.0.1", &edited)).await
        };
        let (tested, updated) = tokio::join!(run_tests(&db, created.id), edit);
        updated.unwrap();
        assert!(tested.is_err(), "o resultado é do código antigo");
        let now = find(&db, created.id).await.unwrap();
        assert_eq!(now.status, status::DRAFT);
        assert_eq!(now.last_test_ok, None);
    }
}
