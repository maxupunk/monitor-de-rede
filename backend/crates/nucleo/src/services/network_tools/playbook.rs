//! Orquestrador de Playbooks de Diagnóstico de Rede.
//!
//! Executa checklists automatizados de verificação para incidentes e anomalias,
//! emitindo eventos de progresso passo a passo e gerando uma síntese diagnóstica
//! conclusiva com recomendações acionáveis.

use std::{
    net::{IpAddr, Ipv4Addr},
    time::Duration,
};

use futures::StreamExt;
use serde_json::json;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

const CLOUDFLARE_DNS_IP: IpAddr = IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1));
/// Acima disso a resolução DNS vira alerta no diagnóstico de internet.
const DNS_WARNING_THRESHOLD_MS: f64 = 300.0;

use super::{
    dns::latency::{measure_dns_lookup, DnsLookupOptions, DnsProtocol},
    icmp_probe::{probe_icmp, IcmpProbeOptions},
    speedtest::{self, SpeedTestEvent},
    tcp_probe::{probe_tcp, TcpProbeState},
    traceroute::{self, TracerouteOptions},
};
use crate::{
    dtos::diagnostics::{PlaybookStepResult, PlaybookSummary, TracerouteHop},
    services::monitoring::execution_guard::try_acquire_speedtest,
};

#[derive(Debug, Clone)]
pub enum PlaybookEvent {
    Step(PlaybookStepResult),
    Summary(PlaybookSummary),
    Done,
}

/// A síntese de um playbook: estado, diagnóstico e o que fazer.
type Synthesis = (&'static str, String, Vec<String>);

/// O diagnóstico da internet pelo **conjunto** das evidências. Um passo só não
/// condena a conexão: ICMP filtrado pela operadora com DNS e velocidade
/// funcionando não é "sem internet".
fn internet_synthesis(
    dns: &PlaybookStepResult,
    ping: &PlaybookStepResult,
    trace: &PlaybookStepResult,
    speed: &PlaybookStepResult,
    speed_measured: bool,
) -> Synthesis {
    let (dns_ok, ping_ok) = (dns.status != "failed", ping.status != "failed");
    let mut recommendations: Vec<String> = Vec::new();
    if !dns_ok {
        recommendations
            .push("Verifique se os servidores DNS configurados estão acessíveis.".into());
        recommendations.push(
            "Experimente utilizar servidores DNS públicos confiáveis (1.1.1.1 ou 8.8.8.8).".into(),
        );
    } else if dns.status == "warning" {
        recommendations.push(format!("O tempo de resposta do DNS está elevado (>{DNS_WARNING_THRESHOLD_MS:.0}ms). Considere configurar DNS com menor latência."));
    }
    if ping.status == "warning" {
        recommendations
            .push("Latência externa elevada ou perda intermitente de pacotes detectada.".into());
    }

    if !speed_measured && !dns_ok {
        if ping_ok {
            return (
                "failed",
                "A internet responde ao ping, mas a resolução de nomes falhou: sites e serviços \
                 não abrem pelo nome."
                    .into(),
                recommendations,
            );
        }
        recommendations.push("Não há conectividade com a internet. Verifique o cabo de rede/fibra e o status do modem/ONT.".into());
        recommendations.push(
            "Reinicie o roteador principal da borda caso o link não retorne em instantes.".into(),
        );
        return (
            "failed",
            "Falha crítica de conectividade com a internet detectada.".into(),
            recommendations,
        );
    }

    if !ping_ok {
        recommendations.push("O ping externo não respondeu, mas a internet funciona: o ICMP está sendo filtrado no caminho (firewall ou operadora).".into());
    } else if trace.status == "warning" {
        recommendations
            .push("Possível instabilidade em saltos intermediários da rota da operadora.".into());
    }
    if speed_measured && speed.status == "warning" {
        recommendations
            .push("A taxa de transferência medida está abaixo do perfil ótimo da conexão.".into());
    }
    let degraded = dns.status != "success"
        || (ping_ok && (ping.status != "success" || trace.status != "success"))
        || (speed_measured && speed.status != "success");
    if !speed_measured {
        recommendations
            .push("Refaça o diagnóstico para medir também a velocidade da conexão.".into());
    }
    let (status, diagnosis) = if degraded {
        (
            "warning",
            "Conexão com a internet ativa, porém apresentando degradação de desempenho ou latência.",
        )
    } else if !ping_ok {
        (
            "warning",
            "Conexão com a internet ativa: só o ping externo não responde.",
        )
    } else if speed_measured {
        (
            "success",
            "Conexão com a internet estável e operando dentro dos parâmetros ideais de desempenho.",
        )
    } else {
        (
            "warning",
            "Conexão com a internet ativa e estável, mas a velocidade não pôde ser medida agora.",
        )
    };
    (status, diagnosis.into(), recommendations)
}

/// O diagnóstico de um dispositivo pelo que respondeu.
fn device_synthesis(ping: &PlaybookStepResult, tcp_proves_alive: bool) -> Synthesis {
    match ping.status.as_str() {
        "success" => (
            "success",
            "O dispositivo responde normalmente via ICMP e está acessível na rede.".into(),
            Vec::new(),
        ),
        "warning" => (
            "warning",
            "O dispositivo está acessível, mas parte dos pacotes se perdeu no caminho.".into(),
            vec![
                "Verifique cabo, porta do switch ou sinal Wi-Fi do equipamento e refaça o \
                 diagnóstico para confirmar se a perda continua."
                    .into(),
            ],
        ),
        _ if tcp_proves_alive => (
            "warning",
            "Dispositivo está operacional e respondendo na rede, porém com ICMP filtrado ou \
             desativado."
                .into(),
            vec!["O dispositivo responde a conexões TCP, mas não responde ao ping ICMP. Verifique se as regras de firewall do equipamento estão bloqueando ICMP Echo Request.".into()],
        ),
        _ => (
            "failed",
            "Dispositivo inacessível: não respondeu a requisições ICMP nem a conexões TCP em \
             portas comuns."
                .into(),
            vec![
                "Verifique se o dispositivo está ligado e com o cabo de rede conectado ou sinal Wi-Fi adequado.".into(),
                "Confirme se o endereço IP não mudou e se pertence à sub-rede correta.".into(),
                "Verifique os switches e pontos de acesso intermediários na rota.".into(),
            ],
        ),
    }
}

/// Executa o Playbook de Saúde da Internet.
pub async fn run_internet_health_playbook(
    sender: mpsc::Sender<PlaybookEvent>,
    cancel: CancellationToken,
) -> PlaybookSummary {
    let mut steps = Vec::new();

    // Passo 1: Resolução DNS
    let dns_step = run_dns_check(&cancel).await;
    steps.push(dns_step.clone());
    if sender
        .send(PlaybookEvent::Step(dns_step.clone()))
        .await
        .is_err()
        || cancel.is_cancelled()
    {
        return build_cancelled_summary("internet_health", steps);
    }

    // Passo 2: Latência e Conectividade Externa (Ping)
    let ping_step = run_external_ping_check(&cancel).await;
    steps.push(ping_step.clone());
    if sender
        .send(PlaybookEvent::Step(ping_step.clone()))
        .await
        .is_err()
        || cancel.is_cancelled()
    {
        return build_cancelled_summary("internet_health", steps);
    }

    // Passo 3: Rota até a Internet (Traceroute)
    let trace_step = run_internet_traceroute_check(&cancel).await;
    steps.push(trace_step.clone());
    if sender
        .send(PlaybookEvent::Step(trace_step.clone()))
        .await
        .is_err()
        || cancel.is_cancelled()
    {
        return build_cancelled_summary("internet_health", steps);
    }

    // Passo 4: Teste de Desempenho e Velocidade WAN
    let (speed_step, speed_measured) = run_speed_check(&cancel).await;
    steps.push(speed_step.clone());
    if sender
        .send(PlaybookEvent::Step(speed_step.clone()))
        .await
        .is_err()
        || cancel.is_cancelled()
    {
        return build_cancelled_summary("internet_health", steps);
    }

    // Diagnóstico consolidado
    let (status, diagnosis, mut recommendations) = internet_synthesis(
        &dns_step,
        &ping_step,
        &trace_step,
        &speed_step,
        speed_measured,
    );

    if recommendations.is_empty() {
        recommendations.push("Nenhuma ação corretiva necessária no momento.".into());
    }

    let summary = PlaybookSummary {
        playbook_type: "internet_health".into(),
        target: Some("Internet / WAN".into()),
        status: status.into(),
        diagnosis,
        recommendations,
        steps,
    };

    let _ = sender.send(PlaybookEvent::Summary(summary.clone())).await;
    let _ = sender.send(PlaybookEvent::Done).await;
    summary
}

/// Executa o Playbook de Diagnóstico de Dispositivo.
pub async fn run_device_reachability_playbook(
    target_ip: IpAddr,
    device_name: Option<String>,
    sender: mpsc::Sender<PlaybookEvent>,
    cancel: CancellationToken,
) -> PlaybookSummary {
    let mut steps = Vec::new();

    let target_label = device_name.unwrap_or_else(|| target_ip.to_string());

    // Passo 1: Sonda ICMP (Ping)
    let ping_step = run_device_icmp_check(target_ip, &cancel).await;
    steps.push(ping_step.clone());
    if sender
        .send(PlaybookEvent::Step(ping_step.clone()))
        .await
        .is_err()
        || cancel.is_cancelled()
    {
        return build_cancelled_summary("device_reachability", steps);
    }

    // Passo 2: Sonda TCP em Portas de Serviço
    let tcp_step = run_device_tcp_check(target_ip, &cancel).await;
    let tcp_proves_alive = tcp_step.status == "success";
    steps.push(tcp_step.clone());
    if sender.send(PlaybookEvent::Step(tcp_step)).await.is_err() || cancel.is_cancelled() {
        return build_cancelled_summary("device_reachability", steps);
    }

    // Passo 3: Rota até o dispositivo (Traceroute)
    let trace_step = run_device_traceroute_check(target_ip, &cancel).await;
    steps.push(trace_step.clone());
    if sender.send(PlaybookEvent::Step(trace_step)).await.is_err() || cancel.is_cancelled() {
        return build_cancelled_summary("device_reachability", steps);
    }

    // Síntese diagnóstica baseada em evidências
    let (status, diagnosis, mut recommendations) = device_synthesis(&ping_step, tcp_proves_alive);

    if recommendations.is_empty() {
        recommendations.push("Nenhuma ação corretiva necessária.".into());
    }

    let summary = PlaybookSummary {
        playbook_type: "device_reachability".into(),
        target: Some(format!("{target_label} ({target_ip})")),
        status: status.into(),
        diagnosis,
        recommendations,
        steps,
    };

    let _ = sender.send(PlaybookEvent::Summary(summary.clone())).await;
    let _ = sender.send(PlaybookEvent::Done).await;
    summary
}

async fn run_dns_check(cancel: &CancellationToken) -> PlaybookStepResult {
    let hostname = "google.com";
    let options = DnsLookupOptions {
        hostname: hostname.into(),
        server: Some("1.1.1.1:53".into()),
        protocol: DnsProtocol::Udp,
        record_type: hickory_proto::rr::RecordType::A,
        doh_url: None,
        timeout_ms: 2_000,
    };

    let sample = measure_dns_lookup(options).await;
    if cancel.is_cancelled() {
        return cancelled_step(1, "Resolução DNS");
    }

    if sample.success && !sample.answers.is_empty() {
        let latency = sample.lookup_time_ms.unwrap_or(0.0);
        let status = if latency > DNS_WARNING_THRESHOLD_MS {
            "warning"
        } else {
            "success"
        };
        PlaybookStepResult {
            step_index: 1,
            step_name: "Resolução DNS".into(),
            description: "Consulta de resolução de nomes para servidores públicos (1.1.1.1)".into(),
            status: status.into(),
            message: Some(format!(
                "DNS respondendo em {:.1}ms com {} registro(s) encontrado(s)",
                latency,
                sample.answers.len()
            )),
            data: Some(json!({
                "latencyMs": latency,
                "answers": sample.answers,
            })),
        }
    } else {
        PlaybookStepResult {
            step_index: 1,
            step_name: "Resolução DNS".into(),
            description: "Consulta de resolução de nomes para servidores públicos".into(),
            status: "failed".into(),
            message: Some(format!(
                "Falha ao resolver {hostname}: {}",
                // Respondeu sem endereço nenhum (NXDOMAIN, filtro de DNS).
                sample.error.unwrap_or(sample.message)
            )),
            data: None,
        }
    }
}

async fn run_external_ping_check(cancel: &CancellationToken) -> PlaybookStepResult {
    let target = CLOUDFLARE_DNS_IP;
    let options = IcmpProbeOptions::new(3, Duration::from_millis(2_000));
    let res = probe_icmp(target, &options, cancel).await;

    if cancel.is_cancelled() {
        return cancelled_step(2, "Latência e Perda Externa");
    }

    if let Some(avg_rtt) = res.avg_rtt_ms {
        let status = if avg_rtt > 120.0 || res.packet_loss_pct > 0.0 {
            "warning"
        } else {
            "success"
        };
        PlaybookStepResult {
            step_index: 2,
            step_name: "Latência Externa (Ping)".into(),
            description: "Medição de latência ICMP contra o Cloudflare DNS (1.1.1.1)".into(),
            status: status.into(),
            message: Some(format!(
                "Conexão externa respondendo com latência média de {avg_rtt:.1}ms{}",
                loss_text(res.packet_loss_pct)
            )),
            data: Some(json!({
                "latencyMs": avg_rtt,
                "rtts": res.rtts,
                "packetLossPct": res.packet_loss_pct,
            })),
        }
    } else {
        PlaybookStepResult {
            step_index: 2,
            step_name: "Latência Externa (Ping)".into(),
            description: "Medição de latência ICMP contra o Cloudflare DNS (1.1.1.1)".into(),
            status: "failed".into(),
            message: Some("100% de perda de pacotes ao pingar endereço externo (1.1.1.1)".into()),
            data: None,
        }
    }
}

/// ", com 33% de perda de pacotes" — nada quando não houve perda.
fn loss_text(loss_pct: f64) -> String {
    if loss_pct > 0.0 {
        format!(", com {loss_pct:.0}% de perda de pacotes")
    } else {
        String::new()
    }
}

/// O que o traçado mostrou, sem chamar de concluída a rota que não chegou.
fn trace_text(hops: &[TracerouteHop]) -> String {
    let silent = hops.iter().filter(|hop| hop.status == "timeout").count();
    let Some(last) = hops.last() else {
        return "O traçado não pôde ser feito neste servidor".into();
    };
    match last.status.as_str() {
        "reached" => format!(
            "Destino alcançado em {} salto(s) ({silent} sem resposta)",
            hops.len()
        ),
        "unreachable" => format!(
            "{} avisou, no salto {}, que o destino não pode ser alcançado",
            last.ip.as_deref().unwrap_or("Um roteador"),
            last.hop
        ),
        _ => format!(
            "O destino não respondeu em {} salto(s) ({silent} sem resposta)",
            hops.len()
        ),
    }
}

async fn run_internet_traceroute_check(cancel: &CancellationToken) -> PlaybookStepResult {
    let target = CLOUDFLARE_DNS_IP;
    let (tx, mut rx) = mpsc::channel(32);
    let options = TracerouteOptions {
        max_hops: 12,
        timeout_ms: 1_200,
        probes_per_hop: 1,
    };

    let hops = traceroute::execute_traceroute(target, options, tx, cancel.clone()).await;
    while rx.recv().await.is_some() {}

    if cancel.is_cancelled() {
        return cancelled_step(3, "Traçado de Rota (Traceroute)");
    }

    let reached = hops.iter().any(|h| h.status == "reached");
    let total_hops = hops.len();
    let timeouts = hops.iter().filter(|h| h.status == "timeout").count();

    let status = if reached && timeouts <= 3 {
        "success"
    } else {
        "warning"
    };

    PlaybookStepResult {
        step_index: 3,
        step_name: "Traçado de Rota (Traceroute)".into(),
        description: "Mapeamento dos saltos intermediários até o destino público".into(),
        status: status.into(),
        message: Some(trace_text(&hops)),
        data: Some(json!({ "hopsCount": total_hops, "reached": reached })),
    }
}

/// O passo e se a velocidade foi mesmo medida.
async fn run_speed_check(cancel: &CancellationToken) -> (PlaybookStepResult, bool) {
    // Dois testes ao mesmo tempo dividem o link: os dois números sairiam errados.
    let Some(_guard) = try_acquire_speedtest() else {
        let step = PlaybookStepResult {
            step_index: 4,
            step_name: "Teste de Velocidade (WAN)".into(),
            description: "Medição de Download, Upload, Ping e Jitter via Cloudflare".into(),
            status: "warning".into(),
            message: Some(
                "Já há um teste de velocidade em andamento neste servidor; a velocidade não foi \
                 medida desta vez"
                    .into(),
            ),
            data: None,
        };
        return (step, false);
    };
    let (tx, mut rx) = mpsc::channel(16);
    let task_cancel = cancel.clone();

    let speed_handle =
        tokio::spawn(async move { speedtest::execute_wan_speedtest(tx, task_cancel, None).await });

    let mut last_progress = None;
    let mut failure = None;
    while let Some(event) = rx.recv().await {
        match event {
            SpeedTestEvent::Progress(prog) => last_progress = Some(prog),
            SpeedTestEvent::Error(reason) => failure = Some(reason),
            SpeedTestEvent::Complete(_) => {}
        }
    }

    let result = speed_handle.await.ok().flatten();

    if cancel.is_cancelled() {
        return (cancelled_step(4, "Teste de Velocidade WAN"), false);
    }

    let measured = result.is_some();
    let step = if let Some(res) = result {
        let status = if res.download_mbps < 5.0 || res.jitter_ms > 40.0 {
            "warning"
        } else {
            "success"
        };
        PlaybookStepResult {
            step_index: 4,
            step_name: "Teste de Velocidade (WAN)".into(),
            description: "Medição de Download, Upload, Ping e Jitter via Cloudflare".into(),
            status: status.into(),
            message: Some(format!(
                "Download: {:.1} Mbps | Upload: {:.1} Mbps | Ping: {:.1} ms | Jitter: {:.1} ms",
                res.download_mbps, res.upload_mbps, res.ping_ms, res.jitter_ms
            )),
            data: Some(json!(res)),
        }
    } else {
        PlaybookStepResult {
            step_index: 4,
            step_name: "Teste de Velocidade (WAN)".into(),
            description: "Medição de Download, Upload, Ping e Jitter via Cloudflare".into(),
            status: "warning".into(),
            message: Some(failure.unwrap_or_else(|| {
                "Teste de velocidade não pôde ser completado integralmente".into()
            })),
            data: last_progress.map(|p| json!(p)),
        }
    };
    (step, measured)
}

async fn run_device_icmp_check(target: IpAddr, cancel: &CancellationToken) -> PlaybookStepResult {
    let options = IcmpProbeOptions::new(3, Duration::from_millis(1_500));
    let res = probe_icmp(target, &options, cancel).await;

    if cancel.is_cancelled() {
        return cancelled_step(1, "Sonda ICMP (Ping)");
    }

    if let Some(avg_rtt) = res.avg_rtt_ms {
        PlaybookStepResult {
            step_index: 1,
            step_name: "Sonda ICMP (Ping)".into(),
            description: format!("Envio de 3 pacotes Echo Request para {target}"),
            status: if res.packet_loss_pct > 0.0 {
                "warning"
            } else {
                "success"
            }
            .into(),
            message: Some(format!(
                "Host respondendo (latência média: {avg_rtt:.1}ms){}",
                loss_text(res.packet_loss_pct)
            )),
            data: Some(json!({
                "latencyMs": avg_rtt,
                "rtts": res.rtts,
                "packetLossPct": res.packet_loss_pct,
            })),
        }
    } else {
        PlaybookStepResult {
            step_index: 1,
            step_name: "Sonda ICMP (Ping)".into(),
            description: format!("Envio de 3 pacotes Echo Request para {target}"),
            status: "failed".into(),
            message: Some("100% de perda de pacotes ICMP".into()),
            data: None,
        }
    }
}

async fn run_device_tcp_check(target: IpAddr, cancel: &CancellationToken) -> PlaybookStepResult {
    let common_ports: &[u16] = &[80, 443, 22, 53, 8080, 3389, 445];
    let timeout = std::time::Duration::from_millis(800);
    if cancel.is_cancelled() {
        return cancelled_step(2, "Sonda TCP de Portas");
    }

    let probes = futures::stream::iter(common_ports.iter().copied())
        .map(|port| async move {
            let addr = std::net::SocketAddr::new(target, port);
            let obs = probe_tcp(addr, timeout).await;
            (port, obs.state)
        })
        .buffer_unordered(16);

    let results: Vec<(u16, TcpProbeState)> = tokio::select! {
        biased;
        _ = cancel.cancelled() => return cancelled_step(2, "Sonda TCP de Portas"),
        results = probes.collect() => results,
    };
    let mut open_ports: Vec<u16> = results
        .iter()
        .filter(|(_, state)| *state == TcpProbeState::Open)
        .map(|(port, _)| *port)
        .collect();
    open_ports.sort_unstable();
    // Porta recusada (RST) também é resposta do host: ele está vivo.
    let refused = results
        .iter()
        .any(|(_, state)| *state == TcpProbeState::Closed);

    if !open_ports.is_empty() {
        PlaybookStepResult {
            step_index: 2,
            step_name: "Sonda TCP de Portas".into(),
            description: "Verificação de conectividade TCP em portas comuns de serviço".into(),
            status: "success".into(),
            message: Some(format!(
                "Host responde em conexões TCP nas portas: {:?}",
                open_ports
            )),
            data: Some(json!({ "openPorts": open_ports })),
        }
    } else if refused {
        PlaybookStepResult {
            step_index: 2,
            step_name: "Sonda TCP de Portas".into(),
            description: "Verificação de conectividade TCP em portas comuns de serviço".into(),
            status: "success".into(),
            message: Some(
                "Host respondeu recusando as conexões: está na rede, sem serviço nas portas comuns"
                    .into(),
            ),
            data: Some(json!({ "openPorts": open_ports, "checkedPorts": common_ports })),
        }
    } else {
        PlaybookStepResult {
            step_index: 2,
            step_name: "Sonda TCP de Portas".into(),
            description: "Verificação de conectividade TCP em portas comuns de serviço".into(),
            status: "failed".into(),
            message: Some("Nenhuma porta TCP respondeu à tentativa de conexão".into()),
            data: Some(json!({ "checkedPorts": common_ports })),
        }
    }
}

async fn run_device_traceroute_check(
    target: IpAddr,
    cancel: &CancellationToken,
) -> PlaybookStepResult {
    let (tx, mut rx) = mpsc::channel(32);
    let options = TracerouteOptions {
        max_hops: 15,
        timeout_ms: 1_200,
        probes_per_hop: 1,
    };

    let hops = traceroute::execute_traceroute(target, options, tx, cancel.clone()).await;
    while rx.recv().await.is_some() {}

    if cancel.is_cancelled() {
        return cancelled_step(3, "Traçado de Rota Local");
    }

    let reached = hops.iter().any(|h| h.status == "reached");
    let total_hops = hops.len();

    let status = if reached { "success" } else { "warning" };
    PlaybookStepResult {
        step_index: 3,
        step_name: "Traçado de Rota Local".into(),
        description: format!("Mapeamento dos nós de rede até {target}"),
        status: status.into(),
        message: Some(trace_text(&hops)),
        data: Some(json!({ "hopsCount": total_hops, "reached": reached })),
    }
}

fn cancelled_step(step_index: u8, step_name: &str) -> PlaybookStepResult {
    PlaybookStepResult {
        step_index,
        step_name: step_name.into(),
        description: "Execução cancelada pelo usuário".into(),
        status: "failed".into(),
        message: Some("Cancelado".into()),
        data: None,
    }
}

fn build_cancelled_summary(playbook_type: &str, steps: Vec<PlaybookStepResult>) -> PlaybookSummary {
    PlaybookSummary {
        playbook_type: playbook_type.into(),
        target: None,
        status: "failed".into(),
        diagnosis: "Execução do playbook cancelada pelo usuário.".into(),
        recommendations: vec![
            "Execute o diagnóstico novamente para obter uma análise completa.".into(),
        ],
        steps,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(status: &str) -> PlaybookStepResult {
        PlaybookStepResult {
            step_index: 1,
            step_name: String::new(),
            description: String::new(),
            status: status.into(),
            message: None,
            data: None,
        }
    }

    fn internet(statuses: [&str; 4], measured: bool) -> Synthesis {
        let [dns, ping, trace, speed] = statuses.map(step);
        internet_synthesis(&dns, &ping, &trace, &speed, measured)
    }

    #[test]
    fn icmp_filtrado_com_internet_funcionando_nao_e_queda() {
        let (status, diagnosis, advice) =
            internet(["success", "failed", "warning", "success"], true);
        assert!(diagnosis.contains("só o ping externo"), "{diagnosis}");
        assert_eq!(status, "warning");
        assert!(advice.iter().any(|line| line.contains("ICMP")));
        assert!(!advice.iter().any(|line| line.contains("Reinicie")));
    }

    #[test]
    fn sem_dns_nem_ping_nem_velocidade_e_queda() {
        let (status, diagnosis, advice) =
            internet(["failed", "failed", "warning", "warning"], false);
        assert_eq!(status, "failed");
        assert!(diagnosis.contains("Falha crítica"));
        assert!(advice.iter().any(|line| line.contains("cabo")));

        // Só os nomes não resolvem: o cabo não é o problema.
        let (status, diagnosis, advice) =
            internet(["failed", "success", "success", "warning"], false);
        assert_eq!(status, "failed");
        assert!(diagnosis.contains("resolução de nomes"));
        assert!(!advice.iter().any(|line| line.contains("cabo")));
    }

    #[test]
    fn velocidade_nao_medida_nao_vira_degradacao() {
        let (status, diagnosis, _) = internet(["success", "success", "success", "warning"], false);
        assert_eq!(status, "warning");
        assert!(diagnosis.contains("não pôde ser medida"), "{diagnosis}");
        let (status, _, advice) = internet(["success"; 4], true);
        assert_eq!((status, advice.len()), ("success", 0));
    }

    #[test]
    fn perda_parcial_no_dispositivo_nao_e_normal() {
        assert_eq!(device_synthesis(&step("success"), false).0, "success");
        assert_eq!(device_synthesis(&step("warning"), true).0, "warning");
        assert_eq!(device_synthesis(&step("failed"), true).0, "warning");
        assert_eq!(device_synthesis(&step("failed"), false).0, "failed");
    }

    #[test]
    fn rota_que_nao_chegou_nao_e_dita_concluida() {
        let hop = |hop, status: &str| TracerouteHop {
            hop,
            ip: (status != "timeout").then(|| "192.0.2.1".into()),
            hostname: None,
            rtt_ms: vec![],
            avg_rtt_ms: None,
            status: status.into(),
        };
        let cut = trace_text(&[hop(1, "intermediate"), hop(2, "timeout")]);
        assert!(cut.contains("não respondeu em 2"), "{cut}");
        let blocked = trace_text(&[hop(1, "unreachable")]);
        assert!(blocked.contains("192.0.2.1 avisou"), "{blocked}");
        assert!(trace_text(&[hop(1, "reached")]).contains("alcançado em 1"));
        assert!(trace_text(&[]).contains("não pôde ser feito"));
    }

    /// Todas as portas recusam: o host está vivo, só não tem serviço.
    #[tokio::test]
    async fn porta_recusada_prova_que_o_host_esta_vivo() {
        let step =
            run_device_tcp_check(IpAddr::from([127, 0, 0, 1]), &CancellationToken::new()).await;
        assert_eq!(step.status, "success", "{step:?}");
    }
}
