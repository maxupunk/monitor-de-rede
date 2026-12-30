//! O endereço por onde o cliente chegou à central, para respostas que precisam
//! devolver uma URL absoluta (desafio do registry, descoberta do MCP).

use axum::http::{header, HeaderMap};

use super::client_addr;

/// O primeiro host do cabeçalho, se só tem o que cabe num `host[:porta]`.
#[must_use]
pub fn safe_host(raw: &str) -> Option<&str> {
    let host = raw.split(',').next()?.trim();
    (!host.is_empty()
        && host.len() <= 255
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'[' | b']')))
    .then_some(host)
}

/// O primeiro esquema do cabeçalho, se é `http` ou `https`.
#[must_use]
pub fn safe_scheme(raw: &str) -> Option<&str> {
    let scheme = raw.split(',').next()?.trim();
    matches!(scheme, "http" | "https").then_some(scheme)
}

fn text<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

/// `scheme://host` da central como **este cliente** a vê.
///
/// Os `X-Forwarded-*` valem sem prova de quem os mandou: a resposta volta só
/// para quem fez o pedido (use com `Cache-Control: no-store`), e nada aqui
/// decide acesso. Sem o esquema informado, a borda pública é `https`.
#[must_use]
pub fn base_url(headers: &HeaderMap) -> String {
    let host = text(headers, "x-forwarded-host")
        .and_then(safe_host)
        .or_else(|| text(headers, header::HOST.as_str()).and_then(safe_host))
        .unwrap_or("localhost");
    let scheme = text(headers, "x-forwarded-proto")
        .and_then(safe_scheme)
        .unwrap_or(if client_addr::origin(headers).public {
            "https"
        } else {
            "http"
        });
    format!("{scheme}://{host}")
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;

    use super::*;

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        pairs
            .iter()
            .map(|(name, value)| {
                (
                    axum::http::HeaderName::from_static(name),
                    HeaderValue::from_static(value),
                )
            })
            .collect()
    }

    #[test]
    fn segue_o_proxy_e_presume_https_na_borda_publica() {
        for (pairs, expected) in [
            (vec![("host", "10.0.0.5:3333")], "http://10.0.0.5:3333"),
            (
                vec![("host", "rede.exemplo.com"), ("cf-ray", "1")],
                "https://rede.exemplo.com",
            ),
            (
                vec![
                    ("host", "api:3333"),
                    ("x-forwarded-host", "rede.exemplo.com, outro"),
                    ("x-forwarded-proto", "https"),
                ],
                "https://rede.exemplo.com",
            ),
            (
                vec![("host", "a\"b"), ("x-forwarded-proto", "javascript")],
                "http://localhost",
            ),
        ] {
            assert_eq!(base_url(&headers(&pairs)), expected);
        }
    }
}
