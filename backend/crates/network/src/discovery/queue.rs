//! Fila persistente de discovery em `discovery_runs`.

use chrono::{DateTime, Utc};
use loco_rs::app::AppContext;
use sea_orm::{
    sea_query::Expr, ActiveModelTrait, ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter,
    QueryOrder, Set,
};

use crate::discovery::{
    pipeline::ScanTarget,
    service::{execute_run, ScanSessionService},
};
use netmonitor_core::{
    models::{discovery_runs, networks},
    shared::{
        errors::{AppError, AppResult},
        transaction::begin_write,
    },
};

pub const MIN_SCAN_INTERVAL_SECONDS: i64 = 300;

/// Tempo após o qual uma run `running` é considerada abandonada.
///
/// A varredura ao vivo roda dentro do processo que a iniciou: se ele cai no
/// meio, a linha fica `running` para sempre e passa a bloquear todo novo pedido
/// daquela rede — o botão "Escanear" responderia "já existe uma varredura em
/// andamento" indefinidamente. Uma faixa de /22 (o teto de `MAX_SCAN_HOSTS`) não
/// passa de alguns minutos.
pub const RUNNING_RUN_TIMEOUT_MINUTES: i64 = 15;
const MAX_RUNNING_RUN_TIMEOUT_MINUTES: i64 = 6 * 60;

/// `true` quando a run está `running` há tempo demais para ainda estar viva.
///
/// Runs `pending` **nunca** são abandonadas: elas apenas aguardam o scheduler.
#[must_use]
pub fn is_abandoned(run: &discovery_runs::Model) -> bool {
    if run.status != "running" {
        return false;
    }
    let started_at = run.started_at.with_timezone(&Utc);
    (Utc::now() - started_at).num_minutes() > running_timeout_minutes(run)
}

/// `true` quando alguma das runs ainda está viva (não abandonada).
#[must_use]
pub fn any_alive(runs: &[discovery_runs::Model]) -> bool {
    runs.iter().any(|run| !is_abandoned(run))
}

fn running_timeout_minutes(run: &discovery_runs::Model) -> i64 {
    let usable_hosts = run
        .configuration
        .as_ref()
        .and_then(|value| value.get("usableHosts"))
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(1);
    let batches = usable_hosts.div_ceil(u64::from(crate::discovery::cidr_range::MAX_SCAN_HOSTS));
    (RUNNING_RUN_TIMEOUT_MINUTES + batches.saturating_sub(1) as i64 * 5)
        .min(MAX_RUNNING_RUN_TIMEOUT_MINUTES)
}

/// Configuração gravada na run — a UI lê `truncated` daqui para avisar que a
/// faixa não será varrida inteira (matriz de paridade #10).
fn run_configuration(network: &networks::Model) -> serde_json::Value {
    serde_json::json!({
        "cidr": network.cidr,
        "usableHosts": network.usable_hosts(),
        "truncated": network.scan_truncated(),
    })
}

/// Enfileira uma varredura da rede informada.
///
/// Devolve a run existente quando já há uma pendente **ou em curso**: dois
/// cliques no botão "Escanear" não podem virar duas varreduras concorrentes da
/// mesma faixa, que competiriam pelos mesmos pings e duplicariam resultados.
///
/// # Errors
///
/// [`AppError::Validation`] quando o CIDR cadastrado não é varredurável — é a
/// mesma mensagem que o 422 de `POST /api/networks/:id/scan` entrega à tela.
pub async fn enqueue_network_scan(
    db: &sea_orm::DatabaseConnection,
    network: &networks::Model,
) -> AppResult<(discovery_runs::Model, bool)> {
    if !network.scannable() {
        return Err(AppError::validation(format!(
            "A rede \"{}\" não tem uma faixa CIDR varredurável (valor atual: \"{}\").",
            network.name, network.cidr
        )));
    }

    let txn = begin_write(db).await?;

    // `pending` **e** `running`: a mais recente é quem decide.
    let current = discovery_runs::Entity::find()
        .filter(
            netmonitor_core::models::_entities::discovery_runs::Column::NetworkId.eq(network.id),
        )
        .filter(
            netmonitor_core::models::_entities::discovery_runs::Column::Status
                .is_in(["pending", "running"]),
        )
        .order_by_desc(netmonitor_core::models::_entities::discovery_runs::Column::Id)
        .one(&txn)
        .await?;

    if let Some(current) = current {
        if is_abandoned(&current) {
            // Fecha a órfã antes de enfileirar a nova, senão ela bloqueia a rede
            // para sempre.
            close_abandoned(&txn, &current).await?;
        } else {
            let stored_cidr = current
                .configuration
                .as_ref()
                .and_then(|config| config.get("cidr"))
                .and_then(serde_json::Value::as_str);
            // A faixa pode ter sido corrigida depois que a run foi enfileirada.
            // Sem esta atualização o scheduler varreria o CIDR antigo e a edição
            // do operador seria silenciosamente ignorada. Só vale para `pending`:
            // uma run já em curso não muda de faixa no meio do caminho.
            if current.status == "pending" && stored_cidr != Some(network.cidr.as_str()) {
                let run = discovery_runs::ActiveModel {
                    id: Set(current.id),
                    configuration: Set(Some(run_configuration(network))),
                    ..Default::default()
                }
                .update(&txn)
                .await?;
                txn.commit().await?;
                return Ok((run, true));
            }
            txn.commit().await?;
            return Ok((current, true));
        }
    }

    let run = discovery_runs::ActiveModel {
        network_id: Set(network.id),
        probe_id: Set(network.probe_id),
        status: Set("pending".into()),
        started_at: Set(Utc::now().into()),
        configuration: Set(Some(run_configuration(network))),
        ..Default::default()
    }
    .insert(&txn)
    .await?;
    txn.commit().await?;
    Ok((run, false))
}

/// Enfileira as redes cuja varredura periódica venceu.
///
/// **Respeita a trava global** `autoDiscoveryEnabled` das preferências. Ela
/// para o *enfileiramento*, não o processamento: uma varredura pedida à mão
/// pelo botão "Escanear" continua sendo executada, porque desligar o automático
/// não é o mesmo que desligar a descoberta. E as redes mantêm o `scan_enabled`
/// individual intacto — religar a trava devolve o parque ao que era, sem que
/// ninguém precise reconfigurar rede por rede.
///
/// A área Rede desligada (ADR 017) tem o mesmo efeito da trava: nada é
/// enfileirado sozinho, e nada se perde.
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn schedule_due_networks(db: &sea_orm::DatabaseConnection) -> AppResult<u64> {
    if !netmonitor_core::preferences::load(db)
        .await?
        .auto_discovery_enabled
        || !netmonitor_core::areas::is_enabled(db, netmonitor_core::areas::Area::Network).await?
    {
        return Ok(0);
    }
    let now = Utc::now();
    let networks = networks::Entity::find().all(db).await?;
    let mut count = 0;
    for network in networks.into_iter().filter(|network| {
        network.active
            && network.scan_enabled
            && network
                .next_scan_at
                .is_none_or(|next| next.with_timezone(&Utc) <= now)
    }) {
        // Faixa que não dá para varrer (cadastro antigo ou importado) fica de
        // fora sozinha: um erro aqui pararia a agenda de todas as outras.
        if !network.scannable() {
            tracing::debug!(network_id = network.id, cidr = %network.cidr, "faixa não varredurável");
            continue;
        }
        enqueue_network_scan(db, &network).await?;
        mark_scanned(db, &network, now).await?;
        count += 1;
    }
    Ok(count)
}

/// Quando a rede volta a vencer, contando de `last`.
#[must_use]
pub fn next_scan_after(last: DateTime<Utc>, scan_interval: i32) -> DateTime<Utc> {
    last + chrono::Duration::seconds(i64::from(scan_interval).max(MIN_SCAN_INTERVAL_SECONDS))
}

/// Registra a varredura iniciada agora, pedida à mão ou pela agenda.
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn mark_scanned(
    db: &sea_orm::DatabaseConnection,
    network: &networks::Model,
    now: DateTime<Utc>,
) -> AppResult<()> {
    networks::ActiveModel {
        id: Set(network.id),
        last_scan_at: Set(Some(now.into())),
        next_scan_at: Set(Some(next_scan_after(now, network.scan_interval).into())),
        ..Default::default()
    }
    .update(db)
    .await?;
    Ok(())
}

async fn claim_pending_run(
    ctx: &AppContext,
) -> AppResult<Option<(discovery_runs::Model, String, ScanSessionService)>> {
    let session = ScanSessionService::from_context(ctx)?;
    let txn = begin_write(&ctx.db).await?;

    // O loop longevo despacha o trabalho em background. Enquanto houver uma
    // varredura local válida em curso, não reivindica outra: isso preserva o
    // limite global que antes era imposto naturalmente pelo `await` inline.
    let running = discovery_runs::Entity::find()
        .filter(netmonitor_core::models::_entities::discovery_runs::Column::Status.eq("running"))
        .filter(netmonitor_core::models::_entities::discovery_runs::Column::ProbeId.is_null())
        .all(&txn)
        .await?;
    // Qualquer uma viva bloqueia — não só a mais antiga, que pode estar
    // abandonada enquanto uma mais nova roda.
    if any_alive(&running) {
        return Ok(None);
    }
    for running in running {
        close_abandoned(&txn, &running).await?;
    }

    let Some(run) = discovery_runs::Entity::find()
        .filter(netmonitor_core::models::_entities::discovery_runs::Column::Status.eq("pending"))
        .filter(netmonitor_core::models::_entities::discovery_runs::Column::ProbeId.is_null())
        .order_by_asc(netmonitor_core::models::_entities::discovery_runs::Column::Id)
        .one(&txn)
        .await?
    else {
        txn.commit().await?;
        return Ok(None);
    };
    let cidr = run
        .configuration
        .as_ref()
        .and_then(|config| config.get("cidr"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_string();
    let started_at = Utc::now();
    let claimed = discovery_runs::Entity::update_many()
        .col_expr(
            netmonitor_core::models::_entities::discovery_runs::Column::Status,
            Expr::value("running"),
        )
        .col_expr(
            netmonitor_core::models::_entities::discovery_runs::Column::StartedAt,
            Expr::value(started_at),
        )
        .filter(netmonitor_core::models::_entities::discovery_runs::Column::Id.eq(run.id))
        .filter(netmonitor_core::models::_entities::discovery_runs::Column::Status.eq("pending"))
        .exec(&txn)
        .await?;
    txn.commit().await?;
    if claimed.rows_affected == 0 {
        return Ok(None);
    }
    let mut run = run;
    run.status = "running".into();
    run.started_at = started_at.into();
    Ok(Some((run, cidr, session)))
}

/// Quanto a varredura entregue a um probe segura a sessão ao vivo antes de o
/// probe começar. Com o agente desligado ela continua na fila dele, mas sem
/// parar as varreduras da central.
const PROBE_PICKUP_GRACE_MINUTES: i64 = 2;

/// A execução que ocupa a sessão sem usá-la: encerrada, abandonada ou à espera
/// de um probe que não apareceu. A abandonada é fechada aqui.
async fn stale_session_run(
    ctx: &AppContext,
    session: &ScanSessionService,
    now: DateTime<Utc>,
) -> AppResult<Option<i64>> {
    let Some(run_id) = session.state().await.run_id else {
        return Ok(None);
    };
    let Some(run) = discovery_runs::Entity::find_by_id(run_id)
        .one(&ctx.db)
        .await?
    else {
        return Ok(Some(run_id));
    };
    if is_abandoned(&run) {
        close_abandoned(&ctx.db, &run).await?;
        return Ok(Some(run_id));
    }
    let waited = now.signed_duration_since(run.started_at.with_timezone(&Utc));
    let stale = match run.status.as_str() {
        "pending" => waited.num_minutes() >= PROBE_PICKUP_GRACE_MINUTES,
        "running" => false,
        _ => true,
    };
    Ok(stale.then_some(run_id))
}

/// Fecha como `failed` uma run que passou do prazo sem concluir.
async fn close_abandoned<C: ConnectionTrait>(db: &C, run: &discovery_runs::Model) -> AppResult<()> {
    let timeout_minutes = running_timeout_minutes(run);
    discovery_runs::ActiveModel {
        id: Set(run.id),
        status: Set("failed".into()),
        finished_at: Set(Some(Utc::now().into())),
        error: Set(Some(format!(
            "Varredura abandonada (sem conclusão após {timeout_minutes} min)."
        ))),
        ..Default::default()
    }
    .update(db)
    .await?;
    Ok(())
}

async fn execute_claimed_run(
    ctx: &AppContext,
    run: discovery_runs::Model,
    cidr: &str,
    session: &ScanSessionService,
) -> AppResult<()> {
    // Reserva a sessão ao vivo como o botão "Escanear": `start` sobrescreveria
    // a de uma varredura manual (ou de probe) em curso. Ocupada, a run volta
    // para a fila e o próximo ciclo tenta de novo.
    let mut reserved = session.try_reserve(run.network_id).await;
    if reserved.is_none() {
        if let Some(stale) = stale_session_run(ctx, session, Utc::now()).await? {
            reserved = session.take_over(run.network_id, stale).await;
        }
    }
    let Some(cancel) = reserved else {
        discovery_runs::Entity::update_many()
            .col_expr(
                netmonitor_core::models::_entities::discovery_runs::Column::Status,
                Expr::value("pending"),
            )
            .filter(netmonitor_core::models::_entities::discovery_runs::Column::Id.eq(run.id))
            .filter(
                netmonitor_core::models::_entities::discovery_runs::Column::Status.eq("running"),
            )
            .exec(&ctx.db)
            .await?;
        return Ok(());
    };
    session.bind_run(run.id).await;
    // Daqui em diante a sessão está tomada: toda saída antes do `execute_run`
    // (que a encerra) precisa encerrá-la e a run também.
    let gateway = match networks::Entity::find_by_id(run.network_id)
        .one(&ctx.db)
        .await
    {
        Ok(network) => network.and_then(|network| network.gateway),
        Err(error) => {
            session.finish(Some(run.id), Some(error.to_string())).await;
            let _ = discovery_runs::ActiveModel {
                id: Set(run.id),
                status: Set("failed".into()),
                finished_at: Set(Some(Utc::now().into())),
                error: Set(Some(error.to_string())),
                ..Default::default()
            }
            .update(&ctx.db)
            .await;
            return Err(error.into());
        }
    };
    let target = ScanTarget::new(cidr).with_gateway(gateway.as_deref());
    execute_run(ctx, run.id, run.network_id, &target, cancel).await
}

/// Processa uma varredura local e aguarda sua conclusão.
///
/// Este caminho continua sendo usado pelo comando manual, que deve sair apenas
/// depois de concluir o trabalho que reivindicou.
pub async fn process_pending_runs(ctx: &AppContext) -> AppResult<u64> {
    let Some((run, cidr, session)) = claim_pending_run(ctx).await? else {
        return Ok(0);
    };
    execute_claimed_run(ctx, run, &cidr, &session).await?;
    Ok(1)
}

/// Reivindica uma varredura e a executa fora do caminho crítico do scheduler.
///
/// A linha vira `running` antes do spawn; assim o ciclo seguinte não duplica o
/// trabalho. Se o processo cair, o watchdog de runs abandonadas a libera.
pub async fn spawn_pending_run(ctx: &AppContext) -> AppResult<u64> {
    let Some((run, cidr, session)) = claim_pending_run(ctx).await? else {
        return Ok(0);
    };
    let ctx = ctx.clone();
    tokio::spawn(async move {
        let run_id = run.id;
        if let Err(error) = execute_claimed_run(&ctx, run, &cidr, &session).await {
            tracing::warn!(%error, run_id, "falha na tarefa de discovery");
        }
    });
    Ok(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(status: &str, started_ago_minutes: i64) -> discovery_runs::Model {
        discovery_runs::Model {
            id: 1,
            network_id: 1,
            probe_id: None,
            status: status.into(),
            started_at: (Utc::now() - chrono::Duration::minutes(started_ago_minutes)).into(),
            finished_at: None,
            configuration: None,
            error: None,
            created_at: Utc::now().into(),
            updated_at: Utc::now().into(),
        }
    }

    #[test]
    fn run_pendente_nunca_e_abandonada() {
        // Matriz de paridade #13: `pending` só aguarda o scheduler — declarar
        // abandono aqui faria a fila descartar trabalho que nunca começou.
        assert!(!is_abandoned(&run("pending", 0)));
        assert!(!is_abandoned(&run("pending", 60 * 24)));
    }

    #[test]
    fn run_em_curso_vira_abandonada_depois_do_limite() {
        assert!(!is_abandoned(&run("running", 0)));
        assert!(!is_abandoned(&run("running", RUNNING_RUN_TIMEOUT_MINUTES)));
        assert!(is_abandoned(&run(
            "running",
            RUNNING_RUN_TIMEOUT_MINUTES + 1
        )));
    }

    #[test]
    fn qualquer_run_viva_bloqueia_nao_so_a_mais_antiga() {
        let abandonada = run("running", RUNNING_RUN_TIMEOUT_MINUTES + 1);
        let viva = run("running", 1);
        assert!(any_alive(&[abandonada.clone(), viva]));
        assert!(!any_alive(&[abandonada]));
        assert!(!any_alive(&[]));
    }

    #[test]
    fn run_concluida_ou_falha_nunca_e_abandonada() {
        // Sem esta guarda o watchdog reescreveria o desfecho de runs já fechadas.
        assert!(!is_abandoned(&run("completed", 60)));
        assert!(!is_abandoned(&run("failed", 60)));
    }

    #[test]
    fn a_configuracao_da_run_confirma_ausencia_de_truncamento() {
        // Matriz de paridade #10: a UI lê `truncated` da configuração da run.
        let mut network = networks::Model {
            id: 1,
            site_id: None,
            probe_id: None,
            name: "Matriz".into(),
            cidr: "10.0.0.0/24".into(),
            gateway: None,
            vlan: None,
            dns_servers: None,
            scan_enabled: true,
            scan_interval: 3_600,
            last_scan_at: None,
            next_scan_at: None,
            active: true,
            created_at: Utc::now().into(),
            updated_at: Utc::now().into(),
        };
        let config = run_configuration(&network);
        assert_eq!(config["cidr"], "10.0.0.0/24");
        assert_eq!(config["usableHosts"], 254);
        assert_eq!(config["truncated"], false);

        // /21 tem 2046 hosts utilizáveis e será dividido em dois lotes.
        network.cidr = "10.0.0.0/21".into();
        let config = run_configuration(&network);
        assert_eq!(config["usableHosts"], 2_046);
        assert_eq!(config["truncated"], false);
    }

    async fn banco() -> sea_orm::DatabaseConnection {
        use crate::migrations::{MigratorTrait, TestMigrator};
        let mut options = sea_orm::ConnectOptions::new("sqlite::memory:".to_owned());
        options.max_connections(1).min_connections(1);
        let db = sea_orm::Database::connect(options).await.unwrap();
        TestMigrator::up(&db, None).await.unwrap();
        db
    }

    /// Uma rede com faixa inválida (importada, antiga) não pode parar a
    /// varredura automática das outras.
    #[tokio::test]
    async fn rede_com_faixa_invalida_nao_trava_a_agenda_das_outras() {
        let db = banco().await;
        for (nome, cidr) in [("Quebrada", "não é faixa"), ("Matriz", "192.168.0.0/24")] {
            networks::ActiveModel {
                name: Set(nome.into()),
                cidr: Set(cidr.into()),
                scan_enabled: Set(true),
                scan_interval: Set(3600),
                active: Set(true),
                ..Default::default()
            }
            .insert(&db)
            .await
            .unwrap();
        }
        assert_eq!(schedule_due_networks(&db).await.unwrap(), 1);
        let runs = discovery_runs::Entity::find().all(&db).await.unwrap();
        assert_eq!(runs.len(), 1);
    }
}
