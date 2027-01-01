//! Persistência e gerenciamento de supressões anti-falso positivo
//! (`firewall_threat_suppressions`).
//!
//! Exposto para `@orquestracao` registrar as rotas `GET|POST /api/firewall/suppressions`
//! e `DELETE /api/firewall/suppressions/{id}`.

use std::net::IpAddr;

use chrono::{DateTime, Utc};
use ipnet::IpNet;
use netmonitor_core::shared::{
    errors::{AppError, AppResult},
    transaction::begin_write,
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, ConnectionTrait, EntityTrait, QueryFilter,
    QueryOrder, Set,
};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::{
    detection::{
        suppressions::{SuppressionMatchType, SuppressionRule},
        types::ThreatKind,
    },
    entities::{firewall_targets, firewall_threat_suppressions},
};

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct SuppressionDto {
    #[ts(type = "number")]
    pub id: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "number | null")]
    pub target_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub threat_kind: Option<String>,
    pub match_type: String,
    pub match_value: String,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "number | null")]
    pub created_by_user_id: Option<i64>,
    pub created_at: DateTime<Utc>,
}

impl From<firewall_threat_suppressions::Model> for SuppressionDto {
    fn from(m: firewall_threat_suppressions::Model) -> Self {
        Self {
            id: m.id,
            target_id: m.target_id,
            threat_kind: m.threat_kind,
            match_type: m.match_type,
            match_value: m.match_value,
            reason: m.reason,
            expires_at: m.expires_at.map(|t| t.with_timezone(&Utc)),
            created_by_user_id: m.created_by_user_id,
            created_at: m.created_at.with_timezone(&Utc),
        }
    }
}

#[derive(Debug, Clone, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct CreateSuppressionInput {
    #[serde(default)]
    #[ts(type = "number | null")]
    pub target_id: Option<i64>,
    #[serde(default)]
    pub threat_kind: Option<String>,
    pub match_type: String,
    pub match_value: String,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub expires_at: Option<DateTime<Utc>>,
}

/// Lista supressões (todas, ou globais + as do `target_id` informado).
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn list<C: ConnectionTrait>(
    db: &C,
    target_id: Option<i64>,
) -> AppResult<Vec<SuppressionDto>> {
    let mut query = firewall_threat_suppressions::Entity::find()
        .order_by_desc(firewall_threat_suppressions::Column::CreatedAt);
    if let Some(tid) = target_id {
        query = query.filter(
            Condition::any()
                .add(firewall_threat_suppressions::Column::TargetId.is_null())
                .add(firewall_threat_suppressions::Column::TargetId.eq(tid)),
        );
    }
    let rows = query.all(db).await?;
    Ok(rows.into_iter().map(SuppressionDto::from).collect())
}

/// Carrega as regras de supressão vigentes em `now` para avaliação dos detectores.
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn load_active_rules<C: ConnectionTrait>(
    db: &C,
    target_id: i64,
    now: DateTime<Utc>,
) -> AppResult<Vec<SuppressionRule>> {
    let rows = firewall_threat_suppressions::Entity::find()
        .filter(
            Condition::any()
                .add(firewall_threat_suppressions::Column::TargetId.is_null())
                .add(firewall_threat_suppressions::Column::TargetId.eq(target_id)),
        )
        .all(db)
        .await?;

    let mut rules = Vec::with_capacity(rows.len());
    for row in rows {
        let expires_at = row.expires_at.map(|t| t.with_timezone(&Utc));
        if expires_at.is_some_and(|exp| exp <= now) {
            continue;
        }
        let Some(match_type) = SuppressionMatchType::parse(&row.match_type) else {
            continue;
        };
        let threat_kind = row.threat_kind.as_deref().and_then(ThreatKind::parse);
        rules.push(SuppressionRule {
            target_id: row.target_id,
            threat_kind,
            match_type,
            match_value: row.match_value,
            expires_at,
        });
    }
    Ok(rules)
}

/// Cria uma nova regra de supressão validando tipo e valor.
///
/// # Errors
///
/// `Validation` em `match_type`, `match_value` ou `threat_kind` inválidos.
pub async fn create(
    db: &sea_orm::DatabaseConnection,
    input: CreateSuppressionInput,
    user_id: Option<i64>,
    now: DateTime<Utc>,
) -> AppResult<SuppressionDto> {
    let match_type = SuppressionMatchType::parse(&input.match_type)
        .ok_or_else(|| AppError::validation("Tipo de supressão inválido."))?;
    let threat_kind = match input
        .threat_kind
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        None => None,
        Some(raw) => Some(
            ThreatKind::parse(raw)
                .ok_or_else(|| AppError::validation(format!("Tipo de ameaça inválido: {raw}")))?,
        ),
    };
    let normalized_value = validate_match_value(match_type, &input.match_value)?;
    let reason = input
        .reason
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Exceção adicionada pelo administrador")
        .to_owned();

    if let Some(target_id) = input.target_id {
        let exists = firewall_targets::Entity::find_by_id(target_id)
            .one(db)
            .await?;
        if exists.is_none() {
            return Err(AppError::not_found(
                "Alvo de firewall (targetId) não encontrado.",
            ));
        }
    }

    let txn = begin_write(db).await?;
    let saved = firewall_threat_suppressions::ActiveModel {
        target_id: Set(input.target_id),
        threat_kind: Set(threat_kind.map(|k| k.as_str().to_owned())),
        match_type: Set(match_type.as_str().to_owned()),
        match_value: Set(normalized_value),
        reason: Set(reason),
        expires_at: Set(input.expires_at.map(Into::into)),
        created_by_user_id: Set(user_id),
        created_at: Set(now.into()),
        ..Default::default()
    }
    .insert(&txn)
    .await?;
    txn.commit().await?;
    Ok(SuppressionDto::from(saved))
}

/// Remove uma supressão pelo id.
///
/// # Errors
///
/// `NotFound` se o registro não existir.
pub async fn delete(db: &sea_orm::DatabaseConnection, id: i64) -> AppResult<()> {
    let txn = begin_write(db).await?;
    let existing = firewall_threat_suppressions::Entity::find_by_id(id)
        .one(&txn)
        .await?
        .ok_or_else(|| AppError::not_found("Supressão não encontrada."))?;
    firewall_threat_suppressions::Entity::delete_by_id(existing.id)
        .exec(&txn)
        .await?;
    txn.commit().await?;
    Ok(())
}

fn validate_match_value(match_type: SuppressionMatchType, raw: &str) -> AppResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 160 {
        return Err(AppError::validation("Valor da supressão inválido."));
    }
    match match_type {
        SuppressionMatchType::Ip => {
            let ip: IpAddr = trimmed
                .parse()
                .map_err(|_| AppError::validation("Endereço IP inválido para supressão."))?;
            Ok(ip.to_string())
        }
        SuppressionMatchType::Cidr => {
            let net: IpNet = trimmed
                .parse()
                .map_err(|_| AppError::validation("Prefixo CIDR inválido para supressão."))?;
            Ok(net.trunc().to_string())
        }
        SuppressionMatchType::Country => {
            if trimmed.len() != 2 || !trimmed.chars().all(|c| c.is_ascii_alphabetic()) {
                return Err(AppError::validation(
                    "Código de país deve ter 2 letras ISO-2 (ex.: BR, US).",
                ));
            }
            Ok(trimmed.to_ascii_uppercase())
        }
        SuppressionMatchType::Asn => {
            let digits = trimmed.trim_start_matches("AS").trim_start_matches("as");
            let num: u32 = digits
                .parse()
                .map_err(|_| AppError::validation("Número de ASN inválido."))?;
            Ok(num.to_string())
        }
        SuppressionMatchType::Service
        | SuppressionMatchType::BeaconTuple
        | SuppressionMatchType::HourlySlot => Ok(trimmed.to_owned()),
    }
}
