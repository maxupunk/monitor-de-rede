//! A varredura em dois estágios, lote a lote do CIDR.
//!
//! 1. **Quem está vivo** (`sweep`): ping em todo endereço; a tabela de
//!    vizinhos revela quem bloqueia ICMP mas responde ARP. Só quando a faixa
//!    não é do mesmo enlace (rede roteada, Docker em bridge) os mudos passam
//!    por um punhado de portas TCP — um `RST` já prova o host.
//! 2. **O que cada vivo é** (`identify`): portas da tabela de assinaturas,
//!    SNMP, nomes (PTR/NetBIOS) e a página web, em paralelo e só nos vivos.
//!
//! Antes, portas e SNMP rodavam em **todos** os endereços, oito hosts por vez:
//! um /24 vazio levava mais de um minuto esperando timeout. Agora o custo
//! acompanha o número de hosts que existem, não o tamanho da faixa.
//!
//! mDNS e SSDP pertencem à interface, não ao lote: rodam uma vez, em paralelo
//! com o primeiro sweep.

use std::{
    collections::{BTreeMap, BTreeSet},
    net::IpAddr,
};

use reqwest::Client;
use tokio_util::sync::CancellationToken;

use super::{
    cidr_range::{expand_cidr_batch, parse_cidr_range, MAX_SCAN_HOSTS},
    fingerprints,
    merger::{merge_with_gateway, DiscoveredHost},
    progress::{phase, ScanReporter, Stage},
    scanners::{arp, http, icmp, mdns, names, ports, snmp, ssdp},
};
use crate::snmp::service::DetectCandidate;
use netmonitor_core::{
    network_tools::ping_client::PingClient,
    shared::{
        cidr::is_scan_host,
        errors::{AppError, AppResult},
    },
};

/// O que varrer: a faixa e, quando a rede tem, o gateway cadastrado.
#[derive(Debug, Clone)]
pub struct ScanTarget {
    pub cidr: String,
    pub gateway: Option<IpAddr>,
    /// As credenciais SNMP a tentar em cada host. Vazio é o `public` de
    /// fábrica ([`DetectCandidate::from_profiles`]) — o caso do agente
    /// remoto, que não recebe os segredos da central.
    pub snmp_candidates: Vec<DetectCandidate>,
}

impl ScanTarget {
    #[must_use]
    pub fn new(cidr: impl Into<String>) -> Self {
        Self {
            cidr: cidr.into(),
            gateway: None,
            snmp_candidates: Vec::new(),
        }
    }

    #[must_use]
    pub fn with_snmp_candidates(mut self, candidates: Vec<DetectCandidate>) -> Self {
        self.snmp_candidates = candidates;
        self
    }

    #[must_use]
    pub fn with_gateway(mut self, gateway: Option<&str>) -> Self {
        self.gateway = gateway.and_then(|value| value.trim().parse().ok());
        self
    }
}

fn ensure_running(cancel: &CancellationToken) -> AppResult<()> {
    if cancel.is_cancelled() {
        Err(AppError::BusinessRule("Varredura cancelada.".into()))
    } else {
        Ok(())
    }
}

/// Partes da barra de um lote: o sweep ocupa a primeira metade, a
/// identificação a segunda. A barra só anda para frente.
struct Batch {
    offset: usize,
    len: usize,
    total: usize,
}

impl Batch {
    /// Posição na barra a `percent`% do lote.
    const fn at(&self, percent: usize) -> usize {
        self.offset + self.len * percent / 100
    }
}

struct AbortOnDrop<T>(Option<tokio::task::JoinHandle<T>>);

impl<T> AbortOnDrop<T> {
    fn take(&mut self) -> Option<tokio::task::JoinHandle<T>> {
        self.0.take()
    }
}

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
        }
    }
}

/// `ping` ausente não interrompe a varredura: sem ICMP, a presença vem da
/// tabela de vizinhos e da prova por TCP em todos os endereços — mais lenta,
/// mas encontra o parque em vez de falhar inteira.
pub async fn scan(
    ping: Option<&PingClient>,
    target: &ScanTarget,
    cancel: CancellationToken,
    reporter: &ScanReporter,
) -> AppResult<Vec<DiscoveredHost>> {
    let range = parse_cidr_range(&target.cidr)?;
    let total = range.usable_hosts as usize;
    let gateway = target.gateway.map(|ip| ip.to_string());
    let client = http::client()?;
    reporter.phase(phase::SWEEP, 0, total);

    let mut multicast = AbortOnDrop(Some(tokio::spawn(multicast(
        client.clone(),
        target.cidr.clone(),
    ))));
    let mut merged: Vec<DiscoveredHost> = Vec::new();
    let mut offset = 0_u32;
    while offset < range.usable_hosts {
        ensure_running(&cancel)?;
        let addresses = expand_cidr_batch(&target.cidr, offset, MAX_SCAN_HOSTS as usize)?;
        if addresses.is_empty() {
            break;
        }
        let batch = Batch {
            offset: offset as usize,
            len: addresses.len(),
            total,
        };

        let presence = presence(ping, &addresses, &cancel, reporter, &batch).await?;
        let mut found = vec![presence.alive.clone()];
        if let Some(task) = multicast.take() {
            found.push(task.await.unwrap_or_default());
        }
        merged = merge_with_gateway(std::iter::once(merged).chain(found), gateway.as_deref());
        reporter.hosts(&merged);
        reporter.log(presence.summary(addresses.len()));

        // Primeiro quem já respondeu: a prova de vida por TCP dos mudos é uma
        // rajada de SYN para endereços que não existem, e um proxy de rede
        // (Docker Desktop, rootless) leva segundos para se recuperar dela —
        // feita antes, ela zerava as portas de todo mundo.
        ensure_running(&cancel)?;
        let in_batch: BTreeSet<String> = addresses.iter().map(ToString::to_string).collect();
        let living: Vec<&DiscoveredHost> = merged
            .iter()
            .filter(|host| in_batch.contains(&host.ip_address))
            .collect();
        let known: BTreeSet<String> = living.iter().map(|host| host.ip_address.clone()).collect();
        let identified = identify(
            &living,
            &client,
            target,
            &cancel,
            &reporter.stage(
                phase::IDENTIFY,
                batch.at(25),
                batch.at(80) - batch.at(25),
                total,
            ),
        )
        .await;
        let identified = in_scope(identified, &target.cidr);
        let identified = trust_router_arp(identified, &merged, presence.on_link);
        merged = merge_with_gateway([merged, identified], gateway.as_deref());
        reporter.hosts(&merged);

        ensure_running(&cancel)?;
        let proven = prove_silent(&presence, &cancel, reporter, &batch).await;
        if !proven.is_empty() {
            merged = merge_with_gateway([merged, proven], gateway.as_deref());
        }
        let newcomers: BTreeSet<String> = merged
            .iter()
            .map(|host| host.ip_address.clone())
            .filter(|ip| in_batch.contains(ip) && !known.contains(ip))
            .collect();
        if !newcomers.is_empty() {
            let hosts: Vec<&DiscoveredHost> = merged
                .iter()
                .filter(|host| newcomers.contains(&host.ip_address))
                .collect();
            let identified = identify(
                &hosts,
                &client,
                target,
                &cancel,
                &reporter.stage(
                    phase::IDENTIFY,
                    batch.at(90),
                    batch.at(100) - batch.at(90),
                    total,
                ),
            )
            .await;
            let identified = in_scope(identified, &target.cidr);
            let identified = trust_router_arp(identified, &merged, presence.on_link);
            merged = merge_with_gateway([merged, identified], gateway.as_deref());
        }
        reporter.hosts(&merged);
        reporter.log(identification_summary(
            merged
                .iter()
                .filter(|host| in_batch.contains(&host.ip_address)),
            newcomers.len(),
        ));

        offset = offset.saturating_add(addresses.len() as u32);
    }
    ensure_running(&cancel)?;
    Ok(merged)
}

/// O que o ping e a tabela de vizinhos deixam: quem já está provado e quem
/// ainda precisa de prova por TCP.
struct Presence {
    /// Responderam ao ping ou estão confirmados na tabela de vizinhos.
    alive: Vec<DiscoveredHost>,
    /// Mudos a provar por TCP.
    silent: Vec<IpAddr>,
    /// Vizinhos lembrados (com MAC), que só valem se o TCP provar.
    stale: Vec<DiscoveredHost>,
    pinged: usize,
    neighbors: usize,
    /// A faixa é do mesmo enlace e foi pingada: quem existe já apareceu na
    /// tabela de vizinhos daqui.
    on_link: bool,
    /// O ping rodou. Sem ele, `pinged` é zero por falta de medição, não de hosts.
    icmp: bool,
}

impl Presence {
    fn summary(&self, addresses: usize) -> String {
        if !self.icmp {
            return format!(
                "Ping indisponível: {} de {addresses} endereço(s) na tabela de vizinhos (ARP);                  os demais passam pela prova de vida por TCP.",
                self.neighbors
            );
        }
        let mut line = format!(
            "{} de {addresses} endereço(s) responderam ao ping; {} na tabela de vizinhos (ARP).",
            self.pinged, self.neighbors
        );
        if self.neighbors == 0 && self.pinged > 0 {
            line.push_str(
                " Sem MAC visível nesta faixa (contêiner em bridge ou rede roteada): o fabricante \
                 pelo MAC fica indisponível — use o docker-compose.host.yml para ver a camada 2.",
            );
        }
        line
    }
}

/// Estágio 1: quem responde ICMP ou ARP.
async fn presence(
    ping: Option<&PingClient>,
    addresses: &[IpAddr],
    cancel: &CancellationToken,
    reporter: &ScanReporter,
    batch: &Batch,
) -> AppResult<Presence> {
    let stage = reporter.stage(
        phase::SWEEP,
        batch.at(0),
        batch.at(25) - batch.at(0),
        batch.total,
    );
    let icmp_hosts = match ping {
        Some(ping) => icmp::scan(ping, addresses, cancel.clone(), &stage).await?,
        None => Vec::new(),
    };
    let pinged: BTreeSet<String> = icmp_hosts
        .iter()
        .map(|host| host.ip_address.clone())
        .collect();

    // O ping obriga o kernel a resolver o MAC de cada endereço: quem bloqueia
    // ICMP ainda aparece na tabela de vizinhos.
    let neighbors = arp::scan(addresses).await;
    let neighbor_count = neighbors.len();
    let on_link = ping.is_some() && neighbors.iter().any(arp::is_confirmed);
    let (confirmed, stale): (Vec<_>, Vec<_>) = neighbors
        .into_iter()
        .partition(|host| arp::is_confirmed(host) || pinged.contains(&host.ip_address));
    let known: BTreeSet<String> = pinged
        .iter()
        .cloned()
        .chain(confirmed.iter().map(|host| host.ip_address.clone()))
        .collect();

    // No mesmo enlace, quem não respondeu ARP não existe: só as lembranças
    // velhas da tabela precisam de prova. Fora dele, todo mudo é suspeito — e
    // sem ping também, porque foi o ping que faria o kernel perguntar o ARP.
    let silent: Vec<IpAddr> = if on_link {
        stale
            .iter()
            .filter_map(|host| host.ip_address.parse().ok())
            .collect()
    } else {
        addresses
            .iter()
            .filter(|ip| !known.contains(&ip.to_string()))
            .copied()
            .collect()
    };
    Ok(Presence {
        pinged: pinged.len(),
        neighbors: neighbor_count,
        on_link,
        icmp: ping.is_some(),
        alive: [icmp_hosts, confirmed].concat(),
        silent,
        stale,
    })
}

/// Prova de vida por TCP dos mudos. Se a rede responde ping, quem não
/// respondeu quase sempre é Windows com firewall ou um painel web: poucas
/// portas bastam e a rajada fica pequena. Sem nenhum ping, a lista é a
/// completa.
async fn prove_silent(
    presence: &Presence,
    cancel: &CancellationToken,
    reporter: &ScanReporter,
    batch: &Batch,
) -> Vec<DiscoveredHost> {
    if presence.silent.is_empty() {
        return Vec::new();
    }
    let ports = if presence.pinged > 0 {
        fingerprints::LIVENESS_PORTS_LIGHT
    } else {
        fingerprints::LIVENESS_PORTS
    };
    let stage = reporter.stage(
        phase::SWEEP,
        batch.at(80),
        batch.at(90) - batch.at(80),
        batch.total,
    );
    let tcp_hosts = ports::liveness(&presence.silent, ports, cancel, &stage).await;
    let proven: BTreeSet<&str> = tcp_hosts
        .iter()
        .map(|host| host.ip_address.as_str())
        .collect();
    let stale_alive: Vec<DiscoveredHost> = presence
        .stale
        .iter()
        .filter(|host| proven.contains(host.ip_address.as_str()))
        .cloned()
        .collect();
    [stale_alive, tcp_hosts].concat()
}

/// Uma linha para o registro: o que a identificação conseguiu de cada fonte.
fn identification_summary<'a>(
    hosts: impl Iterator<Item = &'a DiscoveredHost>,
    proven_by_tcp: usize,
) -> String {
    let (mut total, mut with_ports, mut ports, mut snmp, mut named, mut web, mut mac) =
        (0, 0, 0, 0, 0, 0, 0);
    for host in hosts {
        total += 1;
        if !host.open_ports.is_empty() {
            with_ports += 1;
            ports += host.open_ports.len();
        }
        snmp += usize::from(host.data.get("snmp").is_some());
        named += usize::from(host.hostname.is_some() || host.mdns_name.is_some());
        web += usize::from(host.data.get("http").is_some());
        mac += usize::from(host.mac_address.is_some());
    }
    let tcp = if proven_by_tcp > 0 {
        format!(" {proven_by_tcp} achado(s) só por TCP (bloqueiam ping).")
    } else {
        String::new()
    };
    format!(
        "Identificação: {ports} porta(s) aberta(s) em {with_ports} de {total} host(s); \
         SNMP em {snmp}; nome em {named}; página web em {web}; MAC em {mac}.{tcp}"
    )
}

/// Estágio 2: o que cada host vivo é.
async fn identify(
    hosts: &[&DiscoveredHost],
    client: &Client,
    target: &ScanTarget,
    cancel: &CancellationToken,
    stage: &Stage,
) -> Vec<DiscoveredHost> {
    let gateway = target.gateway;
    let snmp_candidates = if target.snmp_candidates.is_empty() {
        DetectCandidate::from_profiles(Vec::new())
    } else {
        target.snmp_candidates.clone()
    };
    stage.begin();
    let ips: Vec<IpAddr> = hosts
        .iter()
        .filter_map(|host| host.ip_address.parse().ok())
        .collect();
    if ips.is_empty() {
        stage.advance(1, 1);
        return Vec::new();
    }
    let (port_hosts, snmp_hosts, name_hosts) = tokio::join!(
        ports::scan(&ips, cancel, stage),
        snmp::enrich(&ips, &snmp_candidates, cancel),
        names::resolve(&ips, gateway),
    );

    // A página web depende das portas abertas — as de agora e as que o
    // sweep já tinha visto.
    let mut open = BTreeMap::<IpAddr, Vec<u16>>::new();
    for host in hosts.iter().copied().chain(port_hosts.iter()) {
        if let Ok(ip) = host.ip_address.parse() {
            open.entry(ip).or_default().extend(&host.open_ports);
        }
    }
    let http_hosts = http::fingerprint_all(client, &open, cancel).await;
    [port_hosts, snmp_hosts, name_hosts, http_hosts].concat()
}

/// mDNS e SSDP, filtrados para a faixa varrida — a interface ouve a rede
/// toda, e um aparelho de outra sub-rede não pertence a esta varredura.
async fn multicast(client: Client, cidr: String) -> Vec<DiscoveredHost> {
    let (mdns_hosts, ssdp_hosts) = tokio::join!(mdns::scan(), ssdp::scan(&client));
    in_scope([mdns_hosts, ssdp_hosts].concat(), &cidr)
}

/// Só os hosts da faixa varrida ([`is_scan_host`]). A identificação traz,
/// além do host perguntado, a tabela ARP do roteador lida por SNMP — que
/// lista outras sub-redes e, às vezes, o próprio endereço de rede.
fn in_scope(hosts: Vec<DiscoveredHost>, cidr: &str) -> Vec<DiscoveredHost> {
    hosts
        .into_iter()
        .filter(|host| {
            host.ip_address
                .parse()
                .is_ok_and(|ip| is_scan_host(ip, cidr))
        })
        .collect()
}

/// O quanto vale a tabela ARP de um roteador. No mesmo enlace a central já
/// perguntou a todos: IP que só o roteador lembra não existe mais, e o MAC visto
/// daqui prevalece sobre o dele. Fora do enlace ela é a única fonte de MAC, e
/// fica como veio (a auditoria de conflitos a desconsidera).
fn trust_router_arp(
    hosts: Vec<DiscoveredHost>,
    present: &[DiscoveredHost],
    on_link: bool,
) -> Vec<DiscoveredHost> {
    if !on_link {
        return hosts;
    }
    let has_mac: BTreeMap<&str, bool> = present
        .iter()
        .map(|host| (host.ip_address.as_str(), host.mac_address.is_some()))
        .collect();
    hosts
        .into_iter()
        .filter(|host| {
            host.data["scanner"] != snmp::ROUTER_ARP_SCANNER
                || has_mac.get(host.ip_address.as_str()) == Some(&false)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memoria_do_roteador_nao_cria_host_no_mesmo_enlace() {
        let host = |ip: &str, mac: Option<&str>, scanner: &str| DiscoveredHost {
            ip_address: ip.into(),
            mac_address: mac.map(Into::into),
            data: serde_json::json!({ "scanner": scanner }),
            ..Default::default()
        };
        let present = [
            host("10.0.0.237", Some("40:ca:63:7d:2b:58"), arp::SCANNER),
            // A própria central: responde ao ping, mas não está na tabela dela.
            host("10.0.0.4", None, "icmp"),
        ];
        let identified = vec![
            host("10.0.0.2", None, "snmp"),
            host(
                "10.0.0.4",
                Some("02:11:32:2f:c3:69"),
                snmp::ROUTER_ARP_SCANNER,
            ),
            host(
                "10.0.0.237",
                Some("aa:aa:aa:aa:aa:01"),
                snmp::ROUTER_ARP_SCANNER,
            ),
            host(
                "10.0.0.244",
                Some("40:ca:63:7d:2b:58"),
                snmp::ROUTER_ARP_SCANNER,
            ),
        ];

        let kept = trust_router_arp(identified.clone(), &present, true);
        let ips: Vec<&str> = kept.iter().map(|host| host.ip_address.as_str()).collect();
        assert_eq!(ips, ["10.0.0.2", "10.0.0.4"]);

        // Rede roteada: a tabela do roteador é a única fonte.
        assert_eq!(trust_router_arp(identified, &present, false).len(), 4);
    }

    #[test]
    fn arp_do_roteador_fora_da_faixa_ou_no_endereco_de_rede_fica_de_fora() {
        let host = |ip: &str| DiscoveredHost {
            ip_address: ip.into(),
            ..Default::default()
        };
        let kept = in_scope(
            vec![
                host("10.0.0.0"),
                host("10.0.0.2"),
                host("10.0.0.255"),
                host("192.168.88.4"),
            ],
            "10.0.0.0/24",
        );
        let ips: Vec<&str> = kept.iter().map(|host| host.ip_address.as_str()).collect();
        assert_eq!(ips, ["10.0.0.2"]);
    }

    #[test]
    fn lote_divide_a_barra_sem_sobrepor() {
        let batch = Batch {
            offset: 1_024,
            len: 254,
            total: 2_048,
        };
        assert_eq!(batch.at(0), 1_024);
        assert!(batch.at(25) < batch.at(80));
        assert_eq!(batch.at(100), 1_024 + 254);
    }

    #[test]
    fn resumo_diz_o_que_cada_fonte_achou_e_explica_a_falta_de_mac() {
        let presence = Presence {
            alive: Vec::new(),
            silent: Vec::new(),
            stale: Vec::new(),
            pinged: 48,
            neighbors: 0,
            on_link: false,
            icmp: true,
        };
        assert!(presence.summary(254).contains("Sem MAC visível"));
        let sem_ping = Presence {
            pinged: 0,
            neighbors: 3,
            icmp: false,
            ..presence
        };
        let line = sem_ping.summary(254);
        assert!(line.starts_with("Ping indisponível"), "{line}");
        assert!(line.contains("3 de 254"), "{line}");
        let host = DiscoveredHost {
            ip_address: "10.0.0.1".into(),
            hostname: Some("gw".into()),
            open_ports: vec![22, 80],
            data: serde_json::json!({ "snmp": {}, "http": {} }),
            ..DiscoveredHost::default()
        };
        let line = identification_summary([&host].into_iter(), 2);
        assert!(line.contains("2 porta(s) aberta(s) em 1 de 1"), "{line}");
        assert!(
            line.contains("SNMP em 1; nome em 1; página web em 1; MAC em 0"),
            "{line}"
        );
        assert!(line.contains("2 achado(s) só por TCP"), "{line}");
    }

    #[test]
    fn alvo_aceita_gateway_valido_e_ignora_lixo() {
        let target = ScanTarget::new("10.0.0.0/24").with_gateway(Some(" 10.0.0.1 "));
        assert_eq!(target.gateway, Some("10.0.0.1".parse().unwrap()));
        assert!(ScanTarget::new("10.0.0.0/24")
            .with_gateway(Some("roteador"))
            .gateway
            .is_none());
    }
}
