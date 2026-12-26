//! Executor nativo de runners do GitHub Actions no Windows (ADR 034).
//!
//! Cada runner roda fora de container, mas sob contenção determinística:
//! - [`job_object`] — Windows Job Object (`KILL_ON_JOB_CLOSE`, memória, CPU);
//! - [`tools`] — detecção paralela de ferramentas e recursos do host;
//! - [`binary`] — resolução/download do `actions-runner-win-x64` com SHA-256;
//! - [`workspace`] — pasta efêmera com junctions NTFS para `bin` e `externals`;
//! - [`manager`] — ciclo de vida (`readiness`, `list`, `start`, `wait`, `stop`).

pub mod binary;
pub mod job_object;
pub mod manager;
pub mod tools;
pub mod workspace;

pub use manager::{default_state_dir, NativeRunnerManager};
