//! Checker SNMP para uptime, estado RFC 2863 e contadores de interface.

use chrono::Utc;
use serde::Deserialize;

use crate::snmp::{
    client::{SnmpClient, SnmpConfig, SnmpError, SnmpVersion},
    collectors::{
        collect_cpu, collect_memory, interface_monitor_status, status_label, OID_SYS_UPTIME,
    },
    profiles::{format_sensor_value, NO_READING},
};
use agent_protocol::monitoring::{CheckMetric, CheckResult, MonitorStatus};
use netmonitor_core::{
    monitoring::{parse_config, series, Checker, MonitorChecker},
    shared::errors::AppResult,
};

const OID_IF_DESCR: &str = "1.3.6.1.2.1.2.2.1.2";
const OID_IF_NAME: &str = "1.3.6.1.2.1.31.1.1.1.1";
const OID_IF_ADMIN_STATUS: &str = "1.3.6.1.2.1.2.2.1.7";
const OID_IF_OPER_STATUS: &str = "1.3.6.1.2.1.2.2.1.8";
const OID_IF_IN_OCTETS: &str = "1.3.6.1.2.1.2.2.1.10";
const OID_IF_OUT_OCTETS: &str = "1.3.6.1.2.1.2.2.1.16";
const OID_IF_HC_IN_OCTETS: &str = "1.3.6.1.2.1.31.1.1.1.6";
const OID_IF_HC_OUT_OCTETS: &str = "1.3.6.1.2.1.31.1.1.1.10";

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnmpCheckerConfig {
    pub host: String,
    #[serde(default = "default_version")]
    pub version: String,
    #[serde(default = "default_community")]
    pub community: String,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub auth_protocol: Option<String>,
    #[serde(default)]
    pub auth_key: Option<String>,
    #[serde(default)]
    pub priv_protocol: Option<String>,
    #[serde(default)]
    pub priv_key: Option<String>,
    #[serde(default)]
    pub context_name: Option<String>,
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default = "default_timeout")]
    pub timeout_ms: u64,
    #[serde(default)]
    pub metric: Option<String>,
    #[serde(default)]
    pub if_index: Option<i32>,
    #[serde(default)]
    pub if_name: Option<String>,
    #[serde(default)]
    pub oid: Option<String>,
    #[serde(default)]
    pub sensor_key: Option<String>,
    #[serde(default)]
    pub scale: Option<f64>,
    #[serde(default)]
    pub unit: Option<String>,
    #[serde(default)]
    pub data_type: Option<String>,
    #[serde(default)]
    pub states: Option<std::collections::HashMap<String, crate::snmp::profiles::SensorStateSpec>>,
}
fn default_version() -> String {
    "v2c".into()
}
fn default_community() -> String {
    "public".into()
}
const fn default_port() -> u16 {
    161
}
const fn default_timeout() -> u64 {
    4_000
}

struct SnmpObservation {
    metric: String,
    status: MonitorStatus,
    metrics: Vec<CheckMetric>,
    data: serde_json::Value,
}

pub struct SnmpChecker;
#[async_trait::async_trait]
impl Checker for SnmpChecker {
    type Config = SnmpCheckerConfig;

    async fn execute(&self, config: Self::Config) -> CheckResult {
        let started_at = Utc::now();
        let result = execute_query(&config).await;
        let finished_at = Utc::now();
        match result {
            Ok(observation) => CheckResult {
                success: matches!(
                    observation.status,
                    MonitorStatus::Up | MonitorStatus::Disabled
                ),
                status: observation.status,
                started_at,
                finished_at,
                duration_ms: (finished_at - started_at).num_milliseconds().max(0),
                message: Some(format!("Consulta SNMP {} concluida", observation.metric)),
                metrics: observation.metrics,
                data: observation.data,
            },
            Err(error) => check_result_from_snmp_error(error, started_at, finished_at),
        }
    }
}

fn check_result_from_snmp_error(
    error: SnmpError,
    started_at: chrono::DateTime<Utc>,
    finished_at: chrono::DateTime<Utc>,
) -> CheckResult {
    let status = if matches!(error, SnmpError::Timeout) {
        MonitorStatus::Unknown
    } else {
        MonitorStatus::Down
    };
    CheckResult {
        success: false,
        status,
        started_at,
        finished_at,
        duration_ms: (finished_at - started_at).num_milliseconds().max(0),
        message: Some(format!("Falha na consulta SNMP: {error}")),
        metrics: vec![],
        data: serde_json::json!({}),
    }
}

async fn execute_query(config: &SnmpCheckerConfig) -> Result<SnmpObservation, SnmpError> {
    let version = SnmpVersion::parse(&config.version)
        .ok_or_else(|| SnmpError::InvalidConfig("Versão SNMP inválida".into()))?;
    let client = SnmpClient::new(SnmpConfig {
        host: config.host.clone(),
        version,
        community: config.community.clone(),
        username: config.username.clone(),
        auth_protocol: config.auth_protocol.clone(),
        auth_key: config.auth_key.clone(),
        priv_protocol: config.priv_protocol.clone(),
        priv_key: config.priv_key.clone(),
        context_name: config.context_name.clone(),
        port: config.port,
        timeout_ms: config.timeout_ms,
    });
    let metric = config.metric.as_deref().unwrap_or("uptime");
    match metric {
        "interface_status" | "status" => interface_status(&client, config, metric).await,
        "traffic" | "interface_traffic" => interface_traffic(&client, config).await,
        "uptime" => uptime(&client).await,
        "cpu_usage" => cpu_usage(&client).await,
        "memory_usage" => memory_usage(&client).await,
        "sensor" => sensor_metric(&client, config).await,
        _ => Err(SnmpError::InvalidConfig("Métrica SNMP inválida".into())),
    }
}

async fn uptime(client: &SnmpClient) -> Result<SnmpObservation, SnmpError> {
    let values = client.get(&[OID_SYS_UPTIME]).await?;
    let value = value(&values, OID_SYS_UPTIME)?;
    Ok(SnmpObservation {
        metric: "uptime".into(),
        status: MonitorStatus::Up,
        metrics: vec![CheckMetric {
            name: "snmp_uptime".into(),
            value: value as f64,
            unit: "ticks".into(),
        }],
        data: serde_json::json!({}),
    })
}

async fn cpu_usage(client: &SnmpClient) -> Result<SnmpObservation, SnmpError> {
    let cpu = collect_cpu(client).await?;
    let usage = cpu
        .usage_percent
        .ok_or_else(|| SnmpError::InvalidConfig("O agente SNMP não informou uso de CPU".into()))?;
    Ok(SnmpObservation {
        metric: "cpu_usage".into(),
        status: MonitorStatus::Up,
        metrics: vec![CheckMetric {
            name: "cpu_usage".into(),
            value: usage,
            unit: "percent".into(),
        }],
        data: serde_json::json!({}),
    })
}

async fn memory_usage(client: &SnmpClient) -> Result<SnmpObservation, SnmpError> {
    let memory = collect_memory(client).await?;
    let usage = memory.used_percent.ok_or_else(|| {
        SnmpError::InvalidConfig("O agente SNMP não informou memória total e disponível".into())
    })?;
    let mut metrics = vec![CheckMetric {
        name: series::MEMORY_USAGE.into(),
        value: usage,
        unit: "percent".into(),
    }];
    #[allow(clippy::cast_precision_loss)]
    if let Some(used_kb) = memory.used_kb {
        metrics.push(CheckMetric {
            name: series::MEMORY_USED_BYTES.into(),
            value: used_kb.saturating_mul(1024) as f64,
            unit: "bytes".into(),
        });
    }
    #[allow(clippy::cast_precision_loss)]
    if let Some(total_kb) = memory.total_kb {
        metrics.push(CheckMetric {
            name: series::MEMORY_TOTAL_BYTES.into(),
            value: total_kb.saturating_mul(1024) as f64,
            unit: "bytes".into(),
        });
    }
    Ok(SnmpObservation {
        metric: "memory_usage".into(),
        status: MonitorStatus::Up,
        metrics,
        data: serde_json::json!({
            "totalKb": memory.total_kb,
            "usedKb": memory.used_kb,
        }),
    })
}

async fn sensor_metric(
    client: &SnmpClient,
    config: &SnmpCheckerConfig,
) -> Result<SnmpObservation, SnmpError> {
    let oid = config.oid.as_deref().ok_or_else(|| {
        SnmpError::InvalidConfig("OID SNMP obrigatório para monitor de sensor".into())
    })?;
    let values = client.get(&[oid]).await?;
    let raw_opt = values
        .get(oid)
        .and_then(|v| v.as_ref())
        .and_then(|v| v.float());
    let scale = config.scale.unwrap_or(1.0);
    let unit = config.unit.clone().unwrap_or_default();
    let sensor_name = config
        .sensor_key
        .clone()
        .unwrap_or_else(|| "sensor_value".into());

    let (val, formatted) = match raw_opt {
        Some(raw) => {
            let scaled = raw * scale;
            let fmt = format_sensor_value(raw, scaled, &unit, config.states.as_ref());
            (Some(scaled), Some(fmt))
        }
        None => {
            let text = values
                .get(oid)
                .and_then(|v| v.as_ref())
                .map(|v| v.text())
                .filter(|t| !t.is_empty());
            (None, text)
        }
    };
    // Sem leitura nenhuma o sensor não está no ar, e zero seria uma medição
    // inventada. Leitura em texto ("OK") vale como resposta, sem série.
    let status = if formatted.is_some() {
        MonitorStatus::Up
    } else {
        MonitorStatus::Down
    };

    Ok(SnmpObservation {
        metric: sensor_name.clone(),
        status,
        metrics: val
            .map(|value| CheckMetric {
                name: sensor_name,
                value,
                unit: unit.clone(),
            })
            .into_iter()
            .collect(),
        data: serde_json::json!({
            "reading": formatted.unwrap_or_else(|| NO_READING.into()),
            "unit": unit,
            "dataType": config.data_type.as_deref().unwrap_or("float"),
            "value": val,
            "raw": raw_opt,
        }),
    })
}

async fn interface_status(
    client: &SnmpClient,
    config: &SnmpCheckerConfig,
    metric: &str,
) -> Result<SnmpObservation, SnmpError> {
    let index = resolve_interface_index(client, config).await?;
    let admin_oid = format!("{OID_IF_ADMIN_STATUS}.{index}");
    let oper_oid = format!("{OID_IF_OPER_STATUS}.{index}");
    let values = client.get(&[&admin_oid, &oper_oid]).await?;
    let admin = value(&values, &admin_oid)?;
    let oper = value(&values, &oper_oid)?;
    Ok(SnmpObservation {
        metric: metric.into(),
        status: interface_monitor_status(admin, oper),
        metrics: vec![
            CheckMetric {
                name: "if_admin_status".into(),
                value: admin as f64,
                unit: "value".into(),
            },
            CheckMetric {
                name: "if_oper_status".into(),
                value: oper as f64,
                unit: "value".into(),
            },
        ],
        data: serde_json::json!({
            "ifName": config.if_name,
            "ifIndex": index,
            "adminStatus": status_label(admin),
            "operStatus": status_label(oper),
        }),
    })
}

async fn interface_traffic(
    client: &SnmpClient,
    config: &SnmpCheckerConfig,
) -> Result<SnmpObservation, SnmpError> {
    let index = resolve_interface_index(client, config).await?;
    let hc_in = format!("{OID_IF_HC_IN_OCTETS}.{index}");
    let hc_out = format!("{OID_IF_HC_OUT_OCTETS}.{index}");
    let low_in = format!("{OID_IF_IN_OCTETS}.{index}");
    let low_out = format!("{OID_IF_OUT_OCTETS}.{index}");
    let values = client.get(&[&hc_in, &hc_out, &low_in, &low_out]).await?;
    let high_capacity = values
        .get(&hc_in)
        .and_then(Option::as_ref)
        .and_then(|v| v.number())
        .zip(
            values
                .get(&hc_out)
                .and_then(Option::as_ref)
                .and_then(|v| v.number()),
        );
    let (in_octets, out_octets, bits) = if let Some((in_octets, out_octets)) = high_capacity {
        (in_octets, out_octets, 64)
    } else {
        (value(&values, &low_in)?, value(&values, &low_out)?, 32)
    };
    Ok(SnmpObservation {
        metric: "traffic".into(),
        status: MonitorStatus::Up,
        metrics: vec![
            CheckMetric {
                name: if bits == 64 {
                    "ifHCInOctets"
                } else {
                    "ifInOctets"
                }
                .into(),
                value: in_octets as f64,
                unit: "bytes".into(),
            },
            CheckMetric {
                name: if bits == 64 {
                    "ifHCOutOctets"
                } else {
                    "ifOutOctets"
                }
                .into(),
                value: out_octets as f64,
                unit: "bytes".into(),
            },
        ],
        data: serde_json::json!({ "ifName": config.if_name, "ifIndex": index, "counterBits": bits }),
    })
}

async fn resolve_interface_index(
    client: &SnmpClient,
    config: &SnmpCheckerConfig,
) -> Result<i32, SnmpError> {
    let configured = config.if_index.filter(|index| *index > 0);
    let Some(target_name) = config
        .if_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        if let Some(index) = configured {
            return Ok(index);
        }
        return Err(SnmpError::InvalidConfig(
            "ifIndex ou ifName é obrigatório".into(),
        ));
    };

    // O índice não é identidade (RFC 2863): depois de um reboot ele pode ser de
    // outra porta. Só vale direto quando o nome gravado confere.
    if let Some(index) = configured {
        let descr = format!("{OID_IF_DESCR}.{index}");
        let name = format!("{OID_IF_NAME}.{index}");
        let names = client.get(&[&descr, &name]).await?;
        let mut known = names
            .values()
            .flatten()
            .map(|value| value.text())
            .filter(|text| !text.trim().is_empty())
            .peekable();
        if known.peek().is_none() || known.any(|text| text.trim().eq_ignore_ascii_case(target_name))
        {
            return Ok(index);
        }
    }

    let (base_descr, x_name) = tokio::join!(client.walk(OID_IF_DESCR), client.walk(OID_IF_NAME));
    let entries = x_name
        .unwrap_or_default()
        .into_iter()
        .chain(base_descr.unwrap_or_default());
    for entry in entries {
        if let Some((_, index)) = crate::snmp::collectors::oid_column_and_index(&entry.oid) {
            let name = entry.value.text();
            if name.trim().eq_ignore_ascii_case(target_name) {
                return Ok(index);
            }
        }
    }
    Err(SnmpError::InvalidConfig(format!(
        "Interface '{target_name}' não encontrada no agente SNMP"
    )))
}

fn value(
    values: &std::collections::BTreeMap<String, Option<crate::snmp::client::SnmpValue>>,
    oid: &str,
) -> Result<u64, SnmpError> {
    values
        .get(oid)
        .and_then(Option::as_ref)
        .and_then(|item| item.number())
        .ok_or_else(|| SnmpError::Oid(format!("OID {oid} não retornou valor numérico")))
}

/// Tipo do monitor SNMP (`monitors.type`).
pub const SNMP_MONITOR: &str = netmonitor_core::devices::snmp_credentials::SNMP_MONITOR_KIND;

/// O monitor `snmp` no registro do núcleo (ADR 017, `MonitorChecker`): roda
/// na central e no agente (monitor com `probe_id`), como antes.
pub struct SnmpMonitor;

#[async_trait::async_trait]
impl MonitorChecker for SnmpMonitor {
    fn kind(&self) -> &'static str {
        SNMP_MONITOR
    }

    async fn check(&self, configuration: &serde_json::Value) -> AppResult<CheckResult> {
        Ok(SnmpChecker
            .execute(parse_config::<SnmpCheckerConfig>(
                configuration,
                SNMP_MONITOR,
            )?)
            .await)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interface_desabilitada_nao_gera_alarme() {
        assert_eq!(interface_monitor_status(2, 2), MonitorStatus::Disabled);
    }

    #[test]
    fn mapeia_estado_operacional_rfc_2863() {
        assert_eq!(interface_monitor_status(1, 1), MonitorStatus::Up);
        assert_eq!(interface_monitor_status(1, 2), MonitorStatus::Down);
        assert_eq!(interface_monitor_status(1, 7), MonitorStatus::Warning);
    }

    #[test]
    fn timeout_snmp_gera_resultado_unknown() {
        let started_at = Utc::now();
        let result = check_result_from_snmp_error(SnmpError::Timeout, started_at, started_at);
        assert_eq!(result.status, MonitorStatus::Unknown);
        assert!(!result.success);
        assert!(result
            .message
            .as_deref()
            .expect("mensagem presente")
            .contains("Tempo esgotado na consulta SNMP"));
    }

    #[test]
    fn outros_erros_snmp_geram_resultado_down() {
        let started_at = Utc::now();
        let result = check_result_from_snmp_error(
            SnmpError::Network("host inalcançável".into()),
            started_at,
            started_at,
        );
        assert_eq!(result.status, MonitorStatus::Down);
        assert!(!result.success);
    }

    use crate::snmp::test_agent::{text, TestAgent};
    use async_snmp::Value;

    async fn executa(agent: &TestAgent, extra: serde_json::Value) -> CheckResult {
        let mut config = serde_json::json!({
            "host": "127.0.0.1", "port": agent.port, "timeoutMs": 500
        });
        config
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        SnmpChecker
            .execute(serde_json::from_value(config).unwrap())
            .await
    }

    #[tokio::test]
    async fn sensor_negativo_ou_decimal_nao_perde_sinal_nem_fracao() {
        let agent = TestAgent::start(&[
            ("1.3.6.1.4.1.9999.1.0", Value::Integer(-5)),
            ("1.3.6.1.4.1.9999.2.0", text("24.7")),
        ])
        .await;
        for (oid, esperado) in [
            ("1.3.6.1.4.1.9999.1.0", -5.0),
            ("1.3.6.1.4.1.9999.2.0", 24.7),
        ] {
            let result = executa(
                &agent,
                serde_json::json!({"metric": "sensor", "sensorKey": "temp", "oid": oid}),
            )
            .await;
            assert_eq!(result.metrics[0].value, esperado, "{oid}");
        }
    }

    /// Sensor sem leitura não é "0 e no ar": sairia do gráfico como medição.
    #[tokio::test]
    async fn sensor_sem_leitura_nao_inventa_zero() {
        let agent = TestAgent::start(&[("1.3.6.1.4.1.9999.1.0", Value::Integer(5))]).await;
        let result = executa(
            &agent,
            serde_json::json!({
                "metric": "sensor", "sensorKey": "temp", "oid": "1.3.6.1.4.1.9999.7.0"
            }),
        )
        .await;
        assert_eq!(result.status, MonitorStatus::Down);
        assert!(result.metrics.is_empty());
    }

    /// Agente que devolve o nome vazio não desmente o índice gravado: a
    /// descoberta deu à porta um rótulo que não existe no equipamento.
    #[tokio::test]
    async fn nome_vazio_no_agente_nao_derruba_o_monitor() {
        let agent = TestAgent::start(&[
            ("1.3.6.1.2.1.2.2.1.2.7", text("")),
            ("1.3.6.1.2.1.2.2.1.7.7", Value::Integer(1)),
            ("1.3.6.1.2.1.2.2.1.8.7", Value::Integer(1)),
        ])
        .await;
        let result = executa(
            &agent,
            serde_json::json!({
                "metric": "interface_status", "ifIndex": 7, "ifName": "eth7"
            }),
        )
        .await;
        assert_eq!(result.status, MonitorStatus::Up, "{:?}", result.message);
    }

    /// Depois de um reboot o índice gravado pode ser de outra porta.
    #[tokio::test]
    async fn indice_que_mudou_de_dono_e_reencontrado_pelo_nome() {
        let agent = TestAgent::start(&[
            ("1.3.6.1.2.1.2.2.1.2.3", text("ether3")),
            ("1.3.6.1.2.1.2.2.1.2.9", text("pppoe-wan")),
            ("1.3.6.1.2.1.2.2.1.7.3", Value::Integer(1)),
            ("1.3.6.1.2.1.2.2.1.7.9", Value::Integer(1)),
            ("1.3.6.1.2.1.2.2.1.8.3", Value::Integer(1)),
            ("1.3.6.1.2.1.2.2.1.8.9", Value::Integer(2)),
        ])
        .await;
        let result = executa(
            &agent,
            serde_json::json!({
                "metric": "interface_status", "ifIndex": 3, "ifName": "pppoe-wan"
            }),
        )
        .await;
        assert_eq!(result.status, MonitorStatus::Down);
        assert_eq!(result.data["ifIndex"], 9);
    }
}
