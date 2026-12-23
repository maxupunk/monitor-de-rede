//! Quais logins recusados entram na trilha de auditoria.
//!
//! A recusa é escrita por quem ainda não provou quem é: sem limite, um ataque
//! de força bruta encheria a trilha e esconderia nela o que importa. Entram as
//! primeiras de cada endereço e um total por janela; a última antes do corte
//! avisa que as seguintes ficam de fora.

use std::{sync::OnceLock, time::Duration};

use netmonitor_core::shared::rate_limit::SlidingWindowRateLimiter;

const WINDOW_MINUTES: u64 = 10;
const PER_ADDRESS: usize = 5;
/// De todos os endereços juntos: o atacante que troca de IP a cada tentativa.
const TOTAL: usize = 20;

/// O que fazer com uma recusa.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    Record,
    /// Entra na trilha, e é a última até a janela andar.
    RecordAsLast,
    Skip,
}

pub struct RefusedLoginGate {
    per_address: SlidingWindowRateLimiter,
    total: SlidingWindowRateLimiter,
}

impl RefusedLoginGate {
    /// O do processo (um limite, não estado de domínio).
    pub fn shared() -> &'static Self {
        static GATE: OnceLock<RefusedLoginGate> = OnceLock::new();
        GATE.get_or_init(|| {
            let window = Duration::from_secs(WINDOW_MINUTES * 60);
            Self {
                per_address: SlidingWindowRateLimiter::for_environment(PER_ADDRESS, window),
                total: SlidingWindowRateLimiter::for_environment(TOTAL, window),
            }
        })
    }

    pub fn admit(&self, address: &str) -> Refusal {
        let mine = self.per_address.consume(address);
        if !mine.allowed {
            return Refusal::Skip;
        }
        let all = self.total.consume("all");
        if !all.allowed {
            return Refusal::Skip;
        }
        if mine.remaining == 0 || all.remaining == 0 {
            Refusal::RecordAsLast
        } else {
            Refusal::Record
        }
    }
}

/// O texto da trilha, ou `None` quando a recusa fica de fora.
#[must_use]
pub fn description(refusal: Refusal, reason: &str) -> Option<String> {
    match refusal {
        Refusal::Record => Some(format!("Login recusado: {reason}")),
        Refusal::RecordAsLast => Some(format!(
            "Login recusado: {reason}. Muitas recusas seguidas: as próximas não serão \
             registradas por até {WINDOW_MINUTES} minutos"
        )),
        Refusal::Skip => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gate(per_address: usize, total: usize) -> RefusedLoginGate {
        let window = Duration::from_secs(600);
        RefusedLoginGate {
            per_address: SlidingWindowRateLimiter::new(per_address, window),
            total: SlidingWindowRateLimiter::new(total, window),
        }
    }

    #[test]
    fn a_forca_bruta_de_um_endereco_para_no_limite_e_avisa() {
        let gate = gate(2, 100);
        assert_eq!(gate.admit("10.0.0.1"), Refusal::Record);
        assert_eq!(gate.admit("10.0.0.1"), Refusal::RecordAsLast);
        for _ in 0..50 {
            assert_eq!(gate.admit("10.0.0.1"), Refusal::Skip);
        }
        // A de outro endereço continua entrando.
        assert_eq!(gate.admit("10.0.0.2"), Refusal::Record);
    }

    #[test]
    fn trocar_de_endereco_nao_fura_o_total() {
        let gate = gate(5, 3);
        let recorded = (0..100)
            .filter(|n| gate.admit(&format!("203.0.113.{n}")) != Refusal::Skip)
            .count();
        assert_eq!(recorded, 3);
    }

    #[test]
    fn a_ultima_diz_que_as_proximas_ficam_de_fora() {
        assert_eq!(
            description(Refusal::Record, "senha incorreta").as_deref(),
            Some("Login recusado: senha incorreta")
        );
        let last = description(Refusal::RecordAsLast, "senha incorreta").unwrap();
        assert!(last.contains("não serão registradas"), "{last}");
        assert_eq!(description(Refusal::Skip, "senha incorreta"), None);
    }
}
