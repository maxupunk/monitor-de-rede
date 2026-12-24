//! Regras de autenticação que não cabem no controller.
//!
//! O login e o magic link continuam sendo os fluxos do Loco, que já moram em
//! [`crate::models::users`]. O que vive aqui é o que o framework não traz
//! pronto: o **bootstrap** — como um sistema recém-instalado, sem nenhum
//! usuário no banco, ganha o primeiro deles sem senha padrão no código-fonte —,
//! a **validade e a renovação da sessão** de um JWT já emitido ([`session`]), a
//! troca da própria senha ([`password`]), o bilhete que abre os streams
//! ([`stream_ticket`]) e quais logins recusados entram na trilha de auditoria
//! ([`refused_login`]).

pub mod password;
pub mod refused_login;
pub mod session;
pub mod setup;
pub mod stream_ticket;
