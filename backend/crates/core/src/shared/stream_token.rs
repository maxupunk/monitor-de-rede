//! A credencial que chega na URL dos streams.
//!
//! O `EventSource` do navegador não manda cabeçalho, então a tela abre o SSE
//! com `?ticket=` — um bilhete de uso único, de segundos. O log de requisições
//! grava a URL inteira: esta camada, por fora dele, tira o bilhete da URL e o
//! entrega ao guarda por dentro da requisição.
//!
//! O `?token=` de antes (o token de login) **não abre mais nada**, mas continua
//! saindo da URL: uma aba que ficou aberta na versão anterior segue tentando
//! reconectar com ele, e o token ainda vale no cabeçalho.

use axum::{
    extract::Request,
    http::{Method, Uri},
    middleware::Next,
    response::Response,
};

const TICKET_PARAM: &str = "ticket";
const LEGACY_TOKEN_PARAM: &str = "token";

/// O bilhete que veio na URL do stream, já fora dela.
#[derive(Clone)]
pub struct PresentedTicket(pub String);

/// O stream foi pedido com o `?token=` da versão anterior: é uma aba que ficou
/// aberta na atualização, e ela insiste até recarregar.
#[derive(Clone, Copy)]
pub struct LegacyTokenPresented;

/// O que saiu da URL de um stream.
#[derive(Debug, Default, PartialEq, Eq)]
struct Credentials {
    ticket: Option<String>,
    legacy_token: bool,
}

/// Tira a credencial da URL dos streams. Entra por fora do log de requisições.
pub async fn hide(mut request: Request, next: Next) -> Response {
    if let Some((uri, credentials)) = split_credentials(request.uri()) {
        // Só abre conexão de leitura: o `POST` do chat também termina em
        // `/stream`, e a tela o manda com o cabeçalho.
        if let Some(ticket) = credentials
            .ticket
            .filter(|_| request.method() == Method::GET)
        {
            request.extensions_mut().insert(PresentedTicket(ticket));
        }
        if credentials.legacy_token {
            request.extensions_mut().insert(LegacyTokenPresented);
        }
        *request.uri_mut() = uri;
    }
    next.run(request).await
}

/// A URL de stream sem credencial, e o que ela trazia; `None` quando
/// não há o que tirar.
fn split_credentials(uri: &Uri) -> Option<(Uri, Credentials)> {
    let path = uri.path();
    if !(path.starts_with("/api/") && path.ends_with("/stream")) {
        return None;
    }
    let mut found = Credentials::default();
    let kept: Vec<&str> = uri
        .query()?
        .split('&')
        .filter(|pair| {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            match name {
                TICKET_PARAM => found.ticket = Some(value.to_owned()),
                LEGACY_TOKEN_PARAM => found.legacy_token = true,
                _ => return true,
            }
            false
        })
        .collect();
    if found == Credentials::default() {
        return None;
    }
    let target = if kept.is_empty() {
        path.to_owned()
    } else {
        format!("{path}?{}", kept.join("&"))
    };
    let mut parts = uri.clone().into_parts();
    parts.path_and_query = Some(target.parse().ok()?);
    Some((Uri::from_parts(parts).ok()?, found))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split(uri: &str) -> Option<(String, Credentials)> {
        split_credentials(&uri.parse().expect("uri")).map(|(uri, found)| (uri.to_string(), found))
    }

    fn with_ticket(ticket: &str) -> Credentials {
        Credentials {
            ticket: Some(ticket.into()),
            legacy_token: false,
        }
    }

    #[test]
    fn o_bilhete_sai_da_url_do_stream_e_o_resto_fica() {
        assert_eq!(
            split("/api/events/stream?ticket=a.b-c_d"),
            Some(("/api/events/stream".into(), with_ticket("a.b-c_d")))
        );
        assert_eq!(
            split("/api/logs/stream?q=x%20y&ticket=abc&deviceId=3"),
            Some((
                "/api/logs/stream?q=x%20y&deviceId=3".into(),
                with_ticket("abc")
            ))
        );
    }

    #[test]
    fn o_token_de_login_sai_da_url_e_nao_vira_credencial() {
        assert_eq!(
            split("/api/events/stream?token=a.b.c&interest=docker"),
            Some((
                "/api/events/stream?interest=docker".into(),
                Credentials {
                    ticket: None,
                    legacy_token: true
                }
            ))
        );
    }

    #[test]
    fn fora_dos_streams_nada_muda() {
        assert_eq!(split("/api/events/stream"), None);
        assert_eq!(split("/api/events/stream?interest=docker"), None);
        assert_eq!(split("/api/devices?ticket=abc"), None);
        assert_eq!(split("/v2/stream?ticket=abc"), None);
    }
}
