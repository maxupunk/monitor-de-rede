//! Serviço de Traceroute ICMP nativo em Rust.
//!
//! Envia sondas ICMP com TTL incremental (1 a max_hops), capturando mensagens
//! ICMP Time Exceeded (Tipo 11) de roteadores intermediários e Echo Reply do
//! destino final. Não requer privilégios de root (usa SOCK_DGRAM e ADR 003).
//!
//! No Linux — o alvo de produção — o "time exceeded" só chega a um socket
//! DGRAM pela fila de erros, que o `surge-ping` não lê; por isso a sonda de lá
//! é própria ([`error_queue`]).

#[cfg(target_os = "linux")]
mod error_queue;

use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    time::Duration,
};

use surge_ping::{Client, IcmpPacket, PingIdentifier, PingSequence, Pinger};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::{
    dtos::diagnostics::TracerouteHop,
    services::network_tools::{
        dns::wire::{answers, decode_message, encode_query},
        icmp_probe::{create_icmp_client, duration_to_ms, is_echo_reply, round_two},
    },
    services::shared::cidr::is_internal_address,
};

pub const DEFAULT_MAX_HOPS: u8 = 30;
pub const MAX_ALLOWED_HOPS: u8 = 64;
pub const DEFAULT_TIMEOUT_MS: u64 = 1_500;
pub const DEFAULT_PROBES_PER_HOP: u8 = 3;
const PAYLOAD_LEN: usize = 56;
const REVERSE_DNS_TIMEOUT: Duration = Duration::from_millis(400);

#[derive(Debug, Clone)]
pub struct TracerouteOptions {
    pub max_hops: u8,
    pub timeout_ms: u64,
    pub probes_per_hop: u8,
}

impl Default for TracerouteOptions {
    fn default() -> Self {
        Self {
            max_hops: DEFAULT_MAX_HOPS,
            timeout_ms: DEFAULT_TIMEOUT_MS,
            probes_per_hop: DEFAULT_PROBES_PER_HOP,
        }
    }
}

impl TracerouteOptions {
    pub fn new(max_hops: Option<u8>, timeout_ms: Option<u64>, probes_per_hop: Option<u8>) -> Self {
        Self {
            max_hops: max_hops
                .unwrap_or(DEFAULT_MAX_HOPS)
                .clamp(1, MAX_ALLOWED_HOPS),
            timeout_ms: timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS).clamp(200, 5_000),
            probes_per_hop: probes_per_hop.unwrap_or(DEFAULT_PROBES_PER_HOP).clamp(1, 3),
        }
    }
}

#[derive(Debug, Clone)]
pub enum TracerouteEvent {
    Hop(TracerouteHop),
    /// O traçado parou antes do destino por um motivo que vale dizer.
    Error(String),
    Done,
}

/// Quem respondeu a uma sonda.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum HopAnswer {
    /// O destino.
    Target(IpAddr),
    /// Um roteador do caminho: o TTL acabou nele.
    Router(IpAddr),
    /// Alguém avisou que o destino não pode ser alcançado.
    Unreachable(IpAddr),
}

impl HopAnswer {
    fn ip(self) -> IpAddr {
        match self {
            Self::Target(ip) | Self::Router(ip) | Self::Unreachable(ip) => ip,
        }
    }

    fn status(self) -> &'static str {
        match self {
            Self::Target(_) => "reached",
            Self::Router(_) => "intermediate",
            Self::Unreachable(_) => "unreachable",
        }
    }

    /// O erro que o próprio destino manda prova que se chegou a ele.
    fn toward(self, target: IpAddr) -> Self {
        if self.ip() == target {
            Self::Target(target)
        } else {
            self
        }
    }

    /// A leitura de um pacote do `surge-ping`, que entrega como resposta
    /// tanto o eco quanto o erro ICMP que o caminho mandou.
    fn of_packet(packet: &IcmpPacket) -> Self {
        let (source, time_exceeded) = match packet {
            IcmpPacket::V4(v4) => (IpAddr::V4(v4.get_source()), v4.get_icmp_type().0 == 11),
            IcmpPacket::V6(v6) => (IpAddr::V6(v6.get_source()), v6.get_icmpv6_type().0 == 3),
        };
        if is_echo_reply(packet) {
            Self::Target(source)
        } else if time_exceeded {
            Self::Router(source)
        } else {
            Self::Unreachable(source)
        }
    }
}

/// As sondas de um salto, com o TTL dele.
enum HopProber {
    #[cfg(target_os = "linux")]
    ErrorQueue(error_queue::HopSocket),
    /// O cliente vai junto: descartá-lo encerra a leitura das respostas.
    Surge(#[allow(dead_code)] Client, Box<Pinger>),
}

impl HopProber {
    async fn open(target: IpAddr, ttl: u8) -> std::io::Result<Self> {
        #[cfg(target_os = "linux")]
        if let Ok(socket) = error_queue::HopSocket::open(target, ttl) {
            return Ok(Self::ErrorQueue(socket));
        }
        let client = create_icmp_client(target.is_ipv4(), Some(u32::from(ttl)))?;
        let pinger = client.pinger(target, PingIdentifier(rand::random())).await;
        Ok(Self::Surge(client, Box::new(pinger)))
    }

    async fn probe(
        &mut self,
        seq: u16,
        payload: &[u8],
        timeout: Duration,
    ) -> Option<(HopAnswer, Duration)> {
        match self {
            #[cfg(target_os = "linux")]
            Self::ErrorQueue(socket) => socket.probe(seq, payload, timeout).await,
            Self::Surge(_, pinger) => {
                pinger.timeout(timeout);
                let (packet, rtt) = pinger.ping(PingSequence(seq), payload).await.ok()?;
                Some((HopAnswer::of_packet(&packet), rtt))
            }
        }
    }
}

/// Executa o traceroute ICMP até o endereço IP especificado.
///
/// Cada salto é transmitido pelo canal `sender` assim que suas sondas
/// concluem, permitindo streaming em tempo real no frontend.
pub async fn execute_traceroute(
    target: IpAddr,
    options: TracerouteOptions,
    sender: mpsc::Sender<TracerouteEvent>,
    cancel: CancellationToken,
) -> Vec<TracerouteHop> {
    let mut hops = Vec::new();
    let probe_timeout = Duration::from_millis(options.timeout_ms);
    let payload = vec![0u8; PAYLOAD_LEN];

    for hop_num in 1..=options.max_hops {
        if cancel.is_cancelled() {
            break;
        }

        let mut prober = match HopProber::open(target, hop_num).await {
            Ok(prober) => prober,
            Err(err) => {
                tracing::warn!(%err, hop = hop_num, "falha ao criar socket ICMP com TTL");
                let _ = sender
                    .send(TracerouteEvent::Error(format!(
                        "Este servidor não conseguiu abrir o socket ICMP do traceroute: {err}"
                    )))
                    .await;
                break;
            }
        };

        let mut rtts: Vec<Option<f64>> = Vec::with_capacity(usize::from(options.probes_per_hop));
        let mut answered: Option<HopAnswer> = None;

        for seq in 0..options.probes_per_hop {
            let result = tokio::select! {
                biased;
                _ = cancel.cancelled() => break,
                res = prober.probe(seq.into(), &payload, probe_timeout) => res,
            };
            rtts.push(result.map(|(_, rtt)| duration_to_ms(rtt)));
            if let Some((answer, _)) = result {
                let answer = answer.toward(target);
                // Uma sonda que chega ao destino vale mais que o resto.
                if answered.is_none() || matches!(answer, HopAnswer::Target(_)) {
                    answered = Some(answer);
                }
            }
        }

        if cancel.is_cancelled() {
            break;
        }

        // Calcula média de RTT das sondas bem-sucedidas
        let successful_rtts: Vec<f64> = rtts.iter().flatten().copied().collect();
        let avg_rtt = if successful_rtts.is_empty() {
            None
        } else {
            let sum: f64 = successful_rtts.iter().sum();
            Some(round_two(sum / successful_rtts.len() as f64))
        };

        let resolved_ip = answered.map(HopAnswer::ip);
        let status = answered.map_or("timeout", HopAnswer::status).to_string();

        // Resolução reversa de DNS assíncrona com timeout estrito
        let hostname = if let Some(ip) = resolved_ip {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => break,
                res = resolve_reverse_dns(ip) => res,
            }
        } else {
            None
        };

        let hop = TracerouteHop {
            hop: hop_num,
            ip: resolved_ip.map(|ip| ip.to_string()),
            hostname,
            rtt_ms: rtts,
            avg_rtt_ms: avg_rtt,
            status,
        };

        hops.push(hop.clone());
        if sender.send(TracerouteEvent::Hop(hop)).await.is_err() {
            break;
        }

        match answered {
            Some(HopAnswer::Target(_)) => break,
            // Os saltos seguintes só repetiriam este mesmo aviso.
            Some(HopAnswer::Unreachable(ip)) => {
                let _ = sender
                    .send(TracerouteEvent::Error(format!(
                        "{ip} avisou que {target} não pode ser alcançado: sem rota até ele ou \
                         equipamento desligado"
                    )))
                    .await;
                break;
            }
            _ => {}
        }
        if cancel.is_cancelled() {
            break;
        }
    }

    hops
}

/// Consulta o registro PTR para resolução reversa de hostname.
///
/// Endereço interno não é consultado: o resolvedor público não o conhece, e a
/// pergunta só contaria a ele como é a rede por dentro.
async fn resolve_reverse_dns(ip: IpAddr) -> Option<String> {
    if is_internal_address(ip) {
        return None;
    }
    tokio::time::timeout(REVERSE_DNS_TIMEOUT, async {
        let ptr_name = match ip {
            IpAddr::V4(v4) => {
                let octets = v4.octets();
                format!(
                    "{}.{}.{}.{}.in-addr.arpa",
                    octets[3], octets[2], octets[1], octets[0]
                )
            }
            IpAddr::V6(_) => return None,
        };

        let query_bytes = encode_query(&ptr_name, hickory_proto::rr::RecordType::PTR).ok()?;
        let socket = tokio::net::UdpSocket::bind("0.0.0.0:0").await.ok()?;
        let server: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)), 53);
        socket.send_to(&query_bytes, server).await.ok()?;

        let mut buf = [0u8; 512];
        let (len, _) = socket.recv_from(&mut buf).await.ok()?;
        let msg = decode_message(&buf[..len]).ok()?;
        let res = answers(&msg);
        res.into_iter()
            .find(|ans| ans.record_type == "PTR")
            .map(|ans| ans.value.trim_end_matches('.').to_string())
    })
    .await
    .ok()
    .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_respeitam_limites_e_valores_padrao() {
        let opt = TracerouteOptions::new(None, None, None);
        assert_eq!(opt.max_hops, DEFAULT_MAX_HOPS);
        assert_eq!(opt.timeout_ms, DEFAULT_TIMEOUT_MS);
        assert_eq!(opt.probes_per_hop, DEFAULT_PROBES_PER_HOP);

        let opt_clamped = TracerouteOptions::new(Some(100), Some(50), Some(10));
        assert_eq!(opt_clamped.max_hops, MAX_ALLOWED_HOPS);
        assert_eq!(opt_clamped.timeout_ms, 200);
        assert_eq!(opt_clamped.probes_per_hop, 3);
    }

    #[test]
    fn erro_vindo_do_destino_prova_que_se_chegou_a_ele() {
        let target: IpAddr = "192.0.2.9".parse().unwrap();
        let router: IpAddr = "192.0.2.1".parse().unwrap();
        assert_eq!(
            HopAnswer::Unreachable(target).toward(target).status(),
            "reached"
        );
        assert_eq!(
            HopAnswer::Unreachable(router).toward(target).status(),
            "unreachable"
        );
        assert_eq!(
            HopAnswer::Router(router).toward(target).status(),
            "intermediate"
        );
    }

    #[tokio::test]
    async fn loopback_e_alcancado_no_primeiro_salto() {
        let (sender, mut receiver) = mpsc::channel(8);
        let hops = execute_traceroute(
            "127.0.0.1".parse().unwrap(),
            TracerouteOptions::new(Some(3), Some(1_000), Some(1)),
            sender,
            CancellationToken::new(),
        )
        .await;
        // Sem socket ICMP no ambiente o motivo sai no stream, não um traçado
        // vazio que parece concluído.
        match receiver.recv().await {
            Some(TracerouteEvent::Hop(hop)) => {
                assert_eq!(hop.status, "reached");
                assert_eq!(hops.len(), 1);
            }
            Some(TracerouteEvent::Error(message)) => assert!(message.contains("socket ICMP")),
            other => panic!("evento inesperado: {other:?}"),
        }
    }
}
