//! As migrações entre servidores na IA (ADR 026): consultar e decidir.
//!
//! * `get_docker_transfers` — as migrações (as que pedem atenção primeiro),
//!   sem compose nem `.env`.
//! * `docker_transfer_action` — a decisão sobre a origem depois do destino
//!   no ar (derrubar, manter as duas, desfazer) e cancelar um agendamento.
//!   **Sempre** pede confirmação (risco alto) e é só do administrador.
//!
//! Começar uma migração e remover a origem de vez ficam fora da IA, de
//! propósito: começar pede a conferência revisada na tela, e remover de vez
//! pede o nome digitado. A IA leva o usuário até a tela.

use async_trait::async_trait;
use loco_rs::prelude::AppContext;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder, QuerySelect};
use serde_json::{json, Value};

use netmonitor_core::{
    ai::{
        args::ToolArgs,
        risk::RiskAssessment,
        tools::{audit, via_label, AiToolHandler, McpExposure, ToolGroup, ToolKind, ToolOutput},
    },
    areas::Area,
    audit::{AuditAction, AuditEntryInput, ResourceType},
    models::docker_transfers,
    shared::errors::AppResult,
};

use super::{
    repository,
    runner::{self, Decision},
    TransferStatus, MAX_RETAIN_DAYS,
};
use crate::{deploys::ai_tools::actor_name, views::docker_transfers::DockerTransferView};

/// Quantas migrações a consulta devolve no máximo.
const LIST_LIMIT: u64 = 20;

fn row(view: &DockerTransferView) -> Value {
    json!({
        "id": view.id,
        "origem": format!("{} ({})", view.source_ref, view.source_host_name),
        "destino": format!("{} ({})", view.target_project, view.target_host_name),
        "modo": match view.mode {
            super::TransferMode::Move => "mover",
            super::TransferMode::Clone => "clonar",
        },
        "copia": view.copy_method.as_str(),
        "estado": view.status.as_str(),
        "etapa": view.stage.map(super::TransferStage::as_str),
        "agendadaPara": view.scheduled_for,
        "origemGuardadaAte": view.retain_until,
        "erro": view.error,
        "volumes": view.spec.volumes.len(),
        "servicos": view.spec.services,
    })
}

pub struct DockerTransfers;

#[async_trait]
impl AiToolHandler for DockerTransfers {
    fn area(&self) -> Area {
        Area::Servers
    }

    fn name(&self) -> &'static str {
        "get_docker_transfers"
    }

    fn group(&self) -> ToolGroup {
        ToolGroup::Docker
    }

    fn description(&self) -> &'static str {
        "Migrações de container/projeto entre servidores: as ativas (agendada, em andamento, esperando a decisão, origem guardada) e o histórico, com etapa, erro e prazo da origem guardada. 'active': só as ativas."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "active": { "type": "boolean", "description": "Só as que pedem atenção (padrão: todas)" },
                "project": { "type": "string", "description": "Filtra pelo projeto ou container (origem ou destino)" }
            }
        })
    }

    async fn execute(&self, ctx: &AppContext, args: &ToolArgs) -> AppResult<ToolOutput> {
        let mut query = docker_transfers::Entity::find()
            .order_by_desc(docker_transfers::Column::Id)
            .limit(LIST_LIMIT);
        if args.values().get("active").and_then(Value::as_bool) == Some(true) {
            query = query.filter(
                docker_transfers::Column::Status
                    .is_in(TransferStatus::ACTIVE.iter().map(|status| status.as_str())),
            );
        }
        let project = args.text("project");
        let rows: Vec<Value> = query
            .all(&ctx.db)
            .await?
            .iter()
            .filter(|transfer| {
                project.as_deref().is_none_or(|wanted| {
                    transfer.source_ref == wanted || transfer.target_project == wanted
                })
            })
            .map(|transfer| row(&DockerTransferView::new(transfer)))
            .collect();
        Ok(ToolOutput::data(json!({
            "migracoes": rows,
            "tela": "/docker/transfers",
        })))
    }
}

/// A decisão pedida, com o nome que a IA usa.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    RetireSource,
    KeepBoth,
    Undo,
    CancelSchedule,
}

impl Action {
    const NAMES: [&'static str; 4] = ["retire_source", "keep_both", "undo", "cancel_schedule"];

    fn parse(value: &str) -> Option<Self> {
        match value {
            "retire_source" => Some(Self::RetireSource),
            "keep_both" => Some(Self::KeepBoth),
            "undo" => Some(Self::Undo),
            "cancel_schedule" => Some(Self::CancelSchedule),
            _ => None,
        }
    }

    const fn decision(self) -> Decision {
        match self {
            Self::RetireSource => Decision::RetireSource,
            Self::KeepBoth => Decision::KeepBoth,
            Self::Undo => Decision::Undo,
            Self::CancelSchedule => Decision::CancelSchedule,
        }
    }

    const fn verb(self) -> &'static str {
        match self {
            Self::RetireSource => "Derrubar a origem (fica guardada, sem religar sozinha)",
            Self::KeepBoth => "Manter origem e destino no ar e encerrar",
            Self::Undo => "Desfazer: tirar o destino do ar e religar a origem",
            Self::CancelSchedule => "Cancelar o agendamento",
        }
    }
}

/// A migração e a decisão pedidas — ou a mensagem para a IA.
async fn resolve(
    ctx: &AppContext,
    args: &ToolArgs,
) -> AppResult<Result<(docker_transfers::Model, Action), String>> {
    let Some(action) = args.text("action").as_deref().and_then(Action::parse) else {
        return Ok(Err(format!(
            "Informe 'action': {}. Começar uma migração e remover a origem de vez só pela tela /docker/transfers.",
            Action::NAMES.join(", ")
        )));
    };
    let Some(id) = args.integer("transferId") else {
        return Ok(Err(
            "Informe 'transferId' (use get_docker_transfers para achar a migração)".into(),
        ));
    };
    let Ok(transfer) = repository::find(&ctx.db, id).await else {
        return Ok(Err(format!("Migração #{id} não encontrada")));
    };
    Ok(Ok((transfer, action)))
}

pub struct DockerTransferAction;

#[async_trait]
impl AiToolHandler for DockerTransferAction {
    fn area(&self) -> Area {
        Area::Servers
    }

    fn name(&self) -> &'static str {
        "docker_transfer_action"
    }

    fn group(&self) -> ToolGroup {
        ToolGroup::Docker
    }

    fn kind(&self) -> ToolKind {
        ToolKind::Action
    }

    fn admin_only(&self) -> bool {
        true
    }

    /// Decidir sobre a origem é de quem está olhando o destino no ar.
    fn schedulable(&self) -> bool {
        false
    }

    fn mcp_exposure(&self) -> McpExposure {
        McpExposure::Hidden
    }

    async fn risk(&self, _ctx: &AppContext, _args: &ToolArgs) -> RiskAssessment {
        RiskAssessment::high("Muda o que está no ar em dois servidores: sempre pede confirmação")
    }

    fn description(&self) -> &'static str {
        "Decide sobre a origem de uma migração entre servidores, sempre com confirmação: 'retire_source' derruba a origem (fica guardada), 'keep_both' mantém as duas, 'undo' tira o destino e religa a origem, 'cancel_schedule' cancela uma agendada. Começar e remover de vez: só na tela /docker/transfers."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "action": { "type": "string", "enum": Action::NAMES },
                "transferId": { "type": "integer", "description": "A migração (get_docker_transfers)" },
                "retainDays": { "type": "integer", "description": "retire_source: dias para guardar a origem (sem: o escolhido na migração)" }
            },
            "required": ["action", "transferId"]
        })
    }

    async fn preview(&self, ctx: &AppContext, args: &ToolArgs) -> AppResult<String> {
        Ok(match resolve(ctx, args).await? {
            Ok((transfer, action)) => format!(
                "{} — migração #{} de {} ({}) para {} ({})",
                action.verb(),
                transfer.id,
                transfer.source_ref,
                transfer.source_host_name,
                transfer.target_project,
                transfer.target_host_name
            ),
            Err(message) => {
                netmonitor_core::ai::tools::preview_or_error(Err(ToolOutput::not_found(message)))
            }
        })
    }

    async fn execute(&self, ctx: &AppContext, args: &ToolArgs) -> AppResult<ToolOutput> {
        let (transfer, action) = match resolve(ctx, args).await? {
            Ok(found) => found,
            Err(message) => return Ok(ToolOutput::not_found(message)),
        };
        let retain = match (action, args.integer("retainDays")) {
            (Action::RetireSource, Some(days)) => {
                match u32::try_from(days)
                    .ok()
                    .filter(|d| (1..=MAX_RETAIN_DAYS).contains(d))
                {
                    Some(days) => Some(Some(days)),
                    None => {
                        return Ok(ToolOutput::not_found(format!(
                            "'retainDays' vai de 1 a {MAX_RETAIN_DAYS}"
                        )))
                    }
                }
            }
            _ => None,
        };
        let user = Some(actor_name(ctx, args).await);
        match runner::decide(ctx, transfer.id, action.decision(), None, retain, user).await {
            Ok(view) => {
                audit(
                    ctx,
                    args,
                    AuditEntryInput {
                        action: AuditAction::Execute,
                        resource_type: ResourceType::DockerTransfer,
                        resource_id: Some(view.id),
                        resource_label: Some(format!(
                            "{} ({} → {}/{})",
                            view.source_ref,
                            view.source_host_name,
                            view.target_host_name,
                            view.target_project
                        )),
                        description: Some(format!("{} ({})", action.verb(), via_label(args))),
                        changes: None,
                    },
                )
                .await;
                Ok(ToolOutput::data(json!({
                    "ok": true,
                    "migracao": view.id,
                    "pedido": action.verb(),
                    "andamento": "Acontece em segundo plano; acompanhe em /docker/transfers",
                })))
            }
            Err(error) => Ok(ToolOutput::not_found(error.to_string())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn so_as_decisoes_entram_na_ia() {
        for name in Action::NAMES {
            assert!(Action::parse(name).is_some(), "{name}");
        }
        assert!(
            Action::parse("remove_source").is_none(),
            "remover de vez fica na tela"
        );
        assert!(Action::parse("start").is_none(), "começar fica na tela");
    }

    #[test]
    fn acao_e_sempre_do_administrador_e_nunca_agendada() {
        let tool = DockerTransferAction;
        assert!(tool.admin_only());
        assert!(!tool.schedulable());
        assert_eq!(tool.mcp_exposure(), McpExposure::Hidden);
        assert_eq!(tool.kind(), ToolKind::Action);
    }
}
