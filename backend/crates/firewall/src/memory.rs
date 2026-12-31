//! Memória de processo composta do módulo Firewall (ADR 028).
//!
//! Implementa [`IdKeyedMemory`] como registro único em
//! `registries::install_id_keyed_memories`, compondo sub-memórias chaveadas por
//! `target_id`/`device_id` (`FirewallTrafficMemory`, `ThreatDetectionMemory`,
//! `DriftCooldown`) sem nenhum `static` de domínio.

use std::sync::{Arc, RwLock};

use loco_rs::app::AppContext;
use netmonitor_core::memory::IdKeyedMemory;

/// Memória composta do crate `firewall`, instalada no `shared_store`.
#[derive(Clone, Default)]
pub struct FirewallMemory {
    children: Arc<RwLock<Vec<Arc<dyn IdKeyedMemory>>>>,
}

impl FirewallMemory {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registra uma sub-memória (ex.: `FirewallTrafficMemory`, `ThreatDetectionMemory`)
    /// para que [`IdKeyedMemory::reset`] limpe todas juntas no `truncate`/restore.
    pub fn attach(&self, child: Arc<dyn IdKeyedMemory>) {
        if let Ok(mut list) = self.children.write() {
            if !list.iter().any(|existing| existing.name() == child.name()) {
                list.push(child);
            }
        }
    }

    /// Nomes das sub-memórias atualmente anexadas (útil para diagnósticos e testes).
    #[must_use]
    pub fn child_names(&self) -> Vec<&'static str> {
        self.children
            .read()
            .map(|list| list.iter().map(|child| child.name()).collect())
            .unwrap_or_default()
    }

    /// Instala no `shared_store` do contexto.
    pub fn install(ctx: &AppContext, memory: Self) {
        ctx.shared_store.insert(memory);
    }

    /// Recupera do `shared_store` (ou uma instância vazia em testes unitários).
    #[must_use]
    pub fn from_context(ctx: &AppContext) -> Self {
        ctx.shared_store.get::<Self>().unwrap_or_default()
    }
}

impl IdKeyedMemory for FirewallMemory {
    fn name(&self) -> &'static str {
        "firewall"
    }

    fn reset(&self) {
        if let Ok(list) = self.children.read() {
            for child in list.iter() {
                child.reset();
            }
        }
    }
}
