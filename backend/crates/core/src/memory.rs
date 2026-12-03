//! Memórias do processo chaveadas por id do banco (ADR 028).
//!
//! Várias partes da central lembram coisas entre um ciclo e outro, por id de
//! regra, monitor ou dispositivo: a contagem de tolerância dos alertas, a
//! última amostra de tráfego de um peer, a próxima coleta SNMP de um
//! dispositivo, onde cada aparelho Wi-Fi estava. Quando os ids do banco deixam
//! de significar o que significavam — banco zerado, restaurado de um arquivo
//! ou esvaziado — essas memórias passam a valer para o alvo errado.
//!
//! Cada uma implementa [`IdKeyedMemory`] no crate que a possui, e o ponto de
//! montagem as registra em [`IdKeyedMemories`]. Quem invalida os ids chama
//! **um** método, [`IdKeyedMemories::invalidate`], sem conhecer nenhuma área:
//! memória nova entra pelo registro, não por mais uma chamada em cada caminho.
//!
//! **Entre processos.** Com vários processos sobre o mesmo banco (ADR 025), o
//! `invalidate` também avisa os outros pelo barramento
//! ([`crate::events::notice::Notice::MemoryReset`]); quem recebe zera só a
//! própria memória, sem reavisar.

use std::sync::Arc;

use loco_rs::app::AppContext;

use crate::events::EventBus;

/// Uma memória do processo chaveada por id do banco.
pub trait IdKeyedMemory: Send + Sync {
    /// Nome curto, para o log.
    fn name(&self) -> &'static str;

    /// Esquece tudo **neste processo**: os ids do banco deixaram de valer.
    fn reset(&self);
}

/// As memórias registradas, sem o aviso aos outros processos — é o que o
/// barramento chama quando o aviso chega de outro processo.
#[derive(Clone, Default)]
struct Registered(Arc<Vec<Arc<dyn IdKeyedMemory>>>);

impl IdKeyedMemory for Registered {
    fn name(&self) -> &'static str {
        "memórias do processo"
    }

    fn reset(&self) {
        for memory in self.0.iter() {
            memory.reset();
        }
    }
}

/// O registro das memórias do processo, no `shared_store`.
#[derive(Clone, Default)]
pub struct IdKeyedMemories {
    registered: Registered,
    bus: Option<EventBus>,
}

impl IdKeyedMemories {
    /// Junta as memórias e, havendo barramento, passa a atender o aviso de
    /// reset que vier de outro processo.
    #[must_use]
    pub fn new(memories: Vec<Arc<dyn IdKeyedMemory>>, bus: Option<EventBus>) -> Self {
        let registered = Registered(Arc::new(memories));
        if let Some(bus) = &bus {
            bus.attach_memory(Arc::new(registered.clone()));
        }
        Self { registered, bus }
    }

    /// Registra as memórias do processo no `shared_store`. O barramento já
    /// precisa estar instalado (`process_deps` o instala antes).
    pub fn install(ctx: &AppContext, memories: Vec<Arc<dyn IdKeyedMemory>>) {
        let registry = Self::new(memories, EventBus::from_context(ctx).ok());
        ctx.shared_store.insert(registry);
    }

    /// As do processo; vazio quando o ponto de montagem não registrou nada.
    #[must_use]
    pub fn from_context(ctx: &AppContext) -> Self {
        ctx.shared_store.get::<Self>().unwrap_or_default()
    }

    /// Os ids do banco deixaram de valer: esquece tudo neste processo e avisa
    /// os outros.
    pub fn invalidate(&self) {
        self.registered.reset();
        if let Some(bus) = &self.bus {
            bus.announce_memory_reset();
        }
        tracing::info!(
            memorias = ?self.names(),
            "memórias do processo chaveadas por id do banco esquecidas"
        );
    }

    /// Os nomes das memórias registradas, na ordem do registro.
    #[must_use]
    pub fn names(&self) -> Vec<&'static str> {
        self.registered
            .0
            .iter()
            .map(|memory| memory.name())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[derive(Default)]
    struct Contador(AtomicUsize);

    impl IdKeyedMemory for Contador {
        fn name(&self) -> &'static str {
            "contador"
        }

        fn reset(&self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn invalidar_zera_todas_as_memorias_registradas() {
        let uma = Arc::new(Contador::default());
        let outra = Arc::new(Contador::default());
        let registro = IdKeyedMemories::new(vec![uma.clone(), outra.clone()], None);

        registro.invalidate();

        assert_eq!(uma.0.load(Ordering::SeqCst), 1);
        assert_eq!(outra.0.load(Ordering::SeqCst), 1);
        assert_eq!(registro.names(), vec!["contador", "contador"]);
    }

    #[test]
    fn o_aviso_de_outro_processo_zera_as_memorias_daqui() {
        let memoria = Arc::new(Contador::default());
        let bus = EventBus::create();
        let _registro = IdKeyedMemories::new(vec![memoria.clone()], Some(bus.clone()));

        bus.apply_remote_memory_reset();

        assert_eq!(memoria.0.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn sem_registro_invalidar_nao_faz_nada() {
        IdKeyedMemories::default().invalidate();
    }
}
