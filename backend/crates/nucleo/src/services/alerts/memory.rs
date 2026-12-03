//! O que o motor de alertas lembra entre um ciclo e outro, por processo.
//!
//! Duas memórias, as duas chaveadas por id do banco: a contagem de tolerância
//! de cada (regra, alvo) — [`ToleranceTracker`] — e a baseline já calculada de
//! cada monitor — [`BaselineCache`]. Até o ADR 028 cada uma era um `static`
//! do seu módulo, e "zerar a memória" era uma lista de chamadas que cada
//! caminho tinha de lembrar: a restauração de backup e o "apagar todos os
//! itens" lembravam a baseline e esqueciam a tolerância.
//!
//! Aqui elas moram juntas, num objeto instalado no `shared_store` do processo
//! (`process_deps`) e registrado entre as memórias chaveadas por id
//! ([`IdKeyedMemories`](netmonitor_core::memory::IdKeyedMemories)): quem
//! invalida os ids do banco chama o `invalidate` do registro, que zera esta e
//! as das áreas — e avisa os outros processos. Cada contexto tem a sua, cada
//! teste também, sem `static` compartilhado entre eles.

use loco_rs::app::AppContext;
use netmonitor_core::memory::IdKeyedMemory;

use super::{baseline::BaselineCache, hysteresis::ToleranceTracker};

/// As memórias do motor de alertas de um processo.
///
/// Clonar compartilha as mesmas memórias: é o que o `shared_store` devolve.
#[derive(Clone, Default)]
pub struct AlertMemory {
    tolerance: ToleranceTracker,
    baselines: BaselineCache,
}

impl AlertMemory {
    /// Registra a memória do processo no `shared_store`.
    pub fn install(ctx: &AppContext) -> Self {
        let memory = Self::default();
        ctx.shared_store.insert(memory.clone());
        memory
    }

    /// A memória do processo.
    ///
    /// Todo processo a instala no boot (`process_deps`); se faltar, ela é
    /// instalada aqui — uma memória nova a cada chamada faria a tolerância
    /// nunca se cumprir.
    #[must_use]
    pub fn from_context(ctx: &AppContext) -> Self {
        ctx.shared_store
            .get::<Self>()
            .unwrap_or_else(|| Self::install(ctx))
    }

    /// As contagens de tolerância de disparo (`durationSeconds`).
    #[must_use]
    pub const fn tolerance(&self) -> &ToleranceTracker {
        &self.tolerance
    }

    /// As baselines estatísticas já calculadas.
    #[must_use]
    pub const fn baselines(&self) -> &BaselineCache {
        &self.baselines
    }
}

impl IdKeyedMemory for AlertMemory {
    fn name(&self) -> &'static str {
        "motor de alertas"
    }

    /// Os ids do banco deixaram de significar o que significavam (o banco foi
    /// zerado, restaurado de um arquivo ou esvaziado): esquece tudo.
    ///
    /// Com os ids recomeçando, a regra e o monitor que vierem a seguir ganham
    /// os mesmos números, e uma contagem ou baseline antiga passaria a valer
    /// para um alvo que não é o mesmo.
    fn reset(&self) {
        self.tolerance.clear();
        self.baselines.clear();
    }
}

#[cfg(test)]
mod tests {
    use chrono::Utc;

    use super::*;
    use crate::services::alerts::baseline::MonitorBaseline;

    #[test]
    fn o_reset_esquece_a_tolerancia_e_a_baseline_juntas() {
        // O defeito que este objeto fechou: a restauração de backup limpava a
        // baseline e deixava a contagem de tolerância da regra 1 de antes
        // valendo para a regra 1 restaurada.
        let memoria = AlertMemory::default();
        memoria.tolerance().start(1, "monitor:1", Utc::now());
        memoria.baselines().put(1, MonitorBaseline::default());
        assert_eq!(memoria.tolerance().len(), 1);
        assert_eq!(memoria.baselines().len(), 1);

        memoria.reset();

        assert_eq!(memoria.tolerance().len(), 0);
        assert_eq!(memoria.baselines().len(), 0);
    }

    #[test]
    fn o_reset_vale_para_o_clone_que_o_motor_segura() {
        // O `shared_store` devolve clones: o `reset` da restauração e o motor
        // que avalia as regras seguram cópias diferentes do mesmo objeto.
        let da_restauracao = AlertMemory::default();
        let do_motor = da_restauracao.clone();
        do_motor.tolerance().start(1, "monitor:1", Utc::now());

        da_restauracao.reset();

        assert_eq!(do_motor.tolerance().len(), 0);
    }
}
