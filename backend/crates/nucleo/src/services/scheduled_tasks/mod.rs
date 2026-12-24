//! Tarefas agendadas: uma ferramenta do catálogo da IA, com os argumentos,
//! rodada numa expressão cron.
//!
//! Humanos (tela `/scheduled-tasks`) e IA (grupo `schedules` do chat) usam o
//! mesmo cadastro e o mesmo catálogo — o das ferramentas que rodam sem
//! ninguém do outro lado ([`UnattendedTools`]): consultas, testes ativos,
//! ações e containers; nunca acesso a equipamento nem pergunta ao usuário.
//!
//! - [`access`]: quem pode agendar, rodar e ler, pela área da ferramenta.
//! - [`schedule`]: a expressão cron, as próximas execuções e a frase.
//! - [`arguments`]: os argumentos conferidos contra o JSON Schema.
//! - [`service`]: catálogo, conferência, cadastro e histórico.
//! - [`runner`]: o laço que roda o que venceu e o "rodar agora".
//! - [`failure_notice`]: o push da primeira falha de uma sequência.
//!
//! [`UnattendedTools`]: netmonitor_core::ai::tools::UnattendedTools

pub mod access;
pub mod areas;
pub mod arguments;
pub mod events;
pub mod failure_notice;
pub mod model;
pub mod runner;
pub mod schedule;
pub mod service;
pub mod view;

pub use service::Author;
