//! Sondas de traceroute no Linux: o erro ICMP que o roteador do caminho manda
//! só chega a um socket `SOCK_DGRAM` (ADR 003) pela **fila de erros**
//! (`IP_RECVERR` + `MSG_ERRQUEUE`). Sem ela o kernel descarta o "time
//! exceeded" e todo salto intermediário aparece como tempo esgotado.

use std::{
    io,
    mem::{size_of, size_of_val},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    os::fd::{AsRawFd, RawFd},
    time::{Duration, Instant},
};

use socket2::{Domain, Protocol, Socket, Type};
use tokio::{io::Interest, net::UdpSocket};

use super::HopAnswer;

const ICMP4_ECHO_REQUEST: u8 = 8;
const ICMP4_ECHO_REPLY: u8 = 0;
const ICMP4_TIME_EXCEEDED: u8 = 11;
const ICMP6_ECHO_REQUEST: u8 = 128;
const ICMP6_ECHO_REPLY: u8 = 129;
const ICMP6_TIME_EXCEEDED: u8 = 3;
/// Cabeçalho do eco: tipo, código, checksum, identificador, sequência.
const ECHO_HEADER: usize = 8;

/// Socket de um salto: TTL fixo e fila de erros ligada.
pub(super) struct HopSocket {
    socket: UdpSocket,
    target: IpAddr,
}

impl HopSocket {
    pub(super) fn open(target: IpAddr, ttl: u8) -> io::Result<Self> {
        let (domain, protocol) = match target {
            IpAddr::V4(_) => (Domain::IPV4, Protocol::ICMPV4),
            IpAddr::V6(_) => (Domain::IPV6, Protocol::ICMPV6),
        };
        let socket = Socket::new(domain, Type::DGRAM, Some(protocol))?;
        socket.set_nonblocking(true)?;
        if target.is_ipv4() {
            socket.set_ttl_v4(u32::from(ttl))?;
            enable(&socket, libc::IPPROTO_IP, libc::IP_RECVERR)?;
        } else {
            socket.set_unicast_hops_v6(u32::from(ttl))?;
            enable(&socket, libc::IPPROTO_IPV6, libc::IPV6_RECVERR)?;
        }
        Ok(Self {
            socket: UdpSocket::from_std(socket.into())?,
            target,
        })
    }

    /// Um eco com a sequência `seq`; `None` se ninguém respondeu no prazo.
    pub(super) async fn probe(
        &self,
        seq: u16,
        payload: &[u8],
        timeout: Duration,
    ) -> Option<(HopAnswer, Duration)> {
        let mut packet = Vec::with_capacity(ECHO_HEADER + payload.len());
        packet.extend([
            if self.target.is_ipv4() {
                ICMP4_ECHO_REQUEST
            } else {
                ICMP6_ECHO_REQUEST
            },
            0,
        ]);
        // Checksum e identificador são do kernel no socket DGRAM.
        packet.extend([0; 4]);
        packet.extend(seq.to_be_bytes());
        packet.extend(payload);
        let started = Instant::now();
        let exchange = async {
            let to = SocketAddr::new(self.target, 0);
            // Um erro da sonda anterior pode sair aqui; ele se consome ao ser
            // lido, e a segunda tentativa é a que vale.
            if self.socket.send_to(&packet, to).await.is_err() {
                self.socket.send_to(&packet, to).await?;
            }
            self.socket
                .async_io(Interest::READABLE | Interest::ERROR, || self.answer_to(seq))
                .await
        };
        match tokio::time::timeout(timeout, exchange).await {
            Ok(Ok(answer)) => Some((answer, started.elapsed())),
            _ => None,
        }
    }

    /// A resposta à sequência `seq`, descartando as atrasadas de outras sondas.
    fn answer_to(&self, seq: u16) -> io::Result<HopAnswer> {
        let fd = self.socket.as_raw_fd();
        loop {
            match read_error(fd) {
                Ok(Some((answered, answer))) if answered == seq => return Ok(answer),
                Ok(_) => continue,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) => return Err(error),
            }
            let mut buf = [0_u8; 2_048];
            match self.socket.try_recv_from(&mut buf) {
                Ok((read, from)) if is_reply(&buf[..read], self.target, seq) => {
                    return Ok(HopAnswer::Target(from.ip()));
                }
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Err(error),
                // O erro pendente do socket; o detalhe está na fila de erros.
                Err(_) => {}
            }
        }
    }
}

fn is_reply(message: &[u8], target: IpAddr, seq: u16) -> bool {
    let expected = if target.is_ipv4() {
        ICMP4_ECHO_REPLY
    } else {
        ICMP6_ECHO_REPLY
    };
    message.first() == Some(&expected) && sequence_of(message) == Some(seq)
}

fn sequence_of(message: &[u8]) -> Option<u16> {
    Some(u16::from_be_bytes(message.get(6..8)?.try_into().ok()?))
}

fn enable(socket: &Socket, level: libc::c_int, option: libc::c_int) -> io::Result<()> {
    let on: libc::c_int = 1;
    // SAFETY: `on` vive durante a chamada e o tamanho informado é o dela.
    let result = unsafe {
        libc::setsockopt(
            socket.as_raw_fd(),
            level,
            option,
            std::ptr::from_ref(&on).cast(),
            size_of_val(&on) as libc::socklen_t,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Um item da fila de erros: a sequência do eco que o causou e quem o mandou.
/// `None` quando o item não é um erro ICMP de um eco nosso.
fn read_error(fd: RawFd) -> io::Result<Option<(u16, HopAnswer)>> {
    let mut echo = [0_u8; 256];
    // `u64` para o alinhamento que os `cmsghdr` pedem.
    let mut control = [0_u64; 64];
    let mut iov = libc::iovec {
        iov_base: echo.as_mut_ptr().cast(),
        iov_len: echo.len(),
    };
    // SAFETY: `msghdr` zerado é válido; os ponteiros preenchidos abaixo
    // apontam para buffers locais que vivem até o fim da função.
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = &mut iov;
    message.msg_iovlen = 1;
    message.msg_control = control.as_mut_ptr().cast();
    message.msg_controllen = size_of_val(&control) as _;
    // SAFETY: `fd` é do socket vivo do chamador e `message` está preenchido.
    let read = unsafe { libc::recvmsg(fd, &mut message, libc::MSG_ERRQUEUE | libc::MSG_DONTWAIT) };
    if read < 0 {
        return Err(io::Error::last_os_error());
    }
    let Some(seq) = sequence_of(&echo[..usize::try_from(read).unwrap_or_default()]) else {
        return Ok(None);
    };
    // SAFETY: percorre só os `cmsghdr` que o kernel escreveu em `control`; cada
    // leitura confere o tamanho e é feita sem exigir alinhamento.
    unsafe {
        let mut header = libc::CMSG_FIRSTHDR(&message);
        while !header.is_null() {
            let is_error = matches!(
                ((*header).cmsg_level, (*header).cmsg_type),
                (libc::IPPROTO_IP, libc::IP_RECVERR) | (libc::IPPROTO_IPV6, libc::IPV6_RECVERR)
            );
            let needed = libc::CMSG_LEN(size_of::<libc::sock_extended_err>() as u32) as usize;
            if is_error && (*header).cmsg_len as usize >= needed {
                let data = libc::CMSG_DATA(header);
                let error: libc::sock_extended_err = std::ptr::read_unaligned(data.cast());
                let room = (*header).cmsg_len as usize - needed;
                let offender = data.add(size_of::<libc::sock_extended_err>());
                return Ok(answer_of(&error, offender_ip(offender, room)).map(|a| (seq, a)));
            }
            header = libc::CMSG_NXTHDR(&message, header);
        }
    }
    Ok(None)
}

fn answer_of(error: &libc::sock_extended_err, from: Option<IpAddr>) -> Option<HopAnswer> {
    let from = from?;
    let time_exceeded = match error.ee_origin {
        libc::SO_EE_ORIGIN_ICMP => ICMP4_TIME_EXCEEDED,
        libc::SO_EE_ORIGIN_ICMP6 => ICMP6_TIME_EXCEEDED,
        _ => return None,
    };
    Some(if error.ee_type == time_exceeded {
        HopAnswer::Router(from)
    } else {
        HopAnswer::Unreachable(from)
    })
}

/// O endereço de quem mandou o erro, que o kernel põe logo depois do
/// `sock_extended_err`.
///
/// # Safety
///
/// `data` aponta para ao menos `room` bytes legíveis.
unsafe fn offender_ip(data: *const u8, room: usize) -> Option<IpAddr> {
    if room < size_of::<libc::sockaddr_in>() {
        return None;
    }
    let family = std::ptr::read_unaligned(data.cast::<libc::sa_family_t>());
    match i32::from(family) {
        libc::AF_INET => {
            let address: libc::sockaddr_in = std::ptr::read_unaligned(data.cast());
            Some(Ipv4Addr::from(u32::from_be(address.sin_addr.s_addr)).into())
        }
        libc::AF_INET6 if room >= size_of::<libc::sockaddr_in6>() => {
            let address: libc::sockaddr_in6 = std::ptr::read_unaligned(data.cast());
            Some(Ipv6Addr::from(address.sin6_addr.s6_addr).into())
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// O roteador do caminho aparece pelo endereço dele. O alvo é a rota
    /// padrão com TTL 1: o pacote morre no primeiro salto e não sai da rede do
    /// container de teste — fora dele não há garantia de rota, então o teste
    /// só roda quando pedido.
    #[tokio::test]
    #[ignore = "precisa de uma rota padrão (container descartável)"]
    async fn primeiro_salto_e_o_roteador() {
        let socket = HopSocket::open("10.255.255.1".parse().unwrap(), 1).unwrap();
        for seq in 0..3 {
            let (answer, rtt) = socket
                .probe(seq, &[0; 56], Duration::from_secs(2))
                .await
                .expect("o roteador responde");
            assert!(matches!(answer, HopAnswer::Router(_)), "{answer:?}");
            assert!(rtt < Duration::from_secs(1));
        }
    }

    #[tokio::test]
    async fn loopback_responde_como_destino() {
        // `ping_group_range` fechado (kernel puro): sem socket, nada a provar.
        let Ok(socket) = HopSocket::open("127.0.0.1".parse().unwrap(), 1) else {
            return;
        };
        let (answer, _) = socket
            .probe(7, &[0; 56], Duration::from_secs(2))
            .await
            .expect("loopback responde");
        assert_eq!(answer, HopAnswer::Target("127.0.0.1".parse().unwrap()));
        // A sequência errada não é resposta desta sonda.
        assert!(!is_reply(&[0, 0, 0, 0, 0, 1, 0, 6], socket.target, 7));
    }
}
