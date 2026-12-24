//! Backup do próprio NetMonitor.
//!
//! | Peça | Responsabilidade |
//! |---|---|
//! | [`service`] | o arquivo de configuração: exportar, conferir e restaurar |
//! | [`catalog`] | o que entra em cada escopo (configuração, completo) e como cada tabela vai e volta |
//! | [`archive`] | o arquivo em fluxo: o backup completo em gzip e a leitura sem carregá-lo |
//! | [`review`] | os avisos da prévia e da restauração: chave, versão, o que falta |
//! | [`restore`] | a restauração dos dois escopos, numa transação por banco |
//! | [`carryover`] | o que a restauração da configuração segura e devolve |
//! | [`in_flight`] | o que o completo trouxe em andamento e precisa ser encerrado |
//! | [`plan`] | o plano: destino, agenda, retenção e o resultado da última cópia |
//! | [`copies`] | as cópias num destino: enviar, listar, reter, ler |
//! | [`running`] | a cópia em andamento: o estado ao vivo e o cancelamento |
//! | [`schedule`] | o ciclo que faz a cópia automática |

pub mod archive;
pub mod carryover;
pub mod catalog;
pub mod copies;
pub mod in_flight;
pub mod notify;
pub mod plan;
pub mod restore;
pub mod review;
pub mod running;
pub mod schedule;
pub mod service;
