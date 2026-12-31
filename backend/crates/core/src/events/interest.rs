//! O que as abas abertas estão olhando (ARQ-05).
//!
//! Dado caro de produzir — o estado ao vivo do Docker, que obriga todos os
//! agentes a mandar snapshot a cada poucos segundos — só deve ser produzido
//! enquanto alguém o exibe. A aba declara o interesse **na própria conexão
//! SSE** (`GET /api/events/stream?interest=docker`): a contagem sobe com o
//! stream e desce quando ele cai, e a fonte consulta [`Interests::is_watched`].
//! A aba só reconecta quando o conjunto de interesses muda (ao entrar ou sair
//! de uma tela que usa o dado) — sem batimento nem consulta periódica.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use loco_rs::app::AppContext;

use super::counter::{ConnectionCounter, CounterGuard};

/// O estado ao vivo do Docker (inventário e consumo dos hosts).
pub const DOCKER: &str = "docker";

/// O mapa Wi-Fi aberto: os APs são lidos no intervalo curto das
/// Configurações de Wi-Fi enquanto alguém olha.
pub const WIFI: &str = "wifi";

/// A tela de tráfego ao vivo do Firewall (ADR 036): ativa o coletor
/// compartilhado enquanto houver aba aberta.
pub const FIREWALL_TRAFFIC: &str = "firewall_traffic";

/// Os interesses que uma conexão pode declarar. O resto é ignorado: o nome
/// vem da URL e não pode criar chave arbitrária no registro.
pub const KNOWN: [&str; 3] = [DOCKER, WIFI, FIREWALL_TRAFFIC];

#[derive(Clone, Default)]
pub struct Interests {
    counter: ConnectionCounter<&'static str>,
    /// Interesses anunciados por outras instâncias da central (ADR 025 / ADR 036),
    /// chaveados por `(nome_interesse, origem)` → instante de expiração.
    remote: Arc<Mutex<HashMap<(&'static str, String), Instant>>>,
}

/// Os interesses de uma conexão. Ao cair, descontam todos.
pub struct InterestGuard {
    _guards: Vec<CounterGuard<&'static str>>,
}

impl Interests {
    /// Registra a instância do processo no `shared_store`.
    pub fn install(ctx: &AppContext) {
        ctx.shared_store.insert(Self::default());
    }

    /// A instância do processo. Sem ela instalada, ninguém está olhando nada.
    #[must_use]
    pub fn from_context(ctx: &AppContext) -> Self {
        ctx.shared_store.get::<Self>().unwrap_or_default()
    }

    /// Registra os interesses de uma conexão a partir da lista da URL
    /// (separada por vírgulas). Nomes desconhecidos e repetidos são ignorados.
    #[must_use]
    pub fn connect(&self, declared: &str) -> InterestGuard {
        let mut names: Vec<&'static str> = declared
            .split(',')
            .map(str::trim)
            .filter_map(|name| KNOWN.iter().copied().find(|known| *known == name))
            .collect();
        names.sort_unstable();
        names.dedup();
        InterestGuard {
            _guards: names
                .into_iter()
                .map(|name| self.counter.connect(name))
                .collect(),
        }
    }

    /// Alguma aba aberta exibe este dado **neste processo** agora?
    #[must_use]
    pub fn is_watched(&self, name: &str) -> bool {
        KNOWN
            .iter()
            .find(|known| **known == name)
            .is_some_and(|known| self.counter.is_active(known))
    }

    /// Registra o interesse ativo/inativo anunciado por outro processo da central
    /// (ADR 025 / ADR 036) com TTL de expiração.
    pub fn apply_remote(&self, origin: &str, name: &str, active: bool, ttl_secs: u64) {
        let Some(&known) = KNOWN.iter().find(|known| **known == name) else {
            return;
        };
        let mut map = self
            .remote
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let key = (known, origin.to_owned());
        if active && ttl_secs > 0 {
            map.insert(key, Instant::now() + Duration::from_secs(ttl_secs));
        } else {
            map.remove(&key);
        }
    }

    /// Alguma aba aberta exibe este dado **neste processo ou em qualquer outra
    /// instância da central** cujo anúncio ainda não expirou?
    #[must_use]
    pub fn is_watched_anywhere(&self, name: &str) -> bool {
        if self.is_watched(name) {
            return true;
        }
        let Some(&known) = KNOWN.iter().find(|known| **known == name) else {
            return false;
        };
        let now = Instant::now();
        let mut map = self
            .remote
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        map.retain(|_, deadline| *deadline > now);
        map.keys().any(|(interest, _)| *interest == known)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interesse_dura_enquanto_a_conexao_esta_aberta() {
        let interests = Interests::default();
        assert!(!interests.is_watched(DOCKER));
        let aba = interests.connect("docker");
        let outra = interests.connect("docker, docker");
        assert!(interests.is_watched(DOCKER));
        drop(aba);
        assert!(interests.is_watched(DOCKER), "ainda há uma aba olhando");
        drop(outra);
        assert!(!interests.is_watched(DOCKER));
    }

    #[test]
    fn nome_desconhecido_e_ignorado() {
        let interests = Interests::default();
        let _aba = interests.connect("qualquer,coisa");
        assert!(!interests.is_watched("qualquer"));
        assert!(!interests.is_watched(DOCKER));
    }
}
