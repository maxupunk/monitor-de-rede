//! O bilhete que abre um stream pelo navegador.
//!
//! O `EventSource` não manda cabeçalho: alguma credencial precisa ir na URL, e
//! a URL fica gravada no log de qualquer proxy no caminho. Em vez do token de
//! login (dias de validade, todas as rotas), vai um bilhete que vale
//! [`TICKET_TTL_SECONDS`], só nos streams e uma vez.
//!
//! O bilhete é a própria sessão cifrada e autenticada com a `ENCRYPTION_KEY`
//! ([`crypto::encrypt`]), então qualquer processo da central o confere sem
//! consultar os outros (ADR 025). O **uso único** é por processo: cada um
//! lembra os bilhetes que já trocou, até vencerem. O limite que fica: com mais
//! de um processo de API, ou logo depois de reiniciar, um bilhete usado num
//! pode ser repetido noutro enquanto não vencer. Fechar isso custaria uma
//! escrita no banco por conexão, para proteger segundos.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, PoisonError},
};

use chrono::{DateTime, Duration, Utc};
use loco_rs::{app::AppContext, auth::jwt::UserClaims};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::services::shared::{
    crypto,
    errors::{AppError, AppResult},
};

/// O tempo de abrir a conexão logo depois de pedir o bilhete, com folga para
/// uma rede lenta.
pub const TICKET_TTL_SECONDS: i64 = 30;

/// Separa o bilhete de tudo o mais que a mesma chave cifra.
const PURPOSE: &str = "stream-ticket";

#[derive(Serialize, Deserialize)]
struct Ticket {
    purpose: String,
    id: Uuid,
    expires_at: DateTime<Utc>,
    session: UserClaims,
}

/// Os bilhetes que este processo já trocou por um stream, até vencerem.
#[derive(Clone, Default)]
pub struct StreamTickets {
    used: Arc<Mutex<HashMap<Uuid, DateTime<Utc>>>>,
}

impl StreamTickets {
    /// Registra a instância do processo no `shared_store`.
    pub fn install(ctx: &AppContext) {
        ctx.shared_store.insert(Self::default());
    }

    /// # Errors
    ///
    /// Processo que subiu sem [`Self::install`]: sem a memória, um bilhete
    /// valeria mais de uma vez.
    pub fn from_context(ctx: &AppContext) -> AppResult<Self> {
        ctx.shared_store
            .get::<Self>()
            .ok_or_else(|| AppError::Internal(anyhow::anyhow!("StreamTickets não instalado")))
    }

    /// Troca o bilhete pela sessão que o pediu. Quem recebe ainda confere se
    /// ela vale (`session::user_of`).
    ///
    /// # Errors
    ///
    /// `401` com o bilhete vencido, já usado ou que não foi emitido aqui.
    pub fn redeem(&self, ticket: &str, now: DateTime<Utc>) -> AppResult<UserClaims> {
        let refused = || AppError::unauthorized("Não autenticado");
        let plain = crypto::decrypt(&from_url(ticket)).map_err(|_| refused())?;
        let ticket: Ticket = serde_json::from_str(&plain).map_err(|_| refused())?;
        if ticket.purpose != PURPOSE || ticket.expires_at <= now {
            return Err(refused());
        }
        let mut used = self.used.lock().unwrap_or_else(PoisonError::into_inner);
        used.retain(|_, expires_at| *expires_at > now);
        if used.insert(ticket.id, ticket.expires_at).is_some() {
            return Err(refused());
        }
        Ok(ticket.session)
    }
}

/// Um bilhete para a sessão.
///
/// # Errors
///
/// Falha da cifra.
pub fn issue(session: UserClaims, now: DateTime<Utc>) -> AppResult<String> {
    let ticket = Ticket {
        purpose: PURPOSE.to_owned(),
        id: Uuid::new_v4(),
        expires_at: now + Duration::seconds(TICKET_TTL_SECONDS),
        session,
    };
    let plain = serde_json::to_string(&ticket)
        .map_err(|error| AppError::Internal(anyhow::Error::new(error)))?;
    Ok(to_url(&crypto::encrypt(&plain)?))
}

/// O base64 comum no alfabeto que atravessa uma URL sem escape.
fn to_url(base64: &str) -> String {
    base64
        .trim_end_matches('=')
        .replace('+', "-")
        .replace('/', "_")
}

fn from_url(text: &str) -> String {
    let mut base64 = text.replace('-', "+").replace('_', "/");
    while !base64.len().is_multiple_of(4) {
        base64.push('=');
    }
    base64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session() -> UserClaims {
        serde_json::from_value(serde_json::json!({
            "pid": "11111111-1111-1111-1111-111111111111",
            "exp": 4_102_444_800_u64,
            "pwd": "marca",
            "sid": "sessao",
        }))
        .expect("sessão")
    }

    #[test]
    fn o_bilhete_vale_uma_vez_e_devolve_a_sessao_inteira() {
        let now = Utc::now();
        let ticket = issue(session(), now).unwrap();
        assert!(ticket
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));

        let tickets = StreamTickets::default();
        let claims = tickets.redeem(&ticket, now).expect("primeiro uso");
        assert_eq!(claims.pid, session().pid);
        assert_eq!(claims.claims["pwd"], "marca");
        assert_eq!(claims.claims["sid"], "sessao");
        assert!(tickets.redeem(&ticket, now).is_err(), "segundo uso");
    }

    #[test]
    fn outro_processo_aceita_o_bilhete_sem_ter_emitido() {
        let now = Utc::now();
        let ticket = issue(session(), now).unwrap();
        assert!(StreamTickets::default().redeem(&ticket, now).is_ok());
    }

    #[test]
    fn vencido_adulterado_ou_de_outra_finalidade_nao_abre() {
        let now = Utc::now();
        let tickets = StreamTickets::default();
        let ticket = issue(session(), now).unwrap();
        let later = now + Duration::seconds(TICKET_TTL_SECONDS);
        assert!(tickets.redeem(&ticket, later).is_err());

        let mut forged = ticket.into_bytes();
        forged[40] = if forged[40] == b'A' { b'B' } else { b'A' };
        assert!(tickets
            .redeem(&String::from_utf8(forged).unwrap(), now)
            .is_err());
        let other = to_url(&crypto::encrypt("{\"pid\":\"x\"}").unwrap());
        assert!(tickets.redeem(&other, now).is_err());
        assert!(tickets.redeem("", now).is_err());
        assert!(tickets.redeem("não-é-base64", now).is_err());
    }

    #[test]
    fn a_memoria_esquece_o_bilhete_vencido() {
        let now = Utc::now();
        let tickets = StreamTickets::default();
        tickets
            .redeem(&issue(session(), now).unwrap(), now)
            .unwrap();
        let later = now + Duration::seconds(TICKET_TTL_SECONDS + 1);
        tickets
            .redeem(&issue(session(), later).unwrap(), later)
            .unwrap();
        assert_eq!(tickets.used.lock().unwrap().len(), 1);
    }
}
