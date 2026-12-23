//! Um ciclo do scheduler de monitores.
//!
//! Duas tarefas moram aqui, e a diferença é só quem repete:
//!
//! * [`SchedulerRun`] (`task scheduler_run`) — **um** ciclo e sai. É o comando
//!   manual, para depurar ou forçar uma passada.
//! * [`SchedulerLoop`] (`task scheduler_loop`) — chama o mesmo ciclo em laço.
//!
//! O laço em si é [`run_forever`], e quem o hospeda em produção é o **próprio
//! servidor** (`initializers::monitoring`). O container `scheduler` deixou de
//! existir: ele nunca precisou ser outro processo — o que o ADR 007 exige é que
//! o ciclo rode *dentro* de um processo longevo, e não como subprocesso por
//! tique. O servidor é longevo, tem o mesmo pool e o mesmo socket ICMP, e ainda
//! ganha uma vantagem que o container separado nunca teve: os eventos que o
//! ciclo publica nascem no mesmo processo que mantém as conexões SSE.
//!
//! A tarefa `scheduler_loop` continua registrada para quem quiser o ciclo em um
//! processo à parte (`SCHEDULER_ENABLED=false` no servidor + um container só
//! com a tarefa).
//!
//! **Liderança (ADR 024).** Os três caminhos respeitam a função `Scheduler`:
//! o servidor e o `scheduler_loop` só rodam o ciclo enquanto este processo for
//! o líder (e o retomam se voltarem a sê-lo); o `scheduler_run` pega a função
//! para a única passada e **recusa** se outro processo for o líder — dois
//! ciclos ao mesmo tempo executariam os mesmos monitores. No SQLite o processo
//! é sempre o líder.

use std::{collections::HashSet, time::Duration};

use chrono::{DateTime, Utc};
use loco_rs::prelude::*;
use netmonitor_core::{
    cluster::leadership::{while_leader, LeaderRole, Leadership},
    monitoring::MonitorGroups,
    routines::{AreaRoutines, Cycle},
};
use tokio::task::JoinSet;

use netmonitor_nucleo::{
    services::monitoring::{
        result_processor::process_result,
        scheduler::{
            dispatch_notifications,
            due::{claim_due, reanchor_future_schedules},
            execute_one, rollup_monitor_results_if_due, run_data_pruner_if_due,
        },
    },
    services::probes::liveness::mark_stale_probes_offline,
    services::shared::errors::AppResult,
    services::syslog,
};

/// Intervalo padrão entre ciclos, em segundos. Ajustável por
/// `SCHEDULER_INTERVAL_SECONDS` ou pelo argumento `interval_seconds`.
pub const DEFAULT_CYCLE_SECONDS: u64 = 5;
/// Quantas checagens ficam em andamento ao mesmo tempo. Quase todo o tempo de
/// uma checagem é espera de rede, e um alvo fora do ar segura a vaga pelo tempo
/// limite inteiro: a conta precisa sobrar para quem está respondendo.
const CHECK_CONCURRENCY: usize = 64;
/// Quanto o laço espera as checagens do ciclo antes de seguir sem elas.
const CYCLE_GRACE: Duration = Duration::from_secs(2);
/// Quanto o encerramento espera as checagens em andamento gravarem.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);

/// As checagens em andamento.
///
/// No laço contínuo elas atravessam os ciclos: um alvo que não responde gasta
/// o próprio tempo limite, não o dos outros monitores nem o do despacho de
/// notificações. A trava por monitor (`execution_guard`) impede que o mesmo
/// monitor rode dobrado quando vence de novo ainda em andamento. Descartar o
/// conjunto (este processo deixou de ser o líder) aborta o que restava.
#[derive(Default)]
struct InFlight(JoinSet<()>);

impl InFlight {
    fn free_slots(&mut self) -> usize {
        while let Some(finished) = self.0.try_join_next() {
            log_panic(finished);
        }
        CHECK_CONCURRENCY.saturating_sub(self.0.len())
    }

    async fn wait_one(&mut self) {
        if let Some(finished) = self.0.join_next().await {
            log_panic(finished);
        }
    }

    async fn wait_all(&mut self) {
        while !self.0.is_empty() {
            self.wait_one().await;
        }
    }
}

fn log_panic(finished: std::result::Result<(), tokio::task::JoinError>) {
    if let Err(error) = finished {
        tracing::error!(%error, "checagem interrompida");
    }
}

/// Como o ciclo trata as checagens que ainda não terminaram.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CycleMode {
    /// Ciclo avulso: executa todos os vencidos e espera cada um.
    Complete,
    /// Laço contínuo: espera até este prazo e segue; o resto continua.
    Continuous(Duration),
}

/// Executa **um** ciclo e sai. Comando manual.
pub struct SchedulerRun;

#[async_trait]
impl Task for SchedulerRun {
    fn task(&self) -> TaskInfo {
        TaskInfo {
            name: "scheduler_run".into(),
            detail: "Executa um único ciclo dos monitores vencidos e sai".into(),
        }
    }

    async fn run(&self, ctx: &AppContext, _vars: &task::Vars) -> Result<()> {
        Leadership::from_context(ctx)
            .run_once(LeaderRole::Scheduler, run_cycle(ctx))
            .await
            .map(|_| ())
            .map_err(Into::into)
    }
}

/// Intervalo entre ciclos: argumento da CLI, `SCHEDULER_INTERVAL_SECONDS` ou o
/// padrão. Zero é descartado — pararia o ticker do tokio com um panic.
#[must_use]
pub fn resolve_interval_seconds(explicit: Option<&str>) -> u64 {
    explicit
        .and_then(|value| value.trim().parse::<u64>().ok())
        .or_else(|| {
            std::env::var("SCHEDULER_INTERVAL_SECONDS")
                .ok()
                .and_then(|value| value.trim().parse::<u64>().ok())
        })
        .filter(|value| *value > 0)
        .unwrap_or(DEFAULT_CYCLE_SECONDS)
}

/// Aguarda `Ctrl+C` (ou `SIGTERM` em sistemas Unix) para encerrar o laço
/// graciosamente entre ciclos sem deixar atualizações pela metade.
async fn shutdown_signal() {
    #[cfg(unix)]
    {
        let mut sigterm =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            () = async {
                if let Some(ref mut signal) = sigterm {
                    signal.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

/// Repete [`run_cycle`] até `shutdown` completar.
///
/// Quem decide quando parar é o hospedeiro: o processo dedicado passa
/// [`shutdown_signal`]; o servidor passa um futuro que nunca completa, e o laço
/// termina com o processo — depois da drenagem com prazo do `App::serve`, e não
/// no primeiro `SIGTERM`, enquanto as abas ainda recebem os eventos do ciclo.
///
/// O ciclo roda **dentro** deste processo, e não como subprocesso por tique
/// (ADR 007): assim o socket ICMP, o pool de conexões e as cadências internas
/// (`is_due`) são abertos uma vez e sobrevivem entre ciclos.
///
/// Erro de um ciclo é registrado e o laço continua. Um ciclo que falha não pode
/// derrubar o agendamento inteiro — a checagem seguinte pode muito bem passar.
pub async fn run_forever(
    ctx: &AppContext,
    interval_seconds: u64,
    shutdown: impl std::future::Future<Output = ()>,
) {
    tracing::info!(interval_seconds, "scheduler inicializado");

    let mut ticker = tokio::time::interval(std::time::Duration::from_secs(interval_seconds));
    // Ciclo que estourou o intervalo não pode gerar rajada de tiques atrasados:
    // isso empilharia execuções em cima de um sistema que já está lento —
    // exatamente a hora de não piorar.
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    tokio::pin!(shutdown);

    let mut in_flight = InFlight::default();
    // Metade do intervalo no máximo: a espera não pode atrasar o próximo tique.
    let mode =
        CycleMode::Continuous(CYCLE_GRACE.min(Duration::from_secs(interval_seconds.max(1)) / 2));
    let mut last_cycle_at: Option<DateTime<Utc>> = None;

    loop {
        tokio::select! {
            biased;
            () = &mut shutdown => {
                tracing::info!("scheduler encerrando graciosamente");
                let _ = tokio::time::timeout(SHUTDOWN_GRACE, in_flight.wait_all()).await;
                return;
            }
            _ = ticker.tick() => {}
        }
        // Na partida e quando o relógio volta: o que foi agendado com ele
        // adiantado ficaria parado até aquele horário chegar.
        let now = Utc::now();
        if last_cycle_at.is_none_or(|last| now < last) {
            match reanchor_future_schedules(&ctx.db, now).await {
                Ok(0) => {}
                Ok(count) => tracing::warn!(monitores = count, "agenda no futuro corrigida"),
                Err(error) => tracing::warn!(%error, "falha ao conferir a agenda dos monitores"),
            }
        }
        last_cycle_at = Some(now);
        match run_cycle_inner(ctx, mode, &mut in_flight).await {
            Ok(0) => {}
            Ok(count) => tracing::debug!(monitores = count, "ciclo concluído"),
            Err(error) => tracing::warn!(%error, "ciclo do scheduler falhou"),
        }
    }
}

/// O mesmo laço como tarefa da CLI, para rodar o ciclo num processo à parte.
pub struct SchedulerLoop;

#[async_trait]
impl Task for SchedulerLoop {
    fn task(&self) -> TaskInfo {
        TaskInfo {
            name: "scheduler_loop".into(),
            detail: "Executa o ciclo dos monitores continuamente (processo dedicado)".into(),
        }
    }

    async fn run(&self, ctx: &AppContext, vars: &task::Vars) -> Result<()> {
        let seconds = resolve_interval_seconds(vars.cli_arg("interval_seconds").ok());
        let leadership = Leadership::from_context(ctx);
        let mut is_leader = leadership.watch(LeaderRole::Scheduler);
        let stop = tokio_util::sync::CancellationToken::new();
        tokio::spawn({
            let stop = stop.clone();
            async move {
                shutdown_signal().await;
                stop.cancel();
            }
        });
        // Líder: o sinal encerra o laço entre ciclos (`run_forever`).
        // Seguidor: não há ciclo a drenar, e o sinal encerra a espera.
        let cycle = while_leader(
            leadership.watch(LeaderRole::Scheduler),
            "ciclo_do_scheduler",
            || run_forever(ctx, seconds, stop.clone().cancelled_owned()),
        );
        tokio::pin!(cycle);
        loop {
            let leading = *is_leader.borrow_and_update();
            tokio::select! {
                () = &mut cycle => break,
                () = stop.cancelled(), if !leading => break,
                changed = is_leader.changed() => {
                    if changed.is_err() {
                        break;
                    }
                }
            }
        }
        Ok(())
    }
}

/// Executa os monitores vencidos e grava `next_run_at` antes de medir.
///
/// Cada bloco tem tratamento próprio: falha de um não interrompe os outros
/// (§9.2). O watchdog vem primeiro — um probe que caiu precisa aparecer como
/// caído *antes* do despacho, ou o operador só vê monitores parados sem
/// explicação.
pub async fn run_cycle(ctx: &AppContext) -> AppResult<usize> {
    run_cycle_inner(ctx, CycleMode::Complete, &mut InFlight::default()).await
}

/// Põe os monitores vencidos para rodar e devolve quantos foram.
///
/// Busca em lotes até não sobrar vencido — ou, no laço contínuo, até acabarem
/// as vagas: quem não coube continua vencido e é o primeiro do próximo ciclo.
async fn start_due_checks(
    ctx: &AppContext,
    now: DateTime<Utc>,
    mode: CycleMode,
    in_flight: &mut InFlight,
) -> AppResult<usize> {
    // Monitores que uma área executa em grupo (os SNMP locais de um mesmo
    // dispositivo: uma coleta só) saem do despacho individual.
    let groups = MonitorGroups::from_context(ctx);
    let mut started_groups: HashSet<(usize, i64)> = HashSet::new();
    let mut count = 0;
    loop {
        let free = in_flight.free_slots();
        if free == 0 {
            if mode == CycleMode::Complete {
                in_flight.wait_one().await;
                continue;
            }
            break;
        }
        let due = claim_due(&ctx.db, now, free as u64).await?;
        if due.is_empty() {
            break;
        }
        count += due.len();
        for monitor in due {
            let ctx = ctx.clone();
            if let Some((index, key)) = groups.group_of(&monitor) {
                if started_groups.insert((index, key)) {
                    let groups = groups.clone();
                    in_flight.0.spawn(async move {
                        if let Err(error) = run_group(&ctx, &groups, index, key, now).await {
                            tracing::warn!(%error, grupo = key, "falha ao executar coleta consolidada");
                        }
                    });
                }
                continue;
            }
            in_flight.0.spawn(async move {
                if let Err(error) = execute_one(&ctx, &monitor).await {
                    tracing::warn!(%error, monitor_id = monitor.id, "falha ao executar monitor");
                }
            });
        }
    }
    Ok(count)
}

async fn run_cycle_inner(
    ctx: &AppContext,
    mode: CycleMode,
    in_flight: &mut InFlight,
) -> AppResult<usize> {
    if let Err(error) = mark_stale_probes_offline(ctx).await {
        tracing::warn!(%error, "falha ao revisar a vida dos probes");
    }

    let now = Utc::now();
    let cycle = Cycle {
        now,
        detached: mode != CycleMode::Complete,
    };
    // O que os monitores alimentam precisa estar de pé antes deles (ex.: no
    // laço contínuo, o worker da topologia por MAC — sem ele, o primeiro
    // ciclo faria a coleta dentro do tempo medido do monitor).
    for routine in AreaRoutines::from_context(ctx).routines() {
        routine.prepare(ctx, cycle).await;
    }
    let count = start_due_checks(ctx, now, mode, in_flight).await?;
    match mode {
        CycleMode::Complete => in_flight.wait_all().await,
        // As checagens normais terminam aqui, e o alerta delas ainda sai no
        // despacho deste ciclo. Quem passar do prazo segue em andamento.
        CycleMode::Continuous(grace) => {
            let _ = tokio::time::timeout(grace, in_flight.wait_all()).await;
        }
    }
    // As rotinas das áreas (registro de rotinas, ADR 017): a coleta SNMP sem
    // monitor e a varredura agendada da Rede, a telemetria dos túneis da VPN,
    // o vigia do Wi-Fi e os testes de enlace agendados. Cada uma pausa com a
    // própria área quando é o caso; falha de uma não interrompe as outras.
    for routine in AreaRoutines::from_context(ctx).routines() {
        if let Err(error) = routine.run(ctx, cycle).await {
            tracing::warn!(%error, rotina = routine.name(), "falha na rotina da área");
        }
    }
    // As notificações da Fase 4 saem daqui, e não do ponto onde o alerta nasce:
    // a decisão de notificar virou linha em `notification_outbox`, e é o
    // despachante que a entrega, agrupa ou engole (ver `notifications::outbox`).
    if let Err(error) = dispatch_notifications(ctx).await {
        tracing::warn!(%error, "falha ao despachar notificações pendentes");
    }
    if let Err(error) = rollup_monitor_results_if_due(ctx).await {
        tracing::warn!(%error, "falha ao executar rollup de resultados");
    }
    // Depois do rollup: ao voltar de uma parada longa, a purga apagaria o bruto
    // que ainda não virou bucket horário.
    if let Err(error) = run_data_pruner_if_due(ctx).await {
        tracing::warn!(%error, "falha ao executar purga de dados antigos");
    }
    // Padrões de log casam na ingestão; a avaliação das janelas acontece aqui,
    // junto do resto do motor de alertas — é o que dá ao alerta de log a mesma
    // histerese, detecção de flapping e higiene de notificação das demais
    // regras (ver `syslog::matcher`).
    if let Some(servico) = syslog::SyslogService::from_context(ctx) {
        if let Err(error) = syslog::matcher::evaluate(ctx, &servico.matcher).await {
            tracing::warn!(%error, "falha ao avaliar padrões de log");
        }
    }
    // Os eventos que o ciclo publicou chegam aos outros processos pelo
    // `NOTIFY` do próprio commit (ADR 024); o ciclo não entrega nada de
    // outro processo.
    Ok(count)
}

/// Executa um grupo de monitores e processa o resultado de cada um como o de
/// qualquer monitor.
async fn run_group(
    ctx: &AppContext,
    groups: &MonitorGroups,
    index: usize,
    key: i64,
    now: chrono::DateTime<Utc>,
) -> AppResult<()> {
    let Some(group) = groups.get(index) else {
        return Ok(());
    };
    for (monitor_id, result) in group.run(ctx, key, now).await? {
        if let Err(error) = process_result(ctx, monitor_id, &result, None).await {
            tracing::warn!(%error, monitor_id, grupo = key, "falha ao processar resultado do grupo");
        }
    }
    Ok(())
}
