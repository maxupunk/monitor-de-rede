//! CRUD e acionamento manual dos monitores.

use axum::{extract::Query, http::HeaderMap, http::StatusCode, response::IntoResponse};
use chrono::{Local, Utc};
use loco_rs::prelude::*;
use netmonitor_core::monitoring::MonitorGroups;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, NotSet, QueryFilter, QueryOrder, Set};

use crate::{
    dtos::{
        monitors::{
            MonitorRunResponse, MonitorSnmpRunResponse, MonitorStats, MonitorUptimeResponse,
            MonitorWithStats,
        },
        resources::{MonitorInput, MonitorUpdate, MonitorsIndexQuery, PaginationQuery},
        saas::{HourlyHeatmapQuery, SaasProvisionRequest},
    },
    models::{monitor_results, monitors},
    services::{
        alerts::recovery,
        audit::{
            self, AuditAction, AuditActor, AuditChanges, AuditEntryInput, AuditService,
            ResourceType,
        },
        maintenance::resource_cleanup::ResourceCleanupService,
        monitoring::{
            contracts::{CheckResult, MonitorStatus},
            creation::{
                self as monitor_creation, build_configuration, canonical_snmp_interval,
                ensure_reach_allowed, ensure_supported_type,
            },
            device_status,
            execution_guard::{
                calculate_smart_timeout_seconds, effective_timeout_seconds, try_acquire_monitor,
            },
            heatmap::calculate_hourly_heatmap_in,
            managed::{self, ProposedMonitor},
            ping_diagnostics,
            presenter::{present_monitors, MonitorResultPresentation, RECENT_RESULTS_LIMIT},
            result_processor::process_result,
            rollup::measured_latency,
            runner::{run_monitor, RunOptions},
            saas::{get_saas_catalog, provision_saas_presets},
            scheduler::measure_on_probe,
            uptime::{uptime_for_monitor, uptime_percentage},
        },
        shared::{
            errors::{AppError, AppResult},
            pagination::paginate,
        },
    },
};

async fn index(
    State(ctx): State<AppContext>,
    Query(query): Query<MonitorsIndexQuery>,
) -> AppResult<Response> {
    let mut stmt = monitors::Entity::find().order_by_asc(monitors::Column::Name);
    let enabled_filter = query.enabled.or(query.is_enabled);
    if let Some(enabled) = enabled_filter {
        stmt = stmt.filter(monitors::Column::Enabled.eq(enabled));
    }
    if let Some(status) = query.status {
        stmt = stmt.filter(monitors::Column::Status.eq(status));
    }
    if let Some(kind) = query.monitor_type {
        stmt = stmt.filter(monitors::Column::Type.eq(kind));
    }
    if let Some(device_id) = query.device_id {
        stmt = stmt.filter(monitors::Column::DeviceId.eq(Some(device_id)));
    }
    let rows = stmt.all(&ctx.db).await?;
    Ok(format::json(
        present_monitors(&ctx.db, rows, RECENT_RESULTS_LIMIT).await?,
    )?)
}

async fn store(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Json(input): Json<MonitorInput>,
) -> AppResult<Response> {
    let row = monitor_creation::create(&ctx.db, input).await?;
    let mut response = present_monitors(&ctx.db, vec![row.clone()], RECENT_RESULTS_LIMIT).await?;
    let created_response = response.remove(0);

    let _ = AuditService::new(&ctx.db)
        .log(
            AuditActor::from_headers(&headers, &ctx.db)
                .await
                .unwrap_or_default(),
            AuditEntryInput {
                action: AuditAction::Create,
                resource_type: ResourceType::Monitor,
                resource_id: Some(row.id),
                resource_label: Some(row.name.clone()),
                description: Some(format!("Monitor '{}' ({}) criado", row.name, row.r#type)),
                changes: None,
            },
        )
        .await;

    Ok((StatusCode::CREATED, Json(created_response)).into_response())
}

async fn show(State(ctx): State<AppContext>, Path(id): Path<i64>) -> AppResult<Response> {
    let row = monitors::Entity::find_by_id(id)
        .one(&ctx.db)
        .await?
        .ok_or_else(|| AppError::not_found("Monitor não encontrado"))?;
    let presented = present_monitors(&ctx.db, vec![row], 100).await?.remove(0);
    // `recent_results` vem em ordem cronológica ascendente (`started_at ASC`).
    let latencies: Vec<f64> = presented
        .recent_results
        .iter()
        .filter_map(|result| measured_latency(&result.status, result.latency_ms))
        .collect();
    let total_checks = presented.recent_results.len();
    let count_status = |status: &str| {
        presented
            .recent_results
            .iter()
            .filter(|result| result.status == status)
            .count()
    };
    let up_checks = count_status("up");
    let down_checks = count_status("down");
    let view =
        serde_json::to_value(&presented).map_err(|error| AppError::Internal(error.into()))?;
    let stats = MonitorStats {
        avg_latency: (!latencies.is_empty())
            .then(|| (latencies.iter().sum::<f64>() / latencies.len() as f64).round() as i64),
        min_latency: latencies.iter().copied().reduce(f64::min),
        max_latency: latencies.iter().copied().reduce(f64::max),
        last_latency: latencies.last().copied(),
        uptime_percentage: uptime_percentage(up_checks as i64, down_checks as i64),
        total_checks,
        up_checks,
    };
    Ok(format::json(MonitorWithStats {
        monitor: view,
        stats,
    })?)
}

async fn update(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(body): Json<MonitorUpdate>,
) -> AppResult<Response> {
    let MonitorUpdate {
        input,
        clear_device,
        clear_probe,
    } = body;
    let current = monitors::Entity::find_by_id(id)
        .one(&ctx.db)
        .await?
        .ok_or_else(|| AppError::not_found("Monitor não encontrado"))?;
    let old_response = present_monitors(&ctx.db, vec![current.clone()], RECENT_RESULTS_LIMIT)
        .await?
        .remove(0);
    // O monitor gerenciado aceita ajuste de intervalo e "Executar agora", mas
    // não troca de tipo, alvo, probe nem desativação. A guarda vem antes de
    // qualquer validação de payload: recusar por regra de negócio é mais
    // informativo que recusar por tipo não suportado.
    managed::ensure_editable(
        &current,
        &ProposedMonitor {
            monitor_type: input
                .monitor_type
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty()),
            device_id: input.device_id,
            probe_id: input.probe_id,
            configuration: input.configuration.as_ref(),
            enabled: input.enabled.or(input.is_enabled),
        },
    )?;
    if let Some(kind_val) = input
        .monitor_type
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        ensure_supported_type(kind_val, Some(&current.r#type))?;
    }
    let kind = input
        .monitor_type
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(&current.r#type)
        .to_string();
    if let Some(name_val) = input.name.as_deref() {
        if name_val.contains('\n') || name_val.contains('\r') {
            return Err(AppError::validation(
                "Nome do monitor não pode conter quebra de linha.",
            ));
        }
    }
    if let Some(interval) = input.interval_seconds {
        if interval < 1 {
            return Err(AppError::validation(
                "O intervalo deve ser de pelo menos 1 segundo.",
            ));
        }
    }
    let name = input
        .name
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(&current.name)
        .to_string();
    let enabled = input
        .enabled
        .or(input.is_enabled)
        .unwrap_or(current.enabled);
    // O monitor gerenciado é do servidor: o vínculo dele não se desfaz.
    let managed = managed::is_managed(&current.r#type);
    let device_id = if clear_device && !managed {
        None
    } else {
        input.device_id.or(current.device_id)
    };
    let chosen_probe = if clear_probe && !managed {
        None
    } else {
        input.probe_id.or(current.probe_id)
    };
    // O par (dispositivo, tipo) **resultante** é o que precisa ser válido:
    // checar só o que o payload informou deixaria passar a troca de dispositivo
    // de um monitor de ping que já existia, e é exatamente esse o caminho que
    // devolveria o ping ao servidor depois de o boot tê-lo removido.
    ensure_reach_allowed(&ctx.db, device_id, &kind).await?;
    let interval_seconds = if kind.eq_ignore_ascii_case("snmp") {
        canonical_snmp_interval(&ctx.db, device_id, input.interval_seconds)
            .await?
            .unwrap_or_else(|| {
                input
                    .interval_seconds
                    .unwrap_or(current.interval_seconds)
                    .max(1)
            })
    } else {
        input
            .interval_seconds
            .unwrap_or(current.interval_seconds)
            .max(1)
    };
    let timeout_seconds = calculate_smart_timeout_seconds(&kind, interval_seconds)
        .min((interval_seconds - 1).max(1))
        .max(1);
    let probe_id = monitor_creation::default_probe(&ctx.db, &kind, chosen_probe).await?;
    let configuration = build_configuration(
        &kind,
        input.configuration,
        input.target.as_deref(),
        input.port,
        Some(&current.configuration),
    );
    // O que muda a medição vale na hora: sem isso, um monitor de uma hora só
    // conferiria o alvo novo (ou o intervalo menor) na próxima hora.
    let measures_differently = configuration != current.configuration
        || kind != current.r#type
        || probe_id != current.probe_id
        || interval_seconds != current.interval_seconds
        || (enabled && !current.enabled);
    let row = monitors::ActiveModel {
        id: Set(id),
        device_id: Set(device_id),
        probe_id: Set(probe_id),
        r#type: Set(kind.clone()),
        name: Set(name),
        configuration: Set(configuration),
        interval_seconds: Set(interval_seconds),
        timeout_seconds: Set(timeout_seconds),
        retry_count: Set(input.retry_count.unwrap_or(current.retry_count).max(0)),
        enabled: Set(enabled),
        // Regravar o status lido no começo desfaria o de uma checagem que
        // terminou no meio da edição.
        status: input.status.map_or(NotSet, Set),
        // Desligado, o horário nulo registra que foi uma escolha; editar um que
        // já estava desligado não a faz.
        next_run_at: if (enabled && measures_differently) || (!enabled && current.enabled) {
            Set(None)
        } else {
            NotSet
        },
        ..Default::default()
    }
    .update(&ctx.db)
    .await?;
    // Desabilitar um monitor cala a fonte do alerta: manter o evento aberto
    // deixaria a Central de Alertas apontando para algo que ninguém mais mede.
    if !enabled {
        recovery::resolve_alerts_for_monitor(&ctx, id, "Monitor desativado").await?;
    }
    if enabled != current.enabled || row.device_id != current.device_id {
        refresh_devices(&ctx, [current.device_id, row.device_id]).await?;
    }
    let mut output = present_monitors(&ctx.db, vec![row.clone()], RECENT_RESULTS_LIMIT).await?;
    let new_response = output.remove(0);

    let _ = AuditService::new(&ctx.db)
        .log(
            AuditActor::from_headers(&headers, &ctx.db)
                .await
                .unwrap_or_default(),
            AuditEntryInput {
                action: AuditAction::Update,
                resource_type: ResourceType::Monitor,
                resource_id: Some(row.id),
                resource_label: Some(row.name.clone()),
                description: Some(format!(
                    "Monitor '{}' ({}) atualizado",
                    row.name, row.r#type
                )),
                changes: Some(AuditChanges {
                    old: serde_json::to_value(old_response).ok(),
                    new: serde_json::to_value(new_response.clone()).ok(),
                }),
            },
        )
        .await;

    Ok(format::json(new_response)?)
}

async fn destroy(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> AppResult<Response> {
    let current = monitors::Entity::find_by_id(id)
        .one(&ctx.db)
        .await?
        .ok_or_else(|| AppError::not_found("Monitor não encontrado"))?;
    let old_response = present_monitors(&ctx.db, vec![current.clone()], RECENT_RESULTS_LIMIT)
        .await?
        .remove(0);
    let old_name = current.name.clone();
    let old_type = current.r#type.clone();
    managed::ensure_deletable(&current)?;
    // Resolver **antes** de apagar: o cleanup remove os `alert_events` do
    // monitor, e sem esta passagem a notificação de normalização nunca sairia.
    recovery::resolve_alerts_for_monitor(&ctx, id, "Monitor removido").await?;
    ResourceCleanupService::delete_monitor(&ctx.db, id).await?;
    refresh_devices(&ctx, [current.device_id]).await?;

    let _ = AuditService::new(&ctx.db)
        .log(
            AuditActor::from_headers(&headers, &ctx.db)
                .await
                .unwrap_or_default(),
            AuditEntryInput {
                action: AuditAction::Delete,
                resource_type: ResourceType::Monitor,
                resource_id: Some(id),
                resource_label: Some(old_name.clone()),
                description: Some(format!("Monitor '{}' ({}) excluído", old_name, old_type)),
                changes: Some(AuditChanges {
                    old: serde_json::to_value(old_response).ok(),
                    new: None,
                }),
            },
        )
        .await;

    Ok(StatusCode::NO_CONTENT.into_response())
}

/// O que o "Testar agora" responde enquanto o probe não mediu. Não é gravado.
fn pending_result(message: &str) -> CheckResult {
    let now = Utc::now();
    CheckResult {
        success: false,
        status: MonitorStatus::Unknown,
        started_at: now,
        finished_at: now,
        duration_ms: 0,
        message: Some(message.into()),
        metrics: Vec::new(),
        data: serde_json::json!({ "reason": "dispatched_to_probe" }),
    }
}

async fn run(State(ctx): State<AppContext>, Path(id): Path<i64>) -> AppResult<Response> {
    let monitor = monitors::Entity::find_by_id(id)
        .one(&ctx.db)
        .await?
        .ok_or_else(|| AppError::not_found("Monitor não encontrado"))?;
    // Monitores que uma área executa em grupo (o SNMP de um dispositivo: uma
    // coleta só) são testados pelo grupo inteiro.
    if let Some(results) = MonitorGroups::from_context(&ctx)
        .run_now(&ctx, &monitor)
        .await
    {
        let results = results?;
        let selected = results
            .iter()
            .find(|(monitor_id, _)| *monitor_id == monitor.id)
            .map(|(_, result)| result.clone())
            .ok_or_else(|| AppError::not_found("Monitor SNMP não encontrado no dispositivo"))?;
        for (monitor_id, result) in results {
            process_result(&ctx, monitor_id, &result, None).await?;
        }
        return Ok(format::json(MonitorSnmpRunResponse {
            message: "Coleta SNMP consolidada do dispositivo concluída com sucesso".into(),
            result: selected,
        })?);
    }
    let _guard = try_acquire_monitor(monitor.id).ok_or_else(|| {
        AppError::conflict("Uma verificação para este monitor já está em andamento")
    })?;
    let execution_configuration = ping_diagnostics::prepare_configuration(&ctx, &monitor).await?;
    let timeout_ms =
        effective_timeout_seconds(monitor.timeout_seconds, monitor.interval_seconds) as u64 * 1000;
    let result = if let Some(probe_id) = monitor.probe_id {
        // Quem mede é o probe: medir daqui gravaria a visão da central — em
        // geral, uma queda — como se fosse a dele.
        let measured = measure_on_probe(
            &ctx,
            &monitor,
            probe_id,
            &execution_configuration,
            timeout_ms,
        )
        .await?;
        let Some(result) = measured else {
            let message =
                "Verificação enviada ao agente; o resultado aparece assim que ele responder";
            return Ok(format::json(MonitorRunResponse {
                message: message.into(),
                result: pending_result(message),
            })?);
        };
        result
    } else {
        run_monitor(
            &ctx,
            &monitor.r#type,
            &execution_configuration,
            RunOptions {
                timeout_ms: Some(timeout_ms),
            },
        )
        .await?
    };
    process_result(&ctx, monitor.id, &result, monitor.probe_id).await?;
    Ok(format::json(MonitorRunResponse {
        message: format!(
            "Execução manual do monitor #{} concluída com sucesso",
            monitor.id
        ),
        result,
    })?)
}

/// Recalcula os dispositivos que ganharam ou perderam um monitor.
async fn refresh_devices(
    ctx: &AppContext,
    device_ids: impl IntoIterator<Item = Option<i64>>,
) -> AppResult<()> {
    for device_id in device_ids.into_iter().flatten() {
        device_status::refresh_after_monitor_change(ctx, device_id).await?;
    }
    Ok(())
}

async fn toggle(
    ctx: AppContext,
    headers: HeaderMap,
    id: i64,
    enabled: bool,
) -> AppResult<Response> {
    let current = monitors::Entity::find_by_id(id)
        .one(&ctx.db)
        .await?
        .ok_or_else(|| AppError::not_found("Monitor não encontrado"))?;
    managed::ensure_editable(
        &current,
        &ProposedMonitor {
            enabled: Some(enabled),
            ..Default::default()
        },
    )?;
    let mut active: monitors::ActiveModel = current.clone().into();
    active.enabled = Set(enabled);
    if !enabled || !current.enabled {
        // Como no `PUT`: um monitor de uma hora só voltaria a medir na próxima.
        // Ao desligar, o nulo registra a escolha de quem desligou — inclusive
        // a de um que o sistema já tinha pausado.
        active.next_run_at = Set(None);
    }
    let row = active.update(&ctx.db).await?;
    // Desabilitar cala a fonte do alerta: manter o evento aberto deixaria a
    // Central de Alertas apontando para algo que ninguém mais mede.
    if !enabled {
        recovery::resolve_alerts_for_monitor(&ctx, id, "Monitor desativado").await?;
    }
    refresh_devices(&ctx, [row.device_id]).await?;
    if enabled != current.enabled {
        audit::record(
            &ctx.db,
            &headers,
            AuditAction::Update,
            ResourceType::Monitor,
            (row.id, &row.name),
            if enabled {
                "Reativou o monitor"
            } else {
                "Pausou o monitor"
            },
        )
        .await;
    }
    let mut output = present_monitors(&ctx.db, vec![row], RECENT_RESULTS_LIMIT).await?;
    Ok(format::json(output.remove(0))?)
}

async fn enable(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> AppResult<Response> {
    toggle(ctx, headers, id, true).await
}
async fn disable(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> AppResult<Response> {
    toggle(ctx, headers, id, false).await
}

async fn results(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
    Query(query): Query<PaginationQuery>,
) -> AppResult<Response> {
    monitors::Entity::find_by_id(id)
        .one(&ctx.db)
        .await?
        .ok_or_else(|| AppError::not_found("Monitor não encontrado"))?;
    let page = query.page.unwrap_or(1);
    let limit = query.limit.unwrap_or(20);
    let data = paginate(
        &ctx.db,
        monitor_results::Entity::find()
            .filter(monitor_results::Column::MonitorId.eq(id))
            .order_by_desc(monitor_results::Column::StartedAt),
        page,
        limit,
        MonitorResultPresentation::from,
    )
    .await?;
    Ok(format::json(data)?)
}

/// Histórico de alertas do monitor (§7.6), sempre paginado.
async fn alerts(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
    Query(query): Query<PaginationQuery>,
) -> AppResult<Response> {
    monitors::Entity::find_by_id(id)
        .one(&ctx.db)
        .await?
        .ok_or_else(|| AppError::not_found("Monitor não encontrado"))?;
    Ok(format::json(
        crate::controllers::alerts::alerts_for_monitor(&ctx, id, &query).await?,
    )?)
}

/// Uptime do monitor em uma janela de horas (padrão 24h).
async fn uptime(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
    Query(query): Query<crate::dtos::resources::MonitorUptimeQuery>,
) -> AppResult<Response> {
    monitors::Entity::find_by_id(id)
        .one(&ctx.db)
        .await?
        .ok_or_else(|| AppError::not_found("Monitor não encontrado"))?;
    let hours = query.hours.map(|value| value.clamp(1, 720)).unwrap_or(24);
    let stats = uptime_for_monitor(&ctx.db, id, hours).await?;
    Ok(format::json(MonitorUptimeResponse {
        monitor_id: id,
        hours,
        uptime_percentage: stats.uptime_percentage,
        total_checks: stats.total_checks,
        up_checks: stats.up_checks,
        down_checks: stats.down_checks,
        unknown_checks: stats.unknown_checks,
        avg_latency_ms: stats.avg_latency_ms,
    })?)
}

/// Linha de base estatística e detecção de anomalias do monitor (§2.3.3).
async fn baseline_stats(State(ctx): State<AppContext>, Path(id): Path<i64>) -> AppResult<Response> {
    let monitor = monitors::Entity::find_by_id(id)
        .one(&ctx.db)
        .await?
        .ok_or_else(|| AppError::not_found("Monitor não encontrado"))?;

    let crate::services::alerts::baseline::BaselineSnapshot {
        baseline,
        enriched,
        current,
        latest: latest_result,
    } = crate::services::alerts::AlertMemory::from_context(&ctx)
        .baselines()
        .snapshot(&ctx.db, id)
        .await?;
    let latency_ms = current.latency_ms;
    let packet_loss = current.packet_loss_percent;
    let uptime_percent = current.uptime_percent;

    let adaptive_latency = match crate::services::alerts::adaptive_latency::assess(
        &ctx.db,
        &monitor,
        &baseline,
        latency_ms,
        latest_result
            .as_ref()
            .map_or_else(Utc::now, |result| result.finished_at.with_timezone(&Utc)),
    )
    .await
    {
        Ok(assessment) => assessment,
        Err(error) => {
            tracing::warn!(%error, monitor_id = id, "falha ao calcular diagnóstico adaptativo");
            crate::services::alerts::adaptive_latency::Assessment::fail_open(latency_ms)
        }
    };

    Ok(format::json(serde_json::json!({
        "monitorId": id,
        "monitorName": monitor.name,
        "monitorType": monitor.r#type,
        "hasSufficientData": !enriched.is_empty(),
        "baseline": enriched,
        "current": {
            "latencyMs": latency_ms,
            "packetLossPercent": packet_loss,
            "uptimePercent": uptime_percent,
        },
        "adaptiveLatency": adaptive_latency,
    }))?)
}

/// Catálogo de presets de serviços SaaS e estado atual (§2.2.2).
async fn saas_presets(State(ctx): State<AppContext>) -> AppResult<Response> {
    let catalog = get_saas_catalog(&ctx.db).await?;
    Ok(format::json(catalog)?)
}

/// Provisionamento em lote ou individual de serviços SaaS (§2.2.2).
async fn saas_provision(
    State(ctx): State<AppContext>,
    Json(input): Json<SaasProvisionRequest>,
) -> AppResult<Response> {
    let res = provision_saas_presets(&ctx, input).await?;
    Ok(format::json(res)?)
}

/// Matriz de calor horária de latência (§2.2.2), nos dias e horas do operador
/// (o fuso da instalação).
async fn hourly_heatmap(
    State(ctx): State<AppContext>,
    Query(query): Query<HourlyHeatmapQuery>,
) -> AppResult<Response> {
    let res = calculate_hourly_heatmap_in(&ctx.db, query, &Local, Utc::now()).await?;
    Ok(format::json(res)?)
}

/// Série temporal de latência e perda de pacotes agrupada.
async fn timeseries(
    State(ctx): State<AppContext>,
    Query(query): Query<crate::dtos::monitors::MonitorTimeSeriesQuery>,
) -> AppResult<Response> {
    let res = crate::services::monitoring::timeseries::calculate_monitor_timeseries(&ctx.db, query)
        .await?;
    Ok(format::json(res)?)
}

pub fn routes() -> Routes {
    Routes::new()
        .prefix("/monitors")
        .add("/", get(index).post(store))
        .add("/saas/presets", get(saas_presets))
        .add("/saas/provision", post(saas_provision))
        .add("/hourly-heatmap", get(hourly_heatmap))
        .add("/timeseries", get(timeseries))
        .add("/{id}", get(show).put(update).delete(destroy))
        .add("/{id}/run", post(run))
        .add("/{id}/enable", post(enable))
        .add("/{id}/disable", post(disable))
        .add("/{id}/results", get(results))
        .add("/{id}/alerts", get(alerts))
        .add("/{id}/uptime", get(uptime))
        .add("/{id}/baseline", get(baseline_stats))
}
