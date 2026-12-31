//! Serviço de inventário de serviços expostos (`firewall_known_services`).
//!
//! Usado pelo detector `new_exposed_service`, pelo onboarding/importação de
//! alvos (`bootstrap_imported_ports`) e pelos endpoints HTTP expostos por
//! `@orquestracao` (`GET /api/firewall/targets/{id}/known-services`,
//! `POST .../known-services/approve`, `DELETE .../known-services/{serviceId}`).

use std::collections::HashSet;

use chrono::{DateTime, Utc};
use loco_rs::app::AppContext;
use netmonitor_core::{
    alerts::contracts::AlertScopeKey,
    shared::{
        errors::{AppError, AppResult},
        transaction::begin_write,
    },
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, QueryOrder, Set,
};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::{
    central::Central, detection::detectors::exposed_service::KnownServiceKey, driver::ExposedPort,
    entities::firewall_known_services, model::Protocol,
};

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct KnownServiceDto {
    #[ts(type = "number")]
    pub id: i64,
    #[ts(type = "number")]
    pub target_id: i64,
    pub proto: String,
    pub port: i32,
    pub status: String,
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "number | null")]
    pub approved_by_user_id: Option<i64>,
    pub first_seen_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl From<firewall_known_services::Model> for KnownServiceDto {
    fn from(m: firewall_known_services::Model) -> Self {
        Self {
            id: m.id,
            target_id: m.target_id,
            proto: m.proto,
            port: m.port,
            status: m.status,
            source: m.source,
            notes: m.notes,
            approved_by_user_id: m.approved_by_user_id,
            first_seen_at: m.first_seen_at.with_timezone(&Utc),
            updated_at: m.updated_at.with_timezone(&Utc),
        }
    }
}

#[derive(Debug, Clone, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct ApproveKnownServiceInput {
    pub proto: String,
    pub port: u16,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub notes: Option<String>,
}

/// Lista os serviços conhecidos/aprovados de um alvo.
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn list_for_target<C: ConnectionTrait>(
    db: &C,
    target_id: i64,
) -> AppResult<Vec<KnownServiceDto>> {
    let rows = firewall_known_services::Entity::find()
        .filter(firewall_known_services::Column::TargetId.eq(target_id))
        .order_by_asc(firewall_known_services::Column::Port)
        .all(db)
        .await?;
    Ok(rows.into_iter().map(KnownServiceDto::from).collect())
}

/// Carrega o conjunto `(proto, port)` aprovado/ignorado de um alvo para o detector.
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn load_approved_keys<C: ConnectionTrait>(
    db: &C,
    target_id: i64,
) -> AppResult<HashSet<KnownServiceKey>> {
    let rows = firewall_known_services::Entity::find()
        .filter(firewall_known_services::Column::TargetId.eq(target_id))
        .all(db)
        .await?;
    Ok(rows
        .into_iter()
        .filter(|r| r.status == "approved" || r.status == "ignored")
        .filter_map(|r| {
            u16::try_from(r.port)
                .ok()
                .map(|p| KnownServiceKey::new(&r.proto, p))
        })
        .collect())
}

/// Registra idempotentemente portas já expostas no onboarding/importação do alvo
/// (`source = "imported"`, `status = "approved"`), evitando chuva de alertas no
/// primeiro `inspect`.
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn bootstrap_imported_ports(
    db: &sea_orm::DatabaseConnection,
    target_id: i64,
    ports: &[ExposedPort],
    now: DateTime<Utc>,
) -> AppResult<usize> {
    if ports.is_empty() {
        return Ok(0);
    }
    let existing = load_approved_keys(db, target_id).await?;
    let mut created = 0usize;
    let txn = begin_write(db).await?;

    for ep in ports {
        let protos: &[&str] = match ep.proto {
            Protocol::Tcp => &["tcp"],
            Protocol::Udp => &["udp"],
            Protocol::TcpUdp => &["tcp", "udp"],
            _ => continue,
        };
        for &proto in protos {
            let key = KnownServiceKey::new(proto, ep.port);
            if existing.contains(&key) {
                continue;
            }
            let duplicate = firewall_known_services::Entity::find()
                .filter(firewall_known_services::Column::TargetId.eq(target_id))
                .filter(firewall_known_services::Column::Proto.eq(proto))
                .filter(firewall_known_services::Column::Port.eq(i32::from(ep.port)))
                .one(&txn)
                .await?;
            if duplicate.is_some() {
                continue;
            }
            firewall_known_services::ActiveModel {
                target_id: Set(target_id),
                proto: Set(proto.to_owned()),
                port: Set(i32::from(ep.port)),
                status: Set("approved".to_owned()),
                source: Set("imported".to_owned()),
                notes: Set(Some(
                    "Importado automaticamente no onboarding do alvo".to_owned(),
                )),
                approved_by_user_id: Set(None),
                first_seen_at: Set(now.into()),
                created_at: Set(now.into()),
                updated_at: Set(now.into()),
                ..Default::default()
            }
            .insert(&txn)
            .await?;
            created += 1;
        }
    }

    txn.commit().await?;
    Ok(created)
}

/// Aprova (ou ignora) um serviço exposto em 1 clique e fecha eventual alerta
/// aberto do escopo `firewall:new_exposed_service:{target_id}:{proto}:{port}`.
///
/// # Errors
///
/// `Validation` em protocolo/porta inválidos; propaga erro do banco.
pub async fn approve_service(
    ctx: &AppContext,
    target_id: i64,
    input: ApproveKnownServiceInput,
    user_id: Option<i64>,
    now: DateTime<Utc>,
) -> AppResult<KnownServiceDto> {
    let proto = normalize_proto(&input.proto)?;
    if input.port == 0 {
        return Err(AppError::validation("Porta deve estar entre 1 e 65535."));
    }
    let status = match input.status.as_deref().map(str::trim) {
        None | Some("" | "approved") => "approved",
        Some("ignored") => "ignored",
        Some(_) => {
            return Err(AppError::validation(
                "Status inválido para serviço conhecido (use 'approved' ou 'ignored').",
            ))
        }
    };

    let txn = begin_write(&ctx.db).await?;
    let existing = firewall_known_services::Entity::find()
        .filter(firewall_known_services::Column::TargetId.eq(target_id))
        .filter(firewall_known_services::Column::Proto.eq(proto))
        .filter(firewall_known_services::Column::Port.eq(i32::from(input.port)))
        .one(&txn)
        .await?;

    let saved = match existing {
        Some(row) => {
            let mut active: firewall_known_services::ActiveModel = row.into();
            active.status = Set(status.to_owned());
            active.notes = Set(input.notes);
            active.approved_by_user_id = Set(user_id);
            active.updated_at = Set(now.into());
            active.update(&txn).await?
        }
        None => {
            firewall_known_services::ActiveModel {
                target_id: Set(target_id),
                proto: Set(proto.to_owned()),
                port: Set(i32::from(input.port)),
                status: Set(status.to_owned()),
                source: Set("manual".to_owned()),
                notes: Set(input.notes),
                approved_by_user_id: Set(user_id),
                first_seen_at: Set(now.into()),
                created_at: Set(now.into()),
                updated_at: Set(now.into()),
                ..Default::default()
            }
            .insert(&txn)
            .await?
        }
    };
    txn.commit().await?;

    // Fecha o alerta aberto correspondente, se houver.
    if let Some(central) = Central::from_context(ctx) {
        let scope_key = AlertScopeKey::firewall_threat(
            "new_exposed_service",
            target_id,
            &format!("{proto}:{}", input.port),
        );
        let _ = central
            .services()
            .close_alert_scope(ctx, &scope_key, "Serviço aprovado pelo administrador")
            .await;
    }

    Ok(KnownServiceDto::from(saved))
}

/// Remove um registro de serviço conhecido de um alvo.
///
/// # Errors
///
/// `NotFound` se o registro não existir para aquele alvo.
pub async fn delete_service(
    db: &sea_orm::DatabaseConnection,
    target_id: i64,
    service_id: i64,
) -> AppResult<()> {
    let txn = begin_write(db).await?;
    let existing = firewall_known_services::Entity::find_by_id(service_id)
        .filter(firewall_known_services::Column::TargetId.eq(target_id))
        .one(&txn)
        .await?
        .ok_or_else(|| AppError::not_found("Serviço conhecido não encontrado."))?;
    firewall_known_services::Entity::delete_by_id(existing.id)
        .exec(&txn)
        .await?;
    txn.commit().await?;
    Ok(())
}

fn normalize_proto(raw: &str) -> AppResult<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "tcp" => Ok("tcp"),
        "udp" => Ok("udp"),
        _ => Err(AppError::validation(
            "Protocolo inválido para serviço conhecido (use 'tcp' ou 'udp').",
        )),
    }
}
