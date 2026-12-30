//! Entrada por OAuth 2.1 para agentes que não aceitam um token colado — o Meta
//! Muse, usado pelo WhatsApp, é o caso de partida (ADR 035).
//!
//! O fluxo termina num token MCP comum ([`crate::tokens`]): os escopos, a
//! validade, a lista na tela, a revogação e a auditoria são os mesmos. O que
//! há aqui é só o caminho até ele:
//!
//! 1. o agente se registra ([`register`]) e recebe um `client_id`;
//! 2. a pessoa, com a sessão dela na central, escolhe o que liberar
//!    ([`consent_view`], [`approve`]) e volta ao agente com um código;
//! 3. o agente troca o código pelo token ([`exchange`]), provando com o PKCE
//!    que é o mesmo que começou.
//!
//! Nada disso ocupa o banco: o `client_id` e o código são o próprio conteúdo,
//! cifrado com a `ENCRYPTION_KEY`. O registro é aberto a qualquer um, e uma
//! tabela dele cresceria à vontade de quem chama. O uso único do código vem do
//! índice único de `mcp_tokens.token_hash`: o código já carrega o segredo do
//! token, e a segunda troca não tem como gravá-lo de novo.

use axum::http::Uri;
use chrono::{DateTime, Duration, Utc};
use sea_orm::{DatabaseConnection, EntityTrait};
use serde::{de::DeserializeOwned, Deserialize, Serialize};

use netmonitor_core::{
    models::{mcp_tokens, users},
    roles::AreaAccess,
    shared::{
        crypto,
        errors::{AppError, AppResult},
        personal_token,
        text::{collapse_whitespace, truncate_chars},
    },
};

use crate::{dtos::CreateMcpTokenInput, tokens};

/// Quanto tempo o agente tem para trocar o código.
const CODE_TTL_MINUTES: i64 = 5;
const MAX_REDIRECT_URIS: usize = 10;
const MAX_REDIRECT_URI_CHARS: usize = 500;
const MAX_CLIENT_NAME_CHARS: usize = 60;
const MAX_STATE_CHARS: usize = 2_000;
/// Desafio S256: 32 bytes em base64url, sem preenchimento.
const CHALLENGE_CHARS: usize = 43;

/// O que há dentro de um valor cifrado. O rótulo impede que um `client_id`
/// seja aceito como código, e o contrário.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind")]
enum Sealed {
    #[serde(rename = "mcp-client")]
    Client(Client),
    #[serde(rename = "mcp-code")]
    Code(Box<Code>),
}

/// Um agente registrado.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Client {
    pub name: String,
    pub redirect_uris: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Code {
    /// O segredo do token que a troca vai gravar.
    secret: String,
    user_id: i64,
    /// SHA-256 do `client_id` que pediu.
    client: String,
    redirect_uri: String,
    code_challenge: String,
    grant: CreateMcpTokenInput,
    expires_at: DateTime<Utc>,
}

fn seal(value: &Sealed) -> AppResult<String> {
    let json = serde_json::to_string(value).map_err(|error| AppError::Internal(error.into()))?;
    crypto::encrypt_url_safe(&json)
}

fn open<T: DeserializeOwned>(sealed: &str) -> Option<T> {
    serde_json::from_str(&crypto::decrypt_url_safe(sealed).ok()?).ok()
}

/// O pedido de registro (RFC 7591), só o que se usa.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct RegistrationInput {
    #[serde(default)]
    pub client_name: Option<String>,
    #[serde(default)]
    pub redirect_uris: Vec<String>,
}

/// O endereço de volta serve? Só HTTPS, ou HTTP nesta máquina (agente de
/// terminal): por qualquer outro caminho o código viajaria às claras.
fn is_allowed_redirect(raw: &str) -> bool {
    if raw.chars().count() > MAX_REDIRECT_URI_CHARS || raw.contains('#') {
        return false;
    }
    let Ok(uri) = raw.parse::<Uri>() else {
        return false;
    };
    let Some(authority) = uri.authority() else {
        return false;
    };
    if authority.as_str().contains('@') || authority.host().is_empty() {
        return false;
    }
    match uri.scheme_str() {
        Some("https") => true,
        Some("http") => matches!(authority.host(), "localhost" | "127.0.0.1" | "[::1]"),
        _ => false,
    }
}

/// Registra um agente: devolve o `client_id` e o que ficou valendo.
///
/// # Errors
///
/// `Validation` sem endereço de volta ou com um que não serve.
pub fn register(input: &RegistrationInput) -> AppResult<(String, Client)> {
    if input.redirect_uris.is_empty() || input.redirect_uris.len() > MAX_REDIRECT_URIS {
        return Err(AppError::validation(format!(
            "Informe de 1 a {MAX_REDIRECT_URIS} redirect_uris."
        )));
    }
    if let Some(refused) = input
        .redirect_uris
        .iter()
        .find(|uri| !is_allowed_redirect(uri))
    {
        return Err(AppError::validation(format!(
            "redirect_uri recusada (use https, ou http em localhost): {}",
            truncate_chars(refused, 120)
        )));
    }
    let name = truncate_chars(
        &collapse_whitespace(input.client_name.as_deref().unwrap_or_default()),
        MAX_CLIENT_NAME_CHARS,
    );
    let client = Client {
        name: if name.is_empty() {
            "Agente externo".to_owned()
        } else {
            name
        },
        redirect_uris: input.redirect_uris.clone(),
    };
    Ok((seal(&Sealed::Client(client.clone()))?, client))
}

/// Os parâmetros com que o agente manda a pessoa à tela de autorização. Os
/// nomes são os do OAuth: a tela repassa a query como veio.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct AuthorizationRequest {
    #[serde(default)]
    pub client_id: String,
    #[serde(default)]
    pub redirect_uri: Option<String>,
    #[serde(default)]
    pub response_type: String,
    #[serde(default)]
    pub code_challenge: String,
    #[serde(default)]
    pub code_challenge_method: String,
    #[serde(default)]
    pub state: Option<String>,
}

/// O pedido conferido: agente conhecido e endereço de volta registrado.
#[derive(Debug)]
struct Checked {
    client: Client,
    redirect_uri: String,
}

impl AuthorizationRequest {
    fn check(&self) -> AppResult<Checked> {
        let Some(Sealed::Client(client)) = open(&self.client_id) else {
            return Err(AppError::validation(
                "Este pedido de conexão não é válido. Peça ao agente para conectar de novo.",
            ));
        };
        let redirect_uri = match self.redirect_uri.as_deref() {
            Some(uri) if client.redirect_uris.iter().any(|known| known == uri) => uri.to_owned(),
            None if client.redirect_uris.len() == 1 => client.redirect_uris[0].clone(),
            _ => {
                return Err(AppError::validation(
                    "O endereço de volta não é o que o agente registrou. A conexão foi recusada por segurança.",
                ))
            }
        };
        let state_fits = self
            .state
            .as_deref()
            .is_none_or(|state| state.len() <= MAX_STATE_CHARS);
        if self.response_type != "code"
            || self.code_challenge_method != "S256"
            || self.code_challenge.len() != CHALLENGE_CHARS
            || !state_fits
        {
            return Err(AppError::validation(
                "O agente pediu a conexão de um jeito que a central não aceita (é preciso OAuth 2.1 com PKCE S256).",
            ));
        }
        Ok(Checked {
            client,
            redirect_uri,
        })
    }

    /// O endereço de volta com `pairs` e o `state` do agente.
    fn redirect(&self, redirect_uri: &str, pairs: &[(&str, &str)]) -> String {
        let mut query = form_urlencoded::Serializer::new(String::new());
        query.extend_pairs(pairs);
        if let Some(state) = self.state.as_deref() {
            query.append_pair("state", state);
        }
        let separator = if redirect_uri.contains('?') { '&' } else { '?' };
        format!("{redirect_uri}{separator}{}", query.finish())
    }
}

/// O que a tela mostra antes de a pessoa decidir.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConsentView {
    pub client_name: String,
    /// Para onde o acesso vai. O nome quem escolhe é o agente; o endereço, não.
    pub redirect_host: String,
    /// Para onde voltar se a pessoa recusar.
    pub deny_url: String,
}

/// # Errors
///
/// `Validation` quando o pedido não confere.
pub fn consent_view(request: &AuthorizationRequest) -> AppResult<ConsentView> {
    let checked = request.check()?;
    let redirect_host = checked
        .redirect_uri
        .parse::<Uri>()
        .ok()
        .and_then(|uri| uri.host().map(str::to_owned))
        .unwrap_or_default();
    Ok(ConsentView {
        deny_url: request.redirect(&checked.redirect_uri, &[("error", "access_denied")]),
        client_name: checked.client.name,
        redirect_host,
    })
}

/// A pessoa liberou: devolve o endereço de volta com o código.
///
/// # Errors
///
/// `Validation` quando o pedido ou o que se quer liberar não confere;
/// `Forbidden` para escopo acima do papel de quem libera.
pub fn approve(
    request: &AuthorizationRequest,
    grant: CreateMcpTokenInput,
    user: &users::Model,
    access: &AreaAccess,
    now: DateTime<Utc>,
) -> AppResult<String> {
    let checked = request.check()?;
    // O erro aparece aqui, para a pessoa, e não na troca, para o agente.
    tokens::validate(access, &grant)?;
    let code = seal(&Sealed::Code(Box::new(Code {
        secret: personal_token::issue(tokens::PREFIX).secret,
        user_id: user.id,
        client: crypto::sha256_hex(&request.client_id),
        redirect_uri: checked.redirect_uri.clone(),
        code_challenge: request.code_challenge.clone(),
        grant,
        expires_at: now + Duration::minutes(CODE_TTL_MINUTES),
    })))?;
    Ok(request.redirect(&checked.redirect_uri, &[("code", &code)]))
}

/// O corpo de `POST /mcp/oauth/token`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct TokenRequest {
    #[serde(default)]
    pub grant_type: String,
    #[serde(default)]
    pub code: String,
    #[serde(default)]
    pub client_id: String,
    #[serde(default)]
    pub code_verifier: String,
    #[serde(default)]
    pub redirect_uri: Option<String>,
}

/// Recusas da troca, com os códigos do OAuth.
#[derive(Debug, thiserror::Error)]
pub enum ExchangeError {
    #[error("só authorization_code é aceito")]
    UnsupportedGrant,
    #[error("código inválido, vencido, já usado ou de outro agente")]
    InvalidGrant,
    #[error(transparent)]
    App(#[from] AppError),
}

/// Troca o código pelo token MCP.
///
/// # Errors
///
/// [`ExchangeError`]; `InvalidGrant` não diz qual conferência falhou.
pub async fn exchange(
    db: &DatabaseConnection,
    request: &TokenRequest,
    now: DateTime<Utc>,
) -> Result<(mcp_tokens::Model, users::Model, String), ExchangeError> {
    if request.grant_type != "authorization_code" {
        return Err(ExchangeError::UnsupportedGrant);
    }
    let Some(Sealed::Code(code)) = open(&request.code) else {
        return Err(ExchangeError::InvalidGrant);
    };
    let same_redirect = request
        .redirect_uri
        .as_deref()
        .is_none_or(|uri| uri == code.redirect_uri);
    if code.expires_at <= now
        || code.client != crypto::sha256_hex(&request.client_id)
        || !same_redirect
        || code.code_challenge != crypto::sha256_url_safe(&request.code_verifier)
    {
        return Err(ExchangeError::InvalidGrant);
    }
    let user = users::Entity::find_by_id(code.user_id)
        .one(db)
        .await
        .map_err(AppError::from)?
        .filter(|user| user.active)
        .ok_or(ExchangeError::InvalidGrant)?;
    let access = AreaAccess::of_user(&user)?;
    let issued = personal_token::Issued::from_secret(code.secret);
    let secret = issued.secret.clone();
    match tokens::create_issued(db, &user, &access, &code.grant, issued).await {
        Ok(row) => Ok((row, user, secret)),
        Err(AppError::Conflict(_)) => Err(ExchangeError::InvalidGrant),
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CALLBACK: &str = "https://muse.example/callback?app=1";

    fn registered() -> String {
        register(&RegistrationInput {
            client_name: Some("  Meta \n Muse ".into()),
            redirect_uris: vec![CALLBACK.into()],
        })
        .expect("registro")
        .0
    }

    fn request(client_id: String) -> AuthorizationRequest {
        AuthorizationRequest {
            client_id,
            redirect_uri: Some(CALLBACK.into()),
            response_type: "code".into(),
            code_challenge: crypto::sha256_url_safe("verificador"),
            code_challenge_method: "S256".into(),
            state: Some("a b&c".into()),
        }
    }

    #[test]
    fn endereco_de_volta_so_https_ou_esta_maquina() {
        for ok in [
            CALLBACK,
            "http://localhost:9000/cb",
            "http://127.0.0.1/cb",
            "http://[::1]:1/cb",
        ] {
            assert!(is_allowed_redirect(ok), "{ok}");
        }
        for bad in [
            "http://muse.example/cb",
            "javascript:alert(1)",
            "https://muse.example/cb#x",
            "https://muse.example@evil.example/cb",
            "/cb",
            "",
        ] {
            assert!(!is_allowed_redirect(bad), "{bad}");
        }
        assert!(register(&RegistrationInput::default()).is_err());
    }

    #[test]
    fn tela_mostra_o_agente_e_a_recusa_volta_com_o_state() {
        let view = consent_view(&request(registered())).expect("pedido");
        assert_eq!(view.client_name, "Meta Muse");
        assert_eq!(view.redirect_host, "muse.example");
        assert_eq!(
            view.deny_url,
            "https://muse.example/callback?app=1&error=access_denied&state=a+b%26c"
        );
    }

    #[test]
    fn pedido_adulterado_ou_sem_pkce_e_recusado() {
        let good = request(registered());
        for bad in [
            AuthorizationRequest {
                client_id: "inventado".into(),
                ..good.clone()
            },
            AuthorizationRequest {
                redirect_uri: Some("https://evil.example/cb".into()),
                ..good.clone()
            },
            AuthorizationRequest {
                code_challenge_method: "plain".into(),
                ..good.clone()
            },
            AuthorizationRequest {
                code_challenge: String::new(),
                ..good.clone()
            },
            AuthorizationRequest {
                response_type: "token".into(),
                ..good
            },
        ] {
            assert!(consent_view(&bad).is_err(), "{bad:?}");
        }
    }
}
