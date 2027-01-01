//! Ferramentas de IA do `ToolGroup::Firewall` (ADR 036 §9).
//!
//! Compõe as 5 ferramentas da camada de orquestração com as 2 ferramentas
//! exportadas por `@deteccao` (`crate::detection::detection_ai_tools()`):
//! - `get_firewall_overview` (`Passive`)
//! - `get_firewall_rules` (`Passive`, `external_text = true`)
//! - `get_firewall_traffic_summary` (`Passive`, `external_text = true`)
//! - `plan_firewall_change` (`Active`, `external_text = true`, `McpExposure::Hidden`)
//! - `apply_firewall_quick_block` (`DeviceAccess`, **`admin_only = true`**,
//!   `schedulable = false`, `McpExposure::Hidden`, anti-lockout `422`, auditoria)
//! - `get_firewall_threats` + `get_firewall_hourly_pattern` (de `@deteccao`)

use async_trait::async_trait;
use chrono::Utc;
use loco_rs::app::AppContext;
use netmonitor_core::{
    ai::{
        args::ToolArgs,
        risk::RiskAssessment,
        tools::{as_output, AiToolHandler, McpExposure, ToolGroup, ToolKind, ToolOutput},
    },
    areas::Area,
    audit::{AuditAction, ResourceType},
    shared::errors::AppResult,
};
use serde_json::{json, Value};

use crate::{
    detection::detection_ai_tools,
    model::{CanonicalRuleset, QuickBlockDirection, QuickBlockStatus},
    services::{audit, plan, quick_blocks, revisions, targets},
    traffic::{
        query::{self, TopQuery},
        FirewallTrafficService,
    },
    views::{CreateQuickBlockInput, PlanChangesInput},
};

const AI_QUICK_BLOCK_DEFAULT_TTL_SECS: u32 = 3_600;
const AI_QUICK_BLOCK_MAX_TTL_SECS: u32 = 86_400;

/// Catálogo completo de ferramentas da IA do `ToolGroup::Firewall`.
#[must_use]
pub fn tools() -> Vec<Box<dyn AiToolHandler>> {
    let mut out: Vec<Box<dyn AiToolHandler>> = vec![
        Box::new(GetFirewallOverviewTool),
        Box::new(GetFirewallRulesTool),
        Box::new(GetFirewallTrafficSummaryTool),
        Box::new(PlanFirewallChangeTool),
        Box::new(ApplyFirewallQuickBlockTool),
    ];
    out.extend(detection_ai_tools());
    out
}

/// Resumo dos alvos de firewall gerenciados (status, drift, transações pendentes,
/// contagem de bloqueios rápidos e ameaças abertas).
pub struct GetFirewallOverviewTool;

#[async_trait]
impl AiToolHandler for GetFirewallOverviewTool {
    fn name(&self) -> &'static str {
        "get_firewall_overview"
    }

    fn area(&self) -> Area {
        Area::Core
    }

    fn group(&self) -> ToolGroup {
        ToolGroup::Firewall
    }

    fn kind(&self) -> ToolKind {
        ToolKind::Passive
    }

    fn description(&self) -> &'static str {
        "Lista todos os alvos de firewall gerenciados (Debian nftables, OpenWrt fw4, MikroTik RouterOS) com status de sincronização, drift, transações pendentes, bloqueios rápidos ativos e contagem de ameaças abertas."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "target_id": {
                    "type": "integer",
                    "description": "ID opcional para filtrar um único alvo de firewall."
                }
            }
        })
    }

    async fn execute(&self, ctx: &AppContext, args: &ToolArgs) -> AppResult<ToolOutput> {
        let now = Utc::now();
        let all = targets::list_targets(ctx, false, now).await?;
        let target_id = args.integer("target_id");
        let filtered: Vec<_> = all
            .into_iter()
            .filter(|t| target_id.is_none_or(|id| t.id == id))
            .collect();

        Ok(ToolOutput::data(json!({
            "count": filtered.len(),
            "targets": filtered,
        })))
    }
}

/// Inspeciona as regras canônicas, zonas, políticas padrão e grupos de um alvo.
pub struct GetFirewallRulesTool;

#[async_trait]
impl AiToolHandler for GetFirewallRulesTool {
    fn name(&self) -> &'static str {
        "get_firewall_rules"
    }

    fn area(&self) -> Area {
        Area::Core
    }

    fn group(&self) -> ToolGroup {
        ToolGroup::Firewall
    }

    fn kind(&self) -> ToolKind {
        ToolKind::Passive
    }

    fn external_text(&self) -> bool {
        true
    }

    fn description(&self) -> &'static str {
        "Retorna o ruleset canônico efetivo (zonas, regras de filtro, NAT/port-forward, grupos de endereço/serviço e guarda anti-lockout) e os bloqueios rápidos ativos de um alvo de firewall."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "required": ["target_id"],
            "properties": {
                "target_id": {
                    "type": "integer",
                    "description": "ID do alvo de firewall."
                }
            }
        })
    }

    async fn execute(&self, ctx: &AppContext, args: &ToolArgs) -> AppResult<ToolOutput> {
        let Some(target_id) = args.integer("target_id") else {
            return Ok(ToolOutput::not_found("target_id é obrigatório."));
        };
        let target = match as_output(targets::find_target(&ctx.db, target_id).await)? {
            Ok(t) => t,
            Err(out) => return Ok(out),
        };
        let canonical = revisions::load_effective_canonical(&ctx.db, &target).await?;
        let blocks = quick_blocks::list_quick_blocks(&ctx.db, target_id).await?;
        let active_blocks: Vec<_> = blocks
            .into_iter()
            .filter(|b| b.status == QuickBlockStatus::Active)
            .collect();

        Ok(ToolOutput::data(json!({
            "targetId": target.id,
            "targetName": target.name,
            "driverKind": target.driver_kind,
            "driftStatus": target.drift_status,
            "canonical": canonical,
            "activeQuickBlocks": active_blocks,
        })))
    }
}

/// Resumo de tráfego (top talkers, portas, bloqueios e hits de regras) de um alvo.
pub struct GetFirewallTrafficSummaryTool;

#[async_trait]
impl AiToolHandler for GetFirewallTrafficSummaryTool {
    fn name(&self) -> &'static str {
        "get_firewall_traffic_summary"
    }

    fn area(&self) -> Area {
        Area::Core
    }

    fn group(&self) -> ToolGroup {
        ToolGroup::Firewall
    }

    fn kind(&self) -> ToolKind {
        ToolKind::Passive
    }

    fn external_text(&self) -> bool {
        true
    }

    fn description(&self) -> &'static str {
        "Retorna o resumo de tráfego atual de um alvo de firewall: top talkers, portas mais acessadas, origens bloqueadas e estatísticas de acerto de regras."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "required": ["target_id"],
            "properties": {
                "target_id": {
                    "type": "integer",
                    "description": "ID do alvo de firewall."
                },
                "limit": {
                    "type": "integer",
                    "description": "Máximo de itens por ranking (1 a 30, padrão 10)."
                }
            }
        })
    }

    async fn execute(&self, ctx: &AppContext, args: &ToolArgs) -> AppResult<ToolOutput> {
        let Some(target_id) = args.integer("target_id") else {
            return Ok(ToolOutput::not_found("target_id é obrigatório."));
        };
        let target = match as_output(targets::find_target(&ctx.db, target_id).await)? {
            Ok(t) => t,
            Err(out) => return Ok(out),
        };
        let limit = usize::try_from(args.integer_in("limit", 10, 1, 30)).unwrap_or(10);
        let now = Utc::now();
        let memory = FirewallTrafficService::from_context(ctx)
            .map(|svc| svc.memory)
            .unwrap_or_default();

        let talkers = query::top(
            &ctx.db,
            &memory,
            target_id,
            TopQuery {
                by: Some("talkers".into()),
                limit: Some(limit),
                days: None,
            },
            now,
        )
        .await?;
        let ports = query::top(
            &ctx.db,
            &memory,
            target_id,
            TopQuery {
                by: Some("ports".into()),
                limit: Some(limit),
                days: None,
            },
            now,
        )
        .await?;
        let blocked = query::top(
            &ctx.db,
            &memory,
            target_id,
            TopQuery {
                by: Some("blocked".into()),
                limit: Some(limit),
                days: None,
            },
            now,
        )
        .await?;
        let rules = query::top(
            &ctx.db,
            &memory,
            target_id,
            TopQuery {
                by: Some("rules".into()),
                limit: Some(limit),
                days: Some(7),
            },
            now,
        )
        .await?;

        Ok(ToolOutput::data(json!({
            "targetId": target.id,
            "targetName": target.name,
            "topTalkers": talkers.items,
            "topPorts": ports.items,
            "topBlocked": blocked.items,
            "topRules": rules.items,
        })))
    }
}

/// Simula (*plan / dry-run*) uma proposta de ruleset em um alvo sem aplicar nada.
pub struct PlanFirewallChangeTool;

#[async_trait]
impl AiToolHandler for PlanFirewallChangeTool {
    fn name(&self) -> &'static str {
        "plan_firewall_change"
    }

    fn area(&self) -> Area {
        Area::Core
    }

    fn group(&self) -> ToolGroup {
        ToolGroup::Firewall
    }

    fn kind(&self) -> ToolKind {
        ToolKind::Active
    }

    fn external_text(&self) -> bool {
        true
    }

    fn mcp_exposure(&self) -> McpExposure {
        McpExposure::Hidden
    }

    fn schedulable(&self) -> bool {
        false
    }

    fn description(&self) -> &'static str {
        "Simula (compila e calcula diff + diagnósticos) uma proposta de alteração de regras em um alvo de firewall sem aplicar nada. Use antes de sugerir mudanças ao administrador."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "required": ["target_id"],
            "properties": {
                "target_id": {
                    "type": "integer",
                    "description": "ID do alvo de firewall."
                },
                "revision_id": {
                    "type": "integer",
                    "description": "ID opcional de uma revisão/rascunho existente para planejar."
                },
                "canonical": {
                    "type": "object",
                    "description": "Ruleset canônico proposto (opcional; se omitido usa o rascunho/estado efetivo do alvo)."
                },
                "remote_dry_run": {
                    "type": "boolean",
                    "description": "Se true, executa validação nativa somente leitura no alvo (padrão false)."
                }
            }
        })
    }

    async fn risk(&self, _ctx: &AppContext, _args: &ToolArgs) -> RiskAssessment {
        RiskAssessment::low("Simulação de regras de firewall sem alterar o equipamento.")
    }

    async fn preview(&self, _ctx: &AppContext, args: &ToolArgs) -> AppResult<String> {
        let target_id = args.integer("target_id").unwrap_or_default();
        Ok(format!(
            "Simular plano de regras de firewall para o alvo #{target_id} (sem aplicar)"
        ))
    }

    async fn execute(&self, ctx: &AppContext, args: &ToolArgs) -> AppResult<ToolOutput> {
        let Some(target_id) = args.integer("target_id") else {
            return Ok(ToolOutput::not_found("target_id é obrigatório."));
        };
        let canonical = match args.raw("canonical") {
            Some(val) if !val.is_null() => {
                match serde_json::from_value::<CanonicalRuleset>(val.clone()) {
                    Ok(parsed) => Some(parsed),
                    Err(err) => {
                        return Ok(ToolOutput::not_found(format!(
                            "Ruleset canônico inválido: {err}"
                        )))
                    }
                }
            }
            _ => None,
        };
        let remote_dry_run = args
            .raw("remote_dry_run")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let input = PlanChangesInput {
            canonical,
            revision_id: args.integer("revision_id"),
            simulation_only: true,
            skip_remote_dry_run: !remote_dry_run,
        };
        match as_output(plan::plan_changes(ctx, target_id, input, false, Utc::now()).await)? {
            Ok(resp) => Ok(ToolOutput::data(json!({
                "simulationOnly": true,
                "hasBlockers": resp.plan.has_blockers(),
                "changes": resp.plan.changes,
                "warnings": resp.plan.warnings,
                "blockers": resp.plan.blockers,
                "renderedArtifacts": resp.plan.rendered_artifacts,
                "dryRun": resp.dry_run,
            }))),
            Err(out) => Ok(out),
        }
    }
}

/// Bloqueio rápido de emergência pela IA (`ToolKind::DeviceAccess`, **admin-only**,
/// sempre confirmado, TTL limitado a 24 h, anti-lockout `422` e trilha de auditoria).
pub struct ApplyFirewallQuickBlockTool;

#[async_trait]
impl AiToolHandler for ApplyFirewallQuickBlockTool {
    fn name(&self) -> &'static str {
        "apply_firewall_quick_block"
    }

    fn area(&self) -> Area {
        Area::Core
    }

    fn group(&self) -> ToolGroup {
        ToolGroup::Firewall
    }

    fn kind(&self) -> ToolKind {
        ToolKind::DeviceAccess
    }

    fn admin_only(&self) -> bool {
        true
    }

    fn schedulable(&self) -> bool {
        false
    }

    fn mcp_exposure(&self) -> McpExposure {
        McpExposure::Hidden
    }

    fn external_text(&self) -> bool {
        false
    }

    fn description(&self) -> &'static str {
        "Aplica um bloqueio rápido temporário de IP/CIDR em um alvo de firewall (exclusivo de administrador, sempre exige confirmação explícita, sujeito à trava anti-lockout e TTL máximo de 24 horas)."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "required": ["target_id", "cidr"],
            "properties": {
                "target_id": {
                    "type": "integer",
                    "description": "ID do alvo de firewall."
                },
                "cidr": {
                    "type": "string",
                    "description": "IP ou prefixo CIDR a bloquear (ex.: '203.0.113.5' ou '203.0.113.0/24'). Máscara mínima /16 (IPv4) ou /48 (IPv6)."
                },
                "direction": {
                    "type": "string",
                    "enum": ["ingress", "egress"],
                    "description": "Direção do bloqueio (padrão 'ingress')."
                },
                "ttl_secs": {
                    "type": "integer",
                    "description": "Duração em segundos (60 a 86400; padrão 3600)."
                },
                "reason": {
                    "type": "string",
                    "description": "Justificativa curta gravada na auditoria."
                },
                "source_alert_id": {
                    "type": "integer",
                    "description": "ID opcional do alerta de ameaça que motivou o bloqueio."
                }
            }
        })
    }

    async fn risk(&self, _ctx: &AppContext, _args: &ToolArgs) -> RiskAssessment {
        RiskAssessment::high(
            "Bloqueia tráfego de rede em tempo real no firewall do servidor ou roteador.",
        )
    }

    async fn preview(&self, ctx: &AppContext, args: &ToolArgs) -> AppResult<String> {
        let target_id = args.integer("target_id").unwrap_or_default();
        let cidr = args.text("cidr").unwrap_or_else(|| "?".into());
        let ttl = parse_ai_ttl(args);
        let target_label = targets::find_target(&ctx.db, target_id)
            .await
            .map(|t| t.name)
            .unwrap_or_else(|_| format!("#{target_id}"));
        Ok(format!(
            "Bloquear {cidr} no firewall '{target_label}' por {} min",
            (ttl / 60).max(1)
        ))
    }

    async fn execute(&self, ctx: &AppContext, args: &ToolArgs) -> AppResult<ToolOutput> {
        let actor_user_id = netmonitor_core::ai::access::require_area_admin(
            ctx,
            args,
            Area::Core,
            "Apenas administradores podem aplicar bloqueios rápidos no firewall.",
        )
        .await?;

        let Some(target_id) = args.integer("target_id") else {
            return Ok(ToolOutput::not_found("target_id é obrigatório."));
        };
        let Some(cidr) = args.text("cidr") else {
            return Ok(ToolOutput::not_found("cidr é obrigatório."));
        };

        let direction = match args.text("direction").as_deref() {
            Some("egress") => QuickBlockDirection::Egress,
            _ => QuickBlockDirection::Ingress,
        };
        let ttl_secs = parse_ai_ttl(args);
        let reason = args.text("reason").unwrap_or_else(|| {
            "Bloqueio rápido sugerido pela IA e confirmado pelo administrador".into()
        });

        let input = CreateQuickBlockInput {
            cidr: cidr.clone(),
            direction,
            ttl_secs: Some(ttl_secs),
            reason: Some(reason),
            source_alert_id: args.integer("source_alert_id"),
        };

        let requester_ip = args
            .actor()
            .ip
            .as_deref()
            .and_then(|raw| raw.parse::<std::net::IpAddr>().ok());

        match as_output(
            quick_blocks::create_quick_block(
                ctx,
                target_id,
                input,
                requester_ip,
                Some(actor_user_id),
                Utc::now(),
            )
            .await,
        )? {
            Ok(block) => {
                audit::record_actor_action(
                    &ctx.db,
                    args.actor().clone(),
                    AuditAction::Create,
                    ResourceType::FirewallQuickBlock,
                    Some(block.id),
                    &block.cidr,
                    &format!(
                        "Bloqueio rápido via IA (confirmado) no alvo #{target_id}: {} ({}s)",
                        block.cidr, ttl_secs
                    ),
                    None,
                )
                .await;
                Ok(ToolOutput::data(json!({
                    "ok": true,
                    "quickBlock": block,
                })))
            }
            Err(out) => Ok(out),
        }
    }
}

fn parse_ai_ttl(args: &ToolArgs) -> u32 {
    let raw = args.integer_in(
        "ttl_secs",
        i64::from(AI_QUICK_BLOCK_DEFAULT_TTL_SECS),
        60,
        i64::from(AI_QUICK_BLOCK_MAX_TTL_SECS),
    );
    u32::try_from(raw).unwrap_or(AI_QUICK_BLOCK_DEFAULT_TTL_SECS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalogo_firewall_respeita_contratos_de_seguranca() {
        let all = tools();
        assert_eq!(
            all.len(),
            7,
            "5 ferramentas de orquestração + 2 de detecção"
        );

        for tool in &all {
            assert_eq!(tool.area(), Area::Core);
            assert_eq!(tool.group(), ToolGroup::Firewall);
        }

        let quick_block = all
            .iter()
            .find(|t| t.name() == "apply_firewall_quick_block")
            .expect("apply_firewall_quick_block deve existir");
        assert_eq!(quick_block.kind(), ToolKind::DeviceAccess);
        assert!(quick_block.admin_only());
        assert!(!quick_block.schedulable());
        assert_eq!(quick_block.mcp_exposure(), McpExposure::Hidden);

        let plan_tool = all
            .iter()
            .find(|t| t.name() == "plan_firewall_change")
            .expect("plan_firewall_change deve existir");
        assert_eq!(plan_tool.kind(), ToolKind::Active);
        assert!(plan_tool.external_text());
        assert_eq!(plan_tool.mcp_exposure(), McpExposure::Hidden);

        for name in [
            "get_firewall_rules",
            "get_firewall_traffic_summary",
            "get_firewall_threats",
        ] {
            let t = all.iter().find(|t| t.name() == name).unwrap();
            assert!(t.external_text(), "{name} deve sanitizar external_text");
        }
    }
}
