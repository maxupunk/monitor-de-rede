//! O token de sessão que chega na URL dos streams.
//!
//! O `EventSource` do navegador não manda cabeçalho, então a tela abre o SSE
//! com `?token=`. O log de requisições grava a URL inteira: sem esta camada,
//! quem lê o log do container teria a sessão de quem está com a tela aberta.

use axum::{
    extract::Request,
    http::{header::AUTHORIZATION, HeaderMap, HeaderValue, Uri},
    middleware::Next,
    response::Response,
};

const TOKEN_PARAM: &str = "token";

/// Passa o `?token=` dos streams para o cabeçalho e o tira da URL. Entra por
/// fora do log de requisições.
pub async fn hide(mut request: Request, next: Next) -> Response {
    if let Some((uri, token)) = split_token(request.uri()) {
        if !has_session(request.headers()) {
            if let Ok(mut value) = HeaderValue::from_str(&format!("Bearer {token}")) {
                value.set_sensitive(true);
                request.headers_mut().insert(AUTHORIZATION, value);
            }
        }
        *request.uri_mut() = uri;
    }
    next.run(request).await
}

/// Já veio uma sessão no cabeçalho? O `Basic` de um proxy com senha não conta.
fn has_session(headers: &HeaderMap) -> bool {
    headers
        .get(AUTHORIZATION)
        .is_some_and(|value| value.as_bytes().starts_with(b"Bearer "))
}

/// A URL de stream sem o token, e o token; `None` quando não há o que tirar.
fn split_token(uri: &Uri) -> Option<(Uri, String)> {
    let path = uri.path();
    if !(path.starts_with("/api/") && path.ends_with("/stream")) {
        return None;
    }
    let mut token = None;
    let kept: Vec<&str> = uri
        .query()?
        .split('&')
        .filter(|pair| match pair.split_once('=') {
            Some((TOKEN_PARAM, value)) => {
                token = Some(value.to_owned());
                false
            }
            _ => true,
        })
        .collect();
    let token = token?;
    let target = if kept.is_empty() {
        path.to_owned()
    } else {
        format!("{path}?{}", kept.join("&"))
    };
    let mut parts = uri.clone().into_parts();
    parts.path_and_query = Some(target.parse().ok()?);
    Some((Uri::from_parts(parts).ok()?, token))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split(uri: &str) -> Option<(String, String)> {
        split_token(&uri.parse().expect("uri")).map(|(uri, token)| (uri.to_string(), token))
    }

    #[test]
    fn o_token_sai_da_url_do_stream_e_o_resto_fica() {
        assert_eq!(
            split("/api/events/stream?token=a.b-c_d"),
            Some(("/api/events/stream".into(), "a.b-c_d".into()))
        );
        assert_eq!(
            split("/api/logs/stream?q=x%20y&token=abc&deviceId=3"),
            Some(("/api/logs/stream?q=x%20y&deviceId=3".into(), "abc".into()))
        );
    }

    #[test]
    fn a_senha_do_proxy_nao_passa_por_sessao() {
        let mut headers = HeaderMap::new();
        assert!(!has_session(&headers));
        headers.insert(AUTHORIZATION, HeaderValue::from_static("Basic YTpi"));
        assert!(!has_session(&headers));
        headers.insert(AUTHORIZATION, HeaderValue::from_static("Bearer a.b.c"));
        assert!(has_session(&headers));
    }

    #[test]
    fn fora_dos_streams_nada_muda() {
        assert_eq!(split("/api/events/stream"), None);
        assert_eq!(split("/api/devices?token=abc"), None);
        assert_eq!(split("/v2/stream?token=abc"), None);
    }
}
