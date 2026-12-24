//! Recepção dos resultados reportados pelos probes (§8.11).

use std::collections::{HashMap, HashSet};

use agent_protocol::AgentEvent;
use chrono::{DateTime, Duration, Utc};
use loco_rs::app::AppContext;
use netmonitor_core::agents::command::AgentCommandDispatchers;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QuerySelect};
use serde::Deserialize;

use crate::{
    models::monitors,
    services::{
        monitoring::{
            contracts::{CheckResult, MonitorStatus},
            result_processor::process_result,
        },
        probes::agent::is_execution_failure,
        shared::errors::{AppError, AppResult},
    },
};

/// Um item de `POST /api/probes/results`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbeResultPayload {
    pub monitor_id: i64,
    pub task_id: Option<String>,
    pub result: CheckResult,
}

pub use agent_protocol::probes::ProbeDiscoveryResultPayload;

/// Pré-carrega o `probe_id` de cada monitor do lote em uma única consulta
/// (evita N+1 por item recebido do probe).
async fn load_monitor_owners(
    ctx: &AppContext,
    payloads: &[ProbeResultPayload],
) -> AppResult<HashMap<i64, Option<i64>>> {
    let ids: Vec<i64> = {
        let mut seen = HashSet::with_capacity(payloads.len());
        payloads
            .iter()
            .map(|item| item.monitor_id)
            .filter(|id| seen.insert(*id))
            .collect()
    };
    let mut owners = HashMap::with_capacity(ids.len());
    for chunk in ids.chunks(400) {
        let rows: Vec<(i64, Option<i64>)> = monitors::Entity::find()
            .select_only()
            .column(monitors::Column::Id)
            .column(monitors::Column::ProbeId)
            .filter(monitors::Column::Id.is_in(chunk.to_vec()))
            .into_tuple()
            .all(&ctx.db)
            .await?;
        for (id, owner) in rows {
            owners.insert(id, owner);
        }
    }
    Ok(owners)
}

/// Diferença entre os relógios que não vale corrigir.
const CLOCK_SKEW_TOLERANCE_SECONDS: i64 = 2;

/// Quanto depois do despacho uma checagem ainda pode começar: a validade da
/// tarefa na fila mais a folga da execução.
const START_WINDOW_SECONDS: i64 = 300;

/// Até quando um resultado guardado pelo probe ainda usa o despacho como
/// referência; mais velho que isso, o identificador não é um instante crível.
const DISPATCH_MAX_AGE_DAYS: i64 = 30;

/// O instante em que a central despachou a tarefa, lido do identificador
/// (`task-<monitor>-<milissegundos>`, em `dispatcher::task_id`).
fn dispatched_at(
    task_id: Option<&str>,
    monitor_id: i64,
    now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    let millis = task_id?
        .strip_prefix(&format!("task-{monitor_id}-"))?
        .parse()
        .ok()?;
    DateTime::from_timestamp_millis(millis)
        .filter(|at| *at <= now && now - *at <= Duration::days(DISPATCH_MAX_AGE_DAYS))
}

/// Traz os horários do probe para o relógio da central.
///
/// O estado do monitor segue o resultado mais novo. Com o relógio do probe
/// adiantado, um resultado carimbado no futuro venceria todos os seguintes; com
/// ele atrasado, todos perderiam para o último e o monitor congelaria. A
/// checagem começa entre o despacho e a validade da tarefa e termina antes de
/// chegar aqui: o que sai disso é deslocado, mantendo a duração.
fn align_to_central_clock(
    result: &CheckResult,
    dispatched_at: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> CheckResult {
    let tolerance = Duration::seconds(CLOCK_SKEW_TOLERANCE_SECONDS);
    let mut shift = Duration::zero();
    if let Some(dispatched_at) = dispatched_at {
        let earliest = dispatched_at - tolerance;
        let latest = dispatched_at + Duration::seconds(START_WINDOW_SECONDS);
        if result.started_at < earliest || result.started_at > latest {
            shift = dispatched_at - result.started_at;
        }
    }
    if result.finished_at + shift > now + tolerance {
        shift = now - result.finished_at;
    }
    let mut aligned = result.clone();
    aligned.started_at += shift;
    aligned.finished_at += shift;
    aligned
}

/// Confere o dono, acerta o relógio e grava um resultado. `false` quando o
/// monitor foi apagado no meio do caminho.
async fn process_item(
    ctx: &AppContext,
    probe_id: i64,
    owners: &HashMap<i64, Option<i64>>,
    item: &ProbeResultPayload,
    now: DateTime<Utc>,
) -> AppResult<bool> {
    match owners.get(&item.monitor_id) {
        Some(Some(owner)) if *owner == probe_id => {}
        Some(_) => return Err(AppError::unauthorized("monitor não pertence a este probe")),
        None => return Err(AppError::not_found("monitor não encontrado")),
    }
    let mut result = align_to_central_clock(
        &item.result,
        dispatched_at(item.task_id.as_deref(), item.monitor_id, now),
        now,
    );
    if is_execution_failure(&result) {
        result.status = MonitorStatus::Unknown;
    }
    Ok(
        process_result(ctx, item.monitor_id, &result, Some(probe_id))
            .await?
            .is_some(),
    )
}

/// Um resultado cuja gravação alguém espera confirmar: o erro volta para quem
/// chamou decidir se tenta de novo. `now` é o instante em que ele chegou — o
/// mesmo em toda tentativa, porque o acerto de relógio depende dele.
///
/// # Errors
///
/// Monitor inexistente ou de outro probe, e erro do banco.
pub async fn receive_result(
    ctx: &AppContext,
    probe_id: i64,
    item: &ProbeResultPayload,
    now: DateTime<Utc>,
) -> AppResult<()> {
    let owners = load_monitor_owners(ctx, std::slice::from_ref(item)).await?;
    process_item(ctx, probe_id, &owners, item, now).await?;
    Ok(())
}

/// Processa um lote inteiro.
///
/// Uma falha por item é registrada e o laço segue: um resultado malformado — ou
/// um monitor apagado entre o despacho e o retorno — não pode descartar os
/// outros resultados do mesmo lote, que já custaram uma volta de rede.
///
/// # Errors
///
/// Nunca falha por causa de um item; devolve `Err` só se o próprio contexto
/// estiver inutilizável.
pub async fn receive_batch_results(
    ctx: &AppContext,
    probe_id: i64,
    payloads: &[ProbeResultPayload],
) -> AppResult<usize> {
    if payloads.is_empty() {
        return Ok(0);
    }
    let owners = load_monitor_owners(ctx, payloads).await?;
    let now = Utc::now();
    let mut processed = 0;
    for item in payloads {
        match process_item(ctx, probe_id, &owners, item, now).await {
            Ok(true) => processed += 1,
            Ok(false) => {
                tracing::debug!(
                    monitor_id = item.monitor_id,
                    probe_id,
                    "resultado descartado: monitor não existe mais"
                );
            }
            Err(error) => {
                tracing::warn!(
                    %error,
                    monitor_id = item.monitor_id,
                    probe_id,
                    "erro ao processar resultado do probe"
                );
            }
        }
    }
    Ok(processed)
}

/// Entrega à área que o trata cada retorno de varredura do probe (a Rede, pelo
/// `AgentCommandDispatcher` registrado). Como nos monitores, a falha de um item
/// é registrada e não descarta os outros.
///
/// # Errors
///
/// Nunca falha por causa de um item.
pub async fn receive_discovery_results(
    ctx: &AppContext,
    probe_id: i64,
    payloads: &[ProbeDiscoveryResultPayload],
) -> AppResult<()> {
    let dispatchers = AgentCommandDispatchers::from_context(ctx);
    for payload in payloads {
        let event = AgentEvent::DiscoveryResult {
            result: Box::new(payload.clone()),
        };
        if let Err(error) = dispatchers.receive(ctx, probe_id, &event).await {
            tracing::warn!(
                %error,
                run_id = payload.run_id,
                probe_id,
                "resultado de discovery do probe não processado"
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::probes::dispatcher;
    use serde_json::json;

    fn medido(inicio: DateTime<Utc>, duracao_ms: i64) -> CheckResult {
        CheckResult {
            success: true,
            status: MonitorStatus::Up,
            started_at: inicio,
            finished_at: inicio + Duration::milliseconds(duracao_ms),
            duration_ms: duracao_ms,
            message: None,
            metrics: Vec::new(),
            data: json!({}),
        }
    }

    #[test]
    fn horario_coerente_nao_e_mexido() {
        let now = Utc::now();
        let despacho = now - Duration::minutes(20);
        let original = medido(despacho + Duration::seconds(3), 40);
        let alinhado = align_to_central_clock(&original, Some(despacho), now);
        assert_eq!(alinhado.started_at, original.started_at);
        // Sem despacho conhecido, um resultado antigo do buffer fica como veio.
        let antigo = medido(now - Duration::days(2), 40);
        assert_eq!(
            align_to_central_clock(&antigo, None, now).started_at,
            antigo.started_at
        );
    }

    #[test]
    fn relogio_adiantado_ou_atrasado_volta_ao_despacho_com_a_mesma_duracao() {
        let now = Utc::now();
        let despacho = now - Duration::seconds(2);
        for desvio in [Duration::hours(3), Duration::hours(-3)] {
            let alinhado =
                align_to_central_clock(&medido(despacho + desvio, 40), Some(despacho), now);
            assert_eq!(alinhado.started_at, despacho);
            assert_eq!(
                alinhado.finished_at - alinhado.started_at,
                Duration::milliseconds(40)
            );
        }
        // Sem despacho, o futuro ainda não pode passar de agora.
        let futuro = align_to_central_clock(&medido(now + Duration::hours(3), 40), None, now);
        assert_eq!(futuro.finished_at, now);
    }

    #[test]
    fn o_despacho_sai_do_identificador_da_tarefa() {
        let now = DateTime::from_timestamp_millis(1_700_000_000_000).expect("instante");
        let id = dispatcher::task_id(7, now);
        assert_eq!(dispatched_at(Some(&id), 7, now), Some(now));
        assert_eq!(dispatched_at(Some(&id), 8, now), None, "outro monitor");
        assert_eq!(dispatched_at(Some("task-7-1"), 7, now), None, "não crível");
        assert_eq!(dispatched_at(None, 7, now), None);
    }

    #[test]
    fn o_payload_do_agente_e_lido_em_camel_case() {
        let payload: ProbeResultPayload = serde_json::from_value(json!({
            "monitorId": 7,
            "taskId": "task-7-1",
            "result": {
                "success": true,
                "status": "up",
                "startedAt": "2026-08-11T10:00:00Z",
                "finishedAt": "2026-08-11T10:00:01Z",
                "durationMs": 1000,
                "message": "ok",
                "metrics": [{ "name": "latency", "value": 12.5, "unit": "ms" }],
                "data": {}
            }
        }))
        .expect("payload do agente");
        assert_eq!(payload.monitor_id, 7);
        assert_eq!(payload.task_id.as_deref(), Some("task-7-1"));
        assert_eq!(payload.result.metrics[0].value, 12.5);
    }

    #[test]
    fn task_id_e_opcional() {
        let payload: ProbeResultPayload = serde_json::from_value(json!({
            "monitorId": 7,
            "result": {
                "success": false,
                "status": "down",
                "startedAt": "2026-08-11T10:00:00Z",
                "finishedAt": "2026-08-11T10:00:01Z",
                "durationMs": 0,
                "message": null,
                "metrics": [],
                "data": {}
            }
        }))
        .expect("payload sem taskId");
        assert!(payload.task_id.is_none());
    }

    #[test]
    fn resultado_de_discovery_le_hosts_em_camel_case() {
        let payload: ProbeDiscoveryResultPayload = serde_json::from_value(json!({
            "runId": 8,
            "taskId": "discovery-8",
            "hosts": [{
                "ipAddress": "10.8.0.2",
                "macAddress": null,
                "hostname": null,
                "mdnsName": null,
                "vendor": null,
                "deviceType": null,
                "openPorts": [22],
                "confidence": 20,
                "data": {}
            }],
            "error": null
        }))
        .expect("resultado discovery");
        assert_eq!(payload.run_id, 8);
        assert_eq!(payload.hosts[0].open_ports, vec![22]);
    }
}
