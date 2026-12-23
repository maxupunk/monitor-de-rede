//! Padrões de credencial em texto livre — log, console, termo de busca.
//!
//! Moram no núcleo ([`netmonitor_core::ai::external_text`]), porque as
//! ferramentas das áreas e o servidor MCP também os usam. Aqui ficam à mão de
//! quem pesquisa na web ([`crate::web_search::query`]), que tira esses trechos
//! do termo, e de quem manda um console à IA ([`crate::log_analysis`]), que os
//! troca por um marcador visível.

pub use netmonitor_core::ai::external_text::{
    mask_credentials, mask_value, AUTH_HEADER, MASK, PEM_BLOCK, SECRET_PAIR, URL_USERINFO,
};
