//! Purga de dados antigos (§8.13), executada de hora em hora pelo scheduler.
//!
//! O que é apagado aqui é histórico técnico com valor decrescente: o outbox de
//! eventos só serve ao relay dos últimos minutos, e resultados/métricas de
//! meses atrás não são consultados por tela nenhuma. Sem isso, `metrics` e
//! `monitor_results` crescem sem teto — são séries temporais gravadas a cada
//! ciclo de cada monitor.
//!
//! A Fase 4 do roadmap de alertas inteligentes acrescentou `alert_events` e
//! `notification_outbox` à lista. As duas cresciam sem teto pelo mesmo motivo
//! das outras, com um cuidado a mais: **evento aberto nunca é apagado**. Só o
//! que já foi resolvido envelhece — purgar um episódio em curso apagaria da
//! Central um alerta que o operador ainda precisa ver.
//!
//! As tabelas das áreas (o histórico dos testes de enlace, da Rede) têm a
//! retenção delas, contribuída como [`netmonitor_core::routines::RetentionJob`]
//! e chamada logo depois desta, no mesmo ciclo ([`prune_areas`]). As do núcleo
//! com prazo ajustável na tela ([`super::history_retention`]) entram por lá.

use chrono::{Duration, Utc};
use sea_orm::{ColumnTrait, Condition, ConnectionTrait, EntityTrait, QueryFilter, QuerySelect};

use netmonitor_core::routines::AreaRoutines;

use crate::{
    models::_entities::{
        alert_events, audit_logs, discovery_runs, event_outbox, metrics, monitor_results,
        notification_outbox, plugin_runs, scheduled_task_runs,
    },
    services::{alerts::contracts::AlertStatus, shared::errors::AppResult, telemetry},
};

/// O outbox não é histórico: a linha serve ao aviso entre processos (o evento
/// grande vai por ela) e à releitura de quem perdeu a escuta por alguns
/// instantes (ADR 025). Meia hora é folga de sobra para os dois.
pub const OUTBOX_RETENTION_MINUTES: i64 = 30;

pub const DEFAULT_RETENTION_MONITOR_RESULTS_DAYS: i64 = 14;
pub const DEFAULT_RETENTION_METRICS_DAYS: i64 = 30;
pub const DEFAULT_RETENTION_DISCOVERY_DAYS: i64 = 7;
/// Três meses de episódios resolvidos. É bem mais generoso que as séries
/// temporais de propósito: `alert_events` é o histórico de **incidentes**, a
/// tabela que responde "quantas vezes este link caiu neste trimestre" — e ela
/// cresce por evento, não por ciclo de checagem.
pub const DEFAULT_RETENTION_ALERT_EVENTS_DAYS: i64 = 90;
/// O diário de notificações acompanha as métricas: passado esse prazo ele já não
/// alimenta cooldown, agrupamento nem a pergunta "por que não fui avisado?".
pub const DEFAULT_RETENTION_NOTIFICATIONS_DAYS: i64 = 30;
/// Um ano da trilha de auditoria — quem entrou, quem mudou o quê. É o prazo
/// que uma revisão de acesso costuma pedir, e a tabela cresce por ação de
/// gente, não por ciclo.
pub const DEFAULT_RETENTION_AUDIT_DAYS: i64 = 365;
/// Execuções de plugin terminadas, com a transcrição do acesso ao
/// equipamento: o mesmo prazo do histórico de incidentes.
pub const DEFAULT_RETENTION_PLUGIN_RUNS_DAYS: i64 = 90;
/// Execuções de tarefas agendadas: uma tarefa de minuto em minuto grava
/// ~43 mil por mês, então o prazo é o das métricas, não o dos incidentes.
pub const DEFAULT_RETENTION_SCHEDULED_TASK_RUNS_DAYS: i64 = 30;
pub(crate) const DELETE_BATCH_SIZE: u64 = 2_000;
/// Folga entre lotes. No SQLite há um escritor só: sem ela, a purga de uma
/// tabela grande segura o lock em sequência e a coleta, o syslog e as telas
/// esperam até estourar o `busy_timeout`.
pub(crate) const BATCH_PAUSE: std::time::Duration = std::time::Duration::from_millis(100);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PruneStats {
    pub outbox_deleted: u64,
    pub results_deleted: u64,
    pub metrics_deleted: u64,
    pub discovery_deleted: u64,
    pub alert_events_deleted: u64,
    pub notifications_deleted: u64,
    /// Histórico de 1 minuto de host e containers (ADR 011).
    pub telemetry_deleted: u64,
    pub audit_deleted: u64,
    pub plugin_runs_deleted: u64,
    pub scheduled_task_runs_deleted: u64,
}

impl PruneStats {
    #[must_use]
    pub const fn total(&self) -> u64 {
        self.outbox_deleted
            + self.results_deleted
            + self.metrics_deleted
            + self.discovery_deleted
            + self.alert_events_deleted
            + self.notifications_deleted
            + self.telemetry_deleted
            + self.audit_deleted
            + self.plugin_runs_deleted
            + self.scheduled_task_runs_deleted
    }
}

/// A leitura das variáveis de retenção é do núcleo, para as áreas lerem as
/// delas do mesmo jeito.
pub use netmonitor_core::routines::retention_days;

/// A janela de retenção de uma tabela: a variável de ambiente que a ajusta e
/// o padrão. É a fonte única da purga e da tela de espaço ocupado.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetentionRule {
    pub variable: &'static str,
    pub default_days: i64,
}

impl RetentionRule {
    /// Os dias em vigor (a variável, quando válida; senão o padrão).
    #[must_use]
    pub fn days(self) -> i64 {
        retention_days(self.variable, self.default_days)
    }
}

pub const MONITOR_RESULTS_RETENTION: RetentionRule = RetentionRule {
    variable: "RETENTION_MONITOR_RESULTS_DAYS",
    default_days: DEFAULT_RETENTION_MONITOR_RESULTS_DAYS,
};
pub const METRICS_RETENTION: RetentionRule = RetentionRule {
    variable: "RETENTION_METRICS_DAYS",
    default_days: DEFAULT_RETENTION_METRICS_DAYS,
};
pub const DISCOVERY_RETENTION: RetentionRule = RetentionRule {
    variable: "RETENTION_DISCOVERY_DAYS",
    default_days: DEFAULT_RETENTION_DISCOVERY_DAYS,
};
pub const ALERT_EVENTS_RETENTION: RetentionRule = RetentionRule {
    variable: "RETENTION_ALERT_EVENTS_DAYS",
    default_days: DEFAULT_RETENTION_ALERT_EVENTS_DAYS,
};
pub const NOTIFICATIONS_RETENTION: RetentionRule = RetentionRule {
    variable: "RETENTION_NOTIFICATIONS_DAYS",
    default_days: DEFAULT_RETENTION_NOTIFICATIONS_DAYS,
};
pub const AUDIT_RETENTION: RetentionRule = RetentionRule {
    variable: "RETENTION_AUDIT_DAYS",
    default_days: DEFAULT_RETENTION_AUDIT_DAYS,
};
pub const PLUGIN_RUNS_RETENTION: RetentionRule = RetentionRule {
    variable: "RETENTION_PLUGIN_RUNS_DAYS",
    default_days: DEFAULT_RETENTION_PLUGIN_RUNS_DAYS,
};
pub const SCHEDULED_TASK_RUNS_RETENTION: RetentionRule = RetentionRule {
    variable: "RETENTION_SCHEDULED_TASK_RUNS_DAYS",
    default_days: DEFAULT_RETENTION_SCHEDULED_TASK_RUNS_DAYS,
};

/// A janela que a purga aplica a cada tabela do banco principal.
#[must_use]
pub fn retention_of(table: &str) -> Option<RetentionRule> {
    match table {
        "monitor_results" => Some(MONITOR_RESULTS_RETENTION),
        "metrics" | "host_metrics_1m" | "container_metrics_1m" => Some(METRICS_RETENTION),
        "discovery_runs" | "discovery_results" => Some(DISCOVERY_RETENTION),
        "alert_events" => Some(ALERT_EVENTS_RETENTION),
        "notification_outbox" => Some(NOTIFICATIONS_RETENTION),
        "audit_logs" => Some(AUDIT_RETENTION),
        "plugin_runs" => Some(PLUGIN_RUNS_RETENTION),
        "scheduled_task_runs" => Some(SCHEDULED_TASK_RUNS_RETENTION),
        _ => None,
    }
}

/// Apaga tudo que passou da janela de retenção.
///
/// Falha em uma tabela é registrada no log e não impede a purga das demais.
///
/// # Errors
///
/// Mantido por compatibilidade de assinatura; falhas por tabela são isoladas.
pub async fn prune_all<C: ConnectionTrait>(db: &C) -> AppResult<PruneStats> {
    let now = Utc::now();
    let cutoff = |rule: RetentionRule| now - Duration::days(rule.days());

    let outbox_deleted = prune_table(
        "event_outbox",
        delete_in_batches::<event_outbox::Entity, _>(
            db,
            event_outbox::Column::Id,
            Condition::all().add(
                event_outbox::Column::CreatedAt
                    .lt(now - Duration::minutes(OUTBOX_RETENTION_MINUTES)),
            ),
        ),
    )
    .await;

    let results_deleted = prune_table(
        "monitor_results",
        delete_in_batches::<monitor_results::Entity, _>(
            db,
            monitor_results::Column::Id,
            Condition::all()
                .add(monitor_results::Column::CreatedAt.lt(cutoff(MONITOR_RESULTS_RETENTION))),
        ),
    )
    .await;

    let metrics_cutoff = cutoff(METRICS_RETENTION);
    let metrics_deleted = prune_table(
        "metrics",
        delete_in_batches::<metrics::Entity, _>(
            db,
            metrics::Column::Id,
            Condition::all().add(metrics::Column::CreatedAt.lt(metrics_cutoff)),
        ),
    )
    .await;
    // Mesma janela das métricas SNMP: é a mesma natureza de dado.
    let telemetry_deleted =
        prune_table("telemetry", telemetry::store::prune(db, metrics_cutoff)).await;

    let discovery_deleted = prune_table(
        "discovery_runs",
        delete_in_batches::<discovery_runs::Entity, _>(
            db,
            discovery_runs::Column::Id,
            Condition::all().add(discovery_runs::Column::CreatedAt.lt(cutoff(DISCOVERY_RETENTION))),
        ),
    )
    .await;

    // Só episódio **fechado** envelhece: um alerta ainda aberto é o que o
    // operador precisa ver na Central, por mais antigo que seja.
    let alert_events_cutoff = cutoff(ALERT_EVENTS_RETENTION);
    let alert_events_deleted = prune_table(
        "alert_events",
        delete_in_batches::<alert_events::Entity, _>(
            db,
            alert_events::Column::Id,
            Condition::all()
                .add(alert_events::Column::Status.eq(AlertStatus::Resolved))
                .add(
                    // `resolved_at` pode faltar em linha antiga fechada antes de a
                    // coluna ser preenchida: a abertura serve de âncora.
                    Condition::any()
                        .add(alert_events::Column::ResolvedAt.lt(alert_events_cutoff))
                        .add(
                            Condition::all()
                                .add(alert_events::Column::ResolvedAt.is_null())
                                .add(alert_events::Column::StartedAt.lt(alert_events_cutoff)),
                        ),
                ),
        ),
    )
    .await;

    // Idem para o diário: linha ainda pendente é notificação por entregar.
    let notifications_deleted = prune_table(
        "notification_outbox",
        delete_in_batches::<notification_outbox::Entity, _>(
            db,
            notification_outbox::Column::Id,
            Condition::all()
                .add(notification_outbox::Column::Status.ne("pending"))
                .add(notification_outbox::Column::CreatedAt.lt(cutoff(NOTIFICATIONS_RETENTION))),
        ),
    )
    .await;

    let audit_deleted = prune_table(
        "audit_logs",
        delete_in_batches::<audit_logs::Entity, _>(
            db,
            audit_logs::Column::Id,
            Condition::all().add(audit_logs::Column::CreatedAt.lt(cutoff(AUDIT_RETENTION))),
        ),
    )
    .await;

    // Execução em curso não tem `finished_at` e nunca envelhece.
    let plugin_runs_deleted = prune_table(
        "plugin_runs",
        delete_in_batches::<plugin_runs::Entity, _>(
            db,
            plugin_runs::Column::Id,
            Condition::all().add(plugin_runs::Column::FinishedAt.lt(cutoff(PLUGIN_RUNS_RETENTION))),
        ),
    )
    .await;

    // Execução em curso não tem `finished_at` e nunca envelhece.
    let scheduled_task_runs_deleted = prune_table(
        "scheduled_task_runs",
        delete_in_batches::<scheduled_task_runs::Entity, _>(
            db,
            scheduled_task_runs::Column::Id,
            Condition::all().add(
                scheduled_task_runs::Column::FinishedAt.lt(cutoff(SCHEDULED_TASK_RUNS_RETENTION)),
            ),
        ),
    )
    .await;

    Ok(PruneStats {
        outbox_deleted,
        results_deleted,
        metrics_deleted,
        discovery_deleted,
        alert_events_deleted,
        notifications_deleted,
        telemetry_deleted,
        audit_deleted,
        plugin_runs_deleted,
        scheduled_task_runs_deleted,
    })
}

async fn prune_table<F>(table: &'static str, fut: F) -> u64
where
    F: std::future::Future<Output = AppResult<u64>>,
{
    match fut.await {
        Ok(count) => count,
        Err(error) => {
            tracing::warn!(%error, table, "falha ao purgar tabela");
            0
        }
    }
}

/// Roda a retenção que as áreas contribuíram. Falha de uma não impede as
/// outras; devolve o que cada uma apagou.
pub async fn prune_areas(
    db: &sea_orm::DatabaseConnection,
    routines: &AreaRoutines,
) -> Vec<(&'static str, u64)> {
    let now = Utc::now();
    let mut deleted = Vec::new();
    for job in routines.retention() {
        match job.prune(db, now).await {
            Ok(count) => deleted.push((job.name(), count)),
            Err(error) => tracing::warn!(%error, retencao = job.name(), "falha na purga da área"),
        }
    }
    deleted
}

/// Apaga, em lotes por `id`, as linhas que `filter` seleciona.
///
/// Um `DELETE` único de milhões de linhas seguraria o escritor do SQLite do
/// começo ao fim; em lotes, cada um é uma transação curta e a pausa entre eles
/// devolve a vez a quem está gravando.
async fn delete_in_batches<E, C>(db: &C, id: E::Column, filter: Condition) -> AppResult<u64>
where
    E: EntityTrait,
    C: ConnectionTrait,
{
    let mut deleted = 0;
    loop {
        let ids = E::find()
            .select_only()
            .column(id)
            .filter(filter.clone())
            .limit(DELETE_BATCH_SIZE)
            .into_tuple::<i64>()
            .all(db)
            .await?;
        if ids.is_empty() {
            return Ok(deleted);
        }
        let last_batch = (ids.len() as u64) < DELETE_BATCH_SIZE;
        deleted += E::delete_many()
            .filter(id.is_in(ids))
            .exec(db)
            .await?
            .rows_affected;
        if last_batch {
            return Ok(deleted);
        }
        tokio::time::sleep(BATCH_PAUSE).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serial_test::serial;

    #[test]
    #[serial]
    fn a_retencao_vem_do_ambiente_com_padrao() {
        std::env::remove_var("RETENTION_METRICS_DAYS");
        assert_eq!(
            retention_days("RETENTION_METRICS_DAYS", DEFAULT_RETENTION_METRICS_DAYS),
            30
        );
        std::env::set_var("RETENTION_METRICS_DAYS", "7");
        assert_eq!(retention_days("RETENTION_METRICS_DAYS", 30), 7);
        std::env::remove_var("RETENTION_METRICS_DAYS");
    }

    #[test]
    #[serial]
    fn valor_invalido_ou_zerado_nao_desliga_a_purga() {
        for invalido in ["0", "-1", "sempre", ""] {
            std::env::set_var("RETENTION_METRICS_DAYS", invalido);
            assert_eq!(
                retention_days("RETENTION_METRICS_DAYS", 30),
                30,
                "aceitou {invalido:?}"
            );
        }
        std::env::remove_var("RETENTION_METRICS_DAYS");
    }

    #[test]
    fn o_total_soma_todas_as_origens() {
        let stats = PruneStats {
            outbox_deleted: 1,
            results_deleted: 2,
            metrics_deleted: 3,
            discovery_deleted: 4,
            alert_events_deleted: 5,
            notifications_deleted: 6,
            telemetry_deleted: 7,
            audit_deleted: 8,
            plugin_runs_deleted: 9,
            scheduled_task_runs_deleted: 10,
        };
        assert_eq!(stats.total(), 55);
        assert_eq!(PruneStats::default().total(), 0);
    }

    #[test]
    fn o_historico_de_incidentes_e_guardado_por_muito_mais_tempo() {
        // `alert_events` cresce por episódio, não por ciclo: 90 dias respondem
        // "quantas vezes este link caiu neste trimestre" sem inchar o banco.
        assert_eq!(DEFAULT_RETENTION_ALERT_EVENTS_DAYS, 90);
        let series = [
            DEFAULT_RETENTION_MONITOR_RESULTS_DAYS,
            DEFAULT_RETENTION_METRICS_DAYS,
            DEFAULT_RETENTION_DISCOVERY_DAYS,
            DEFAULT_RETENTION_NOTIFICATIONS_DAYS,
        ];
        assert!(
            series
                .iter()
                .all(|days| *days < DEFAULT_RETENTION_ALERT_EVENTS_DAYS),
            "incidente tem de sobreviver a toda série temporal"
        );
    }
}
